//! The visit-close fold: a visit's `context_read` events, summed into
//! `context_reads` records when the visit ends.
//!
//! koto logs one `context_read` event per read of a context key. The journal
//! never gets one line per read: when a commit closes a visit (see
//! [`closes_visit`]), [`fold`] reads that visit's `context_read` events
//! out of the log bytes the commit already read under its lock and writes
//! one record per distinct (key, reader, access) tuple, in first-read
//! order. Nothing is kept between processes, because the session's log
//! already holds the event that opened the visit and every read koto made
//! itself (a gate's, a result map's), and the read spool beside it
//! (`crate::session::read_spool`) holds the `koto context get` and `exists`
//! reads made on this host by the session's own scripts or with no other
//! agent session's anchor, under either backend. The log holds a few of its
//! scripts' reads too (all of them, when a koto before koto#1240 wrote it);
//! each read is in one of the two places, so folding both counts it once.
//!
//! The commit that ends a visit also takes the spool's lines out, once their
//! records are written ([`take_visit`]). A line older than the visit is a
//! read no visit's end here journaled: another host ended its visit, or the
//! journal couldn't be written then. It goes into records of its own, marked
//! late. A crash between the two steps leaves journaled lines behind, so a
//! late count can hold reads that were already counted.
//!
//! A visit writes at most [`MAX_TUPLES`] records and one for the overflow,
//! however long it is, and its end at most as many again for late reads. Of
//! the log only the lines whose type word is `context_read` are parsed.
//!
//! A read from another agent session is logged in the reader's anchor, not
//! in the session it read, with a `session` field naming that session
//! (DESIGN-session-retention.md, Decision 5). The read session's fold never
//! sees it, since neither that session's log nor its spool holds it, and the
//! anchor's fold skips it. [`anchor_read`] journals it instead, when the anchor
//! commits it: one `context_reads` record attributed to the session the
//! `session` field names, so the read shows up against that session.

use std::borrow::Cow;
use std::path::Path;

use serde::Deserialize;

use super::{name_or_digest, Record, Relay};
use crate::engine::persistence::opens_visit;
use crate::engine::types::{Event, EventPayload};
use crate::session::read_spool::{Read, ReadSum, Taken, Timed, DEFAULT_ACCESS};
use crate::session::SessionBackend;

/// The most tuples one visit writes a record of their own for. Reads of
/// any further tuple are summed into one overflow record, so a visit writes
/// at most `MAX_TUPLES + 1` lines.
pub(super) const MAX_TUPLES: usize = 50;

/// The event types whose line the fold reads by name.
const CONTEXT_READ: &str = "context_read";
const SESSION_IMPORTED: &str = "session_imported";
const REQUEST_STORE_RESULT: &str = "request_store.result";
const WORKFLOW_CANCELLED: &str = "workflow_cancelled";
/// The state-entry types, one of which opens every visit.
const ENTRY_TYPES: [&str; 3] = ["transitioned", "directed_transition", "rewound"];

/// How far into an event line [`head`] looks for the type word. `seq` (at
/// most 20 digits) and an RFC 3339 timestamp come first, which puts the
/// type key within about 80 bytes; stopping here keeps a line that isn't
/// laid out that way from being searched end to end, since a check event's
/// logged output can run to kilobytes.
const HEAD_BYTES: usize = 96;

/// Whether committing `payload` ends the visit the log was in: an arrival
/// (a transition or directed transition from a different state, or any
/// rewind), a cancel, or the `request_store.result` the terminal tick
/// appends once per arrival at a terminal, just before the `terminal`
/// record. A transition from a state to itself closes nothing.
pub(super) fn closes_visit(payload: &EventPayload) -> bool {
    matches!(
        payload,
        EventPayload::WorkflowCancelled { .. } | EventPayload::RequestStoreResult { .. }
    ) || opens_visit(payload)
}

