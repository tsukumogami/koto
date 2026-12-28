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
use std::sync::Mutex;

use crate::engine::persistence::{self, LogBreak};
use crate::engine::types::{now_iso8601, Event, EventPayload};
use crate::session::{state_file_name, SessionBackend};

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
/// A superseded or replaced session has none, since no `koto next` on it will
/// run again. After a plain `koto session replace` the successor carries the
/// events, marks included. A successor that starts afresh (`koto init
/// --supersede`, `koto session replace --restart`) carries none of them, and
/// the command that opened it shows the marks itself ([`unseen_in_any`]).
pub(crate) fn unseen(events: &[Event]) -> Vec<LostPiece> {
    if persistence::superseded_by(events).is_some() {
        return Vec::new();
    }
    unseen_in_any(events)
}

/// [`unseen`], for the command that opens a successor starting afresh: the
/// marks `events` hold are its to show, whether or not the seal that names
/// the successor is in them already.
pub(crate) fn unseen_in_any(events: &[Event]) -> Vec<LostPiece> {
    let seen: BTreeSet<u64> = events
        .iter()
        .filter_map(|e| match e.payload {
            EventPayload::LogTailSeen { cut_seq } => Some(cut_seq),
            _ => None,
        })
        .collect();
    events
        .iter()
        .filter_map(mark)
        .filter(|piece| !seen.contains(&piece.seq))
        .collect()
}

/// [`unseen_in_any`] of the bucket's copy of a log, and the marks only this
/// host's copy at `here` holds: ordered by their seq, the bucket's first
/// where two share one. The seal of a supersede goes into
/// the bucket's whole copy, and an unfinished line is cut off this host's log
/// alone, so its mark is in no other place. A mark the bucket holds too counts
/// as the bucket has it, shown or not. This host's copy adds nothing when it
/// can't be read, or belongs to another session of the name than `session_id`.
pub(crate) fn unseen_beside(
    bucket: &[Event],
    here: &Path,
    session_id: Option<&str>,
) -> Vec<LostPiece> {
    let mut lost = unseen_in_any(bucket);
    let read = std::fs::read(here)
        .ok()
        .and_then(|log| persistence::parse_state_log(&log).ok());
    let Some((header, events)) = read else {
        return lost;
    };
    if session_id.is_some_and(|id| !header.session_id.is_empty() && header.session_id != id) {
        return lost;
    }
    let known: Vec<LostPiece> = bucket.iter().filter_map(mark).collect();
    lost.extend(
        unseen_in_any(&events)
            .into_iter()
            .filter(|piece| !known.contains(piece)),
    );
    lost.sort_by_key(|piece| piece.seq);
    lost
}

