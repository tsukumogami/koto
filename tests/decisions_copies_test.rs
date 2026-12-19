//! `koto decisions copies`: the reader of a session's reserved area
//! (issue 1046). A child's records leave copies in its parent's
//! `ctx/koto/children/`; the command lists them through the membership
//! check against the parent's own children pointer, shows the child's
//! original while the child exists, and writes nothing.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, and every variable koto reads an identity from
//! removed. The local backend puts every session under one workspace
//! prefix; a child under another prefix is covered by the unit tests in
//! `src/decisions/children/read/tests.rs`.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
];

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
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

## work

Work.

## done

Done.
"#;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions", "account"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env { _tmp: tmp, root }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn run_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.env("KOTO_TEST_ACCOUNT_HOME", self.root.join("account"));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let output = cmd.args(args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(
            out.code, 0,
            "expected success from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    fn init(&self, name: &str, extra: &[&str]) {
        self.init_env(&[], name, extra);
    }

    fn init_env(&self, envs: &[(&str, &str)], name: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        let out = self.run_env(envs, &args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }

    /// A child of `parent`: an anchor for `harness` dispatched by it, which
    /// writes the parent's children pointer, holding a session `session`.
    /// Returns the anchor's name, the position the copies are keyed by.
    fn child(&self, parent: &str, harness: &str, session: &str) -> String {
        let by = format!("--dispatched-by={parent}");
        let opened = self.ok(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            harness,
            "--source",
            "startup",
            &by,
        ]);
        let anchor = opened
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout))
            .to_string();
        self.init_env(&[("KOTO_ANCHOR", anchor.as_str())], session, &[]);
        anchor
    }

    /// Raise a question in `raiser`; its decision id.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let out = self
            .ok(&[
                "decisions",
                "record",
                raiser,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                &q,
                "--subject",
                &t,
                "--subject",
                &r,
                "--by",
                "session",
            ])
            .json();
        out["id"].as_str().unwrap().to_string()
    }

    fn moot(&self, raiser: &str, id: &str) {
        let out = self.ok(&[
            "decisions",
            "moot",
            "--in",
            raiser,
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            raiser,
            id,
        ]);
        assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    }

    fn remove(&self, name: &str) {
        self.ok(&["session", "cleanup", name, "--force"]);
        assert!(
            !self.sessions().join(name).exists(),
            "{name} is still there"
        );
    }

    /// `koto decisions copies --in <session> --json` with `extra`.
    fn copies(&self, session: &str, extra: &[&str]) -> Value {
        let mut args = vec!["decisions", "copies", "--in", session, "--json"];
        args.extend_from_slice(extra);
        self.ok(&args).json()
    }

    /// The children pointer `parent` holds for `child`.
    fn pointer(&self, parent: &str, prefix: &str, child: &str) -> PathBuf {
        self.sessions()
            .join(parent)
            .join("ctx/koto/dispatched")
            .join(prefix)
            .join(child)
    }
}

const HARNESS_A: &str = "3f1e2a9c-0b7d-4e55-a1b2-c3d4e5f60701";
const HARNESS_B: &str = "3f1e2a9c-0b7d-4e55-a1b2-c3d4e5f60702";

/// A parent `cp` and a child anchor holding `cpw`, which raised one
/// question to it; the question's id.
fn parent_and_child(env: &Env) -> String {
    env.init("cp", &[]);
    env.child("cp", HARNESS_A, "cpw");
    env.raise("cpw", "q1", "session:cp")
}

/// The child's position (its anchor) as an accepted copy names it.
fn position(copy: &Value) -> (String, String) {
    (
        copy["child"]["prefix"].as_str().unwrap().to_string(),
        copy["child"]["name"].as_str().unwrap().to_string(),
    )
}

fn accepted(doc: &Value) -> &Vec<Value> {
    doc["accepted"].as_array().unwrap()
}

fn group<'v>(doc: &'v Value, name: &str) -> &'v Vec<Value> {
    doc[name]
        .as_array()
        .unwrap_or_else(|| panic!("no {name} group: {doc}"))
}

/// Every regular file under `dir`, by path.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