/// The reads of the visit that opened at `visit_seq`, folded from `log`,
/// the session's log as it stood before the commit that closes the visit.
/// `None` when the visit logged no read, or when its reads were already
/// written, so the caller can skip everything else a record needs.
#[cfg(test)]
pub(super) fn fold(log: &str, visit_seq: u64) -> Option<Fold> {
    let window = window(log, visit_seq)?;
    fold_sums(window.lines().filter_map(logged_read).collect(), false)
}

/// The reads the commit that ends a visit has to journal, and the spool they
/// were taken from.
pub(super) struct VisitReads {
    /// The visit's own; `None` when it has none, or when they were already
    /// written.
    pub own: Option<Fold>,
    /// Those older than the visit.
    pub late: Option<Fold>,
    /// Takes the reads out of the spool, once their records are written.
    /// `None` when there is nothing to take out.
    pub taken: Option<Taken>,
}

/// The reads to write when the visit that opened at `visit_seq` ends: the
/// ones `log` holds, as [`fold`] reads them, and every one this host spooled
/// beside the session (`crate::session::read_spool`): most reads its own
/// tick's scripts made and those made with no reader's anchor, which both
/// backends keep out of the log (and, under the cloud backend, any other read
/// made outside the session's own tick by a caller that doesn't route its
/// reads).
///
/// A spooled read belongs to the visit when it was made at or after the event
/// the window starts from and before `until`, the time of the event that ends
/// the visit. It is late when it is older, and stays in the spool when it is
/// newer: the next visit starts at `until`. Log and spool reads
/// are folded in time order, so first-read order holds across both. When the
/// visit's reads were already written, those made since the event that closed
/// it belong to no visit and get no record.
///
/// Where the spool can't be locked its lines never go, so none of them is
/// late: it would be written again at every visit's end.
pub(super) fn take_visit(log: &str, visit_seq: u64, until: &str, session_dir: &Path) -> VisitReads {
    let window = window_from(log, visit_seq);
    let mut taken = crate::session::read_spool::take(session_dir, until);
    let since = match &window {
        Some(Window::Open(line, _) | Window::Closed(line)) => {
            line_timestamp(line).unwrap_or_default()
        }
        None => "",
    };
    let spooled = taken
        .as_mut()
        .map_or_else(Vec::new, |t| std::mem::take(&mut t.reads));
    let (own, late): (Vec<Timed>, Vec<Timed>) = spooled
        .into_iter()
        .partition(|(at, _)| at.as_str() >= since);
    let own = match window {
        Some(Window::Open(_, window)) => {
            let mut reads: Vec<Timed> = window.lines().filter_map(logged_read).collect();
            reads.extend(own);
            fold_sums(reads, false)
        }
        _ => None,
    };
    let can_clear = taken.as_ref().is_some_and(Taken::can_clear);
    VisitReads {
        own,
        late: fold_sums(late, true).filter(|_| can_clear),
        taken,
    }
}

/// The visit's own reads of [`take_visit`], leaving the spool as it is.
#[cfg(test)]
fn fold_with_spool(log: &str, visit_seq: u64, until: &str, session_dir: &Path) -> Option<Fold> {
    take_visit(log, visit_seq, until, session_dir).own
}

/// The read a log line holds, with its time. `None` for any other event, and
/// for a read an anchor recorded for another session (one carrying
/// `session`): it was journaled against that session when the anchor
/// committed it (see [`anchor_read`]).
fn logged_read(line: &str) -> Option<Timed> {
    if head(line)?.1 != CONTEXT_READ {
        return None;
    }
    let read = serde_json::from_str::<ReadLine<'_>>(line).ok()?.payload;
    let at = line_timestamp(line).unwrap_or_default();
    read.session
        .is_none()
        .then(|| (at.to_string(), read.sum(at)))
}

/// Fold reads in time order, and in the order given where they were made at
/// the same instant; `None` when there are none.
fn fold_sums(mut reads: Vec<Timed>, late: bool) -> Option<Fold> {
    reads.sort_by(|a, b| a.0.cmp(&b.0));
    let mut fold = Fold {
        late,
        ..Fold::default()
    };
    for (_, read) in &reads {
        fold.add_sum(read);
    }
    (!fold.is_empty()).then_some(fold)
}

