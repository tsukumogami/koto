//! The item rule of `koto session needed` (issue 1049): a path stays
//! needed while a session anchored under it holds an undecided question or
//! need, a copy it still owes, or an open copy in its reserved area, until
//! the responsible session inherits or dismisses the item.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, and every variable koto reads an identity from
//! removed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 12] = [
    "KOTO_TEST_DECISION_FAULT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
    "KOTO_TEST_NEEDED_READ_PROBE",
    "KOTO_TEST_PATH_INDEX_SKIP_WAITS_ROW",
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
    anchors: std::cell::Cell<u32>,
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
        Env {
            _tmp: tmp,
            root,
            anchors: std::cell::Cell::new(0),
        }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn ws(&self) -> PathBuf {
        self.root.join("ws")
    }

    fn run_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        self.run_in(&self.ws(), envs, args)
    }

    fn run_in(&self, dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(dir);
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

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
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

    /// A session started outside the workspace, so it isn't under the
    /// path the tests ask about.
    fn init(&self, name: &str) {
        let template = self.root.join("work.md");
        let args = ["init", name, "--template", template.to_str().unwrap()];
        let out = self.run_in(&self.root.join("home"), &[], &args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }

    /// [`Env::init`] with `extra` flags.
    fn init_args(&self, name: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    /// The prefix copies and links are keyed by in this store, as the
    /// children pointer of an anchor opened for it names it.
    fn store_prefix(&self) -> String {
        self.init("prefix-probe");
        self.anchor(Some("prefix-probe"));
        let dispatched = self.sessions().join("prefix-probe/ctx/koto/dispatched");
        let mut names = std::fs::read_dir(dispatched).unwrap();
        let name = names.next().unwrap().unwrap().file_name();
        name.to_string_lossy().into_owned()
    }

    fn init_env(&self, envs: &[(&str, &str)], name: &str) {
        let template = self.root.join("work.md");
        let args = ["init", name, "--template", template.to_str().unwrap()];
        let out = self.run_env(envs, &args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }

    /// A new anchor opened in the workspace, under a harness session of
    /// its own, dispatched by `parent` when one is named; its name.
    fn anchor(&self, parent: Option<&str>) -> String {
        let n = self.anchors.get() + 1;
        self.anchors.set(n);
        let harness = format!("3f1e2a9c-0b7d-4e55-a1b2-{n:012}");
        let by = parent.map(|p| format!("--dispatched-by={p}"));
        let mut args = vec![
            "session",
            "anchor",
            "open",
            "--harness-session",
            &harness,
            "--source",
            "startup",
        ];
        if let Some(by) = &by {
            args.push(by);
        }
        let opened = self.ok(&args);
        opened
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout))
            .to_string()
    }

    /// `session` started under an anchor dispatched by `parent`.
    fn child(&self, parent: &str, session: &str) -> String {
        let anchor = self.anchor(Some(parent));
        self.init_env(&[("KOTO_ANCHOR", anchor.as_str())], session);
        anchor
    }

    /// `session` started under an anchor no session dispatched.
    fn orphan(&self, session: &str) -> String {
        let anchor = self.anchor(None);
        self.init_env(&[("KOTO_ANCHOR", anchor.as_str())], session);
        anchor
    }

    /// Raise a question in `raiser` to `recipient`; its identity.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        self.raise_with(&[], raiser, question, recipient, &[])
    }

    fn raise_with(
        &self,
        envs: &[(&str, &str)],
        raiser: &str,
        question: &str,
        recipient: &str,
        extra: &[&str],
    ) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let mut args = vec![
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
        ];
        for pair in extra {
            args.push("--subject");
            args.push(pair);
        }
        args.extend_from_slice(&["--by", "session"]);
        let out = self.run_env(envs, &args);
        assert_eq!(out.code, 0, "{args:?}\n{}\n{}", out.stdout, out.stderr);
        identity_of(&out.json())
    }

    fn finish(&self, session: &str) {
        self.ok(&["next", session, "--with-data", r#"{"go":"go"}"#]);
    }

    fn remove(&self, name: &str) {
        self.ok(&["session", "cleanup", name, "--force"]);
        assert!(
            !self.sessions().join(name).exists(),
            "{name} is still there"
        );
    }

    fn inherit(&self, identity: &str, recorder: &str) {
        self.ok(&[
            "decisions",
            "inherit",
            identity,
            "--in",
            recorder,
            "--by",
            "session",
        ]);
    }

    fn dismiss(&self, identity: &str, recorder: &str) {
        self.ok(&[
            "decisions",
            "dismiss",
            identity,
            "--in",
            recorder,
            "--by",
            "session",
            "--disposition",
            "obsolete",
            "--reason",
            "gone stale",
        ]);
    }

    /// `koto session needed [flags] <ws>`.
    fn needed_env(&self, envs: &[(&str, &str)], flags: &[&str]) -> Out {
        let ws = self.ws();
        let mut args = vec!["session", "needed"];
        args.extend_from_slice(flags);
        args.push(ws.to_str().unwrap());
        self.run_env(envs, &args)
    }

    /// The exit code and answer line: the last stdout line on exit 0 or 1,
    /// the last stderr line on exit 2.
    fn answer(&self, flags: &[&str]) -> (i32, String) {
        let out = self.needed_env(&[], flags);
        let text = if out.code == 2 {
            &out.stderr
        } else {
            &out.stdout
        };
        let line = text.lines().last().unwrap_or("").to_string();
        (out.code, line)
    }

    /// Every file and directory under the sessions base and its fleet
    /// directory, with its mode and bytes.
    fn store_hash(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
        let mut out = BTreeMap::new();
        let mut stack = vec![self.sessions(), self.root.join("fleet")];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let meta = std::fs::symlink_metadata(&p).unwrap();
                let mode = meta.permissions().mode();
                if meta.is_dir() {
                    out.insert(p.clone(), (mode, Vec::new()));
                    stack.push(p);
                } else {
                    out.insert(p.clone(), (mode, std::fs::read(&p).unwrap_or_default()));
                }
            }
        }
        out
    }
}

