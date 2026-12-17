//! Declared waits: what a session is waiting on, read from its own log
//! (DESIGN-declared-waits.md, Decision 1).
//!
//! A wait is recorded as a `wait_recorded` event on the waiting session's
//! log. Ends koto or the engine knows about are `wait_ended` events with a
//! reason. An end caused by the session going back to work is never
//! written: the read derives it, reason `activity`, at the first
//! activity-class event after the record ([`is_activity`]). Deriving it
//! means no write path in koto has to remember to end a wait, and the end
//! can't disagree with the log.
//!
//! Everything here is a pure function of the events it is given, so the
//! read gives the same answer in koto, in a dashboard and in any other
//! reader of the store.
//!
//! A reader that can't get an answer (no such session, a log it can't
//! parse) must say so rather than print an answer-shaped document; a
//! [`WaitRead`] is only ever built from a log that was read whole.

use serde::{Deserialize, Serialize};

use crate::engine::types::{Event, EventPayload};

/// The version of the read's JSON shape, printed as `v`.
pub const READ_VERSION: u32 = 1;

/// The context namespace koto keeps for its own bookkeeping. A write under
/// it is not the session working, so it ends no wait.
const KOTO_CONTEXT_PREFIX: &str = "koto/";

/// What one item of a wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitItemKind {
    /// A pull request's or commit's checks.
    Checks,
    /// Other koto sessions reaching their end.
    Session,
    /// Typed needs this session raised being answered.
    Need,
    /// An event outside koto, named in one line.
    Event,
    /// A point in time.
    Time,
    /// A harness task finishing.
    Task,
    /// The owner's next instruction; alone in its wait.
    NextInstruction,
}

/// What is armed to wake the session when an item is met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WaitSignal {
    /// A harness background task, by its id.
    Task { id: String },
    /// A scheduled wake-up.
    Schedule,
    /// A named watcher.
    Watcher { name: String },
}

/// One item of a wait: its kind, the fields naming its target (`ref` and
/// `checks` for a `checks` item, and so on), and the signal armed for it.
///
/// The target fields are kept as given, so an item reads back exactly as it
/// was declared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitItem {
    pub kind: WaitItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<WaitSignal>,
    #[serde(flatten)]
    pub target: serde_json::Map<String, serde_json::Value>,
}

/// Where a wait came from: declared by the agent with `koto wait set`, or
/// recorded by the engine for a template state carrying a `wait:` marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitSource {
    Declared,
    State(String),
}

/// Whether the harness's tool-call hook was seen running for the session
/// that recorded the wait. A reader treats an `unseen` wait as "can't tell"
/// for `armed`: nothing is known to end it when the session works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActivityHook {
    Seen,
    Unseen,
}

/// Why a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitEndReason {
    /// A new wait was recorded while this one was in effect.
    Replaced,
    /// `koto wait clear`.
    Cleared,
    /// The session left the marked state the wait came from.
    Transition,
    /// The session reached a terminal state.
    SessionEnded,
    /// The session went back to work.
    Activity,
}

/// Whether `event` is the session working: an event a session appends to
/// its own log when it does something, which ends any wait in effect.
///
/// An allowlist, so it fails closed: a new event type ends no wait until it
/// is added here. Not activity: events others write into this log (a
/// child's completion, request-leg and audit events), reads and directive
/// deliveries (what a `koto next` that only looks writes), the wait events
/// themselves, and context writes under koto's own `koto/` namespace.
pub fn is_activity(event: &Event) -> bool {
    match &event.payload {
        EventPayload::EvidenceSubmitted { .. }
        | EventPayload::Transitioned { .. }
        | EventPayload::DirectedTransition { .. } => true,
        EventPayload::ContextAdded { key, .. } => !key.starts_with(KOTO_CONTEXT_PREFIX),
        _ => false,
    }
}

/// How a wait ended, as the read reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitEnd {
    /// The timestamp of the event that ended it: the `wait_ended` event, or
    /// the activity-class event the end was derived from.
    pub at: String,
    pub reason: WaitEndReason,
}

/// The most recent wait a session recorded, and its end if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentWait<'e> {
    /// The `wait_recorded` event's sequence number.
    pub seq: u64,
    /// The `wait_recorded` event's timestamp.
    pub recorded_at: &'e str,
    pub record: &'e crate::engine::types::WaitRecorded,
    /// `None` while the wait is in effect.
    pub ended: Option<WaitEnd>,
}