/// A line's `timestamp`, read from its text without parsing the rest.
fn line_timestamp(line: &str) -> Option<&str> {
    const KEY: &str = "\"timestamp\":\"";
    // Spelled as an escape, as in `head`.
    const QUOTE: char = '\x22';
    let start = line.find(KEY)? + KEY.len();
    let rest = &line[start..];
    Some(&rest[..rest.find(QUOTE)?])
}

/// The `context_reads` record of a read the reader's anchor `anchor`
/// recorded for another session: a committed `context_read` whose
/// `session` names the session read. `None` for any other payload, for a
/// `session` that isn't a session name, and when `anchor` isn't an anchor in
/// the local store: only koto writes `session`, and only into a reader's
/// anchor, so the field in any other log (one pulled from a bucket someone
/// else can write, say) is not a read record.
///
/// The record is attributed to the session read: its `session`,
/// `koto.session.id` and `koto.run.id` are that session's, read from its
/// header and its sidecar in place (nothing of it is written), and
/// `koto.context.read_by` names the anchor. It describes the one read, so
/// its counts are 1 or 0, and it carries no `koto.seq` or `koto.visit.seq`:
/// those number the read session's log, which holds no event for the read.
/// A read session whose header can't be read here gets a record with its
/// name alone.
pub(super) fn anchor_read(
    backend: &dyn SessionBackend,
    anchor: &str,
    payload: &EventPayload,
) -> Option<Record> {
    let EventPayload::ContextRead {
        key,
        reader,
        state,
        present,
        hash,
        access,
        session: Some(read),
        ..
    } = payload
    else {
        return None;
    };
    crate::session::validate::validate_session_id(read).ok()?;
    if !crate::session::anchor::is_anchor(backend, anchor) {
        return None;
    }
    let dir = backend.session_dir(read);
    let header =
        crate::engine::persistence::read_header(&dir.join(crate::session::state_file_name(read)))
            .ok();
    let session_id = header.as_ref().map_or("", |h| h.session_id.as_str());
    let run_id = super::sidecar::read(&dir)
        .and_then(|s| s.run_id)
        .or_else(|| {
            header
                .as_ref()
                .and_then(|h| crate::session::lineage::run_id(backend, h))
        });
    let access = access.as_deref().unwrap_or(DEFAULT_ACCESS);
    let mut record = Record::new("context_reads", read, session_id, run_id.as_deref())
        .name("koto.state", Some(state.as_str()))
        .name("koto.context.key", Some(name_or_digest(key).as_str()))
        .name("koto.context.reader", Some(name_or_digest(reader).as_str()))
        .name("koto.context.access", Some(name_or_digest(access).as_str()))
        .name("koto.context.read_by", Some(anchor))
        .int("koto.context.read_count", Some(1))
        .int("koto.context.present_count", Some(u64::from(*present)));
    if *present {
        record = record
            .id("koto.context.first_hash", hash.as_deref())
            .id("koto.context.last_hash", hash.as_deref());
    }
    Some(record)
}

/// [`fold`], as the `context_reads` records of the commit `relay`
/// describes. Each carries `relay`'s `koto.seq` (the closing event's) and
/// `koto.visit.seq`, and the state the visit's reads name.
#[cfg(test)]
pub(super) fn records(log: &str, visit_seq: u64, relay: &Relay<'_>) -> Vec<Record> {
    fold(log, visit_seq).map_or_else(Vec::new, |f| f.into_records(relay))
}

/// The log of an open [`window_from`]; `None` for a closed one.
#[cfg(test)]
fn window(log: &str, visit_seq: u64) -> Option<&str> {
    match window_from(log, visit_seq)? {
        Window::Open(_, window) => Some(window),
        Window::Closed(_) => None,
    }
}

/// The visit a log is in.
enum Window<'a> {
    /// Its reads haven't been written: the line they start after, and the log
    /// from there on.
    Open(&'a str, &'a str),
    /// They have: the line that closed it first.
    Closed(&'a str),
}

