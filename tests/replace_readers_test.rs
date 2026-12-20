//! How every koto command reads a replaced session (DESIGN-session-replace.md,
//! the readers' release). Nothing in koto writes a replace yet, so each test
//! builds the pair by hand on the local backend, the way a replace leaves
//! it:
//!
//! - the sealed source, moved aside to `<name>_r<k>`: its log ends in a
//!   `session_superseded` line with `replaced: true`, `place`, `root`,
//!   `attempt` and `package`, and its context holds `koto/packs/replaced`;
//! - the successor at `<name>`, with a fresh session id, the source's
//!   context copied whole, a header whose `absorbed` lists the source's id
//!   and whose `root` names the place the name was first created, and a
//!   `session_absorbed` event after the source's lines.
//!
//! Every koto process runs under a scratch `HOME`, `KOTO_HOME`,
//! `KOTO_WORKFLOWS_DIR` and `XDG_CACHE_HOME` inside the test's temporary
//! directory, with every inherited `KOTO_*` variable removed, so nothing
//! reaches the real store, the real Claude projects folder or a bucket.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: replace-test
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## done

Done.
"#;

const PACKAGE: &str = "sha256:7d1a5c0e9b3f4a2d8c6e1f0b9a7d5c3e1f2a4b6c8d0e2f4a6b8c0d2e4f6a8b0c";
const PREFIX: &str = "local";

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    koto_home: PathBuf,
    workflows: PathBuf,
    cache: PathBuf,
    work: PathBuf,
    template: PathBuf,
}

/// One hand-made replace: the names and ids on each side.
#[derive(Debug, Clone)]
struct Replaced {
    /// The name the successor kept.
    name: String,
    /// Where the sealed source was moved.
    sealed: String,
    /// The source's session id, now absorbed.
    old_id: String,
    /// The successor's session id.
    new_id: String,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let workflows = root.join("workflows");
        let cache = root.join("cache");
        let work = root.join("work");
        for d in [&home, &koto_home, &workflows, &cache, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("replace-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            workflows,
            cache,
            work,
            template,
        };
        env.assert_scratch_store();
        env
    }

