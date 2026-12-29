//! One read of a session's standing: what `koto session list --state`
//! reports about each session, and what the retention engine
//! ([`crate::session::hierarchy`]) inspects in full for the members of a
//! hierarchy it judges.
//!
//! [`inspect`] reads a session's header and log from the local store and
//! looks its current state up in the compiled template, which a
//! [`TemplateCache`] reads and parses once per path for a whole listing:
//! most sessions in a store share a handful of templates. Nothing here
//! writes, and nothing reaches a remote store.
//!
//! [`inspect_with_steps`] is the same read, adding the states the session
//! entered from the log it already read (`koto session list --steps`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::engine::persistence::{self, LogBreak};
use crate::engine::types::{Event, EventPayload};
use crate::session::state_file_name;
use crate::template::types::CompiledTemplate;

/// Where a session stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Readable and not finished.
    Running,
    /// Standing in a state its template marks `terminal`.
    Terminal,
    /// Its log records a cancellation that no later transition or rewind
    /// follows.
    Cancelled,
    /// The header, the log or the template can't be read, or the session
    /// directory is a symlink.
    Unreadable,
    /// Its log holds the seal `koto session replace` writes: the session
    /// was replaced and its successor holds its name now.
    Replaced,
}

/// What [`inspect`] learned about one session.
#[derive(Debug, Clone)]
pub struct Inspection {
    pub status: SessionStatus,
    /// The current state's name; `None` when it couldn't be derived.
    pub state: Option<String>,
    /// The title the session's template gives that state; `None` when it
    /// gives none, has no such state, or the state isn't known.
    pub state_title: Option<String>,
    /// True when the current state is a terminal declared `failure: true`.
    pub failure: bool,
    /// The timestamp of the last event in the log.
    pub finished_at: Option<String>,
    /// For a terminal session, the timestamp of the event that moved it
    /// into its terminal state; for a cancelled one, that of the trailing
    /// cancel. `None` while it runs or can't be read. Unlike
    /// `finished_at`, a later read or context write doesn't move it.
    pub stopped_at: Option<String>,
    /// Whether the log is missing a piece no `koto next` has shown: it ends
    /// in an unfinished line, or holds the mark of one that was cut off.
    /// False for a session that can't be read, and for one that was
    /// superseded or replaced: its successor carries the mark, or the
    /// command that opened a successor starting afresh has shown it.
    pub missing_piece: bool,
}

/// Compiled templates read so far, by path. A template that fails to read
/// or parse is remembered as `None`, so it isn't read again.
#[derive(Default)]
pub struct TemplateCache {
    templates: HashMap<String, Option<CompiledTemplate>>,
}

impl TemplateCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&mut self, path: &str) -> Option<&CompiledTemplate> {
        self.templates
            .entry(path.to_string())
            .or_insert_with(|| {
                let bytes = std::fs::read(path).ok()?;
                serde_json::from_slice(&bytes).ok()
            })
            .as_ref()
    }
}

/// The header fields `koto session prune` reads alongside an [`Inspection`].
#[derive(Debug, Clone, Default)]
pub struct HeaderFields {
    /// The header's `session_id`; `None` when it is empty.
    pub session_id: Option<String>,
    pub execution_dir: Option<PathBuf>,
    pub parent_workflow: Option<String>,
}

/// Inspect session `name` under the local store `base`.
pub fn inspect(base: &Path, name: &str, cache: &mut TemplateCache) -> Inspection {
    inspect_full(base, name, cache).0
}

/// [`inspect`], plus the header fields when the header could be read. A
/// session whose header parses but whose log or template doesn't is still
/// `Unreadable`, and its header fields are still returned.
pub fn inspect_full(
    base: &Path,
    name: &str,
    cache: &mut TemplateCache,
) -> (Inspection, Option<HeaderFields>) {
    let (inspection, fields, _) = read_session(base, name, cache);
    (inspection, fields)
}

/// One state a session entered, as `koto session list --steps` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepEntry {
    /// The state's name.
    pub state: String,
    /// The title the session's template gives the state; null when it gives
    /// none, has no such state or can't be read.
    pub state_title: Option<String>,
    /// The timestamp of the event that moved the session into the state,
    /// as the log records it.
    pub entered_at: String,
}

/// The states a session entered, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Steps {
    /// False when part of the log, or all of it, couldn't be read.
    pub complete: bool,
    /// Why the read is incomplete: `unreadable` when the session directory
    /// is missing or a symlink, or the log or its header can't be read,
    /// otherwise the code of the [`LogBreak`] where the read stopped (which
    /// may leave no entries, when the first event is the broken line).
    /// Absent when `complete` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// What was read, which may be nothing.
    pub entries: Vec<StepEntry>,
}

