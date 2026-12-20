//! `koto decisions copies`: the reader of a session's reserved area
//! (issue 1046). A child's records leave copies in its parent's
//! `ctx/koto/children/`; the command lists them through the membership
//! check against the parent's own children pointer or the delivery link a
//! child's copy wrote there, shows the child's original while the child
//! exists, and writes nothing.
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
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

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

/// A child `cpw` of `cp` that raised a question, settled it, finished, and
/// was then replaced under its name with `--replace-terminal` while `cp`
/// lived; the new child raised a question of its own. `held` opens both
/// under one anchor `cp` dispatched; else `cp` dispatched each directly.
/// Returns the two children's session ids and the new question's id.
fn replaced_child_asks(env: &Env, held: bool) -> (String, String, String) {
    env.init("cp", &[]);
    let anchor = if held {
        Some(env.child("cp", HARNESS_A, "cpw"))
    } else {
        env.init("cpw", &["--dispatched-by", "cp"]);
        None
    };
    let session_id = || -> String {
        let status = env.ok(&["session", "dir", "cpw"]);
        let dir = PathBuf::from(status.stdout.trim());
        let state = std::fs::read_to_string(dir.join("koto-cpw.state.jsonl")).unwrap();
        let header: Value = serde_json::from_str(state.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    };
    let old = session_id();
    let first = env.raise("cpw", "q1", "session:cp");
    env.moot("cpw", &first);
    env.ok(&[
        "next",
        "cpw",
        "--with-data",
        r#"{"go":"go"}"#,
        "--no-cleanup",
    ]);
    match &anchor {
        Some(a) => env.init_env(
            &[("KOTO_ANCHOR", a.as_str())],
            "cpw",
            &["--replace-terminal"],
        ),
        None => env.init("cpw", &["--replace-terminal", "--dispatched-by", "cp"]),
    }
    let new = session_id();
    assert_ne!(old, new, "the replacement is a session of its own");
    let second = env.raise("cpw", "q2", "session:cp");
    (old, new, second)
}

/// `cp` takes the new child's question under its own session id, and is
/// the one left holding it once that child is gone.
fn assert_the_replacement_is_heard(held: bool) {
    let env = Env::new();
    let (_, new, id) = replaced_child_asks(&env, held);
    let doc = env.copies("cp", &["--open"]);
    let items = group(&doc, "items");
    assert_eq!(items.len(), 1, "{}", env.copies("cp", &[]));
    assert_eq!(items[0]["identity"], format!("{new}/{id}"), "{doc}");
    env.remove("cpw");
    let out = env.run(&["session", "cleanup", "cp"]);
    assert_ne!(out.code, 0, "cp is kept for it: {}", out.stdout);
}

#[test]
fn a_replaced_child_under_an_anchor_is_heard_by_its_parent() {
    assert_the_replacement_is_heard(true);
}

#[test]
fn a_replaced_child_no_anchor_holds_is_heard_by_its_parent() {
    assert_the_replacement_is_heard(false);
}

/// A child no anchor holds, from its question to the end: its copy is
/// accepted, outlives it, keeps the parent until the question is
/// dismissed, and then lets it go.
#[test]
fn a_child_no_anchor_holds_is_answered_for_until_its_question_is_dismissed() {
    let env = Env::new();
    env.init("cp", &[]);
    env.init("cpw", &["--dispatched-by", "cp"]);
    let id = env.raise("cpw", "q1", "session:cp");
    let doc = env.copies("cp", &[]);
    assert_eq!(accepted(&doc).len(), 1, "{doc}");
    assert_eq!(accepted(&doc)[0]["record_id"], id);
    assert_eq!(group(&doc, "unlinked").len(), 0, "{doc}");
    let (prefix, _) = position(&accepted(&doc)[0]);
    assert!(!env.pointer("cp", &prefix, "cpw").exists(), "{doc}");

    env.remove("cpw");
    let doc = env.copies("cp", &["--open"]);
    assert_eq!(group(&doc, "items").len(), 1, "{doc}");
    let identity = group(&doc, "items")[0]["identity"].as_str().unwrap();
    let kept = env.run(&["session", "cleanup", "cp"]);
    assert_eq!(kept.code, 2, "{}\n{}", kept.stdout, kept.stderr);
    assert!(env.sessions().join("cp").exists());

    env.ok(&[
        "decisions",
        "dismiss",
        identity,
        "--in",
        "cp",
        "--by",
        "session",
        "--disposition",
        "obsolete",
        "--reason",
        "gone stale",
    ]);
    let doc = env.copies("cp", &["--open"]);
    assert_eq!(group(&doc, "items").len(), 0, "{doc}");
    env.ok(&["session", "cleanup", "cp"]);
    assert!(!env.sessions().join("cp").exists());
}

/// A parent moved aside by `--replace-terminal` takes its links and copies
/// with it, and still accepts them; the child's next copy goes to the new
/// parent, which gets a link of its own.
#[test]
fn a_replaced_parent_keeps_its_copies_and_the_new_one_is_linked_afresh() {
    let env = Env::new();
    env.init("cp", &[]);
    env.init("cpw", &["--dispatched-by", "cp"]);
    let first = env.raise("cpw", "q1", "session:cp");
    env.moot("cpw", &first);
    env.ok(&[
        "next",
        "cp",
        "--with-data",
        r#"{"go":"go"}"#,
        "--no-cleanup",
    ]);
    let links = |s: &str| files(&env.sessions().join(s).join("ctx/koto/child-links"));
    let held = accepted(&env.copies("cp", &[])).len();
    assert!(held >= 1);
    assert_eq!(links("cp").len(), 1);
    env.init("cp", &["--replace-terminal"]);

    let moved: Vec<String> = std::fs::read_dir(env.sessions())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("cp_r"))
        .collect();
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(links(&moved[0]).len(), 1, "the link moved with it");
    let doc = env.copies(&moved[0], &[]);
    assert_eq!(accepted(&doc).len(), held, "{doc}");
    assert!(links("cp").is_empty(), "the new parent starts with none");

    let second = env.raise("cpw", "q2", "session:cp");
    let doc = env.copies("cp", &["--open"]);
    let items = group(&doc, "items");
    assert_eq!(items.len(), 1, "{}", env.copies("cp", &[]));
    let identity = items[0]["identity"].as_str().unwrap();
    assert!(identity.ends_with(&format!("/{second}")), "{doc}");
    assert_eq!(links("cp").len(), 1);
}