    /// koto resolves its store to this test's `KOTO_HOME`, inside its own
    /// temporary directory, so no command here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self.cmd().args(["session", "dir"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(resolved, self.koto_home);
        assert!(resolved.starts_with(&self.root));
        assert!(self.workflows.starts_with(&self.root));
    }

    fn cmd(&self) -> Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.work)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("KOTO_WORKFLOWS_DIR", &self.workflows)
            .env("XDG_CACHE_HOME", &self.cache)
            .timeout(Duration::from_secs(60));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.ok(args);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "koto {args:?} printed no JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.koto_home.join("sessions").join(name)
    }

    fn log(&self, name: &str) -> PathBuf {
        self.dir(name).join(format!("koto-{name}.state.jsonl"))
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    fn header(&self, name: &str) -> Value {
        let text = std::fs::read_to_string(self.log(name)).unwrap();
        serde_json::from_str(text.lines().next().unwrap()).unwrap()
    }

    fn set_header(&self, name: &str, header: &Value) {
        let text = std::fs::read_to_string(self.log(name)).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        lines[0] = serde_json::to_string(header).unwrap();
        std::fs::write(self.log(name), lines.join("\n") + "\n").unwrap();
    }

    fn id(&self, name: &str) -> String {
        self.header(name)["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn last_seq(&self, name: &str) -> u64 {
        let text = std::fs::read_to_string(self.log(name)).unwrap();
        text.lines()
            .skip(1)
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v["seq"].as_u64())
            .max()
            .unwrap_or(0)
    }

    fn append_event(&self, name: &str, kind: &str, payload: Value) {
        let seq = self.last_seq(name) + 1;
        let line = json!({
            "seq": seq,
            "timestamp": "2026-12-19T08:00:00.000Z",
            "type": kind,
            "payload": payload,
        });
        let mut text = std::fs::read_to_string(self.log(name)).unwrap();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&serde_json::to_string(&line).unwrap());
        text.push('\n');
        std::fs::write(self.log(name), text).unwrap();
    }

    /// Record a session-decided judgment in `name`; returns its id.
    fn judgment(&self, name: &str, what: &str) -> String {
        let v = self.json(&[
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            &format!("what={what}"),
            "--by",
            "session",
            "--reason",
            "r",
        ]);
        v["decision"]["id"].as_str().unwrap().to_string()
    }

    /// Raise a question in `name` addressed to session `to`; returns its id.
    fn ask(&self, name: &str, to: &str) -> String {
        let v = self.json(&[
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which one",
            "--subject",
            "text=which one",
            "--subject",
            &format!("recipient=session:{to}"),
            "--by",
            "session",
            "--reason",
            "r",
        ]);
        v["decision"]["id"].as_str().unwrap().to_string()
    }

    /// What `koto decisions list --format v1` says of `name`'s entries.
    fn listed(&self, name: &str) -> Vec<Value> {
        let v = self.json(&["decisions", "list", name, "--format", "v1"]);
        v["decisions"].as_array().cloned().unwrap_or_default()
    }

    /// Replace `name` by hand, the way the design's local backend leaves
    /// it, moving the sealed source to `<name>_r<k>`.
    fn replace(&self, name: &str, k: u32) -> Replaced {
        let sealed = format!("{name}_r{k}");
        let old_id = self.id(name);
        let new_id = uuid_like(k);
        let through = self.last_seq(name);
        let old_header = self.header(name);

        // The source moves aside, with its identity rewritten to the new
        // name the way local relocate rewrites it.
        copy_dir(&self.dir(name), &self.dir(&sealed));
        std::fs::rename(
            self.dir(&sealed).join(format!("koto-{name}.state.jsonl")),
            self.log(&sealed),
        )
        .unwrap();
        let mut h = self.header(&sealed);
        h["workflow"] = json!(sealed);
        self.set_header(&sealed, &h);

        let root = old_header
            .get("root")
            .cloned()
            .unwrap_or(json!({"prefix": PREFIX, "name": name}));
        let place = json!({"prefix": PREFIX, "name": name});
        self.append_event(
            &sealed,
            "session_superseded",
            json!({
                "by": name,
                "by_session_id": new_id,
                "actor": {},
                "at": "2026-12-19T08:00:00.000Z",
                "replaced": true,
                "place": place,
                "root": root,
                "attempt": "4a3b2c1d-0000-4000-8000-00000000000a",
                "package": PACKAGE,
            }),
        );
        let packs = self.dir(&sealed).join("ctx/koto/packs");
        std::fs::create_dir_all(&packs).unwrap();
        std::fs::write(packs.join("replaced"), "{}").unwrap();

        // The successor keeps the name and everything in it, with a new id.
        let mut absorbed = old_header
            .get("absorbed")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let entry = json!({
            "name": name,
            "session_id": old_id,
            "kind": "replaced",
            "from": old_header["created_at"],
            "until": "2026-12-19T08:00:00.000Z",
            "through_seq": through,
            "package": PACKAGE,
        });
        absorbed.push(entry.clone());
        let mut h = old_header.clone();
        h["session_id"] = json!(new_id);
        h["absorbed"] = json!(absorbed);
        h["root"] = root;
        self.set_header(name, &h);
        let mut event = entry;
        event["from_workspace"] = json!("");
        event["from_execution_dir"] = json!(self.work);
        event["command_environment"] = json!({});
        self.append_event(name, "session_absorbed", event);

        Replaced {
            name: name.to_string(),
            sealed,
            old_id,
            new_id,
        }
    }
}

fn uuid_like(k: u32) -> String {
    format!("5e5e5e5e-0000-4000-8000-{k:012}")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn status_of<'a>(listed: &'a [Value], session_id: &str, id: &str) -> Option<&'a str> {
    listed.iter().find_map(|e| {
        (e["decision"]["session"]["id"] == session_id && e["id"] == id)
            .then(|| e["status"].as_str())
            .flatten()
    })
}