/// [`inspect`], plus the states the session entered, from the same read of
/// its log.
///
/// Every `transitioned`, `directed_transition` and `rewound` event is an
/// entry, the state it moved the session into and its timestamp: the
/// initial state through the transition `koto init` writes, and a state
/// entered again (a loop or a rewind) once per entry. Those are the events
/// the current state is derived from, so on a readable session the last
/// entry is [`Inspection::state`]. A log that can't be read past some line
/// gives the entries before it, with `complete: false` and the
/// [`LogBreak`]'s code; one whose header can't be read, or a session
/// directory that is missing or a symlink, gives no entries and the reason
/// `unreadable`.
pub fn inspect_with_steps(
    base: &Path,
    name: &str,
    cache: &mut TemplateCache,
) -> (Inspection, Steps) {
    let (inspection, _, read) = read_session(base, name, cache);
    let steps = match read {
        None => Steps {
            complete: false,
            reason: Some("unreadable"),
            entries: Vec::new(),
        },
        Some(ReadEvents {
            events,
            stop,
            template_path,
        }) => {
            // The template the log names covers every entry: a replace that
            // keeps the log keeps the template too, and one that starts
            // afresh starts a new log. On a readable session `read_session`
            // has put it in the cache already.
            let template = template_path.and_then(|path| cache.get(&path));
            Steps {
                complete: stop.is_none(),
                reason: stop.map(LogBreak::code),
                entries: steps_of(&events, template),
            }
        }
    };
    (inspection, steps)
}

