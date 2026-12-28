//! State-file persistence, read half: the log header and event parsers,
//! every `derive_*` fold over a log, the visit, epoch and delivery-window
//! helpers, the supersede fence readers and the merged-last-line detector.
//! The write half (appends, locks, whole-log replacement) is koto's
//! `engine::persistence`, which re-exports this module.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::engine::errors::EngineError;
use crate::engine::types::{
    Event, EventPayload, MachineState, SessionPlace, StateFileHeader, SupersedeActor,
    CURRENT_SCHEMA_VERSION,
};

/// What a log's first line must be able to tell the reader.
///
/// koto now has two log families — the session state file and the
/// request record under `~/.koto/requests/` — that share the JSONL
/// envelope, the sequence discipline, and the truncated-final-line
/// recovery but NOT the header type. Generifying the reader over this
/// trait rather than copying it keeps the sequence-gap validation and
/// the tail recovery in exactly one place
/// (DESIGN-request-lifecycle.md Decision 1).
///
/// The version gate is part of the trait rather than left to the
/// caller because it has to run *before* the events are parsed: a log
/// written by a newer koto must fail at line one with a version error
/// rather than at line forty with a mystery.
pub trait LogHeader: DeserializeOwned {
    /// The `schema_version` recorded on this header line.
    fn schema_version(&self) -> u32;
    /// The highest `schema_version` this build can read for this log
    /// family. Each family versions independently.
    fn max_supported_schema_version() -> u32;
    /// Whether an append to this log family cuts off an unfinished last line
    /// and leaves a `log_tail_cut` event in its place. A family that repairs
    /// its logs in its own way says no.
    const CUTS_UNFINISHED_LINE: bool = false;
}

impl LogHeader for StateFileHeader {
    fn schema_version(&self) -> u32 {
        self.schema_version
    }
    fn max_supported_schema_version() -> u32 {
        CURRENT_SCHEMA_VERSION
    }
    const CUTS_UNFINISHED_LINE: bool = true;
}

/// A log's bytes as text. A last line without its newline that isn't UTF-8,
/// as a write stopped inside a character leaves it, ends in a replacement
/// character there, so it reads as the unfinished line it is. Such bytes in a
/// finished line are an error.
fn log_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>, std::str::Utf8Error> {
    use std::borrow::Cow;
    let err = match std::str::from_utf8(bytes) {
        Ok(text) => return Ok(Cow::Borrowed(text)),
        Err(e) => e,
    };
    let valid = &bytes[..err.valid_up_to()];
    // The header, the first line, has to be whole.
    if !valid.contains(&b'\n') || bytes[valid.len()..].contains(&b'\n') {
        return Err(err);
    }
    let mut text = std::str::from_utf8(valid)?.to_string();
    text.push(char::REPLACEMENT_CHARACTER);
    Ok(Cow::Owned(text))
}

/// Read all of an opened `log` as [`log_text`].
fn read_log_text(mut log: impl Read) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    match log_text(&bytes) {
        Ok(text) => Ok(text.into_owned()),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )),
    }
}

// ===== The supersede fence =====

/// A session's supersede fence: the [`EventPayload::SessionSuperseded`]
/// event in its own log, which names the session that superseded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupersedeFence {
    /// The successor's name.
    pub by: String,
    /// The successor's session id, as its header records it.
    pub by_session_id: String,
    /// Who ran the command that fenced the session.
    pub actor: SupersedeActor,
    /// When the fence was appended.
    pub at: String,
    /// True when `by` replaced the session rather than continuing it: the
    /// same close cancelled it. False on a plain supersede fence.
    pub replaced: bool,
    /// Where the successor lives, on a fence `koto session replace` wrote.
    pub place: Option<SessionPlace>,
    /// Where the name was first created, on a replace fence.
    pub root: Option<SessionPlace>,
    /// The replace attempt that wrote the fence.
    pub attempt: Option<String>,
    /// The SHA-256 of the package index the successor was built from.
    pub package: Option<String>,
}

impl SupersedeFence {
    /// Whether this is the seal `koto session replace` writes: a
    /// `replaced` fence that names the successor's place. A `replaced` fence
    /// with no place is the older restart close, which carried nothing.
    pub fn is_replace_seal(&self) -> bool {
        self.replaced && self.place.is_some()
    }

    /// The fence `payload` carries, if it is one.
    pub fn from_payload(payload: &EventPayload) -> Option<Self> {
        match payload {
            EventPayload::SessionSuperseded {
                by,
                by_session_id,
                actor,
                at,
                replaced,
                place,
                root,
                attempt,
                package,
            } => Some(SupersedeFence {
                by: by.clone(),
                by_session_id: by_session_id.clone(),
                actor: actor.clone(),
                at: at.clone(),
                replaced: *replaced,
                place: place.clone(),
                root: root.clone(),
                attempt: attempt.clone(),
                package: package.clone(),
            }),
            _ => None,
        }
    }

    /// The event payload that records this fence.
    pub fn to_payload(&self) -> EventPayload {
        EventPayload::SessionSuperseded {
            by: self.by.clone(),
            by_session_id: self.by_session_id.clone(),
            actor: self.actor.clone(),
            at: self.at.clone(),
            replaced: self.replaced,
            place: self.place.clone(),
            root: self.root.clone(),
            attempt: self.attempt.clone(),
            package: self.package.clone(),
        }
    }
}

/// The fence in `events`, if the session was superseded. The first one
/// wins: it is the one every later append was refused by.
pub fn superseded_by(events: &[Event]) -> Option<SupersedeFence> {
    events
        .iter()
        .find_map(|e| SupersedeFence::from_payload(&e.payload))
}

/// [`superseded_by`] over a log's raw bytes, parsing only the lines that
/// mention the event type, so the check every append makes costs a
/// substring search on a log with no fence.
pub fn superseded_by_in_log(content: &str) -> Option<SupersedeFence> {
    const MARK: &str = "session_superseded";
    if !content.contains(MARK) {
        return None;
    }
    content
        .lines()
        .skip(1)
        .filter(|line| line.contains(MARK))
        .find_map(|line| {
            serde_json::from_str::<Event>(line.trim())
                .ok()
                .and_then(|e| SupersedeFence::from_payload(&e.payload))
        })
}

/// The fence in the log at `path`, read without a lock. A log that doesn't
/// exist has none.
pub fn read_fence(path: &Path) -> anyhow::Result<Option<SupersedeFence>> {
    match crate::fs_read::open_plain(path).and_then(read_log_text) {
        Ok(content) => Ok(superseded_by_in_log(&content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::anyhow!(
            "failed to read state file {}: {}",
            path.display(),
            e
        )),
    }
}

/// The last non-empty line after a log's header, with where it starts.
struct LastEventLine<'a> {
    /// The line, without its newline.
    text: &'a str,
    /// Byte offset of the line's start in the log.
    offset: usize,
    /// 1-indexed line number; the header is line 1.
    line_number: usize,
    /// The non-empty line before it, when that is an event line too.
    previous: Option<&'a str>,
}

/// Find the last non-empty event line of `content`, or `None` when the log
/// holds only its header.
fn last_event_line(content: &str) -> Option<LastEventLine<'_>> {
    let mut last: Option<LastEventLine<'_>> = None;
    let mut offset = 0;
    for (i, segment) in content.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += segment.len();
        let text = segment.strip_suffix('\n').unwrap_or(segment);
        if i == 0 || text.trim().is_empty() {
            continue;
        }
        last = Some(LastEventLine {
            text,
            offset: start,
            line_number: i + 1,
            previous: last.map(|l| l.text),
        });
    }
    last
}

/// The events `line` holds when it is two or more well-formed events written
/// one after another with no newline between them, each with its own text;
/// `None` for anything else.
///
/// A line cut short partway through an event -- the torn tail of a crash --
/// is `None`: its last piece doesn't parse. So is a line holding one event,
/// which isn't merged.
pub(crate) fn split_concatenated(line: &str) -> Option<Vec<(&str, Event)>> {
    let mut stream = serde_json::Deserializer::from_str(line).into_iter::<Event>();
    let mut pieces = Vec::new();
    let mut start = 0;
    while let Some(next) = stream.next() {
        let event = next.ok()?;
        let end = stream.byte_offset();
        pieces.push((line[start..end].trim(), event));
        start = end;
    }
    (pieces.len() >= 2).then_some(pieces)
}

/// What a log's last line is, to an append that couldn't parse it.
enum SplitOutcome<'a> {
    /// Not well-formed events merged together: a truncated line, or
    /// anything else that isn't an event.
    NotMerged,
    /// Merged events whose seqs continue the log: split them.
    Split(Vec<(&'a str, Event)>),
    /// Merged events whose seqs don't continue the line before: leave them.
    DoesNotFollow(Vec<u64>),
}

fn split_last_line<'a>(last: &LastEventLine<'a>) -> SplitOutcome<'a> {
    let Some(pieces) = split_concatenated(last.text.trim()) else {
        return SplitOutcome::NotMerged;
    };
    let seqs: Vec<u64> = pieces.iter().map(|(_, e)| e.seq).collect();
    let previous_seq = match last.previous {
        None => Some(0),
        Some(prev) => serde_json::from_str::<serde_json::Value>(prev.trim())
            .ok()
            .and_then(|v| v.get("seq").and_then(|s| s.as_u64())),
    };
    if previous_seq.is_some_and(|prev| consecutive_from(&seqs, prev + 1)) {
        SplitOutcome::Split(pieces)
    } else {
        SplitOutcome::DoesNotFollow(seqs)
    }
}

/// Whether the last line of `content` (a whole log) holds merged events an
/// append would split, so a repair that drops a torn tail must keep it.
#[doc(hidden)]
pub fn last_line_would_split(content: &str) -> bool {
    last_event_line(content)
        .is_some_and(|last| matches!(split_last_line(&last), SplitOutcome::Split(_)))
}

/// Whether `seqs` runs `first, first + 1, ...` with no gap.
fn consecutive_from(seqs: &[u64], first: u64) -> bool {
    seqs.iter()
        .enumerate()
        .all(|(i, seq)| first.checked_add(i as u64) == Some(*seq))
}

#[doc(hidden)]
pub fn join_seqs(seqs: &[u64]) -> String {
    seqs.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an append to a log will do, worked out from the log's bytes alone.
///
/// [`plan_append`] returns it and `prepare_append` acts on it: a plan with
/// no [`merged`](Self::merged) line appends at [`next_seq`](Self::next_seq)
/// as the bytes stand, and one with a merged line splits that line first.
#[doc(hidden)]
#[derive(Debug)]
pub struct AppendPlan<'a> {
    /// The seq the appended event takes.
    pub next_seq: u64,
    /// The log's last line has no newline, so the append supplies it first.
    pub unterminated: bool,
    /// The log's last line holds events written with no newline between
    /// them, whose seqs follow the line before: the append splits it first.
    pub merged: Option<MergedLastLine<'a>>,
}

/// A log's last line holding two or more well-formed events written with no
/// newline between them (koto#419), as [`plan_append`] found it.
#[doc(hidden)]
#[derive(Debug)]
pub struct MergedLastLine<'a> {
    /// Byte offset of the line's start in the log.
    pub offset: usize,
    /// 1-indexed line number; the header is line 1.
    pub line_number: usize,
    /// Each event on the line, with the exact text it was written with.
    pub pieces: Vec<(&'a str, Event)>,
}