/// The part of `log` whose reads belong to the visit that opened at
/// `visit_seq` and haven't been written yet: the lines after the opening
/// event, or after the last `session_imported` among them, since the reads
/// before an import belong to the session it was imported from. `None` for a
/// log with no line that opens or closes the visit.
///
/// It is [`Window::Closed`] when a `request_store.result` or
/// `workflow_cancelled` comes later in the visit than any import. Those
/// already closed the visit and wrote its reads, and a read logged after them
/// (a `koto context get` on a kept terminal session, say) belongs to no open
/// visit. This is what keeps a second cancel, or a rewind out of a kept
/// terminal, from writing a visit's reads twice.
///
/// Scans backwards from the end, reading only each line's leading `seq`
/// and type word, so the work is bounded by the visit's length. It stops
/// at `visit_seq`, or earlier at the last line that opens a visit by
/// itself (a state entry other than a self-transition), so the window
/// never reaches back past an arrival whatever `visit_seq` says.
///
/// [`last_boundary`] looks for the same events: one that opens or closes a
/// visit belongs in both.
fn window_from(log: &str, visit_seq: u64) -> Option<Window<'_>> {
    let mut closed = None;
    for line in log.lines().rev() {
        let Some((seq, kind)) = head(line) else {
            continue;
        };
        if seq <= visit_seq
            || kind == SESSION_IMPORTED
            || (ENTRY_TYPES.contains(&kind.as_ref()) && opens_a_visit(line))
        {
            return Some(match closed {
                Some(closing) => Window::Closed(closing),
                None => Window::Open(line, after(log, line)),
            });
        }
        if kind == REQUEST_STORE_RESULT || kind == WORKFLOW_CANCELLED {
            closed = Some(line);
        }
    }
    closed.map(Window::Closed)
}

/// The time of `log`'s last event that opened or closed a visit, or brought
/// the session here from another host: reads from before it and reads since
/// never belong to the same visit. The events are those [`window_from`] stops
/// at or takes for a close.
pub(crate) fn last_boundary(log: &str) -> Option<&str> {
    log.lines()
        .rev()
        .find(|line| {
            head(line).is_some_and(|(_, kind)| match kind.as_ref() {
                SESSION_IMPORTED | REQUEST_STORE_RESULT | WORKFLOW_CANCELLED => true,
                k => ENTRY_TYPES.contains(&k) && opens_a_visit(line),
            })
        })
        .and_then(line_timestamp)
}

/// Whether a state-entry line opens a visit. Only entry lines get here,
/// and a visit has one at its start, so few are parsed.
fn opens_a_visit(line: &str) -> bool {
    serde_json::from_str::<Event>(line.trim()).is_ok_and(|e| opens_visit(&e.payload))
}

/// The rest of `log` after `line`, which is a slice of it.
fn after<'a>(log: &'a str, line: &str) -> &'a str {
    let start = line.as_ptr() as usize - log.as_ptr() as usize;
    &log[start + line.len()..]
}

/// A log line's `seq` and type word, or `None` for a line that isn't an
/// event (the header, a torn write).
///
/// An event line starts `{"seq":N,"timestamp":"...","type":"<type>",` (see
/// `impl Serialize for Event`), so both are read from its first bytes
/// without parsing the rest, which for a check event can run to kilobytes
/// of output. A line laid out any other way is parsed for just those two
/// fields.
fn head(line: &str) -> Option<(u64, Cow<'_, str>)> {
    const SEQ_KEY: &str = "{\"seq\":";
    const TYPE_KEY: &[u8] = b"\"type\":\"";
    // Spelled as an escape so this file's double quotes stay paired for the
    // reference test that reads its string literals.
    const QUOTE: char = '\x22';
    let fast = line.strip_prefix(SEQ_KEY).and_then(|rest| {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let seq = rest[..digits].parse::<u64>().ok()?;
        let bytes = rest.as_bytes();
        let head = &bytes[..bytes.len().min(HEAD_BYTES)];
        let at = head.windows(TYPE_KEY.len()).position(|w| w == TYPE_KEY)? + TYPE_KEY.len();
        // `at` follows an ASCII quote, so it is a character boundary.
        let word = &rest[at..];
        let end = word.find(QUOTE)?;
        Some((seq, Cow::Borrowed(&word[..end])))
    });
    if fast.is_some() {
        return fast;
    }
    #[derive(Deserialize)]
    struct Head<'a> {
        seq: u64,
        #[serde(rename = "type", borrow)]
        kind: Cow<'a, str>,
    }
    let parsed: Head<'_> = serde_json::from_str(line.trim()).ok()?;
    Some((parsed.seq, parsed.kind))
}