impl Env {
    /// `name`'s session id, from its state file's header: the directory the
    /// record-time writer spools its owed copies under.
    fn session_id(&self, name: &str) -> String {
        let text = std::fs::read_to_string(
            self.sessions()
                .join(name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap();
        let header: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }
}

/// Raise an action need in `raiser` for the owner; its identity.
fn raise_need(env: &Env, raiser: &str) -> String {
    let need = serde_json::json!({
        "need_kind": "action",
        "context": "The release is cut from main tonight.",
        "problem": "The new default changes every user's cache path.",
        "options": [
            {"label": "yes", "meaning": "done", "reason": "The migration note covers it."},
            {"label": "no", "meaning": "declined", "reason": "Users would lose their caches."}
        ]
    });
    let file = env.root.join("need.json");
    std::fs::write(&file, serde_json::to_vec(&need).unwrap()).unwrap();
    let out = env.ok(&[
        "decisions",
        "record",
        raiser,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=Ship the new cache default?",
        "--subject",
        "text=cache default",
        "--subject",
        "recipient=person:owner",
        "--need-file",
        file.to_str().unwrap(),
        "--by",
        "session",
    ]);
    identity_of(&out.json())
}

/// `<session id>/<decision id>` of the record a `decisions record` printed.
fn identity_of(out: &Value) -> String {
    format!(
        "{}/{}",
        out["decision"]["session"]["id"].as_str().unwrap(),
        out["id"].as_str().unwrap()
    )
}

/// The decision id part of an identity.
fn did(identity: &str) -> &str {
    identity.rsplit('/').next().unwrap()
}

/// A parent `cp` outside the workspace and a child `cpw` anchored in it
/// that raised one question to `cp`; the question's identity.
fn parent_and_child(env: &Env) -> String {
    env.init("cp");
    env.child("cp", "cpw");
    env.raise("cpw", "q1", "session:cp")
}

/// An open question in a finished child keeps the path, with and without
/// `--owner-ended`, naming the child, the item and the responsible session.
#[test]
fn needed_items_an_open_question_keeps_a_finished_child() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");

    let want = format!("needed: session cpw has undecided question {identity} for cp");
    assert_eq!(env.answer(&[]), (1, want.clone()));
    assert_eq!(env.answer(&["--owner-ended"]), (1, want));
}

/// An inherit releases the item, and so does a dismissal: with nothing
/// else keeping the path it is no longer needed.
#[test]
fn needed_items_inherit_and_dismiss_release_the_item() {
    for dismiss in [false, true] {
        let env = Env::new();
        let identity = parent_and_child(&env);
        env.finish("cpw");
        assert_eq!(env.answer(&[]).0, 1);
        if dismiss {
            env.dismiss(&identity, "cp");
        } else {
            env.inherit(&identity, "cp");
        }
        let (code, line) = env.answer(&[]);
        assert_eq!(code, 0, "dismiss={dismiss}: {line}");
    }
}

/// A running child with an open item stays needed under `--owner-ended`,
/// with the item line ahead of the run line; once the item is answered,
/// `--owner-ended` releases the path as before.
#[test]
fn needed_items_owner_ended_no_longer_releases_an_open_item() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    for flags in [&["--owner-ended"][..], &[]] {
        let (code, line) = env.answer(flags);
        assert_eq!(code, 1, "{line}");
        assert!(
            line.contains("has undecided question"),
            "item first: {line}"
        );
    }

    env.ok(&[
        "decisions",
        "answer",
        "cpw",
        did(&identity),
        "--in",
        "cp",
        "--by",
        "session",
        "--text",
        "yes",
    ]);
    let (code, line) = env.answer(&["--owner-ended"]);
    assert_eq!(code, 0, "{line}");
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "the run still keeps it: {line}");
    assert!(!line.contains("undecided"), "{line}");
}

/// A need renders as `need`, and two items carry the count ahead of the
/// names.
#[test]
fn needed_items_a_need_and_the_count() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    let identity = raise_need(&env, "cpw");
    env.finish("cpw");
    assert_eq!(
        env.answer(&[]),
        (
            1,
            format!("needed: session cpw has undecided need {identity} for cp")
        )
    );

    env.raise("cpw", "q2", "session:cp");
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1);
    assert!(
        line.starts_with("needed (2 items): session cpw has undecided "),
        "{line}"
    );
}

/// A session no reachable session is responsible for keeps its path, with
/// and without `--owner-ended`, and nothing is written; once an owner
/// adopts it the line names the adopter.
#[test]
fn needed_items_no_reachable_session_then_adopted() {
    let env = Env::new();
    let anchor = env.orphan("lone");
    let identity = env.raise("lone", "q1", "session:lone");
    env.finish("lone");
    let before = env.store_hash();
    let want =
        format!("needed: session lone has undecided question {identity} for no reachable session");
    assert_eq!(env.answer(&[]), (1, want.clone()));
    assert_eq!(env.answer(&["--owner-ended"]), (1, want));
    assert_eq!(env.store_hash(), before, "needed wrote something");

    let boss = env.anchor(None);
    env.ok(&["session", "link", &anchor, "--adopted-by", &boss]);
    assert_eq!(
        env.answer(&[]),
        (
            1,
            format!("needed: session lone has undecided question {identity} for {boss}")
        )
    );
}

