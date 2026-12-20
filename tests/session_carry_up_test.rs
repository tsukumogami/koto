//! Carry-up of a stopped session's decision copies (issue 1053). A session
//! holding accepted copies of its children's decisions in
//! `ctx/koto/children/` puts each one, as a carried envelope, into the
//! session responsible for it once it stops, at a key that stays flat
//! however many levels it climbs, and records what went in its
//! `koto/children-carried` mark. Until the mark covers its area the session
//! is kept, and `koto session needed` says so.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, and every variable koto reads an identity from
//! removed. The local backend puts every session under one workspace
//! prefix.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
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

const MARK: &str = "ctx/koto/children-carried";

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

    fn ws(&self) -> String {
        self.root.join("ws").to_string_lossy().into_owned()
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

    /// A session `name`, dispatched by `by` when given.
    fn init(&self, name: &str, by: Option<&str>) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        if let Some(by) = by {
            args.extend_from_slice(&["--dispatched-by", by]);
        }
        self.ok(&args);
    }

    /// Move `name` to its terminal state, kept.
    fn finish(&self, name: &str) -> Out {
        self.ok(&[
            "next",
            name,
            "--with-data",
            r#"{"go":"go"}"#,
            "--no-cleanup",
        ])
    }

    /// Raise a question in `raiser` to `recipient`; its decision id.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient=session:{recipient}");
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

    /// Settle `raiser`'s question `id` as moot, in `raiser`.
    fn moot(&self, raiser: &str, id: &str) {
        self.ok(&[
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
    }

    fn session_id(&self, name: &str) -> String {
        let state = std::fs::read_to_string(
            self.sessions()
                .join(name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap();
        let header: Value = serde_json::from_str(state.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    /// `holder`'s carry mark, when it has one.
    fn mark(&self, holder: &str) -> Option<Value> {
        let bytes = std::fs::read(self.sessions().join(holder).join(MARK)).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    /// The files in `holder`'s reserved area.
    fn area(&self, holder: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        files(&self.sessions().join(holder).join("ctx/koto/children"))
    }

    /// The carried entries in `holder`'s area, as the path below the area's
    /// workspace prefix: `<carrier>/<carrier sid>/carried/<decider sid>/<id>`.
    fn carried(&self, holder: &str) -> Vec<String> {
        let root = self.sessions().join(holder).join("ctx/koto/children");
        self.area(holder)
            .keys()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|p| p.contains("/carried/"))
            .map(|p| p.split_once('/').unwrap().1.to_string())
            .collect()
    }

    fn needed(&self) -> Out {
        self.run(&["session", "needed", "--owner-ended", &self.ws()])
    }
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

fn is_root() -> bool {
    std::fs::metadata("/proc/self")
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0)
        .unwrap_or(false)
}

/// `grand` dispatched `mid`, which dispatched `worker`; `worker` raised a
/// question to `mid` and settled it. Returns the worker's session id and
/// the question's id.
fn a_line(env: &Env) -> (String, String) {
    env.init("grand", None);
    env.init("mid", Some("grand"));
    env.init("worker", Some("mid"));
    let id = env.raise("worker", "q1", "mid");
    env.moot("worker", &id);
    (env.session_id("worker"), id)
}

/// The terminal tick carries what `mid` holds up to `grand`, answered and
/// settled records included, under a flat key naming the original decider;
/// the mark counts it, and `koto decisions copies --in grand` lists it as
/// the worker's.
#[test]
fn a_terminal_tick_carries_the_holders_copies_up_and_the_top_lists_them() {
    let env = Env::new();
    let (wsid, id) = a_line(&env);
    env.finish("mid");

    let msid = env.session_id("mid");
    let carried = env.carried("grand");
    // The question and its moot, answered records carried with open ones.
    assert!(carried.len() >= 2, "{carried:?}");
    let question = format!("mid/{msid}/carried/{wsid}/{id}");
    assert!(carried.contains(&question), "{carried:?}");
    let mark = env.mark("mid").expect("mid's carry mark");
    assert_eq!(mark["v"], 1);
    assert_eq!(mark["target"], "grand");
    assert_eq!(mark["count"], carried.len());
    assert!(mark["target_prefix"].is_string(), "{mark}");

    let doc = env
        .ok(&["decisions", "copies", "--in", "grand", "--json"])
        .json();
    let accepted = doc["accepted"].as_array().unwrap();
    let listed = accepted
        .iter()
        .find(|c| c["record_id"] == id.as_str())
        .unwrap_or_else(|| panic!("the question isn't listed in grand: {doc}"));
    assert_eq!(listed["decider"]["name"], "worker", "{listed}");
    assert_eq!(listed["decider"]["session_id"], wsid.as_str(), "{listed}");
}

/// Two hops: `mid` carries to `grand`, then `grand` stops and carries to
/// `top`. The key in `top` names `grand` as the carrier and the worker as
/// the decider, with no `carried/` nested in it, and `top` lists the
/// question as the worker's.
#[test]
fn keys_stay_flat_after_two_hops() {
    let env = Env::new();
    env.init("top", None);
    env.init("grand", Some("top"));
    env.init("mid", Some("grand"));
    env.init("worker", Some("mid"));
    let id = env.raise("worker", "q1", "mid");
    env.moot("worker", &id);
    let wsid = env.session_id("worker");

    env.finish("mid");
    env.finish("grand");

    let gsid = env.session_id("grand");
    let carried = env.carried("top");
    let question = format!("grand/{gsid}/carried/{wsid}/{id}");
    assert!(carried.contains(&question), "{carried:?}");
    for key in &carried {
        assert_eq!(key.matches("/carried/").count(), 1, "nested: {key}");
    }
    assert_eq!(env.mark("grand").unwrap()["target"], "top");

    let doc = env
        .ok(&["decisions", "copies", "--in", "top", "--json"])
        .json();
    let accepted = doc["accepted"].as_array().unwrap();
    let listed = accepted
        .iter()
        .find(|c| c["record_id"] == id.as_str())
        .unwrap_or_else(|| panic!("the question isn't listed in top: {doc}"));
    assert_eq!(listed["decider"]["name"], "worker", "{listed}");
}

/// A new entry after the carry holds the holder again: `koto session
/// hierarchy` names the pending carry and `koto session needed` the
/// uncarried copies, both without writing anything. `koto session ensure`
/// carries it, the mark advances, and the hold goes.
#[test]
fn a_new_entry_holds_the_holder_until_ensure_carries_it() {
    let env = Env::new();
    a_line(&env);
    env.finish("worker");
    env.finish("mid");
    let first = env.mark("mid").unwrap()["count"].as_u64().unwrap();
    let released = env.needed();
    assert!(
        !released.stdout.contains("uncarried"),
        "{}\n{}",
        released.stdout,
        released.stderr
    );

    env.init("worker2", Some("mid"));
    let id = env.raise("worker2", "q2", "mid");
    env.moot("worker2", &id);
    env.finish("worker2");
    let before = files(&env.sessions());
    let tree = env.ok(&["session", "hierarchy", "mid", "--json"]).stdout;
    assert!(tree.contains("carry_pending"), "{tree}");
    let needed = env.needed();
    assert_ne!(needed.code, 0, "{}\n{}", needed.stdout, needed.stderr);
    assert!(
        needed
            .stdout
            .contains("session mid has undecided uncarried copies"),
        "{}",
        needed.stdout
    );
    assert_eq!(files(&env.sessions()), before, "a read wrote something");

    let ensured = env.run(&["session", "ensure", "--owner-ended", &env.ws()]);
    assert_eq!(ensured.code, 0, "{}\n{}", ensured.stdout, ensured.stderr);
    let after = env.mark("mid").unwrap()["count"].as_u64().unwrap();
    assert!(after > first, "the mark didn't advance: {first} -> {after}");
    let msid = env.session_id("mid");
    let from_mid = env
        .carried("grand")
        .iter()
        .filter(|k| k.starts_with(&format!("mid/{msid}/")))
        .count();
    assert_eq!(after as usize, from_mid);
    let tree = env.ok(&["session", "hierarchy", "mid", "--json"]).stdout;
    assert!(!tree.contains("carry_pending"), "{tree}");
    assert!(!env.needed().stdout.contains("uncarried"));
}

/// A carry that can't put its entries: plain cleanup refuses and removes
/// nothing; `--force` removes the holder and names each entry it couldn't
/// carry.
#[test]
fn cleanup_refuses_an_uncarried_holder_and_force_names_what_it_loses() {
    // Root writes through the mode bits this test relies on.
    if is_root() {
        return;
    }
    let env = Env::new();
    a_line(&env);
    // grand's area can't be written, so nothing reaches it.
    let area = env.sessions().join("grand/ctx/koto/children");
    std::fs::create_dir_all(&area).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o555)).unwrap();
    let restore = || {
        std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    };

    let refused = env.run(&["session", "cleanup", "mid"]);
    if refused.code == 0 {
        restore();
        panic!(
            "plain cleanup removed mid: {}\n{}",
            refused.stdout, refused.stderr
        );
    }
    assert!(env.sessions().join("mid").exists(), "mid was removed");
    assert!(
        refused.stderr.contains("wasn't carried up"),
        "{}",
        refused.stderr
    );
    // The carry that couldn't go never stops the carrier recording.
    let late = env.raise("mid", "q-after", "grand");
    assert!(!late.is_empty());

    let forced = env.run(&["session", "cleanup", "mid", "--force"]);
    restore();
    assert_eq!(forced.code, 0, "{}\n{}", forced.stdout, forced.stderr);
    assert!(!env.sessions().join("mid").exists());
    assert!(
        forced.stderr.contains("session mid's entry") && forced.stderr.contains("'grand'"),
        "{}",
        forced.stderr
    );
    assert!(env.carried("grand").is_empty());
}

/// Plain cleanup of a holder whose carry goes through removes it, and the
/// entries are in the session above.
#[test]
fn plain_cleanup_carries_first_and_then_removes() {
    let env = Env::new();
    let (wsid, id) = a_line(&env);
    env.finish("worker");
    let out = env.run(&["session", "cleanup", "mid"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!env.sessions().join("mid").exists());
    assert!(
        env.carried("grand")
            .iter()
            .any(|k| k.ends_with(&format!("/carried/{wsid}/{id}"))),
        "{:?}",
        env.carried("grand")
    );
}

/// The top of a line has no one to carry to: it stops with no mark and no
/// envelope written anywhere, and nothing holds it for a carry.
#[test]
fn the_top_of_a_line_gets_no_mark_and_is_never_held_for_a_carry() {
    let env = Env::new();
    env.init("mid", None);
    env.init("worker", Some("mid"));
    let id = env.raise("worker", "q1", "mid");
    env.moot("worker", &id);
    env.finish("worker");

    let before = files(&env.sessions());
    env.finish("mid");
    assert!(env.mark("mid").is_none());
    let tree = env.ok(&["session", "hierarchy", "mid", "--json"]).stdout;
    assert!(!tree.contains("carry_pending"), "{tree}");
    assert!(!env.needed().stdout.contains("uncarried"));
    let carried: Vec<_> = files(&env.sessions())
        .into_keys()
        .filter(|p| !before.contains_key(p))
        .filter(|p| p.to_string_lossy().contains("/carried/"))
        .collect();
    assert!(carried.is_empty(), "{carried:?}");
}

/// `koto session anchor close` stops a holder too: an anchor `grand`
/// dispatched, holding the copies of a worker it dispatched, carries them
/// up to `grand` when it is closed, and its mark counts them.
#[test]
fn closing_an_anchor_carries_its_copies_up() {
    const HARNESS: &str = "3f1e2a9c-0b7d-4e55-a1b2-c3d4e5f60711";
    let env = Env::new();
    env.init("grand", None);
    let opened = env.ok(&[
        "session",
        "anchor",
        "open",
        "--harness-session",
        HARNESS,
        "--source",
        "startup",
        "--dispatched-by=grand",
    ]);
    let anchor = opened
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("anchor="))
        .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout))
        .to_string();
    env.init("worker", Some(&anchor));
    let id = env.raise("worker", "q1", &anchor);
    env.moot("worker", &id);
    let wsid = env.session_id("worker");
    assert!(!env.area(&anchor).is_empty(), "the anchor holds no copies");
    assert!(env.carried("grand").is_empty());

    let anchor_arg = format!("--anchor={anchor}");
    let harness = format!("--harness-session={HARNESS}");
    env.ok(&["session", "anchor", "observe", &anchor_arg, "--key=k1"]);
    env.ok(&["session", "anchor", "close", "--key=k1", &harness]);

    let carried = env.carried("grand");
    let question = format!("/carried/{wsid}/{id}");
    assert!(
        carried
            .iter()
            .any(|p| p.starts_with(&format!("{anchor}/")) && p.ends_with(&question)),
        "{carried:?}"
    );
    let mark = env.mark(&anchor).expect("the anchor's carry mark");
    assert_eq!(mark["target"], "grand");
    assert_eq!(mark["count"], carried.len());
}
