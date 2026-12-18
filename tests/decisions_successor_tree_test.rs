//! A superseding successor takes over its predecessor's place on the
//! fleet tree (issue 978). After `koto init S --continues P --supersede`,
//! S is in every tree P was in, whether or not P has a dispatcher, so:
//!
//! - a question waiting on P, or raised below it, can be carried to S, or
//!   to a session superseding S in turn;
//! - S may moot such a question, as P could from its place on the chain;
//! - S is the new root when P was a root, so S may settle on intent.
//!
//! A carry to a session that is neither in the raiser's tree nor
//! superseding a session in it is still refused `recipient_outside_tree`
//! with nothing written.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` pointed into its own temporary directory, and with
//! every variable koto reads an identity from removed.

#![cfg(unix)]

#[path = "support/continues_fixture.rs"]
mod continues_fixture;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 6] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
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

/// A raised question: its raiser, its id, its identity and when it was
/// raised.
struct Question {
    raiser: String,
    id: String,
    identity: String,
    time: String,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env { _tmp: tmp, root }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn run(&self, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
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
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    fn supersede(&self, succ: &str, pred: &str) {
        self.init(succ, &["--continues", pred, "--supersede"]);
    }

    /// Raise `question` in `raiser` to `recipient`. A raise to a person
    /// cites an undecided attempt recorded in `raiser` first and carries a
    /// shaped packet (DESIGN-typed-needs.md, Decision 6).
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> Question {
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
            "--by",
            "session",
        ];
        let parts = recipient.starts_with("person:").then(|| {
            let what = format!("what=could not decide {question}");
            let attempt = self
                .ok(&[
                    "decisions",
                    "record",
                    raiser,
                    "--kind",
                    "judgment",
                    "--outcome",
                    "settled",
                    "--subject",
                    &what,
                    "--subject",
                    "result=undecided",
                    "--by",
                    "session",
                ])
                .json();
            let labels = ["yes".to_string(), "no".to_string()];
            let content = prompt_fixture::content(&format!("what about {question}?"), &labels);
            (
                format!("packet={}", prompt_fixture::packet(&content)),
                format!("{raiser}:{}", attempt["id"].as_str().unwrap()),
            )
        });
        if let Some((packet, basis)) = &parts {
            args.extend(["--subject", packet.as_str(), "--basis", basis.as_str()]);
        }
        let out = self.ok(&args).json();
        let id = out["id"].as_str().unwrap().to_string();
        Question {
            raiser: raiser.to_string(),
            identity: format!(
                "{}/{id}",
                out["decision"]["session"]["id"].as_str().unwrap()
            ),
            time: out["decision"]["time"].as_str().unwrap().to_string(),
            id,
        }
    }

    /// `koto decisions <verb> <raiser> <id> --in <in_session> --by session
    /// <extra>`.
    fn lifecycle(&self, verb: &str, q: &Question, in_session: &str, extra: &[&str]) -> Out {
        let mut args = vec!["decisions", verb, "--in", in_session, "--by", "session"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--", q.raiser.as_str(), q.id.as_str()]);
        self.run(&args)
    }

    fn carry(&self, q: &Question, in_session: &str, to: &str) -> Out {
        let to = format!("session:{to}");
        self.lifecycle(
            "carry",
            q,
            in_session,
            &["--to", &to, "--reason", "the lane was replaced"],
        )
    }

    /// The questions `koto decisions open --at <position>` lists.
    fn at(&self, position: &str) -> Vec<Value> {
        let out = self.ok(&["decisions", "open", "--at", position]).json();
        out["questions"].as_array().unwrap().clone()
    }

    /// Every file under the session store, with its bytes.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let base = self.sessions();
        snapshot_into(&base, &base, &mut out);
        out
    }
}

fn snapshot_into(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            snapshot_into(base, &p, out);
        } else if let Ok(bytes) = std::fs::read(&p) {
            out.insert(p.strip_prefix(base).unwrap().to_path_buf(), bytes);
        }
    }
}

