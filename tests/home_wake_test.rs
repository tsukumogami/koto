//! Integration tests for the home wake file, `<koto root>/_changes.jsonl`:
//! which changes write a line, what the line names, when it is there, and
//! that a line never costs a command anything.
//!
//! Every test runs the real binary with `HOME` in its own temporary
//! directory. The cloud tests run two hosts, two homes over one bucket, on
//! the in-process endpoint in `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;

use fake_s3::FakeS3;
use serde_json::{json, Value};
use tempfile::TempDir;

const BUCKET: &str = "koto-home-wake";
const FILE: &str = "_changes.jsonl";

const WORK: &str = r#"---
name: work
version: "1.0"
initial_state: one
states:
  one:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: two
        when:
          go: go
  two:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## one

One.

## two

Two.

## done

Done.
"#;

/// Its second state's check copies the home wake file, so the copy shows
/// what the file held while the command that took the step still ran. The
/// check fails, so the session stays there.
const LOOKS_WHILE_RUNNING: &str = r#"---
name: looks
version: "1.0"
initial_state: one
states:
  one:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: two
        when:
          go: go
  two:
    gates:
      look:
        type: command
        command: "cp \"$(cat place)\" seen; exit 1"
    accepts:
      go:
        type: enum
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## one

One.

## two

Two.

## done

Done.
"#;

/// Some hosts sharing a workspace, on the local backend or one bucket.
struct Hosts {
    _tmp: TempDir,
    root: PathBuf,
    ws: PathBuf,
    s3: Option<FakeS3>,
}

impl Hosts {
    fn local() -> Self {
        Self::build(None)
    }

    fn cloud() -> Self {
        Self::build(Some(FakeS3::start(BUCKET)))
    }

    fn build(s3: Option<FakeS3>) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["ws", "home1", "home2", "cache"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let ws = root.join("ws");
        std::fs::write(ws.join("work.md"), WORK).unwrap();
        std::fs::write(ws.join("looks.md"), LOOKS_WHILE_RUNNING).unwrap();
        Hosts {
            _tmp: tmp,
            root,
            ws,
            s3,
        }
    }

    fn koto_root(&self, host: u8) -> PathBuf {
        self.root.join(format!("home{host}/.koto"))
    }

    fn file(&self, host: u8) -> PathBuf {
        self.koto_root(host).join(FILE)
    }