/// `cp` dispatched an anchor that dispatched the child's, and is the
/// nearest session left once the one between them is removed: the copy goes
/// to it, it accepts it, and it is kept for it after the child is gone. The
/// copy the removed anchor held was carried up to `cp` as it went, so `cp`
/// holds both questions.
#[test]
fn a_child_past_a_removed_parent_is_heard_by_its_parents_parent() {
    let env = Env::new();
    env.init("cp", &[]);
    let between = env.child("cp", HARNESS_A, "midw");
    let own = env.child(&between, HARNESS_B, "cpw");
    // The first copy is what records the chain the next one climbs.
    let first = env.raise("cpw", "q0", "session:cp");
    env.remove("midw");
    env.remove(&between);
    let id = env.raise("cpw", "q1", &format!("session:{own}"));
    let doc = env.copies("cp", &["--open"]);
    let items = group(&doc, "items");
    assert_eq!(items.len(), 2, "{}", env.copies("cp", &[]));
    for want in [&first, &id] {
        assert!(
            items.iter().any(|i| i["identity"]
                .as_str()
                .is_some_and(|s| s.ends_with(&format!("/{want}")))),
            "{want} isn't held: {doc}"
        );
    }
    env.remove("cpw");
    let out = env.run(&["session", "cleanup", "cp"]);
    assert_ne!(out.code, 0, "cp is kept for it: {}", out.stdout);
}

