//! `koto session cleanup` of a superseded run that a later session of its
//! run counts an answer or pass-up through (koto#1101).
//!
//! A question waiting on a run, or on the anchor holding it, is answered
//! by the run's successor: the answer counts because the successor
//! continues the run the question waits on, which koto works out from the
//! superseded run's marker and the successor's continues link. Removing the
//! superseded run takes the marker away, so the answer stops counting and
//! the question reads open again. A plain cleanup refuses such a run with
//! `holds_question`, naming the question, its raiser and the later session;
//! `--force` still removes it.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` pointed into its own temporary directory, and with
//! every variable koto reads an identity or backend from removed. The cloud
//! case runs against the in-process endpoint in `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use assert_fs::TempDir;
use serde_json::{json, Value};

const CLEARED_ENV: [&str; 11] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_DISPATCHER_ANCHOR",
    "KOTO_DISPATCHER_PREFIX",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
    "KOTO_TEST_DECISIONS_FAULT",
];

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// A workflow that can end at a failure terminal, which the terminal tick
/// keeps, so a later run can resume it with `--continues --supersede`.
const FAILING: &str = r#"---
name: failing
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [done, fail]
    transitions:
      - target: done
        when:
          go: done
      - target: failed
        when:
          go: fail
  done:
    terminal: true
  failed:
    terminal: true
    failure: true
---

## work

Work.

## done

Done.

## failed

Failed.
"#;

/// A retention short enough for a test to wait out.
const FAST: [(&str, &str); 1] = [("KOTO_RETENTION_KEEP", "1s")];

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}\n{}", self.stdout, self.stderr))
    }
}

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    /// The bucket stand-in, for a store under the cloud backend.
    cloud: Option<fake_s3::FakeS3>,
}