// ---------------------------------------------------------------------
// The seal and the writers
// ---------------------------------------------------------------------

#[test]
fn writers_on_a_sealed_source_are_refused_naming_the_successor_and_its_id() {
    let env = Env::new();
    env.init("n");
    let r = env.replace("n", 1);

    for args in [
        vec!["next", r.sealed.as_str()],
        vec!["context", "add", r.sealed.as_str(), "notes/x"],
        vec![
            "session",
            "update",
            r.sealed.as_str(),
            "--execution-dir",
            "/",
        ],
        vec!["session", "rebind", r.sealed.as_str(), "--to", "/"],
        vec![
            "decisions",
            "record",
            r.sealed.as_str(),
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=a",
            "--by",
            "session",
            "--reason",
            "r",
        ],
    ] {
        let out = env.cmd().args(&args).write_stdin("x").output().unwrap();
        assert!(!out.status.success(), "koto {args:?} wasn't refused");
        let said = text(&out);
        assert!(
            said.contains(&r.new_id),
            "koto {args:?} didn't name the successor's id: {said}"
        );
        assert!(
            said.contains("'n'") || said.contains("\"n\"") || said.contains(" n "),
            "koto {args:?} didn't name the successor: {said}"
        );
    }
}

#[test]
fn a_pending_successor_is_refused_with_its_own_message() {
    let env = Env::new();
    env.init("n");
    env.replace("n", 1);
    let mut h = env.header("n");
    h["schema_version"] = json!(u32::MAX);
    env.set_header("n", &h);

    for args in [
        vec!["next", "n"],
        vec!["status", "n"],
        vec!["context", "add", "n", "notes/x"],
        vec!["rewind", "n"],
        vec!["session", "update", "n", "--execution-dir", "/"],
        vec!["session", "rebind", "n", "--to", "/"],
    ] {
        let out = env.cmd().args(&args).write_stdin("x").output().unwrap();
        assert!(!out.status.success(), "koto {args:?} wasn't refused");
        let said = text(&out);
        assert!(
            said.contains("replace in progress; run replace again"),
            "koto {args:?}: {said}"
        );
        assert!(!said.contains("incompatible schema version"), "{said}");
    }
}

#[test]
fn headers_and_events_a_replace_writes_parse_and_survive_a_tick() {
    let env = Env::new();
    env.init("n");
    env.init("old");
    let r = env.replace("n", 1);
    env.append_event(
        "n",
        "name_forwarded",
        json!({
            "place": {"prefix": PREFIX, "name": "n"},
            "by_session_id": r.new_id,
            "package": PACKAGE,
            "at": "2026-12-19T08:00:00.000Z",
        }),
    );
    env.append_event(
        "n",
        "seal_revoked",
        json!({"by_session_id": r.new_id, "reason": "import undone", "at": "2026-12-19T08:00:00.000Z"}),
    );

    env.ok(&["status", "n"]);
    env.ok(&[
        "next",
        "n",
        "--no-cleanup",
        "--with-data",
        r#"{"go":"yes"}"#,
    ]);
    let h = env.header("n");
    assert_eq!(h["session_id"], json!(r.new_id));
    assert_eq!(h["absorbed"][0]["session_id"], json!(r.old_id));
    assert_eq!(h["root"]["name"], json!("n"));

    // An older-shaped header, with neither field, still reads.
    let h = env.header("old");
    assert!(h.get("absorbed").is_none() && h.get("root").is_none());
    env.ok(&["status", "old"]);
}

// ---------------------------------------------------------------------
// Decisions
// ---------------------------------------------------------------------

