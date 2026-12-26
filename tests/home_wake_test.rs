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
    assert_eq!(said["kinds"], json!(["step", "session"]));
    assert!(!h.file(1).exists(), "asking creates nothing");

    h.init("p", &[]);
    h.init("w", &["--parent", "p"]);
    h.step("w");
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
