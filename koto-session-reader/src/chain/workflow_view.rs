//! One workflow's place, from its log and its template alone: the
//! transitions it made, the state it is in, and how far along it is.
//!
//! Pure functions over a parsed log and a [`PathTemplate`], so every shape
//! is tested without a store. [`super::session_workflows`] calls them once
//! per workflow it lists.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use crate::engine::types::{Event, EventPayload};
use crate::template::types::PathTemplate;

/// How a workflow moved into a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MoveKind {
    /// A `transitioned` event: the initial entry, an evidence or gate
    /// transition, or a `skip_if` skip.
    Ordinary,
    /// A `directed_transition` event (`koto next --to`).
    Directed,
    /// A `rewound` event (`koto rewind`).
    Rewind,
}

/// One state change, as the workflow's log records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Transition {
    /// The state left; null for the initial entry.
    pub from: Option<String>,
    /// The state entered.
    pub to: String,
    /// The title the workflow's template gives `to`; null when it gives
    /// none, has no such state or can't be read. [`transitions`] sees only
    /// the log and leaves it null.
    pub state_title: Option<String>,
    /// The event's `timestamp`, byte for byte as the log holds it.
    pub at: String,
    pub kind: MoveKind,
}

/// Which kind of position a workflow has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PositionState {
    /// The template is a fixed path and the current state is on it: `n` of
    /// `m`.
    WithTotal,
    /// No total: `n` is the route depth and `m` is null.
    WithoutTotal,
    /// Not known: the log or the template couldn't be read, or the workflow
    /// is gone. `n` and `m` are null.
    Unknown,
}

/// How far along a workflow is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Position {
    pub state: PositionState,
    pub n: Option<u32>,
    pub m: Option<u32>,
}

impl Position {
    /// The position of a workflow whose log or template couldn't be read.
    pub const UNKNOWN: Position = Position {
        state: PositionState::Unknown,
        n: None,
        m: None,
    };
}

/// The `transitioned`, `directed_transition` and `rewound` events of a log,
/// in log order. Every other event (evidence, gates, context writes,
/// decisions) changes no state and is left out.
pub fn transitions(events: &[Event]) -> Vec<Transition> {
    events
        .iter()
        .filter_map(|event| {
            let (from, to, kind) = match &event.payload {
                EventPayload::Transitioned { from, to, .. } => {
                    (from.clone(), to.clone(), MoveKind::Ordinary)
                }
                EventPayload::DirectedTransition { from, to, .. } => {
                    (Some(from.clone()), to.clone(), MoveKind::Directed)
                }
                EventPayload::Rewound { from, to, .. } => {
                    (Some(from.clone()), to.clone(), MoveKind::Rewind)
                }
                _ => return None,
            };
            Some(Transition {
                from,
                to,
                state_title: None,
                at: event.timestamp.clone(),
                kind,
            })
        })
        .collect()
}

/// The state a workflow is in: the last state change's target, as
/// `derive_state_from_log` reads it. `None` before the first one.
pub fn current_state(transitions: &[Transition]) -> Option<&str> {
    transitions.last().map(|t| t.to.as_str())
}