/// Work out what an append to the log whose bytes are `content` will do:
/// the seq the next event takes, whether the last line lacks its newline,
/// and whether that line holds merged events to split first.
///
/// Pure: it reads nothing and writes nothing. `path` only names the log in
/// error messages. The errors are the ones an append returns for the same
/// bytes: a log with no header, a last line that doesn't parse and isn't
/// merged events (a truncated line), and merged events whose seqs don't
/// follow the line before.
#[doc(hidden)]
pub fn plan_append<'a, H: LogHeader>(
    content: &'a str,
    path: &Path,
) -> anyhow::Result<AppendPlan<'a>> {
    let mut lines = content.lines();
    let first_line = lines.next().map(str::trim).unwrap_or("");
    if first_line.is_empty() {
        let problem = if content.trim().is_empty() {
            "state file is empty"
        } else {
            "state file has empty first line"
        };
        return Err(EngineError::StateFileCorrupted(format!(
            "{problem}, so nothing was appended to {}",
            path.display()
        ))
        .into());
    }
    parse_header::<H>(first_line)?;

    let unterminated = !content.ends_with('\n');
    let Some(last) = last_event_line(content) else {
        return Ok(AppendPlan {
            next_seq: 1,
            unterminated,
            merged: None,
        });
    };
    let err = match serde_json::from_str::<serde_json::Value>(last.text.trim()) {
        Ok(val) => {
            return Ok(AppendPlan {
                next_seq: val.get("seq").and_then(|s| s.as_u64()).unwrap_or(0) + 1,
                unterminated,
                merged: None,
            })
        }
        Err(e) => e,
    };
    let pieces = match split_last_line(&last) {
        SplitOutcome::NotMerged => {
            return Err(anyhow::anyhow!("failed to parse last event line: {}", err));
        }
        SplitOutcome::DoesNotFollow(seqs) => {
            return Err(EngineError::StateFileCorrupted(format!(
                "line {} of {} holds {} events written with no newline between them (seq {}), \
                 and their seqs don't follow the line before it (or that line can't be \
                 read), so nothing was appended. \
                 Back up the log, then put each of those events on a line of its own",
                last.line_number,
                path.display(),
                seqs.len(),
                join_seqs(&seqs)
            ))
            .into());
        }
        SplitOutcome::Split(pieces) => pieces,
    };
    Ok(AppendPlan {
        next_seq: pieces[pieces.len() - 1].1.seq + 1,
        unterminated,
        merged: Some(MergedLastLine {
            offset: last.offset,
            line_number: last.line_number,
            pieces,
        }),
    })
}

/// Read the header line from a state file.
///
/// Parses the first line as a `StateFileHeader`. If it doesn't parse,
/// the file is treated as corrupted.
pub fn read_header(path: &Path) -> anyhow::Result<StateFileHeader> {
    read_header_only(path)
}

/// Header-type-generic form of [`read_header`]: parse the first line
/// and stop.
///
/// Used by the request store's listing walk, which must not pay for a
/// full replay of every request just to answer an identity filter.
pub fn read_header_only<H: LogHeader>(path: &Path) -> anyhow::Result<H> {
    let file = crate::fs_read::open_plain(path)
        .map_err(|e| anyhow::anyhow!("failed to open state file {}: {}", path.display(), e))?;

    let reader = BufReader::new(file);
    let first_line = reader
        .lines()
        .next()
        .ok_or_else(|| EngineError::StateFileCorrupted("state file is empty".to_string()))?
        .map_err(|e| anyhow::anyhow!("failed to read first line: {}", e))?;

    let trimmed = first_line.trim();
    if trimmed.is_empty() {
        return Err(
            EngineError::StateFileCorrupted("state file has empty first line".to_string()).into(),
        );
    }

    parse_header(trimmed)
}

/// Parse a header line, rejecting a log written by a newer koto.
///
/// The version gate runs here — before any event is looked at — so a
/// forward-incompatible log fails at line one rather than partway
/// through a replay.
fn parse_header<H: LogHeader>(first_line: &str) -> anyhow::Result<H> {
    let header = serde_json::from_str::<H>(first_line)
        .map_err(|e| EngineError::StateFileCorrupted(header_parse_failure(first_line, &e)))?;
    if header.schema_version() > H::max_supported_schema_version() {
        return Err(EngineError::IncompatibleSchemaVersion {
            found: header.schema_version(),
            max_supported: H::max_supported_schema_version(),
        }
        .into());
    }
    Ok(header)
}

/// Say why a first line isn't a header.
///
/// A first line that is itself an event is the shape an append to a
/// missing log used to leave (koto#236, koto#200), and serde's "missing
/// field `workflow`" doesn't tell anyone that. Every other failure keeps
/// the serde message.
fn header_parse_failure(first_line: &str, err: &serde_json::Error) -> String {
    let event = serde_json::from_str::<serde_json::Value>(first_line)
        .ok()
        .filter(|v| v.get("seq").is_some() && v.get("type").is_some());
    match event {
        Some(v) => format!(
            "state log has no header: its first line is a `{}` event (seq {}). \
             The session was never initialized, or its log was recreated after the \
             session was removed, and nothing in the log can rebuild it",
            v["type"].as_str().unwrap_or("unknown"),
            v["seq"]
        ),
        None => format!("failed to parse header: {}", err),
    }
}

/// Read all events from the JSONL state file at `path`.
///
/// Parses the header line first, then reads events with seq validation.
/// Returns `(header, events)`.
///
/// Validation rules:
/// - Each event's seq must be exactly `prev_seq + 1` (monotonic by 1)
/// - A gap in a non-final line produces a `state_file_corrupted` error
/// - A malformed final line is recovered: events up to last valid are returned
///   with a warning to stderr
/// - A final line holding well-formed events with no newline between them,
///   whose seqs continue the log, is read as those events, with a warning
pub fn read_events(path: &Path) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
    read_log(path)
}

/// Whether a recovered truncated final line is announced on stderr.
///
/// A session log has several writers (a tick, `koto context` readers, a
/// command's own `koto` calls), but each append is one write under the
/// append lock, so a reader rarely meets a torn tail there: one means a
/// writer died partway and is worth a warning. A request log is multi-writer and is
/// read lock-free on a two-second poll, so a reader racing a
/// concurrent append hits the same condition legitimately — warning
/// would turn normal operation into a stderr stream
/// (DESIGN-request-lifecycle.md Decision 1, "reads must be quiet").
#[derive(Clone, Copy, PartialEq, Eq)]
enum TailReport {
    Warn,
    Quiet,
}

/// Header-type-generic form of [`read_events`].
///
/// This is the one implementation of the sequence-gap validation and
/// the truncated-final-line recovery; both log families funnel through
/// it (DESIGN-request-lifecycle.md Decision 1).
pub fn read_log<H: LogHeader>(path: &Path) -> anyhow::Result<(H, Vec<Event>)> {
    read_log_inner(path, TailReport::Warn)?.into_whole()
}

/// [`read_log`] with the truncated-final-line warning suppressed.
///
/// For lock-free readers of a multi-writer log, where a torn tail is an
/// expected race rather than evidence of a crash.
pub fn read_log_quiet<H: LogHeader>(path: &Path) -> anyhow::Result<(H, Vec<Event>)> {
    read_log_inner(path, TailReport::Quiet)?.into_whole()
}

/// The one open of a log file, shared by the whole-log readers and
/// [`read_events_prefix`]: the log read as far as its events can be read.
fn read_log_inner<H: LogHeader>(path: &Path, report: TailReport) -> anyhow::Result<LogPrefix<H>> {
    let content = crate::fs_read::open_plain(path)
        .and_then(read_log_text)
        .map_err(|e| anyhow::anyhow!("failed to open state file {}: {}", path.display(), e))?;
    parse_log_prefix(&content, &path.display().to_string(), report)
}

/// Parse a session's state log held in memory, as [`read_events`] parses
/// the file: the same header parse, sequence check and tail recovery, with
/// the truncated-tail warning suppressed. For a caller that already holds
/// the bytes it is about to push, such as the summary writer, so it never
/// reads the log a second time.
pub fn parse_state_log(bytes: &[u8]) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
    parse_state_log_and_tail(bytes).map(|(header, events, _)| (header, events))
}

/// [`parse_state_log`], and whether its last line isn't an event and was
/// dropped ([`LogBreak::TruncatedTail`]).
pub fn parse_state_log_and_tail(
    bytes: &[u8],
) -> anyhow::Result<(StateFileHeader, Vec<Event>, bool)> {
    let content = log_text(bytes)
        .map_err(|e| EngineError::StateFileCorrupted(format!("state log is not UTF-8: {}", e)))?;
    let prefix = parse_log_prefix(&content, "the state log", TailReport::Quiet)?;
    let dropped = prefix.stop == Some(LogBreak::TruncatedTail);
    let (header, events) = prefix.into_whole()?;
    Ok((header, events, dropped))
}

/// Parse a state file's header from bytes that start at the file's first
/// byte, as [`read_header`] parses the file: only the first line counts,
/// and it must be UTF-8, not blank, and a header no newer than this
/// reader. Whatever follows the first newline is not looked at, so the
/// bytes may be the first line alone or the whole log.
pub fn parse_header_bytes(bytes: &[u8]) -> anyhow::Result<StateFileHeader> {
    if bytes.is_empty() {
        return Err(EngineError::StateFileCorrupted("state file is empty".to_string()).into());
    }
    let first = match bytes.iter().position(|&b| b == b'\n') {
        Some(end) => &bytes[..end],
        None => bytes,
    };
    let first_line = std::str::from_utf8(first)
        .map_err(|e| anyhow::anyhow!("failed to read first line: {}", e))?;
    let trimmed = first_line.trim();
    if trimmed.is_empty() {
        return Err(
            EngineError::StateFileCorrupted("state file has empty first line".to_string()).into(),
        );
    }
    parse_header(trimmed)
}

/// [`parse_state_log`] with the truncated-final-line warning on stderr
/// naming `path`, exactly as [`read_events`] reads the file at `path`: for
/// the dashboard scan, which reads the bytes through the hardened read and
/// keeps `--once`'s stderr what it was.
#[doc(hidden)]
pub fn parse_state_log_at(
    bytes: &[u8],
    path: &Path,
) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
    let content = log_text(bytes).map_err(|e| {
        EngineError::StateFileCorrupted(format!("state log {} is not UTF-8: {}", path.display(), e))
    })?;
    parse_log_content(&content, &path.display().to_string(), TailReport::Warn)
}

/// Where a [`LogPrefix`] read stopped short of the end of its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogBreak {
    /// The final line isn't an event and was dropped: the tail recovery
    /// [`read_events`] applies, which keeps the log readable.
    TruncatedTail,
    /// A line before the last isn't an event. [`read_events`] refuses
    /// the whole log.
    MalformedEvent,
    /// An event's `seq` doesn't follow the one before it. [`read_events`]
    /// refuses the whole log.
    SequenceGap,
}

impl LogBreak {
    /// The break's stable code, as `koto session list --steps` reports it.
    pub fn code(self) -> &'static str {
        match self {
            LogBreak::TruncatedTail => "truncated_tail",
            LogBreak::MalformedEvent => "malformed_event",
            LogBreak::SequenceGap => "sequence_gap",
        }
    }
}

/// A log read as far as its events can be read: the header, every event
/// before the first line that can't be read, and where the read stopped.
///
/// [`read_events`] is this read with a stop that refuses the log turned
/// into its error, so the two never disagree about which events a log
/// holds.
#[derive(Debug)]
pub struct LogPrefix<H> {
    pub header: H,
    pub events: Vec<Event>,
    /// `None` when every line was read.
    pub stop: Option<LogBreak>,
    /// The error [`read_events`] returns for this log, set for every stop
    /// but [`LogBreak::TruncatedTail`].
    refusal: Option<anyhow::Error>,
}

impl<H> LogPrefix<H> {
    /// The header and events, or the error the whole-log read gives.
    fn into_whole(self) -> anyhow::Result<(H, Vec<Event>)> {
        match self.refusal {
            Some(err) => Err(err),
            None => Ok((self.header, self.events)),
        }
    }
}

/// Read the session log at `path` as far as its events can be read.
///
/// The file is opened as [`read_events`] opens it, and a header that can't
/// be read is the same error. Past the header, a line [`read_events`]
/// would refuse the log for ends the read instead: the events before it are
/// returned with the reason in [`LogPrefix::stop`]. A truncated final line
/// is dropped with the same warning on stderr.
pub fn read_events_prefix(path: &Path) -> anyhow::Result<LogPrefix<StateFileHeader>> {
    read_log_inner(path, TailReport::Warn)
}

/// The one parse of a log's text, shared by the file and in-memory readers.
/// `source` names the log in a warning.
fn parse_log_content<H: LogHeader>(
    content: &str,
    source: &str,
    report: TailReport,
) -> anyhow::Result<(H, Vec<Event>)> {
    parse_log_prefix(content, source, report)?.into_whole()
}

