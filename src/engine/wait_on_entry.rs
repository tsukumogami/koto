//! Recording a template state's `wait:` marker as the session's wait, and
//! ending it when the session leaves the state (DESIGN-declared-waits.md,
//! Decision 3).
//!
//! Three moments, each decided from the session's log:
//!
//! - **Leaving.** When a tick appends a state change (a transition, a
//!   `--to`, a rewind) while a wait recorded from a marked state is in
//!   effect, `wait_ended{transition}` goes in first; when the change reaches
//!   a terminal state, any wait in effect ends `session-ended`
//!   ([`leave_end`]). It goes before the state change because the change is
//!   itself activity (`koto_session_reader::waits::is_activity`): appended
//!   after, the read would already have ended the wait as `activity`.
//! - **Staying.** Where a tick stops in a marked state, after everything the
//!   tick does there (the batch scheduler included, so `children: true` sees
//!   the children it just spawned), [`settle`] records the state's wait,
//!   unless a wait the agent declared since the state's latest entry is
//!   still in effect ([`pending_wait`]). A tick that only looks writes no
//!   activity, so it can't end that declaration; a tick that submits
//!   evidence is activity, which ends it, and the state's wait is recorded
//!   in its place. A tick that finds the state's own wait for this entry
//!   still in effect with the same items records nothing.
//! - **Terminal.** A tick that stops in a terminal state ends any wait still
//!   in effect as `session-ended`.
//!
//! A tick that errors exits before [`settle`] runs, so it records nothing.
//! The record goes through the one path `koto wait set` uses
//! ([`crate::cli::wait::record`]): the replaced end, the record, then the
//! pointer and the flag when `KOTO_ANCHOR` names a harness session.

use crate::engine::types::{Event, EventPayload, WaitEnded};
use crate::session::context::ContextStore;
use crate::session::SessionBackend;
use crate::template::types::{CompiledTemplate, WaitItemSpec};
use crate::waits::validate::{self, CONTEXT_REF_PREFIX, MAX_LIST};
use koto_session_reader::engine::persistence::any_entry_index;
use koto_session_reader::waits::{self, WaitEndReason, WaitItem, WaitItemKind, WaitSource};

/// The sequence number of `state`'s latest entry in `events`, or 0 when the
/// log holds none.
fn entry_seq(events: &[Event], state: &str) -> u64 {
    any_entry_index(events, state)
        .map(|i| events[i].seq)
        .unwrap_or(0)
}

/// Whether `state`'s latest entry owes a record of the state's wait: always,
/// unless a wait the agent declared since the entry is still in effect.
pub fn pending_wait(events: &[Event], state: &str) -> bool {
    match waits::current_wait(events).filter(|c| c.in_effect()) {
        Some(current) => {
            !(current.record.source == WaitSource::Declared
                && current.seq > entry_seq(events, state))
        }
        None => true,
    }
}

/// The end owed before `payload` is appended to a log reading `events`, and
/// the harness session the ended wait was recorded in: when `payload`
/// changes the state, a wait in effect from a marked state ends
/// `transition`, and when it reaches a terminal state of `template`, any
/// wait in effect ends `session-ended`. `None` for every other payload.
/// Without a template (a rewind whose template couldn't be loaded) no state
/// counts as terminal.
pub fn leave_end(
    events: &[Event],
    payload: &EventPayload,
    template: Option<&CompiledTemplate>,
) -> Option<(WaitEnded, Option<String>)> {
    let to = match payload {
        EventPayload::Transitioned {
            from: Some(_), to, ..
        }
        | EventPayload::DirectedTransition { to, .. }
        | EventPayload::Rewound { to, .. } => to,
        _ => return None,
    };
    let current = waits::current_wait(events).filter(|c| c.in_effect())?;
    let terminal = template
        .and_then(|t| t.states.get(to))
        .is_some_and(|s| s.terminal);
    let reason = if terminal {
        WaitEndReason::SessionEnded
    } else if matches!(current.record.source, WaitSource::State(_)) {
        WaitEndReason::Transition
    } else {
        return None;
    };
    Some((
        WaitEnded {
            wait_id: current.record.wait_id.clone(),
            reason,
        },
        current.record.harness_session.clone(),
    ))
}

/// [`leave_end`], written: for a caller about to append a state change
/// itself (`koto next --to`, `koto rewind`). Reads the log first.
pub fn end_before_leaving(
    backend: &dyn SessionBackend,
    name: &str,
    payload: &EventPayload,
    template: Option<&CompiledTemplate>,
) -> anyhow::Result<()> {
    let (_, events) = backend.read_events(name)?;
    if let Some((end, harness)) = leave_end(&events, payload, template) {
        crate::cli::wait::end(backend, name, &end.wait_id, harness.as_deref(), end.reason)?;
    }
    Ok(())
}

