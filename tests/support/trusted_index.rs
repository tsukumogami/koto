//! Builds the path index of a test's store so that koto vouches for every
//! session in it, and fails when it doesn't.
//!
//! koto gives a session a witness only when its state log hasn't changed for
//! two seconds (`RACY_MARGIN_NS` in `src/session/path_index.rs`). For a
//! session without one, `koto session needed` opens the log and answers from
//! that. It says so only when the log's header can't be read, so a test that
//! built its index too early would pass though the index vouched for nothing.
//!
//! [`build`] sleeps only until the store's youngest log is old enough. A test
//! with several independent stores that sets all of them up before it asks
//! about the first waits about once, and a change to a file that isn't a log
//! needs no wait of its own. That's why such a test takes each step for all
//! its stores before the next step: in one loop per store the waits would add
//! up again, with every test still passing.
//!
//! `koto session path-index status` counts the sessions without a witness but
//! names none, so [`build`] reads the index's rows itself.
//!
//! Include it beside `question_env.rs`:
//!
//! ```ignore
//! #[path = "support/trusted_index.rs"]
//! mod trusted_index;
//! ```

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::question_env::Env;
use serde_json::Value;

/// koto's `RACY_MARGIN_NS`, in milliseconds.
const KOTO_MARGIN_MS: u64 = 2000;

/// How old the youngest log is when the index is built: koto's margin, and
/// some more for a file system and a clock that don't tick alike.
const OLD_ENOUGH: Duration = Duration::from_millis(KOTO_MARGIN_MS + 300);

/// What the index and a log are compared by: device, inode, change time in
/// nanoseconds, and size.
type Seen = (u64, u64, i128, u64);

/// Build the index of `env`'s store with `envs` set, once every log in it is
/// old enough, and check that it vouches for every session but those in
/// `unvouched`, whose log the test took away.
pub fn build(env: &Env, envs: &[(&str, &str)], unvouched: &[&str]) {
    let logs = logs(&env.sessions());
    let youngest = logs.values().flatten().map(|log| log.2).max();
    std::thread::sleep(youngest.map_or(Duration::ZERO, still_to_wait));

    let started = nanos(SystemTime::now());
    let out = env.run_env(envs, &["session", "path-index", "rebuild"]);
    assert_eq!(out.code, 0, "{}", out.all());

    let vouched = witnesses(&env.sessions());
    let mut wrong = Vec::new();
    for (session, log) in &logs {
        let expected = !unvouched.contains(&session.as_str());
        let found = log.is_some() && vouched.get(session) == log.as_ref();
        if expected == found {
            continue;
        }
        wrong.push(match log {
            _ if found => format!("{session}: vouched for, though the test expects it not to be"),
            None => format!("{session}: its log is missing or can't be looked at"),
            Some(log) => {
                let age = (started - log.2) / 1_000_000;
                let why = if age < i128::from(KOTO_MARGIN_MS) {
                    "wasn't old enough to be vouched for"
                } else {
                    "was old enough, but has no witness that matches it"
                };
                format!("{session}: its log {why} ({age} ms when the build started)")
            }
        });
    }
    for session in unvouched {
        assert!(logs.contains_key(*session), "no session {session}");
    }
    assert!(
        wrong.is_empty(),
        "the path index doesn't vouch for the sessions it should:\n{}",
        wrong.join("\n")
    );
}

/// How long until a log that changed at `ctime` is [`OLD_ENOUGH`]. Never
/// longer than that, whatever the clock says.
fn still_to_wait(ctime: i128) -> Duration {
    let age = nanos(SystemTime::now()) - ctime;
    let age = Duration::from_nanos(u64::try_from(age).unwrap_or(0));
    OLD_ENOUGH.saturating_sub(age)
}

fn nanos(at: SystemTime) -> i128 {
    at.duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128
}

/// The sessions in `store`, each with its log as it is now, or `None` when
/// that can't be looked at.
fn logs(store: &Path) -> BTreeMap<String, Option<Seen>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(store).unwrap() {
        let entry = entry.unwrap();
        let session = entry.file_name().into_string().unwrap();
        if session.starts_with('.') || !entry.file_type().unwrap().is_dir() {
            continue;
        }
        let log = entry.path().join(format!("koto-{session}.state.jsonl"));
        let log = std::fs::symlink_metadata(log).ok().map(|m| {
            let ctime = i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
            (m.dev(), m.ino(), ctime, m.len())
        });
        found.insert(session, log);
    }
    found
}

/// The sessions the index of `store` vouches for, each with the log its
/// witness describes. A row about a session after its witness ends that.
fn witnesses(store: &Path) -> BTreeMap<String, Seen> {
    let index = std::fs::read_to_string(store.join(".path-index.jsonl")).unwrap();
    let mut found = BTreeMap::new();
    for row in index.lines() {
        let row: Value = serde_json::from_str(row).unwrap();
        let name = || row["name"].as_str().unwrap().to_string();
        match row["t"].as_str().unwrap() {
            "witness" => {
                let n = |key: &str| row[key].as_u64().unwrap();
                let ctime = row["ctime"].as_str().unwrap().parse().unwrap();
                found.insert(name(), (n("dev"), n("ino"), ctime, n("size")));
            }
            "session" | "unreadable" | "long" => {
                found.remove(&name());
            }
            _ => {}
        }
    }
    found
}