/// An anchor removed and opened again for the same harness session keeps
/// its name and gets a new session id, while the pointer it wrote under its
/// parent still names the old one.
#[test]
fn a_child_under_a_reopened_anchor_is_heard_by_its_parent() {
    let env = Env::new();
    env.init("cp", &[]);
    let first = env.child("cp", HARNESS_A, "cpw");
    env.remove("cpw");
    env.remove(&first);
    let again = env.child("cp", HARNESS_A, "cpw");
    assert_eq!(first, again, "the reopened anchor takes the same name");
    let id = env.raise("cpw", "q1", "session:cp");
    let doc = env.copies("cp", &["--open"]);
    let items = group(&doc, "items");
    assert_eq!(items.len(), 1, "{}", env.copies("cp", &[]));
    let identity = items[0]["identity"].as_str().unwrap();
    assert!(identity.ends_with(&format!("/{id}")), "{doc}");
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

// ===== The trust display =====

const HARNESS_C: &str = "3f1e2a9c-0b7d-4e55-a1b2-c3d4e5f60703";

/// The lines the human listing prints for the copy at `key`: its key line
/// and every line indented under it.
fn block(text: &str, key: &str) -> String {
    let head = format!("  {key}");
    let mut lines = text.lines().skip_while(|l| *l != head);
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("no block for {key}:\n{text}"));
    let rest: Vec<&str> = lines.take_while(|l| l.starts_with("    ")).collect();
    format!("{first}\n{}", rest.join("\n"))
}

/// Every place `value` holds the string "verified", as a JSON path.
fn verified_at(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::String(s) if s.contains("verified") => out.push(path.to_string()),
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                verified_at(v, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(o) => {
            for (k, v) in o {
                if k.contains("verified") {
                    out.push(format!("{path}.{k} (key)"));
                }
                verified_at(v, &format!("{path}.{k}"), out);
            }
        }
        _ => {}
    }
}

fn assert_no_verified(value: &Value, what: &str) {
    let mut found = Vec::new();
    verified_at(value, "$", &mut found);
    assert!(
        found.is_empty(),
        "{what} shows verified at {found:?}: {value}"
    );
}

/// A person's verified answer recorded in the child `cpw` (held by an
/// anchor `cp` dispatched) to a question raised in `rz`. Its copy lands in
/// `cp`. Returns the answer's id and its record.
fn person_answer_in_child(env: &Env) -> (String, Value) {
    env.init("cp", &[]);
    env.child("cp", HARNESS_A, "cpw");
    person_answer(env, "cpw")
}

/// A person's verified answer recorded in `answerer` to a question raised
/// in a new session `rz`, through the real answer path and a harness record
/// of the prompt call. Returns the answer's id and its record.
fn person_answer(env: &Env, answerer: &str) -> (String, Value) {
    env.init("rz", &[]);
    let recipient = format!("recipient=session:{answerer}");

    let lines = prompt_fixture::lines("accepted");
    let (question, labels) = prompt_fixture::shown(&lines, 1);
    let content = prompt_fixture::content(&question, &labels);
    let packet = format!("packet={}", prompt_fixture::packet(&content));
    let raised = env
        .ok(&[
            "decisions",
            "record",
            "rz",
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which-way",
            "--subject",
            "text=which way?",
            "--subject",
            &recipient,
            "--subject",
            &packet,
            "--by",
            "session",
        ])
        .json();
    let q = raised["id"].as_str().unwrap().to_string();
    let file = env.root.join("content");
    std::fs::write(&file, &content).unwrap();
    let written = env
        .ok(&[
            "decisions",
            "content",
            "write",
            "rz",
            &q,
            "--file",
            file.to_str().unwrap(),
        ])
        .json();
    let header = written["prompt_header"].as_str().unwrap().to_string();

    let harness = prompt_fixture::harness();
    prompt_fixture::install(
        &harness,
        &prompt_fixture::render(&lines, &harness, &[&header]),
    );
    let account = koto_command::test_account_home();
    let prompt = format!("{harness}/{}/1", prompt_fixture::CALL);
    let out = env.run_env(
        &[
            ("CLAUDE_CODE_SESSION_ID", harness.as_str()),
            ("KOTO_TEST_ACCOUNT_HOME", account.to_str().unwrap()),
        ],
        &[
            "decisions",
            "answer",
            "rz",
            &q,
            "--in",
            answerer,
            "--by",
            "person:owner",
            "--prompt",
            &prompt,
        ],
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let answer = out.json();
    // The child's original is verified on this host.
    assert_eq!(answer["decision"]["prompt"]["mark"]["value"], "verified");
    let id = answer["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", answerer, &id]).json();
    assert_eq!(shown["reading"], "verified", "{shown}");
    (id, answer["decision"].clone())
}

