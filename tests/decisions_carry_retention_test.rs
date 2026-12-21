//! `koto session prune` keeps a carried question's standing (issue 982).
//!
//! A question carried to a session in another part of the run counts only
//! while the carry's destination is in the raiser's tree. When the two
//! meet only through a supersede hop (`koto init S --continues P
//! --supersede`), that hop confirms only while both ends exist: P's
//! supersede marker and S's continues link. Prune used to remove either
//! end once nothing else kept it, and the question then went back to an
//! earlier addressee. Now, while the question is open and its raiser
//! stays, prune keeps both ends of every hop the carry stands on, and the
//! destination with its own dispatcher chain, which nothing else keeps
//! when it sits below the hop's predecessor.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, a one-second retention, and every variable koto
//! reads an identity from removed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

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

/// A raised question: its raiser and its id.
struct Question {
    raiser: String,
    id: String,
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
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.env("KOTO_TEST_ACCOUNT_HOME", self.root.join("account"));
        cmd.env("KOTO_RETENTION_KEEP", "1s");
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

    /// The terminal tick, kept by `--no-cleanup` so only prune removes.
    fn finish(&self, name: &str) {
        self.ok(&[
            "next",
            name,
            "--no-cleanup",
            "--with-data",
            r#"{"go":"go"}"#,
        ]);
    }

    fn pin(&self, name: &str) {
        self.ok(&["session", "pin", "--reason", "kept for the test", name]);
    }

    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> Question {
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
        Question {
            raiser: raiser.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
        }
    }

    fn carry(&self, q: &Question, in_session: &str, to: &str) {
        let to = format!("session:{to}");
        let out = self.ok(&[
            "decisions",
            "carry",
            "--in",
            in_session,
            "--by",
            "session",
            "--to",
            &to,
            "--reason",
            "the lane was replaced",
            "--",
            q.raiser.as_str(),
            q.id.as_str(),
        ]);
        assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    }

    fn moot(&self, q: &Question) {
        let out = self.ok(&[
            "decisions",
            "moot",
            "--in",
            q.raiser.as_str(),
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            q.raiser.as_str(),
            q.id.as_str(),
        ]);
        assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    }

    /// The session the raiser's open question waits on now, or `None`
    /// when it has none open.
    fn addressee(&self, raiser: &str) -> Option<String> {
        let out = self.ok(&["decisions", "open", "--at", raiser]).json();
        out["questions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["relation"] == "raised")
            .map(|e| e["addressee"]["name"].as_str().unwrap().to_string())
    }

    /// Preview, then apply exactly that preview; the kept entries of the
    /// preview, by name.
    fn prune(&self) -> Vec<Value> {
        // Wait out the one-second retention.
        std::thread::sleep(std::time::Duration::from_millis(2100));
        let preview = self.ok(&["session", "prune"]).json();
        let token = preview["plan"].as_str().unwrap().to_string();
        self.ok(&["session", "prune", "--apply", "--plan", &token]);
        preview["kept"].as_array().cloned().unwrap_or_default()
    }

    fn exists(&self, name: &str) -> bool {
        self.sessions().join(name).is_dir()
    }
}

/// The kept entry named `name`.
fn kept_entry<'v>(kept: &'v [Value], name: &str) -> Option<&'v Value> {
    kept.iter().find(|e| e["name"] == name)
}

/// The question's addressee is still `want` after the prune.
fn still_waits_on(env: &Env, raiser: &str, want: &str) {
    let now = env.addressee(raiser);
    assert_eq!(
        now.as_deref(),
        Some(want),
        "the carry was undone: the question falls back to waiting on {}",
        now.as_deref().unwrap_or("nothing")
    );
}

/// The issue's own setup. A root lane's worker raises to the lane; the
/// lane finishes, a successor supersedes it, and the worker carries the
/// question to the successor. The raiser is pinned, and its open question
/// keeps the old lane's hierarchy, so the predecessor stays. The successor
/// is kept by nothing of its own once its retention passes, and it is the
/// carry's destination and the successor end of the hop: prune used to
/// remove it, and the question went back to the old lane.
#[test]
fn prune_keeps_the_successor_end_of_a_hop_a_carry_stands_on() {
    let env = Env::new();
    env.init("rlane1", &[]);
    env.init("rlane1w", &["--dispatched-by", "rlane1"]);
    let q = env.raise("rlane1w", "q1", "session:rlane1");
    env.finish("rlane1");
    env.supersede("rlane2", "rlane1");
    env.carry(&q, "rlane1w", "rlane2");
    env.pin("rlane1w");
    env.finish("rlane1w");
    env.finish("rlane2");

    let kept = env.prune();

    still_waits_on(&env, "rlane1w", "rlane2");
    assert!(env.exists("rlane2"), "rlane2 was removed: {kept:?}");
    let entry = kept_entry(&kept, "rlane2").expect("rlane2 listed as kept");
    assert_eq!(entry["rule"], "h", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("successor end of the supersede hop") && detail.contains("rlane1w"),
        "{detail}"
    );
}