/// [`parse_log_content`], stopping at the first line it would refuse the
/// log for instead of failing: the events read so far, and why it stopped.
fn parse_log_prefix<H: LogHeader>(
    content: &str,
    source: &str,
    report: TailReport,
) -> anyhow::Result<LogPrefix<H>> {
    let mut lines: Vec<&str> = content.lines().collect();
    // Remove trailing empty lines
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }

    if lines.is_empty() {
        return Err(EngineError::StateFileCorrupted("state file is empty".to_string()).into());
    }

    // Parse header (first line)
    let header = parse_header(lines[0].trim())?;

    // Parse events (remaining lines)
    let event_lines = &lines[1..];
    let mut events = Vec::new();
    let mut expected_seq: u64 = 1;
    let mut stop = None;
    let mut refusal = None;

    for (i, line) in event_lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let is_last_line = i == event_lines.len() - 1;

        match serde_json::from_str::<Event>(trimmed) {
            Ok(event) => {
                if event.seq != expected_seq {
                    stop = Some(LogBreak::SequenceGap);
                    refusal = Some(
                        EngineError::StateFileCorrupted(format!(
                            "sequence gap at line {}: expected seq {}, got {}",
                            i + 2, // +2 because line 1 is header, line numbers are 1-indexed
                            expected_seq,
                            event.seq
                        ))
                        .into(),
                    );
                    break;
                }
                expected_seq = event.seq + 1;
                events.push(event);
            }
            Err(e) => {
                if is_last_line {
                    // Well-formed events merged onto one line by a writer
                    // that never wrote its newline (koto#419): read them
                    // as the events they are. The next append splits the
                    // line on disk.
                    if let Some(pieces) = split_concatenated(trimmed) {
                        let seqs: Vec<u64> = pieces.iter().map(|(_, e)| e.seq).collect();
                        if consecutive_from(&seqs, expected_seq) {
                            if report == TailReport::Warn {
                                eprintln!(
                                    "warning: final line in {} holds {} events written with no \
                                     newline between them (seq {}), reading them as separate \
                                     events; the next write to the session splits the line",
                                    source,
                                    seqs.len(),
                                    join_seqs(&seqs)
                                );
                            }
                            events.extend(pieces.into_iter().map(|(_, event)| event));
                            break;
                        }
                    }
                    // Truncated final line: recoverable. Return what we
                    // have, announcing it only when the caller asked.
                    if report == TailReport::Warn {
                        eprintln!(
                            "warning: truncated final line in {}, recovering: {}",
                            source, e
                        );
                    }
                    stop = Some(LogBreak::TruncatedTail);
                    break;
                } else {
                    // Non-final malformed line: corruption.
                    stop = Some(LogBreak::MalformedEvent);
                    refusal = Some(
                        EngineError::StateFileCorrupted(format!(
                            "malformed event on line {}: {}",
                            i + 2,
                            e
                        ))
                        .into(),
                    );
                    break;
                }
            }
        }
    }

    Ok(LogPrefix {
        header,
        events,
        stop,
        refusal,
    })
}

/// Derive the current state from an event log by replay.
///
/// Returns the `to` field of the last event whose type is `transitioned`,
/// `directed_transition`, or `rewound`. Returns `None` if no such event
/// exists.
pub fn derive_state_from_log(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::Transitioned { to, .. } => Some(to.clone()),
        EventPayload::DirectedTransition { to, .. } => Some(to.clone()),
        EventPayload::Rewound { to, .. } => Some(to.clone()),
        _ => None,
    })
}

/// Derive evidence for the current state from the event log.
///
/// Returns `evidence_submitted` events occurring after the most recent
/// state-changing event whose `to` field matches the current state.
/// State-changing events are: `transitioned`, `directed_transition`, `rewound`.
pub fn derive_evidence(events: &[Event]) -> Vec<&Event> {
    let current_state = match derive_state_from_log(events) {
        Some(s) => s,
        None => return Vec::new(),
    };

    // Find the most recent state-changing event whose `to` matches current state.
    let epoch_start_idx = events.iter().enumerate().rev().find_map(|(idx, e)| {
        let to = match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to),
            EventPayload::DirectedTransition { to, .. } => Some(to),
            EventPayload::Rewound { to, .. } => Some(to),
            _ => None,
        };
        if to.map(|t| t == &current_state).unwrap_or(false) {
            Some(idx)
        } else {
            None
        }
    });

    let start = match epoch_start_idx {
        Some(idx) => idx + 1,
        None => return Vec::new(),
    };

    events[start..]
        .iter()
        .filter(|e| matches!(&e.payload, EventPayload::EvidenceSubmitted { state, .. } if state == &current_state))
        .collect()
}

/// Derive decisions for the current state from the event log.
///
/// Returns `DecisionRecorded` events occurring after the most recent
/// state-changing event whose `to` field matches the current state.
/// State-changing events are: `transitioned`, `directed_transition`, `rewound`.
pub fn derive_decisions(events: &[Event]) -> Vec<&Event> {
    let current_state = match derive_state_from_log(events) {
        Some(s) => s,
        None => return Vec::new(),
    };

    // Find the most recent state-changing event whose `to` matches current state.
    let epoch_start_idx = events.iter().enumerate().rev().find_map(|(idx, e)| {
        let to = match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to),
            EventPayload::DirectedTransition { to, .. } => Some(to),
            EventPayload::Rewound { to, .. } => Some(to),
            _ => None,
        };
        if to.map(|t| t == &current_state).unwrap_or(false) {
            Some(idx)
        } else {
            None
        }
    });

    let start = match epoch_start_idx {
        Some(idx) => idx + 1,
        None => return Vec::new(),
    };

    events[start..]
        .iter()
        .filter(|e| matches!(&e.payload, EventPayload::DecisionRecorded { state, .. } if state == &current_state))
        .collect()
}

/// Derive gate overrides for the current state from the event log.
///
/// Returns `GateOverrideRecorded` events occurring after the most recent
/// state-changing event whose `to` field matches the current state.
/// State-changing events are: `transitioned`, `directed_transition`, `rewound`.
pub fn derive_overrides(events: &[Event]) -> Vec<&Event> {
    let current_state = match derive_state_from_log(events) {
        Some(s) => s,
        None => return Vec::new(),
    };

    // Find the most recent state-changing event whose `to` matches current state.
    let epoch_start_idx = events.iter().enumerate().rev().find_map(|(idx, e)| {
        let to = match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to),
            EventPayload::DirectedTransition { to, .. } => Some(to),
            EventPayload::Rewound { to, .. } => Some(to),
            _ => None,
        };
        if to.map(|t| t == &current_state).unwrap_or(false) {
            Some(idx)
        } else {
            None
        }
    });

    let start = match epoch_start_idx {
        Some(idx) => idx + 1,
        None => return Vec::new(),
    };

    events[start..]
        .iter()
        .filter(|e| matches!(&e.payload, EventPayload::GateOverrideRecorded { state, .. } if state == &current_state))
        .collect()
}

/// Derive all gate overrides from the event log, regardless of epoch.
///
/// Returns every `GateOverrideRecorded` event in the log.
pub fn derive_overrides_all(events: &[Event]) -> Vec<&Event> {
    events
        .iter()
        .filter(|e| matches!(&e.payload, EventPayload::GateOverrideRecorded { .. }))
        .collect()
}

/// Derive the most recent gate evaluation output for the named gate within the
/// current epoch.
///
/// Returns the `output` field from the most recent `GateEvaluated` event for
/// `gate` that falls after the epoch boundary for the current state. Returns
/// `None` if no such event exists.
pub fn derive_last_gate_evaluated(events: &[Event], gate: &str) -> Option<serde_json::Value> {
    let current_state = derive_state_from_log(events)?;

    // Find the most recent state-changing event whose `to` matches current state.
    let epoch_start_idx = events.iter().enumerate().rev().find_map(|(idx, e)| {
        let to = match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to),
            EventPayload::DirectedTransition { to, .. } => Some(to),
            EventPayload::Rewound { to, .. } => Some(to),
            _ => None,
        };
        if to.map(|t| t == &current_state).unwrap_or(false) {
            Some(idx)
        } else {
            None
        }
    })?;

    let start = epoch_start_idx + 1;

    events[start..].iter().rev().find_map(|e| {
        if let EventPayload::GateEvaluated {
            gate: g, output, ..
        } = &e.payload
        {
            if g == gate {
                return Some(output.clone());
            }
        }
        None
    })
}

/// Resolve a `template_path` recorded on a `WorkflowInitialized` event
/// against a session directory.
///
/// The inline (`--from-stdin`) path stores the compiled artifact *inside*
/// the session directory and records a **session-relative** `template_path`
/// (e.g. just `<sha256>.json`). The file-template (`--template <path>`)
/// path records an **absolute** `~/.cache/koto/<sha256>.json` path. This
/// helper is the single resolution seam: a relative path is joined against
/// `session_dir`; an absolute path passes through unchanged.
///
/// This mirrors the "absolute passes through" convention of
/// [`crate::engine::path_resolution::resolve_template_path`], but uses a
/// distinct resolution base — the session directory rather than the parent
/// source dir / submitter cwd — so the two resolvers stay independent.
///
/// An empty `template_path` (the unclaimed needs-agent placeholder) passes
/// through unchanged: callers detect and reject that case separately, and
/// joining it against the session dir would silently produce the session
/// directory itself.
///
/// One fallback: an absolute path that doesn't exist, whose file name is a
/// content hash (exactly 64 lowercase hex digits plus `.json`), resolves to
/// the file of that name in `session_dir` when one is there. That is how a
/// session imported from another host (`koto session import`) runs: its log
/// keeps the origin host's cache path byte for byte, and the import stores
/// the compiled template beside the log under its hash.
///
/// Only two places hold a compiled template: this machine's template cache
/// ([`in_template_cache`]), and the session's own directory under a
/// content-hash name. A relative path that isn't such a name, an absolute one
/// inside any session's folder ([`in_session_folder`]), and an existing file
/// anywhere else resolve to the empty string, which no reader can open. The
/// path of a file that doesn't exist here passes through, so a session of a
/// machine with another home still reads as one whose template this machine
/// lacks. The session's own copy may be a link to
/// a file elsewhere: someone on this machine made it, since koto writes only
/// plain files there. Every reader still verifies the bytes against the
/// header's `template_hash`.
#[doc(hidden)]
pub fn resolve_template_path_in_session(template_path: &str, session_dir: &Path) -> String {
    let caches = crate::koto_root::template_cache_dirs();
    resolve_template_path_with_caches(template_path, session_dir, &caches)
}

/// [`resolve_template_path_in_session`], for the caches given.
#[doc(hidden)]
pub fn resolve_template_path_with_caches(
    template_path: &str,
    session_dir: &Path,
    caches: &[PathBuf],
) -> String {
    if template_path.is_empty() {
        return String::new();
    }
    let path = Path::new(template_path);
    if !path.is_absolute() {
        return if is_content_hash_file_name(template_path) {
            session_dir.join(path).to_string_lossy().into_owned()
        } else {
            String::new()
        };
    }
    let elsewhere = path.exists() && !in_session_folder(path) && !in_one_of(path, caches);
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let own = session_dir.join(name);
        if is_content_hash_file_name(name)
            && (same_file(path, &own) || !path.exists() || elsewhere)
            && own.is_file()
        {
            return own.to_string_lossy().into_owned();
        }
    }
    if in_session_folder(path) || elsewhere {
        return String::new();
    }
    template_path.to_string()
}

/// What to do about a session whose log names a compiled template koto
/// doesn't read, for the end of the message that says so. The setting has to
/// come from the person's own memory of it, never from the path in the log.
pub const TEMPLATE_ELSEWHERE: &str =
    "If you started it on this machine with a different HOME, KOTO_HOME or XDG_CACHE_HOME than now, \
     set that one again. Otherwise leave this session as it is, start a new one for the work with \
     `koto init`, and check who can write to the store";

/// `recorded`, a compiled template path a log names, when koto may read a
/// template there with no session directory to resolve it against: an
/// absolute path outside every session's folder ([`in_session_folder`]) and
/// in this machine's template cache ([`in_template_cache`]).
pub fn usable_template_path(recorded: &str) -> Option<&str> {
    let path = Path::new(recorded);
    (path.is_absolute() && !in_session_folder(path) && in_template_cache(path)).then_some(recorded)
}

/// Whether the file `path` leads to is in a template cache of this machine's
/// ([`crate::koto_root::template_cache_dirs`]). koto writes every template
/// it compiles to one, so a log that names a file anywhere else names one
/// koto didn't put there.
fn in_template_cache(path: &Path) -> bool {
    in_one_of(path, &crate::koto_root::template_cache_dirs())
}

