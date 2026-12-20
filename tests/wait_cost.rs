//! What `koto wait show` costs on a large session (PRD-declared-waits R27).
//!
//! Session `wf`'s log holds at least 10,000 events: the lines one real
//! `again` tick writes (evidence, transition, intent, delivery) copied with
//! their sequence numbers renumbered, then a typed need raised in `wf` and a
//! wait set under harness session `h1` that names a `checks` item, a
//! `session` item naming `other` (driven to its terminal state), a `need`
//! item naming the open need and a past `time` item. The read has to scan
//! the whole log for the latest wait, so the copies are all before it.
//!
//! Each read runs with networking disabled: no provider credentials in the
//! environment and every proxy variable pointing at an unroutable TEST-NET
//! address, so a read that tried the network would stall past the bound
//! rather than succeed. `wait show wf` and `wait show --harness-session h1`
//! are each run five times; each median must be under one second, and
//! every run must print the expected read, not merely exit 0.
//!
//! The bound is judged on whatever build runs the test, debug included.
//! Everything sits in a temporary directory used as `HOME`, `KOTO_HOME` and
//! the session store.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/wait_store.rs"]
mod wait_store;

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use wait_store::Store;

/// Events the log of `wf` holds at least.
const EVENTS: usize = 10_000;
/// Timed reads per form.
const RUNS: usize = 5;
/// The most a median read may take.
const BOUND: Duration = Duration::from_secs(1);
/// An address in TEST-NET-1 (RFC 5737), which no host routes to.
const UNROUTABLE_PROXY: &str = "http://192.0.2.1:9";

/// Credentials a provider client would read; none reaches the read.
const CREDENTIALS: [&str; 5] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "ANTHROPIC_API_KEY",
];

const PROXIES: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Grow `name`'s log to at least [`EVENTS`] events by appending copies of
/// the lines its last tick wrote after `from` (a 1-based sequence number),
/// renumbered to follow the log's last event.
fn grow(store: &Store, name: &str, from: u64) {
    let path = store.state_file(name);
    let lines = wait_store::read_lines(&path);
    let block: Vec<&Value> = lines[1..]
        .iter()
        .filter(|l| l["seq"].as_u64().unwrap() > from)
        .collect();
    assert!(!block.is_empty(), "the tick wrote no lines");
    let mut seq = lines.last().unwrap()["seq"].as_u64().unwrap();
    let mut out = String::new();
    while (seq as usize) < EVENTS {
        for line in &block {
            seq += 1;
            let mut copy = (*line).clone();
            copy["seq"] = json!(seq);
            out.push_str(&copy.to_string());
            out.push('\n');
        }
    }
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(out.as_bytes())
        .unwrap();
}

/// The large store: `wf` with its wait in effect, and the need's identity.
fn large_store() -> (Store, String) {
    let store = Store::new();
    store.init("wf");
    store.init("other");
    store.verdict("other", "finish");
    store.open_anchor("h1");

    let before = store.lines("wf").last().unwrap()["seq"].as_u64().unwrap();
    store.verdict("wf", "again");
    grow(&store, "wf", before);

    let need = store.raise_typed("wf");
    let items = json!([
        wait_store::checks_task_item("b7"),
        {"kind": "session", "sessions": ["other"]},
        {"kind": "need", "needs": [need]},
        {"kind": "time", "at": "2000-01-01T00:00:00Z", "signal": {"kind": "schedule"}},
    ]);
    store.set("wf", &items, Some("anchor-h1"));

    let events = store.lines("wf").len() - 1;
    assert!(events >= EVENTS, "the log holds {events} events");
    (store, need)
}

/// The read the large store must give, field by field.
fn check_read(r: &Value, need: &str) {
    assert_eq!(r["v"], 1, "{r}");
    assert_eq!(r["session"], "wf", "{r}");
    assert_eq!(r["armed"], true, "{r}");
    assert_eq!(r["reason"], "koto", "{r}");
    let wait = &r["wait"];
    assert_eq!(wait["harness_session"], "h1", "{r}");
    assert!(wait["ended_at"].is_null(), "{r}");
    let met: Vec<(&str, &Value)> = wait["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["kind"].as_str().unwrap(), &i["met"]))
        .collect();
    assert_eq!(
        met,
        vec![
            ("checks", &json!("unknown")),
            ("session", &json!(true)),
            ("need", &json!(false)),
            ("time", &json!(true)),
        ],
        "{r}"
    );
    assert_eq!(
        r["needs"],
        json!([{
            "identity": need,
            "need_kind": "ask",
            "blocking": true,
            "dialog_tag": format!("[need {need}]"),
        }]),
        "{r}"
    );
}

/// Run `wait show` with `args` [`RUNS`] times with networking disabled,
/// checking each answer; the median wall time.
fn timed(store: &Store, args: &[&str], need: &str) -> Duration {
    let mut times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let mut cmd = store.koto();
        for name in CREDENTIALS {
            cmd.env_remove(name);
        }
        for name in PROXIES {
            cmd.env(name, UNROUTABLE_PROXY);
        }
        cmd.env_remove("NO_PROXY").env_remove("no_proxy");
        let start = Instant::now();
        let out = store.output(cmd, args, 0);
        times.push(start.elapsed());
        check_read(&serde_json::from_str(out.trim()).unwrap(), need);
    }
    times.sort();
    times[RUNS / 2]
}

#[test]
fn the_read_of_a_10k_event_session_answers_within_a_second_offline() {
    let (store, need) = large_store();

    let by_name = timed(&store, &["wait", "show", "wf", "--format", "v1"], &need);
    let by_harness = timed(
        &store,
        &["wait", "show", "--harness-session", "h1", "--format", "v1"],
        &need,
    );
    eprintln!("median read: by name {by_name:?}, by harness session {by_harness:?}");
    assert!(by_name < BOUND, "by name: median {by_name:?}");
    assert!(
        by_harness < BOUND,
        "by harness session: median {by_harness:?}"
    );
}