#[test]
fn the_successor_reads_absorbed_decisions_as_its_own_two_replaces_back() {
    let env = Env::new();
    env.init("n");
    let first = env.judgment("n", "first");
    let r1 = env.replace("n", 1);
    let second = env.judgment("n", "second");
    let r2 = env.replace("n", 2);

    let listed = env.listed("n");
    assert_eq!(
        status_of(&listed, &r1.old_id, &first),
        Some("in-effect"),
        "{listed:#?}"
    );
    assert_eq!(
        status_of(&listed, &r2.old_id, &second),
        Some("in-effect"),
        "{listed:#?}"
    );

    // A body naming an id the header neither holds nor absorbs is
    // unreadable.
    let dir = env.dir("n").join("ctx/koto/decisions");
    let mut body: Value =
        serde_json::from_slice(&std::fs::read(dir.join(&second)).unwrap()).unwrap();
    body["id"] = json!("000000000099");
    body["session"]["id"] = json!("9f9f9f9f-0000-4000-8000-000000000999");
    std::fs::write(dir.join("000000000099"), serde_json::to_vec(&body).unwrap()).unwrap();
    let listed = env.listed("n");
    let planted = listed
        .iter()
        .find(|e| e["id"] == "000000000099")
        .unwrap_or_else(|| panic!("{listed:#?}"));
    assert_eq!(planted["status"], "unreadable", "{planted:#}");
}

#[test]
fn a_copied_answer_reads_as_an_answer_to_the_absorbed_id() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    let q = env.ask("n", "m");
    env.ok(&[
        "decisions",
        "answer",
        "n",
        &q,
        "--in",
        "m",
        "--by",
        "session",
        "--text",
        "yes",
    ]);
    let m_id = env.id("m");
    let r = env.replace("n", 1);

    // replace copies the answer m holds into the successor's copies area.
    let held = env.dir("m").join("ctx/koto/aimed").join(&r.old_id);
    let answer = std::fs::read_dir(&held).unwrap().next().unwrap().unwrap();
    let copies = env.dir("n").join("ctx/koto/copies").join(&m_id);
    std::fs::create_dir_all(&copies).unwrap();
    std::fs::copy(answer.path(), copies.join(answer.file_name())).unwrap();

    // With m's own record and the sealed source both gone, the copy alone
    // settles it.
    std::fs::remove_dir_all(&held).unwrap();
    std::fs::remove_dir_all(env.dir(&r.sealed)).unwrap();
    let raised = env.json(&["decisions", "raised", "n"]);
    let need = &raised["needs"][0];
    assert_eq!(
        need["identity"],
        json!(format!("{}/{q}", r.old_id)),
        "{raised:#}"
    );
    assert_eq!(need["state"], "settled", "{raised:#}");

    // A planted copy whose body doesn't fit where it is filed is reported.
    let planted = env
        .dir("n")
        .join("ctx/koto/copies/0a0a0a0a-0000-4000-8000-000000000000");
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::copy(answer_copy(&copies), planted.join("000000000001")).unwrap();
    let listed = env.listed("n");
    assert!(
        listed.iter().any(|e| e["status"] == "unreadable"
            && e["detail"]
                .as_str()
                .is_some_and(|r| r.contains("isn't the directory"))),
        "{listed:#?}"
    );
}