/// The rule of [`in_template_cache`], for the caches given.
#[doc(hidden)]
pub fn in_one_of(path: &Path, caches: &[PathBuf]) -> bool {
    caches.iter().any(|cache| is_inside_resolved(path, cache))
}

/// Whether the file `path` leads to, links followed, is in `folder`. A path
/// whose links don't end leads nowhere, so it isn't.
fn is_inside_resolved(path: &Path, folder: &Path) -> bool {
    match (without_links(path), without_links(folder)) {
        (Some(path), Some(folder)) => path.starts_with(folder),
        _ => false,
    }
}

/// The compiled template path a log's first `workflow_initialized` records,
/// when it is usable ([`usable_template_path`]). For readers of a child's
/// log, whose template is in the template cache; a session's own path goes
/// through [`resolve_template_path_in_session`].
pub fn recorded_template_path(events: &[Event]) -> Option<String> {
    let recorded = events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path),
        _ => None,
    })?;
    usable_template_path(recorded).map(str::to_string)
}

/// The directories koto builds or keeps a copy of a session in, beside the
/// sessions, by the start of their names.
const KEPT_COPY_PREFIXES: [&str; 7] = [
    ".import-",
    ".replace-",
    ".follow-",
    ".kept-follow",
    ".takeover-",
    ".kept-takeover-",
    ".migration-conflicts",
];

/// Whether `path` is inside a session's folder, or inside a directory koto
/// stages or keeps a copy of one in.
///
/// What a session's folder holds is that session's data, and under the cloud
/// backend it is a copy of the bucket's. So koto compiles and runs no
/// template from there on the strength of a recorded path, and points no
/// command's environment there. The one exception is a session's own
/// compiled template ([`resolve_template_path_in_session`]).
///
/// Everything under the koto root's `sessions` counts. A sessions directory
/// placed anywhere else is known by what it holds: a session's folder has
/// the log named after it.
///
/// The path is read as [`is_inside`] reads one. This says nothing about any
/// other folder: a recorded path may name one that exists on this machine,
/// such as a checkout, and koto uses it.
pub fn in_session_folder(path: &Path) -> bool {
    let sessions = crate::koto_root::koto_root().map(|root| root.join("sessions"));
    in_session_folder_under(path, sessions.as_deref())
}

fn in_session_folder_under(path: &Path, sessions: Option<&Path>) -> bool {
    !links_end(path)
        || sessions.is_some_and(|root| is_inside(path, root))
        || spellings(path)
            .iter()
            .any(|p| p.ancestors().any(is_session_folder))
}

/// Whether `path` is `folder` or inside it, however either is spelled: with
/// `.` and `..`, through a link, or in another letter case on a disk that
/// ignores case. Neither has to exist. A path that starts inside `folder` and
/// follows a link out of it still counts as inside, and so does one whose
/// links don't end, since where it leads can't be told.
#[doc(hidden)]
pub fn is_inside(path: &Path, folder: &Path) -> bool {
    let folders = spellings(folder);
    !links_end(path)
        || spellings(path).iter().any(|p| {
            folders.iter().any(|f| p.starts_with(f))
                || p.ancestors().any(|dir| same_file(dir, folder))
        })
}

/// `path` as written, and with its links followed when they end
/// ([`links_end`]). Neither has a `.` or `..`.
#[doc(hidden)]
pub fn spellings(path: &Path) -> Vec<PathBuf> {
    std::iter::once(without_dots(path))
        .chain(without_links(path))
        .collect()
}

/// Whether following the links in `path` comes to an end, within as many as
/// a system follows. A caller that refuses some folders refuses a path that
/// doesn't.
#[doc(hidden)]
pub fn links_end(path: &Path) -> bool {
    without_links(path).is_some()
}

/// `path` with every link in it followed, as far as it exists. A part that
/// doesn't exist can't be a link, so it is kept as written: unlike
/// `canonicalize`, this resolves the folder a file will be made in. `None`
/// when there are more links than a system follows.
fn without_links(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    /// As many links as a system follows before it calls them a loop.
    const LINKS: usize = 40;
    fn follow(from: PathBuf, path: &Path, links: &mut usize) -> Option<PathBuf> {
        let mut out = from;
        for part in path.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => {
                    let beside = out.clone();
                    out.push(other);
                    if let Ok(target) = std::fs::read_link(&out) {
                        *links += 1;
                        if *links > LINKS {
                            return None;
                        }
                        out = follow(beside, &target, links)?;
                    }
                }
            }
        }
        Some(out)
    }
    let from = match std::env::current_dir() {
        Ok(cwd) if path.is_relative() => cwd,
        _ => PathBuf::new(),
    };
    follow(from, path, &mut 0)
}

/// Whether both paths lead to one existing file or directory. The system
/// answers, so two spellings of one file are the same wherever it treats
/// them so.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        id(a).is_some_and(|found| id(b) == Some(found))
    }
    #[cfg(not(unix))]
    {
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        real(a).is_some_and(|found| real(b) == Some(found))
    }
}

/// `path` with its `.` and `..` components taken out, read as text. A
/// relative path is read from the current directory.
fn without_dots(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = match std::env::current_dir() {
        Ok(cwd) if path.is_relative() => cwd,
        _ => PathBuf::new(),
    };
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Whether `dir` is a session's folder: it holds the log named after it.
/// Beside such folders, a directory with a `ctx` store and no log is one
/// whose log is missing, and one koto keeps a copy in is known by its name.
fn is_session_folder(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if holds_own_log(dir) {
        return true;
    }
    let kept_copy = |name: &str| KEPT_COPY_PREFIXES.iter().any(|p| name.starts_with(p));
    // Looked at first: listing the folders beside `dir` costs the most, and
    // this runs for every folder above a path. The name is read in any letter
    // case here, and as the disk spells it below.
    let has_ctx = dir.join("ctx").is_dir();
    if !has_ctx && !kept_copy(&name.to_ascii_lowercase()) {
        return false;
    }
    let entries: Vec<PathBuf> = dir
        .parent()
        .and_then(|beside| std::fs::read_dir(beside).ok())
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    let on_disk = || {
        entries.iter().any(|e| {
            e.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(kept_copy)
                && same_file(e, dir)
        })
    };
    (has_ctx || kept_copy(name) || on_disk()) && entries.iter().any(|e| holds_own_log(e))
}

fn holds_own_log(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        // Any name, one koto doesn't give a session included.
        .is_some_and(|n| dir.join(format!("koto-{n}.state.jsonl")).exists())
}

/// Whether `name` is `<64 lowercase hex digits>.json`, the file name the
/// template cache gives a compiled template.
#[doc(hidden)]
pub fn is_content_hash_file_name(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(is_template_hash)
}

/// Whether `hash` has the form of a `template_hash`: exactly 64 lowercase
/// hex digits, the SHA-256 the template cache names files by. Anything that
/// turns a recorded hash into a file name checks this first.
#[doc(hidden)]
pub fn is_template_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Derive full machine state from header and event log.
///
/// Uses `derive_state_from_log` for the current state, and extracts
/// template info from the header and workflow_initialized event.
///
/// `session_dir` is the directory the session's state file lives in. A
/// session-relative `template_path` (used by the inline `--from-stdin`
/// path so the compiled artifact survives `~/.cache` eviction and session
/// relocation) is resolved against it here, once, so every reader inherits
/// an absolute, directly-readable path. Absolute `template_path` values
/// (the `--template <file>` path) pass through unchanged.
pub fn derive_machine_state(
    header: &StateFileHeader,
    events: &[Event],
    session_dir: &Path,
) -> Option<MachineState> {
    let current_state = derive_state_from_log(events)?;

    // Find the template_path from the workflow_initialized event.
    let template_path = events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path.clone()),
        _ => None,
    })?;

    let template_path = resolve_template_path_in_session(&template_path, session_dir);

    Some(MachineState {
        current_state,
        template_path,
        template_hash: header.template_hash.clone(),
    })
}

/// Check whether `state_name` is a terminal state in the compiled template at
/// `template_path`.
///
/// This is [`read_terminal_state`] with every refusal taken as `false`
/// (graceful degradation): a template that can't be read, isn't JSON, has no
/// `states` object, or doesn't declare `state_name` is not terminal. It is
/// the single implementation shared by the dashboard read seam and the
/// `/workflows` projection writer.
pub fn is_terminal_state(template_path: &str, state_name: &str) -> bool {
    read_terminal_state(template_path, state_name).unwrap_or(false)
}

/// Read whether `state_name` is a terminal state in the compiled template at
/// `template_path`, with the reason when the template can't answer.
///
/// The read is the hardened template read, [`ReadMode::Template`]: it
/// follows a symlink and checks no containment, never blocks on a FIFO, and
/// refuses a file over [`TEMPLATE_READ_CAP`]. It parses only
/// `states.<name>.terminal` and ignores every other field, so a template
/// written by a newer koto, with fields or gate types this reader doesn't
/// know, still answers. A state the template doesn't declare is `Ok(false)`.
///
/// [`ReadMode::Template`]: crate::fs_read::ReadMode::Template
/// [`TEMPLATE_READ_CAP`]: crate::source::TEMPLATE_READ_CAP
pub fn read_terminal_state(
    template_path: &str,
    state_name: &str,
) -> Result<bool, TemplateReadError> {
    let path = Path::new(template_path);
    let refused = |category| TemplateReadError {
        category,
        path: path.to_path_buf(),
    };
    let bytes = crate::fs_read::read_store_file(
        path,
        crate::source::TEMPLATE_READ_CAP,
        crate::fs_read::ReadMode::Template,
    )
    .map_err(|e| refused(template_read_category(&e)))?;
    let projection: TerminalProjection =
        serde_json::from_slice(&bytes).map_err(|_| refused(TemplateReadCategory::Malformed))?;
    Ok(projection
        .states
        .get(state_name)
        .is_some_and(|s| s.terminal))
}

/// The part of a compiled template [`read_terminal_state`] reads: each
/// state's `terminal` flag. Unknown fields are ignored at every level, and a
/// state without `terminal` is not terminal, since the compiler leaves it out
/// when it is false.
#[derive(serde::Deserialize)]
struct TerminalProjection {
    states: HashMap<String, StateTerminal>,
}

/// One state of a [`TerminalProjection`].
#[derive(serde::Deserialize)]
struct StateTerminal {
    #[serde(default)]
    terminal: bool,
}

/// Why [`read_terminal_state`] couldn't answer: a fixed category and the
/// template's path. It holds none of the template's bytes, and its `Display`
/// never carries a parser's or the OS's error text, which can quote them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{category}: {}", path.display())]
pub struct TemplateReadError {
    /// What went wrong.
    pub category: TemplateReadCategory,
    /// The compiled template's path.
    pub path: std::path::PathBuf,
}

/// The fixed categories a [`TemplateReadError`] falls in, each displayed as
/// a fixed string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateReadCategory {
    /// No file at the path.
    NotFound,
    /// The path isn't a regular file (a FIFO, a device, a directory).
    NotRegular,
    /// The template is larger than
    /// [`TEMPLATE_READ_CAP`](crate::source::TEMPLATE_READ_CAP).
    TooLarge,
    /// The OS refused to open the template.
    PermissionDenied,
    /// The template couldn't be read for another reason.
    Unreadable,
    /// The template isn't JSON, has no `states` object, or a state's
    /// `terminal` isn't a boolean.
    Malformed,
}

impl std::fmt::Display for TemplateReadCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "template not found",
            Self::NotRegular => "template is not a regular file",
            Self::TooLarge => "template is larger than 32 MiB",
            Self::PermissionDenied => "template is not readable: permission denied",
            Self::Unreadable => "template is unreadable",
            Self::Malformed => "template is malformed",
        })
    }
}

/// Sort a hardened template read's refusal into its category, by the rules
/// in [`crate::fs_read`]'s module docs. A template read checks no symlink
/// and no containment, so neither of those refusals comes back.
fn template_read_category(err: &std::io::Error) -> TemplateReadCategory {
    match err.kind() {
        std::io::ErrorKind::NotFound => TemplateReadCategory::NotFound,
        std::io::ErrorKind::InvalidInput => TemplateReadCategory::NotRegular,
        std::io::ErrorKind::InvalidData => TemplateReadCategory::TooLarge,
        std::io::ErrorKind::PermissionDenied => TemplateReadCategory::PermissionDenied,
        _ => TemplateReadCategory::Unreadable,
    }
}