const BUCKET: &str = "koto-succession";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        std::fs::write(root.join("failing.md"), FAILING).unwrap();
        Env {
            _tmp: tmp,
            root,
            cloud: None,
        }
    }

    /// A store under the cloud backend, its bucket the stand-in.
    fn cloud() -> Self {
        let env = Env::new();
        std::fs::create_dir_all(env.root.join("cache")).unwrap();
        Env {
            cloud: Some(fake_s3::FakeS3::start(BUCKET)),
            ..env
        }
    }

    /// The local session directories.
    fn sessions(&self) -> PathBuf {
        match self.cloud {
            Some(_) => self.root.join("home/.koto/sessions"),
            None => self.root.join("sessions"),
        }
    }

    fn try_run(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        if let Some(s3) = &self.cloud {
            let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
            cmd.env_clear()
                .env("PATH", format!("{}:{}", koto_dir.display(), SYSTEM_PATH))
                .env("HOME", self.root.join("home"))
                .env(
                    koto_command::TEST_ACCOUNT_HOME,
                    koto_command::test_account_home(),
                )
                .env("XDG_CACHE_HOME", self.root.join("cache"))
                .env("KOTO_SESSION_BACKEND", "cloud")
                .env("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint())
                .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
                .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
                .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
                .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
                .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key");
        } else {
            cmd.env("HOME", self.root.join("home"));
            cmd.env("KOTO_HOME", self.root.join("home"));
            cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.args(args).output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn run(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.try_run(env, args);
        assert_eq!(
            out.code, 0,
            "expected success from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    /// Start workflow `name`, held by `anchor` when one is named, with
    /// `extra` arguments.
    fn init(&self, name: &str, anchor: Option<&str>, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        let env: Vec<(&str, &str)> = anchor.map(|a| ("KOTO_ANCHOR", a)).into_iter().collect();
        self.run(&env, &args);
    }

    /// Open the anchor of harness session `harness`, dispatched by
    /// `dispatcher` when one is named, and return its name.
    fn anchor(&self, harness: &str, dispatcher: Option<&str>) -> String {
        let env: Vec<(&str, &str)> = dispatcher
            .map(|d| ("KOTO_DISPATCHER_ANCHOR", d))
            .into_iter()
            .collect();
        let harness = format!("--harness-session={harness}");
        let out = self.run(
            &env,
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor= line: {}", out.stdout))
            .to_string()
    }

    /// Raise a question in `raiser` waiting on `recipient`; its decision id
    /// and identity.
    fn raise(&self, raiser: &str, recipient: &str) -> (String, String) {
        let r = format!("recipient={recipient}");
        let v = self
            .run(
                &[],
                &[
                    "decisions",
                    "record",
                    raiser,
                    "--kind",
                    "escalate",
                    "--outcome",
                    "escalated",
                    "--subject",
                    "question=is the schema final?",
                    "--subject",
                    "text=is the schema final?",
                    "--subject",
                    &r,
                    "--by",
                    "session",
                ],
            )
            .json();
        let id = v["id"].as_str().unwrap().to_string();
        let identity = format!("{}/{id}", v["decision"]["session"]["id"].as_str().unwrap());
        (id, identity)
    }

    fn answer(&self, raiser: &str, id: &str, in_session: &str) {
        self.run(
            &[],
            &[
                "decisions",
                "answer",
                raiser,
                id,
                "--in",
                in_session,
                "--by",
                "session",
                "--text",
                "yes, it is final",
            ],
        );
    }

    /// The identities `koto decisions open --at <at>` lists.
    fn open_at(&self, at: &str) -> Vec<String> {
        let v = self.run(&[], &["decisions", "open", "--at", at]).json();
        v["questions"]
            .as_array()
            .unwrap_or_else(|| panic!("no questions: {v}"))
            .iter()
            .map(|q| q["identity"].as_str().unwrap().to_string())
            .collect()
    }

    fn cleanup(&self, name: &str, extra: &[&str]) -> Out {
        let mut args = vec!["session", "cleanup", name];
        args.extend_from_slice(extra);
        self.try_run(&[], &args)
    }

    fn exists(&self, name: &str) -> bool {
        self.sessions().join(name).is_dir()
    }
}

/// `old`, a worker `w` asking `old` a question, `new` superseding `old` and
/// answering it: the question's id and identity.
fn answered_by_successor(env: &Env) -> (String, String) {
    env.init("old", None, &[]);
    // Under the cloud backend the supersede copies its marker into this
    // host's copy of the run only when that copy has a context area.
    std::fs::write(env.root.join("note.txt"), "n").unwrap();
    let note = env.root.join("note.txt");
    env.run(
        &[],
        &[
            "context",
            "add",
            "old",
            "note",
            "--from-file",
            note.to_str().unwrap(),
        ],
    );
    env.init("w", None, &[]);
    let (id, identity) = env.raise("w", "session:old");
    env.init("new", None, &["--continues", "old", "--supersede"]);
    env.answer("w", &id, "new");
    assert!(
        env.open_at("w").is_empty(),
        "the successor's answer closes it"
    );
    (id, identity)
}

/// The `holds_question` refusal of `name`, with nothing removed, holding
/// exactly `held` for `identity` with `by` and `raiser`.
fn assert_continued(env: &Env, out: &Out, name: &str, held: &str, identity: &str, by: &str) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err = &out.json()["error"];
    assert_eq!(err["code"], "holds_question", "{err}");
    assert_eq!(
        err["questions"],
        json!([{"question": identity, "held": held, "by": by, "raiser": "w"}]),
        "{err}"
    );
    assert_eq!(
        err["force_command"],
        format!("koto session cleanup {name} --force"),
        "{err}"
    );
    let message = err["message"].as_str().unwrap();
    for named in [identity, by, "raised by w"] {
        assert!(
            message.contains(named),
            "the message names {named}: {message}"
        );
    }
    assert!(env.exists(name), "nothing is removed");
}

#[test]
fn cleanup_refuses_a_superseded_run_whose_successor_answered_through_it() {
    let env = Env::new();
    let (_, identity) = answered_by_successor(&env);
    let out = env.cleanup("old", &[]);
    assert_continued(&env, &out, "old", "continued_answer", &identity, "new");
    let message = out.json()["error"]["message"].as_str().unwrap().to_string();
    for says in [
        "lifts by itself once the question's raiser is removed",
        "answering or passing the question again doesn't lift it",
        "a question already answered can't be withdrawn",
        "only its raiser can close it or pass it to a person",
    ] {
        assert!(
            message.contains(says),
            "the refusal says {says:?}: {message}"
        );
    }
    assert!(
        !message.contains("Answer, reverse or pass the question first"),
        "answering or passing again doesn't lift it, so the refusal doesn't say to: {message}"
    );
    assert!(env.open_at("w").is_empty(), "the question stays closed");
}

#[test]
fn force_still_removes_it_and_the_question_reopens() {
    let env = Env::new();
    let (_, identity) = answered_by_successor(&env);
    let out = env.cleanup("old", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.json()["orphaned_questions"],
        json!([{"question": identity, "held": "continued_answer", "by": "new", "raiser": "w"}]),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.contains("warning: removed 'old' with --force"),
        "{}",
        out.stderr
    );
    assert!(!env.exists("old"));
    assert_eq!(env.open_at("w"), vec![identity]);
}

#[test]
fn every_run_before_the_answering_one_is_refused_in_a_longer_succession() {
    let env = Env::new();
    env.init("old", None, &[]);
    env.init("w", None, &[]);
    let (id, identity) = env.raise("w", "session:old");
    env.init("mid", None, &["--continues", "old", "--supersede"]);
    env.init("new", None, &["--continues", "mid", "--supersede"]);
    env.answer("w", &id, "new");
    assert!(env.open_at("w").is_empty());
    for name in ["mid", "old"] {
        let out = env.cleanup(name, &[]);
        assert_continued(&env, &out, name, "continued_answer", &identity, "new");
    }
    assert!(env.open_at("w").is_empty());
}

#[test]
fn a_superseded_run_whose_removal_reopens_nothing_is_removed_as_before() {
    let env = Env::new();
    env.init("old", None, &[]);
    env.init("w", None, &[]);
    env.init("new", None, &["--continues", "old", "--supersede"]);
    // The successor answers a question waiting on itself: that answer
    // counts without the run it continues.
    let (id, _) = env.raise("w", "session:new");
    env.answer("w", &id, "new");
    let out = env.cleanup("old", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["cleaned_up"], true, "{v}");
    assert!(v.get("orphaned_questions").is_none(), "{v}");
    assert_eq!(
        out.stderr.trim(),
        "warning: removed 'old', which the retention rule would have kept: continued by new \
         (alive)",
        "only the retention warning, as before"
    );
    assert!(env.open_at("w").is_empty());
}

#[test]
fn removing_the_answering_successor_is_judged_as_before() {
    // The successor holds the answer itself: the existing `answer` hold,
    // and nothing about the succession.
    let env = Env::new();
    let (_, identity) = answered_by_successor(&env);
    let out = env.cleanup("new", &[]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.json()["error"]["questions"],
        json!([{"question": identity, "held": "answer"}])
    );
}

/// The current addressee of `identity` in the open read at `at`.
fn addressee(env: &Env, at: &str, identity: &str) -> String {
    let v = env.run(&[], &["decisions", "open", "--at", at]).json();
    let q = v["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["identity"] == identity)
        .unwrap_or_else(|| panic!("{identity} not open: {v}"));
    format!(
        "{}:{}",
        q["addressee"]["kind"].as_str().unwrap(),
        q["addressee"]["name"].as_str().unwrap()
    )
}

/// `old` dispatched by `boss`, a worker `w` asking `old`, and `new`
/// superseding `old` and passing the question up to `boss`: the question's
/// id and identity.
fn passed_up_by_successor(env: &Env) -> (String, String) {
    env.init("boss", None, &[]);
    env.init("old", None, &[]);
    // A session passes a question up to its dispatcher; the successor
    // takes over the run's.
    env.run(&[], &["session", "link", "old", "--dispatched-by", "boss"]);
    env.init("w", None, &[]);
    let (id, identity) = env.raise("w", "session:old");
    env.init("new", None, &["--continues", "old", "--supersede"]);
    env.run(
        &[],
        &[
            "decisions",
            "readdress",
            "w",
            &id,
            "--in",
            "new",
            "--to",
            "session:boss",
            "--by",
            "session",
            "--reason",
            "the boss decides this",
        ],
    );
    assert_eq!(addressee(env, "w", &identity), "session:boss");
    (id, identity)
}

#[test]
fn cleanup_refuses_a_superseded_run_whose_successor_passed_the_question_up_through_it() {
    let env = Env::new();
    let (_, identity) = passed_up_by_successor(&env);
    let out = env.cleanup("old", &[]);
    assert_continued(&env, &out, "old", "continued_pass_up", &identity, "new");
    let message = out.json()["error"]["message"].as_str().unwrap().to_string();
    for says in [
        "lifts by itself once the question's raiser is removed",
        "the raiser withdrawing a question still open also lifts it",
    ] {
        assert!(
            message.contains(says),
            "the refusal says {says:?}: {message}"
        );
    }
    assert_eq!(addressee(&env, "w", &identity), "session:boss");
    let forced = env.cleanup("old", &["--force"]);
    assert_eq!(forced.code, 0, "{}\n{}", forced.stdout, forced.stderr);
    assert_eq!(
        addressee(&env, "w", &identity),
        "session:old",
        "forced, the question goes back to the addressee it had before"
    );
}

#[test]
fn an_answer_resting_on_the_successors_pass_up_names_the_successor() {
    // The session the successor passed the question to answers it, as the
    // refusal used to advise: the answer counts only through the pass-up,
    // so the run is still held, for the successor's entry.
    let env = Env::new();
    let (id, identity) = passed_up_by_successor(&env);
    env.answer("w", &id, "boss");
    assert!(env.open_at("w").is_empty());
    let out = env.cleanup("old", &[]);
    assert_continued(&env, &out, "old", "continued_answer", &identity, "new");
    assert!(env.open_at("w").is_empty());
}

#[test]
fn the_raiser_withdrawing_a_passed_up_question_lifts_the_hold() {
    let env = Env::new();
    let (id, _) = passed_up_by_successor(&env);
    env.run(
        &[],
        &[
            "decisions",
            "answer",
            "w",
            &id,
            "--in",
            "w",
            "--outcome",
            "withdrawn",
            "--reason",
            "no longer needed",
            "--by",
            "session",
        ],
    );
    let out = env.cleanup("old", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!env.exists("old"));
}

#[test]
fn removing_the_raiser_lifts_the_hold_by_itself() {
    let env = Env::new();
    answered_by_successor(&env);
    let out = env.cleanup("old", &[]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let raiser = env.cleanup("w", &[]);
    assert_eq!(raiser.code, 0, "{}\n{}", raiser.stdout, raiser.stderr);
    let out = env.cleanup("old", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!env.exists("old"));
}

#[test]
fn after_a_forced_removal_the_successor_can_no_longer_act_on_the_question() {
    let env = Env::new();
    let (id, identity) = answered_by_successor(&env);
    let forced = env.cleanup("old", &["--force"]);
    assert_eq!(forced.code, 0, "{}\n{}", forced.stdout, forced.stderr);
    assert!(
        forced
            .stderr
            .contains("only its raiser can close it or pass it to a person"),
        "the warning says who can still act: {}",
        forced.stderr
    );
    assert_eq!(addressee(&env, "w", &identity), "session:old");
    let again = env.try_run(
        &[],
        &[
            "decisions",
            "answer",
            "w",
            &id,
            "--in",
            "new",
            "--by",
            "session",
            "--text",
            "again",
        ],
    );
    assert_eq!(again.code, 2, "{}\n{}", again.stdout, again.stderr);
    assert!(
        again.stdout.contains("isn't the question's addressee"),
        "{}",
        again.stdout
    );
}

#[test]
fn cleanup_refuses_the_superseded_run_of_a_taken_over_anchor() {
    // A worker under the lane's anchor asks the anchor; the lane is handed
    // to a run under a new anchor, which answers for the anchor it took
    // over (koto#1023).
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.init("lanerun", Some(&old_anchor), &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.init("w", Some(&worker_anchor), &[]);
    let (id, identity) = env.raise("w", &format!("anchor:{old_anchor}"));
    let new_anchor = env.anchor("lane2", Some(&top));
    env.init(
        "lanerun2",
        Some(&new_anchor),
        &["--continues", "lanerun", "--supersede"],
    );
    env.answer("w", &id, "lanerun2");
    assert!(
        env.open_at("w").is_empty(),
        "the successor answers for the anchor"
    );
    let out = env.cleanup("lanerun", &[]);
    assert_continued(
        &env,
        &out,
        "lanerun",
        "continued_answer",
        &identity,
        "lanerun2",
    );
    assert!(env.open_at("w").is_empty());
    let forced = env.cleanup("lanerun", &["--force"]);
    assert_eq!(forced.code, 0, "{}\n{}", forced.stdout, forced.stderr);
    assert_eq!(
        env.open_at("w"),
        vec![identity],
        "forced, the question reopens"
    );
}

#[test]
fn a_cloud_cleanup_refuses_it_and_deletes_nothing_from_the_bucket() {
    let env = Env::cloud();
    let (_, identity) = answered_by_successor(&env);
    let s3 = env.cloud.as_ref().unwrap();
    let keys = s3.keys();
    assert!(
        keys.iter().any(|k| k.contains("old")),
        "the bucket holds the run: {keys:?}"
    );
    s3.clear_requests();
    let out = env.cleanup("old", &[]);
    assert_continued(&env, &out, "old", "continued_answer", &identity, "new");
    let deletes: Vec<String> = s3
        .requests()
        .iter()
        .filter(|r| r.method == "DELETE" || r.method == "POST")
        .map(|r| format!("{} {}", r.method, r.key))
        .collect();
    assert!(deletes.is_empty(), "the refusal deleted: {deletes:?}");
    assert_eq!(s3.keys(), keys);
    assert!(env.open_at("w").is_empty(), "the question stays closed");
}

/// `old` ended at its failure terminal, a worker `w` asking it, and `new`
/// resuming it with `--continues --supersede`, answering the question and
/// finishing, with the retention waited out: `old`'s hierarchy is released
/// from its own stop while `w` is alive. The question's identity.
fn failed_run_resumed_and_answered(env: &Env) -> String {
    let failing = env.root.join("failing.md");
    let failing = failing.to_str().unwrap();
    env.run(&FAST, &["init", "old", "--template", failing]);
    env.run(&FAST, &["next", "old", "--with-data", r#"{"go":"fail"}"#]);
    assert!(
        env.exists("old"),
        "a run ended at a failure terminal is kept"
    );
    env.init("w", None, &[]);
    let (id, identity) = env.raise("w", "session:old");
    env.run(
        &FAST,
        &[
            "init",
            "new",
            "--template",
            failing,
            "--continues",
            "old",
            "--supersede",
        ],
    );
    env.answer("w", &id, "new");
    env.run(&FAST, &["next", "new", "--with-data", r#"{"go":"done"}"#]);
    assert!(env.open_at("w").is_empty());
    std::thread::sleep(std::time::Duration::from_secs(2));
    identity
}

#[test]
fn session_prune_keeps_a_released_run_its_successor_answered_through() {
    let env = Env::new();
    failed_run_resumed_and_answered(&env);
    let out = env.run(&FAST, &["session", "prune", "--all", "--apply"]);
    assert!(env.exists("old"), "prune kept old: {}", out.stdout);
    assert!(
        out.stdout.contains("is continued by new"),
        "the prune says why it kept old: {}",
        out.stdout
    );
    assert!(env.open_at("w").is_empty(), "the question stays closed");
}

#[test]
fn workspace_prune_keeps_a_released_run_its_successor_answered_through() {
    let env = Env::new();
    failed_run_resumed_and_answered(&env);
    let out = env.try_run(&FAST, &["workspace", "prune", "--root", "old", "--yes"]);
    assert!(
        env.exists("old"),
        "workspace prune kept old: {}\n{}",
        out.stdout,
        out.stderr
    );
    assert!(env.open_at("w").is_empty(), "the question stays closed");
}

#[test]
fn prune_removes_the_released_run_once_the_raiser_is_gone() {
    let env = Env::new();
    failed_run_resumed_and_answered(&env);
    let raiser = env.cleanup("w", &[]);
    assert_eq!(raiser.code, 0, "{}\n{}", raiser.stdout, raiser.stderr);
    env.run(&FAST, &["session", "prune", "--all", "--apply"]);
    assert!(!env.exists("old"), "with the raiser gone, old is pruned");
}

#[test]
fn cleanup_refuses_the_superseded_run_a_takeover_carry_counts_through() {
    // The successor under the new anchor carries the worker's question,
    // waiting on the anchor it took over, to itself: the carry counts only
    // through the takeover, so removing the old run would send the
    // question back to the old anchor.
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.init("lanerun", Some(&old_anchor), &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.init("w", Some(&worker_anchor), &[]);
    let (id, identity) = env.raise("w", &format!("anchor:{old_anchor}"));
    let new_anchor = env.anchor("lane2", Some(&top));
    env.init(
        "lanerun2",
        Some(&new_anchor),
        &["--continues", "lanerun", "--supersede"],
    );
    env.run(
        &[],
        &[
            "decisions",
            "carry",
            "--in",
            "lanerun2",
            "--by",
            "session",
            "--to",
            "session:lanerun2",
            "--reason",
            "the lane was handed over",
            "--",
            "w",
            &id,
        ],
    );
    assert_eq!(addressee(&env, "w", &identity), "session:lanerun2");
    let out = env.cleanup("lanerun", &[]);
    assert_continued(
        &env,
        &out,
        "lanerun",
        "continued_pass_up",
        &identity,
        "lanerun2",
    );
    assert_eq!(addressee(&env, "w", &identity), "session:lanerun2");
    let forced = env.cleanup("lanerun", &["--force"]);
    assert_eq!(forced.code, 0, "{}\n{}", forced.stdout, forced.stderr);
    assert_eq!(
        addressee(&env, "w", &identity),
        format!("anchor:{old_anchor}"),
        "forced, the question goes back to the old anchor"
    );
}