/// The part of a `context_read` line the fold reads.
#[derive(Deserialize)]
struct ReadLine<'a> {
    #[serde(borrow)]
    payload: Read<'a>,
}

/// Reads and present reads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    reads: u64,
    present: u64,
}

impl Counts {
    fn add(&mut self, read: &ReadSum) {
        self.reads += read.reads;
        self.present += read.present;
    }
}

/// One (key, reader, access) tuple's reads in a visit.
#[derive(Debug)]
struct Tuple {
    /// The state its first read names. Late reads of two states are two
    /// tuples.
    state: String,
    key: String,
    reader: String,
    access: String,
    counts: Counts,
    /// The hash of the tuple's first present read.
    first_hash: Option<String>,
    /// The hash of its last present read.
    last_hash: Option<String>,
    /// When those two reads were made. A sum's reads and the log's can
    /// overlap in time, so the order they are added in doesn't say which came
    /// first.
    first_at: String,
    last_at: String,
}

/// A visit's reads so far: the state they name, up to [`MAX_TUPLES`] tuples
/// in first-read order, and the summed reads of every tuple past those.
#[derive(Debug, Default)]
pub(super) struct Fold {
    /// Whether these are reads older than the visit, which can be of several
    /// states: each tuple then keeps its own.
    late: bool,
    state: Option<String>,
    tuples: Vec<Tuple>,
    overflow: Counts,
}

impl Fold {
    fn is_empty(&self) -> bool {
        self.tuples.is_empty() && self.overflow.reads == 0
    }

    #[cfg(test)]
    fn add(&mut self, read: &Read<'_>) {
        self.add_sum(&read.sum(""));
    }

    fn add_sum(&mut self, read: &ReadSum) {
        if self.state.is_none() {
            self.state = Some(read.state.clone());
        }
        let found = self.tuples.iter().position(|t| {
            t.key == read.key
                && t.reader == read.reader
                && t.access == read.access
                && (!self.late || t.state == read.state)
        });
        let tuple = match found {
            Some(i) => &mut self.tuples[i],
            None if self.tuples.len() < MAX_TUPLES => {
                self.tuples.push(Tuple {
                    state: read.state.clone(),
                    key: read.key.clone(),
                    reader: read.reader.clone(),
                    access: read.access.clone(),
                    counts: Counts::default(),
                    first_hash: None,
                    last_hash: None,
                    first_at: String::new(),
                    last_at: String::new(),
                });
                self.tuples.last_mut().expect("just pushed")
            }
            None => {
                self.overflow.add(read);
                return;
            }
        };
        tuple.counts.add(read);
        if let Some(seen) = &read.first {
            if tuple.first_hash.is_none() || seen.at < tuple.first_at {
                tuple.first_hash = Some(seen.hash.clone());
                tuple.first_at = seen.at.clone();
            }
        }
        if let Some(seen) = &read.last {
            if tuple.last_hash.is_none() || seen.at >= tuple.last_at {
                tuple.last_hash = Some(seen.hash.clone());
                tuple.last_at = seen.at.clone();
            }
        }
    }