/// Return true if `state` names a failure terminal, matching the dashboard's
/// `classify_status` rule: the state name contains "failed" or "error"
/// (case-insensitive). Shared by the dashboard read seam and the `/workflows`
/// projection writer so both classify failure identically.
pub fn is_failed_state(state: Option<&str>) -> bool {
    state
        .map(|s| {
            let lower = s.to_lowercase();
            lower.contains("failed") || lower.contains("error")
        })
        .unwrap_or(false)
}

/// Derive per-state visit counts from the event log.
///
/// Counts the number of times each state has been entered via Transitioned,
/// DirectedTransition, or Rewound events. Returns a map from state name to
/// visit count.
pub fn derive_visit_counts(events: &[Event]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for event in events {
        let target = match &event.payload {
            EventPayload::Transitioned { to, .. } => Some(to.as_str()),
            EventPayload::DirectedTransition { to, .. } => Some(to.as_str()),
            EventPayload::Rewound { to, .. } => Some(to.as_str()),
            _ => None,
        };
        if let Some(state_name) = target {
            *counts.entry(state_name.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

/// Which state-entry events close a scan window.
///
/// Two questions read the log backwards from an entry into the current phase,
/// and they no longer want the same entry. See [`epoch_slice`] and
/// [`delivery_window`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Boundary {
    /// Every entry naming the phase, a self-entry included.
    AnyEntry,
    /// Entries that mean the agent arrived rather than looped: a transition from
    /// a different phase, and every rewind. A rewind counts however it records
    /// its source, because it is an instruction to redo rather than continue.
    ArrivalFromElsewhere,
}

impl Boundary {
    /// Whether an entry whose source phase equals its target opens a window.
    ///
    /// Written as an exhaustive match rather than an equality test so that
    /// adding a variant fails to compile here -- at the one place that names the
    /// decision -- instead of silently defaulting at the two call sites inside
    /// the scan.
    fn opens_on_self_entry(self) -> bool {
        match self {
            Boundary::AnyEntry => true,
            Boundary::ArrivalFromElsewhere => false,
        }
    }
}

/// The events since the workflow last entered `current_state` under `boundary`.
///
/// State-entry events are `Transitioned`, `DirectedTransition`, and `Rewound`.
/// Under [`Boundary::AnyEntry`] every one of them naming the phase closes the
/// window. Under [`Boundary::ArrivalFromElsewhere`] a transition whose source
/// phase equals its target does not: the agent did not arrive anywhere, it went
/// around a loop it was already in.
///
/// **The rewind arm deliberately does not bind `from`.** A rewind opens both
/// windows whatever phases it records, and not reading the field is what keeps
/// the delivery answer from coming to depend on how `koto rewind` chooses its
/// destination.
///
/// **`current_state` must be the phase the workflow currently occupies.** The
/// returned slice runs from the last qualifying entry event to the end of the
/// log, and nothing truncates it at the departure -- there is nothing to
/// truncate when the phase is the current one. Ask about a phase the workflow
/// has since left and the slice will span everything that happened after it,
/// which answers a different question than the caller meant.
///
/// With no qualifying entry event, every event is in scope. Under either
/// boundary that arm is unreachable for a log `koto init` produced: init always
/// appends `Transitioned { from: None, to: <initial> }`, and a `None` source
/// opens under both -- `AnyEntry` never looks at the source, and
/// `ArrivalFromElsewhere` reads `None` as "not from this phase". The arm exists
/// for synthetic and truncated logs, and under `ArrivalFromElsewhere` it is the
/// one place this boundary's failure direction inverts: a log whose only entries
/// naming the phase are self-entries falls through here and can be answered by a
/// record from an earlier visit, suppressing where `AnyEntry` would deliver.
///
/// Only inspects `.payload` and position within `events`; `.seq`,
/// `.timestamp`, `.event_type`, and `.idempotency_hash` never factor in. The
/// directed-transition path relies on this precisely: it builds its
/// post-append event list in memory from the payload it just appended,
/// without re-reading the log, and a caller-constructed `Event` with
/// placeholder metadata is exactly as valid an input here as one read back
/// from disk.
///
/// Inside `.payload`, `to` is read on all three entry variants and `from` on
/// two. `Transitioned.from` is an `Option<String>` and the other two are plain
/// `String`s, so the `Transitioned` arm compares through `as_deref()`; an absent
/// source reads as "not from this phase" and opens the window, which is both
/// what initialization needs and the safe direction for a log written before the
/// field existed.
fn entry_slice<'a>(events: &'a [Event], current_state: &str, boundary: Boundary) -> &'a [Event] {
    match entry_index(events, current_state, boundary) {
        Some(idx) => &events[idx + 1..],
        None => events,
    }
}

/// Index of the entry event that opens [`entry_slice`]'s window, or `None`
/// when no entry event names `current_state`. The one scan both the slice
/// and [`any_entry_index`] read, so the two can't disagree.
fn entry_index(events: &[Event], current_state: &str, boundary: Boundary) -> Option<usize> {
    events.iter().enumerate().rev().find_map(|(idx, e)| {
        if opens_window(&e.payload, current_state, boundary) {
            Some(idx)
        } else {
            None
        }
    })
}

/// Whether `payload` is an entry into `current_state` that opens a window
/// under `boundary`: the one predicate [`entry_index`] and [`visit_start`]
/// both apply.
fn opens_window(payload: &EventPayload, current_state: &str, boundary: Boundary) -> bool {
    match payload {
        EventPayload::Transitioned { from, to, .. } => {
            to == current_state
                && (boundary.opens_on_self_entry() || from.as_deref() != Some(current_state))
        }
        EventPayload::DirectedTransition { from, to, .. } => {
            to == current_state && (boundary.opens_on_self_entry() || from != current_state)
        }
        EventPayload::Rewound { to, .. } => to == current_state,
        _ => false,
    }
}

/// The state a state-entry event enters, or `None` for any other event.
#[doc(hidden)]
pub fn entered_state(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::Transitioned { to, .. }
        | EventPayload::DirectedTransition { to, .. }
        | EventPayload::Rewound { to, .. } => Some(to.as_str()),
        _ => None,
    }
}

/// Whether `payload` opens a visit: a state entry that is an arrival (a
/// first entry, a transition or directed transition from a different state,
/// or any rewind). A transition from a state to itself stays in its visit.
#[doc(hidden)]
pub fn opens_visit(payload: &EventPayload) -> bool {
    entered_state(payload)
        .is_some_and(|to| opens_window(payload, to, Boundary::ArrivalFromElsewhere))
}

/// Whether a raw log line can be a state entry, without parsing it.
///
/// [`Event`] serializes `seq`, `timestamp`, then `type`, so the type word
/// sits a few dozen bytes in, and reading it there keeps a long visit's
/// lines (a failed check's logged streams run to kilobytes) from being
/// searched end to end. A line laid out any other way falls back to
/// searching all of it for an entry's type word. Either way a `true` is only
/// a candidate: the caller parses the line.
#[doc(hidden)]
pub fn may_be_entry(line: &str) -> bool {
    const ENTRY_TYPES: [&[u8]; 3] = [b"transitioned\"", b"directed_transition\"", b"rewound\""];
    const TYPE_KEY: &[u8] = b"\"type\":\"";
    let bytes = line.as_bytes();
    // Fast path: relies on `impl Serialize for Event` writing `seq`, then
    // `timestamp`, then `type`, so the first `"type":"` within the head is
    // the event's own. Reorder that serializer and this must change with it.
    let head = &bytes[..bytes.len().min(96)];
    if let Some(at) = head.windows(TYPE_KEY.len()).position(|w| w == TYPE_KEY) {
        let word = &bytes[at + TYPE_KEY.len()..];
        return ENTRY_TYPES.iter().any(|t| word.starts_with(t));
    }
    line.contains("\"transitioned\"")
        || line.contains("\"directed_transition\"")
        || line.contains("\"rewound\"")
}

/// The `seq` of the event that opened the visit a session's log ends in,
/// read from the log's raw bytes (header line included).
///
/// A visit runs from an arrival in a state -- its first entry, an arrival
/// from a different state, or any rewind -- until the session next arrives
/// somewhere. A transition from a state to itself stays in the visit. This
/// is [`arrival_index`]'s boundary, the one `visit_attempt` and the
/// delivery window cut at, applied to the state the log's last entry names,
/// so the two can't drift.
///
/// Scans backwards from the end and parses only lines that can be a state
/// entry, so the work is bounded by the length of the current visit, not
/// the log. `None` when the log holds no state entry. A line that doesn't
/// parse is skipped, as [`read_events`] skips it.
#[doc(hidden)]
pub fn visit_start(log: &str) -> Option<u64> {
    current_visit(log).map(|(_, seq)| seq)
}

/// [`visit_start`], together with the state the log ends in (the state its
/// last state entry names, as [`derive_state_from_log`] reads it), both
/// from one scan of the same bytes.
#[doc(hidden)]
pub fn current_visit(log: &str) -> Option<(String, u64)> {
    let mut current: Option<String> = None;
    for line in log.lines().rev() {
        if !may_be_entry(line) {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Event>(line.trim()) else {
            continue;
        };
        let Some(to) = entered_state(&event.payload) else {
            continue;
        };
        let state = current.get_or_insert_with(|| to.to_string());
        if opens_window(&event.payload, state, Boundary::ArrivalFromElsewhere) {
            return current.map(|state| (state, event.seq));
        }
    }
    None
}

/// The highest `seq` in a session's log, read from its raw bytes (header
/// line included): the `seq` of the last non-empty line that parses as a
/// JSON object with an unsigned `seq`. Appends take strictly increasing
/// seqs, so the last event holds the highest. Lines that don't parse that
/// way, such as a partial last write, are passed over. This is a cheaper
/// reading than [`read_events`] and doesn't promise to agree with it on a
/// damaged log. `None` when no line carries a `seq`.
#[doc(hidden)]
pub fn last_seq(log: &str) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Seq {
        seq: u64,
    }
    log.lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| serde_json::from_str::<Seq>(line.trim()).ok())
        .map(|s| s.seq)
}

/// Index of the event that began `current_state`'s current epoch: the last
/// state-entry event naming it, a self-entry included. The
/// [`Boundary::AnyEntry`] boundary [`epoch_slice`] cuts at, exposed as a
/// position so the decider's visit key (`visit_seq`) comes from the same
/// rule rather than a second copy of it.
///
/// Like [`entry_slice`], only meaningful when `current_state` is the phase
/// the workflow currently occupies; `engine::decider::visit_start_index`
/// checks that before calling.
#[doc(hidden)]
pub fn any_entry_index(events: &[Event], current_state: &str) -> Option<usize> {
    entry_index(events, current_state, Boundary::AnyEntry)
}

/// Index of the event that opened `current_state`'s current visit: the last
/// arrival from a different state, or rewind, naming it. A self-transition
/// doesn't open one. The [`Boundary::ArrivalFromElsewhere`] boundary
/// [`delivery_window`] and the `visit_attempt` stamp cut at, exposed so a
/// decider check's `visit_seq` comes from the same rule.
#[doc(hidden)]
pub fn arrival_index(events: &[Event], current_state: &str) -> Option<usize> {
    entry_index(events, current_state, Boundary::ArrivalFromElsewhere)
}

/// The events since the workflow last entered `current_state` at all -- the
/// phase's current epoch.
///
/// Every state-entry event naming the phase closes the epoch, a self-transition
/// included -- see [`entry_slice`] for the mechanism. This is the boundary the
/// gate-blocked classification reads, and it is unchanged from the one koto has
/// always used.
///
/// **Widening it to match [`delivery_window`] breaks the dashboard, silently.**
/// The predicate built on this slice takes the *latest* gate evaluation inside
/// it, so a wider window changes the answer whenever the narrow epoch holds no
/// gate evaluation and the wider one does -- every tick after a self-entry until
/// a fresh evaluation lands. A gate that failed before a loop's last lap would
/// keep the blocked badge on. Nothing in the repo exercises that predicate
/// directly except the one unit test that asserts both boundaries against a
/// single log.
#[doc(hidden)]
pub fn epoch_slice<'a>(events: &'a [Event], current_state: &str) -> &'a [Event] {
    entry_slice(events, current_state, Boundary::AnyEntry)
}