/// Written, and the entry counts toward its question.
fn counted(out: &Out) -> Value {
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["counts"], true, "{v}");
    v
}

/// Refused `recipient_outside_tree`.
fn outside_tree(out: &Out) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["code"], "recipient_outside_tree", "{v}");
}

/// The listings of `questions` naming `q`.
fn listed<'v>(questions: &'v [Value], q: &Question) -> Vec<&'v Value> {
    questions
        .iter()
        .filter(|e| e["identity"] == q.identity.as_str())
        .collect()
}

/// A root lane with one worker, whose question waits on the lane.
fn root_lane(env: &Env) -> Question {
    env.init("rlane1", &[]);
    env.init("rlane1w", &["--dispatched-by", "rlane1"]);
    env.raise("rlane1w", "q1", "session:rlane1")
}

#[test]
fn a_question_carries_to_the_superseding_successor_of_a_root_lane() {
    let env = Env::new();
    let q = root_lane(&env);
    env.supersede("rlane2", "rlane1");

    counted(&env.carry(&q, "rlane1w", "rlane2"));

    let at_successor = env.at("rlane2");
    let found = listed(&at_successor, &q);
    assert_eq!(found.len(), 1, "{at_successor:?}");
    let e = found[0];
    assert_eq!(e["session"], "rlane1w", "{e}");
    assert_eq!(e["time"], q.time.as_str(), "{e}");
    assert_eq!(e["addressee"]["name"], "rlane2", "{e}");
    assert_eq!(e["relation"], "addressee", "{e}");

    let at_predecessor = env.at("rlane1");
    assert!(listed(&at_predecessor, &q).is_empty(), "{at_predecessor:?}");
}

#[test]
fn a_question_carries_through_a_chain_of_supersedes() {
    let env = Env::new();
    let q = root_lane(&env);
    env.supersede("rlane2", "rlane1");
    env.supersede("rlane3", "rlane2");

    counted(&env.carry(&q, "rlane1w", "rlane3"));
    assert_eq!(listed(&env.at("rlane3"), &q).len(), 1);
}

#[test]
fn a_question_the_root_lane_raised_itself_carries_to_its_successor() {
    let env = Env::new();
    env.init("rlane1", &[]);
    let q = env.raise("rlane1", "q1", "person:owner");
    env.supersede("rlane2", "rlane1");

    // The fenced root records nothing more; its successor, which continues
    // the raiser, records the carry.
    counted(&env.carry(&q, "rlane2", "rlane2"));
    assert_eq!(listed(&env.at("rlane2"), &q).len(), 1);
}

#[test]
fn a_successor_needs_no_link_under_the_dispatcher_of_its_predecessor() {
    let env = Env::new();
    env.init("director", &[]);
    env.init("lane1", &["--dispatched-by", "director"]);
    env.init("lane1w", &["--dispatched-by", "lane1"]);
    let q = env.raise("lane1w", "q1", "session:lane1");
    env.supersede("lane2", "lane1");

    counted(&env.carry(&q, "lane1w", "lane2"));
    assert_eq!(listed(&env.at("lane2"), &q).len(), 1);
}

#[test]
fn a_carry_outside_the_tree_is_still_refused_and_writes_nothing() {
    let env = Env::new();
    let q = root_lane(&env);
    env.supersede("rlane2", "rlane1");
    // Another root, and a session superseding it.
    env.init("other", &[]);
    env.supersede("other2", "other");
    // A session that only names the lane in a dispatched-by link of its
    // own is below it, so in the tree; one beside it is not.
    env.init("sibling", &["--dispatched-by", "other"]);

    let before = env.snapshot();
    for to in ["other", "other2", "sibling"] {
        outside_tree(&env.carry(&q, "rlane1w", to));
    }
    assert_eq!(env.snapshot(), before);
    assert_eq!(
        listed(&env.at("rlane1"), &q)[0]["addressee"]["name"],
        "rlane1"
    );
}