/// The piece `event` marks, when it is a `log_tail_cut`.
fn mark(event: &Event) -> Option<LostPiece> {
    match event.payload {
        EventPayload::LogTailCut { bytes, after_seq } => Some(LostPiece {
            seq: event.seq,
            bytes,
            after_seq,
        }),
        _ => None,
    }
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

/// Whether session `name` stays when a rule would remove it, because its log
/// is [`missing`] a piece. An anchor and its close session don't: `koto next`
/// ticks neither, so nothing could ever lift their marks. Nor does a session
/// that was imported elsewhere, whose moved copy goes on.
pub(crate) fn keeps(backend: &dyn SessionBackend, name: &str) -> bool {
    let path = backend.session_dir(name).join(state_file_name(name));
    missing_in(&path)
        && !persistence::read_header(&path).is_ok_and(|h| h.session_kind().is_koto_owned())
        && !backend.is_migrated_source(name)
}

/// What a report says about session `name`, which [`keeps`] keeps.
pub(crate) fn kept_text(name: &str) -> String {
    let name = crate::session::hierarchy::sanitize(name);
    format!("kept: its log is missing a piece; koto next {name} shows where")
}

/// What the log at `path` is missing, a line for each piece, for the warning
/// of a removal somebody asked for by name ([`warn_removed`]). Read before
/// the removal, since nothing says it afterwards.
pub(crate) fn describe_in(path: &Path) -> Vec<String> {
    let Ok(prefix) = persistence::read_events_prefix(path) else {
        return Vec::new();
    };
    let mut said: Vec<String> = unseen(&prefix.events)
        .iter()
        .map(|piece| {
            format!(
                "{} bytes after the event with seq {} were an unfinished line and were cut off",
                piece.bytes, piece.after_seq
            )
        })
        .collect();
    if persistence::superseded_by(&prefix.events).is_none() {
        if let Ok(Some(line)) = persistence::unfinished_line(path) {
            said.push(format!(
                "its last {} bytes, after the event with seq {}, were an unfinished line",
                line.bytes, line.after_seq
            ));
        }
    }
    said
}

/// Say on stderr what the log of session `name`, just removed, was missing.
pub(crate) fn warn_removed(name: &str, missing: &[String]) {
    for piece in missing {
        eprintln!(
            "warning: the log of session '{name}', now removed, was missing a piece: {piece}; \
             check whether the last command before that did its work"
        );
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

/// The pieces this process has recorded as seen ([`record_seen`]).
static RECORDED: Mutex<Vec<LostPiece>> = Mutex::new(Vec::new());

/// The piece the `koto next` this process runs cut off itself.
static OWN_CUT: Mutex<Option<LostPiece>> = Mutex::new(None);

/// Note that this `koto next` cut `piece` off itself. When a push then stops it
/// before its answer, what is printed instead names the cut, and says that it
/// was made. The mark stays for the next `koto next`, whose answer shows it.
pub(crate) fn note_own_cut(piece: Option<LostPiece>) {
    *OWN_CUT.lock().unwrap_or_else(|e| e.into_inner()) = piece;
}

/// The piece [`note_own_cut`] noted.
pub(crate) fn own_cut() -> Option<LostPiece> {
    *OWN_CUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Record that the answer about to be printed shows `lost`, one
/// `log_tail_seen` event for each. An event that can't be written leaves its
/// mark standing, and the next `koto next` shows it again.
///
/// The event goes in before the answer is out, on purpose: it is one of the
/// tick's own writes, which an answer comes after. So something else can
/// still be printed in the answer's place, when the push of those writes
/// fails or is refused, and that names the pieces too ([`attach_recorded`]).
/// A tick that ends in between without printing anything, one that is killed
/// say, has lifted the mark with no answer; its warning on stderr ([`warn`])
/// came before the event.
pub(crate) fn record_seen(backend: &dyn SessionBackend, name: &str, lost: &[LostPiece]) {
    RECORDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend_from_slice(lost);
    for piece in lost {
        let payload = EventPayload::LogTailSeen { cut_seq: piece.seq };
        if let Err(e) = backend.append_event(name, &payload, &now_iso8601()) {
            eprintln!("warning: failed to append LogTailSeen event: {e}");
        }
    }
}

/// [`attach`] what this process has recorded as seen to `printed`, an object
/// that goes out in place of the answer that showed it, or the piece it cut off
/// itself when it stopped before that. With neither it adds nothing.
pub(crate) fn attach_recorded(printed: &mut serde_json::Value) {
    if let Some(fields) = printed.as_object_mut() {
        let recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        match own_cut() {
            Some(own) if recorded.is_empty() => attach(fields, &[own]),
            _ => attach(fields, &recorded),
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

    /// Marks are compared whole, and another session's log adds none.
    #[test]
    fn a_mark_only_here_comes_after_the_buckets() {
        let tmp = tempfile::tempdir().unwrap();
        let here = tmp.path().join("log");
        let header = serde_json::json!({
            "schema_version": 1,
            "workflow": "s",
            "template_hash": "abc",
            "created_at": "2026-12-27T00:00:00.000Z",
            "session_id": "a",
        });
        let other = r#"{"seq":1,"timestamp":"2026-12-27T00:00:00Z","type":"log_tail_cut","payload":{"bytes":9,"after_seq":0}}"#;
        std::fs::write(&here, format!("{header}\n{other}\n")).unwrap();
        let bytes = |id| -> Vec<u64> {
            let lost = unseen_beside(&[cut(1)], &here, Some(id));
            lost.iter().map(|p| p.bytes).collect()
        };
        assert_eq!(bytes("a"), [7, 9]);
        assert_eq!(bytes("b"), [7]);
    }

    /// An unfinished line keeps a workflow's session, but no anchor and no
    /// close session, which `koto next` never ticks.
    #[test]
    fn only_a_session_next_can_tick_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());
        for (name, kind, kept) in [
            ("run", None, true),
            ("anchor-1", Some("anchor"), false),
            ("anchor-1-close", Some("anchor-close"), false),
        ] {
            let mut header = serde_json::json!({
                "schema_version": 1,
                "workflow": name,
                "template_hash": "abc",
                "created_at": "2026-12-27T00:00:00.000Z",
            });
            if let Some(kind) = kind {
                header["kind"] = kind.into();
            }
            let path = tmp.path().join(name).join(state_file_name(name));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("{header}\n{{\"seq\":1,\"ti")).unwrap();
            assert!(missing_in(&path), "{name}");
            assert_eq!(keeps(&backend, name), kept, "{name}");
        }
    }
}