/// Long names are cut from the end so the line fits 200 bytes, and the
/// count is never cut, in the ordinary line and the no-reachable one.
#[test]
fn needed_items_long_names_fit_the_line() {
    let env = Env::new();
    let parent = format!("p{}", "a".repeat(120));
    let child = format!("c{}", "b".repeat(120));
    env.init(&parent);
    env.child(&parent, &child);
    let to = format!("session:{parent}");
    env.raise(&child, "q1", &to);
    env.raise(&child, "q2", &to);
    env.finish(&child);
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(line.len() <= 200, "{} bytes: {line}", line.len());
    assert!(line.starts_with("needed (2 items): session cbbb"), "{line}");
    assert!(line.contains(" has undecided question "), "{line}");
    assert!(line.contains(" for paaa"), "{line}");

    let env = Env::new();
    let lone = format!("l{}", "d".repeat(150));
    env.orphan(&lone);
    let to = format!("session:{lone}");
    env.raise(&lone, "q1", &to);
    env.raise(&lone, "q2", &to);
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(line.len() <= 200, "{} bytes: {line}", line.len());
    assert!(line.starts_with("needed (2 items): session lddd"), "{line}");
    assert!(line.ends_with(" for no reachable session"), "{line}");
}

/// A copy still owed from a session under the path keeps it.
#[test]
fn needed_items_an_owed_copy_keeps_the_path() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    env.finish("cpw");
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 0, "{line}");
    let spool = env
        .root
        .join("fleet/owed-copies")
        .join(env.session_id("cpw"));
    std::fs::create_dir_all(&spool).unwrap();
    std::fs::write(spool.join("000000000001"), b"{}").unwrap();
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(
        line.contains("session cpw has undecided owed copy"),
        "{line}"
    );
}

/// The parent `cp`, itself anchored in the workspace, holds an open copy
/// from a child that is gone: the copy keeps the path. An unlinked copy
/// keeps nothing.
#[test]
fn needed_items_an_open_copy_from_a_gone_child_keeps_its_holder() {
    let env = Env::new();
    env.orphan("cp");
    env.child("cp", "cpw");
    let identity = env.raise("cpw", "q1", "session:cp");
    env.finish("cpw");
    env.finish("cp");
    env.remove("cpw");

    let want =
        format!("needed: session cp has undecided question {identity} for no reachable session");
    assert_eq!(env.answer(&[]), (1, want));

    let doc = env
        .ok(&["decisions", "copies", "--in", "cp", "--json"])
        .json();
    let copy = &doc["accepted"][0];
    let pointer = env
        .sessions()
        .join("cp/ctx/koto/dispatched")
        .join(copy["child"]["prefix"].as_str().unwrap())
        .join(copy["child"]["name"].as_str().unwrap());
    std::fs::remove_file(&pointer).unwrap();
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 0, "an unlinked copy keeps nothing: {line}");
}

/// `cp`, anchored in the workspace, and its children `cpw` and `cpz`;
/// `cpw` raised a question with content to `cpz`. The question's identity
/// and the prompt header and lines to answer it with.
fn copy_with_content(env: &Env) -> (String, String, Vec<Value>) {
    env.orphan("cp");
    env.child("cp", "cpw");
    env.child("cp", "cpz");
    let lines = prompt_fixture::lines("accepted");
    let (question, labels) = prompt_fixture::shown(&lines, 1);
    let content = prompt_fixture::content(&question, &labels);
    let packet = format!("packet={}", prompt_fixture::packet(&content));
    let identity = env.raise_with(&[], "cpw", "which-way", "session:cpz", &[&packet]);
    let file = env.root.join("content");
    std::fs::write(&file, &content).unwrap();
    let written = env
        .ok(&[
            "decisions",
            "content",
            "write",
            "cpw",
            did(&identity),
            "--file",
            file.to_str().unwrap(),
        ])
        .json();
    let header = written["prompt_header"].as_str().unwrap().to_string();
    (identity, header, lines)
}

/// Finish `cpw`, `cpz` and `cp`, and remove both children.
fn children_gone(env: &Env) {
    for s in ["cpw", "cpz", "cp"] {
        env.finish(s);
    }
    env.remove("cpw");
    env.remove("cpz");
}

/// A person's verified answer, recorded in a sibling child and read from
/// its accepted copy once both children are gone, closes the question's
/// copy for the keep rule though the copy shows the answer as attested.
#[test]
fn needed_items_a_person_answer_in_a_gone_childs_copy_releases_the_keep() {
    let env = Env::new();
    let (identity, _, _) = copy_with_content(&env);
    children_gone(&env);
    let want =
        format!("needed: session cp has undecided question {identity} for no reachable session");
    assert_eq!(env.answer(&[]), (1, want), "the open copy keeps the path");

    let env = Env::new();
    answered_in_a_copy(&env);
    children_gone(&env);
    let doc = env
        .ok(&["decisions", "copies", "--in", "cp", "--json"])
        .json();
    assert!(
        doc.to_string().contains("attested"),
        "the copy shows the answer as attested: {doc}"
    );
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 0, "the copied person answer releases it: {line}");
}

/// [`copy_with_content`], with the question answered by a person in `cpz`;
/// the question's identity.
fn answered_in_a_copy(env: &Env) -> String {
    let (identity, header, lines) = copy_with_content(env);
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
            "cpw",
            did(&identity),
            "--in",
            "cpz",
            "--by",
            "person:owner",
            "--prompt",
            &prompt,
        ],
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    identity
}

/// An unreadable decision area exits 2 when nothing else keeps the path,
/// and 1 when something does.
#[test]
fn needed_items_an_unreadable_area_is_undecided_unless_something_keeps() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    env.finish("cpw");
    let area = env.sessions().join("cpw/ctx/koto/decisions");
    std::fs::create_dir_all(&area).unwrap();
    let lock = |mode| std::fs::set_permissions(&area, std::fs::Permissions::from_mode(mode));
    lock(0o000).unwrap();
    if std::fs::read_dir(&area).is_ok() {
        // A user the mode doesn't stop (root): nothing to test.
        lock(0o700).unwrap();
        return;
    }
    let (code, line) = env.answer(&[]);
    lock(0o700).unwrap();
    assert_eq!(code, 2, "{line}");
    assert!(line.contains("can't be read"), "{line}");

    env.child("cp", "cpx");
    env.raise("cpx", "q1", "session:cp");
    lock(0o000).unwrap();
    let (code, line) = env.answer(&[]);
    lock(0o700).unwrap();
    assert_eq!(code, 1, "{line}");
    assert!(
        line.contains("session cpx has undecided question"),
        "{line}"
    );
}