#[test]
fn the_successor_of_a_lane_may_moot_a_question_raised_below_it() {
    let env = Env::new();
    let q = root_lane(&env);
    env.supersede("rlane2", "rlane1");

    counted(&env.lifecycle("moot", &q, "rlane2", &["--reason", "no longer needed"]));
    assert!(listed(&env.at("rlane1w"), &q).is_empty());
}

#[test]
fn the_successor_of_a_root_is_the_root_that_settles_on_intent() {
    let env = Env::new();
    env.init("rlane1", &[]);
    env.init("rlane1w", &["--dispatched-by", "rlane1"]);
    let q = env.raise("rlane1w", "q1", "person:owner");
    env.supersede("rlane2", "rlane1");

    counted(&env.lifecycle(
        "settle-on-intent",
        &q,
        "rlane2",
        &[
            "--words",
            "ship it",
            "--source-link",
            "https://example.invalid/m/1",
        ],
    ));
    assert!(listed(&env.at("rlane1w"), &q).is_empty());
}

#[test]
fn the_successor_of_a_non_root_lane_is_not_a_root() {
    let env = Env::new();
    env.init("director", &[]);
    env.init("lane1", &["--dispatched-by", "director"]);
    env.init("lane1w", &["--dispatched-by", "lane1"]);
    let q = env.raise("lane1w", "q1", "person:owner");
    env.supersede("lane2", "lane1");

    let out = env.lifecycle(
        "settle-on-intent",
        &q,
        "lane2",
        &[
            "--words",
            "ship it",
            "--source-link",
            "https://example.invalid/m/1",
        ],
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["counts"], false, "{}", out.stdout);
    assert_eq!(listed(&env.at("lane1w"), &q).len(), 1);
}

#[test]
fn a_worker_of_the_old_lane_carries_to_a_worker_of_the_new_one() {
    let env = Env::new();
    let q = root_lane(&env);
    env.supersede("rlane2", "rlane1");
    env.init("rlane2w", &["--dispatched-by", "rlane2"]);

    counted(&env.carry(&q, "rlane1w", "rlane2w"));
    assert_eq!(listed(&env.at("rlane2w"), &q).len(), 1);
}

#[test]
fn a_lane_under_a_superseding_director_is_in_the_old_directors_tree() {
    let env = Env::new();
    env.init("d", &[]);
    env.init("l", &["--dispatched-by", "d"]);
    env.init("w", &["--dispatched-by", "l"]);
    let q = env.raise("w", "q1", "session:l");
    env.supersede("d2", "d");
    env.init("l2", &["--dispatched-by", "d2"]);

    counted(&env.carry(&q, "w", "l2"));
    assert_eq!(listed(&env.at("l2"), &q).len(), 1);
}

#[test]
fn a_plain_continues_gains_no_standing() {
    let env = Env::new();
    let q = root_lane(&env);
    // Continues the lane, but nothing fenced it (an older koto's
    // `--continues` alone): no supersede hop.
    env.init("rlane2", &[]);
    continues_fixture::link_unfenced(&env.sessions(), "rlane2", "rlane1");
    assert!(env
        .sessions()
        .join("rlane2/ctx/koto/links/continues/rlane1")
        .is_file());

    let before = env.snapshot();
    outside_tree(&env.carry(&q, "rlane1w", "rlane2"));
    assert_eq!(env.snapshot(), before);
}

#[test]
fn a_continuation_the_fence_does_not_name_gains_no_standing() {
    let env = Env::new();
    let q = root_lane(&env);
    // The fence and its marker name rlane2; rlane3 only claims to
    // continue the lane.
    env.supersede("rlane2", "rlane1");
    env.init("rlane3", &[]);
    continues_fixture::link_unfenced(&env.sessions(), "rlane3", "rlane1");
    assert!(env
        .sessions()
        .join("rlane3/ctx/koto/links/continues/rlane1")
        .is_file());

    let before = env.snapshot();
    outside_tree(&env.carry(&q, "rlane1w", "rlane3"));
    assert_eq!(env.snapshot(), before);
}