/// Settle the session's wait where a tick stopped, in `state`: end any wait
/// in effect as `session-ended` at a terminal state, or record a marked
/// state's wait when its entry owes one. `since_seq` is the log's last
/// sequence number before the tick appended anything: a wait the tick ended
/// has its harness session's flag removed here, since the loop that ended it
/// can't touch the file system. `substitute` resolves `{{VAR}}` references
/// as the tick's directive does.
///
/// Once resolved, a `time` or `checks` item with no signal gets the wake
/// program's, by the rule `koto wait set` uses. One that gets none is
/// recorded as it is and reads `no-signal`: a template can't pick a signal
/// by the session that runs it, and refusing would hide what the state
/// waits for.
///
/// A target that can't be resolved (an unset context key, a value that
/// fails its item's check once substituted) records nothing and is reported
/// as a warning: the tick itself has already happened.
pub fn settle(
    backend: &crate::session::Backend,
    store: &dyn ContextStore,
    name: &str,
    template: &CompiledTemplate,
    state: &str,
    since_seq: u64,
    substitute: &dyn Fn(&str) -> String,
) -> anyhow::Result<()> {
    let Some(template_state) = template.states.get(state) else {
        return Ok(());
    };
    let (_, events) = backend.read_events(name)?;
    drop_ended_flags(&events, since_seq);
    let current = waits::current_wait(&events).filter(|c| c.in_effect());
    if template_state.terminal {
        if let Some(current) = current {
            crate::cli::wait::end(
                backend,
                name,
                &current.record.wait_id,
                current.record.harness_session.as_deref(),
                WaitEndReason::SessionEnded,
            )?;
        }
        return Ok(());
    }
    if template_state.wait.is_empty() || !pending_wait(&events, state) {
        return Ok(());
    }
    let mut items = match resolve_items(backend, store, name, &template_state.wait, substitute) {
        Ok(items) => items,
        Err(why) => {
            eprintln!("warning: state {state:?}'s wait was not recorded: {why}");
            return Ok(());
        }
    };
    if items.is_empty() {
        return Ok(());
    }
    // Before the comparison below, so a later tick finds the same items.
    let program = crate::cli::wait::wake_program_from_env(backend);
    validate::fill_signals(&mut items, program.as_deref());
    let source = WaitSource::State(state.to_string());
    if let Some(current) = current {
        if current.record.source == source
            && current.seq > entry_seq(&events, state)
            && current.record.items == items
        {
            return Ok(());
        }
    }
    crate::cli::wait::record(backend, name, &events, items, source, None)
}

/// Remove the flag of every wait a `wait_ended` past `since_seq` ended, for
/// the harness session the wait was recorded in.
fn drop_ended_flags(events: &[Event], since_seq: u64) {
    for event in events.iter().filter(|e| e.seq > since_seq) {
        let EventPayload::WaitEnded(end) = &event.payload else {
            continue;
        };
        let harness = events.iter().find_map(|e| match &e.payload {
            EventPayload::WaitRecorded(r) if r.wait_id == end.wait_id => r.harness_session.clone(),
            _ => None,
        });
        if let Some(id) = harness {
            crate::cli::wait::drop_flag(&id);
        }
    }
}

/// The items a marked state's wait stands for now: `{{VAR}}` substituted
/// and whole-string `context:<key>` targets read, `children: true` replaced
/// by the session's children (split into items of at most [`MAX_LIST`]
/// sessions; none drops the item), and the result checked as `koto wait
/// set` checks its items.
fn resolve_items(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    name: &str,
    specs: &[WaitItemSpec],
    substitute: &dyn Fn(&str) -> String,
) -> Result<Vec<WaitItem>, String> {
    let mut raw = Vec::new();
    for spec in specs {
        let mut obj = spec.target.clone();
        for (field, value) in obj.iter_mut() {
            resolve_value(value, field, store, name, substitute)?;
        }
        let mut signal = match &spec.signal {
            Some(signal) => Some(serde_json::to_value(signal).map_err(|e| e.to_string())?),
            None => None,
        };
        if let Some(serde_json::Value::Object(signal)) = &mut signal {
            for (field, value) in signal.iter_mut().filter(|(k, _)| k.as_str() != "kind") {
                resolve_value(value, field, store, name, substitute)?;
            }
        }
        let mut base = serde_json::Map::new();
        base.insert(
            "kind".to_string(),
            serde_json::to_value(spec.kind).map_err(|e| e.to_string())?,
        );
        if let Some(signal) = signal {
            base.insert("signal".to_string(), signal);
        }
        if spec.kind == WaitItemKind::Session && spec.children {
            let children = children_of(backend, name)?;
            for chunk in children.chunks(MAX_LIST) {
                let mut item = base.clone();
                item.insert("sessions".to_string(), serde_json::json!(chunk));
                raw.push(serde_json::Value::Object(item));
            }
            continue;
        }
        base.extend(obj);
        raw.push(serde_json::Value::Object(base));
    }
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    validate::check_items(&serde_json::Value::Array(raw))
}