/// A question a session outside the path raised to one under it keeps the
/// path: through the index's waits row, and with the row missing through
/// the exact scan.
#[test]
fn needed_items_a_question_waiting_on_a_session_under_the_path() {
    for skip in [false, true] {
        let env = Env::new();
        env.init("cp");
        env.child("cp", "cpw");
        env.finish("cpw");
        env.init("asker");
        let envs: &[(&str, &str)] = if skip {
            &[("KOTO_TEST_PATH_INDEX_SKIP_WAITS_ROW", "1")]
        } else {
            &[]
        };
        let identity = env.raise_with(envs, "asker", "q1", "session:cpw", &[]);
        assert_eq!(
            env.answer(&[]),
            (
                1,
                format!("needed: session cpw has undecided question {identity} for cp")
            ),
            "skip={skip}"
        );
    }
}

/// Each session under the path, and the one responsible session they
/// share, is read at most once per call; the store is unchanged.
#[test]
fn needed_items_reads_each_session_once() {
    let env = Env::new();
    env.init("cp");
    for c in ["c1", "c2", "c3"] {
        env.child("cp", c);
        env.raise(c, "q1", "session:cp");
        env.finish(c);
    }
    let before = env.store_hash();
    let out = env.needed_env(&[("KOTO_TEST_NEEDED_READ_PROBE", "1")], &[]);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("needed (3 items): session c1 "),
        "{}",
        out.stdout
    );
    let mut reads: BTreeMap<&str, usize> = BTreeMap::new();
    for l in out
        .stderr
        .lines()
        .filter(|l| l.starts_with("koto: needed: read "))
    {
        *reads.entry(l).or_default() += 1;
    }
    for c in ["c1", "c2", "c3"] {
        let line = format!("koto: needed: read decisions {c}");
        assert!(reads.contains_key(line.as_str()), "{reads:?}");
    }
    assert!(
        reads.contains_key("koto: needed: read decisions cp"),
        "the responsible session is read: {reads:?}"
    );
    for (line, n) in &reads {
        assert_eq!(*n, 1, "{line} read {n} times");
    }
    assert_eq!(env.store_hash(), before, "needed wrote something");
}

// ===== One store, every place that keeps a session =====

/// The undecided items `cp` is kept for, its own and those it holds copies
/// of, as each place that keeps a session answers: the hierarchy judge, the
/// terminal tick, a parent's sweep, cleanup and `koto session needed` (by
/// its exit code and which of `identities` its line names).
fn held_at_every_site(env: &Env, identities: &[&str]) -> BTreeMap<&'static str, Vec<String>> {
    use koto::decisions::questions::{orphans, sweep_hold, tick_hold, TickHold};
    let backend = koto::session::Backend::Local(koto::session::local::LocalBackend::with_base_dir(
        env.sessions(),
    ));
    let items = |hold: Option<TickHold>| match hold {
        Some(TickHold::Copies(held)) => {
            assert!(held.unreadable.is_empty(), "{held:?}");
            held.identities()
        }
        Some(TickHold::Open(own)) => own,
        None => Vec::new(),
        Some(other) => panic!("held for something else: {other:?}"),
    };
    let held = orphans(&backend, "cp");
    let mut cleanup: Vec<String> = held.holds.iter().map(|h| h.identity.clone()).collect();
    cleanup.extend(held.copies.identities());
    let report = env.ok(&["session", "hierarchy", "cp", "--json"]).json();
    let judged = report["keepers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| k["name"] == "cp")
        .flat_map(|k| {
            let list = |key: &str| k[key].as_array().cloned().unwrap_or_default();
            let copies = list("orphaned_copies");
            let copied = copies.into_iter().map(|o| o["identity"].clone());
            list("open_questions").into_iter().chain(copied)
        })
        .map(|id| id.as_str().unwrap().to_string())
        .collect();
    let (code, line) = env.answer(&[]);
    assert!(code == 0 || code == 1, "{line}");
    let needed: Vec<String> = identities
        .iter()
        .filter(|id| line.contains(*id))
        .map(|id| id.to_string())
        .collect();
    assert_eq!(needed.is_empty(), code == 0, "{line}");
    BTreeMap::from([
        ("judge", judged),
        ("tick", items(tick_hold(&backend, "cp"))),
        ("sweep", items(sweep_hold(&backend, "cp"))),
        ("cleanup", cleanup),
        ("needed", needed),
    ])
}

/// The answer [`held_at_every_site`] gives when each place keeps `cp` for
/// `want`.
fn every_site(want: &[&str]) -> BTreeMap<&'static str, Vec<String>> {
    ["judge", "tick", "sweep", "cleanup", "needed"]
        .into_iter()
        .map(|site| (site, want.iter().map(|w| w.to_string()).collect()))
        .collect()
}