fn answer_copy(dir: &Path) -> PathBuf {
    std::fs::read_dir(dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn raised_reads_the_successor_alone() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    let q = env.ask("n", "m");
    let r1 = env.replace("n", 1);
    let r2 = env.replace("n", 2);
    std::fs::remove_dir_all(env.dir(&r1.sealed)).unwrap();
    std::fs::remove_dir_all(env.dir(&r2.sealed)).unwrap();

    let raised = env.json(&["decisions", "raised", "n"]);
    let needs = raised["needs"].as_array().unwrap();
    assert_eq!(needs.len(), 1, "{raised:#}");
    assert_eq!(needs[0]["identity"], json!(format!("{}/{q}", r1.old_id)));
    assert_eq!(needs[0]["state"], "open");
}

#[test]
fn a_sealed_source_says_it_was_replaced() {
    let env = Env::new();
    env.init("n");
    env.judgment("n", "a");
    let r = env.replace("n", 1);
    let listed = env.listed(&r.sealed);
    assert_eq!(listed.len(), 1, "{listed:#?}");
    assert_eq!(listed[0]["reason"], "replaced", "{listed:#?}");
    let detail = listed[0]["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("'n'"), "{detail}");
    assert!(detail.contains(&r.new_id), "{detail}");
    assert!(!detail.contains("reserved"), "{detail}");
}

/// Make `forger` claim `victim`'s id: copy its decisions in and list the id
/// in `forger`'s header as absorbed.
fn forge_claim(env: &Env, forger: &str, victim_name: &str, victim_id: &str, from: &str) {
    copy_dir(
        &env.dir(from).join("ctx/koto/decisions"),
        &env.dir(forger).join("ctx/koto/decisions"),
    );
    let mut h = env.header(forger);
    h["absorbed"] = json!([{
        "name": victim_name,
        "session_id": victim_id,
        "kind": "replaced",
        "package": PACKAGE,
    }]);
    env.set_header(forger, &h);
}

#[test]
fn two_claims_to_a_gone_id_are_both_reported_and_neither_read() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.init("f");
    let q = env.ask("n", "m");
    let r = env.replace("n", 1);
    forge_claim(&env, "f", "n", &r.old_id, "n");
    std::fs::remove_dir_all(env.dir(&r.sealed)).unwrap();

    let identity = format!("{}/{q}", r.old_id);
    let out = env.run(&["decisions", "history", &identity]);
    assert!(!out.status.success(), "{}", text(&out));
    let said = text(&out);
    assert!(said.contains("f, n"), "{said}");
    assert!(said.contains("more than one session"), "{said}");
}

#[test]
fn a_live_header_beats_an_absorbed_claim_to_its_id() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.init("f");
    let q = env.ask("n", "m");
    let n_id = env.id("n");
    forge_claim(&env, "f", "n", &n_id, "n");

    // The forger's claim is never used while n holds the id in its header:
    // the history is n's, and an answer recorded in f's name aimed at the
    // question doesn't move it.
    let identity = format!("{n_id}/{q}");
    let doc = env.json(&["decisions", "history", &identity]);
    assert_eq!(doc["raiser"]["name"], "n", "{doc:#}");
    let raised = env.json(&["decisions", "raised", "f"]);
    assert!(
        raised["needs"]
            .as_array()
            .is_some_and(|n| n.iter().all(|x| x["session"] == "n")),
        "{raised:#}"
    );
}

#[test]
fn session_chain_lists_the_absorbed_sessions_then_the_session_with_them_gone() {
    let env = Env::new();
    env.init("n");
    let first = env.replace("n", 1);
    let second = env.replace("n", 2);
    assert_eq!((first.name.as_str(), second.name.as_str()), ("n", "n"));
    std::fs::remove_dir_all(env.dir(&first.sealed)).unwrap();
    std::fs::remove_dir_all(env.dir(&second.sealed)).unwrap();

    let chain = env.json(&["session", "chain", "n", "--json"]);
    let stretches = chain["stretches"].as_array().unwrap();
    assert_eq!(stretches.len(), 1, "{chain:#}");
    let members = stretches[0]["members"].as_array().unwrap();
    let ids: Vec<&str> = members
        .iter()
        .map(|m| m["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            first.old_id.as_str(),
            second.old_id.as_str(),
            second.new_id.as_str()
        ],
        "{chain:#}"
    );
    assert!(members.iter().all(|m| m["name"] == "n"), "{chain:#}");
    assert_eq!(members[0]["joined_by"], Value::Null, "{chain:#}");
    assert_eq!(members[1]["joined_by"], "replace", "{chain:#}");
    assert_eq!(members[2]["joined_by"], "replace", "{chain:#}");
    assert_eq!(members[2]["newest"], true, "{chain:#}");
    // Every member keeps the keys members have always had. A member read
    // from the absorbed list may add only its holder and its times, and
    // carries both times; the live session adds nothing.
    let base = ["joined_by", "name", "newest", "session_id"];
    for (i, m) in members.iter().enumerate() {
        let obj = m.as_object().unwrap();
        for k in base {
            assert!(obj.contains_key(k), "{k} missing: {m:#}");
        }
        let extra: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !base.contains(k))
            .collect();
        if i + 1 == members.len() {
            assert!(extra.is_empty(), "the live session added {extra:?}: {m:#}");
        } else {
            assert!(
                extra
                    .iter()
                    .all(|k| ["held_by", "from", "until"].contains(k)),
                "{m:#}"
            );
            assert!(
                obj.contains_key("from") && obj.contains_key("until"),
                "{m:#}"
            );
        }
    }
}