/// The walk from `initial_state` to the single success terminal, both ends
/// included, when the template is a fixed path; `None` otherwise.
///
/// A state's forward targets are its distinct transition targets, minus
/// itself, minus terminal states marked `failure`. The template is a fixed
/// path when every non-terminal state has exactly one forward target,
/// exactly one state is terminal and not `failure`, and from every
/// non-terminal state the forward targets reach that terminal without a
/// state repeating. The last rule covers the whole template, not just the
/// walk: a loop off the walk that only a directed jump reaches still means
/// no total. A failure exit whose terminal isn't marked `failure` reads as
/// a second success terminal, so it gets no total either.
///
/// Linear in the states: each state has one forward target once the first
/// rule holds, and each is followed at most once before it is known to
/// reach the terminal.
pub fn fixed_path(template: &PathTemplate) -> Option<Vec<String>> {
    let states = &template.states;
    let failure_terminal = |name: &str| states.get(name).is_some_and(|s| s.terminal && s.failure);

    let mut success = states
        .iter()
        .filter(|(_, s)| s.terminal && !s.failure)
        .map(|(name, _)| name.as_str());
    let terminal = success.next()?;
    if success.next().is_some() {
        return None;
    }

    let mut next: BTreeMap<&str, &str> = BTreeMap::new();
    for (name, state) in states {
        if state.terminal {
            continue;
        }
        let mut forward = state
            .targets
            .iter()
            .map(String::as_str)
            .filter(|target| *target != name.as_str() && !failure_terminal(target));
        let first = forward.next()?;
        if forward.any(|target| target != first) || !states.contains_key(first) {
            return None;
        }
        next.insert(name.as_str(), first);
    }

    let mut reaches: BTreeSet<&str> = BTreeSet::from([terminal]);
    for &start in next.keys() {
        let mut walked = Vec::new();
        let mut on_walk = BTreeSet::new();
        let mut at = start;
        while !reaches.contains(at) {
            if !on_walk.insert(at) {
                return None;
            }
            walked.push(at);
            at = *next.get(at)?;
        }
        reaches.extend(walked);
    }

    let initial = template.initial_state.as_str();
    if !states.contains_key(initial) {
        return None;
    }
    let mut walk = vec![initial.to_string()];
    let mut at = initial;
    while at != terminal {
        at = *next.get(at)?;
        walk.push(at.to_string());
    }
    Some(walk)
}

/// How many states a workflow's route holds, replaying its state changes:
/// the initial entry starts the route; a move to a different state appends
/// it; a move to the state it is in does nothing; a rewind to X cuts the
/// route back to just after X's last place on it, or appends X when it
/// isn't there. `None` before the first state change.
///
/// On a fixed path walked in order this equals the walk position, and a
/// rewind moves both back. Each state's places on the route are kept as a
/// stack, so the replay is linear in the transitions.
pub fn route_depth(transitions: &[Transition]) -> Option<u32> {
    let mut route: Vec<&str> = Vec::new();
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for t in transitions {
        let to = t.to.as_str();
        if t.kind == MoveKind::Rewind {
            if let Some(&place) = places.get(to).and_then(|p| p.last()) {
                while route.len() > place + 1 {
                    if let Some(left) = route.pop() {
                        if let Some(p) = places.get_mut(left) {
                            p.pop();
                        }
                    }
                }
                continue;
            }
        } else if route.last() == Some(&to) {
            continue;
        }
        places.entry(to).or_default().push(route.len());
        route.push(to);
    }
    if route.is_empty() {
        None
    } else {
        u32::try_from(route.len()).ok()
    }
}