/// The events since the workflow last arrived at `current_state` from somewhere
/// else -- the phase's current delivery window.
///
/// A transition from the phase to itself does not open one -- see
/// [`entry_slice`] for the mechanism -- so a delivery recorded before a
/// self-transition still counts after it and an agent going around a loop is not
/// re-sent instructions it already holds. Any rewind does open one: a rewind is
/// an instruction to redo the work rather than to continue it, and the agent it
/// addresses needs the procedure again.
#[doc(hidden)]
pub fn delivery_window<'a>(events: &'a [Event], current_state: &str) -> &'a [Event] {
    entry_slice(events, current_state, Boundary::ArrivalFromElsewhere)
}

/// Whether the most recent gate evaluation in `current_state`'s current epoch
/// did not pass -- the epoch-scoped half of the dashboard's blocked
/// classification.
///
/// The epoch is [`epoch_slice`]'s -- the events after the last transition,
/// directed transition or rewind into `current_state`, a self-transition
/// included. Within it, the latest `GateEvaluated` decides. Returns `false` when
/// the current epoch has no gate evaluation. Callers combine this with a
/// non-terminal check to get "blocked": the dashboard read seam (`read_session`)
/// and the `/workflows` projection writer both call this so they classify a
/// blocked session identically (no drift).
///
/// This boundary is *not* the delivery window. A self-transition closes the
/// epoch, so a gate verdict from before a loop's last lap drops out of scope and
/// the blocked badge clears; it does not close the delivery window, so an agent
/// looping in one phase is not re-sent instructions it holds. The two are
/// separate answers to separate questions and a change to one must not move the
/// other.
pub fn latest_epoch_gate_failed(events: &[Event], current_state: &str) -> bool {
    latest_epoch_gate(events, current_state).is_some_and(|(_, passed)| !passed)
}

/// The most recent gate evaluated in `current_state`'s current epoch: its
/// name and whether it passed, or `None` when the epoch holds no gate
/// evaluation.
///
/// This is the read [`latest_epoch_gate_failed`] is built on, so a caller
/// that names the gate a session is blocked on names the same gate the
/// blocked classification decided on.
pub fn latest_epoch_gate(events: &[Event], current_state: &str) -> Option<(String, bool)> {
    epoch_slice(events, current_state)
        .iter()
        .rev()
        .find_map(|e| {
            if let EventPayload::GateEvaluated { gate, outcome, .. } = &e.payload {
                Some((gate.clone(), outcome == "passed"))
            } else {
                None
            }
        })
}