    /// The `context_reads` records, in first-read order, then the overflow
    /// record when any read went past [`MAX_TUPLES`] tuples. The key, reader
    /// and access are written as themselves when they have the name shape,
    /// and as their digests otherwise, so two odd values stay distinct.
    ///
    /// Late reads' records are marked `koto.context.late` and carry no
    /// `koto.seq` or `koto.visit.seq`, since the visit that ends isn't theirs.
    /// Their overflow names no state: it can hold reads of several.
    pub(super) fn into_records(self, relay: &Relay<'_>) -> Vec<Record> {
        let late = self.late;
        let start = || {
            if late {
                Record::new(
                    "context_reads",
                    relay.session,
                    relay.session_id,
                    relay.run_id,
                )
                .flag("koto.context.late", true)
            } else {
                relay.record("context_reads")
            }
        };
        let visit_state = self.state.as_deref().filter(|_| !late);
        let mut out = Vec::with_capacity(self.tuples.len() + 1);
        for t in &self.tuples {
            let mut record = start()
                .name("koto.state", visit_state.or(Some(&t.state)))
                .name("koto.context.key", Some(name_or_digest(&t.key).as_str()))
                .name(
                    "koto.context.reader",
                    Some(name_or_digest(&t.reader).as_str()),
                )
                .name(
                    "koto.context.access",
                    Some(name_or_digest(&t.access).as_str()),
                )
                .int("koto.context.read_count", Some(t.counts.reads))
                .int("koto.context.present_count", Some(t.counts.present));
            if t.counts.present > 0 {
                record = record
                    .id("koto.context.first_hash", t.first_hash.as_deref())
                    .id("koto.context.last_hash", t.last_hash.as_deref());
            }
            out.push(record);
        }
        if self.overflow.reads > 0 {
            out.push(
                start()
                    .name("koto.state", visit_state)
                    .flag("koto.context.overflow", true)
                    .int("koto.context.read_count", Some(self.overflow.reads))
                    .int("koto.context.present_count", Some(self.overflow.present)),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: u64, kind: &str, payload: &str) -> String {
        let stamp = "2026-10-11T00:00:00.000Z";
        format!(r#"{{"seq":{seq},"timestamp":"{stamp}","type":"{kind}","payload":{payload}}}"#)
    }

    fn read(seq: u64, key: &str, present: bool) -> String {
        let hash = if present {
            format!(r#","hash":"{}""#, "ab".repeat(32))
        } else {
            String::new()
        };
        line(
            seq,
            CONTEXT_READ,
            &format!(
                concat!(
                    r#"{{"key":"{key}","reader":"gate","state":"a","#,
                    r#""present":{present}{hash},"access":"content","gate":"g"}}"#
                ),
                key = key,
                present = present,
                hash = hash
            ),
        )
    }

    #[test]
    fn head_reads_seq_and_type_from_the_lines_first_bytes_or_parses_them() {
        let l = read(12, "k", true);
        let (seq, kind) = head(&l).unwrap();
        assert_eq!((seq, kind.as_ref()), (12, CONTEXT_READ));
        assert!(matches!(head(&l).unwrap().1, Cow::Borrowed(_)));
        // Another key order is parsed.
        let odd = r#"{"type":"workflow_cancelled","payload":{},"seq":7,"timestamp":"t"}"#;
        let (seq, kind) = head(odd).unwrap();
        assert_eq!((seq, kind.as_ref()), (7, WORKFLOW_CANCELLED));
        // A header and a torn line are not events.
        assert!(head(r#"{"schema_version":1,"workflow":"w"}"#).is_none());
        assert!(head(r#"{"seq":9,"timest"#).is_none());
    }

    #[test]
    fn the_window_starts_after_the_opening_event_or_the_last_import() {
        let log = [
            r#"{"schema_version":1}"#.to_string(),
            read(1, "before", true),
            line(2, "transitioned", r#"{"from":null,"to":"a"}"#),
            read(3, "in", true),
            read(4, "in", false),
        ]
        .join("\n");
        let w = window(&log, 2).unwrap();
        assert_eq!(w.lines().filter(|l| !l.is_empty()).count(), 2, "{w}");
        assert!(!w.contains("before"));

        let imported = format!(
            "{log}\n{}\n{}",
            line(5, SESSION_IMPORTED, "{}"),
            read(6, "after", true)
        );
        let w = window(&imported, 2).unwrap();
        assert!(w.contains("after") && !w.contains("\"in\""), "{w}");

        for closer in [REQUEST_STORE_RESULT, WORKFLOW_CANCELLED] {
            let closed = format!(
                "{log}\n{}\n{}",
                line(5, closer, "{}"),
                read(6, "late", true)
            );
            assert!(window(&closed, 2).is_none(), "{closer}");
        }
    }

    fn entry(seq: u64, payload: EventPayload) -> String {
        serde_json::to_string(&Event {
            seq,
            timestamp: "2026-10-11T00:00:00.000Z".into(),
            event_type: payload.type_name().into(),
            payload,
            idempotency_hash: None,
        })
        .unwrap()
    }

    /// A visit's reads this host spooled count with its logged ones, in time
    /// order; a read spooled before the visit opened or from its end on belongs
    /// to no part of it, and the next visit counts the latter.
    #[test]
    fn the_fold_counts_the_visits_spooled_reads_in_time_order() {
        let dir = tempfile::TempDir::new().unwrap();
        let spooled = |key: &str| EventPayload::ContextRead {
            key: key.into(),
            reader: "cli".into(),
            state: "a".into(),
            present: true,
            hash: Some("cd".repeat(32)),
            access: None,
            gate: None,
            session: None,
        };
        let spool = |at: &str, key: &str| {
            crate::session::read_spool::append(dir.path(), at, &spooled(key)).unwrap()
        };
        spool("2026-10-10T23:59:59.000Z", "before-the-visit");
        spool("2026-10-11T00:00:01.000Z", "spooled");
        let end = "2026-10-11T00:00:02.000Z";
        spool(end, "at-the-end");
        let log = [entry(1, moved("x", "a")), read(2, "logged", true)].join("\n") + "\n";

        let fold = fold_with_spool(&log, 1, end, dir.path()).expect("the visit has reads");
        let keys: Vec<&str> = fold.tuples.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["logged", "spooled"]);
        assert!(fold.tuples.iter().all(|t| t.counts
            == Counts {
                reads: 1,
                present: 1
            }));

        // With nothing logged, the spooled read alone makes the visit's fold.
        let log = entry(1, moved("x", "a")) + "\n";
        let fold = fold_with_spool(&log, 1, end, dir.path()).expect("the spooled read counts");
        assert_eq!(fold.tuples.len(), 1);
        assert_eq!(fold.tuples[0].key, "spooled");

        // The next visit, whether or not the first one's reads were taken out.
        let next = entry(1, moved("a", "b")).replace("2026-10-11T00:00:00.000Z", end) + "\n";
        let later = "2026-10-11T00:00:03.000Z";
        let fold = fold_with_spool(&next, 1, later, dir.path()).expect("the later read counts");
        assert_eq!(fold.tuples.len(), 1);
        assert_eq!(fold.tuples[0].key, "at-the-end");
        take_visit(&log, 1, end, dir.path())
            .taken
            .unwrap()
            .clear()
            .unwrap();
        let reads = take_visit(&next, 1, later, dir.path());
        assert!(reads.late.is_none());
        assert_eq!(reads.own.unwrap().tuples[0].key, "at-the-end");
    }

    fn moved(from: &str, to: &str) -> EventPayload {
        EventPayload::Transitioned {
            from: Some(from.into()),
            to: to.into(),
            condition_type: "auto".into(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        }
    }

    /// The scan stops at the last arrival even when told of an older visit,
    /// and passes over a self-transition, which opens nothing.
    #[test]
    fn the_window_stops_at_the_last_arrival_and_not_at_a_self_transition() {
        let log = [
            r#"{"schema_version":1}"#.to_string(),
            entry(1, moved("x", "a")),
            read(2, "old", true),
            entry(3, moved("a", "b")),
            read(4, "kept", true),
            entry(5, moved("b", "b")),
            read(6, "also", true),
        ]
        .join("\n");
        let w = window(&log, 1).unwrap();
        assert!(!w.contains("\"old\""), "{w}");
        assert!(w.contains("\"kept\"") && w.contains("\"also\""), "{w}");
        let rewind = format!(
            "{log}\n{}\n{}",
            entry(
                7,
                EventPayload::Rewound {
                    from: "b".into(),
                    to: "b".into(),
                    rationale: None,
                    opens_epoch: None,
                }
            ),
            read(8, "after", true)
        );
        let w = window(&rewind, 1).unwrap();
        assert!(w.contains("after") && !w.contains("kept"), "{w}");
    }

    fn read_payload<'a>(key: &'a str, reader: &'a str, hash: Option<&'a str>) -> Read<'a> {
        Read {
            key: Cow::Borrowed(key),
            reader: Cow::Borrowed(reader),
            state: Cow::Borrowed("a"),
            present: hash.is_some(),
            hash: hash.map(Cow::Borrowed),
            access: None,
            session: None,
        }
    }

    /// However many reads and tuples a visit has, the fold holds at most 50
    /// tuples and the overflow counts.
    #[test]
    fn the_fold_holds_fifty_tuples_and_the_overflow_whatever_the_visit() {
        let mut fold = Fold::default();
        let keys: Vec<String> = (0..500).map(|i| format!("key-{i}")).collect();
        for i in 0..20_000 {
            let present = i % 4 == 0;
            fold.add(&read_payload(
                &keys[i % keys.len()],
                "gate",
                present.then_some("ab"),
            ));
            assert!(fold.tuples.len() <= MAX_TUPLES);
        }
        assert_eq!(fold.tuples.len(), MAX_TUPLES);
        let kept: u64 = fold.tuples.iter().map(|t| t.counts.reads).sum();
        assert_eq!(kept + fold.overflow.reads, 20_000);
        assert_eq!(fold.tuples[0].key, "key-0");
        assert_eq!(fold.tuples[0].access, DEFAULT_ACCESS);
    }

    /// At the longest values koto allows (a 255-byte session name, 128-byte
    /// state, reader and access, a 128-byte key written as itself and a
    /// 255-byte one written as its digest, 128-byte hashes, the largest
    /// counts), every line, the overflow's included, fits the line cap.
    #[test]
    fn context_reads_fit_the_line_cap_at_the_longest_values() {
        let session = "s".repeat(255);
        let id = "i".repeat(128);
        let relay = Relay {
            session: &session,
            session_id: &id,
            run_id: Some(&id),
            seq: u64::MAX,
            visit_seq: Some(u64::MAX),
        };
        let at_limit = "k".repeat(128);
        let too_long = "x".repeat(255);
        let hash = "h".repeat(128);
        let mut fold = Fold {
            state: Some("t".repeat(128)),
            ..Fold::default()
        };
        for key in [&at_limit, &too_long] {
            fold.tuples.push(Tuple {
                state: "t".repeat(128),
                first_at: String::new(),
                last_at: String::new(),
                key: key.clone(),
                reader: "r".repeat(128),
                access: "a".repeat(128),
                counts: Counts {
                    reads: u64::MAX,
                    present: u64::MAX,
                },
                first_hash: Some(hash.clone()),
                last_hash: Some(hash.clone()),
            });
        }
        fold.overflow = Counts {
            reads: u64::MAX,
            present: u64::MAX,
        };
        let lines: Vec<String> = fold
            .into_records(&relay)
            .iter()
            .map(Record::to_line)
            .collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert!(
                line.len() < super::super::MAX_LINE_BYTES,
                "{} bytes: {line}",
                line.len()
            );
        }
        assert!(lines[0].contains(&at_limit));
        assert!(lines[1].contains(&name_or_digest(&too_long)));
        assert!(!lines[1].contains(&too_long));
        assert!(lines[2].contains("\"koto.context.overflow\":true"));
    }
}