impl CurrentWait<'_> {
    /// Whether the wait is still in effect.
    pub fn in_effect(&self) -> bool {
        self.ended.is_none()
    }
}

/// The most recent wait in `events`, with its end: the first `wait_ended`
/// naming it or the first activity-class event after its record, whichever
/// comes first in the log. `None` when the session never recorded one.
pub fn current_wait(events: &[Event]) -> Option<CurrentWait<'_>> {
    let (index, event, record) = events.iter().enumerate().rev().find_map(|(i, e)| {
        if let EventPayload::WaitRecorded(r) = &e.payload {
            Some((i, e, r))
        } else {
            None
        }
    })?;
    let ended = events[index + 1..].iter().find_map(|e| match &e.payload {
        EventPayload::WaitEnded(end) if end.wait_id == record.wait_id => Some(WaitEnd {
            at: e.timestamp.clone(),
            reason: end.reason,
        }),
        _ if is_activity(e) => Some(WaitEnd {
            at: e.timestamp.clone(),
            reason: WaitEndReason::Activity,
        }),
        _ => None,
    });
    Some(CurrentWait {
        seq: event.seq,
        recorded_at: &event.timestamp,
        record,
        ended,
    })
}

/// Whether an item is met. Computed per kind in a later step; until then
/// every item reads `unknown`, which counts as unmet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Met {
    Yes,
    No,
    Unknown,
}

impl Serialize for Met {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Met::Yes => s.serialize_bool(true),
            Met::No => s.serialize_bool(false),
            Met::Unknown => s.serialize_str("unknown"),
        }
    }
}

/// Why the read says the session is armed or not (PRD R9). Armed reasons
/// come first, in the order that breaks a tie between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArmedReason {
    Koto,
    Task,
    Schedule,
    Watcher,
    Owner,
    NoneDeclared,
    NoSignal,
    AllMet,
}

impl ArmedReason {
    /// Whether this reason means something is armed to wake the session.
    pub fn armed(self) -> bool {
        matches!(
            self,
            ArmedReason::Koto
                | ArmedReason::Task
                | ArmedReason::Schedule
                | ArmedReason::Watcher
                | ArmedReason::Owner
        )
    }
}

/// One item as the read shows it: the item as declared, plus `met`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadItem {
    #[serde(flatten)]
    pub item: WaitItem,
    pub met: Met,
}

/// The wait as the read shows it. It stays in the read after it ends, with
/// `ended_at` and `ended_reason` set, so a reader can tell a wait that is
/// over from one never declared.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadWait {
    pub id: String,
    pub source: WaitSource,
    pub recorded_at: String,
    /// The harness session the wait was recorded in, `null` when koto
    /// didn't know it.
    pub harness_session: Option<String>,
    pub activity_hook: ActivityHook,
    pub items: Vec<ReadItem>,
    pub ended_at: Option<String>,
    pub ended_reason: Option<WaitEndReason>,
}

/// The read of one session's wait, printed by `koto wait show --format v1`.
///
/// `armed` and `reason` are at the top level so they sit in the same place
/// whether a wait exists or not. `wait` is `null` only when the session
/// never recorded one.
///
/// A reader treats a wait whose `activity_hook` is `unseen` as "can't tell"
/// for `armed`, never as a trusted armed stop.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WaitRead {
    pub v: u32,
    pub session: String,
    pub armed: bool,
    pub reason: ArmedReason,
    pub wait: Option<ReadWait>,
}

/// The armed reason of a wait in effect whose items read `met` as given,
/// by PRD R9's table: the first armed reason in table order that an unmet
/// item gives, else `all-met` when every item is met, else `no-signal`.
pub fn armed_reason(items: &[ReadItem]) -> ArmedReason {
    let mut best: Option<ArmedReason> = None;
    let mut consider = |r: ArmedReason| {
        if best.is_none_or(|b| r < b) {
            best = Some(r);
        }
    };
    for read in items {
        let item = &read.item;
        if item.kind == WaitItemKind::NextInstruction {
            consider(ArmedReason::Owner);
        }
        if read.met == Met::Yes {
            continue;
        }
        match item.kind {
            WaitItemKind::Session | WaitItemKind::Need => consider(ArmedReason::Koto),
            WaitItemKind::Task => consider(ArmedReason::Task),
            _ => {}
        }
        match &item.signal {
            Some(WaitSignal::Task { .. }) => consider(ArmedReason::Task),
            Some(WaitSignal::Schedule) => consider(ArmedReason::Schedule),
            Some(WaitSignal::Watcher { .. }) => consider(ArmedReason::Watcher),
            None => {}
        }
    }
    match best {
        Some(reason) => reason,
        None if items.iter().all(|i| i.met == Met::Yes) => ArmedReason::AllMet,
        None => ArmedReason::NoSignal,
    }
}