/// The child's original is shown while it exists; once it is removed the
/// same listing shows the copy, with the same record id and body. Each copy
/// carries its decider, the child-authored line, the deciding session, the
/// record id and `koto_version`.
#[test]
fn decisions_copies_show_the_original_then_the_copy_once_the_child_is_removed() {
    let env = Env::new();
    let id = parent_and_child(&env);

    let before = env.copies("cp", &[]);
    let list = accepted(&before);
    assert_eq!(list.len(), 1, "{before}");
    let copy = &list[0];
    assert_eq!(copy["source"], "original", "{copy}");
    assert_eq!(copy["record_id"], id);
    assert_eq!(copy["decider"]["name"], "cpw");
    let sid = copy["decider"]["session_id"].as_str().unwrap().to_string();
    assert!(!sid.is_empty());
    assert_eq!(copy["identity"], format!("{sid}/{id}"));
    assert_eq!(copy["koto_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(copy["label"], format!("child-authored: cpw ({sid})"));
    assert_eq!(copy["record"]["subject"]["question"], "q1");
    for name in [
        "accepted",
        "conflicting",
        "unlinked",
        "unread",
        "unreadable",
    ] {
        assert!(
            before[name].is_array(),
            "{name} isn't a group of its own: {before}"
        );
    }

    let text = env.ok(&["decisions", "copies", "--in", "cp"]).stdout;
    assert!(
        text.contains(&format!("child-authored: cpw ({sid})")),
        "{text}"
    );
    assert!(text.contains("decider cpw"), "{text}");
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");

    env.remove("cpw");

    let after = env.copies("cp", &[]);
    let list = accepted(&after);
    assert_eq!(list.len(), 1, "the copy is gone with the child: {after}");
    assert_eq!(list[0]["source"], "copy");
    assert_eq!(list[0]["record_id"], copy["record_id"]);
    assert_eq!(list[0]["record"], copy["record"]);
    assert_eq!(list[0]["identity"], copy["identity"]);
}

/// `--open` keeps the open questions only, and `--open --json` gives each
/// its identity and the inherit and dismiss command lines.
#[test]
fn decisions_copies_open_json_lists_each_open_item_with_its_commands() {
    let env = Env::new();
    let q1 = parent_and_child(&env);
    let q2 = env.raise("cpw", "q2", "session:cp");
    env.moot("cpw", &q1);

    let all = env.copies("cp", &[]);
    let standing: BTreeMap<String, Value> = accepted(&all)
        .iter()
        .filter(|c| c.get("standing").is_some())
        .map(|c| {
            (
                c["record_id"].as_str().unwrap().to_string(),
                c["standing"].clone(),
            )
        })
        .collect();
    assert_eq!(standing.get(&q1), Some(&Value::from("moot")), "{all}");
    assert_eq!(standing.get(&q2), Some(&Value::from("open")), "{all}");
    assert_eq!(accepted(&all).len(), 3, "two questions and the moot: {all}");

    let open = env.copies("cp", &["--open"]);
    let items = group(&open, "items");
    assert_eq!(items.len(), 1, "{open}");
    let sid = accepted(&all)[0]["decider"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let identity = format!("{sid}/{q2}");
    assert_eq!(items[0]["identity"], identity);
    assert_eq!(
        items[0]["inherit"],
        format!("koto decisions inherit {identity} --in cp")
    );
    assert!(items[0]["dismiss"].as_str().unwrap().starts_with(&format!(
        "koto decisions dismiss {identity} --in cp --disposition"
    )));
    assert!(open["unread"].as_array().unwrap().is_empty());

    // The same holds once the child is gone: the copies alone close q1.
    env.remove("cpw");
    let open = env.copies("cp", &["--open"]);
    assert_eq!(group(&open, "items").len(), 1, "{open}");
    assert_eq!(group(&open, "items")[0]["identity"], identity);

    let text = env
        .ok(&["decisions", "copies", "--in", "cp", "--open"])
        .stdout;
    assert!(
        text.contains(&format!("koto decisions inherit {identity} --in cp")),
        "{text}"
    );
}

/// Each filter narrows the list, and filters combine with AND.
#[test]
fn decisions_copies_filters_narrow_and_combine() {
    let env = Env::new();
    env.init("cp", &[]);
    let anchor_a = env.child("cp", HARNESS_A, "cpa");
    env.child("cp", HARNESS_B, "cpb");
    env.raise("cpa", "qa", "session:cp");
    env.raise("cpb", "qb", "session:cp");

    let all = env.copies("cp", &[]);
    assert_eq!(accepted(&all).len(), 2, "{all}");
    let of = |name: &str| -> Value {
        accepted(&all)
            .iter()
            .find(|c| c["decider"]["name"] == name)
            .unwrap()
            .clone()
    };
    let (a, b) = (of("cpa"), of("cpb"));
    let names = |doc: &Value| -> Vec<String> {
        accepted(doc)
            .iter()
            .map(|c| c["decider"]["name"].as_str().unwrap().to_string())
            .collect()
    };

    let b_child = b["child"]["session_id"].as_str().unwrap();
    let b_decider = b["decider"]["session_id"].as_str().unwrap();
    let time = a["record"]["time"].as_str().unwrap();
    let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
        (vec!["--child", &anchor_a], vec!["cpa"]),
        (vec!["--child", b_child], vec!["cpb"]),
        (vec!["--decider", "cpa"], vec!["cpa"]),
        (vec!["--decider", b_decider], vec!["cpb"]),
        (vec!["--decision", "qa"], vec!["cpa"]),
        (vec!["--grep", "what about qb"], vec!["cpb"]),
        (vec!["--since", "2999-01-01T00:00:00.000Z"], vec![]),
        (vec!["--until", "2000-01-01T00:00:00.000Z"], vec![]),
        (
            vec!["--since", time, "--until", "2999-01-01T00:00:00.000Z"],
            vec!["cpa", "cpb"],
        ),
        (vec!["--child", &anchor_a, "--decision", "qb"], vec![]),
        (vec!["--child", b_child, "--grep", "qb"], vec!["cpb"]),
    ];
    for (flags, want) in cases {
        let got = env.copies("cp", &flags);
        let mut got = names(&got);
        got.sort();
        assert_eq!(got, want, "{flags:?}");
    }

    // The child-name filter works from the keys: cpb's unreadable copy is
    // never read when only cpa is asked for.
    let b_key = b["key"].as_str().unwrap();
    let b_path = env.sessions().join("cp/ctx").join(b_key);
    std::fs::write(&b_path, b"not a bundle").unwrap();
    let only_a = env.copies("cp", &["--child", &anchor_a]);
    assert_eq!(names(&only_a), vec!["cpa"]);
    assert!(group(&only_a, "unreadable").is_empty(), "{only_a}");
    let both = env.copies("cp", &[]);
    assert_eq!(group(&both, "unreadable").len(), 1, "{both}");
}

/// `--show <key>` prints one copy in full: the record, its question
/// content, its aimed entries and its cited events. A key that isn't an
/// accepted copy is refused.
#[test]
fn decisions_copies_show_prints_one_copy_in_full() {
    let env = Env::new();
    parent_and_child(&env);
    let all = env.copies("cp", &[]);
    let key = accepted(&all)[0]["key"].as_str().unwrap().to_string();

    let shown = env.copies("cp", &["--show", &key]);
    for field in ["record", "packets", "aimed", "events"] {
        assert!(shown.get(field).is_some(), "no {field}: {shown}");
    }
    assert_eq!(shown["key"], key);
    assert_eq!(shown["record"]["subject"]["question"], "q1");

    let bare = key.strip_prefix("koto/children/").unwrap();
    assert_eq!(env.copies("cp", &["--show", bare])["key"], key);

    let text = env
        .ok(&["decisions", "copies", "--in", "cp", "--show", &key])
        .stdout;
    assert!(text.contains("child-authored: cpw"), "{text}");
    assert!(text.contains("\"packets\""), "{text}");

    let missing = format!("{key}1");
    let out = env.run(&["decisions", "copies", "--in", "cp", "--show", &missing]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err: Value = serde_json::from_str(out.stderr.trim())
        .or_else(|_| serde_json::from_str(out.stdout.trim()))
        .unwrap();
    assert_eq!(err["code"], "decision_copy_not_accepted", "{err}");
}

/// A copy with no children pointer, or a pointer naming another holder,
/// is unlinked: listed apart, never accepted, never an item, and never
/// deleted.
#[test]
fn decisions_copies_unlinked_without_the_pointer_or_with_another_holder() {
    let env = Env::new();
    parent_and_child(&env);
    let all = env.copies("cp", &[]);
    let copy = accepted(&all)[0].clone();
    let key = copy["key"].as_str().unwrap().to_string();
    let (prefix, anchor) = position(&copy);
    let pointer = env.pointer("cp", &prefix, &anchor);
    let held = std::fs::read(&pointer).unwrap();
    let copy_path = env.sessions().join("cp/ctx").join(&key);

    std::fs::remove_file(&pointer).unwrap();
    let doc = env.copies("cp", &[]);
    assert!(accepted(&doc).is_empty(), "{doc}");
    assert_eq!(group(&doc, "unlinked").len(), 1, "{doc}");
    assert_eq!(group(&doc, "unlinked")[0]["key"], key);
    assert!(group(&env.copies("cp", &["--open"]), "items").is_empty());
    assert!(copy_path.is_file(), "the unlinked copy was deleted");

    let mut body: Value = serde_json::from_slice(&held).unwrap();
    body["holder_session_id"] = Value::from("someone-else");
    std::fs::write(&pointer, serde_json::to_vec(&body).unwrap()).unwrap();
    let doc = env.copies("cp", &[]);
    assert!(accepted(&doc).is_empty(), "{doc}");
    assert_eq!(group(&doc, "unlinked").len(), 1, "{doc}");
    assert!(copy_path.is_file(), "the unlinked copy was deleted");

    std::fs::write(&pointer, &held).unwrap();
    assert_eq!(accepted(&env.copies("cp", &[])).len(), 1);
}

/// A pointer that can't be read puts the group in unread: never shown as
/// accepted, as unlinked or as empty.
#[test]
fn decisions_copies_unread_when_the_pointer_cant_be_read() {
    let env = Env::new();
    parent_and_child(&env);
    let all = env.copies("cp", &[]);
    let (prefix, anchor) = position(&accepted(&all)[0]);
    let pointer = env.pointer("cp", &prefix, &anchor);
    std::fs::remove_file(&pointer).unwrap();
    std::fs::create_dir(&pointer).unwrap();

    let doc = env.copies("cp", &[]);
    assert!(accepted(&doc).is_empty(), "{doc}");
    assert!(group(&doc, "unlinked").is_empty(), "{doc}");
    assert_eq!(group(&doc, "unread").len(), 1, "{doc}");
    let open = env.copies("cp", &["--open"]);
    assert_eq!(group(&open, "unread").len(), 1, "{open}");
    let text = env.ok(&["decisions", "copies", "--in", "cp"]).stdout;
    assert!(text.contains("unread (1):"), "{text}");
}

/// A copy whose key and bundle disagree is unreadable, and a hash-suffixed
/// key is accepted only when the suffix is the bytes' own.
#[test]
fn decisions_copies_unreadable_when_the_key_and_the_bundle_disagree() {
    let env = Env::new();
    let id = parent_and_child(&env);
    let all = env.copies("cp", &[]);
    let key = accepted(&all)[0]["key"].as_str().unwrap().to_string();
    let ctx = env.sessions().join("cp/ctx");
    let bytes = std::fs::read(ctx.join(&key)).unwrap();

    // The same bundle under another record id.
    let other = key.replace(&id, "000000000099");
    std::fs::write(ctx.join(&other), &bytes).unwrap();
    let doc = env.copies("cp", &[]);
    assert_eq!(accepted(&doc).len(), 1, "{doc}");
    assert_eq!(group(&doc, "unreadable").len(), 1, "{doc}");
    assert_eq!(group(&doc, "unreadable")[0]["key"], other);
    std::fs::remove_file(ctx.join(&other)).unwrap();

    // A wrong suffix.
    let wrong = format!("{key}~0123456789abcdef");
    std::fs::write(ctx.join(&wrong), &bytes).unwrap();
    let doc = env.copies("cp", &[]);
    assert_eq!(group(&doc, "unreadable")[0]["key"], wrong, "{doc}");
    std::fs::remove_file(ctx.join(&wrong)).unwrap();

    // A key whose segment fails its check is invalid and never read.
    let bad = ctx.join("koto/children/not-a-prefix/cpw/x/000000000001");
    std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
    std::fs::write(&bad, &bytes).unwrap();
    let doc = env.copies("cp", &[]);
    assert_eq!(group(&doc, "invalid").len(), 1, "{doc}");
    assert_eq!(accepted(&doc).len(), 1, "{doc}");
}

/// A plain and a suffixed copy of one record whose bytes differ are
/// conflicting, and the item counts as open.
#[test]
fn decisions_copies_conflicting_pair_counts_as_open() {
    let env = Env::new();
    let q1 = parent_and_child(&env);
    env.moot("cpw", &q1);
    let all = env.copies("cp", &[]);
    let question = accepted(&all)
        .iter()
        .find(|c| c["record_id"] == q1)
        .unwrap()
        .clone();
    assert_eq!(question["open"], false, "{all}");
    let key = question["key"].as_str().unwrap();
    let ctx = env.sessions().join("cp/ctx");
    let bytes = std::fs::read(ctx.join(key)).unwrap();
    let mut bundle: Value = serde_json::from_slice(&bytes).unwrap();
    bundle["written_at"] = Value::from("2026-12-31T00:00:00.000Z");
    let other = serde_json::to_vec(&bundle).unwrap();
    let suffix = &sha256_hex(&other)[..16];
    std::fs::write(ctx.join(format!("{key}~{suffix}")), &other).unwrap();

    let doc = env.copies("cp", &[]);
    let conflicting = group(&doc, "conflicting");
    assert_eq!(conflicting.len(), 1, "{doc}");
    assert_eq!(conflicting[0]["keys"].as_array().unwrap().len(), 2);
    assert!(
        !accepted(&doc).iter().any(|c| c["record_id"] == q1),
        "{doc}"
    );
    let open = env.copies("cp", &["--open"]);
    let items = group(&open, "items");
    assert_eq!(items.len(), 1, "{open}");
    assert_eq!(items[0]["conflicting"], true);
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A child whose first-copy time is later than its earliest copied record
/// gets the may-be-missing line; a child where it isn't, doesn't.
#[test]
fn decisions_copies_may_be_missing_line_only_when_copying_started_late() {
    let env = Env::new();
    env.init("cp", &[]);
    let anchor_a = env.child("cp", HARNESS_A, "cpa");
    env.child("cp", HARNESS_B, "cpb");
    env.raise("cpa", "qa", "session:cp");
    env.raise("cpb", "qb", "session:cp");
    // cpb's copying reads as having started later than its next record.
    let late = "2999-01-01T00:00:00.000Z";
    std::fs::write(env.sessions().join("cpb/children-first-copy-at"), late).unwrap();
    env.raise("cpb", "qc", "session:cp");

    let doc = env.copies("cp", &[]);
    let missing = group(&doc, "missing");
    assert_eq!(missing.len(), 1, "{doc}");
    assert_eq!(missing[0]["decider"], "cpb");
    let line = format!("records before {late} may be missing");
    assert_eq!(missing[0]["line"], line);
    let text = env.ok(&["decisions", "copies", "--in", "cp"]).stdout;
    assert!(text.contains(&line), "{text}");
    assert_eq!(text.matches("may be missing").count(), 1, "{text}");

    let only_a = env.copies("cp", &["--child", &anchor_a]);
    assert!(group(&only_a, "missing").is_empty(), "{only_a}");
}

/// The command writes nothing: the receiving session's store and the
/// child's are byte for byte the same after every form of it.
#[test]
fn decisions_copies_write_nothing() {
    let env = Env::new();
    let q1 = parent_and_child(&env);
    env.moot("cpw", &q1);
    let all = env.copies("cp", &[]);
    let key = accepted(&all)[0]["key"].as_str().unwrap().to_string();
    let (_, anchor) = position(&accepted(&all)[0]);
    let parent = env.sessions().join("cp");
    let child = env.sessions().join("cpw");
    let (p0, c0) = (files(&parent), files(&child));

    for extra in [
        vec![],
        vec!["--json"],
        vec!["--open"],
        vec!["--open", "--json"],
        vec!["--show", key.as_str()],
        vec!["--child", anchor.as_str(), "--grep", "q1"],
    ] {
        let mut args = vec!["decisions", "copies", "--in", "cp"];
        args.extend_from_slice(&extra);
        env.ok(&args);
    }
    assert_eq!(files(&parent), p0, "the receiving session's store changed");
    assert_eq!(files(&child), c0, "the child's store changed");
}

/// Copies aren't in the standing index: `koto decisions open` and the
/// owner gate read the same with the copies present as with none.
#[test]
fn decisions_copies_leave_open_and_the_gate_as_they_were() {
    let env = Env::new();
    parent_and_child(&env);
    env.raise("cpw", "q2", "session:cp");
    env.remove("cpw");
    assert_eq!(accepted(&env.copies("cp", &[])).len(), 2);

    let reads: Vec<Vec<&str>> = vec![
        vec!["decisions", "open", "--at", "cp"],
        vec!["decisions", "open", "--person", "owner", "--at", "cp"],
        vec![
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            "cp",
            "--gate",
        ],
    ];
    let with: Vec<(i32, String)> = reads
        .iter()
        .map(|a| {
            let o = env.run(a);
            (o.code, o.stdout)
        })
        .collect();
    let area = env.sessions().join("cp/ctx/koto/children");
    std::fs::rename(&area, env.root.join("children-aside")).unwrap();
    let without: Vec<(i32, String)> = reads
        .iter()
        .map(|a| {
            let o = env.run(a);
            (o.code, o.stdout)
        })
        .collect();
    assert_eq!(with, without);
}