/// A director that finished is superseded; a worker under the new
/// director's lane raises to its lane and carries the question to a lane of
/// the old director, which it reaches only through the supersede hop. That
/// lane is pinned. The new director is kept only by its hierarchy, which
/// gives the old one no standing, so prune used to remove the old director,
/// its marker with it, and the carry stopped counting.
#[test]
fn prune_keeps_the_predecessor_end_of_a_hop_a_carry_stands_on() {
    let env = Env::new();
    old_lane_carry(&env);

    let kept = env.prune();

    still_waits_on(&env, "w2", "l");
    assert!(env.exists("d"), "d was removed: {kept:?}");
    let entry = kept_entry(&kept, "d").expect("d listed as kept");
    assert_eq!(entry["rule"], "h", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("predecessor end of the supersede hop") && detail.contains("d2"),
        "{detail}"
    );
}

/// The carry's destination counts only while it is there: with nothing
/// pinned, prune keeps the old lane the question was carried to, below
/// the hop's predecessor end, as well as both ends.
#[test]
fn prune_keeps_an_unpinned_destination_below_the_hop() {
    let env = Env::new();
    old_lane_carry_unpinned(&env);

    let kept = env.prune();

    still_waits_on(&env, "w2", "l");
    for name in ["l", "d", "d2"] {
        assert!(env.exists(name), "{name} was removed: {kept:?}");
    }
    let entry = kept_entry(&kept, "l").expect("l listed as kept");
    assert_eq!(entry["rule"], "h", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("the tree test climbs to reach l, the destination"),
        "{detail}"
    );
}

/// A worker replaced by a session with no dispatcher of its own: the
/// raiser under the successor reaches a sibling lane of the worker's lane
/// through the worker's old chain. The lane between the hop and the
/// director where the climbs meet is no end of the hop and no part of the
/// destination's chain, but removing it cuts the climb.
#[test]
fn prune_keeps_the_lane_between_a_hop_and_where_the_climbs_meet() {
    let env = Env::new();
    env.init("d", &[]);
    env.init("l", &["--dispatched-by", "d"]);
    env.init("w", &["--dispatched-by", "l"]);
    env.init("l1", &["--dispatched-by", "d"]);
    env.finish("w");
    env.supersede("s", "w");
    env.init("r", &["--dispatched-by", "s"]);
    let q = env.raise("r", "q1", "session:s");
    env.carry(&q, "r", "l1");
    for name in ["l1", "l", "d", "s", "r"] {
        env.finish(name);
    }

    let kept = env.prune();

    still_waits_on(&env, "r", "l1");
    for name in ["l", "w", "d", "l1"] {
        assert!(env.exists(name), "{name} was removed: {kept:?}");
    }
    let entry = kept_entry(&kept, "l").expect("l listed as kept");
    assert_eq!(entry["rule"], "h", "{entry}");
}

/// The carry's destination sits two levels below the old director: the
/// lane between them is on the destination's own chain and no end of the
/// hop, and nothing pins either.
#[test]
fn prune_keeps_the_destination_chain_below_a_hop_end() {
    let env = Env::new();
    env.init("d", &[]);
    env.init("l", &["--dispatched-by", "d"]);
    env.init("x", &["--dispatched-by", "l"]);
    env.finish("d");
    env.supersede("d2", "d");
    env.init("l2", &["--dispatched-by", "d2"]);
    env.init("w2", &["--dispatched-by", "l2"]);
    let q = env.raise("w2", "q1", "session:l2");
    env.carry(&q, "w2", "x");
    for name in ["x", "l", "d2", "l2", "w2"] {
        env.finish(name);
    }

    let kept = env.prune();

    still_waits_on(&env, "w2", "x");
    for name in ["x", "l", "d"] {
        assert!(env.exists(name), "{name} was removed: {kept:?}");
    }
    let entry = kept_entry(&kept, "l").expect("l listed as kept");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("the tree test climbs to reach x, the destination"),
        "{detail}"
    );
}

/// The carry is written by a session that counts on the raiser's chain only
/// through its own supersede hop: the replaced lane's successor carries its
/// worker's question to a sibling lane. The destination needs no hop, so
/// only the writer's hop keeps the writer, whose store holds the carry.
#[test]
fn prune_keeps_a_writer_that_counts_through_its_own_hop() {
    let env = Env::new();
    env.init("d", &[]);
    env.init("l", &["--dispatched-by", "d"]);
    env.init("w", &["--dispatched-by", "l"]);
    env.init("l3", &["--dispatched-by", "d"]);
    let q = env.raise("w", "q1", "session:l");
    env.finish("l");
    env.supersede("l2", "l");
    env.carry(&q, "l2", "l3");
    for name in ["l3", "d", "l2", "w"] {
        env.finish(name);
    }

    let kept = env.prune();

    still_waits_on(&env, "w", "l3");
    assert!(env.exists("l2"), "l2 was removed: {kept:?}");
    let entry = kept_entry(&kept, "l2").expect("l2 listed as kept");
    assert_eq!(entry["rule"], "h", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("successor end of the supersede hop (it superseding l)"),
        "{detail}"
    );
}