/// The states `events` moved a session into, oldest first, each with the
/// title `template` gives it.
fn steps_of(events: &[Event], template: Option<&CompiledTemplate>) -> Vec<StepEntry> {
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::Transitioned { to, .. }
            | EventPayload::DirectedTransition { to, .. }
            | EventPayload::Rewound { to, .. } => Some(StepEntry {
                state: to.clone(),
                state_title: template.and_then(|t| t.state_title(to)).map(str::to_string),
                entered_at: e.timestamp.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// The events a log read gave, with where the read stopped short and the
/// path of the template they name, when they name one.
struct ReadEvents {
    events: Vec<Event>,
    stop: Option<LogBreak>,
    template_path: Option<String>,
}

/// The one read behind [`inspect_full`] and [`inspect_with_steps`]: the
/// inspection, the header fields, and the events read with where the read
/// stopped, `None` when not even the header could be read.
fn read_session(
    base: &Path,
    name: &str,
    cache: &mut TemplateCache,
) -> (Inspection, Option<HeaderFields>, Option<ReadEvents>) {
    let unreadable = || Inspection {
        status: SessionStatus::Unreadable,
        state: None,
        state_title: None,
        failure: false,
        finished_at: None,
        stopped_at: None,
        missing_piece: false,
    };

    let session_dir = base.join(name);
    match std::fs::symlink_metadata(&session_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return (unreadable(), None, None),
    }
    let state_path = session_dir.join(state_file_name(name));

    let Ok(prefix) = persistence::read_events_prefix(&state_path) else {
        return (unreadable(), None, None);
    };
    let stop = prefix.stop;
    // A stop the whole-log read refuses leaves the session unreadable, with
    // no header fields, exactly as when `read_events` fails.
    let refused = matches!(stop, Some(LogBreak::MalformedEvent | LogBreak::SequenceGap));
    let header = prefix.header;
    let events = prefix.events;
    let machine = persistence::derive_machine_state(&header, &events, &session_dir);
    let read = |events| {
        Some(ReadEvents {
            events,
            stop,
            template_path: machine.as_ref().map(|m| m.template_path.clone()),
        })
    };
    if refused {
        return (unreadable(), None, read(events));
    }
    let fields = HeaderFields {
        session_id: Some(header.session_id.clone()).filter(|id| !id.is_empty()),
        execution_dir: header.execution_dir.clone(),
        parent_workflow: header.parent_workflow.clone(),
    };
    let finished_at = events.last().map(|e| e.timestamp.clone());

    let Some(standing) = &machine else {
        return (unreadable(), Some(fields), read(events));
    };
    let Some(compiled) = cache.get(&standing.template_path) else {
        return (unreadable(), Some(fields), read(events));
    };
    let template_state = compiled.states.get(&standing.current_state);

    let (status, stopped_at) = status_of(&events, template_state.is_some_and(|s| s.terminal));
    let failure = status == SessionStatus::Terminal && template_state.is_some_and(|s| s.failure);
    let missing_piece = crate::session::lost_piece::missing(&events, stop, &state_path);

    (
        Inspection {
            status,
            state: Some(standing.current_state.clone()),
            state_title: template_state.and_then(|s| s.title.clone()),
            failure,
            finished_at,
            stopped_at,
            missing_piece,
        },
        Some(fields),
        read(events),
    )
}

/// Where a readable log stands, given whether the state it stands in is
/// terminal in its template, and when it stopped: the rules [`inspect`]
/// applies, shared with the bucket walk, which reads a later member's log
/// from the bucket (`crate::session::continues_bucket`). A trailing cancel
/// is `Cancelled`, stopped at that cancel; a terminal state is `Terminal`,
/// stopped at the event that moved the session there; anything else is
/// `Running`, with no stop. A log holding a replace seal is `Replaced`,
/// stopped at the seal's `at`, before any of that is asked.
pub fn status_of(events: &[Event], terminal: bool) -> (SessionStatus, Option<String>) {
    // A replace seal closes the session whatever it stood in, and nothing
    // writes after it, so it stops the session at the seal's own `at`.
    if let Some(seal) = replace_seal(events) {
        return (SessionStatus::Replaced, Some(seal));
    }
    let status = if cancelled_last(events) {
        SessionStatus::Cancelled
    } else if terminal {
        SessionStatus::Terminal
    } else {
        SessionStatus::Running
    };
    let stopped_at = match status {
        SessionStatus::Cancelled => trailing_cancel(events),
        SessionStatus::Terminal => last_state_change(events),
        _ => None,
    }
    .map(|e| e.timestamp.clone());
    (status, stopped_at)
}

/// The `at` of the replace seal `events` hold, if any.
fn replace_seal(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| {
        crate::engine::persistence::SupersedeFence::from_payload(&e.payload)
            .filter(|f| f.is_replace_seal())
            .map(|f| f.at)
    })
}

/// True when the log holds a `workflow_cancelled` that no transition,
/// directed transition or rewind follows.
fn cancelled_last(events: &[Event]) -> bool {
    trailing_cancel(events).is_some()
}

/// The last event that is a cancel, a transition, a directed transition
/// or a rewind: the one that last set where the session stands.
pub(crate) fn last_standing_event(events: &[Event]) -> Option<&Event> {
    events.iter().rev().find(|e| {
        matches!(
            e.payload,
            EventPayload::WorkflowCancelled { .. }
                | EventPayload::Transitioned { .. }
                | EventPayload::DirectedTransition { .. }
                | EventPayload::Rewound { .. }
        )
    })
}

/// The `workflow_cancelled` no transition, directed transition or rewind
/// follows.
fn trailing_cancel(events: &[Event]) -> Option<&Event> {
    last_standing_event(events)
        .filter(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
}

/// The transition, directed transition or rewind that moved the session
/// into the state it stands in.
fn last_state_change(events: &[Event]) -> Option<&Event> {
    last_standing_event(events)
        .filter(|e| !matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
}

/// Whether `recorded` is `filter` or lies under it, compared by whole path
/// components. `filter` is expected without trailing slashes; `/` matches
/// every absolute path.
pub fn under_dir(recorded: &Path, filter: &Path) -> bool {
    recorded.starts_with(filter)
}

/// Normalize an `--execution-dir` argument: canonicalized when it resolves on
/// this host, used as given otherwise. Trailing slashes are dropped by
/// `Path`'s component iteration, so `/a/b/` and `/a/b` compare the same.
pub fn normalize_filter(arg: &str) -> PathBuf {
    let given = PathBuf::from(arg);
    std::fs::canonicalize(&given).unwrap_or_else(|_| given.components().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_dir_compares_whole_components() {
        let f = Path::new("/x/a/b");
        assert!(under_dir(Path::new("/x/a/b"), f));
        assert!(under_dir(Path::new("/x/a/b/c"), f));
        assert!(!under_dir(Path::new("/x/a/bc"), f));
        assert!(!under_dir(Path::new("/x/a"), f));
        assert!(under_dir(Path::new("/anything"), Path::new("/")));
    }

    #[test]
    fn normalize_filter_drops_trailing_slashes_for_a_missing_dir() {
        assert_eq!(
            normalize_filter("/no/such/dir/for/koto/"),
            PathBuf::from("/no/such/dir/for/koto")
        );
    }

    fn event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: format!("2026-10-12T00:00:0{seq}Z"),
            event_type: String::new(),
            payload,
            idempotency_hash: None,
        }
    }

    #[test]
    fn a_cancel_counts_only_until_the_log_moves_on() {
        let cancel = || EventPayload::WorkflowCancelled {
            state: "start".to_string(),
            reason: "test".to_string(),
            replaced_by: None,
            replaced_by_session_id: None,
        };
        let rewind = || EventPayload::Rewound {
            from: "start".to_string(),
            to: "start".to_string(),
            rationale: None,
            opens_epoch: None,
        };
        assert!(cancelled_last(&[event(1, cancel())]));
        assert!(!cancelled_last(&[event(1, cancel()), event(2, rewind())]));
        assert!(cancelled_last(&[event(1, rewind()), event(2, cancel())]));
        assert!(!cancelled_last(&[]));
    }

    #[test]
    fn the_stop_is_the_event_that_set_the_standing_not_the_last_event() {
        let to_done = || EventPayload::Transitioned {
            from: Some("work".to_string()),
            to: "done".to_string(),
            condition_type: "auto".to_string(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        };
        let cancel = || EventPayload::WorkflowCancelled {
            state: "work".to_string(),
            reason: "test".to_string(),
            replaced_by: None,
            replaced_by_session_id: None,
        };
        let read = || EventPayload::ContextRead {
            key: "k".to_string(),
            reader: "cli".to_string(),
            state: "done".to_string(),
            present: false,
            hash: None,
            access: None,
            gate: None,
            session: None,
        };
        let events = [event(1, to_done()), event(2, read())];
        assert_eq!(last_state_change(&events).map(|e| e.seq), Some(1));
        assert!(trailing_cancel(&events).is_none());

        let events = [event(1, to_done()), event(2, cancel()), event(3, read())];
        assert_eq!(trailing_cancel(&events).map(|e| e.seq), Some(2));
        assert!(last_state_change(&events).is_none());
    }

    #[test]
    fn a_symlinked_session_directory_is_unreadable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("linked")).unwrap();
        let got = inspect(tmp.path(), "linked", &mut TemplateCache::new());
        assert_eq!(got.status, SessionStatus::Unreadable);
    }

    #[test]
    fn a_missing_session_is_unreadable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let got = inspect(tmp.path(), "absent", &mut TemplateCache::new());
        assert_eq!(got.status, SessionStatus::Unreadable);
    }

    /// A log for session `name` under `base`: a header, then `lines` as its
    /// event lines, exactly as given.
    fn write_log(base: &Path, name: &str, lines: &[String]) {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = format!(
            "{{\"schema_version\":1,\"workflow\":\"{name}\",\"template_hash\":\"abc\",\
             \"created_at\":\"2026-12-13T14:00:00.000Z\"}}\n"
        );
        for l in lines {
            text.push_str(l);
            text.push('\n');
        }
        std::fs::write(dir.join(state_file_name(name)), text).unwrap();
    }

    fn line(seq: u64, ms: u32, kind: &str, payload: &str) -> String {
        format!(
            "{{\"seq\":{seq},\"timestamp\":\"2026-12-13T14:00:01.{ms:03}Z\",\
             \"type\":\"{kind}\",\"payload\":{payload}}}"
        )
    }

    /// Init, then a, b, a again through a rewind, b through a directed
    /// transition, with evidence and a context write between that move
    /// nothing.
    fn looping_log() -> Vec<String> {
        vec![
            line(
                1,
                1,
                "workflow_initialized",
                r#"{"template_path":"t.json","variables":{}}"#,
            ),
            line(
                2,
                2,
                "transitioned",
                r#"{"from":null,"to":"a","condition_type":"auto"}"#,
            ),
            line(
                3,
                3,
                "evidence_submitted",
                r#"{"state":"a","fields":{"go":"yes"}}"#,
            ),
            line(
                4,
                4,
                "transitioned",
                r#"{"from":"a","to":"b","condition_type":"evidence"}"#,
            ),
            line(5, 5, "rewound", r#"{"from":"b","to":"a"}"#),
            line(6, 6, "directed_transition", r#"{"from":"a","to":"b"}"#),
        ]
    }

    fn entries(steps: &Steps) -> Vec<(&str, &str)> {
        steps
            .entries
            .iter()
            .map(|e| (e.state.as_str(), e.entered_at.as_str()))
            .collect()
    }

    #[test]
    fn steps_list_every_state_entered_repeats_included() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_log(tmp.path(), "s", &looping_log());
        let (seen, steps) = inspect_with_steps(tmp.path(), "s", &mut TemplateCache::new());
        assert!(steps.complete);
        assert_eq!(steps.reason, None);
        assert_eq!(
            entries(&steps),
            vec![
                ("a", "2026-12-13T14:00:01.002Z"),
                ("b", "2026-12-13T14:00:01.004Z"),
                ("a", "2026-12-13T14:00:01.005Z"),
                ("b", "2026-12-13T14:00:01.006Z"),
            ]
        );
        // The template is missing, so the row itself is unreadable; the log
        // was read whole, so its steps are complete.
        assert_eq!(seen.status, SessionStatus::Unreadable);
        assert_eq!(
            serde_json::to_value(&steps).unwrap()["reason"],
            serde_json::Value::Null
        );
        assert!(serde_json::to_value(&steps)
            .unwrap()
            .as_object()
            .unwrap()
            .get("reason")
            .is_none());
    }

    #[test]
    fn a_truncated_tail_gives_what_was_read() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut log = looping_log();
        log.push(r#"{"seq":7,"timestamp":"2026-12-13T14:00:01.007Z","type":"transi"#.to_string());
        write_log(tmp.path(), "s", &log);
        let (_, steps) = inspect_with_steps(tmp.path(), "s", &mut TemplateCache::new());
        assert!(!steps.complete);
        assert_eq!(steps.reason, Some("truncated_tail"));
        assert_eq!(steps.entries.len(), 4);
    }

    #[test]
    fn a_broken_line_stops_the_read_and_leaves_the_row_unreadable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut log = looping_log();
        log.insert(4, "not an event".to_string());
        write_log(tmp.path(), "malformed", &log);
        let (seen, steps) = inspect_with_steps(tmp.path(), "malformed", &mut TemplateCache::new());
        assert_eq!(seen.status, SessionStatus::Unreadable);
        assert!(!steps.complete);
        assert_eq!(steps.reason, Some("malformed_event"));
        assert_eq!(
            entries(&steps),
            vec![
                ("a", "2026-12-13T14:00:01.002Z"),
                ("b", "2026-12-13T14:00:01.004Z"),
            ]
        );

        let mut log = looping_log();
        log[4] = line(9, 5, "rewound", r#"{"from":"b","to":"a"}"#);
        write_log(tmp.path(), "gap", &log);
        let (seen, steps) = inspect_with_steps(tmp.path(), "gap", &mut TemplateCache::new());
        assert_eq!(seen.status, SessionStatus::Unreadable);
        assert_eq!(steps.reason, Some("sequence_gap"));
        assert_eq!(steps.entries.len(), 2);
    }

    #[test]
    fn a_log_that_cannot_be_read_at_all_has_no_steps() {
        let tmp = tempfile::TempDir::new().unwrap();
        let unreadable = Steps {
            complete: false,
            reason: Some("unreadable"),
            entries: Vec::new(),
        };
        let (seen, steps) = inspect_with_steps(tmp.path(), "absent", &mut TemplateCache::new());
        assert_eq!(seen.status, SessionStatus::Unreadable);
        assert_eq!(steps, unreadable);

        let dir = tmp.path().join("garbled");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(state_file_name("garbled")), "not a header\n").unwrap();
        let (_, steps) = inspect_with_steps(tmp.path(), "garbled", &mut TemplateCache::new());
        assert_eq!(steps, unreadable);

        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("linked")).unwrap();
        let (_, steps) = inspect_with_steps(tmp.path(), "linked", &mut TemplateCache::new());
        assert_eq!(steps, unreadable);
    }

    #[test]
    fn the_steps_read_inspects_as_the_plain_read_does() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_log(tmp.path(), "s", &looping_log());
        let mut log = looping_log();
        log.insert(2, "not an event".to_string());
        write_log(tmp.path(), "broken", &log);
        for name in ["s", "broken", "absent"] {
            let (plain, fields) = inspect_full(tmp.path(), name, &mut TemplateCache::new());
            let (with, _) = inspect_with_steps(tmp.path(), name, &mut TemplateCache::new());
            assert_eq!(plain.status, with.status, "{name}");
            assert_eq!(plain.state, with.state, "{name}");
            assert_eq!(plain.finished_at, with.finished_at, "{name}");
            // A log the whole-log read refuses gives no header fields, as
            // before the steps read existed.
            assert_eq!(fields.is_some(), name == "s", "{name}");
        }
    }
}