/// Whether `current_state`'s instructions have already been delivered to a
/// caller inside the phase's current delivery window.
///
/// Called from both `koto next` response-construction sites in
/// `src/cli/mod.rs` -- the natural-advancement path and the directed-
/// transition path -- through the shared
/// [`crate::cli::next_types::NextResponse::with_details_suppressed_unless_full`]
/// combinator, so the two cannot disagree about when a phase has already
/// delivered.
///
/// The window is [`delivery_window`]'s. The same precondition applies as for the
/// epoch: `current_state` is the phase the workflow currently occupies.
///
/// The question asked inside the window is unchanged -- has a delivery been
/// *recorded*? A rule keyed on the shape of the entry event instead would
/// suppress on a self-entry whose window holds no record at all, which is
/// reachable when a crash lands between printing a response and appending its
/// record, and would leave that agent with no lap that ever hands the procedure
/// back.
///
/// The record is matched on the phase it names as well as on its position in
/// the slice. Position alone would be enough for the ordinary case, where the
/// only records after the entry event belong to the phase just entered. The
/// name check answers the cases where that does not hold: a record for another
/// phase landing inside this window, and the fallback where no entry event
/// names the phase and the slice is the whole log. It also errs in the safe
/// direction -- a record naming the wrong phase reads as "not delivered" and
/// koto delivers again, the same direction the design accepts for a crash
/// between printing a response and appending its record.
///
/// Takes a plain event slice and touches no backend, so a caller that has the
/// events in memory does not pay a read to ask.
///
/// Only a record of a response that carried the details counts: one whose
/// `details_included` is `true`, or absent, as on every record written
/// before the field existed (koto then appended the record only for such a
/// response). A record of a response whose details were suppressed says the
/// directive was printed, not that the details were.
pub fn instructions_delivered_this_window(events: &[Event], current_state: &str) -> bool {
    delivery_window(events, current_state).iter().any(|e| {
        matches!(
            &e.payload,
            EventPayload::InstructionsDelivered { state, details_included }
                if state == current_state && details_included.unwrap_or(true)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{Event, EventPayload, StateFileHeader};
    use std::collections::HashMap;

    fn make_header() -> StateFileHeader {
        StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "test-wf".to_string(),
            template_hash: "deadbeef".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            respawn_generation: None,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
        }
    }

    fn make_event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    // -----------------------------------------------------------------------
    // derive_state_from_log
    // -----------------------------------------------------------------------

    #[test]
    fn derive_state_from_log_with_transitioned() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("gather".to_string()),
                    to: "analyze".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
        ];
        assert_eq!(derive_state_from_log(&events), Some("analyze".to_string()));
    }

    #[test]
    fn derive_state_from_log_with_rewound() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("gather".to_string()),
                    to: "analyze".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                4,
                EventPayload::Rewound {
                    from: "analyze".to_string(),
                    to: "gather".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];
        assert_eq!(derive_state_from_log(&events), Some("gather".to_string()));
    }

    #[test]
    fn derive_state_from_log_empty() {
        assert_eq!(derive_state_from_log(&[]), None);
    }

    #[test]
    fn derive_state_from_log_only_init() {
        let events = vec![make_event(
            1,
            EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: HashMap::new(),
                spawn_entry: None,
                machine: None,
            },
        )];
        assert_eq!(derive_state_from_log(&events), None);
    }

    // -----------------------------------------------------------------------
    // derive_evidence
    // -----------------------------------------------------------------------

    #[test]
    fn derive_evidence_returns_only_current_epoch() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("file".to_string(), serde_json::json!("old.txt"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
            make_event(
                4,
                EventPayload::Transitioned {
                    from: Some("gather".to_string()),
                    to: "analyze".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                5,
                EventPayload::Rewound {
                    from: "analyze".to_string(),
                    to: "gather".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
            // New evidence after rewind
            make_event(
                6,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("file".to_string(), serde_json::json!("new.txt"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
        ];

        let evidence = derive_evidence(&events);
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].seq, 6);
    }

    #[test]
    fn derive_evidence_rewind_clears_prior_evidence() {
        // Arrive at gather, submit evidence, transition, rewind to gather.
        // Old evidence should be gone (epoch boundary resets).
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("data".to_string(), serde_json::json!("stale"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
            make_event(
                4,
                EventPayload::Transitioned {
                    from: Some("gather".to_string()),
                    to: "analyze".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                5,
                EventPayload::Rewound {
                    from: "analyze".to_string(),
                    to: "gather".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];

        let evidence = derive_evidence(&events);
        assert!(
            evidence.is_empty(),
            "rewind should clear prior evidence (epoch boundary)"
        );
    }

    // -----------------------------------------------------------------------
    // derive_machine_state
    // -----------------------------------------------------------------------

    #[test]
    fn derive_machine_state_from_header_and_events() {
        let header = make_header();
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
        ];

        // An absolute template_path (the --template <file> path) must
        // pass through derive_machine_state unchanged regardless of the
        // session dir supplied.
        let ms = derive_machine_state(&header, &events, Path::new("/sessions/test-wf")).unwrap();
        assert_eq!(ms.current_state, "gather");
        assert_eq!(ms.template_path, "/cache/abc.json");
        assert_eq!(ms.template_hash, "deadbeef");
    }

    #[test]
    fn derive_machine_state_resolves_relative_path_against_session_dir() {
        let header = make_header();
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    // A session-relative path (the --from-stdin path): just
                    // the content-addressed filename, no directory.
                    template_path:
                        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.json"
                            .to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
        ];

        let session_dir = Path::new("/home/x/.koto/sessions/test-wf");
        let ms = derive_machine_state(&header, &events, session_dir).unwrap();
        assert_eq!(
            ms.template_path,
            "/home/x/.koto/sessions/test-wf/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.json",
            "a relative template_path must be joined against the session dir"
        );
    }

    #[test]
    fn derive_machine_state_passes_empty_template_path_through() {
        // The unclaimed needs-agent placeholder records an empty
        // template_path; it must not be joined against the session dir
        // (which would silently yield the session directory itself).
        let header = make_header();
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: String::new(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
        ];
        let ms = derive_machine_state(&header, &events, Path::new("/sessions/test-wf")).unwrap();
        assert_eq!(ms.template_path, "");
    }

    #[test]
    fn a_template_hash_is_exactly_64_lowercase_hex_digits() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(is_template_hash(hash));
        assert!(!is_template_hash(""));
        assert!(!is_template_hash(&hash[1..]));
        assert!(!is_template_hash(&format!("{}0", hash)));
        assert!(!is_template_hash(&hash.to_uppercase()));
        assert!(!is_template_hash(&format!("../{}", &hash[3..])));
        assert!(!is_template_hash(&format!("{}g", &hash[1..])));
    }

    #[test]
    fn derive_machine_state_returns_none_for_empty() {
        let header = make_header();
        assert!(derive_machine_state(&header, &[], Path::new("/sessions/test-wf")).is_none());
    }

    #[test]
    fn derive_machine_state_returns_none_without_state_change() {
        let header = make_header();
        let events = vec![make_event(
            1,
            EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: HashMap::new(),
                spawn_entry: None,
                machine: None,
            },
        )];
        // Only init event, no transitioned -- no current state derivable
        assert!(derive_machine_state(&header, &events, Path::new("/sessions/test-wf")).is_none());
    }

    // -----------------------------------------------------------------------
    // derive_decisions
    // -----------------------------------------------------------------------

    #[test]
    fn derive_decisions_returns_only_current_epoch() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "implementation".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::DecisionRecorded {
                    state: "implementation".to_string(),
                    decision: serde_json::json!({
                        "choice": "Use retry",
                        "rationale": "No batch endpoint"
                    }),
                },
            ),
            make_event(
                4,
                EventPayload::DecisionRecorded {
                    state: "implementation".to_string(),
                    decision: serde_json::json!({
                        "choice": "Skip migration",
                        "rationale": "Data volume too small"
                    }),
                },
            ),
        ];

        let decisions = derive_decisions(&events);
        assert_eq!(decisions.len(), 2);
        assert_eq!(decisions[0].seq, 3);
        assert_eq!(decisions[1].seq, 4);
    }

    #[test]
    fn derive_decisions_empty_after_rewind() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "implementation".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::DecisionRecorded {
                    state: "implementation".to_string(),
                    decision: serde_json::json!({
                        "choice": "Use retry",
                        "rationale": "No batch endpoint"
                    }),
                },
            ),
            make_event(
                4,
                EventPayload::Transitioned {
                    from: Some("implementation".to_string()),
                    to: "review".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                5,
                EventPayload::Rewound {
                    from: "review".to_string(),
                    to: "implementation".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];

        let decisions = derive_decisions(&events);
        assert!(
            decisions.is_empty(),
            "rewind should clear prior decisions (epoch boundary)"
        );
    }

    #[test]
    fn derive_decisions_ignores_other_state_decisions() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "implementation".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            // A decision tagged with a different state name should be ignored.
            make_event(
                3,
                EventPayload::DecisionRecorded {
                    state: "analysis".to_string(),
                    decision: serde_json::json!({
                        "choice": "Wrong state",
                        "rationale": "Should not appear"
                    }),
                },
            ),
            make_event(
                4,
                EventPayload::DecisionRecorded {
                    state: "implementation".to_string(),
                    decision: serde_json::json!({
                        "choice": "Correct state",
                        "rationale": "Should appear"
                    }),
                },
            ),
        ];

        let decisions = derive_decisions(&events);
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].seq, 4);
    }

    // -----------------------------------------------------------------------
    // derive_overrides
    // -----------------------------------------------------------------------

    fn make_override_event(seq: u64, state: &str, gate: &str) -> Event {
        make_event(
            seq,
            EventPayload::GateOverrideRecorded {
                state: state.to_string(),
                gate: gate.to_string(),
                rationale: "test rationale".to_string(),
                override_applied: serde_json::json!({"exit_code": 0, "error": ""}),
                actual_output: serde_json::json!({"exit_code": 1, "error": "failed"}),
                timestamp: "2026-04-01T00:00:00Z".to_string(),
                decision: None,
            },
        )
    }

    fn make_gate_evaluated_event(
        seq: u64,
        state: &str,
        gate: &str,
        output: serde_json::Value,
    ) -> Event {
        make_event(
            seq,
            EventPayload::GateEvaluated {
                state: state.to_string(),
                gate: gate.to_string(),
                output,
                outcome: "failed".to_string(),
                timestamp: "2026-04-01T00:00:00Z".to_string(),
                check: Default::default(),
                streams: None,
                poll: None,
            },
        )
    }

    #[test]
    fn derive_overrides_no_state_change_returns_empty() {
        // Event log contains only GateOverrideRecorded events with no preceding state-changing
        // event. derive_state_from_log returns None, so derive_overrides returns an empty Vec
        // because no epoch boundary can be established.
        let events = vec![
            make_override_event(1, "review", "ci-passes"),
            make_override_event(2, "review", "lint-passes"),
        ];

        let overrides = derive_overrides(&events);
        assert_eq!(overrides.len(), 0);
    }

    #[test]
    fn derive_overrides_after_transitioned_returns_epoch_overrides() {
        // Transitioned to current state, then GateOverrideRecorded events.
        // derive_overrides returns only the events after the transition.
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(2, "review", "ci-passes"),
            make_override_event(3, "review", "lint-passes"),
        ];

        let overrides = derive_overrides(&events);
        assert_eq!(overrides.len(), 2);
        assert_eq!(overrides[0].seq, 2);
        assert_eq!(overrides[1].seq, 3);
    }

    #[test]
    fn derive_overrides_after_rewound_resets_epoch() {
        // Rewound to current state; overrides after the rewind are returned.
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(2, "review", "ci-passes"),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("review".to_string()),
                    to: "deploy".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                4,
                EventPayload::Rewound {
                    from: "deploy".to_string(),
                    to: "review".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
            make_override_event(5, "review", "ci-passes"),
        ];

        let overrides = derive_overrides(&events);
        // Only the override after the rewind should be returned.
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].seq, 5);
    }

    #[test]
    fn derive_overrides_to_field_match_required() {
        // Transitioned to other_state, then some overrides, then Transitioned to current_state,
        // then more overrides. derive_overrides returns only the overrides after the second transition.
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "other_state".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(2, "other_state", "some-gate"),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("other_state".to_string()),
                    to: "review".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(4, "review", "ci-passes"),
            make_override_event(5, "review", "lint-passes"),
        ];

        let overrides = derive_overrides(&events);
        // Only overrides after the transition to "review" should be returned.
        assert_eq!(overrides.len(), 2);
        assert_eq!(overrides[0].seq, 4);
        assert_eq!(overrides[1].seq, 5);
    }

    #[test]
    fn derive_overrides_state_field_mismatch_excluded() {
        // A GateOverrideRecorded event whose state field does not match the
        // current state must be excluded, even when it falls after the epoch
        // boundary. This mirrors the guard applied by derive_decisions and
        // derive_evidence.
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            // Mismatched state field: should be excluded.
            make_override_event(2, "other_state", "ci-passes"),
            // Correct state field: should be included.
            make_override_event(3, "review", "lint-passes"),
        ];

        let overrides = derive_overrides(&events);
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].seq, 3);
    }

    // -----------------------------------------------------------------------
    // derive_overrides_all
    // -----------------------------------------------------------------------

    #[test]
    fn derive_overrides_all_returns_across_epoch_boundaries() {
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(2, "review", "ci-passes"),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("review".to_string()),
                    to: "deploy".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_override_event(4, "deploy", "smoke-test"),
            make_event(
                5,
                EventPayload::Rewound {
                    from: "deploy".to_string(),
                    to: "review".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
            make_override_event(6, "review", "lint-passes"),
        ];

        let all_overrides = derive_overrides_all(&events);
        assert_eq!(all_overrides.len(), 3);
        assert_eq!(all_overrides[0].seq, 2);
        assert_eq!(all_overrides[1].seq, 4);
        assert_eq!(all_overrides[2].seq, 6);
    }

    // -----------------------------------------------------------------------
    // derive_last_gate_evaluated
    // -----------------------------------------------------------------------

    #[test]
    fn derive_last_gate_evaluated_returns_most_recent_in_epoch() {
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_gate_evaluated_event(
                2,
                "review",
                "ci-passes",
                serde_json::json!({"exit_code": 1, "error": "timeout"}),
            ),
            make_gate_evaluated_event(
                3,
                "review",
                "ci-passes",
                serde_json::json!({"exit_code": 0, "error": ""}),
            ),
        ];

        let output = derive_last_gate_evaluated(&events, "ci-passes");
        assert!(output.is_some());
        let val = output.unwrap();
        assert_eq!(val["exit_code"], serde_json::json!(0));
    }

    #[test]
    fn derive_last_gate_evaluated_returns_none_when_no_event() {
        let events = vec![make_event(
            1,
            EventPayload::Transitioned {
                from: None,
                to: "review".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
        )];

        let output = derive_last_gate_evaluated(&events, "ci-passes");
        assert!(output.is_none());
    }

    #[test]
    fn derive_last_gate_evaluated_epoch_scoped() {
        // GateEvaluated before the epoch boundary should not be returned.
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_gate_evaluated_event(
                2,
                "review",
                "ci-passes",
                serde_json::json!({"exit_code": 1, "error": "old failure"}),
            ),
            make_event(
                3,
                EventPayload::Transitioned {
                    from: Some("review".to_string()),
                    to: "deploy".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                4,
                EventPayload::Rewound {
                    from: "deploy".to_string(),
                    to: "review".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];

        // After rewinding to "review", the GateEvaluated event before the rewind is out of epoch.
        let output = derive_last_gate_evaluated(&events, "ci-passes");
        assert!(
            output.is_none(),
            "GateEvaluated before epoch boundary should not be returned"
        );
    }

    // -----------------------------------------------------------------------
    // derive_visit_counts
    // -----------------------------------------------------------------------

    #[test]
    fn derive_visit_counts_empty_events() {
        let counts = derive_visit_counts(&[]);
        assert!(counts.is_empty());
    }

    #[test]
    fn derive_visit_counts_single_transitioned() {
        let events = vec![make_event(
            1,
            EventPayload::Transitioned {
                from: None,
                to: "gather".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
        )];
        let counts = derive_visit_counts(&events);
        assert_eq!(counts.len(), 1);
        assert_eq!(counts["gather"], 1);
    }

    #[test]
    fn derive_visit_counts_multiple_visits_same_state() {
        let events = vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: Some("gather".to_string()),
                    to: "analyze".to_string(),
                    condition_type: "gate".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::Rewound {
                    from: "analyze".to_string(),
                    to: "gather".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];
        let counts = derive_visit_counts(&events);
        assert_eq!(counts["gather"], 2);
        assert_eq!(counts["analyze"], 1);
    }

    #[test]
    fn derive_visit_counts_directed_transition() {
        let events = vec![make_event(
            1,
            EventPayload::DirectedTransition {
                from: "plan".to_string(),
                to: "implement".to_string(),
                rationale: None,
                decision: None,
            },
        )];
        let counts = derive_visit_counts(&events);
        assert_eq!(counts.len(), 1);
        assert_eq!(counts["implement"], 1);
    }

    #[test]
    fn derive_visit_counts_rewound() {
        let events = vec![make_event(
            1,
            EventPayload::Rewound {
                from: "analyze".to_string(),
                to: "gather".to_string(),
                rationale: None,
                opens_epoch: None,
            },
        )];
        let counts = derive_visit_counts(&events);
        assert_eq!(counts.len(), 1);
        assert_eq!(counts["gather"], 1);
    }

    #[test]
    fn derive_visit_counts_mixed_event_types() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::Transitioned {
                    from: None,
                    to: "gather".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                3,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: HashMap::new(),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
            make_event(
                4,
                EventPayload::DirectedTransition {
                    from: "gather".to_string(),
                    to: "analyze".to_string(),
                    rationale: None,
                    decision: None,
                },
            ),
            make_event(
                5,
                EventPayload::DecisionRecorded {
                    state: "analyze".to_string(),
                    decision: serde_json::json!({"choice": "A"}),
                },
            ),
            make_event(
                6,
                EventPayload::Rewound {
                    from: "analyze".to_string(),
                    to: "gather".to_string(),
                    rationale: None,
                    opens_epoch: None,
                },
            ),
        ];
        let counts = derive_visit_counts(&events);
        assert_eq!(counts["gather"], 2);
        assert_eq!(counts["analyze"], 1);
        // Non-entry events should not appear as keys
        assert_eq!(counts.len(), 2);
    }

    #[test]
    fn derive_visit_counts_ignores_non_entry_events() {
        let events = vec![
            make_event(
                1,
                EventPayload::WorkflowInitialized {
                    template_path: "/cache/abc.json".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
            ),
            make_event(
                2,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: HashMap::new(),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
            make_event(
                3,
                EventPayload::DecisionRecorded {
                    state: "gather".to_string(),
                    decision: serde_json::json!({"choice": "X"}),
                },
            ),
            make_event(
                4,
                EventPayload::IntegrationInvoked {
                    state: "gather".to_string(),
                    integration: "github".to_string(),
                    output: serde_json::json!(null),
                },
            ),
            make_event(
                5,
                EventPayload::DefaultActionExecuted {
                    state: "gather".to_string(),
                    command: "echo hi".to_string(),
                    exit_code: 0,
                    stdout: "hi\n".to_string(),
                    stderr: String::new(),
                    truncated: false,
                    check: Default::default(),
                },
            ),
            make_event(
                6,
                EventPayload::WorkflowCancelled {
                    state: "gather".to_string(),
                    reason: "test".to_string(),
                    replaced_by: None,
                    replaced_by_session_id: None,
                },
            ),
        ];
        let counts = derive_visit_counts(&events);
        assert!(counts.is_empty());
    }

    // -----------------------------------------------------------------------
    // instructions_delivered_this_window / delivery_window
    // -----------------------------------------------------------------------

    fn transitioned(seq: u64, from: Option<&str>, to: &str) -> Event {
        make_event(
            seq,
            EventPayload::Transitioned {
                from: from.map(str::to_string),
                to: to.to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
        )
    }

    fn rewound(seq: u64, from: &str, to: &str) -> Event {
        make_event(
            seq,
            EventPayload::Rewound {
                from: from.to_string(),
                to: to.to_string(),
                rationale: None,
                opens_epoch: None,
            },
        )
    }

    fn directed(seq: u64, from: &str, to: &str) -> Event {
        make_event(
            seq,
            EventPayload::DirectedTransition {
                from: from.to_string(),
                to: to.to_string(),
                rationale: None,
                decision: None,
            },
        )
    }

    fn gate_evaluated(seq: u64, state: &str, gate: &str, outcome: &str) -> Event {
        make_event(
            seq,
            EventPayload::GateEvaluated {
                state: state.to_string(),
                gate: gate.to_string(),
                output: serde_json::json!({}),
                outcome: outcome.to_string(),
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                check: Default::default(),
                streams: None,
                poll: None,
            },
        )
    }

    fn delivered(seq: u64, state: &str) -> Event {
        make_event(
            seq,
            EventPayload::InstructionsDelivered {
                state: state.to_string(),
                details_included: None,
            },
        )
    }

    #[test]
    fn only_a_record_of_delivered_details_counts_as_a_delivery() {
        let with = |details: Option<bool>| {
            vec![
                transitioned(1, None, "gather"),
                make_event(
                    2,
                    EventPayload::InstructionsDelivered {
                        state: "gather".to_string(),
                        details_included: details,
                    },
                ),
            ]
        };
        assert!(instructions_delivered_this_window(
            &with(Some(true)),
            "gather"
        ));
        assert!(instructions_delivered_this_window(&with(None), "gather"));
        assert!(!instructions_delivered_this_window(
            &with(Some(false)),
            "gather"
        ));
    }

    #[test]
    fn instructions_delivered_false_when_nothing_was_delivered() {
        let events = vec![transitioned(1, None, "gather")];
        assert!(!instructions_delivered_this_window(&events, "gather"));
    }

    #[test]
    fn instructions_delivered_true_within_the_current_window() {
        let events = vec![
            transitioned(1, None, "gather"),
            delivered(2, "gather"),
            make_event(
                3,
                EventPayload::EvidenceSubmitted {
                    state: "gather".to_string(),
                    fields: HashMap::new(),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
            ),
        ];
        assert!(instructions_delivered_this_window(&events, "gather"));
    }

    #[test]
    fn instructions_delivered_false_when_the_record_predates_the_entry_event() {
        // gather -> implement -> gather: the first occupancy's delivery does
        // not carry over into the second.
        let events = vec![
            transitioned(1, None, "gather"),
            delivered(2, "gather"),
            transitioned(3, Some("gather"), "implement"),
            transitioned(4, Some("implement"), "gather"),
        ];
        assert!(!instructions_delivered_this_window(&events, "gather"));
    }

    #[test]
    fn instructions_delivered_resets_on_arrival_by_rewind() {
        let events = vec![
            transitioned(1, None, "gather"),
            delivered(2, "gather"),
            transitioned(3, Some("gather"), "implement"),
            delivered(4, "implement"),
            rewound(5, "implement", "gather"),
        ];
        assert!(!instructions_delivered_this_window(&events, "gather"));
    }

    #[test]
    fn instructions_delivered_survives_a_self_transition() {
        // A self-transition does not open a delivery window -- the agent went
        // around a loop it was already in rather than arriving anywhere -- so
        // the delivery recorded before it still answers after it.
        let events = vec![
            transitioned(1, None, "review"),
            delivered(2, "review"),
            transitioned(3, Some("review"), "review"),
        ];
        assert!(instructions_delivered_this_window(&events, "review"));

        // ...and it keeps answering however many laps follow.
        let mut events = events;
        events.push(transitioned(4, Some("review"), "review"));
        assert!(instructions_delivered_this_window(&events, "review"));
    }

    #[test]
    fn instructions_delivered_false_on_a_self_transition_with_no_record() {
        // The rule is keyed on the recorded delivery, not on the shape of the
        // entry event. A window whose record was lost -- a crash between
        // printing a response and appending it -- delivers again on the next
        // lap rather than starving an agent that never received the procedure.
        let events = vec![
            transitioned(1, None, "gather"),
            transitioned(2, Some("gather"), "review"),
            transitioned(3, Some("review"), "review"),
        ];
        assert!(!instructions_delivered_this_window(&events, "review"));
    }

    #[test]
    fn instructions_delivered_resets_on_a_same_phase_rewind() {
        // `koto rewind` right after a self-transition records the same phase as
        // both source and target. A rewind is an instruction to redo the work,
        // so it opens a window whatever phases it names -- and the rewind arm
        // does not read `from` at all, which is what keeps this answer
        // independent of how rewind picks its destination.
        let events = vec![
            transitioned(1, None, "review"),
            delivered(2, "review"),
            transitioned(3, Some("review"), "review"),
            rewound(4, "review", "review"),
        ];
        assert!(!instructions_delivered_this_window(&events, "review"));
    }

    #[test]
    fn the_epoch_and_the_delivery_window_disagree_across_a_self_transition() {
        // One log, two boundaries, opposite answers -- which is the whole point
        // of splitting them. The self-transition closes the epoch, so the gate
        // verdict from the previous lap drops out of scope and the blocked badge
        // clears; it does not close the delivery window, so the instructions
        // stay suppressed.
        //
        // This is the test that fails loudly if someone widens the shared scan
        // in place instead of keeping two boundaries.
        let events = vec![
            transitioned(1, None, "gather"),
            transitioned(2, Some("gather"), "review"),
            delivered(3, "review"),
            gate_evaluated(4, "review", "approval", "failed"),
        ];
        // Before the lap: the failed gate is inside both windows.
        assert!(latest_epoch_gate_failed(&events, "review"));
        assert!(instructions_delivered_this_window(&events, "review"));

        let mut events = events;
        events.push(transitioned(5, Some("review"), "review"));
        assert!(!latest_epoch_gate_failed(&events, "review"));
        assert!(instructions_delivered_this_window(&events, "review"));
    }

    #[test]
    fn latest_epoch_gate_names_the_latest_gate_and_its_outcome() {
        let events = vec![
            transitioned(1, None, "gather"),
            transitioned(2, Some("gather"), "review"),
            gate_evaluated(3, "review", "lint", "passed"),
            gate_evaluated(4, "review", "approval", "failed"),
        ];
        assert_eq!(
            latest_epoch_gate(&events, "review"),
            Some(("approval".to_string(), false))
        );
        assert!(latest_epoch_gate_failed(&events, "review"));

        let mut events = events;
        events.push(gate_evaluated(5, "review", "approval", "passed"));
        assert_eq!(
            latest_epoch_gate(&events, "review"),
            Some(("approval".to_string(), true))
        );
        assert!(!latest_epoch_gate_failed(&events, "review"));
    }

    #[test]
    fn latest_epoch_gate_is_none_without_a_gate_in_the_epoch() {
        let events = vec![
            transitioned(1, None, "gather"),
            transitioned(2, Some("gather"), "review"),
        ];
        assert_eq!(latest_epoch_gate(&events, "review"), None);
    }

    #[test]
    fn latest_epoch_gate_ignores_an_earlier_epoch() {
        // A gate that failed on an earlier visit to the state drops out once
        // the state is entered again.
        let events = vec![
            transitioned(1, None, "review"),
            gate_evaluated(2, "review", "approval", "failed"),
            transitioned(3, Some("review"), "gather"),
            transitioned(4, Some("gather"), "review"),
        ];
        assert_eq!(latest_epoch_gate(&events, "review"), None);
        assert!(!latest_epoch_gate_failed(&events, "review"));
    }

    #[test]
    fn instructions_delivered_ignores_an_intermediate_phases_record() {
        // A multi-hop advance leaves a delivery for each phase it passed
        // through. Asking about the phase the workflow now occupies must not
        // be answered by the record an intermediate phase left behind.
        let events = vec![
            transitioned(1, None, "gather"),
            delivered(2, "gather"),
            transitioned(3, Some("gather"), "implement"),
            delivered(4, "implement"),
            transitioned(5, Some("implement"), "verify"),
        ];
        assert!(!instructions_delivered_this_window(&events, "verify"));

        // The slicing alone carries the case above, because the entry into
        // `verify` is the last event. Put an intermediate phase's record
        // *inside* the current occupancy and the name check is the only thing
        // left holding the answer.
        let mut events = events;
        events.push(delivered(6, "implement"));
        assert!(!instructions_delivered_this_window(&events, "verify"));
    }

    #[test]
    fn instructions_delivered_survives_a_directed_self_transition() {
        // `DirectedTransition` is the third state-entry kind, and the one the
        // `--to` handler appends. Arriving at a different phase opens a window;
        // a second `--to` issued while already standing there does not, because
        // routing to the phase you occupy is a lap rather than an arrival.
        let events = vec![
            transitioned(1, None, "gather"),
            directed(2, "gather", "implement"),
            delivered(3, "implement"),
        ];
        assert!(instructions_delivered_this_window(&events, "implement"));

        let mut events = events;
        events.push(directed(4, "implement", "implement"));
        assert!(instructions_delivered_this_window(&events, "implement"));
    }

    #[test]
    fn instructions_delivered_reads_the_whole_log_when_no_entry_event_names_the_state() {
        // Same fallback as `latest_epoch_gate_failed`: with no entry event for
        // the state, every event is in scope.
        let events = vec![delivered(1, "gather")];
        assert!(instructions_delivered_this_window(&events, "gather"));
        assert!(!instructions_delivered_this_window(&events, "implement"));
    }

    // -----------------------------------------------------------------------
    // Merged and unterminated last lines (koto#419)
    // -----------------------------------------------------------------------

    fn intent(seq: u64, text: &str) -> Event {
        make_event(
            seq,
            EventPayload::IntentUpdated {
                intent: text.to_string(),
            },
        )
    }

    fn line(event: &Event) -> String {
        serde_json::to_string(event).unwrap()
    }

    #[test]
    fn split_concatenated_takes_only_whole_events() {
        let a = line(&intent(1, "a"));
        let b = line(&intent(2, "b"));
        let merged = format!("{a}{b}");
        let pieces = split_concatenated(&merged).unwrap();
        assert_eq!(
            pieces.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            vec![a.as_str(), b.as_str()]
        );
        assert!(split_concatenated(&a).is_none(), "one event is not merged");
        assert!(split_concatenated(&format!("{a}{}", &b[..5])).is_none());
        assert!(split_concatenated(&format!("{a}{{\"x\":1}}")).is_none());
        assert!(split_concatenated("").is_none());
    }

    fn header_json() -> String {
        serde_json::to_string(&make_header()).unwrap()
    }

    #[test]
    fn parse_header_bytes_reads_the_first_line() {
        let alone = header_json();
        assert_eq!(
            parse_header_bytes(alone.as_bytes()).unwrap().workflow,
            "test-wf"
        );
        let with_newline = format!("{alone}\n");
        assert_eq!(
            parse_header_bytes(with_newline.as_bytes())
                .unwrap()
                .workflow,
            "test-wf"
        );
    }

    #[test]
    fn parse_header_bytes_ignores_what_follows_the_first_line() {
        let mut bytes = format!("{}\n{{not an event\n", header_json()).into_bytes();
        bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        assert_eq!(parse_header_bytes(&bytes).unwrap().workflow, "test-wf");
    }

    fn corrupted(result: anyhow::Result<StateFileHeader>) -> String {
        match result.unwrap_err().downcast::<EngineError>() {
            Ok(EngineError::StateFileCorrupted(msg)) => msg,
            other => panic!("expected StateFileCorrupted, got {other:?}"),
        }
    }

    #[test]
    fn parse_header_bytes_refuses_an_empty_file() {
        assert_eq!(corrupted(parse_header_bytes(b"")), "state file is empty");
    }

    #[test]
    fn parse_header_bytes_refuses_a_blank_first_line() {
        for bytes in [&b"\n"[..], b"   \n", b"  \t", b"\n{\"seq\":1}\n"] {
            assert_eq!(
                corrupted(parse_header_bytes(bytes)),
                "state file has empty first line",
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn parse_header_bytes_refuses_a_first_line_that_is_not_utf8() {
        let err = parse_header_bytes(&[b'{', 0xff, b'}', b'\n']).unwrap_err();
        assert!(
            err.to_string().contains("failed to read first line"),
            "{err}"
        );
    }

    #[test]
    fn parse_header_bytes_refuses_a_newer_schema() {
        let mut header = make_header();
        header.schema_version = CURRENT_SCHEMA_VERSION + 1;
        let line = serde_json::to_string(&header).unwrap();
        match parse_header_bytes(line.as_bytes())
            .unwrap_err()
            .downcast::<EngineError>()
        {
            Ok(EngineError::IncompatibleSchemaVersion {
                found,
                max_supported,
            }) => {
                assert_eq!(found, CURRENT_SCHEMA_VERSION + 1);
                assert_eq!(max_supported, CURRENT_SCHEMA_VERSION);
            }
            other => panic!("expected IncompatibleSchemaVersion, got {other:?}"),
        }
    }

    #[test]
    fn parse_header_bytes_refuses_a_first_line_that_is_not_a_header() {
        let msg = corrupted(parse_header_bytes(b"{\"workflow\": 3}\n"));
        assert!(msg.starts_with("failed to parse header"), "{msg}");
    }

    #[test]
    fn parse_state_log_at_parses_as_parse_state_log_does() {
        let log = format!("{}\n{}\n", header_json(), line(&intent(1, "a")));
        let (header, events) =
            parse_state_log_at(log.as_bytes(), Path::new("/s/koto-x.state.jsonl")).unwrap();
        let (quiet_header, quiet_events) = parse_state_log(log.as_bytes()).unwrap();
        assert_eq!(header.workflow, quiet_header.workflow);
        assert_eq!(events.len(), 1);
        assert_eq!(events.len(), quiet_events.len());
        assert!(parse_state_log_at(&[0xff], Path::new("/s/x")).is_err());
    }
}
