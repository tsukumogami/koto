//! The shared reader crate computes the same wait read as `koto wait show`
//! (PRD-declared-waits R28).
//!
//! Each case builds a session through the binary, takes the command's JSON,
//! then reads the same log with `koto_session_reader` alone: the log through
//! `engine::persistence::read_events`, the read through `waits::read`, with
//! the same `now` the command used (taken right after it ran; only the past
//! `time` item depends on it, and it is decades past). The reader-side
//! [`Lookups`] answer from the store as a reader program would: a named
//! session's standing from its own log (read by the crate) and its compiled
//! template, and the open needs from the needs the test raised and left
//! open. Nothing here calls into koto's own library.
//!
//! The command prints the read as `waits::read` returns it. The one field it
//! adds is `dialog_need`, set only for `--dialog-text`; the blocking-need
//! case compares that form too, applying `waits::dialog_need` to the
//! reader's read as the command does.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/wait_store.rs"]
mod wait_store;

use std::path::Path;
use std::time::SystemTime;

use koto_session_reader::engine::persistence::read_events;
use koto_session_reader::engine::types::EventPayload;
use koto_session_reader::waits::{self, ClosedNeed, Lookups, OpenNeed, SessionStanding};
use serde_json::{json, Value};
use wait_store::Store;

/// A reader program's answers, from the store directory and the needs the
/// test knows are open.
struct ReaderLookups<'s> {
    sessions: &'s Path,
    open: Vec<OpenNeed>,
}

impl Lookups for ReaderLookups<'_> {
    /// Gone when the store has no log for `name`; otherwise terminal when
    /// the state its last transition entered is terminal in its compiled
    /// template.
    fn session_standing(&self, name: &str) -> SessionStanding {
        let dir = self.sessions.join(name);
        let log = dir.join(format!("koto-{name}.state.jsonl"));
        if !log.exists() {
            return SessionStanding::Gone;
        }
        let Ok((header, events)) = read_events(&log) else {
            return SessionStanding::Unknown;
        };
        let Some(state) = events.iter().rev().find_map(|e| match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to.clone()),
            _ => None,
        }) else {
            return SessionStanding::Unknown;
        };
        let template = dir.join(format!("{}.json", header.template_hash));
        let Ok(text) = std::fs::read_to_string(template) else {
            return SessionStanding::Unknown;
        };
        let compiled: Value = serde_json::from_str(&text).unwrap();
        if compiled["states"][&state]["terminal"] == true {
            SessionStanding::Terminal
        } else {
            SessionStanding::Live
        }
    }

    fn need_open(&self, identity: &str) -> Option<bool> {
        Some(self.open.iter().any(|n| n.identity == identity))
    }

    fn open_needs(&self) -> Option<Vec<OpenNeed>> {
        Some(self.open.clone())
    }

    /// A need these tests close is answered with its option `no`.
    fn need_closed(&self, identity: &str) -> Option<ClosedNeed> {
        (self.need_open(identity) == Some(false)).then(|| ClosedNeed {
            identity: identity.to_string(),
            outcome: "settled".to_string(),
            option: Some("no".to_string()),
        })
    }
}

/// `wait show wf` with `extra` arguments, and the time right after it ran.
fn command_read(store: &Store, extra: &[&str]) -> (Value, SystemTime) {
    let mut args = vec!["wait", "show", "wf", "--format", "v1"];
    args.extend_from_slice(extra);
    let read = store.run(&args);
    (read, SystemTime::now())
}

/// `waits::read` over `wf`'s log as the reader crate parses it.
fn reader_read(store: &Store, open: &[String], now: SystemTime) -> waits::WaitRead {
    let (_, events) = read_events(&store.state_file("wf")).unwrap();
    let sessions = store.sessions();
    let lookups = ReaderLookups {
        sessions: &sessions,
        open: open
            .iter()
            .map(|identity| OpenNeed {
                identity: identity.clone(),
                need_kind: "ask".to_string(),
            })
            .collect(),
    };
    waits::read("wf", &events, &lookups, now).expect("the lookups list the open needs")
}

/// The command's read of `wf` and the reader crate's are equal.
fn assert_parity(store: &Store, open: &[String]) -> Value {
    let (command, now) = command_read(store, &[]);
    let reader = serde_json::to_value(reader_read(store, open, now)).unwrap();
    assert_eq!(reader, command, "reader crate (left) and command (right)");
    command
}

#[test]
fn no_wait_declared_reads_the_same() {
    let store = Store::new();
    store.init("wf");
    let r = assert_parity(&store, &[]);
    assert_eq!(r["reason"], "none-declared");
}

#[test]
fn an_armed_wait_reads_the_same() {
    let store = Store::new();
    store.init("wf");
    store.set(
        "wf",
        &json!([
            wait_store::checks_task_item("b7"),
            {"kind": "time", "at": "2000-01-01T00:00:00Z", "signal": {"kind": "schedule"}},
        ]),
        None,
    );
    let r = assert_parity(&store, &[]);
    assert_eq!(r["armed"], true);
    assert_eq!(r["reason"], "task");
    assert_eq!(r["wait"]["items"][1]["met"], true);
}

#[test]
fn a_met_session_item_reads_the_same() {
    let store = Store::new();
    store.init("wf");
    store.init("other");
    store.verdict("other", "finish");
    store.set(
        "wf",
        &json!([{"kind": "session", "sessions": ["other"]}]),
        None,
    );
    let r = assert_parity(&store, &[]);
    assert_eq!(r["wait"]["items"][0]["met"], true);
    assert_eq!(r["reason"], "all-met");
}

#[test]
fn a_closed_need_reads_the_same() {
    let store = Store::new();
    store.init("wf");
    let need = store.raise_typed("wf");
    let open = store.raise_typed("wf");
    store.set(
        "wf",
        &json!([{"kind": "need", "needs": [need, open]}]),
        None,
    );
    let (_, id) = need.split_once('/').unwrap();
    store.run(&[
        "decisions",
        "answer",
        "wf",
        id,
        "--by",
        "person:owner",
        "--program",
        "owner-app",
        "--option",
        "no",
    ]);
    let r = assert_parity(&store, std::slice::from_ref(&open));
    assert_eq!(
        r["wait"]["items"][0]["closed"],
        json!([{"identity": need, "outcome": "settled", "option": "no"}])
    );
}

#[test]
fn an_open_blocking_need_reads_the_same_with_and_without_dialog_text() {
    let store = Store::new();
    store.init("wf");
    let need = store.raise_typed("wf");
    store.set("wf", &json!([{"kind": "need", "needs": [need]}]), None);
    let open = vec![need.clone()];
    let r = assert_parity(&store, &open);
    assert_eq!(r["needs"][0]["blocking"], true);
    assert_eq!(r["reason"], "koto");

    let text = format!("Which queue? [need {need}]");
    let (command, now) = command_read(&store, &["--dialog-text", &text]);
    let mut reader = reader_read(&store, &open, now);
    reader.dialog_need = Some(waits::dialog_need(&reader.needs, &text));
    assert_eq!(serde_json::to_value(reader).unwrap(), command);
    assert_eq!(command["dialog_need"], json!(need));
}