/// Read `session`'s wait from its whole log.
pub fn read(session: &str, events: &[Event]) -> WaitRead {
    let Some(current) = current_wait(events) else {
        return WaitRead {
            v: READ_VERSION,
            session: session.to_string(),
            armed: false,
            reason: ArmedReason::NoneDeclared,
            wait: None,
        };
    };
    let items: Vec<ReadItem> = current
        .record
        .items
        .iter()
        .map(|item| ReadItem {
            item: item.clone(),
            met: Met::Unknown,
        })
        .collect();
    let reason = if current.in_effect() {
        armed_reason(&items)
    } else {
        ArmedReason::NoneDeclared
    };
    let (ended_at, ended_reason) = match &current.ended {
        Some(end) => (Some(end.at.clone()), Some(end.reason)),
        None => (None, None),
    };
    WaitRead {
        v: READ_VERSION,
        session: session.to_string(),
        armed: reason.armed(),
        reason,
        wait: Some(ReadWait {
            id: current.record.wait_id.clone(),
            source: current.record.source.clone(),
            recorded_at: current.recorded_at.to_string(),
            harness_session: current.record.harness_session.clone(),
            activity_hook: current.record.activity_hook,
            items,
            ended_at,
            ended_reason,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{WaitEnded, WaitRecorded, WAIT_ENDED, WAIT_RECORDED};

    fn event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: format!("2026-12-17T20:40:{seq:02}Z"),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn checks_item() -> WaitItem {
        serde_json::from_value(serde_json::json!({
            "kind": "checks", "ref": "0123abc", "checks": ["build"],
            "signal": {"kind": "task", "id": "b7"}
        }))
        .unwrap()
    }

    fn recorded(id: &str, items: Vec<WaitItem>) -> EventPayload {
        EventPayload::WaitRecorded(WaitRecorded {
            wait_id: id.to_string(),
            source: WaitSource::Declared,
            items,
            harness_session: None,
            activity_hook: ActivityHook::Unseen,
        })
    }

    fn ended(id: &str, reason: WaitEndReason) -> EventPayload {
        EventPayload::WaitEnded(WaitEnded {
            wait_id: id.to_string(),
            reason,
        })
    }

    /// A payload parsed from its log form, so a test names only the
    /// fields it cares about.
    fn parsed(ty: &str, payload: serde_json::Value) -> EventPayload {
        let line = serde_json::json!({"seq": 1, "timestamp": "t", "type": ty, "payload": payload});
        serde_json::from_value::<Event>(line).unwrap().payload
    }

    fn evidence() -> EventPayload {
        parsed(
            "evidence_submitted",
            serde_json::json!({"state": "work", "fields": {"verdict": "again"}}),
        )
    }

    fn context(key: &str) -> EventPayload {
        EventPayload::ContextAdded {
            key: key.into(),
            hash: "h".into(),
            size: 1,
            writer: None,
        }
    }

    #[test]
    fn a_log_with_no_wait_reads_none_declared() {
        let r = read("wf", &[event(1, evidence())]);
        assert!(!r.armed);
        assert_eq!(r.reason, ArmedReason::NoneDeclared);
        assert!(r.wait.is_none());
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(json["reason"], "none-declared");
        assert!(json["wait"].is_null());
    }

    #[test]
    fn a_wait_with_a_task_signal_reads_armed_by_task() {
        let events = vec![
            event(1, evidence()),
            event(2, recorded("w-1", vec![checks_item()])),
        ];
        let r = read("wf", &events);
        assert!(r.armed);
        assert_eq!(r.reason, ArmedReason::Task);
        let json = serde_json::to_value(&r).unwrap();
        let wait = &json["wait"];
        assert_eq!(wait["id"], "w-1");
        assert_eq!(wait["source"], "declared");
        assert_eq!(wait["recorded_at"], "2026-12-17T20:40:02Z");
        assert!(wait["ended_at"].is_null());
        assert!(wait["ended_reason"].is_null());
        let item = &wait["items"][0];
        assert_eq!(item["kind"], "checks");
        assert_eq!(item["ref"], "0123abc");
        assert_eq!(item["checks"], serde_json::json!(["build"]));
        assert_eq!(item["met"], "unknown");
        assert_eq!(
            item["signal"],
            serde_json::json!({"kind": "task", "id": "b7"})
        );
    }

    #[test]
    fn the_first_activity_after_the_record_ends_it_at_that_events_time() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, context("koto/links/x")),
            event(3, evidence()),
            event(4, ended("w-1", WaitEndReason::Cleared)),
        ];
        let r = read("wf", &events);
        assert!(!r.armed);
        assert_eq!(r.reason, ArmedReason::NoneDeclared);
        let wait = r.wait.unwrap();
        assert_eq!(wait.ended_reason, Some(WaitEndReason::Activity));
        assert_eq!(wait.ended_at.as_deref(), Some("2026-12-17T20:40:03Z"));
        assert_eq!(wait.id, "w-1");
    }

    #[test]
    fn an_explicit_end_before_any_activity_is_the_end() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, ended("w-1", WaitEndReason::Cleared)),
            event(3, evidence()),
        ];
        let wait = read("wf", &events).wait.unwrap();
        assert_eq!(wait.ended_reason, Some(WaitEndReason::Cleared));
        assert_eq!(wait.ended_at.as_deref(), Some("2026-12-17T20:40:02Z"));
    }

    #[test]
    fn the_latest_record_is_the_wait_and_an_end_for_another_id_is_not_its_end() {
        let events = vec![
            event(1, recorded("w-1", vec![checks_item()])),
            event(2, ended("w-1", WaitEndReason::Replaced)),
            event(3, recorded("w-2", vec![checks_item()])),
            event(4, ended("w-1", WaitEndReason::Cleared)),
        ];
        let r = read("wf", &events);
        assert!(r.armed);
        let wait = r.wait.unwrap();
        assert_eq!(wait.id, "w-2");
        assert_eq!(wait.ended_reason, None);
    }

    #[test]
    fn activity_is_an_allowlist() {
        assert!(is_activity(&event(1, evidence())));
        assert!(is_activity(&event(1, context("plan.md"))));
        assert!(!is_activity(&event(1, context("koto/wait/pointer"))));
        assert!(!is_activity(&event(1, recorded("w", vec![]))));
        assert!(!is_activity(&event(1, ended("w", WaitEndReason::Cleared))));
        assert!(!is_activity(&event(
            1,
            EventPayload::InstructionsDelivered {
                state: "work".into(),
                details_included: None,
            }
        )));
        assert!(!is_activity(&event(
            1,
            parsed(
                "context_read",
                serde_json::json!({"key": "plan.md", "reader": "x", "state": "work", "present": true}),
            )
        )));
    }

    fn item(kind: &str, signal: Option<serde_json::Value>, met: Met) -> ReadItem {
        let mut v = serde_json::json!({"kind": kind});
        if let Some(s) = signal {
            v["signal"] = s;
        }
        ReadItem {
            item: serde_json::from_value(v).unwrap(),
            met,
        }
    }

    #[test]
    fn armed_reasons_follow_the_table_order() {
        use ArmedReason::*;
        let task = Some(serde_json::json!({"kind": "task", "id": "t"}));
        let sched = Some(serde_json::json!({"kind": "schedule"}));
        let watch = Some(serde_json::json!({"kind": "watcher", "name": "n"}));
        assert_eq!(
            armed_reason(&[item("checks", None, Met::Unknown)]),
            NoSignal
        );
        assert_eq!(armed_reason(&[item("checks", None, Met::Yes)]), AllMet);
        assert_eq!(
            armed_reason(&[item("checks", task.clone(), Met::Yes)]),
            AllMet
        );
        assert_eq!(
            armed_reason(&[item("checks", watch.clone(), Met::No)]),
            Watcher
        );
        assert_eq!(
            armed_reason(&[
                item("checks", watch, Met::No),
                item("event", sched.clone(), Met::Unknown)
            ]),
            Schedule
        );
        assert_eq!(
            armed_reason(&[
                item("event", sched, Met::Unknown),
                item("checks", task, Met::Unknown)
            ]),
            Task
        );
        assert_eq!(armed_reason(&[item("task", None, Met::Unknown)]), Task);
        assert_eq!(
            armed_reason(&[
                item("task", None, Met::Unknown),
                item("session", None, Met::Unknown)
            ]),
            Koto
        );
        assert_eq!(
            armed_reason(&[item("next-instruction", None, Met::Unknown)]),
            Owner
        );
        assert!(Owner.armed() && Koto.armed() && !NoSignal.armed() && !AllMet.armed());
    }

    #[test]
    fn wait_events_round_trip_through_the_log_line() {
        let lines = [
            r#"{"seq":5,"timestamp":"2026-12-17T20:40:00Z","type":"wait_recorded","payload":{"wait_id":"w-1","source":"declared","items":[{"kind":"checks","ref":"0123abc","checks":["build"],"signal":{"kind":"task","id":"b7"}}],"activity_hook":"unseen"}}"#,
            r#"{"seq":6,"timestamp":"2026-12-17T20:40:01Z","type":"wait_ended","payload":{"wait_id":"w-1","reason":"session-ended"}}"#,
        ];
        let first: Event = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first.event_type, WAIT_RECORDED);
        assert_eq!(first.payload.type_name(), WAIT_RECORDED);
        let EventPayload::WaitRecorded(r) = &first.payload else {
            panic!("not a wait record: {:?}", first.payload);
        };
        assert_eq!(r.wait_id, "w-1");
        assert_eq!(r.items, vec![checks_item()]);
        assert_eq!(r.harness_session, None);
        let second: Event = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second.payload.type_name(), WAIT_ENDED);
        assert_eq!(second.payload, ended("w-1", WaitEndReason::SessionEnded));
        for line in lines {
            let event: Event = serde_json::from_str(line).unwrap();
            let back = serde_json::to_value(&event).unwrap();
            let orig: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(back, orig);
        }
        let state = event(
            1,
            EventPayload::WaitRecorded(WaitRecorded {
                wait_id: "w-2".into(),
                source: WaitSource::State("await".into()),
                items: vec![],
                harness_session: Some("h1".into()),
                activity_hook: ActivityHook::Seen,
            }),
        );
        let line = serde_json::to_string(&state).unwrap();
        let back: Event = serde_json::from_str(&line).unwrap();
        assert_eq!(back.payload, state.payload);
    }

    /// The previous release has no wait variants: its dispatch on the event
    /// type sends `wait_recorded` and `wait_ended` to its catch-all arm,
    /// which keeps any JSON payload as `Unknown`. This build sends a wait
    /// line whose payload it can't parse to the same place, which is the
    /// path exercised here; either way the lines after it still parse.
    #[test]
    fn a_wait_line_a_reader_cant_parse_lands_in_unknown_and_the_log_reads_on() {
        let log = [
            r#"{"seq":5,"timestamp":"2026-12-17T20:40:00Z","type":"wait_recorded","payload":{"wait_id":"w-1","source":"from-the-future","items":[]}}"#,
            r#"{"seq":6,"timestamp":"2026-12-17T20:40:01Z","type":"wait_ended","payload":{"wait_id":"w-1","reason":"a-reason-from-the-future"}}"#,
            r#"{"seq":7,"timestamp":"2026-12-17T20:40:02Z","type":"evidence_submitted","payload":{"state":"work","fields":{"verdict":"again"}}}"#,
        ];
        let events: Vec<Event> = log
            .iter()
            .map(|l| serde_json::from_str(l).expect("every line parses"))
            .collect();
        for (e, ty) in events.iter().zip([WAIT_RECORDED, WAIT_ENDED]) {
            match &e.payload {
                EventPayload::Unknown { type_name, .. } => assert_eq!(type_name, ty),
                other => panic!("expected Unknown, got {other:?}"),
            }
            // The original type string is kept, so the line writes back as read.
            assert_eq!(e.event_type, ty);
        }
        assert!(matches!(
            events[2].payload,
            EventPayload::EvidenceSubmitted { .. }
        ));
        // A log whose only wait lines can't be read reads as none declared.
        assert_eq!(read("wf", &events).reason, ArmedReason::NoneDeclared);
    }
}