/// Resolve one target value in place: substitute `{{VAR}}` in each string,
/// then read a string that is a whole `context:<key>` from the store.
fn resolve_value(
    value: &mut serde_json::Value,
    field: &str,
    store: &dyn ContextStore,
    name: &str,
    substitute: &dyn Fn(&str) -> String,
) -> Result<(), String> {
    match value {
        serde_json::Value::String(s) => {
            let substituted = substitute(s);
            *s = match substituted.strip_prefix(CONTEXT_REF_PREFIX) {
                Some(key) => {
                    let bytes = store.get(name, key).map_err(|_| {
                        format!("`{field}` reads context key '{key}', which is not set")
                    })?;
                    String::from_utf8_lossy(&bytes)
                        .trim_end_matches(['\n', '\r'])
                        .to_string()
                }
                None => substituted,
            };
            Ok(())
        }
        serde_json::Value::Array(values) => values
            .iter_mut()
            .try_for_each(|v| resolve_value(v, field, store, name, substitute)),
        _ => Ok(()),
    }
}

/// The sessions `name` dispatched: every session in the store whose parent
/// is `name`, sorted by name.
fn children_of(backend: &dyn SessionBackend, name: &str) -> Result<Vec<String>, String> {
    let mut children: Vec<String> = backend
        .list()
        .map_err(|e| format!("the session's children could not be listed: {e}"))?
        .into_iter()
        .filter(|info| info.parent_workflow.as_deref() == Some(name))
        .map(|info| info.id)
        .collect();
    children.sort();
    Ok(children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::WaitRecorded;
    use koto_session_reader::waits::ActivityHook;

    fn ev(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: format!("2026-01-01T00:00:{seq:02}Z"),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn into(from: Option<&str>, to: &str) -> EventPayload {
        EventPayload::Transitioned {
            from: from.map(str::to_string),
            to: to.to_string(),
            condition_type: "auto".to_string(),
            skip_if_matched: None,
            vars_matched: None,
            context_assignments: None,
        }
    }

    fn recorded(id: &str, source: WaitSource) -> EventPayload {
        EventPayload::WaitRecorded(WaitRecorded {
            wait_id: id.to_string(),
            source,
            items: vec![
                serde_json::from_value(serde_json::json!({"kind": "next-instruction"})).unwrap(),
            ],
            harness_session: None,
            activity_hook: ActivityHook::Unseen,
            ended_by: None,
        })
    }

    #[test]
    fn a_declaration_since_the_entry_survives_and_nothing_else_does() {
        let entered = vec![ev(1, into(None, "a")), ev(2, into(Some("a"), "b"))];
        assert!(pending_wait(&entered, "b"), "a fresh entry owes a record");

        let mut declared = entered.clone();
        declared.push(ev(3, recorded("w1", WaitSource::Declared)));
        assert!(!pending_wait(&declared, "b"), "the declaration stands");

        let mut state_wait = entered.clone();
        state_wait.push(ev(3, recorded("w1", WaitSource::State("b".into()))));
        assert!(pending_wait(&state_wait, "b"), "settle compares the items");

        // Declared before the latest entry: a rewind isn't activity, so it
        // can still be in effect, but it is not a declaration since entry.
        let rewound = vec![
            ev(1, into(None, "a")),
            ev(2, recorded("w1", WaitSource::Declared)),
            ev(
                3,
                EventPayload::Rewound {
                    from: "a".into(),
                    to: "a".into(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];
        assert!(pending_wait(&rewound, "a"));
    }

    #[test]
    fn leaving_ends_a_state_wait_and_a_terminal_ends_any_wait() {
        let template: CompiledTemplate = serde_json::from_value(serde_json::json!({
            "format_version": 1, "name": "t", "version": "1", "initial_state": "a",
            "states": {"a": {"directive": "a"}, "b": {"directive": "b"},
                       "done": {"directive": "d", "terminal": true}},
        }))
        .unwrap();
        let with = |source| vec![ev(1, into(None, "a")), ev(2, recorded("w1", source))];
        let state = with(WaitSource::State("a".into()));
        let declared = with(WaitSource::Declared);

        let (end, _) = leave_end(&state, &into(Some("a"), "b"), Some(&template)).unwrap();
        assert_eq!(end.reason, WaitEndReason::Transition);
        assert_eq!(end.wait_id, "w1");
        assert!(leave_end(&declared, &into(Some("a"), "b"), Some(&template)).is_none());
        let (end, _) = leave_end(&declared, &into(Some("a"), "done"), Some(&template)).unwrap();
        assert_eq!(end.reason, WaitEndReason::SessionEnded);
        // Without the template nothing counts as terminal.
        assert!(leave_end(&declared, &into(Some("a"), "done"), None).is_none());
        // Anything but a state change owes nothing.
        let evidence = EventPayload::ContextCleared {
            state: "a".into(),
            keys: vec![],
            entry_seq: 1,
        };
        assert!(leave_end(&state, &evidence, Some(&template)).is_none());
    }
}