    fn command(&self, host: u8, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        cmd.current_dir(&self.ws)
            .env("HOME", self.root.join(format!("home{host}")))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_AUTHORITY")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .args(args);
        if let Some(s3) = &self.s3 {
            cmd.env("KOTO_SESSION_BACKEND", "cloud")
                .env("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint())
                .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
                .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
                .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
                .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
                .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key");
        }
        cmd
    }

    fn ok_on(&self, host: u8, args: &[&str]) -> Output {
        let out = self.command(host, args).output().unwrap();
        assert!(
            out.status.success(),
            "host {host}: koto {args:?}: {:?}\n{}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn ok(&self, args: &[&str]) -> Output {
        self.ok_on(1, args)
    }

    fn init(&self, name: &str, extra: &[&str]) {
        let mut args = vec!["init", name, "--template", "work.md"];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    fn step(&self, name: &str) {
        self.ok(&["next", name, "--with-data", r#"{"go":"go"}"#]);
    }

    fn open_anchor(&self, harness: &str) -> String {
        let id = format!("--harness-session={harness}");
        self.ok(&["session", "anchor", "open", &id, "--source=startup"]);
        format!("anchor-{harness}")
    }

    fn session_file(&self, host: u8, name: &str, rest: &str) -> PathBuf {
        self.koto_root(host).join("sessions").join(name).join(rest)
    }

    fn log(&self, host: u8, name: &str) -> String {
        let path = self.session_file(host, name, &format!("koto-{name}.state.jsonl"));
        std::fs::read_to_string(path).unwrap()
    }

    /// `name` and the id its log's header carries, as a line names it.
    fn named(&self, name: &str) -> Value {
        let log = self.log(1, name);
        let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        let id = header["session_id"].as_str().unwrap();
        assert!(!id.is_empty());
        json!({"name": name, "id": id})
    }

    /// `koto decisions <args>`, by the session itself; what it printed.
    fn decide(&self, args: &[&str]) -> Value {
        let mut all = vec!["decisions"];
        all.extend_from_slice(args);
        all.extend_from_slice(&["--by", "session"]);
        serde_json::from_slice(&self.ok(&all).stdout).unwrap()
    }

    /// The arguments that raise a question in `raiser` to `recipient`.
    fn raising<'a>(raiser: &'a str, recipient: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec!["record", raiser, "--kind", "escalate"];
        args.extend_from_slice(&["--outcome", "escalated", "--subject", "question=q"]);
        args.extend_from_slice(&["--subject", "text=which one?", "--subject", recipient]);
        args.extend_from_slice(extra);
        args
    }

    /// Raise a question in `raiser` to the session `to`; its id.
    fn raise(&self, raiser: &str, to: &str) -> String {
        let recipient = format!("recipient=session:{to}");
        id_of(&self.decide(&Self::raising(raiser, &recipient, &[])))
    }

    /// Raise a question in `raiser` to a person, with its content; its id.
    fn raise_to_a_person(&self, raiser: &str) -> String {
        std::fs::write(self.ws.join("need.json"), NEED).unwrap();
        let basis = self.undecided(raiser, None);
        let need = ["--need-file", "need.json", "--basis", &basis];
        id_of(&self.decide(&Self::raising(raiser, "recipient=person:owner", &need)))
    }

    /// Record in `name` that it couldn't decide, about `on` when given; the
    /// reference another record cites it by.
    fn undecided(&self, name: &str, on: Option<&str>) -> String {
        let mut args = vec!["record", name, "--kind", "judgment", "--outcome", "settled"];
        args.extend_from_slice(&["--subject", "what=w", "--subject", "result=undecided"]);
        if let Some(on) = on {
            args.extend_from_slice(&["--basis", on]);
        }
        format!("{name}:{}", id_of(&self.decide(&args)))
    }

    /// Put `text` in the file `content`; the subject a question carries for
    /// it.
    fn content(&self, text: &str) -> String {
        use sha2::{Digest, Sha256};
        std::fs::write(self.ws.join("content"), text).unwrap();
        format!("packet=sha256:{}", hex::encode(Sha256::digest(text)))
    }

    /// Start `new` in the place of `old`.
    fn supersede(&self, new: &str, old: &str) {
        self.init(new, &["--continues", old, "--supersede"]);
    }

    /// The lines on `host`, without the token that only makes them unique.
    fn lines_on(&self, host: u8) -> Vec<Value> {
        parse(&std::fs::read_to_string(self.file(host)).unwrap_or_default())
    }

    /// The lines `change` added on host 1.
    fn added(&self, change: impl FnOnce()) -> Vec<Value> {
        let before = self.lines_on(1).len();
        change();
        self.lines_on(1).split_off(before)
    }
}

fn parse(text: &str) -> Vec<Value> {
    text.lines()
        .map(|l| {
            let mut line: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"));
            let token = line.as_object_mut().unwrap().remove("token");
            assert!(token.is_some_and(|t| t.is_string()), "{l}");
            line
        })
        .collect()
}

fn id_of(printed: &Value) -> String {
    printed["id"].as_str().unwrap().to_string()
}

/// The line for a change to a question of `session`.
fn question(session: Value) -> Value {
    json!({"kind": "question", "session": session})
}

/// [`question`], naming the sessions it was passed from and to.
fn passed(session: Value, from: &str, to: &str) -> Value {
    let (from, to) = (json!({"name": from}), json!({"name": to}));
    json!({"kind": "question", "session": session, "from": from, "to": to})
}

fn report(out: &Output) -> Value {
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["changes"].clone()
}

#[test]
fn each_step_leaves_one_line() {
    let h = Hosts::local();
    h.init("w", &[]);
    let line = json!({"kind": "step", "session": h.named("w")});
    let changes: [&[&str]; 4] = [
        &["next", "w", "--with-data", r#"{"go":"go"}"#],
        &["rewind", "w"],
        &["next", "w", "--to", "two"],
        &["cancel", "w"],
    ];
    for args in changes {
        let added = h.added(|| {
            h.ok(args);
        });
        assert_eq!(added, std::slice::from_ref(&line), "{args:?}");
    }
}

#[test]
fn a_session_made_leaves_one_line() {
    let h = Hosts::local();
    let added = h.added(|| h.init("w", &[]));
    assert_eq!(added, [json!({"kind": "session", "session": h.named("w")})]);
}

#[test]
fn a_link_leaves_a_line_naming_child_and_parent() {
    let h = Hosts::local();
    h.init("p", &[]);

    // Made and linked in one command: a line for each change.
    let added = h.added(|| h.init("c", &["--parent", "p"]));
    let (child, parent) = (h.named("c"), json!({"name": "p"}));
    assert_eq!(
        added,
        [
            json!({"kind": "session", "session": child}),
            json!({"kind": "session", "session": child, "parent": parent}),
        ]
    );

    h.init("d", &[]);
    let link = ["session", "link", "d", "--dispatched-by", "p"];
    let added = h.added(|| {
        h.ok(&link);
    });
    let line = json!({"kind": "session", "session": h.named("d"), "parent": parent});
    assert_eq!(added, [line]);

    // A link the session already holds changes nothing.
    assert!(h
        .added(|| {
            h.ok(&link);
        })
        .is_empty());
}

#[test]
fn a_link_to_a_session_this_host_does_not_know_leaves_a_line() {
    let h = Hosts::local();
    h.init("w", &[]);
    let added = h.added(|| {
        h.ok(&["session", "link", "w", "--dispatched-by", "elsewhere"]);
    });
    let line = json!({
        "kind": "session",
        "session": h.named("w"),
        "parent": {"name": "elsewhere"},
    });
    assert_eq!(added, [line]);
}

#[test]
fn a_session_moved_in_the_tree_leaves_a_line_naming_both_parents() {
    let h = Hosts::local();
    let old = h.open_anchor("old");
    let new = h.open_anchor("new");
    let id = "--harness-session=child";
    let by = format!("--dispatched-by={old}");
    h.ok(&["session", "anchor", "open", id, "--source=startup", &by]);
    let added = h.added(|| {
        h.ok(&["session", "link", "anchor-child", "--adopted-by", &new]);
    });
    let moved = json!({
        "kind": "session",
        "session": h.named("anchor-child"),
        "parent": {"name": new},
        "old_parent": {"name": old},
    });
    assert_eq!(
        added.iter().filter(|l| **l == moved).count(),
        1,
        "{added:?}"
    );
}

/// Two workspaces over one bucket, each with an anchor `anchor-lead`: the
/// one in the second, whose prefix this returns, and a namesake on host 1.
fn a_lead_in_another_workspace() -> (Hosts, String) {
    let h = Hosts::cloud();
    let other = h.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (id, source) = ("--harness-session=lead", "--source=startup");
    let open = ["session", "anchor", "open", id, source];
    let out = h.command(2, &open).current_dir(&other).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let keys = h.s3.as_ref().unwrap().keys();
    let key = keys.iter().find(|k| k.contains("/anchor-lead/")).unwrap();
    let prefix = key.split('/').next().unwrap().to_string();
    // It has an id, which a line that names the other must not carry.
    let namesake = h.open_anchor("lead");
    assert!(h.named(&namesake)["id"].is_string());
    (h, prefix)
}

#[test]
fn a_move_under_a_session_elsewhere_never_carries_a_namesakes_id() {
    let (h, elsewhere) = a_lead_in_another_workspace();
    h.open_anchor("old");
    let id = "--harness-session=child";
    let by = "--dispatched-by=anchor-old";
    h.ok(&["session", "anchor", "open", id, "--source=startup", by]);
    let to = format!("--new-prefix={elsewhere}");
    let added = h.added(|| {
        let (old, new) = ("--old=anchor-old", "--new=anchor-lead");
        let anchor = "--anchor=anchor-child";
        h.ok(&["session", "anchor", "correct", anchor, old, new, &to]);
    });
    let line = json!({
        "kind": "session",
        "session": h.named("anchor-child"),
        "parent": {"name": "anchor-lead"},
        "old_parent": {"name": "anchor-old"},
    });
    assert_eq!(added, [line]);
}

#[test]
fn a_link_to_a_session_elsewhere_never_carries_a_namesakes_id() {
    let (h, elsewhere) = a_lead_in_another_workspace();
    let at = format!("--dispatcher-prefix={elsewhere}");
    let added = h.added(|| {
        let id = "--harness-session=child";
        let by = "--dispatched-by=anchor-lead";
        h.ok(&["session", "anchor", "open", id, "--source=startup", by, &at]);
    });
    let child = h.named("anchor-child");
    assert_eq!(
        added,
        [
            json!({"kind": "session", "session": child}),
            json!({"kind": "session", "session": child, "parent": {"name": "anchor-lead"}}),
        ]
    );
}

/// This host keeps its copy of a session another host removed and made again
/// under the same name, and koto links to it without asking the bucket.
#[test]
fn a_line_never_carries_the_id_of_a_parent_that_was_replaced() {
    let h = Hosts::cloud();
    h.init("p", &[]);
    h.open_anchor("p");
    let stale = [h.named("p"), h.named("anchor-p")];
    let open = ["session", "anchor", "open", "--harness-session=p"];
    for name in ["p", "anchor-p"] {
        h.ok_on(2, &["status", name]);
        h.ok_on(2, &["session", "cleanup", name]);
    }
    h.ok_on(2, &["init", "p", "--template", "work.md"]);
    h.ok_on(2, &[&open[..], &["--source=startup"]].concat());
    assert_eq!(stale, [h.named("p"), h.named("anchor-p")]);

    let ways: [(&str, &str, &[&str]); 3] = [
        ("c1", "p", &["--parent", "p"]),
        ("c2", "p", &["--continues", "p", "--supersede"]),
        ("c3", "anchor-p", &[]),
    ];
    for (name, parent, extra) in ways {
        let mut args = vec!["init", name, "--template", "work.md"];
        args.extend_from_slice(extra);
        let mut cmd = h.command(1, &args);
        if extra.is_empty() {
            cmd.env("KOTO_ANCHOR", parent);
        }
        let added = h.added(|| {
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{out:?}");
        });
        let line = json!({"kind": "session", "session": h.named(name), "parent": {"name": parent}});
        let linked: Vec<_> = added.iter().filter(|l| l.get("parent").is_some()).collect();
        assert_eq!(linked, [&line], "{args:?}");
    }
}

#[test]
fn an_anchor_closed_leaves_one_line_and_its_staging_folder_none() {
    let h = Hosts::local();
    let anchor = h.open_anchor("a");
    let of = format!("--anchor={anchor}");
    h.ok(&["session", "anchor", "observe", &of, "--key=k1"]);
    let added = h.added(|| {
        let id = "--harness-session=a";
        h.ok(&["session", "anchor", "close", "--key=k1", id]);
    });
    // The close session is made, linked and written in a staging folder.
    let closed = json!({"kind": "session", "session": h.named(&anchor)});
    assert_eq!(added, [closed]);
    assert!(h.session_file(1, "anchor-a-closed", "").is_dir());
}

#[test]
fn a_link_taken_back_leaves_a_line_naming_the_old_parent() {
    let h = Hosts::cloud();
    h.init("v1", &[]);
    let ws = std::fs::canonicalize(&h.ws).unwrap();
    let s3 = h.s3.as_ref().unwrap();
    let relation = {
        use sha2::{Digest, Sha256};
        let hash = hex::encode(Sha256::digest(ws.to_string_lossy().as_bytes()));
        format!("{}/v2/ctx/koto/links/continues/v1", &hash[..16])
    };
    // The bucket refuses the relation once it is on this host's disk, so
    // koto takes it back.
    s3.fail("PUT", &relation, 403);
    let args = [
        "init",
        "v2",
        "--template",
        "work.md",
        "--continues",
        "v1",
        "--supersede",
    ];
    let old = json!({"name": "v1"});
    let added = h.added(|| {
        let out = h.command(1, &args).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
    });
    assert!(!h
        .session_file(1, "v2", "ctx/koto/links/continues/v1")
        .exists());
    let taken: Vec<_> = added.iter().filter(|l| l["old_parent"] == old).collect();
    assert_eq!(taken.len(), 1, "{added:?}");
    assert_eq!(taken[0]["session"]["name"], "v2");
    assert!(taken[0].get("parent").is_none());
}

#[test]
fn context_and_check_results_leave_no_line() {
    let h = Hosts::local();
    std::fs::write(h.ws.join("place"), h.file(1).display().to_string()).unwrap();
    h.ok(&["init", "w", "--template", "looks.md"]);
    h.step("w");
    std::fs::write(h.ws.join("note"), "text").unwrap();
    let evaluated = || h.log(1, "w").matches("\"gate_evaluated\"").count();
    let checks = evaluated();
    let added = h.added(|| {
        h.ok(&["context", "add", "w", "note.md", "--from-file", "note"]);
        h.ok(&["context", "get", "w", "note.md"]);
        h.ok(&["next", "w"]);
        h.ok(&["status", "w"]);
    });
    assert!(evaluated() > checks, "the check ran and was recorded");
    assert_eq!(added, [] as [Value; 0]);
}

#[test]
fn the_line_is_there_while_the_command_still_runs() {
    let h = Hosts::local();
    std::fs::write(h.ws.join("place"), h.file(1).display().to_string()).unwrap();
    h.ok(&["init", "w", "--template", "looks.md"]);
    h.step("w");
    let seen = parse(&std::fs::read_to_string(h.ws.join("seen")).unwrap());
    let line = json!({"kind": "step", "session": h.named("w")});
    assert_eq!(seen.last(), Some(&line));
}

#[test]
fn a_pull_leaves_no_line_for_a_step_or_a_link() {
    let h = Hosts::cloud();
    h.init("p", &[]);
    h.init("w", &["--dispatched-by", "p"]);
    // Host 2 gets the session, so what follows is news to a copy it holds.
    h.ok_on(2, &["status", "w"]);
    assert!(h.log(2, "w").contains("\"to\":\"one\""), "the copy came");
    h.step("w");
    h.ok(&["session", "link", "w", "--dispatched-by", "q"]);
    assert!(h.lines_on(1).len() >= 5, "the changes left lines on host 1");

    h.ok_on(2, &["status", "w"]);
    for peer in ["p", "q"] {
        let key = format!("koto/links/dispatched-by/{peer}");
        h.ok_on(2, &["context", "get", "w", &key]);
    }
    assert!(h.log(2, "w").contains("\"to\":\"two\""), "the step came");
    for peer in ["p", "q"] {
        let link = format!("ctx/koto/links/dispatched-by/{peer}");
        assert!(h.session_file(2, "w", &link).exists(), "{peer}");
    }
    assert_eq!(h.lines_on(2), [] as [Value; 0]);
}

#[test]
fn a_cloud_step_leaves_its_line_before_the_upload() {
    let h = Hosts::cloud();
    h.init("w", &[]);
    let line = json!({"kind": "step", "session": h.named("w")});
    let s3 = h.s3.as_ref().unwrap();
    // The bucket refuses every write, so the command fails after its step is
    // on this host's disk.
    s3.fail_writes(403);
    let added = h.added(|| {
        let args = ["next", "w", "--with-data", r#"{"go":"go"}"#];
        let out = h.command(1, &args).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
    });
    assert!(h.log(1, "w").contains("\"to\":\"two\""));
    assert_eq!(added, [line]);
}

#[test]
fn a_file_that_cannot_be_written_is_one_warning() {
    let h = Hosts::local();
    h.init("p", &[]);
    std::fs::remove_file(h.file(1)).unwrap();
    std::fs::create_dir(h.file(1)).unwrap();
    // Three changes: the session made and two links.
    let args = [
        "init",
        "c",
        "--template",
        "work.md",
        "--parent",
        "p",
        "--dispatched-by",
        "p",
    ];
    let out = h.ok(&args);
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed["state"], "one", "{printed}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches(FILE).count(), 1, "{stderr}");
    assert_eq!(stderr.matches("warning:").count(), 1, "{stderr}");
}

#[test]
fn commands_writing_at_once_leave_whole_lines() {
    let h = Hosts::local();
    let names: Vec<String> = (0..8).map(|i| format!("w{i}")).collect();
    let running: Vec<_> = names
        .iter()
        .map(|n| {
            h.command(1, &["init", n, "--template", "work.md"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in running {
        assert!(child.wait().unwrap().success());
    }
    let mut made: Vec<_> = h
        .lines_on(1)
        .iter()
        .map(|l| l["session"]["name"].as_str().unwrap().to_string())
        .collect();
    made.sort();
    assert_eq!(made, names);
}

#[test]
fn session_dir_gives_the_place_the_format_and_every_kind_written() {
    let h = Hosts::local();
    let place = |h: &Hosts| report(&h.ok(&["session", "dir", "--json"]));
    let said = place(&h);
    assert_eq!(said["path"], h.file(1).display().to_string());
    assert_eq!(said["format"], 1);
    assert_eq!(said["kinds"], json!(["step", "session", "question"]));
    assert!(!h.file(1).exists(), "asking creates nothing");

    h.init("p", &[]);
    h.init("w", &["--parent", "p"]);
    h.step("w");
    h.raise("w", "p");
    let kinds = said["kinds"].as_array().unwrap();
    let written = h.lines_on(1);
    for line in &written {
        assert!(kinds.contains(&line["kind"]), "{line} isn't in {kinds:?}");
    }
    for kind in kinds {
        assert!(written.iter().any(|l| l["kind"] == *kind), "{kind}");
    }
}

#[test]
fn a_store_moved_by_koto_sessions_base_keeps_the_file_inside_it() {
    let h = Hosts::local();
    let base = h.root.join("base");
    std::fs::create_dir_all(&base).unwrap();
    let run = |args: &[&str]| {
        let mut cmd = h.command(1, args);
        cmd.env("KOTO_SESSIONS_BASE", Path::new(&base));
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        out
    };
    run(&["init", "w", "--template", "work.md"]);
    let place = report(&run(&["session", "dir", "--json"]));
    assert_eq!(place["path"], base.join(FILE).display().to_string());
    let lines = parse(&std::fs::read_to_string(base.join(FILE)).unwrap());
    assert_eq!(lines.len(), 1);
    assert!(!h.file(1).exists());
    // The file isn't read as a session.
    let listed: Value = serde_json::from_slice(&run(&["session", "list"]).stdout).unwrap();
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
}

const NEED: &str = r#"{"need_kind": "ask", "context": "c", "problem": "p", "options": [
    {"label": "yes", "meaning": "confirmed", "reason": "r"},
    {"label": "no", "meaning": "declined", "reason": "r"}]}"#;

/// The content a question needs before it can be passed to a person.
const ASK: &str = r#"{"context": "c", "problem": "p", "question": "q?", "options": [
    {"label": "yes", "description": "d", "reason": "r"},
    {"label": "no", "description": "d", "reason": "r"}]}"#;

const GO: &str = r#"{"go":"go"}"#;

/// `w` raises to `m`, and nobody is above either, so nothing is copied.
fn asker() -> Hosts {
    let h = Hosts::local();
    h.init("w", &[]);
    h.init("m", &[]);
    h
}

/// `w` below `mid` below `top`.
fn three_levels(h: &Hosts) {
    h.init("top", &[]);
    h.init("mid", &["--dispatched-by", "top"]);
    h.init("w", &["--dispatched-by", "mid"]);
}

/// `name` as a line for a copy in it gives it: under the cloud backend the
/// copy is in the bucket, and whose id the name has there isn't known here.
fn receiving(h: &Hosts, name: &str) -> Value {
    match h.s3 {
        None => h.named(name),
        Some(_) => json!({"name": name}),
    }
}

#[test]
fn a_question_raised_leaves_a_line() {
    let h = asker();
    let added = h.added(|| {
        h.raise("w", "m");
    });
    assert_eq!(added, [question(h.named("w"))]);
}

/// The content is a change of its own, stored after its question.
#[test]
fn a_questions_content_leaves_a_line() {
    let h = asker();
    let packet = h.content("the whole question");
    let raising = Hosts::raising("w", "recipient=session:m", &["--subject", &packet]);
    let id = id_of(&h.decide(&raising));
    let write = [
        "decisions",
        "content",
        "write",
        "w",
        &id,
        "--file",
        "content",
    ];
    let added = h.added(|| {
        h.ok(&write);
    });
    assert_eq!(added, [question(h.named("w"))]);

    // Content is written once, so a second write changes nothing.
    let again = h.added(|| {
        let out = h.command(1, &write).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
    });
    assert_eq!(again, [] as [Value; 0]);

    // One command that stores both leaves both lines.
    let added = h.added(|| {
        h.raise_to_a_person("w");
    });
    let line = question(h.named("w"));
    assert_eq!(added, [line.clone(), line]);
}

/// Whoever acted, and whatever they did, the line is the raise's own.
#[test]
fn every_end_of_a_question_leaves_the_line_its_raise_left() {
    let h = asker();
    let line = question(h.named("w"));
    let basis = h.undecided("w", None);
    let settle = ["--outcome", "settled", "--basis", &basis, "--text", "x"];
    let withdraw = ["--outcome", "withdrawn", "--reason", "r"];
    let ends: [(&str, &str, &[&str]); 5] = [
        ("answer", "m", &["--text", "this one"]),
        ("answer", "w", &withdraw),
        ("answer", "w", &settle),
        ("moot", "w", &["--reason", "r"]),
        ("reverse", "w", &["--reason", "r"]),
    ];
    for (verb, by, extra) in ends {
        let mut id = String::new();
        let raised = h.added(|| id = h.raise("w", "m"));
        assert_eq!(raised, std::slice::from_ref(&line));
        let mut args = vec![verb, "w", &id, "--in", by];
        args.extend_from_slice(extra);
        let added = h.added(|| {
            h.decide(&args);
        });
        assert_eq!(added, std::slice::from_ref(&line), "{args:?}");
    }
    let file = std::fs::read_to_string(h.file(1)).unwrap();
    assert!(!file.contains("answer"), "{file}");
}

/// The top session settles what was asked of a person from their own words.
#[test]
fn a_question_settled_on_intent_leaves_a_line_like_any_other() {
    let h = asker();
    let id = h.raise_to_a_person("w");
    let words = ["--words", "ship it", "--source-link", "https://e.invalid/1"];
    let settle = ["settle-on-intent", "w", &id, "--in", "w"];
    let added = h.added(|| {
        h.decide(&[&settle[..], &words].concat());
    });
    assert_eq!(added, [question(h.named("w"))]);
}

#[test]
fn a_withdrawal_taken_back_leaves_a_line_for_its_question() {
    let h = asker();
    h.init("r", &["--dispatched-by", "m"]);
    let id = h.raise("r", "m");
    let moot = id_of(&h.decide(&["moot", "r", &id, "--in", "m", "--reason", "r"]));
    let added = h.added(|| {
        h.decide(&["reverse", "m", &moot, "--in", "m", "--reason", "r"]);
    });
    // The withdrawal is `m`'s own record; the question it closed is `r`'s.
    assert_eq!(added, [question(h.named("r"))]);
}

/// A finished session whose name went to a new one keeps its questions under
/// the name it was moved to; what it stored still holds the old one.
#[test]
fn a_change_taken_back_after_a_move_aside_names_the_session_moved() {
    let h = Hosts::local();
    h.init("p", &[]);
    h.init("w", &["--dispatched-by", "p"]);
    let id = h.raise("w", "p");
    // Only a session with no open question is moved aside.
    let withdrawn = id_of(&h.decide(&["moot", "w", &id, "--in", "w", "--reason", "r"]));
    let raiser = h.named("w");
    h.ok(&["cancel", "w"]);
    h.init("w", &["--replace-terminal", "--dispatched-by", "p"]);
    let moved = h.named("w_r1");
    assert_eq!(moved["id"], raiser["id"]);
    assert_ne!(h.named("w")["id"], raiser["id"]);
    // The withdrawal, and then the question itself.
    for record in [&withdrawn, &id] {
        let added = h.added(|| {
            h.decide(&["reverse", "w_r1", record, "--in", "p", "--reason", "r"]);
        });
        assert_eq!(added, [question(moved.clone())], "{record}");
    }
}

/// `m`, below `top`, may take back a question of `w`, and host 2 holds
/// nothing of `w`; the question's id.
fn asked_from_another_host(h: &Hosts) -> String {
    h.init("top", &[]);
    h.init("m", &["--dispatched-by", "top"]);
    h.init("w", &[]);
    // Above `w` is a session koto can't find, so `m` may take it back.
    h.ok(&["session", "link", "w", "--dispatched-by", "elsewhere"]);
    let id = h.raise("w", "m");
    h.ok_on(2, &["status", "m"]);
    // And the link that says who gets the copies.
    let above = "koto/links/dispatched-by/top";
    h.ok_on(2, &["context", "get", "m", above]);
    id
}

/// `m` takes question `id` of `w` back.
fn taking_back(id: &str) -> [&str; 10] {
    let [d, r, w, i, m] = ["decisions", "reverse", "w", "--in", "m"];
    [d, r, w, id, i, m, "--reason", "r", "--by", "session"]
}

/// The bucket's objects of reversals: `m`'s own, and the copies in `top`.
fn reversals(s3: &FakeS3, id: &str) -> [Vec<String>; 2] {
    let holding = |of: &str| {
        let mut keys = s3.keys();
        keys.retain(|k| k.contains(of));
        keys
    };
    let copied = |k: &String| {
        let bytes = s3.object(k).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        text.contains("reversed") && text.contains(id)
    };
    let mut copies = holding("/top/ctx/koto/children/");
    copies.retain(copied);
    [holding("/m/ctx/koto/aimed/"), copies]
}

/// The requests from the one that stored `key` on that ask for what `w` holds.
fn asked_of_w_after(s3: &FakeS3, key: &str) -> Vec<String> {
    let requests = s3.requests();
    let stored = |r: &fake_s3::Request| r.method == "PUT" && r.key == key;
    let put = requests.iter().position(stored).unwrap();
    requests[put..]
        .iter()
        .map(|r| format!("{} {} {:?}", r.method, r.key, r.list_prefix))
        .filter(|r| r.contains("/w/"))
        .collect()
}

/// This host holds nothing of the session whose question is taken back, and
/// other writers wait on the lock while the line is written. The command
/// stops once the lock is released, before it looks for other reversals.
#[test]
fn a_question_taken_back_on_another_host_leaves_its_line_with_no_read_under_the_lock() {
    let h = Hosts::cloud();
    let id = asked_from_another_host(&h);
    let s3 = h.s3.as_ref().unwrap();
    s3.clear_requests();
    let out = h
        .command(2, &taking_back(&id))
        .env("KOTO_TEST_DECISION_FAULT", "after-publish")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{out:?}");
    assert!(!h.session_file(2, "w", "").exists());
    assert_eq!(h.lines_on(2), [question(h.named("w"))]);
    let [own, copies] = reversals(s3, &id);
    assert_eq!((own.len(), copies.len()), (1, 0), "{own:?} {copies:?}");
    assert_eq!(asked_of_w_after(s3, &own[0]), [] as [String; 0]);

    // The next writer in `m` sends the copy it finds owed under the lock.
    s3.clear_requests();
    let judge = ["decisions", "record", "m", "--kind", "judgment"];
    let what = ["--outcome", "settled", "--subject", "what=x"];
    let who = ["--subject", "result=undecided", "--by", "session"];
    h.ok_on(2, &[&judge[..], &what, &who].concat());
    let [_, copies] = reversals(s3, &id);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(asked_of_w_after(s3, &copies[0]), [] as [String; 0]);
    assert_eq!(h.lines_on(2), [question(h.named("w"))]);
}

/// The copy in `top` doesn't say that it is about a question, and this host
/// can't tell. The command prints what it prints on a host that can.
#[test]
fn a_copy_of_a_question_taken_back_on_another_host_leaves_no_line() {
    let taken_back = |host: u8| {
        let h = Hosts::cloud();
        let id = asked_from_another_host(&h);
        let before = h.lines_on(host).len();
        let out = h.ok_on(host, &taking_back(&id));
        let [own, copies] = reversals(h.s3.as_ref().unwrap(), &id);
        assert_eq!((own.len(), copies.len()), (1, 1), "{own:?} {copies:?}");
        assert_eq!(h.session_file(host, "w", "").exists(), host == 1);
        let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
        let fields: Vec<String> = printed.as_object().unwrap().keys().cloned().collect();
        let result = json!([printed["status"], printed["session"], printed["id"], fields]);
        let warned = String::from_utf8(out.stderr).unwrap();
        let lines = h.lines_on(host).split_off(before);
        let own_line = question(h.named("w"));
        let more = lines.strip_prefix(&[own_line][..]).unwrap().to_vec();
        (result, warned, more)
    };
    let (result, warned, more) = taken_back(2);
    assert_eq!(more, [] as [Value; 0]);
    let (result_here, warned_here, more_here) = taken_back(1);
    assert_eq!(more_here, [question(json!({"name": "top"}))]);
    assert_eq!((result, warned), (result_here, warned_here));
}

#[test]
fn a_question_passed_between_sessions_leaves_a_line_naming_both() {
    let h = asker();
    h.init("top", &[]);
    h.ok(&["session", "link", "m", "--dispatched-by", "top"]);
    let id = h.raise("w", "m");
    let added = h.added(|| {
        h.decide(&["readdress", "w", &id, "--in", "m", "--to", "session:top"]);
    });
    // `m`'s own record of the pass is copied to the session above it.
    let pass = passed(h.named("w"), "m", "top");
    assert_eq!(added, [pass, question(h.named("top"))]);
}

/// The raiser may pass its question on too, and it isn't the one that had it.
#[test]
fn a_question_its_raiser_passes_on_names_the_session_that_had_it() {
    let h = asker();
    h.init("top", &[]);
    h.ok(&["session", "link", "w", "--dispatched-by", "top"]);
    let id = h.raise("w", "m");
    let added = h.added(|| {
        h.decide(&["readdress", "w", &id, "--in", "w", "--to", "session:top"]);
    });
    let pass = passed(h.named("w"), "m", "top");
    assert_eq!(added, [pass, question(h.named("top"))]);
}

/// The line for a question taken from a person is the one its raise left.
#[test]
fn a_question_taken_from_a_person_leaves_a_line_like_any_other() {
    let h = asker();
    h.init("top", &[]);
    h.ok(&["session", "link", "w", "--dispatched-by", "top"]);
    let own = h.undecided("w", None);
    let packet = h.content("the whole question");
    let more = ["--subject", &packet, "--basis", &own];
    let id = id_of(&h.decide(&Hosts::raising("w", "recipient=person:owner", &more)));
    let added = h.added(|| {
        h.decide(&["readdress", "w", &id, "--in", "w", "--to", "session:top"]);
    });
    assert_eq!(added, [question(h.named("w")), question(h.named("top"))]);
}

/// A line with one name missing would say that a person is asked.
#[test]
fn a_question_passed_to_a_person_leaves_a_line_like_any_other() {
    let h = asker();
    let packet = h.content(ASK);
    let raising = Hosts::raising("w", "recipient=session:m", &["--subject", &packet]);
    let id = id_of(&h.decide(&raising));
    h.ok(&[
        "decisions",
        "content",
        "write",
        "w",
        &id,
        "--file",
        "content",
    ]);
    // From the session it waited on, and then from a person.
    for (by, to) in [("m", "person:owner"), ("w", "person:other")] {
        let own = h.undecided(by, Some(&format!("w:{id}")));
        let added = h.added(|| {
            h.decide(&[
                "readdress",
                "w",
                &id,
                "--in",
                by,
                "--to",
                to,
                "--basis",
                &own,
            ]);
        });
        assert_eq!(added, [question(h.named("w"))], "{to}");
    }
}

#[test]
fn a_question_carried_to_a_successor_leaves_a_line_naming_both() {
    let h = Hosts::local();
    h.init("lane", &[]);
    h.init("w", &["--dispatched-by", "lane"]);
    let id = h.raise("w", "lane");
    h.supersede("lane2", "lane");
    let carry = ["carry", "w", &id, "--in", "w", "--to", "session:lane2"];
    let mut record = String::new();
    let added = h.added(|| {
        record = id_of(&h.decide(&[&carry[..], &["--reason", "r"]].concat()));
    });
    let line = passed(h.named("w"), "lane", "lane2");
    assert_eq!(added[0], line, "{added:?}");
    assert!(!added[1..].contains(&line), "{added:?}");

    // The line for a carry taken back names no pass.
    let added = h.added(|| {
        h.decide(&["reverse", "w", &record, "--in", "w", "--reason", "r"]);
    });
    assert_eq!(added[0], question(h.named("w")), "{added:?}");
}

#[test]
fn a_question_taken_over_or_dismissed_leaves_a_line_for_each_it_changes() {
    for verb in ["inherit", "dismiss"] {
        let h = Hosts::local();
        h.init("p", &[]);
        h.init("w", &["--dispatched-by", "p"]);
        let id = h.raise("w", "p");
        let raiser = h.named("w");
        let identity = format!("{}/{id}", raiser["id"].as_str().unwrap());
        h.ok(&["cancel", "w"]);
        let mut args = vec![verb, &identity, "--in", "p"];
        if verb == "dismiss" {
            args.extend_from_slice(&["--disposition", "obsolete", "--reason", "r"]);
        }
        let added = h.added(|| {
            h.decide(&args);
        });
        // Taken over, it is raised again in `p` and closed in `w`.
        let mut want = vec![question(raiser)];
        if verb == "inherit" {
            want.insert(0, question(h.named("p")));
        }
        assert_eq!(added, want, "{verb}");
        // Run again, it prints what it did and changes nothing.
        let again = h.added(|| {
            h.decide(&args);
        });
        assert_eq!(again, [] as [Value; 0], "{verb} again");
    }
}

#[test]
fn a_copy_to_the_session_above_leaves_a_line_naming_it() {
    for h in [Hosts::local(), Hosts::cloud()] {
        three_levels(&h);
        let lines = [question(h.named("w")), question(receiving(&h, "mid"))];
        let mut id = String::new();
        let added = h.added(|| id = h.raise("w", "mid"));
        assert_eq!(added, lines);
        // The copy of its end leaves what the copy of its raise left.
        let withdraw = ["answer", "w", &id, "--in", "w", "--outcome", "withdrawn"];
        let added = h.added(|| {
            h.decide(&[&withdraw[..], &["--reason", "r"]].concat());
        });
        assert_eq!(added, lines);
    }
}

/// The command stops as a killed one would once the question is stored, so
/// its line was there while it ran, and its copy waits for the next command.
#[test]
fn a_line_is_there_before_the_copy_and_a_late_copy_leaves_its_own() {
    for h in [Hosts::local(), Hosts::cloud()] {
        three_levels(&h);
        let raising = Hosts::raising("w", "recipient=session:mid", &["--by", "session"]);
        let added = h.added(|| {
            let out = h
                .command(1, &[&["decisions"], &raising[..]].concat())
                .env("KOTO_TEST_DECISION_FAULT", "after-publish")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(86), "{out:?}");
        });
        assert_eq!(added, [question(h.named("w"))]);

        let late = h.added(|| {
            h.undecided("w", None);
        });
        assert_eq!(late, [question(receiving(&h, "mid"))]);
    }
}

const FINISH: [&str; 5] = ["next", "mid", "--with-data", GO, "--no-cleanup"];

/// The `question` lines among `lines`.
fn questions(mut lines: Vec<Value>) -> Vec<Value> {
    lines.retain(|l| l["kind"] == "question");
    lines
}

/// The line for a question `mid` held, carried up to `above`.
fn carried(above: Value) -> Value {
    json!({"kind": "question", "session": above, "from": {"name": "mid"}})
}

/// `mid`'s end takes what it holds up to `top`.
#[test]
fn a_question_carried_up_leaves_a_line_naming_both_sessions() {
    for h in [Hosts::local(), Hosts::cloud()] {
        three_levels(&h);
        h.raise("w", "mid");
        // Carried up as well, and no question.
        h.undecided("w", None);
        h.step("mid");
        let added = questions(h.added(|| {
            h.ok(&FINISH);
        }));
        let line = carried(receiving(&h, "top"));
        assert_eq!(added, [line], "cloud: {}", h.s3.is_some());
    }
}

#[test]
fn a_question_carried_up_again_leaves_no_second_line() {
    let h = Hosts::local();
    three_levels(&h);
    h.raise("w", "mid");
    h.step("mid");
    h.ok(&FINISH);
    let mark = h.session_file(1, "mid", "ctx/koto/children-carried");
    std::fs::remove_file(&mark).unwrap();
    let line = carried(h.named("top"));
    let again = h.added(|| {
        h.command(1, &["session", "ensure", "--owner-ended", "."])
            .output()
            .unwrap();
    });
    assert!(mark.exists(), "nothing was carried again");
    assert!(!again.contains(&line), "{again:?}");
}

/// The bucket refuses the note in `mid` of what it carried, and `top` has the
/// copy all the same.
#[test]
fn a_question_carried_up_without_a_mark_leaves_its_line() {
    let h = Hosts::cloud();
    three_levels(&h);
    h.raise("w", "mid");
    h.step("mid");
    let s3 = h.s3.as_ref().unwrap();
    let state = "/mid/koto-mid.state.jsonl";
    let keys = s3.keys();
    let home = keys.iter().find_map(|k| k.strip_suffix(state)).unwrap();
    let mark = format!("{home}/mid/ctx/koto/children-carried");
    s3.fail("PUT", &mark, 403);
    let added = questions(h.added(|| {
        let out = h.command(1, &FINISH).output().unwrap();
        let printed = String::from_utf8(out.stdout).unwrap();
        assert!(printed.contains("koto/children-carried"), "{printed}");
    }));
    assert_eq!(added, [carried(json!({"name": "top"}))]);
    assert!(!s3.keys().contains(&mark));
}

#[test]
fn a_question_copied_to_a_successor_leaves_a_line_naming_it() {
    for h in [Hosts::local(), Hosts::cloud()] {
        three_levels(&h);
        h.raise("w", "mid");
        let added = questions(h.added(|| h.supersede("mid2", "mid")));
        let named: Vec<_> = added.iter().map(|l| &l["session"]).collect();
        assert_eq!(named, [&receiving(&h, "mid2")], "{added:?}");
        assert_eq!(added[0]["from"], json!({"name": "mid"}), "{added:?}");
    }
}

#[test]
fn a_record_that_is_no_question_leaves_no_line() {
    for h in [Hosts::local(), Hosts::cloud()] {
        three_levels(&h);
        let packet = h.content("text");
        let added = h.added(|| {
            let judged = h.undecided("w", None);
            let id = judged.strip_prefix("w:").unwrap();
            h.decide(&["reverse", "w", id, "--in", "w", "--reason", "r"]);
            // An escalation koto takes no answer to: its recipient has no type.
            let untyped = Hosts::raising("w", "recipient=somebody", &["--subject", &packet]);
            let id = id_of(&h.decide(&untyped));
            let write = ["decisions", "content", "write", "w", &id];
            h.ok(&[&write[..], &["--file", "content"]].concat());
        });
        assert_eq!(added, [] as [Value; 0]);
    }
}

#[test]
fn a_question_the_bucket_refused_leaves_no_line() {
    let h = Hosts::cloud();
    h.init("w", &[]);
    h.s3.as_ref().unwrap().fail_writes(403);
    let raising = Hosts::raising("w", "recipient=session:m", &["--by", "session"]);
    let added = h.added(|| {
        let args = [&["decisions"], &raising[..]].concat();
        let out = h.command(1, &args).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        let refused: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(refused["code"], "decision_write_failed", "{refused}");
    });
    let stored = h.session_file(1, "w", "ctx/koto/decisions/000000000001");
    assert!(!stored.exists());
    assert_eq!(added, [] as [Value; 0]);
}

#[test]
fn a_pull_leaves_no_line_for_a_question() {
    let h = Hosts::cloud();
    h.init("m", &[]);
    h.init("w", &[]);
    // Host 2 gets the session, so the question is news to a copy it holds.
    h.ok_on(2, &["status", "w"]);
    let id = h.raise("w", "m");
    assert_eq!(h.lines_on(1).last(), Some(&question(h.named("w"))));
    h.ok_on(2, &["decisions", "show", "w", &id]);
    // Reads leave a question's file in the bucket; this takes all of `w`.
    h.ok_on(2, &["session", "resolve", "w", "--keep", "remote"]);
    let pulled = h.session_file(2, "w", &format!("ctx/koto/decisions/{id}"));
    assert!(pulled.exists(), "the question came");
    assert_eq!(h.lines_on(2), [] as [Value; 0]);
}

#[test]
fn a_question_whose_lines_cannot_be_written_is_one_warning() {
    let h = asker();
    std::fs::write(h.ws.join("need.json"), NEED).unwrap();
    let basis = h.undecided("w", None);
    let _ = std::fs::remove_file(h.file(1));
    std::fs::create_dir(h.file(1)).unwrap();
    // Two changes: the question and its content.
    let need = ["--need-file", "need.json", "--basis", &basis];
    let mut args = vec!["decisions"];
    args.extend(Hosts::raising("w", "recipient=person:owner", &need));
    args.extend(["--by", "session"]);
    let out = h.ok(&args);
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed["decision"]["kind"], "escalate", "{printed}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches(FILE).count(), 1, "{stderr}");
    assert_eq!(stderr.matches("warning:").count(), 1, "{stderr}");
}