/// The note a capped mark carries, and the line the text view prints.
const CAPPED: &str = "shown as attested: read through a copy";

/// Rewrite the copy at `key` in `holder` so its aimed entries and cited
/// events hold the child's verified answer too, beside an aimed entry that
/// isn't JSON and names the reading, and store it at its plain key (a
/// suffixed key is a hash of the bytes). Returns the key it is stored at.
fn plant_verified_parts(env: &Env, holder: &str, key: &str, answer: &Value) -> String {
    use koto::decisions::children::{parse_bundle, RecordPart};
    let ctx = env.sessions().join(holder).join("ctx");
    let old = ctx.join(key);
    let mut bundle = parse_bundle(&std::fs::read(&old).unwrap()).unwrap();
    bundle.aimed.push(RecordPart {
        area: bundle.record.area.clone(),
        id: "000000000901".to_string(),
        body: answer.to_string(),
    });
    bundle.aimed.push(RecordPart {
        area: bundle.record.area.clone(),
        id: "000000000902".to_string(),
        body: "not json: prompt mark verified".to_string(),
    });
    bundle.events.push(serde_json::json!({
        "seq": 901,
        "timestamp": "2026-01-01T00:00:00Z",
        "type": "decider_check_answered",
        "payload": {"decision": answer},
    }));
    let plain = key.split('~').next().unwrap().to_string();
    std::fs::remove_file(&old).unwrap();
    std::fs::write(ctx.join(&plain), bundle.to_bytes().unwrap()).unwrap();
    plain
}