#[test]
fn retention_reads_a_sealed_source_as_replaced_and_prune_keeps_its_tombstone() {
    let env = Env::new();
    env.init("n");
    env.judgment("n", "kept");
    let r = env.replace("n", 1);
    std::fs::write(env.dir(&r.sealed).join("ctx/notes.txt"), "bulk").unwrap();

    let hierarchy = env.json(&["session", "hierarchy", &r.sealed, "--json"]);
    let member = &hierarchy["members"][0];
    assert_eq!(member["alive"], false, "{hierarchy:#}");
    assert_eq!(member["close_kind"], "replaced", "{hierarchy:#}");
    assert_eq!(
        member["stopped_at"], "2026-12-19T08:00:00.000Z",
        "{hierarchy:#}"
    );
    // The sealed source is the tree's only member, and stopped: nothing
    // keeps the tree as alive, so it reads as ended.
    assert_eq!(hierarchy["keepers"], json!([]), "{hierarchy:#}");
    let release = &hierarchy["retention"]["release"];
    assert_eq!(release["close_kind"], "replaced", "{hierarchy:#}");
    assert_eq!(release["at"], "2026-12-19T08:00:00.000Z", "{hierarchy:#}");

    // Prune releases the source and cuts it to its tombstone, twice over.
    for _ in 0..2 {
        let out = env
            .cmd()
            .env("KOTO_RETENTION_KEEP", "1s")
            .args(["session", "prune", "--apply", "--all"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }
    let dir = env.dir(&r.sealed);
    let mut left: Vec<String> = walkdir(&dir)
        .into_iter()
        .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["ctx/koto/packs/replaced", "koto-n_r1.state.jsonl"],
        "{left:?}"
    );
    // The successor, still running, keeps everything.
    assert_eq!(env.listed("n").len(), 1);
    // And the tombstone still says where to read.
    let listed = env.listed(&r.sealed);
    assert_eq!(listed[0]["reason"], "replaced", "{listed:#?}");
}

/// Every file under `dir`, at any depth.
fn walkdir(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn init_supersede_reports_session_replaced_on_a_sealed_source() {
    let env = Env::new();
    env.init("n");
    let r = env.replace("n", 1);
    let out = env.run(&[
        "init",
        "s",
        "--template",
        env.template.to_str().unwrap(),
        "--supersede",
        "--continues",
        &r.sealed,
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let said = text(&out);
    assert!(said.contains("session_replaced"), "{said}");
    assert!(said.contains(&r.new_id), "{said}");
    assert!(!env.dir("s").exists(), "nothing was written");
}

#[test]
fn a_session_answers_for_a_name_its_header_absorbed() {
    let env = Env::new();
    env.init("m");
    env.init("n");
    let q = env.ask("m", "old");
    let answer = || {
        env.run(&[
            "decisions",
            "answer",
            "m",
            &q,
            "--in",
            "n",
            "--by",
            "session",
            "--text",
            "yes",
        ])
    };
    let state = || {
        let raised = env.json(&["decisions", "raised", "m"]);
        raised["needs"][0]["state"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    // n stands for nothing named "old" yet: its answer settles nothing.
    let _ = answer();
    assert_eq!(state(), "open");

    let mut h = env.header("n");
    h["absorbed"] = json!([{
        "name": "old",
        "session_id": uuid_like(77),
        "kind": "local",
        "through_seq": 1,
    }]);
    env.set_header("n", &h);
    let out = answer();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(state(), "settled");
}