/// `cp`, dispatched by `boss`, finished while it holds the only copy of the
/// question of its force-removed worker `cpw`: the question's identity and
/// the tick's answer.
fn parent_of_a_removed_worker(env: &Env) -> (String, Value) {
    env.init("boss");
    env.child("boss", "cp");
    env.child("cp", "cpw");
    let identity = env.raise("cpw", "q1", "session:cp");
    env.finish("cpw");
    env.remove("cpw");
    let tick = env
        .ok(&["next", "cp", "--with-data", r#"{"go":"go"}"#])
        .json();
    (identity, tick)
}

/// A force-removed worker's undecided question, left only as its parent's
/// copy, keeps the parent at the judge, the terminal tick, the sweep,
/// cleanup and `needed`. Once the parent dismisses it, every one of them
/// releases the parent and a plain cleanup removes it. Once the parent
/// takes it over, every one of them keeps the parent for its own new item
/// and no longer for the copy, until that item is closed too.
#[test]
fn orphaned_open_copy_keeps_and_releases_its_holder_at_every_site() {
    for dismiss in [true, false] {
        let env = Env::new();
        let (identity, tick) = parent_of_a_removed_worker(&env);
        let item = serde_json::json!([
            {"identity": identity, "kind": "question", "child": "cpw"}
        ]);
        assert_eq!(
            tick["retention"],
            serde_json::json!({
                "retained": true, "reason": "orphaned_copy", "orphaned_copies": item,
            }),
            "{tick}"
        );
        let id = identity.as_str();
        assert_eq!(held_at_every_site(&env, &[id]), every_site(&[id]));

        let out = env.run(&["session", "cleanup", "cp"]);
        assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
        let err = &out.json()["error"];
        assert_eq!(err["code"], "holds_question", "{err}");
        assert_eq!(err["orphaned_copies"], item, "{err}");
        let message = err["message"].as_str().unwrap();
        for part in [
            id,
            "koto decisions inherit",
            "koto decisions dismiss",
            "koto session cleanup cp --force",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
        assert!(env.sessions().join("cp").exists());

        if dismiss {
            env.dismiss(&identity, "cp");
        } else {
            let taken = env
                .ok(&["decisions", "inherit", id, "--in", "cp", "--by", "session"])
                .json();
            let own = taken["item_identity"].as_str().unwrap();
            assert_eq!(held_at_every_site(&env, &[id, own]), every_site(&[own]));
            env.dismiss(own, "boss");
        }
        assert_eq!(
            held_at_every_site(&env, &[id]),
            every_site(&[]),
            "dismiss={dismiss}"
        );
        env.ok(&["session", "cleanup", "cp"]);
        assert!(!env.sessions().join("cp").exists());
    }
}

/// A person's answer read from a removed child's copy closes the item at
/// every place that keeps a session, as it does for `needed`; without the
/// answer each one keeps the holder.
#[test]
fn orphaned_open_copy_answered_by_a_person_releases_every_site() {
    let env = Env::new();
    let (identity, _, _) = copy_with_content(&env);
    children_gone(&env);
    let id = identity.as_str();
    assert_eq!(held_at_every_site(&env, &[id]), every_site(&[id]));

    let env = Env::new();
    let identity = answered_in_a_copy(&env);
    children_gone(&env);
    let id = identity.as_str();
    assert_eq!(held_at_every_site(&env, &[id]), every_site(&[]));
}

/// `--force` removes a holder and warns what went with it; a pin refuses
/// the removal even with `--force`.
#[test]
fn orphaned_open_copy_goes_with_force_but_not_past_a_pin() {
    let env = Env::new();
    let (identity, _) = parent_of_a_removed_worker(&env);
    env.ok(&["session", "pin", "cp", "--reason", "x"]);
    for extra in [None, Some("--force")] {
        let mut args = vec!["session", "cleanup", "cp"];
        args.extend(extra);
        let out = env.run(&args);
        assert_eq!(out.code, 2, "{args:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
        assert!(env.sessions().join("cp").exists());
    }
    env.ok(&["session", "unpin", "cp"]);
    let out = env.ok(&["session", "cleanup", "cp", "--force"]);
    assert!(
        out.stderr.contains(&identity) && out.stderr.contains("removed child cpw"),
        "{}",
        out.stderr
    );
    assert!(!env.sessions().join("cp").exists());
}

/// `koto init --replace-terminal` refuses to replace a holder, naming the
/// item.
#[test]
fn orphaned_open_copy_refuses_a_same_name_replace() {
    let env = Env::new();
    let (identity, _) = parent_of_a_removed_worker(&env);
    let template = env.root.join("work.md");
    let out = env.run(&[
        "init",
        "cp",
        "--template",
        template.to_str().unwrap(),
        "--replace-terminal",
    ]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["code"], "holds_question", "{v}");
    assert_eq!(v["orphaned_copies"][0]["identity"], identity, "{v}");
    assert!(env.sessions().join("cp").exists());
}

// ===== koto session ensure (issue 1050) =====

impl Env {
    /// `koto session ensure [flags] <ws>`.
    fn ensure(&self, flags: &[&str]) -> Out {
        let ws = self.ws();
        let mut args = vec!["session", "ensure"];
        args.extend_from_slice(flags);
        args.push(ws.to_str().unwrap());
        self.run(&args)
    }

    /// The files `name`'s owed copies are spooled in.
    fn spooled(&self, name: &str) -> Vec<String> {
        let dir = self
            .root
            .join("fleet/owed-copies")
            .join(self.session_id(name));
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }
}

// ===== A copy still owed, every place that keeps a session =====

impl Env {
    /// Raise a question in `raiser` to `cp` with a writer that stops before
    /// it puts the copy, so the copy stays owed; its identity.
    fn raise_owed(&self, raiser: &str) -> String {
        let before = self.spooled(raiser);
        let out = self.run_env(
            &[("KOTO_TEST_DECISION_FAULT", "after-publish")],
            &[
                "decisions",
                "record",
                raiser,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=q1",
                "--subject",
                "text=what about q1?",
                "--subject",
                "recipient=session:cp",
                "--by",
                "session",
            ],
        );
        assert_ne!(out.code, 0, "the fault stops the writer");
        let mut after = self.spooled(raiser);
        after.retain(|id| !before.contains(id));
        assert_eq!(after.len(), 1, "{}", out.stderr);
        format!("{}/{}", self.session_id(raiser), after[0])
    }

    /// Dismiss in `recorder` the question a running child raised.
    fn dismiss_running(&self, identity: &str, recorder: &str) {
        self.ok(&[
            "decisions",
            "dismiss",
            identity,
            "--in",
            recorder,
            "--by",
            "session",
            "--disposition",
            "obsolete",
            "--reason",
            "gone stale",
            "--owner-ended",
        ]);
    }

    /// Make `name` refuse any copy (`open` false), or take them again.
    fn takes_copies(&self, name: &str, open: bool) {
        let area = self.sessions().join(name).join("ctx/koto/children");
        std::fs::create_dir_all(&area).unwrap();
        let mode = if open { 0o700 } else { 0o500 };
        std::fs::set_permissions(&area, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The command a session under the workspace is told to deliver with.
    fn ensure_command(&self) -> String {
        format!("koto session ensure {}", self.ws().to_str().unwrap())
    }
}

/// `cpw`, finished, owing `cp` the copy of a question `cp` has dismissed,
/// so nothing but the owed copy can keep it; `cp` refuses copies. The
/// copy's identity and the terminal tick's answer.
fn finished_owing(env: &Env) -> (String, Value) {
    env.init("cp");
    env.child("cp", "cpw");
    let identity = env.raise_owed("cpw");
    env.dismiss_running(&identity, "cp");
    env.takes_copies("cp", false);
    let tick = env
        .ok(&["next", "cpw", "--with-data", r#"{"go":"go"}"#])
        .json();
    (identity, tick)
}

/// Which of the places that keep a session keep `cpw` for what it owes:
/// the copies each names, and whether it names the unchecked mark.
fn owing_at_every_site(env: &Env) -> BTreeMap<&'static str, (Vec<String>, bool)> {
    use koto::decisions::questions::{orphans, sweep_hold, tick_hold, TickHold};
    let backend = koto::session::Backend::Local(koto::session::local::LocalBackend::with_base_dir(
        env.sessions(),
    ));
    let owed = |hold: Option<TickHold>| match hold {
        Some(TickHold::Copies(held)) => (held.owed.copies, held.owed.unchecked),
        None => (Vec::new(), false),
        Some(other) => panic!("held for something else: {other:?}"),
    };
    let removal = orphans(&backend, "cpw").copies.owed;
    let report = env.ok(&["session", "hierarchy", "cpw", "--json"]).json();
    let judged = report["keepers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|k| k["name"] == "cpw")
        .map(|k| {
            let copies = k["owed_copies"].as_array().cloned().unwrap_or_default();
            let copies = copies.iter().map(|c| c.as_str().unwrap().to_string());
            (copies.collect(), k["copies_unchecked"] == true)
        })
        .unwrap_or_default();
    let (_, line) = env.answer(&["--owner-ended"]);
    let sid = env.session_id("cpw");
    let spooled = env.spooled("cpw").into_iter();
    let needed = spooled
        .filter(|id| line.contains(id.as_str()))
        .map(|id| format!("{sid}/{id}"))
        .collect();
    BTreeMap::from([
        ("judge", judged),
        ("tick", owed(tick_hold(&backend, "cpw"))),
        ("sweep", owed(sweep_hold(&backend, "cpw"))),
        ("cleanup", (removal.copies, removal.unchecked)),
        ("needed", (needed, line.contains(".copies-unchecked"))),
    ])
}

fn owing_everywhere(
    copies: &[&str],
    unchecked: bool,
) -> BTreeMap<&'static str, (Vec<String>, bool)> {
    let copies: Vec<String> = copies.iter().map(|c| c.to_string()).collect();
    ["judge", "tick", "sweep", "cleanup", "needed"]
        .into_iter()
        .map(|site| (site, (copies.clone(), unchecked)))
        .collect()
}

/// A copy that fails its one retry at the terminal tick keeps the session
/// at every place, each naming the copy and the command that delivers it;
/// once `ensure` delivers it, every one releases the session.
#[test]
fn an_owed_copy_keeps_its_session_at_every_site_until_ensure_delivers_it() {
    if nix_is_root() {
        return;
    }
    let env = Env::new();
    let (identity, tick) = finished_owing(&env);
    let id = identity.as_str();
    let command = env.ensure_command();
    assert_eq!(
        tick["retention"],
        serde_json::json!({
            "retained": true, "reason": "owed_copy", "owed_copies": [id],
            "ensure_command": command,
        }),
        "{tick}"
    );
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[id], false));

    let out = env.run(&["session", "cleanup", "cpw"]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err = &out.json()["error"];
    assert_eq!(err["code"], "holds_question", "{err}");
    assert_eq!(err["owed_copies"], serde_json::json!([id]), "{err}");
    assert_eq!(err["ensure_command"], command.as_str(), "{err}");
    let message = err["message"].as_str().unwrap();
    let deliver = message.find(&command).expect(message);
    let force = message.find("--force").expect(message);
    assert!(message.contains(id) && deliver < force, "{message}");

    let template = env.root.join("work.md");
    let out = env.run(&[
        "init",
        "cpw",
        "--template",
        template.to_str().unwrap(),
        "--replace-terminal",
    ]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["owed_copies"], serde_json::json!([id]));
    assert!(env.sessions().join("cpw").exists());

    env.takes_copies("cp", true);
    assert_eq!(env.ensure(&[]).code, 0);
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[], false));
    env.ok(&["session", "cleanup", "cpw"]);
    assert!(!env.sessions().join("cpw").exists());
}

/// The mark of copies never checked keeps the session at the same places
/// until a run of `ensure` has checked them.
#[test]
fn copies_never_checked_keep_their_session_at_every_site_until_ensure_checks_them() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    env.ok(&[
        "next",
        "cpw",
        "--with-data",
        r#"{"go":"go"}"#,
        "--no-cleanup",
    ]);
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[], false));
    std::fs::write(env.sessions().join("cpw/.copies-unchecked"), b"").unwrap();
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[], true));
    let out = env.run(&["session", "cleanup", "cpw"]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err = &out.json()["error"];
    assert_eq!(err["copies_unchecked"], true, "{err}");
    assert_eq!(
        err["ensure_command"],
        env.ensure_command().as_str(),
        "{err}"
    );

    assert_eq!(env.ensure(&[]).code, 0);
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[], false));
    env.ok(&["session", "cleanup", "cpw"]);
}