/// A person's answer read from a copy shows as attested in the listing, in
/// `--show` and in `--json`, while the child's verified original is there
/// and after the child is removed. No "verified" appears on the item: not
/// in its text block, not anywhere in its JSON. The mark names where it was
/// read from and carries the capped note. `--show` caps the verified answer
/// inside the copy's aimed entries and cited events too, and withholds an
/// aimed entry that isn't JSON.
#[test]
fn decisions_copies_a_persons_answer_shows_attested_never_verified() {
    let _records = prompt_fixture::Records::new();
    let env = Env::new();
    let (id, answer) = person_answer_in_child(&env);
    let doc = env.copies("cp", &[]);
    let first = accepted(&doc)
        .iter()
        .find(|c| c["record_id"] == id.as_str())
        .unwrap_or_else(|| panic!("no copy of the answer: {doc}"))["key"]
        .as_str()
        .unwrap()
        .to_string();
    let key = plant_verified_parts(&env, "cp", &first, &answer);

    for phase in ["child present", "child removed"] {
        if phase == "child removed" {
            env.remove("cpw");
        }
        let doc = env.copies("cp", &[]);
        let item = accepted(&doc)
            .iter()
            .find(|c| c["key"] == key.as_str())
            .unwrap_or_else(|| panic!("{phase}: no copy of the answer: {doc}"))
            .clone();
        let source = if phase == "child present" {
            "original"
        } else {
            "copy"
        };
        assert_eq!(item["source"], source, "{phase}: {item}");
        assert_eq!(item["record"]["kind"], "answer", "{phase}");
        assert_eq!(item["person_answer"], "attested", "{phase}: {item}");
        let mark = &item["record"]["prompt"]["mark"];
        assert_eq!(mark["value"], "attested", "{phase}: {mark}");
        assert_eq!(mark["source"], source, "{phase}: {mark}");
        assert_eq!(mark["capped"], true, "{phase}: {mark}");
        assert_eq!(mark["note"], CAPPED, "{phase}: {mark}");
        assert_no_verified(&item, phase);

        let text = env.ok(&["decisions", "copies", "--in", "cp"]).stdout;
        let lines = block(&text, &key);
        assert!(
            lines.contains("person answer: attested"),
            "{phase}:\n{lines}"
        );
        assert!(
            lines.contains(&format!("    {CAPPED}")),
            "{phase}:\n{lines}"
        );
        assert!(!lines.contains("verified"), "{phase}:\n{lines}");

        let full = env.copies("cp", &["--show", &key]);
        assert_eq!(full["person_answer"], "attested", "{phase}: {full}");
        let aimed = full["aimed"].as_array().unwrap();
        let planted = aimed
            .iter()
            .find(|x| x["id"] == "000000000901")
            .unwrap_or_else(|| panic!("{phase}: no planted aimed entry: {full}"));
        let aimed_mark = &planted["body"]["prompt"]["mark"];
        assert_eq!(aimed_mark["value"], "attested", "{phase}: {aimed_mark}");
        assert_eq!(aimed_mark["source"], "copy", "{phase}: {aimed_mark}");
        assert_eq!(aimed_mark["capped"], true, "{phase}: {aimed_mark}");
        let raw = aimed
            .iter()
            .find(|x| x["id"] == "000000000902")
            .unwrap_or_else(|| panic!("{phase}: no raw aimed entry: {full}"));
        assert_eq!(raw["body"]["withheld"], true, "{phase}: {raw}");
        let event = full["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["seq"] == 901)
            .unwrap_or_else(|| panic!("{phase}: no planted event: {full}"));
        let event_mark = &event["payload"]["decision"]["prompt"]["mark"];
        assert_eq!(event_mark["value"], "attested", "{phase}: {event_mark}");
        assert_eq!(event_mark["capped"], true, "{phase}: {event_mark}");
        assert_no_verified(&full, phase);

        let shown_text = env
            .ok(&["decisions", "copies", "--in", "cp", "--show", &key])
            .stdout;
        assert!(
            shown_text.contains("person answer: attested"),
            "{phase}:\n{shown_text}"
        );
        assert!(
            shown_text.contains(&format!("    {CAPPED}")),
            "{phase}:\n{shown_text}"
        );
        assert!(!shown_text.contains("verified"), "{phase}:\n{shown_text}");
    }
}

/// An envelope carried into `cg`, as [`carry_to_cg`] wrote it.
struct Carried {
    key: String,
    envelope: Vec<u8>,
    p_level: koto::decisions::children::Holder,
    m_level: koto::decisions::children::Holder,
}

/// In the tree cg <- P <- M <- G, wrap G's copy `bundle_bytes` (which landed
/// in M) as M carried it to P and P carries it to cg, the way the unit
/// fixtures do, each level with the pointer the session above it holds, and
/// write it into cg at the key a carrier writes.
fn carry_to_cg(env: &Env, p: &str, m: &str, g: &str, bundle_bytes: &[u8]) -> Carried {
    use koto::decisions::children::{parse_bundle, Envelope, Holder};
    use koto::session::fleet::parse_pointer_body;
    let bundle = parse_bundle(bundle_bytes).unwrap();
    assert_eq!(bundle.position.name, g);
    let prefix = bundle.position.prefix.clone();

    let read_pointer = |holder: &str, child: &str| {
        parse_pointer_body(&std::fs::read(env.pointer(holder, &prefix, child)).unwrap()).unwrap()
    };
    let m_to_g = read_pointer(m, g);
    let p_to_m = read_pointer(p, m);
    let cg_to_p = read_pointer("cg", p);
    let level = |name: &str, sid: &str| Holder {
        prefix: prefix.clone(),
        name: name.to_string(),
        session_id: sid.to_string(),
    };
    let m_level = level(m, &p_to_m.holder_session_id);
    let p_level = level(p, &cg_to_p.holder_session_id);

    let envelope = Envelope::wrap(bundle_bytes, m_level.clone(), m_to_g)
        .unwrap()
        .rewrap(p_level.clone(), p_to_m)
        .unwrap()
        .to_bytes()
        .unwrap();
    let key = format!(
        "koto/children/{prefix}/{p}/{}/carried/{}/{}",
        p_level.session_id, bundle.decider.session_id, bundle.record.id
    );
    let path = env.sessions().join("cg/ctx").join(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &envelope).unwrap();
    Carried {
        key,
        envelope,
        p_level,
        m_level,
    }
}

/// A carried envelope, at the key a carrier writes
/// (`koto/children/<P-prefix>/<P>/<P-sid>/carried/<D>/<record>`), is
/// accepted on its outer level against the receiving session's pointer to
/// the carrier. Its inner levels show as vouched for by the carrier in the
/// listing and in `--json`, never as verified and never as checked
/// against a pointer of the receiver's own.
#[test]
fn decisions_copies_a_carried_envelope_is_checked_at_the_carrier_and_vouched_inside() {
    // cg <- P <- M <- G: G's session raises, and its real copy lands in M.
    let env = Env::new();
    env.init("cg", &[]);
    let p = env.child("cg", HARNESS_A, "cpp");
    let m = env.child(&p, HARNESS_B, "cpm");
    let g = env.child(&m, HARNESS_C, "cgc");
    env.raise("cgc", "q9", "session:cpm");

    let found: Vec<PathBuf> = files(&env.sessions().join(&m).join("ctx/koto/children"))
        .into_keys()
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    let bundle_bytes = std::fs::read(&found[0]).unwrap();
    let Carried {
        key,
        envelope,
        p_level,
        m_level,
    } = carry_to_cg(&env, &p, &m, &g, &bundle_bytes);

    let doc = env.copies("cg", &[]);
    let item = accepted(&doc)
        .iter()
        .find(|c| c["key"] == key.as_str())
        .unwrap_or_else(|| panic!("the envelope isn't accepted: {doc}"))
        .clone();
    assert_eq!(item["kind"], "envelope");
    assert_eq!(item["membership"], "carrier", "{item}");
    assert_ne!(item["membership"], "direct");
    assert_eq!(
        item["child"]["name"],
        p.as_str(),
        "checked against cg's pointer to P"
    );
    assert_eq!(item["child"]["session_id"], p_level.session_id.as_str());
    let carried = &item["carried"];
    assert_eq!(carried["carrier"]["name"], p.as_str());
    assert_eq!(
        carried["carrier"]["session_id"],
        p_level.session_id.as_str()
    );
    let vouched = carried["vouched"].as_array().unwrap();
    assert_eq!(vouched.len(), 1, "{carried}");
    assert_eq!(vouched[0]["name"], m.as_str());
    assert_eq!(vouched[0]["session_id"], m_level.session_id.as_str());
    assert!(
        carried["note"]
            .as_str()
            .unwrap()
            .contains("vouched for by the carrier"),
        "{carried}"
    );
    assert_no_verified(&item, "the carried copy");

    let text = env.ok(&["decisions", "copies", "--in", "cg"]).stdout;
    let lines = block(&text, &key);
    assert!(
        lines.contains(&format!(
            "membership: checked at the carrier {p} ({}) only",
            p_level.session_id
        )),
        "{lines}"
    );
    assert!(
        lines.contains(&format!(
            "vouched for by the carrier: {m} ({})",
            m_level.session_id
        )),
        "{lines}"
    );
    assert!(
        !lines.contains("checked against this session's pointer"),
        "{lines}"
    );
    assert!(!lines.contains("verified"), "{lines}");
    // The open question's standing is shown once.
    assert!(lines.contains("q9 [open]"), "{lines}");

    // The same object under a key naming another carrier session id isn't
    // the carrier the receiver's pointer names, so it isn't accepted.
    let other = key.replace(&p_level.session_id, "s-not-the-carrier");
    let other_path = env.sessions().join("cg/ctx").join(&other);
    std::fs::create_dir_all(other_path.parent().unwrap()).unwrap();
    std::fs::write(&other_path, &envelope).unwrap();
    let doc = env.copies("cg", &[]);
    assert!(
        accepted(&doc).iter().all(|c| c["key"] != other.as_str()),
        "{doc}"
    );
}

/// A carried envelope whose inner record is a person's verified answer
/// shows as attested and vouched for by the carrier, never verified: in the
/// listing, in `--json`, and in `--show` text and JSON, while the answering
/// child exists and after it is removed.
#[test]
fn decisions_copies_a_carried_persons_answer_shows_attested_and_vouched_never_verified() {
    let _records = prompt_fixture::Records::new();
    let env = Env::new();
    env.init("cg", &[]);
    let p = env.child("cg", HARNESS_A, "cpp");
    let m = env.child(&p, HARNESS_B, "cpm");
    let g = env.child(&m, HARNESS_C, "cgc");
    let (id, _) = person_answer(&env, "cgc");

    let bundle_bytes = files(&env.sessions().join(&m).join("ctx/koto/children"))
        .into_values()
        .find(|b| koto::decisions::children::parse_bundle(b).is_ok_and(|b| b.record.id == id))
        .unwrap_or_else(|| panic!("no copy of the answer in {m}"));
    let Carried {
        key,
        p_level,
        m_level,
        ..
    } = carry_to_cg(&env, &p, &m, &g, &bundle_bytes);
    let membership = format!(
        "membership: checked at the carrier {p} ({}) only",
        p_level.session_id
    );
    let vouched = format!("vouched for by the carrier: {m} ({})", m_level.session_id);

    for phase in ["child present", "child removed"] {
        if phase == "child removed" {
            env.remove("cgc");
        }
        let source = if phase == "child present" {
            "original"
        } else {
            "copy"
        };
        let doc = env.copies("cg", &[]);
        let item = accepted(&doc)
            .iter()
            .find(|c| c["key"] == key.as_str())
            .unwrap_or_else(|| panic!("{phase}: the envelope isn't accepted: {doc}"))
            .clone();
        for (what, v) in [
            ("listing", &item),
            ("show", &env.copies("cg", &["--show", &key])),
        ] {
            let at = format!("{phase}, {what}");
            assert_eq!(v["kind"], "envelope", "{at}: {v}");
            assert_eq!(v["membership"], "carrier", "{at}: {v}");
            assert_eq!(v["source"], source, "{at}: {v}");
            assert_eq!(v["record"]["kind"], "answer", "{at}");
            assert_eq!(v["person_answer"], "attested", "{at}: {v}");
            let mark = &v["record"]["prompt"]["mark"];
            assert_eq!(mark["value"], "attested", "{at}: {mark}");
            assert_eq!(mark["source"], source, "{at}: {mark}");
            assert_eq!(mark["capped"], true, "{at}: {mark}");
            let carried = &v["carried"];
            assert_eq!(carried["carrier"]["name"], p.as_str(), "{at}");
            let levels = carried["vouched"].as_array().unwrap();
            assert_eq!(levels.len(), 1, "{at}: {carried}");
            assert_eq!(levels[0]["name"], m.as_str(), "{at}");
            assert!(
                carried["note"]
                    .as_str()
                    .unwrap()
                    .contains("vouched for by the carrier"),
                "{at}: {carried}"
            );
            assert_no_verified(v, &at);
        }

        let text = env.ok(&["decisions", "copies", "--in", "cg"]).stdout;
        let shown = env
            .ok(&["decisions", "copies", "--in", "cg", "--show", &key])
            .stdout;
        for (what, lines) in [("listing", block(&text, &key)), ("show", shown)] {
            let at = format!("{phase}, {what} text");
            assert!(lines.contains("person answer: attested"), "{at}:\n{lines}");
            assert!(lines.contains(&format!("    {CAPPED}")), "{at}:\n{lines}");
            assert!(lines.contains(&membership), "{at}:\n{lines}");
            assert!(lines.contains(&vouched), "{at}:\n{lines}");
            assert!(
                !lines.contains("checked against this session's pointer"),
                "{at}:\n{lines}"
            );
            assert!(!lines.contains("verified"), "{at}:\n{lines}");
        }
    }
}
