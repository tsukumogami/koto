//! What a session's log says about a piece of itself that is missing.
//!
//! A command that finds an unfinished last line cuts it off and leaves a
//! `log_tail_cut` event in its place
//! ([`crate::engine::persistence::TailCut`]). That mark stands until a `koto
//! next` on the session has shown it, which a `log_tail_seen` event records.
//! Until then the session keeps its path and its place in the store: a write
//! somebody counted on may be the piece that is gone.

use std::collections::BTreeSet;
use std::path::Path;

use crate::engine::persistence::{self, LogBreak};
use crate::engine::types::{now_iso8601, Event, EventPayload};
use crate::session::SessionBackend;

/// A `log_tail_cut` event no `koto next` has shown yet, as an answer's
/// `tail_cut` prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct LostPiece {
    /// The seq of the mark itself, which the `log_tail_seen` event names.
    #[serde(skip)]
    pub seq: u64,
    pub bytes: u64,
    /// The seq of the last event before the piece.
    pub after_seq: u64,
}

/// The marks in `events` that no `koto next` has shown, oldest first.
///
/// A superseded or replaced session has none: its successor carries the
/// events, marks included, and no `koto next` on it will run again.
pub(crate) fn unseen(events: &[Event]) -> Vec<LostPiece> {
    if persistence::superseded_by(events).is_some() {
        return Vec::new();
    }
    let seen: BTreeSet<u64> = events
        .iter()
        .filter_map(|e| match e.payload {
            EventPayload::LogTailSeen { cut_seq } => Some(cut_seq),
            _ => None,
        })
        .collect();
    events
        .iter()
        .filter_map(|e| match e.payload {
            EventPayload::LogTailCut { bytes, after_seq } if !seen.contains(&e.seq) => {
                Some(LostPiece {
                    seq: e.seq,
                    bytes,
                    after_seq,
                })
            }
            _ => None,
        })
        .collect()
}

/// Whether the log at `path`, whose events and stop a read gave, is missing a
/// piece nobody was shown: an unseen mark, or an unfinished last line no
/// command has cut yet. A log that can't be read again to look at its end
/// counts as missing one.
pub(crate) fn missing(events: &[Event], stop: Option<LogBreak>, path: &Path) -> bool {
    !unseen(events).is_empty()
        || (stop == Some(LogBreak::TruncatedTail)
            && persistence::superseded_by(events).is_none()
            && persistence::has_unfinished_line(path).unwrap_or(true))
}

/// [`missing`] for the log at `path`. One that can't be read counts as
/// missing a piece, and one that isn't there as missing none.
pub(crate) fn missing_in(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match persistence::read_events_prefix(path) {
        Ok(prefix) => missing(&prefix.events, prefix.stop, path),
        Err(_) => true,
    }
}

/// Say each of `lost` on stderr, for session `name`, but for the one this
/// command cut itself (`own`, by its `after_seq`), which the cut has said.
pub(crate) fn warn(name: &str, lost: &[LostPiece], own: Option<u64>) {
    for piece in lost {
        if own == Some(piece.after_seq) {
            continue;
        }
        eprintln!(
            "warning: the log of session '{name}' is missing a piece: {} bytes after the event \
             with seq {} were an unfinished line and were cut off; check whether the last \
             command before that did its work",
            piece.bytes, piece.after_seq
        );
    }
}

/// Put `lost` into an answer: `tail_cut`, the newest one, and `tail_cuts`,
/// all of them, when there are several.
pub(crate) fn attach(answer: &mut serde_json::Map<String, serde_json::Value>, lost: &[LostPiece]) {
    if let Some(newest) = lost.last() {
        answer.insert("tail_cut".to_string(), serde_json::json!(newest));
    }
    if lost.len() > 1 {
        answer.insert("tail_cuts".to_string(), serde_json::json!(lost));
    }
}

/// Record that the answer about to be printed shows `lost`, one
/// `log_tail_seen` event for each. An event that can't be written leaves its
/// mark standing, and the next `koto next` shows it again.
pub(crate) fn record_seen(backend: &dyn SessionBackend, name: &str, lost: &[LostPiece]) {
    for piece in lost {
        let payload = EventPayload::LogTailSeen { cut_seq: piece.seq };
        if let Err(e) = backend.append_event(name, &payload, &now_iso8601()) {
            eprintln!("warning: failed to append LogTailSeen event: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, kind: &str, payload: serde_json::Value) -> Event {
        serde_json::from_value(serde_json::json!({
            "seq": seq,
            "timestamp": "2026-12-27T00:00:00Z",
            "type": kind,
            "payload": payload,
        }))
        .unwrap()
    }

    fn cut(seq: u64) -> Event {
        event(
            seq,
            "log_tail_cut",
            serde_json::json!({"bytes": 7, "after_seq": seq - 1}),
        )
    }

    fn seen(seq: u64, cut_seq: u64) -> Event {
        event(
            seq,
            "log_tail_seen",
            serde_json::json!({"cut_seq": cut_seq}),
        )
    }

    fn seqs(events: &[Event]) -> Vec<u64> {
        unseen(events).iter().map(|p| p.seq).collect()
    }

    /// A mark is lifted by the event that names it, and by no other.
    #[test]
    fn only_the_event_that_names_a_mark_lifts_it() {
        assert_eq!(seqs(&[cut(2)]), [2]);
        assert_eq!(seqs(&[cut(2), seen(3, 2)]), [0u64; 0]);
        assert_eq!(seqs(&[cut(2), cut(3), seen(4, 2)]), [3]);
        assert_eq!(seqs(&[cut(2), seen(3, 1)]), [2]);
    }
}