/// Once the question closes, nothing keeps the hop's ends: the old
/// director and the new one go under the usual rules, with the rest of
/// what finished, and only the pinned lane stays. The moot's copy reaches
/// `l2` after `l2` finished, so `koto session ensure` carries it up first,
/// as it does before a teardown; until then the copy keeps `l2`.
#[test]
fn a_closed_question_releases_both_ends_of_the_hop() {
    let env = Env::new();
    let q = old_lane_carry(&env);
    env.moot(&q);
    let ws = env.root.join("ws");
    env.ok(&["session", "ensure", ws.to_str().unwrap()]);

    let kept = env.prune();

    for name in ["d", "d2", "l2", "w2"] {
        assert!(!env.exists(name), "{name} was kept: {kept:?}");
    }
    assert!(env.exists("l"), "the pinned lane was removed");
}

/// A coordinator restart where the carry stays inside the new run: the
/// raiser and the destination share the new director directly, so the
/// carry stands on no hop and the old director is removed as before.
#[test]
fn a_carry_inside_the_new_run_keeps_the_old_director_out_of_it() {
    let env = Env::new();
    env.init("d", &[]);
    env.finish("d");
    env.supersede("d2", "d");
    env.init("l2", &["--dispatched-by", "d2"]);
    env.init("l3", &["--dispatched-by", "d2"]);
    env.init("w2", &["--dispatched-by", "l2"]);
    let q = env.raise("w2", "q1", "session:l2");
    env.carry(&q, "w2", "l3");
    env.pin("l3");
    for name in ["d2", "l2", "l3", "w2"] {
        env.finish(name);
    }

    let kept = env.prune();

    assert!(!env.exists("d"), "d was kept: {:?}", kept_entry(&kept, "d"));
    still_waits_on(&env, "w2", "l3");
}

/// Director `d` with lane `l`; `d` finishes and `d2` supersedes it; `l2`
/// under `d2` and `w2` under `l2`. `w2` raises to `l2` and carries to `l`,
/// which only the `d2` -> `d` hop puts in its tree. `l` is pinned and
/// everything finishes.
fn old_lane_carry(env: &Env) -> Question {
    let q = old_lane_carry_unpinned(env);
    env.pin("l");
    q
}

/// The same run with nothing pinned: the old lane `l` is the carry's
/// destination and only the question can keep it.
fn old_lane_carry_unpinned(env: &Env) -> Question {
    env.init("d", &[]);
    env.init("l", &["--dispatched-by", "d"]);
    env.finish("d");
    env.supersede("d2", "d");
    env.init("l2", &["--dispatched-by", "d2"]);
    env.init("w2", &["--dispatched-by", "l2"]);
    let q = env.raise("w2", "q1", "session:l2");
    env.carry(&q, "w2", "l");
    for name in ["l", "d2", "l2", "w2"] {
        env.finish(name);
    }
    q
}

/// Every regular file under `name`'s `ctx/koto/children/`, by path.
fn children_area(env: &Env, name: &str) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &std::path::Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if !path.to_string_lossy().ends_with(".lock") {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(
        &env.sessions().join(name).join("ctx/koto/children"),
        &mut out,
    );
    out
}

/// A child's records leave copies in its parent's children area. Prune
/// reads the parent's hierarchy past them, removes the child once nothing
/// keeps it, and leaves the kept parent's copies byte for byte: keeping a
/// holder for its undecided copies is a later rule, not this one.
#[test]
fn prune_leaves_a_kept_parents_children_area_untouched() {
    let env = Env::new();
    env.init("cp", &[]);
    env.init("cpw", &["--dispatched-by", "cp"]);
    let q = env.raise("cpw", "q1", "session:cp");
    env.moot(&q);
    env.pin("cp");
    env.finish("cpw");
    env.finish("cp");
    let before = children_area(&env, "cp");
    assert_eq!(before.len(), 2, "the raise and the moot each leave a copy");

    let kept = env.prune();

    assert!(env.exists("cp"), "the pinned parent was removed: {kept:?}");
    // Prune reads past the copies, so the finished child is removed (a
    // prune that couldn't read the tree would keep every member).
    assert!(!env.exists("cpw"), "the finished child was kept: {kept:?}");
    assert_eq!(children_area(&env, "cp"), before);
}