/// `cpw`'s only open item is a need, which doesn't keep it at its terminal
/// tick, and `cp` refuses its copies: the refusal keeps it, at every place,
/// so the need isn't lost with it. Once a copy is accepted it is released.
#[test]
fn a_refused_copy_keeps_a_finished_child_whose_only_open_item_is_a_need() {
    let env = Env::new();
    env.init("cp");
    env.init_args("cpw", &["--dispatched-by", "cp"]);
    let sid = env.session_id("cpw");
    // A link under this child's id whose body names another session: nothing
    // vouches for the child, and no write replaces it.
    let prefix = env.store_prefix();
    let link = env
        .sessions()
        .join("cp/ctx/koto/child-links")
        .join(&prefix)
        .join("cpw")
        .join(&sid);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::fs::write(
        &link,
        r#"{"v":1,"holder_session_id":"s-other","machine":"m","at":"2026-12-04T10:00:00.000Z"}"#,
    )
    .unwrap();

    raise_need(&env, "cpw");
    assert!(env.spooled("cpw").is_empty(), "refused, so not owed");
    // It isn't stopped from recording.
    let second = env.raise("cpw", "q2", "session:cp");
    env.ok(&[
        "decisions",
        "moot",
        "--in",
        "cpw",
        "--by",
        "session",
        "--reason",
        "not needed",
        "--",
        "cpw",
        did(&second),
    ]);
    let tick = env
        .ok(&["next", "cpw", "--with-data", r#"{"go":"go"}"#])
        .json();
    assert_eq!(tick["retention"]["reason"], "owed_copy", "{tick}");
    assert_eq!(tick["retention"]["copies_unchecked"], true, "{tick}");
    assert!(env.sessions().join("cpw").exists());
    assert_eq!(env.ensure(&[]).code, 1, "nothing vouches for it yet");
    assert!(env.sessions().join("cpw/.copies-unchecked").exists());

    std::fs::remove_file(&link).unwrap();
    let out = env.ensure(&[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!env.sessions().join("cpw/.copies-unchecked").exists());
    let doc = env
        .ok(&["decisions", "copies", "--in", "cp", "--open", "--json"])
        .json();
    assert_eq!(doc["items"].as_array().unwrap().len(), 1, "{doc}");
}

/// The terminal tick delivers an owed copy itself, so one put that never
/// happened doesn't hold the finished session.
#[test]
fn the_terminal_tick_delivers_an_owed_copy_and_lets_the_session_go() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    let identity = env.raise_owed("cpw");
    env.dismiss_running(&identity, "cp");
    let tick = env
        .ok(&["next", "cpw", "--with-data", r#"{"go":"go"}"#])
        .json();
    assert_ne!(tick["retention"]["reason"], "owed_copy", "{tick}");
    assert!(env.spooled("cpw").is_empty(), "{tick}");
    assert!(copy_in(&env, "cp", &identity), "the copy never arrived");
    assert_eq!(owing_at_every_site(&env), owing_everywhere(&[], false));
    env.ok(&["session", "cleanup", "cpw"]);
}

/// `--force` still removes a session that owes a copy, and warns that the
/// copy wasn't delivered.
#[test]
fn an_owed_copy_goes_with_force() {
    if nix_is_root() {
        return;
    }
    let env = Env::new();
    let (identity, _) = finished_owing(&env);
    let out = env.ok(&["session", "cleanup", "cpw", "--force"]);
    assert!(
        out.stderr.contains(&identity) && out.stderr.contains("nothing was delivered"),
        "{}",
        out.stderr
    );
    assert!(!env.sessions().join("cpw").exists());
}

/// Whether `holder`'s reserved area holds the copy of `identity`.
fn copy_in(env: &Env, holder: &str, identity: &str) -> bool {
    let mut dirs = vec![env.sessions().join(holder).join("ctx/koto/children")];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                dirs.push(e.path());
            } else if e.path().ends_with(identity) {
                return true;
            }
        }
    }
    false
}

/// A record whose writer stopped after publishing it, before its copy was
/// put, leaves the copy owed and the path needed. `ensure` puts it and
/// clears the spool, `needed` then names only the open question, and a
/// second `ensure` writes nothing.
#[test]
fn ensure_pays_a_copy_a_stopped_writer_left_owed() {
    let env = Env::new();
    env.init("cp");
    let anchor = env.child("cp", "cpw");
    let fault = [("KOTO_TEST_DECISION_FAULT", "after-publish")];
    let q = "question=q1";
    let t = "text=what about q1?";
    let r = "recipient=session:cp";
    let args = [
        "decisions",
        "record",
        "cpw",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        q,
        "--subject",
        t,
        "--subject",
        r,
        "--by",
        "session",
    ];
    let stopped = env.run_env(&fault, &args);
    assert_ne!(stopped.code, 0, "the fault stops the writer");
    assert_eq!(env.spooled("cpw").len(), 1, "{}", stopped.stderr);
    // The open question, and the copy still owed for it.
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(line.starts_with("needed (2 items): session cpw"), "{line}");

    let out = env.ensure(&[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let summary = out.json();
    // Every session under the path is visited, the child's anchor with it.
    let visited = summary["visited"].as_array().unwrap();
    for name in ["cpw", anchor.as_str()] {
        assert!(visited.contains(&serde_json::json!(name)), "{visited:?}");
    }
    assert_eq!(summary["written"].as_array().unwrap().len(), 1);
    assert!(env.spooled("cpw").is_empty());
    // Only the question is left.
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(
        line.starts_with("needed: session cpw has undecided question"),
        "{line}"
    );

    let before = env.store_hash();
    let again = env.ensure(&[]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(again.json()["written"], serde_json::json!([]));
    assert_eq!(env.store_hash(), before, "a second run wrote something");
}

/// With the child's whole chain gone, `ensure` hands the child on with a
/// line on stderr and writes nothing, and `needed` still keeps the path
/// for no reachable session. `--owner-ended` changes neither.
#[test]
fn ensure_writes_nothing_for_a_child_with_no_reachable_session() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    env.remove("cp");
    let before = env.store_hash();

    for flags in [&[][..], &["--owner-ended"]] {
        let out = env.ensure(flags);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["unreached"], serde_json::json!(["cpw"]));
        let lines: Vec<&str> = out
            .stderr
            .lines()
            .filter(|l| l.contains("has no reachable session to copy to"))
            .collect();
        assert_eq!(lines.len(), 1, "{}", out.stderr);
        assert!(lines[0].contains("session cpw"), "{}", lines[0]);
        assert_eq!(env.store_hash(), before, "ensure wrote something");
    }

    // `--owner-ended` is a flag only: with an environment variable that
    // names it set and the flag left off, ensure answers as it does without.
    let plain = env.ensure(&[]);
    let ws = env.ws();
    let with_env = env.run_env(
        &[
            ("KOTO_OWNER_ENDED", "1"),
            ("OWNER_ENDED", "true"),
            ("KOTO_SESSION_ENSURE_OWNER_ENDED", "1"),
        ],
        &["session", "ensure", ws.to_str().unwrap()],
    );
    assert_eq!(
        (with_env.code, &with_env.stdout, &with_env.stderr),
        (plain.code, &plain.stdout, &plain.stderr)
    );
    assert_eq!(env.store_hash(), before);

    assert_eq!(
        env.answer(&[]),
        (
            1,
            format!(
                "needed: session cpw has undecided question {identity} for no reachable session"
            )
        )
    );
}

/// A store `ensure` can't write to leaves what it marked owed and exits
/// non-zero, and `needed` keeps the path for the owed copy.
#[test]
fn ensure_exits_non_zero_when_the_receiving_store_refuses_the_write() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    env.raise("cpw", "q1", "session:cp");
    env.finish("cpw");
    // Lose the copy, then make the parent's store read-only.
    let cp = env.sessions().join("cp");
    let mut stack = vec![cp.clone()];
    let mut copies = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.components().any(|c| c.as_os_str() == "children") {
                copies.push(p);
            }
        }
    }
    assert_eq!(copies.len(), 1, "{copies:?}");
    std::fs::remove_file(&copies[0]).unwrap();
    let mut dirs = vec![cp.clone()];
    let mut all = Vec::new();
    while let Some(d) = dirs.pop() {
        all.push(d.clone());
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.path().is_dir() {
                dirs.push(e.path());
            }
        }
    }
    if nix_is_root() {
        return;
    }
    for d in &all {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    let out = env.ensure(&[]);
    for d in all.iter().rev() {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("still owed"), "{}", out.stderr);
    assert_eq!(env.spooled("cpw").len(), 1);
    // The open question and the copy still owed for it.
    let (code, line) = env.answer(&[]);
    assert_eq!(code, 1, "{line}");
    assert!(line.starts_with("needed (2 items): session cpw"), "{line}");
}