/// A workflow's position. With no template, or before its first state
/// change, it is [`Position::UNKNOWN`]. On a fixed path with the current
/// state on the walk, it is that state's place on the walk (`initial_state`
/// is 1) of the walk's length. Otherwise it has no total and counts the
/// route depth.
pub fn position(template: Option<&PathTemplate>, transitions: &[Transition]) -> Position {
    let (Some(template), Some(current)) = (template, current_state(transitions)) else {
        return Position::UNKNOWN;
    };
    if let Some(walk) = fixed_path(template) {
        if let Some(place) = walk.iter().position(|s| s.as_str() == current) {
            if let (Ok(n), Ok(m)) = (u32::try_from(place + 1), u32::try_from(walk.len())) {
                return Position {
                    state: PositionState::WithTotal,
                    n: Some(n),
                    m: Some(m),
                };
            }
        }
    }
    match route_depth(transitions) {
        Some(n) => Position {
            state: PositionState::WithoutTotal,
            n: Some(n),
            m: None,
        },
        None => Position::UNKNOWN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64, kind: &str, payload: serde_json::Value) -> Event {
        serde_json::from_value(json!({
            "seq": seq,
            "timestamp": format!("2026-12-01T10:{:02}:00.{:03}Z", seq % 60, seq),
            "type": kind,
            "payload": payload,
        }))
        .unwrap()
    }

    /// A log from moves written as pairs, `"init a next b to d rewind c"`:
    /// `init` and `next` log a `transitioned` event, `to` a
    /// `directed_transition` and `rewind` a `rewound`. An evidence event
    /// follows each, so the projection has something to skip.
    fn log(moves: &str) -> Vec<Event> {
        let mut events = vec![event(
            1,
            "workflow_initialized",
            json!({"template_path": "/t.json", "variables": {}}),
        )];
        let words: Vec<&str> = moves.split_whitespace().collect();
        let mut from: Option<String> = None;
        for pair in words.chunks(2) {
            let (kind, to) = (pair[0], pair[1]);
            let seq = events.len() as u64 + 1;
            let e = match kind {
                "init" | "next" => event(
                    seq,
                    "transitioned",
                    json!({"from": from, "to": to, "condition_type": "auto"}),
                ),
                "to" => event(
                    seq,
                    "directed_transition",
                    json!({"from": from.clone().unwrap(), "to": to}),
                ),
                "rewind" => event(
                    seq,
                    "rewound",
                    json!({"from": from.clone().unwrap(), "to": to}),
                ),
                other => panic!("unknown move {other}"),
            };
            events.push(e);
            let seq = events.len() as u64 + 1;
            events.push(event(
                seq,
                "evidence_submitted",
                json!({"state": to, "fields": {"status": "done"}}),
            ));
            from = Some(to.to_string());
        }
        events
    }

    /// One template state: its name, `terminal`, `failure`, and its
    /// transitions' targets separated by spaces.
    type Row = (&'static str, bool, bool, &'static str);

    /// A template from rows; the first row is the initial state.
    fn template(rows: &[Row]) -> PathTemplate {
        let states: serde_json::Map<String, serde_json::Value> = rows
            .iter()
            .map(|(name, terminal, failure, targets)| {
                let transitions: Vec<_> = targets
                    .split_whitespace()
                    .map(|t| json!({"target": t}))
                    .collect();
                (
                    name.to_string(),
                    json!({
                        "directive": "x",
                        "terminal": terminal,
                        "failure": failure,
                        "transitions": transitions,
                        "gates": {},
                    }),
                )
            })
            .collect();
        let bytes = serde_json::to_vec(&json!({
            "format_version": 1,
            "name": "t",
            "version": "1",
            "initial_state": rows[0].0,
            "states": states,
        }))
        .unwrap();
        PathTemplate::parse(&bytes).unwrap()
    }

    /// Five states in one chain to a single success terminal.
    fn chain() -> Vec<Row> {
        vec![
            ("a", false, false, "b"),
            ("b", false, false, "c"),
            ("c", false, false, "d"),
            ("d", false, false, "e"),
            ("e", true, false, ""),
        ]
    }

    fn with_total(n: u32, m: u32) -> Position {
        Position {
            state: PositionState::WithTotal,
            n: Some(n),
            m: Some(m),
        }
    }

    fn without_total(n: u32) -> Position {
        Position {
            state: PositionState::WithoutTotal,
            n: Some(n),
            m: None,
        }
    }

    fn at(t: &PathTemplate, moves: &str) -> Position {
        position(Some(t), &transitions(&log(moves)))
    }

    #[test]
    fn transitions_keep_only_state_changes_in_log_order() {
        let events = log("init a next b next c");
        let got = transitions(&events);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].from, None);
        assert_eq!(got[0].to, "a");
        assert_eq!(got[1].from.as_deref(), Some("a"));
        assert_eq!(got[2].to, "c");
        assert!(got.iter().all(|t| t.kind == MoveKind::Ordinary));
        // Each `at` is the event's timestamp string as written.
        assert_eq!(got[0].at, events[1].timestamp);
        assert_eq!(got[2].at, events[5].timestamp);
        assert_eq!(current_state(&got), Some("c"));
    }

    #[test]
    fn transitions_name_each_kind_of_move() {
        let events = log("init a next b to d rewind c");
        let kinds: Vec<_> = transitions(&events).iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                MoveKind::Ordinary,
                MoveKind::Ordinary,
                MoveKind::Directed,
                MoveKind::Rewind
            ]
        );
    }

    #[test]
    fn transitions_serialize_with_snake_case_kinds() {
        let got = transitions(&log("init a to b rewind a"));
        let value = serde_json::to_value(&got).unwrap();
        assert_eq!(value[0]["from"], serde_json::Value::Null);
        assert_eq!(value[0]["kind"], "ordinary");
        assert_eq!(value[1]["kind"], "directed");
        assert_eq!(value[2]["kind"], "rewind");
    }

    #[test]
    fn a_log_with_no_state_change_has_no_state_and_no_position() {
        let events = log("");
        assert!(transitions(&events).is_empty());
        assert_eq!(current_state(&[]), None);
        assert_eq!(position(Some(&template(&chain())), &[]), Position::UNKNOWN);
    }

    #[test]
    fn a_five_state_chain_reads_n_of_5() {
        let t = template(&chain());
        assert_eq!(
            fixed_path(&t),
            Some(
                vec!["a", "b", "c", "d", "e"]
                    .into_iter()
                    .map(String::from)
                    .collect()
            )
        );
        assert_eq!(at(&t, "init a"), with_total(1, 5));
        assert_eq!(at(&t, "init a next b next c"), with_total(3, 5));
        assert_eq!(
            at(&t, "init a next b next c next d next e"),
            with_total(5, 5)
        );
        assert_eq!(at(&t, "init a next b next c rewind b"), with_total(2, 5));
    }

    #[test]
    fn the_initial_state_need_not_sort_first() {
        let t = template(&[
            ("start", false, false, "mid"),
            ("mid", false, false, "end"),
            ("end", true, false, ""),
        ]);
        assert_eq!(at(&t, "init start next mid"), with_total(2, 3));
    }

    #[test]
    fn self_loops_failure_exits_and_repeated_edges_keep_the_total() {
        let mut rows = chain();
        rows[1] = ("b", false, false, "b c c fail");
        rows[2] = ("c", false, false, "c d fail d");
        rows.push(("fail", true, true, ""));
        let t = template(&rows);
        assert_eq!(fixed_path(&t).map(|w| w.len()), Some(5));
        // A pass round a self-loop leaves the position where it was.
        assert_eq!(at(&t, "init a next b next b next c"), with_total(3, 5));
    }

    #[test]
    fn a_failure_terminal_is_off_the_walk() {
        let mut rows = chain();
        rows[1] = ("b", false, false, "c fail");
        rows.push(("fail", true, true, ""));
        let t = template(&rows);
        assert_eq!(at(&t, "init a next b next fail"), without_total(3));
    }

    #[test]
    fn a_directed_jump_off_the_chain_has_no_total() {
        let mut rows = chain();
        // `side` reaches the terminal, so the template is still a fixed
        // path, but nothing on the walk leads to it.
        rows.push(("side", false, false, "e"));
        let t = template(&rows);
        assert_eq!(fixed_path(&t).map(|w| w.len()), Some(5));
        assert_eq!(at(&t, "init a next b to side"), without_total(3));
    }

    #[test]
    fn two_forward_targets_mean_no_total_and_route_depth() {
        let t = template(&[
            ("a", false, false, "b c"),
            ("b", false, false, "d"),
            ("c", false, false, "d"),
            ("d", true, false, ""),
        ]);
        assert_eq!(fixed_path(&t), None);
        assert_eq!(at(&t, "init a"), without_total(1));
        assert_eq!(at(&t, "init a next b"), without_total(2));
        assert_eq!(at(&t, "init a next c next d"), without_total(3));
    }

    #[test]
    fn a_loop_between_two_distinct_states_has_no_total() {
        let t = template(&[
            ("a", false, false, "b"),
            ("b", false, false, "c"),
            ("c", false, false, "b"),
            ("d", true, false, ""),
        ]);
        assert_eq!(fixed_path(&t), None);
        assert_eq!(at(&t, "init a next b").m, None);
    }

    #[test]
    fn a_loop_off_the_walk_still_means_no_total() {
        let mut rows = chain();
        rows.push(("x", false, false, "y"));
        rows.push(("y", false, false, "x"));
        let t = template(&rows);
        assert_eq!(fixed_path(&t), None);
        assert_eq!(at(&t, "init a"), without_total(1));
    }

    #[test]
    fn two_success_terminals_have_no_total() {
        let mut rows = chain();
        rows[3] = ("d", false, false, "e abandoned");
        rows.push(("abandoned", true, false, ""));
        let t = template(&rows);
        assert_eq!(fixed_path(&t), None);
        for moves in ["init a", "init a next b next c"] {
            assert_eq!(at(&t, moves).m, None);
            assert_eq!(at(&t, moves).state, PositionState::WithoutTotal);
        }
    }

    #[test]
    fn an_unmarked_failure_exit_reads_as_a_second_success_terminal() {
        let mut rows = chain();
        rows[1] = ("b", false, false, "c fail");
        rows.push(("fail", true, false, ""));
        let t = template(&rows);
        assert_eq!(fixed_path(&t), None);
        assert_eq!(at(&t, "init a next b"), without_total(2));
    }

    #[test]
    fn no_success_terminal_has_no_total() {
        let t = template(&[
            ("a", false, false, "b"),
            ("b", false, false, "fail"),
            ("fail", true, true, ""),
        ]);
        assert_eq!(fixed_path(&t), None);
        assert_eq!(at(&t, "init a"), without_total(1));
    }

    #[test]
    fn a_state_with_no_forward_target_has_no_total() {
        let t = template(&[
            ("a", false, false, "b"),
            ("b", false, false, "b"),
            ("c", true, false, ""),
        ]);
        assert_eq!(fixed_path(&t), None);
    }

    #[test]
    fn a_target_the_template_does_not_declare_has_no_total() {
        let t = template(&[("a", false, false, "nowhere"), ("b", true, false, "")]);
        assert_eq!(fixed_path(&t), None);
    }

    #[test]
    fn no_template_means_an_unknown_position() {
        let moves = transitions(&log("init a"));
        assert_eq!(position(None, &moves), Position::UNKNOWN);
    }

    #[test]
    fn route_depth_replays_moves_rewinds_and_jumps() {
        let depth = |moves: &str| route_depth(&transitions(&log(moves)));
        assert_eq!(depth(""), None);
        assert_eq!(depth("init a"), Some(1));
        // A move to the state it is in adds nothing.
        assert_eq!(depth("init a next a next b"), Some(2));
        // A rewind cuts back to just after the target's last place.
        assert_eq!(depth("init a next b next c rewind a"), Some(1));
        // Round a loop the route grows, and a rewind goes back to the
        // target's latest place.
        assert_eq!(
            depth("init a next b next c next b next c rewind b"),
            Some(4)
        );
        // A rewind to a state not on the route appends it.
        assert_eq!(depth("init a next b rewind z"), Some(3));
        // A directed jump appends like any other move.
        assert_eq!(depth("init a to d"), Some(2));
    }

    #[test]
    fn position_serializes_every_field() {
        let value = serde_json::to_value(with_total(3, 5)).unwrap();
        assert_eq!(value, json!({"state": "with_total", "n": 3, "m": 5}));
        let value = serde_json::to_value(Position::UNKNOWN).unwrap();
        assert_eq!(value, json!({"state": "unknown", "n": null, "m": null}));
        let value = serde_json::to_value(without_total(2)).unwrap();
        assert_eq!(value, json!({"state": "without_total", "n": 2, "m": null}));
    }
}