/// A session with nothing open, whose record has no copy: when `ensure`
/// can't list the receiving session's area it can't tell the copy is
/// missing, so it leaves the session marked unchecked and `needed` keeps
/// the path, with or without `--owner-ended`. The next run lands the copy
/// and the path is released.
#[test]
fn ensure_that_cannot_list_keeps_the_path_for_a_settled_decision() {
    if nix_is_root() {
        return;
    }
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    let identity = env.raise("cpw", "q1", "session:cp");
    env.finish("cpw");
    env.dismiss(&identity, "cp");
    assert_eq!(env.answer(&["--owner-ended"]).0, 0);

    // Lose the copy, then make the area it belongs in unreadable.
    let area = env.sessions().join("cp/ctx/koto/children");
    let mut stack = vec![area.clone()];
    let mut copies = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                copies.push(e.path());
            }
        }
    }
    assert_eq!(copies.len(), 1, "{copies:?}");
    std::fs::remove_file(&copies[0]).unwrap();
    let chmod = |mode| {
        std::fs::set_permissions(&area, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    chmod(0o000);
    let out = env.ensure(&["--owner-ended"]);
    chmod(0o700);
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(env.spooled("cpw").is_empty());
    for flags in [&[][..], &["--owner-ended"]] {
        assert_eq!(
            env.answer(flags),
            (
                1,
                "needed: session cpw has undecided owed copy .copies-unchecked for cp".to_string()
            )
        );
    }

    let out = env.ensure(&["--owner-ended"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(copies[0].exists());
    assert_eq!(env.answer(&["--owner-ended"]).0, 0);
    let before = env.store_hash();
    let out = env.ensure(&["--owner-ended"]);
    assert_eq!(out.json()["written"], serde_json::json!([]));
    assert_eq!(env.store_hash(), before);
}

/// `koto decisions backfill-copies` writes the copy a session is missing,
/// and nothing the second time.
#[test]
fn backfill_copies_writes_a_missing_copy_once() {
    let env = Env::new();
    env.init("cp");
    env.child("cp", "cpw");
    env.raise("cpw", "q1", "session:cp");
    let cp = env.sessions().join("cp");
    let mut stack = vec![cp];
    let mut copies = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.components().any(|c| c.as_os_str() == "children") {
                copies.push(p);
            }
        }
    }
    assert_eq!(copies.len(), 1, "{copies:?}");
    let bytes = std::fs::read(&copies[0]).unwrap();
    std::fs::remove_file(&copies[0]).unwrap();

    let out = env.ok(&["decisions", "backfill-copies", "cpw"]);
    assert_eq!(out.json()["written"].as_array().unwrap().len(), 1);
    let again: Value = serde_json::from_slice(&std::fs::read(&copies[0]).unwrap()).unwrap();
    let was: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(again["record"], was["record"]);

    let before = env.store_hash();
    let out = env.ok(&["decisions", "backfill-copies", "cpw"]);
    assert_eq!(out.json()["written"], serde_json::json!([]));
    assert_eq!(env.store_hash(), before);

    let missing = env.run(&["decisions", "backfill-copies", "nobody"]);
    assert_ne!(missing.code, 0);
}

fn nix_is_root() -> bool {
    std::fs::metadata("/proc/self")
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0)
        .unwrap_or(false)
}
