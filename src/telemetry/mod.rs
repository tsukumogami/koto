//! The run journal: a local record of session identity and progress for
//! external tooling.
//!
//! koto appends one JSON object per line to `<koto home>/_run_journal.jsonl`
//! (the same `~/.koto` the decider ledger uses) as sessions are created,
//! enter states, reach a terminal, are cancelled and change driver. The
//! journal is append-only: koto never rewrites, deletes or reads back its
//! records, so its lines outlive the sessions they describe, including
//! sessions koto removes at their terminal tick or on
//! `koto session cleanup`. `docs/reference/run-journal.md` documents the
//! format for readers.
//!
//! ## Where the journal lives
//!
//! The run journal lives with the session store it describes. The user's
//! store (`LocalBackend::new`, `~/.koto/sessions`, which the cloud store
//! also keeps its local copies in) journals into `~/.koto`. A store built on
//! an explicit base directory (`LocalBackend::with_base_dir`, which is what
//! `KOTO_SESSIONS_BASE` builds) journals inside that base, so every store
//! is journaled and a redirected store never writes the real home's
//! journal. Tests that want the journal somewhere else use
//! `LocalBackend::with_base_dir_and_journal`.
//!
//! The switch belongs to the store's constructor, not to the
//! `SessionBackend` trait: each writer below takes the journal's root as a
//! parameter. The commit hooks and the import hook take it from the
//! `LocalBackend` they run in; the terminal tick takes it from the backend
//! the command built (`Backend::journal_root`), which for the cloud backend
//! is the local store it keeps its copies in.
//!
//! ## Records
//!
//! Every line carries `kind`, `v` (`1`), `at` (UTC, RFC 3339, milliseconds,
//! `Z`) and `session` (the session name), then `koto.session.id` and
//! `koto.run.id` when known (a session from before session ids has
//! neither). The kinds and their own fields:
//!
//! - `session_started`: `koto.parent.session.id` (children),
//!   `koto.driver.session.id` (the Claude Code session that created it),
//!   `koto.template.name`, `koto.template.hash`, `koto.fixture`, and
//!   `koto.imported_from.session.id` for `koto session import`.
//! - `state_entered`: `koto.state`.
//! - `terminal`: `koto.terminal`.
//! - `cancelled`: nothing more.
//! - `driver_seen`: `koto.driver.session.id`, the Claude Code session now
//!   driving the session, when it differs from the last one recorded.
//!
//! Those five are the identity kinds. Four more are relayed from check
//! events, and each carries `koto.seq` (the relayed event's sequence
//! number in the session's log) and `koto.visit.seq` (the sequence number
//! of the event that opened the visit it belongs to, by
//! `persistence::visit_start`'s rule):
//!
//! - `check_evaluated`: one per `gate_evaluated` that isn't pending and per
//!   `default_action_executed` (check `__action__`), with the outcome,
//!   attempt numbers, rule count, logged finding count (and whether the
//!   findings were cut) and run time; a decider check's also carries its
//!   awaiting and agent-answered criterion counts. When the outcome isn't
//!   `passed` it carries `koto.check.reason`, why (see `CHECK_REASONS`),
//!   and every one carries `koto.check.not_ready` (the check said its input
//!   wasn't ready) and `koto.check.pre_directive` (no `koto next` had
//!   printed the state's directive in the visit yet; see [`pre_directive`]).
//! - `check_rule`: one per key of that event's `rule_counts`, after its
//!   `check_evaluated`, with the rule's visit and session counts. A rule id
//!   outside the name shape is written as its digest ([`name_or_digest`]).
//! - `check_finding`: one per distinct (rule id, level) among that event's
//!   logged findings, passing or failing, after its `check_rule` records,
//!   with the gate as `koto.check.name`, how many findings had the pair
//!   (see [`with_findings`]) and `koto.finding.source`: `check` when the
//!   check printed them, `fallback` for the finding koto wrote.
//! - `check_pending`: one per pending `gate_evaluated` of a polling gate or
//!   of a decider check waiting on the agent, never an outcome. A polling
//!   gate's carries the poll's run count and elapsed seconds; a decider
//!   check's carries the two criterion counts instead.
//!
//! Ten more are relayed the same way, with the same two sequence
//! numbers, from decider, evidence, override, dispute and rule-delivery
//! events:
//!
//! - `evidence_field`: one per entry of an agent's `evidence_submitted`
//!   `exported_fields`, with the state, the field's name as
//!   `koto.evidence.field` and its value as `koto.evidence.value`: a value
//!   the state's `accepts` declares for an enum field (or its digest),
//!   `other` for one it doesn't, or `true` or `false` for a boolean. String
//!   and number fields are never relayed (see [`exported_fields`]).
//! - `decider_consulted`: one per `decider_consulted` event, with the
//!   provider, model, outcome, token counts and timings, the field count,
//!   an `input_unavailable` consultation's reason and its input's label
//!   and size, and, for a consultation of one field, that field's name,
//!   the decider's answer, its mode and whether it met its threshold.
//! - `decider_field`: for a consultation of several fields, one per field
//!   after its `decider_consulted`, with those answer keys and the
//!   consultation's `koto.seq` as `koto.decider.consulted_seq`.
//! - `decider_answered`: one per consulted field an agent's
//!   `evidence_submitted` holds, on a visit whose consultation wasn't
//!   applied, with the field, the decider's answer as the consultation's
//!   record has it, the agent's answer (a declared value, or `other`) and
//!   `koto.decider.consulted_seq` (see `paired`).
//! - `decider_checked`: one per `decider_checked` event (one criterion of a
//!   decider check), with the gate as `koto.check`, the criterion's id as
//!   `koto.rule.id` (digested like a rule id), the mode, outcome, reason,
//!   whether it blocked, tokens and timings, and, when an answer was read,
//!   `koto.decider.confidence_bp`. A verdict koto reuses appends no event,
//!   so it writes no record.
//! - `decider_fallback`: one per `decider_fallback` event (a criterion
//!   handed to the agent), with the gate as `koto.check`, the criterion's id
//!   as `koto.rule.id`, the mode, the reason and the slice's size.
//! - `decider_check_answered`: one per `decider_check_answered` event (the
//!   agent's answer to a fallback), with the gate, the criterion's id, the
//!   answer, and the `seq` and reason of the fallback it answers.
//!
//!   For a unit-mode check, each of these three also carries the unit:
//!   `koto.unit.key`, always the key's digest, and `koto.unit.document` and
//!   `koto.unit.section`, the check's declared label or else the digest of
//!   the printed value (see `with_unit`). A check without units writes none
//!   of them.
//!
//!   All six decider kinds carry `koto.classifier.stability`, the use's
//!   level: `stable`, or `experimental`, which a use whose author named no
//!   level counts as (see `exported_level`). Only a `decider_check_answered`
//!   whose fallback the log doesn't hold leaves it out.
//! - `rule_delivered`: one per `rule_delivered` event (a failed criterion's
//!   rule handed back in a `koto next` response, or a rule a command check
//!   said it printed or refused), with the state, the gate as
//!   `koto.check.name`, the criterion's or rule's id as `koto.rule.id`,
//!   `koto.rule.extent` (`summary` or `full`), for a unit-mode check
//!   `koto.rule.unit_count`, and, for a command check's report,
//!   `koto.rule.via` (`check_output`) and `koto.rule.delivery` (`printed`
//!   or `refused`). Never the rule's text.
//! - `check_overridden`: one per `gate_override_recorded`, with the state
//!   and gate only.
//! - `check_disputed`: one per `finding_disputed`, with the state, the gate
//!   as `koto.check.name`, the disputed evaluation's attempt numbers, the
//!   rule id (digested like a rule id) and who disputed it, never the
//!   reason.
//!
//! Four more are relayed the same way from the events `koto review record`
//! appends, one record per event, so each entry of a batch has its own
//! `koto.seq`. Each carries `koto.doc.type` (`brief`, `prd`, `design`,
//! `plan`) and `koto.doc.schema` (`brief/v1`, `prd/v1`, `design/v1`,
//! `plan/v1`, `plan/v2`, `absent` or `other`). When the caller gave
//! `--doc-format`, `review_round`, `review_verdict` and `review_decision`
//! also carry `koto.doc.format` (the four types, `vision`, `strategy` or
//! `roadmap`), and for the three charter formats carry no `koto.doc.type`:
//!
//! - `review_round`: one per `review_round_started`, with
//!   `koto.review.round`, `koto.review.seat_count` and the boolean
//!   `koto.review.fallback`.
//! - `review_verdict`: one per `review_verdict_recorded`, with the round,
//!   `koto.review.seat` and `koto.review.section` (as the session's template
//!   declares them, or `other`), `koto.rule.id` and `koto.review.verdict`
//!   (`pass` or `fail`).
//! - `review_decision`: one per `review_decision_recorded`, with the round
//!   and `koto.review.decision` (`rerun`, `fix_and_proceed`, `loop_back`,
//!   `proceed`, `stop`).
//! - `doc_checked`: one per `doc_check_recorded`, with `koto.rule.id` and
//!   `koto.doc.check_outcome` (`passed`, `failed`, `error`).
//!
//! Three record a document while it is drafted. Each `koto review record`
//! call appends one event holding all its entries, and each entry is
//! relayed as one record, so the records of one call share its `koto.seq`.
//! Each carries `koto.state` (the state the session was in) and
//! `koto.doc.format`:
//!
//! - `doc_rule_checked`: one per entry of `doc_rule_checks_recorded`, with
//!   `koto.rule.id`, `koto.doc.rule_outcome` (`pass`, `fail`, `not_ready`,
//!   `error`) and `koto.doc.check_moment` (`pre_jury`, `post_fix`,
//!   `post_create`).
//! - `doc_section_written`: one per `doc_section_recorded`, with
//!   `koto.doc.section` (as the session's template declares it, or
//!   `other`) and `koto.doc.section_write` (`first`, `rewrite`).
//! - `doc_fix_applied`: one per entry of `doc_fix_recorded`, with
//!   `koto.rule.id`, `koto.doc.section`, `koto.doc.fix_answers`
//!   (`jury_fail`, `check_fail`), `koto.doc.fix_check_rule` (a rule id,
//!   digested like one, or `none`) and, for a jury FAIL given its round,
//!   `koto.doc.fix_round`.
//!
//! Two record a code review round (a pull request review panel), kept
//! apart from the document review kinds and their `koto.review.` fields.
//! One `koto review record ... code-round` call appends one
//! `code_review_round_recorded` event, relayed as one round record and one
//! verdict record per seat, all under its `koto.seq`. Each carries
//! `koto.state` and `koto.code_review.round`:
//!
//! - `code_review_round`: with `koto.code_review.seat_count` and
//!   `koto.code_review.head`, the reviewed head as the digest koto stored,
//!   never a commit id.
//! - `code_review_verdict`: one per seat, with `koto.code_review.seat` (as
//!   the session's template declares it, or `other`),
//!   `koto.code_review.model` and `koto.code_review.verdict` (`pass` or
//!   `fail`).
//!
//! None of them copies a probability, hash, threshold, endpoint, rule
//! reference or text, rationale, dispute reason, override value or output,
//! with one exception: `decider_checked`'s `koto.decider.confidence_bp`,
//! the highest of the criterion's answer probabilities as an integer in
//! basis points. `koto.visit.seq` is always koto's visit, never the
//! `visit_seq` a decider event carries. An answer, a field name, an input
//! label and a unit label are names the template declares (an agent's value
//! outside them is written `other`) or koto's own words; nothing the session
//! wrote is copied, and a unit's key, document and section as an extraction
//! printed them are written only as digests.
//!
//! One more sums a visit's `context_read` events when the visit ends (see
//! `context_reads`). It carries `koto.seq` (the sequence number of the
//! event that ended the visit) and `koto.visit.seq` (the visit that ended):
//!
//! - `context_reads`: one per distinct (key, reader, access) read in the
//!   visit, in first-read order, with read and present counts and the first
//!   and last present hashes; past 50 tuples, one overflow record sums the
//!   rest. A key outside the name shape is written as its digest.
//!
//! A read from another agent session, which the reader's anchor records
//! with a `session` field naming the session read, writes its own
//! `context_reads` record when the anchor commits it: attributed to the
//! session read, with `koto.context.read_by` naming the anchor and no
//! `koto.seq` or `koto.visit.seq` (see `context_reads::anchor_read`).
//!
//! And one relays no event: `response`, written after `koto next` or
//! `koto status` prints a non-terminal state's directive, with the byte
//! lengths of the printed `directive` and `details` (never their text).
//! Its `koto.seq` is the highest sequence number in the session's log when
//! it is written, and its `koto.visit.seq` the visit the log is in.
//!
//! A field with no value is left out, never written as null or empty.
//! Ids must match `^[A-Za-z0-9._:-]{1,128}$`, and names
//! `^[A-Za-z0-9._:/@-]{1,128}$` without a leading `/` or `~`. Names cover
//! template and state names, `koto.check`, the decider's provider and
//! model, and the short vocabulary values the other kinds carry
//! (`koto.check.outcome`, `koto.poll.status`, `koto.check.error`, the
//! `koto.decider.` outcome, mode, reason and error class, and
//! `koto.response.source`). A value outside its shape is left out and the
//! record is still written, with one exception: a rule id outside the name
//! shape, a decider criterion's id included, is written as its digest
//! ([`name_or_digest`]), never dropped, and so is a `context_reads` key,
//! reader or access.
//!
//! ## When records are written
//!
//! Always after the session's own log has committed the change they
//! describe, never before, so a failed commit writes nothing:
//!
//! - [`after_init`], from `LocalBackend::init_state_file`, writes
//!   `session_started` and a `state_entered` for the initial state.
//! - [`after_commit`], from `LocalBackend::append_event` next to the
//!   `/workflows` hook, writes `state_entered` for each `transitioned`,
//!   `directed_transition` and `rewound` event, `cancelled` for
//!   `workflow_cancelled`, the check kinds for `gate_evaluated` and
//!   `default_action_executed`, and the decider and override kinds for
//!   `decider_consulted`, `decider_checked`, `decider_fallback`,
//!   `decider_check_answered`, `gate_override_recorded`,
//!   `finding_disputed` and `rule_delivered`, the review and drafting kinds
//!   for the events `koto review record` appends, `evidence_field` for an
//!   agent's `evidence_submitted` that carries `exported_fields`, and
//!   `decider_answered` for one that answers a consultation.
//!   A commit that ends a visit (an arrival, a rewind, a cancel, or the
//!   terminal tick's `request_store.result`) writes the visit's
//!   `context_reads` just before its own record. A `context_read` an
//!   anchor commits for another session writes that read's
//!   `context_reads`, attributed to the session read. Before those, on any
//!   committed payload, it writes `driver_seen` when the process's driver
//!   (`CLAUDE_CODE_SESSION_ID`, when id-shaped) differs from the one the
//!   session's sidecar caches, or the sidecar caches none, and then caches
//!   the new driver. No driver is never a change. Two commands racing under
//!   one new driver can each write a `driver_seen`; readers take the
//!   distinct values.
//! - [`terminal`], from the terminal tick, writes `terminal` once per
//!   arrival.
//! - [`response`], from `koto next`'s two print sites and from
//!   `koto status`, writes `response` after a directive is printed. It
//!   describes output rather than a commit, so it follows the print.
//! - [`imported`], from `koto session import`, writes the imported
//!   session's `session_started` and a `state_entered` for the state it is
//!   in, once per imported session.
//!
//! The end of a visit also writes the reads the session's read spool holds
//! from before the visit, as `context_reads` marked late and without `koto.seq`
//! or `koto.visit.seq`, and then takes these and the visit's own out of the
//! spool. Reads made from the closing event on stay for the next visit, and
//! nothing goes where the session's directory can't be locked (see
//! `context_reads::take_visit`). A batch that couldn't be written, whole or in
//! part, leaves them, and the next visit's end writes them all as late.
//!
//! ## Failure
//!
//! Writing is best-effort. When a record can't be written (a koto home that
//! can't be created, a read-only or full disk, a symlink at the journal's
//! path, a record over [`MAX_LINE_BYTES`]) the process prints one warning
//! line naming the run journal on stderr, the first time only, and carries
//! on. Nothing about the command's output, exit code, session state or
//! gate decisions changes.
//!
//! Writers take an advisory lock on the journal for each commit's records,
//! written as one batch, so a record is never interleaved with another.
//! Every writer waits for that lock at most [`JOURNAL_LOCK_WAIT`] (five
//! seconds; a `koto status` response, 30 milliseconds), then skips its
//! batch with the same one warning, so a process that stopped while holding
//! the lock can't hang a command. Once one write has given up, the
//! process's later writes try the lock once without waiting until one takes
//! it again, so a held lock costs a command one wait however many batches
//! it writes. The wait covers taking the lock only: nothing done while
//! holding it is cut short, and a writer that rotated the journal gets a
//! full wait of its own for the fresh file's lock.
//!
//! A write cut short (a crash, a full disk) can still leave a partial last
//! line: the next writer sees, under the lock, that the file doesn't end in
//! a newline and starts its record on a line of its own, so only the
//! partial line is lost. Readers skip lines that don't parse as JSON.
//!
//! A batch holding an identity record is flushed to disk; a batch of
//! relayed or response records alone isn't, and is made durable by the next
//! flush (see [`write_within`]).
//!
//! ## Files
//!
//! The journal is the one file koto writes for external readers. Each
//! session also gets a sidecar, `run-journal.json` in its session
//! directory, which koto does read back: it caches the session's run id
//! and the driver last recorded for it (see `sidecar`). Neither is session
//! state. Cloud sync and `koto session import` carry neither: they move the
//! state log, version, template and context files only.
//!
//! ## The sent copy
//!
//! Every hook hands its records to `emit`, which also queues a stamped
//! copy of each for an event sink, an optional program at a fixed path
//! under the user's home. `queue` holds the copies and sends them, `sink`
//! finds the program and makes one call, and `carry` keeps the count of
//! records that were dropped, in `telemetry.json` in the session directory,
//! and hands it to a later flush to send out. With no sink installed none
//! of it runs past one cached check. The journal's bytes are the same
//! either way.

#[cfg(unix)]
mod carry;
mod context_reads;
pub(crate) use context_reads::last_boundary as last_visit_boundary;
pub(crate) mod driver;
mod emit;
mod fixture;
mod pairing;
#[cfg(unix)]
mod queue;
#[cfg(unix)]
pub(crate) mod rotate;
pub(crate) mod sidecar;
#[cfg(unix)]
mod sink;

/// What `koto config sink` reports: discovery's answer for this process.
#[cfg(unix)]
pub(crate) use sink::{
    diagnose as diagnose_sink, Discovery as SinkDiscovery, Refusal as SinkRefusal,
    SWITCH_ENV as SINK_SWITCH_ENV,
};

/// Where there is no event sink to run, nothing is queued and a flush does
/// nothing.
#[cfg(not(unix))]
mod queue {
    pub(crate) fn active() -> bool {
        false
    }
    pub(crate) fn push(_session_dir: &std::path::Path, _lines: Vec<String>, _oversize: u64) {}
    pub fn flush() {}
}

pub use queue::flush;

/// Called just before a session directory is removed, with that directory:
/// moves the session's count of undelivered records to its store's orphan
/// count, so it still goes out with a later flush (see `carry`). A session
/// with no such count costs one `lstat`.
#[cfg(unix)]
pub(crate) fn before_session_removal(session_dir: &Path) {
    carry::orphan(session_dir);
}

#[cfg(not(unix))]
pub(crate) fn before_session_removal(_session_dir: &Path) {}

// The stub sink the sender's unit tests install, shared with the
// integration tests. Declared in this file so the path is read from this
// directory.
#[cfg(all(test, unix))]
#[path = "../../tests/support/event_sink_stub.rs"]
mod event_sink_stub;
#[cfg(all(test, unix))]
pub(crate) mod sink_fixture;

use std::path::Path;

use serde_json::Value;

use crate::engine::persistence::CommitInfo;
use crate::engine::types::{now_iso8601, CheckEventFields, Event, EventPayload, StateFileHeader};
use crate::names::{digest, is_id, is_name, name_or_digest};
use crate::session::lineage;
use crate::session::SessionBackend;
use crate::template::decider::Stability;

pub(crate) use driver::driver;

/// The journal's file name inside the koto home.
pub(crate) const JOURNAL_FILE: &str = "_run_journal.jsonl";

/// The most bytes one journal line may take, newline included. Within
/// `PIPE_BUF`, so concurrent appends never interleave.
pub(crate) const MAX_LINE_BYTES: usize = 4096;

/// The line format's version, the `v` every record carries.
const FORMAT_VERSION: u64 = 1;

/// The record kinds that describe a session's identity and progress. A
/// batch holding one is flushed to disk; the kinds relayed from check,
/// decider and override events, and `response`, never are on their own
/// (see [`write_within`]).
const IDENTITY_KINDS: &[&str] = &[
    "session_started",
    "state_entered",
    "terminal",
    "cancelled",
    "driver_seen",
];

/// One journal record, its fields in the order they are written.
#[derive(Debug, Clone)]
struct Record {
    fields: Vec<(&'static str, Value)>,
}

impl Record {
    fn new(kind: &str, session: &str, session_id: &str, run_id: Option<&str>) -> Self {
        let mut r = Record {
            fields: vec![
                ("kind", Value::from(kind)),
                ("v", Value::from(FORMAT_VERSION)),
                ("at", Value::from(now_iso8601())),
            ],
        };
        if !session.is_empty() {
            r.fields.push(("session", Value::from(session)));
        }
        r.id("koto.session.id", Some(session_id))
            .id("koto.run.id", run_id)
    }

    /// Add `key` when `value` is id-shaped.
    fn id(mut self, key: &'static str, value: Option<&str>) -> Self {
        if let Some(v) = value.filter(|v| is_id(v)) {
            self.fields.push((key, Value::from(v)));
        }
        self
    }

    /// Add `key` when `value` is name-shaped.
    fn name(mut self, key: &'static str, value: Option<&str>) -> Self {
        if let Some(v) = value.filter(|v| is_name(v)) {
            self.fields.push((key, Value::from(v)));
        }
        self
    }

    fn flag(mut self, key: &'static str, value: bool) -> Self {
        self.fields.push((key, Value::from(value)));
        self
    }

    /// Add `key` when `value` is present.
    fn opt_flag(self, key: &'static str, value: Option<bool>) -> Self {
        match value {
            Some(v) => self.flag(key, v),
            None => self,
        }
    }

    /// Add `key` when `value` is present.
    fn int(mut self, key: &'static str, value: Option<u64>) -> Self {
        if let Some(v) = value {
            self.fields.push((key, Value::from(v)));
        }
        self
    }

    /// The record's kind.
    fn kind(&self) -> &str {
        self.fields
            .first()
            .and_then(|(_, kind)| kind.as_str())
            .unwrap_or_default()
    }

    /// Whether this is one of the five identity kinds, which are flushed to
    /// disk with the batch that carries them.
    fn is_identity(&self) -> bool {
        IDENTITY_KINDS.contains(&self.kind())
    }

    /// The value of field `key`, when the record has it.
    fn get(&self, key: &str) -> Option<&Value> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    fn to_line(&self) -> String {
        let mut line = String::from("{");
        for (i, (key, value)) in self.fields.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            // Keys are fixed ASCII and values are serde_json values, so
            // neither can fail to serialize or carry a raw newline.
            line.push_str(&Value::from(*key).to_string());
            line.push(':');
            line.push_str(&value.to_string());
        }
        line.push('}');
        line
    }
}

// ----- Writing -----

#[cfg(not(test))]
fn max_line_bytes() -> usize {
    MAX_LINE_BYTES
}

/// Warn about a failed write, unless this process has warned already.
fn warn_once(message: &str) {
    warn_line_once(&format!("run journal write failed ({message})"));
}

/// Print `line` as the one warning this process gives about the run journal.
#[cfg(not(test))]
fn warn_line_once(line: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("warning: {line}");
    }
}

/// Set when a journal write in this process has given up waiting for the
/// lock, and cleared by the next write that takes it. A lock still held
/// after a full wait most likely belongs to a writer that stopped, so while
/// this is set every write tries the lock once, without waiting, and skips
/// its batch (with the warning already printed) if it is still held: a held
/// lock costs a command one wait, not one per batch. A write that takes the
/// lock clears it, so a long-running process (a `koto next` polling a gate)
/// waits normally again after a stall has passed. A rotating writer that
/// can't lock the fresh file after its own move doesn't set it: that wait
/// says nothing about a stopped writer (see [`write_within`]).
#[cfg(not(test))]
static GAVE_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(test))]
fn gave_up() -> bool {
    GAVE_UP.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(test))]
fn set_gave_up(value: bool) {
    GAVE_UP.store(value, std::sync::atomic::Ordering::Relaxed);
}

// In unit tests the cap, the warn-once flag and the gave-up flag are per
// thread, so a test sees exactly the warnings and waits its own commands
// caused. Unit tests reach a journal only through a store built with
// `LocalBackend::with_base_dir_and_journal` on a temporary directory.
#[cfg(test)]
thread_local! {
    static TEST_MAX_LINE: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_LINE_BYTES) };
    static TEST_WARNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_GAVE_UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_WARNINGS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// (batches written, batches flushed to disk) on this thread.
    static TEST_BATCHES: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static TEST_LOCK_WAIT: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(JOURNAL_LOCK_WAIT) };
}

/// Shorten (or restore) this thread's [`journal_lock_wait`].
#[cfg(test)]
pub(crate) fn set_lock_wait_for_test(wait: std::time::Duration) {
    TEST_LOCK_WAIT.with(|c| c.set(wait));
}

#[cfg(test)]
thread_local! {
    static TEST_LOCK_WAITS: std::cell::RefCell<Vec<std::time::Duration>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Note the lock wait a write on this thread was allowed, so a test can
/// tell a write that may wait from one that may not without timing it.
#[cfg(test)]
fn note_lock_wait(wait: std::time::Duration) {
    TEST_LOCK_WAITS.with(|c| c.borrow_mut().push(wait));
}

#[cfg(not(test))]
fn note_lock_wait(_wait: std::time::Duration) {}

/// The lock wait each write on this thread was allowed, in order, since the
/// last call; the list is emptied.
#[cfg(test)]
pub(crate) fn take_lock_waits_for_test() -> Vec<std::time::Duration> {
    TEST_LOCK_WAITS.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Count one written batch, and whether the append reported a flush.
#[cfg(test)]
fn count_batch(flushed: bool) {
    TEST_BATCHES.with(|c| {
        let (written, synced) = c.get();
        c.set((written + 1, synced + usize::from(flushed)));
    });
}

#[cfg(not(test))]
fn count_batch(_flushed: bool) {}

/// The batches this thread has written since `reset_for_test`, and how many
/// of them were flushed to disk.
#[cfg(test)]
pub(crate) fn batches_for_test() -> (usize, usize) {
    TEST_BATCHES.with(|c| c.get())
}

#[cfg(test)]
fn max_line_bytes() -> usize {
    TEST_MAX_LINE.with(|c| c.get())
}

#[cfg(test)]
fn warn_line_once(line: &str) {
    if !TEST_WARNED.with(|w| w.replace(true)) {
        TEST_WARNINGS.with(|w| w.borrow_mut().push(format!("warning: {line}")));
    }
}

#[cfg(test)]
fn gave_up() -> bool {
    TEST_GAVE_UP.with(|g| g.get())
}

#[cfg(test)]
fn set_gave_up(value: bool) {
    TEST_GAVE_UP.with(|g| g.set(value));
}

/// Reset this thread's line cap, warnings and lock-wait state.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    TEST_MAX_LINE.with(|c| c.set(MAX_LINE_BYTES));
    TEST_WARNED.with(|w| w.set(false));
    TEST_GAVE_UP.with(|g| g.set(false));
    TEST_WARNINGS.with(|w| w.borrow_mut().clear());
    TEST_BATCHES.with(|c| c.set((0, 0)));
    TEST_LOCK_WAIT.with(|c| c.set(JOURNAL_LOCK_WAIT));
    JOURNAL_ENABLED.with(|e| e.set(true));
    #[cfg(unix)]
    {
        queue::reset_for_test();
        sink::set_sink_for_test(None);
    }
}

/// Lower (or restore) this thread's line cap.
#[cfg(test)]
pub(crate) fn set_max_line_for_test(max: usize) {
    TEST_MAX_LINE.with(|c| c.set(max));
}

/// The warning lines this thread has printed since `reset_for_test`.
#[cfg(test)]
pub(crate) fn warnings_for_test() -> Vec<String> {
    TEST_WARNINGS.with(|w| w.borrow().clone())
}

/// The `[run_journal]` table of user config, resolved once per process and
/// shared by the write path and the rotation settings. A config that can't
/// be read leaves the defaults: the journal on, rotation off.
#[cfg(not(test))]
pub(crate) fn journal_config() -> &'static crate::config::RunJournalConfig {
    static CONFIG: std::sync::OnceLock<crate::config::RunJournalConfig> =
        std::sync::OnceLock::new();
    CONFIG.get_or_init(|| {
        crate::config::resolve::load_config()
            .map(|c| c.run_journal)
            .unwrap_or_default()
    })
}

/// Whether the journal is written at all: `run_journal.enabled`, on unless
/// user config turns it off. Off, a hook's records have no journal root
/// (`emit::destination`), so the journal file, its lock and its directory
/// are never touched, and nothing is warned about. The session sidecars are
/// still kept, and the records are still built and queued when a sender is
/// active, so turning the journal off changes no other file.
#[cfg(not(test))]
fn journal_enabled() -> bool {
    journal_config().enabled
}

#[cfg(test)]
thread_local! {
    /// This thread's `run_journal.enabled`, on unless a test turns it off.
    static JOURNAL_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
fn journal_enabled() -> bool {
    JOURNAL_ENABLED.with(|e| e.get())
}

/// Turn this thread's journal on or off, as `run_journal.enabled` would.
#[cfg(test)]
pub(crate) fn set_journal_enabled_for_test(enabled: bool) {
    JOURNAL_ENABLED.with(|e| e.set(enabled));
}

/// How long a journal write waits for the journal's lock before its batch
/// is skipped, unless the caller passes a tighter bound. Generous enough
/// that ordinary contention between koto commands never skips a record;
/// short enough that a writer stopped while holding the lock can't hang a
/// command for long. A process waits it out once per stall: after a write
/// gives up, later writes don't wait until one takes the lock again (see
/// [`GAVE_UP`]). Not configurable.
///
/// The bound covers acquiring the lock only. Once a writer holds the lock,
/// what it does under it (the size check, a rotation's flush and rename,
/// retention, the batch's own writes and flush) runs to the end however
/// long it takes: a slow step there is never cut short, and it is the
/// writers waiting behind it whose bound runs out.
pub(crate) const JOURNAL_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a `koto status` `response` record waits for the journal's lock
/// before it is skipped (see [`response`]).
const RESPONSE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(30);

/// The lock wait a debug build reads from the environment in place of
/// [`JOURNAL_LOCK_WAIT`], in milliseconds, so the binary's tests can hold
/// the lock past the bound without sleeping for seconds. Release builds
/// don't read it, so it is not a setting.
#[cfg(all(not(test), debug_assertions))]
const LOCK_WAIT_TEST_ENV: &str = "KOTO_TEST_JOURNAL_LOCK_WAIT_MS";

/// The bound every journal write waits for the lock within, when its
/// caller passes no tighter one: [`JOURNAL_LOCK_WAIT`].
#[cfg(not(test))]
fn journal_lock_wait() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var(LOCK_WAIT_TEST_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    JOURNAL_LOCK_WAIT
}

#[cfg(test)]
fn journal_lock_wait() -> std::time::Duration {
    TEST_LOCK_WAIT.with(|c| c.get())
}

/// [`write_within`] with the usual lock wait, for the unit tests that write
/// a batch directly.
#[cfg(test)]
fn write(root: &Path, records: &[Record]) {
    write_within(root, records, journal_lock_wait());
}

/// Append `records` in order to the journal under `root`, as one batch: one
/// lock, one write per line. A record over the line cap is skipped with a
/// warning and the rest are still written.
///
/// The lock is waited for at most `lock_wait`, which is
/// [`journal_lock_wait`] ([`JOURNAL_LOCK_WAIT`] outside tests) for every
/// caller but a `koto status` response, or not at all once an earlier write
/// in this process has given up on it. A lock still held after that is a
/// failed write like any other: the batch is skipped with the one warning
/// and this returns normally, so a writer that stopped while holding the
/// lock can't hang the command. That includes the terminal tick, whose
/// cleanup runs after its `terminal` record. After one write has given up,
/// later writes in the process don't wait until one takes the lock again
/// (see [`GAVE_UP`]).
///
/// The batch is flushed to disk only when it holds an identity record
/// ([`IDENTITY_KINDS`]). Records relayed from check, decider and override
/// events, and `response` records, are never flushed on their own: a flush
/// takes milliseconds, and a blocked tick writes several. They reach the
/// kernel at once, so a process that dies loses none of them, and the next
/// identity record's flush (a state entry, a terminal, a cancel) makes them
/// durable with it, since a flush covers the whole file. Only an OS crash
/// or power loss before then can lose them.
///
/// Called by `emit` alone, and only with a journal root: a store with no
/// journal, or `run_journal.enabled` set to false, never gets here (see
/// `emit::destination`).
///
/// `false` when the batch couldn't be appended, whole or in part. A record
/// over the line cap doesn't count: no later write would take it either.
fn write_within(root: &Path, records: &[Record], lock_wait: std::time::Duration) -> bool {
    if records.is_empty() {
        return true;
    }
    let path = root.join(JOURNAL_FILE);
    let max = max_line_bytes();
    let mut lines = Vec::with_capacity(records.len());
    let mut flush = false;
    for record in records {
        let line = record.to_line();
        if line.len() + 1 > max {
            warn_once(&format!(
                "{}: a {} record exceeds the {}-byte line cap",
                path.display(),
                record
                    .fields
                    .first()
                    .and_then(|(_, k)| k.as_str())
                    .unwrap_or("journal"),
                max
            ));
            continue;
        }
        flush |= record.is_identity();
        lines.push(line);
    }
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    // A zero wait still tries the lock once, so a lock that was freed in
    // the meantime is taken and the batch written. Only the waiting is
    // dropped: a writer that takes the lock does everything it would have
    // under it, a rotation included.
    let lock_wait = if gave_up() {
        std::time::Duration::ZERO
    } else {
        lock_wait
    };
    note_lock_wait(lock_wait);
    // The batch goes to one file whole: a rotation happens before it or
    // after it, never between two of its lines. The lock wait covers the
    // whole append, the fresh file's lock after a rotation included, but
    // only the waiting: work done while holding the lock isn't timed.
    #[cfg(unix)]
    let written = rotate::append(root, &refs, max, flush, lock_wait);
    #[cfg(not(unix))]
    let written = crate::engine::jsonl_append::append_bounded_lines_no_follow_within(
        root,
        &path,
        &refs,
        max,
        flush,
        Some(lock_wait),
    );
    match written {
        Ok(flushed) => {
            // No lines opens nothing; any other success took the lock.
            if !refs.is_empty() {
                count_batch(flushed);
                set_gave_up(false);
            }
            true
        }
        Err(e) => {
            // Only a wait that ran out on another writer's lock means a
            // writer may have stopped. A rotating writer whose own move
            // left it short of the fresh file's lock had its full wait
            // there and simply lost a race.
            if crate::engine::jsonl_append::lock_timeout(&e).is_some_and(|t| !t.after_own_move()) {
                set_gave_up(true);
            }
            warn_once(&format!("{}: {}", path.display(), e.root_cause()));
            false
        }
    }
}

/// Take the reads whose records are written out of the spool. When that
/// fails, the next visit's end writes them again, as late. The journal has its
/// records by then, so the warning doesn't call it a failed write.
fn clear_spool(taken: Option<crate::session::read_spool::Taken>, session: &str) {
    if let Some(Err(e)) = taken.map(|t| t.clear()) {
        let file = crate::session::read_spool::SPOOL_FILE;
        warn_line_once(&format!(
            "run journal: the context reads of session {session} couldn't be taken out of {file} ({e})"
        ));
    }
}

// ----- The hooks -----

/// The `state_entered` or `cancelled` record a committed payload maps to,
/// or `None` for a payload that writes nothing.
fn record_for(
    payload: &EventPayload,
    session: &str,
    header: &StateFileHeader,
    run_id: Option<&str>,
) -> Option<Record> {
    let state_entered = |to: &str| {
        Record::new("state_entered", session, &header.session_id, run_id)
            .name("koto.state", Some(to))
    };
    match payload {
        EventPayload::Transitioned { to, .. }
        | EventPayload::DirectedTransition { to, .. }
        | EventPayload::Rewound { to, .. } => Some(state_entered(to)),
        EventPayload::WorkflowCancelled { .. } => Some(Record::new(
            "cancelled",
            session,
            &header.session_id,
            run_id,
        )),
        _ => None,
    }
}

/// Whether a payload writes a record of its own, without reading anything.
/// A `context_read`, the commonest payload, never does. (A payload that
/// ends a visit can also write that visit's reads; see [`after_commit`].)
fn journals(payload: &EventPayload) -> bool {
    matches!(
        payload,
        EventPayload::Transitioned { .. }
            | EventPayload::DirectedTransition { .. }
            | EventPayload::Rewound { .. }
            | EventPayload::WorkflowCancelled { .. }
    ) || relays(payload)
        || pairs(payload)
}

/// Whether a payload relays records of its own (see [`relayed`]).
fn relays(payload: &EventPayload) -> bool {
    matches!(
        payload,
        EventPayload::GateEvaluated { .. }
            | EventPayload::DefaultActionExecuted { .. }
            | EventPayload::DeciderConsulted(_)
            | EventPayload::DeciderChecked(_)
            | EventPayload::DeciderFallback(_)
            | EventPayload::GateOverrideRecorded { .. }
            | EventPayload::FindingDisputed(_)
            | EventPayload::RuleDelivered(_)
            | EventPayload::ReviewRoundStarted(_)
            | EventPayload::ReviewVerdictRecorded(_)
            | EventPayload::ReviewDecisionRecorded(_)
            | EventPayload::DocCheckRecorded(_)
            | EventPayload::DocRuleChecksRecorded(_)
            | EventPayload::DocSectionRecorded(_)
            | EventPayload::DocFixRecorded(_)
            | EventPayload::CodeReviewRoundRecorded(_)
            | EventPayload::EvidenceSubmitted {
                exported_fields: Some(_),
                ..
            }
    )
}

/// The check name a default action's records carry.
const ACTION_CHECK: &str = "__action__";

// The names the check-lifecycle records add. They are provisional, so each
// is written once here and every writer uses the constant.

/// One record per distinct (rule id, level) among an evaluation's logged
/// findings (see [`with_findings`]).
const CHECK_FINDING: &str = "check_finding";
/// One record per `finding_disputed` event.
const CHECK_DISPUTED: &str = "check_disputed";
/// On `check_finding` and `check_disputed`: the gate's name (or
/// `__action__`). The path an exporter that nests dotted names gives
/// `check_evaluated`'s scalar `koto.check`, so joins read one path; the
/// older kinds keep `koto.check` unchanged.
const CHECK_NAME_FIELD: &str = "koto.check.name";
/// On `check_evaluated`: how many findings the event logged, 0 included.
const FINDING_COUNT_FIELD: &str = "koto.check.finding_count";
/// On `check_evaluated`, when `true`: the check reported more findings than
/// the event logged.
const FINDINGS_TRUNCATED_FIELD: &str = "koto.check.findings_truncated";
/// On `check_finding`: the findings' level.
const FINDING_LEVEL_FIELD: &str = "koto.finding.level";
/// On `check_finding`: how many logged findings had the record's rule id
/// and level.
const FINDING_PAIR_COUNT_FIELD: &str = "koto.finding.count";
/// On `check_disputed`: who disputed the finding.
const DISPUTE_SOURCE_FIELD: &str = "koto.dispute.source";
/// On `check_finding`: `check` when the check printed the findings,
/// `fallback` when koto wrote its fallback finding.
const FINDING_SOURCE_FIELD: &str = "koto.finding.source";
/// On `check_evaluated` whose outcome isn't `passed`: why, one of
/// [`CHECK_REASONS`](crate::engine::types::CHECK_REASONS).
const CHECK_REASON_FIELD: &str = "koto.check.reason";
/// On every `check_evaluated`: whether the check said its input wasn't
/// ready to judge.
const CHECK_NOT_READY_FIELD: &str = "koto.check.not_ready";
/// On every `check_evaluated`: whether the check ran before any `koto next`
/// had printed the state's directive in the current visit.
const CHECK_PRE_DIRECTIVE_FIELD: &str = "koto.check.pre_directive";
/// The most `check_finding` records one evaluation writes.
const MAX_FINDING_RECORDS: usize = 50;

// The names the unit and rule-delivery records add
// (DESIGN-doc-rule-checks-m4.md, Decision 5). `koto.unit` and `koto.rule`
// are only ever prefixes, never a field of their own.

/// One record per `rule_delivered` event: a failed criterion's rule handed
/// back in a `koto next` response.
const RULE_DELIVERED: &str = "rule_delivered";
/// On `rule_delivered`: how much of the rule was handed back, `summary` or
/// `full`. Not called a level, so it can't be read as a severity beside
/// `koto.finding.level`.
const RULE_EXTENT_FIELD: &str = "koto.rule.extent";
/// On `rule_delivered`, for a unit-mode check: how many units the rule was
/// handed back for.
const RULE_UNIT_COUNT_FIELD: &str = "koto.rule.unit_count";
/// On `rule_delivered`, for a delivery a command check reported:
/// `check_output`. Absent on a decider check's delivery.
const RULE_VIA_FIELD: &str = "koto.rule.via";
/// Beside `koto.rule.via`: `printed` or `refused`, as the check reported.
const RULE_DELIVERY_FIELD: &str = "koto.rule.delivery";
// The names the document review records add (`koto review record`). Every
// value is one the verb already validated or mapped: a closed-set value, a
// schema bucket, a declared seat or section (or `other`), a rule id, a count
// or a flag.

/// One record per `review_round_started` event.
const REVIEW_ROUND: &str = "review_round";
/// One record per `review_verdict_recorded` event.
const REVIEW_VERDICT: &str = "review_verdict";
/// One record per `review_decision_recorded` event.
const REVIEW_DECISION: &str = "review_decision";
/// One record per `doc_check_recorded` event.
const DOC_CHECKED: &str = "doc_checked";
/// On the four review kinds: `brief`, `prd`, `design` or `plan`.
const DOC_TYPE_FIELD: &str = "koto.doc.type";
/// On the four review kinds: the document's schema bucket.
const DOC_SCHEMA_FIELD: &str = "koto.doc.schema";
/// On `doc_checked`: `passed`, `failed` or `error`.
const DOC_CHECK_OUTCOME_FIELD: &str = "koto.doc.check_outcome";
/// On `review_round`, `review_verdict` and `review_decision`: the round.
const REVIEW_ROUND_FIELD: &str = "koto.review.round";
/// On `review_round`: how many seats the round spawned.
const REVIEW_SEAT_COUNT_FIELD: &str = "koto.review.seat_count";
/// On `review_round`: whether the round is a fallback round.
const REVIEW_FALLBACK_FIELD: &str = "koto.review.fallback";
/// On `review_verdict`: the seat, as the template declares it, or `other`.
const REVIEW_SEAT_FIELD: &str = "koto.review.seat";
/// On `review_verdict`: the section, as the template declares it, or
/// `other`.
const REVIEW_SECTION_FIELD: &str = "koto.review.section";
/// On `review_verdict`: `pass` or `fail`.
const REVIEW_VERDICT_FIELD: &str = "koto.review.verdict";
/// On `review_decision`: what follows the round.
const REVIEW_DECISION_FIELD: &str = "koto.review.decision";
/// On the three review kinds when the caller gave `--doc-format`, and on
/// the three document kinds always: `brief`, `prd`, `design`, `plan`,
/// `vision`, `strategy` or `roadmap`.
const DOC_FORMAT_FIELD: &str = "koto.doc.format";

// The names the drafting records add (`koto review record rule-checks`,
// `section-written` and `fix`). Each call is one event, so the records of
// one call share its `koto.seq`.

/// One record per entry of a `doc_rule_checks_recorded` event.
const DOC_RULE_CHECKED: &str = "doc_rule_checked";
/// One record per `doc_section_recorded` event.
const DOC_SECTION_WRITTEN: &str = "doc_section_written";
/// One record per entry of a `doc_fix_recorded` event.
const DOC_FIX_APPLIED: &str = "doc_fix_applied";
/// On `doc_rule_checked`: `pass`, `fail`, `not_ready` or `error`.
const DOC_RULE_OUTCOME_FIELD: &str = "koto.doc.rule_outcome";
/// On `doc_rule_checked`: `pre_jury`, `post_fix` or `post_create`.
const DOC_CHECK_MOMENT_FIELD: &str = "koto.doc.check_moment";
/// On `doc_section_written` and `doc_fix_applied`: the section, as the
/// template declares it, or `other`.
const DOC_SECTION_FIELD: &str = "koto.doc.section";
/// On `doc_section_written`: `first` or `rewrite`.
const DOC_SECTION_WRITE_FIELD: &str = "koto.doc.section_write";
/// On `doc_fix_applied`: `jury_fail` or `check_fail`.
const DOC_FIX_ANSWERS_FIELD: &str = "koto.doc.fix_answers";
/// On `doc_fix_applied` answering a jury FAIL, when the caller gave the
/// round: the jury round, 1 to 50.
const DOC_FIX_ROUND_FIELD: &str = "koto.doc.fix_round";
/// On `doc_fix_applied`: the check rule that decides the answered rule
/// (digested like a rule id), or `none`.
const DOC_FIX_CHECK_RULE_FIELD: &str = "koto.doc.fix_check_rule";

// The names the code review records add (`koto review record code-round`).
// They sit under `koto.code_review`, never `koto.review`, so a reader of the
// document review kinds never counts a code review panel as a jury. One
// call is one event, so a round's records share its `koto.seq`.

/// One record per `code_review_round_recorded` event.
const CODE_REVIEW_ROUND: &str = "code_review_round";
/// One record per seat of a `code_review_round_recorded` event.
const CODE_REVIEW_VERDICT: &str = "code_review_verdict";
/// On both code review kinds: the round's number.
const CODE_REVIEW_ROUND_FIELD: &str = "koto.code_review.round";
/// On `code_review_round`: how many seats the round recorded.
const CODE_REVIEW_SEAT_COUNT_FIELD: &str = "koto.code_review.seat_count";
/// On `code_review_round`: the reviewed head's digest, as stored.
const CODE_REVIEW_HEAD_FIELD: &str = "koto.code_review.head";
/// On `code_review_verdict`: the seat, as the template declares it, or
/// `other`.
const CODE_REVIEW_SEAT_FIELD: &str = "koto.code_review.seat";
/// On `code_review_verdict`: the model the seat ran on.
const CODE_REVIEW_MODEL_FIELD: &str = "koto.code_review.model";
/// On `code_review_verdict`: `pass` or `fail`.
const CODE_REVIEW_VERDICT_FIELD: &str = "koto.code_review.verdict";

/// On the three decider-check kinds, for a unit-mode check: the unit's key,
/// always as its digest.
const UNIT_KEY_FIELD: &str = "koto.unit.key";
/// Beside `koto.unit.key`: the check's declared `unit_document`, else the
/// digest of the document the extraction printed for the unit.
const UNIT_DOCUMENT_FIELD: &str = "koto.unit.document";
/// Beside `koto.unit.key`: the check's declared `unit_section`, else the
/// digest of the section the extraction printed for the unit.
const UNIT_SECTION_FIELD: &str = "koto.unit.section";
/// On `decider_checked`, when an answer was read: the decider's confidence
/// in basis points ([`crate::decider::check::confidence_bp`]). The one
/// probability the journal carries, as an integer.
const CONFIDENCE_FIELD: &str = "koto.decider.confidence_bp";

/// `record` with the unit fields of a unit-mode decider-check event, or
/// unchanged when the event names no unit, so a check without units writes
/// exactly what it wrote before units existed. The key is always digested;
/// a document or section is the check's declared label when it has one,
/// otherwise the digest of what the extraction printed, otherwise absent.
/// Nothing an extraction printed is copied as printed.
fn with_unit(
    record: Record,
    unit: Option<&crate::decider::check::UnitRef>,
    labels: Option<&crate::decider::check::UnitLabels>,
) -> Record {
    let Some(unit) = unit else {
        return record;
    };
    let pick = |declared: Option<&String>, printed: Option<&String>| {
        declared.cloned().or_else(|| printed.map(|p| digest(p)))
    };
    let document = pick(
        labels.and_then(|l| l.document.as_ref()),
        unit.document.as_ref(),
    );
    let section = pick(
        labels.and_then(|l| l.section.as_ref()),
        unit.section.as_ref(),
    );
    record
        .name(UNIT_KEY_FIELD, Some(digest(&unit.key).as_str()))
        .name(UNIT_DOCUMENT_FIELD, document.as_deref())
        .name(UNIT_SECTION_FIELD, section.as_deref())
}

/// What every record placed in a session's log shares: the records relayed
/// from one committed event, or a `response` record.
struct Relay<'a> {
    session: &'a str,
    session_id: &'a str,
    run_id: Option<&'a str>,
    /// For relayed records, the committed event's own `seq`; for a
    /// `response`, the highest `seq` in the log when it is written.
    seq: u64,
    /// The visit the event belongs to, or, for a `response`, the visit the
    /// log is in when it is written.
    visit_seq: Option<u64>,
}

impl Relay<'_> {
    /// A record of `kind` placed in the log: the identity fields, then
    /// `koto.seq` and `koto.visit.seq`.
    fn record(&self, kind: &str) -> Record {
        Record::new(kind, self.session, self.session_id, self.run_id)
            .int("koto.seq", Some(self.seq))
            .int("koto.visit.seq", self.visit_seq)
    }
}

/// The records a committed event relays. A check event writes a
/// `check_pending` for a pending polling gate; otherwise a
/// `check_evaluated`, then one `check_rule` per key of the event's
/// `rule_counts`, in their order, then its `check_finding` records. A
/// `decider_consulted` event writes one record of its own name, followed by
/// a `decider_field` per field when it asked about several; a
/// `decider_checked` or `decider_fallback` event writes one record of its
/// own name, a `gate_override_recorded` one `check_overridden`, a
/// `finding_disputed` one `check_disputed`, and a `rule_delivered` one
/// record of its own name. Every other payload relays nothing here:
/// `decider_answered` and `decider_check_answered`, which need the earlier
/// event they answer, come from [`paired`].
///
/// Each field is copied by name from the event, never by stripping it, so
/// nothing the event carries beyond these (output, streams, a finding's
/// message, path or reference, commands, probabilities, hashes, thresholds,
/// rationales, dispute reasons, override values, rule texts, a unit as
/// printed) can reach the journal. The one value derived from a probability
/// is `decider_checked`'s integer `koto.decider.confidence_bp`.
fn relayed(payload: &EventPayload, relay: &Relay<'_>) -> Vec<Record> {
    match payload {
        EventPayload::GateEvaluated {
            state,
            gate,
            output,
            outcome,
            check,
            poll,
            ..
        } => {
            // Only a decider check's output carries an `unanswered` list. A
            // decider check also counts the criteria waiting on the agent
            // and the ones an agent's answer decided, 0 included, on its
            // pending and its evaluated records alike.
            let unanswered = output.get("unanswered").and_then(Value::as_array);
            let decider_count = |key: &str| {
                unanswered.map(|_| {
                    output
                        .get(key)
                        .and_then(Value::as_array)
                        .map_or(0, |ids| ids.len() as u64)
                })
            };
            if outcome == "pending" {
                // A polling gate's wait, or a decider check waiting on the
                // agent. Only the first has a poll to describe.
                return vec![relay
                    .record("check_pending")
                    .name("koto.state", Some(state.as_str()))
                    .name("koto.check", Some(gate.as_str()))
                    .name("koto.poll.status", poll.as_ref().map(|_| "pending"))
                    .int(
                        "koto.poll.evaluations",
                        poll.as_ref().map(|p| p.evaluations),
                    )
                    .int(
                        "koto.poll.elapsed_secs",
                        poll.as_ref().map(|p| p.elapsed_secs),
                    )
                    .int("koto.decider.awaiting_count", decider_count("awaiting"))
                    .int(
                        "koto.decider.agent_answered_count",
                        decider_count("agent_answered"),
                    )];
            }
            let error = unanswered
                .and(output.get("error"))
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty());
            let evaluated = check_evaluated(relay, state, gate, outcome, check)
                .name("koto.poll.status", poll.as_ref().map(|p| p.status.as_str()))
                .int(
                    "koto.check.unanswered_count",
                    unanswered.map(|u| u.len() as u64),
                )
                .name("koto.check.error", error)
                .int("koto.decider.awaiting_count", decider_count("awaiting"))
                .int(
                    "koto.decider.agent_answered_count",
                    decider_count("agent_answered"),
                );
            let mut records = with_rules(evaluated, relay, state, gate, check);
            records.extend(with_findings(relay, state, gate, check));
            records
        }
        EventPayload::DefaultActionExecuted {
            state,
            exit_code,
            check,
            ..
        } => {
            // A capture failure after exit 0 always carries `rule_counts`.
            let failed = *exit_code != 0 || check.rule_counts.is_some();
            let outcome = if failed { "failed" } else { "passed" };
            let evaluated = check_evaluated(relay, state, ACTION_CHECK, outcome, check);
            let mut records = with_rules(evaluated, relay, state, ACTION_CHECK, check);
            records.extend(with_findings(relay, state, ACTION_CHECK, check));
            records
        }
        EventPayload::DeciderConsulted(c) => decider_consulted(relay, c),
        EventPayload::DeciderChecked(c) => vec![decider_checked(relay, c)],
        EventPayload::DeciderFallback(f) => vec![decider_fallback(relay, f)],
        // The override event doesn't say which rules it moved past; a reader
        // joins it to the evaluation it overrode (the reference's "Joining
        // an override"). Its rationale and values stay in the log.
        EventPayload::GateOverrideRecorded { state, gate, .. } => vec![relay
            .record("check_overridden")
            .name("koto.state", Some(state.as_str()))
            .name("koto.check", Some(gate.as_str()))],
        // The reason stays in the log. The attempt numbers are the disputed
        // evaluation's, which the event carries, so a reader joins the
        // dispute to exactly that `check_evaluated`.
        EventPayload::EvidenceSubmitted {
            state,
            exported_fields: Some(exported),
            ..
        } => evidence_fields(relay, state, exported),
        EventPayload::FindingDisputed(d) => vec![relay
            .record(CHECK_DISPUTED)
            .name("koto.state", Some(d.state.as_str()))
            .name(CHECK_NAME_FIELD, Some(d.gate.as_str()))
            .int("koto.attempt", d.attempt)
            .int("koto.visit_attempt", d.visit_attempt)
            .name("koto.rule.id", Some(name_or_digest(&d.rule_id).as_str()))
            .name(DISPUTE_SOURCE_FIELD, Some(d.source.as_str()))],
        // Names, the extent and a count; the rule's text stays in the
        // template and the printed response.
        EventPayload::RuleDelivered(r) => vec![relay
            .record(RULE_DELIVERED)
            .name("koto.state", Some(r.state.as_str()))
            .name(CHECK_NAME_FIELD, Some(r.gate.as_str()))
            .name("koto.rule.id", Some(name_or_digest(&r.rule_id).as_str()))
            .name(RULE_EXTENT_FIELD, Some(r.level.as_str()))
            .int(RULE_UNIT_COUNT_FIELD, r.unit_count)
            .name(RULE_VIA_FIELD, r.via.map(|v| v.as_str()))
            .name(RULE_DELIVERY_FIELD, r.delivery.map(|d| d.as_str()))],
        // The review records: `koto review record` stored only validated or
        // mapped values, and each is copied by name. A rule id is digested
        // like every other, though the verb already refused one outside the
        // name shape.
        // `koto.doc.type` is left out for a charter format, and
        // `koto.doc.format` when the caller didn't give one.
        EventPayload::ReviewRoundStarted(r) => vec![relay
            .record(REVIEW_ROUND)
            .name(DOC_TYPE_FIELD, r.doc_type.as_deref())
            .name(DOC_FORMAT_FIELD, r.doc_format.as_deref())
            .name(DOC_SCHEMA_FIELD, Some(r.schema.as_str()))
            .int(REVIEW_ROUND_FIELD, Some(r.round))
            .int(REVIEW_SEAT_COUNT_FIELD, Some(r.seat_count))
            .flag(REVIEW_FALLBACK_FIELD, r.fallback)],
        EventPayload::ReviewVerdictRecorded(v) => vec![relay
            .record(REVIEW_VERDICT)
            .name(DOC_TYPE_FIELD, v.doc_type.as_deref())
            .name(DOC_FORMAT_FIELD, v.doc_format.as_deref())
            .name(DOC_SCHEMA_FIELD, Some(v.schema.as_str()))
            .int(REVIEW_ROUND_FIELD, Some(v.round))
            .name(REVIEW_SEAT_FIELD, Some(v.seat.as_str()))
            .name("koto.rule.id", Some(name_or_digest(&v.rule_id).as_str()))
            .name(REVIEW_SECTION_FIELD, Some(v.section.as_str()))
            .name(REVIEW_VERDICT_FIELD, Some(v.verdict.as_str()))],
        EventPayload::ReviewDecisionRecorded(d) => vec![relay
            .record(REVIEW_DECISION)
            .name(DOC_TYPE_FIELD, d.doc_type.as_deref())
            .name(DOC_FORMAT_FIELD, d.doc_format.as_deref())
            .name(DOC_SCHEMA_FIELD, Some(d.schema.as_str()))
            .int(REVIEW_ROUND_FIELD, Some(d.round))
            .name(REVIEW_DECISION_FIELD, Some(d.decision.as_str()))],
        EventPayload::DocCheckRecorded(c) => vec![relay
            .record(DOC_CHECKED)
            .name(DOC_TYPE_FIELD, Some(c.doc_type.as_str()))
            .name(DOC_SCHEMA_FIELD, Some(c.schema.as_str()))
            .name("koto.rule.id", Some(name_or_digest(&c.rule_id).as_str()))
            .name(DOC_CHECK_OUTCOME_FIELD, Some(c.outcome.as_str()))],
        // The drafting records: one per entry, all under the event's one
        // `koto.seq`, so the sequence orders checks and fixes in a run.
        EventPayload::DocRuleChecksRecorded(c) => c
            .entries
            .iter()
            .map(|e| {
                relay
                    .record(DOC_RULE_CHECKED)
                    .name("koto.state", Some(c.state.as_str()))
                    .name(DOC_FORMAT_FIELD, Some(c.doc_format.as_str()))
                    .name("koto.rule.id", Some(name_or_digest(&e.rule_id).as_str()))
                    .name(DOC_RULE_OUTCOME_FIELD, Some(e.outcome.as_str()))
                    .name(DOC_CHECK_MOMENT_FIELD, Some(c.moment.as_str()))
            })
            .collect(),
        EventPayload::DocSectionRecorded(s) => vec![relay
            .record(DOC_SECTION_WRITTEN)
            .name("koto.state", Some(s.state.as_str()))
            .name(DOC_FORMAT_FIELD, Some(s.doc_format.as_str()))
            .name(DOC_SECTION_FIELD, Some(s.section.as_str()))
            .name(DOC_SECTION_WRITE_FIELD, Some(s.write.as_str()))],
        EventPayload::DocFixRecorded(f) => f
            .entries
            .iter()
            .map(|e| {
                relay
                    .record(DOC_FIX_APPLIED)
                    .name("koto.state", Some(f.state.as_str()))
                    .name(DOC_FORMAT_FIELD, Some(f.doc_format.as_str()))
                    .name("koto.rule.id", Some(name_or_digest(&e.rule_id).as_str()))
                    .name(DOC_SECTION_FIELD, Some(e.section.as_str()))
                    .name(DOC_FIX_ANSWERS_FIELD, Some(f.answers.as_str()))
                    .int(DOC_FIX_ROUND_FIELD, f.round)
                    .name(
                        DOC_FIX_CHECK_RULE_FIELD,
                        Some(name_or_digest(&e.check_rule).as_str()),
                    )
            })
            .collect(),
        // A code review round: the round record, then one verdict per seat
        // in the order given, all under the event's one `koto.seq`. The
        // head is already a digest; a model is digested like a rule id,
        // though the verb already stored one outside the name shape as
        // `other`.
        EventPayload::CodeReviewRoundRecorded(c) => {
            let mut records = vec![relay
                .record(CODE_REVIEW_ROUND)
                .name("koto.state", Some(c.state.as_str()))
                .int(CODE_REVIEW_ROUND_FIELD, Some(c.round))
                .int(CODE_REVIEW_SEAT_COUNT_FIELD, Some(c.entries.len() as u64))
                .name(CODE_REVIEW_HEAD_FIELD, Some(c.head.as_str()))];
            records.extend(c.entries.iter().map(|e| {
                relay
                    .record(CODE_REVIEW_VERDICT)
                    .name("koto.state", Some(c.state.as_str()))
                    .int(CODE_REVIEW_ROUND_FIELD, Some(c.round))
                    .name(CODE_REVIEW_SEAT_FIELD, Some(e.seat.as_str()))
                    .name(
                        CODE_REVIEW_MODEL_FIELD,
                        Some(name_or_digest(&e.model).as_str()),
                    )
                    .name(CODE_REVIEW_VERDICT_FIELD, Some(e.verdict.as_str()))
            }));
            records
        }
        _ => Vec::new(),
    }
}

/// A `decider_consulted` record: the routing decider's provider, model,
/// outcome, tokens and timings, how many fields it was asked, and, for an
/// `input_unavailable` consultation, the reason and the input's label and
/// size. The event's own `visit_seq` isn't copied: `koto.visit.seq` comes
/// from `relay`, by koto's visit rule, like every relayed record's.
///
/// A consultation of one field (every shipped template declares one per
/// state) carries that field's answer keys itself (see [`with_field`]). One
/// of several fields carries only the level of these, and a `decider_field`
/// record per field follows it, keyed to it by
/// `koto.decider.consulted_seq`, so the consultation's tokens and timings
/// are still written once. The several fields share one level, since a
/// template that mixes stable questions with others in a state doesn't
/// compile.
fn decider_consulted(relay: &Relay<'_>, c: &crate::decider::DeciderConsultation) -> Vec<Record> {
    let consulted = relay
        .record("decider_consulted")
        .name("koto.state", Some(c.state.as_str()))
        .name("koto.decider.provider", Some(c.provider.as_str()))
        .name("koto.decider.model", Some(c.model.as_str()))
        .name("koto.decider.outcome", Some(c.outcome.as_str()))
        .name(
            "koto.decider.error_class",
            c.error_class.as_ref().map(|e| e.as_str()),
        )
        .int("koto.decider.input_tokens", c.input_tokens)
        .int("koto.decider.output_tokens", c.output_tokens)
        .int(
            "koto.decider.unread_usage_attempts",
            Some(u64::from(c.unread_usage_attempts)),
        )
        .int("koto.decider.latency_ms", Some(c.latency_ms))
        .int("koto.decider.directive_bytes", Some(c.directive_bytes))
        .name("koto.decider.reason", c.reason.map(|r| r.as_str()))
        .name(
            "koto.decider.input_label",
            c.input_label.as_deref().map(name_or_digest).as_deref(),
        )
        .int("koto.decider.input_bytes", c.input_bytes)
        .int("koto.decider.field_count", Some(c.fields.len() as u64));
    if c.fields.len() == 1 {
        let (field, fc) = c.fields.iter().next().expect("one field");
        return vec![with_field(consulted, c.outcome, field, fc)];
    }
    // `all` is true of no fields, and no fields aren't a stable use.
    let all_stable = !c.fields.is_empty()
        && c.fields
            .values()
            .all(|fc| fc.stability == Some(Stability::Stable));
    let shared = all_stable.then_some(Stability::Stable);
    let mut records = vec![consulted.name(STABILITY_FIELD, Some(exported_level(shared)))];
    for (field, fc) in &c.fields {
        records.push(with_field(
            relay
                .record(DECIDER_FIELD)
                .name("koto.state", Some(c.state.as_str()))
                .int(CONSULTED_SEQ_FIELD, Some(relay.seq)),
            c.outcome,
            field,
            fc,
        ));
    }
    records
}

/// On all six decider kinds: the level of the use the record is about. An
/// answer to a criterion has it only when the log holds the fallback.
const STABILITY_FIELD: &str = "koto.classifier.stability";

/// The exported level of a use whose author named `named`. An event leaves
/// the level out when they named none, as an older koto's always does, and
/// such a use counts as experimental.
fn exported_level(named: Option<Stability>) -> &'static str {
    named.unwrap_or(Stability::Experimental).as_str()
}

/// The decider's answer for a field, as every record that carries it has it:
/// the report's own column, so the export and `koto decider report` never
/// read one consultation two ways. It is a declared value or one of the
/// report's fixed words, all of them name-shaped but a declared value outside
/// the shape, which is digested.
fn field_answer(
    outcome: crate::decider::ConsultationOutcome,
    fc: &crate::decider::FieldConsultation,
) -> String {
    name_or_digest(&crate::decider::report::ledger_column(outcome, fc))
}

/// One record per declared field of a consultation of several fields.
const DECIDER_FIELD: &str = "decider_field";
/// One record per field an agent answered on a consulted visit (see
/// [`paired`]).
const DECIDER_ANSWERED: &str = "decider_answered";
/// One record per `decider_check_answered` event (see [`paired`]).
const DECIDER_CHECK_ANSWERED: &str = "decider_check_answered";
/// On `decider_field` and `decider_answered`: the `koto.seq` of the
/// `decider_consulted` record the row belongs to.
const CONSULTED_SEQ_FIELD: &str = "koto.decider.consulted_seq";
/// The answer written for an agent's value that isn't one of the field's
/// declared values, so no submitted text reaches the journal.
const OTHER_ANSWER: &str = "other";

/// `record` with one field's answer keys: the field's name, the decider's
/// answer, the declared mode for it, whether it met its threshold, and the
/// question's level.
///
/// The answer is the column `koto decider report` puts the field in: the
/// winning declared value when it met its threshold (applied or not), and
/// otherwise koto's own word for what happened: `below_threshold`,
/// `escape`, or `no_answer` when the consultation got no usable answer.
/// The mode is the winner's when it is a
/// declared value, otherwise the one mode every declared value shares, and
/// otherwise absent. `koto.decider.threshold_met` is written only when a
/// declared value won, so never with `escape` or `no_answer`. The field and a value are names the template
/// declares, digested like rule ids when outside the name shape; nothing
/// the session wrote is copied.
fn with_field(
    record: Record,
    outcome: crate::decider::ConsultationOutcome,
    field: &str,
    fc: &crate::decider::FieldConsultation,
) -> Record {
    let column = crate::decider::report::ledger_column(outcome, fc);
    // A threshold was met or missed only by a declared value that won: an
    // escape or no answer has none to report.
    let threshold_met = (column != crate::decider::report::COL_ESCAPE
        && column != crate::decider::report::COL_NO_ANSWER)
        .then_some(fc.at_threshold);
    let declared_winner = fc.winning.as_deref().filter(|w| fc.modes.contains_key(*w));
    let mode = declared_winner
        .and_then(|w| fc.modes.get(w).copied())
        .or_else(|| {
            let mut modes = fc.modes.values();
            let first = *modes.next()?;
            modes.all(|m| *m == first).then_some(first)
        });
    record
        .name("koto.decider.field", Some(name_or_digest(field).as_str()))
        .name(
            "koto.decider.answer",
            Some(field_answer(outcome, fc).as_str()),
        )
        .name("koto.decider.mode", mode.map(|m| m.as_str()))
        .opt_flag("koto.decider.threshold_met", threshold_met)
        .name(STABILITY_FIELD, Some(exported_level(fc.stability)))
}

/// Whether a payload writes records that pair it with an earlier event in
/// its log (see [`paired`]). Evidence the decider itself applied never does.
fn pairs(payload: &EventPayload) -> bool {
    match payload {
        EventPayload::EvidenceSubmitted { source, .. } => {
            source.as_deref() != Some(crate::engine::decider::DECIDER_SOURCE)
        }
        EventPayload::DeciderCheckAnswered(_) => true,
        _ => false,
    }
}

/// The records that pair a committed event with an earlier one in
/// `prior_log` (the log before it):
///
/// - Evidence the agent submitted on a visit whose consultation wasn't
///   applied writes one `decider_answered` per consulted field it holds:
///   the visits the ledger's `answered` record pairs. Each carries the
///   field, the agent's answer and `koto.decider.consulted_seq`, the
///   consultation's `koto.seq`. The agent's answer is the submitted value
///   only when it is one of the field's declared values, read from the
///   consultation's own record of them; any other value is written `other`.
///   The decider's answer and the level come from the consultation too, the
///   same as on its own record.
/// - A `decider_check_answered` event writes a `decider_check_answered`
///   with the gate, the criterion, the agent's answer, and the `seq`,
///   reason and level of the `decider_fallback` it answers. The reason and
///   the level are read from that event, and left out when the log doesn't
///   hold it.
///
/// Every other payload writes nothing, and so does one that finds nothing
/// to pair with.
fn paired(payload: &EventPayload, relay: &Relay<'_>, prior_log: &str) -> Vec<Record> {
    match payload {
        EventPayload::EvidenceSubmitted { state, fields, .. } => {
            let Some((consulted_seq, c)) = pairing::consultation(prior_log, state) else {
                return Vec::new();
            };
            if c.outcome == crate::decider::ConsultationOutcome::Applied {
                return Vec::new();
            }
            c.fields
                .iter()
                .filter_map(|(field, fc)| {
                    let answer = agent_answer(fields.get(field)?, fc);
                    Some(
                        relay
                            .record(DECIDER_ANSWERED)
                            .name("koto.state", Some(state.as_str()))
                            .name("koto.decider.field", Some(name_or_digest(field).as_str()))
                            .name(
                                "koto.decider.answer",
                                Some(field_answer(c.outcome, fc).as_str()),
                            )
                            .name("koto.decider.agent_answer", Some(answer.as_str()))
                            .int(CONSULTED_SEQ_FIELD, Some(consulted_seq))
                            .name(STABILITY_FIELD, Some(exported_level(fc.stability))),
                    )
                })
                .collect()
        }
        EventPayload::DeciderCheckAnswered(a) => {
            let fallback = pairing::fallback(prior_log, a.fallback_seq);
            let answered = relay
                .record(DECIDER_CHECK_ANSWERED)
                .name("koto.state", Some(a.state.as_str()))
                .name("koto.check", Some(a.gate.as_str()))
                .name("koto.rule.id", Some(name_or_digest(&a.rule_id).as_str()));
            vec![with_unit(answered, a.unit.as_ref(), a.unit_labels.as_ref())
                .name("koto.decider.answer", Some(a.answer.as_str()))
                .name(
                    "koto.decider.reason",
                    fallback.as_ref().map(|f| f.reason.as_str()),
                )
                .int("koto.decider.fallback_seq", Some(a.fallback_seq))
                .name(
                    STABILITY_FIELD,
                    fallback.as_ref().map(|f| exported_level(f.stability)),
                )]
        }
        _ => Vec::new(),
    }
}

/// The answer a `decider_answered` record carries for `submitted`: the
/// value when it is one of the field's declared values (`"true"` or
/// `"false"` for a boolean), digested like a rule id when outside the name
/// shape, and `other` for anything else.
fn agent_answer(submitted: &Value, fc: &crate::decider::FieldConsultation) -> String {
    let value = match submitted {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    value
        .filter(|v| fc.modes.contains_key(v))
        .map_or(OTHER_ANSWER.to_string(), |v| name_or_digest(&v))
}

/// The `exported_fields` map an agent's evidence submission carries: for
/// each enum or boolean field `accepts` declares and `submitted` includes,
/// the value telemetry may carry. An enum value is the declared value
/// (digested like a rule id when outside the name shape) when `accepts`
/// declares it, and `other` when it doesn't, the rule
/// `koto.decider.agent_answer` follows; a boolean is `true` or `false`.
/// String, number and task-list fields, fields `accepts` doesn't declare,
/// and fields left out of the submission have no entry. `None` when no
/// entry is left, so such a submission is logged exactly as before.
pub(crate) fn exported_fields(
    accepts: &std::collections::BTreeMap<String, crate::template::types::FieldSchema>,
    submitted: &serde_json::Map<String, Value>,
) -> Option<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    for (field, schema) in accepts {
        let Some(value) = submitted.get(field) else {
            continue;
        };
        let exported = match schema.field_type.as_str() {
            "enum" => match value {
                Value::String(v) if schema.values.iter().any(|d| d == v) => name_or_digest(v),
                _ => OTHER_ANSWER.to_string(),
            },
            "boolean" => match value {
                Value::Bool(b) => b.to_string(),
                _ => continue,
            },
            _ => continue,
        };
        out.insert(field.clone(), exported);
    }
    (!out.is_empty()).then_some(out)
}

/// One record per entry of an agent's evidence submission's
/// `exported_fields` (see [`exported_fields`]).
const EVIDENCE_FIELD: &str = "evidence_field";

/// The `evidence_field` records of an evidence submission: one per entry of
/// its `exported_fields`, in field-name order, each with the state, the
/// field's name (digested like a rule id when outside the name shape) and
/// the exported value. The value is checked again here, so only the name
/// shape (or its digest) ever reaches the journal. Nothing else of the
/// submission is copied.
fn evidence_fields(
    relay: &Relay<'_>,
    state: &str,
    exported: &std::collections::BTreeMap<String, String>,
) -> Vec<Record> {
    exported
        .iter()
        .map(|(field, value)| {
            relay
                .record(EVIDENCE_FIELD)
                .name("koto.state", Some(state))
                .name("koto.evidence.field", Some(name_or_digest(field).as_str()))
                .name("koto.evidence.value", Some(name_or_digest(value).as_str()))
        })
        .collect()
}

/// A `decider_checked` record: one decider-check criterion's verdict, under
/// its gate as `koto.check` and its id (or the id's digest) as
/// `koto.rule.id`, with its unit for a unit-mode check (see [`with_unit`])
/// and its level.
/// Like [`decider_consulted`], the event's own `visit_seq` isn't copied.
///
/// The probabilities aren't copied either. The one exception is
/// `koto.decider.confidence_bp`, the highest of them as an integer in basis
/// points, written whenever the event holds an answer's probabilities and
/// absent when no answer was read.
fn decider_checked(relay: &Relay<'_>, c: &crate::decider::check::DeciderCheck) -> Record {
    let checked = relay
        .record("decider_checked")
        .name("koto.state", Some(c.state.as_str()))
        .name("koto.check", Some(c.gate.as_str()))
        .name("koto.rule.id", Some(name_or_digest(&c.rule_id).as_str()));
    with_unit(checked, c.unit.as_ref(), c.unit_labels.as_ref())
        .name("koto.decider.provider", Some(c.provider.as_str()))
        .name("koto.decider.model", Some(c.model.as_str()))
        .name("koto.decider.mode", Some(c.mode.as_str()))
        .name("koto.decider.outcome", Some(c.outcome.as_str()))
        .int(
            CONFIDENCE_FIELD,
            crate::decider::check::confidence_bp(&c.probabilities),
        )
        .name("koto.decider.reason", c.reason.map(|r| r.as_str()))
        .flag("koto.decider.blocked", c.blocked)
        .name(
            "koto.decider.error_class",
            c.error_class.as_ref().map(|e| e.as_str()),
        )
        .int("koto.decider.input_tokens", c.input_tokens)
        .int("koto.decider.output_tokens", c.output_tokens)
        .int(
            "koto.decider.unread_usage_attempts",
            Some(u64::from(c.unread_usage_attempts)),
        )
        .int("koto.decider.attempts", Some(u64::from(c.attempts)))
        .int("koto.decider.latency_ms", Some(c.latency_ms))
        .int("koto.decider.input_bytes", c.input_bytes)
        .name(STABILITY_FIELD, Some(exported_level(c.stability)))
}

/// A `decider_fallback` record: one decider-check criterion handed to the
/// agent (DESIGN-decider-fallback.md, Decision 4), under its gate as
/// `koto.check` and its id (or the id's digest) as `koto.rule.id`, with its
/// mode, the reason it got no verdict, the slice's size and its level. Like
/// [`decider_checked`], the event's own `visit_seq` isn't copied, and no
/// hash, question or slice is; a unit-mode check's unit is written as
/// [`with_unit`] writes it.
fn decider_fallback(relay: &Relay<'_>, f: &crate::decider::check::DeciderFallback) -> Record {
    let fallback = relay
        .record("decider_fallback")
        .name("koto.state", Some(f.state.as_str()))
        .name("koto.check", Some(f.gate.as_str()))
        .name("koto.rule.id", Some(name_or_digest(&f.rule_id).as_str()));
    with_unit(fallback, f.unit.as_ref(), f.unit_labels.as_ref())
        .name("koto.decider.mode", Some(f.mode.as_str()))
        .name("koto.decider.reason", Some(f.reason.as_str()))
        .int("koto.decider.input_bytes", f.input_bytes)
        .name(STABILITY_FIELD, Some(exported_level(f.stability)))
}

/// A `check_evaluated` record's fields common to gates and default actions.
fn check_evaluated(
    relay: &Relay<'_>,
    state: &str,
    check_name: &str,
    outcome: &str,
    check: &CheckEventFields,
) -> Record {
    let rule_count = check.rule_counts.as_ref().map_or(0, |r| r.0.len()) as u64;
    let mut record = relay
        .record("check_evaluated")
        .name("koto.state", Some(state))
        .name("koto.check", Some(check_name))
        .name("koto.check.outcome", Some(outcome))
        .int("koto.attempt", check.attempt)
        .int("koto.visit_attempt", check.visit_attempt)
        .int("koto.check.rule_count", Some(rule_count));
    if check.rule_counts_truncated {
        record = record.flag("koto.check.rule_counts_truncated", true);
    }
    record = record.int(FINDING_COUNT_FIELD, Some(check.findings.len() as u64));
    if check.findings_truncated {
        record = record.flag(FINDINGS_TRUNCATED_FIELD, true);
    }
    // The reason is koto's own word from a closed set, written only when
    // the check didn't pass; anything else the log holds is left out.
    let reason = check
        .reason
        .as_deref()
        .filter(|r| outcome != "passed" && crate::engine::types::CHECK_REASONS.contains(r));
    record
        .int("koto.check.duration_ms", check.duration_ms)
        .name(CHECK_REASON_FIELD, reason)
        .flag(CHECK_NOT_READY_FIELD, check.not_ready)
}

/// `evaluated`, followed by one `check_rule` per error rule.
fn with_rules(
    evaluated: Record,
    relay: &Relay<'_>,
    state: &str,
    check_name: &str,
    check: &CheckEventFields,
) -> Vec<Record> {
    let rules = check.rule_counts.as_ref().map_or(&[][..], |r| &r.0[..]);
    let mut records = Vec::with_capacity(1 + rules.len());
    records.push(evaluated);
    for (rule_id, count) in rules {
        records.push(
            relay
                .record("check_rule")
                .name("koto.state", Some(state))
                .name("koto.check", Some(check_name))
                .int("koto.attempt", check.attempt)
                .int("koto.visit_attempt", check.visit_attempt)
                .name("koto.rule.id", Some(name_or_digest(rule_id).as_str()))
                .int("koto.rule.visit_count", Some(count.visit))
                .int("koto.rule.session_count", Some(count.session)),
        );
    }
    records
}

/// One `check_finding` per distinct (rule id, level) among the event's
/// logged findings, whether the check passed or failed: `error` pairs
/// first, then `warning`, then `info`, then any other level, each level in
/// the order its pairs were first seen, at most [`MAX_FINDING_RECORDS`].
/// Each counts the logged findings with its pair. Nothing else of a finding
/// (message, path, location, rule reference) is copied.
fn with_findings(
    relay: &Relay<'_>,
    state: &str,
    check_name: &str,
    check: &CheckEventFields,
) -> Vec<Record> {
    // (rule id, level, count), in first-seen order.
    let mut pairs: Vec<(&str, &crate::findings::FindingLevel, u64)> = Vec::new();
    for f in &check.findings {
        match pairs
            .iter_mut()
            .find(|(id, level, _)| *id == f.rule_id && **level == f.level)
        {
            Some(pair) => pair.2 += 1,
            None => pairs.push((f.rule_id.as_str(), &f.level, 1)),
        }
    }
    // Stable, so each level keeps first-seen order.
    pairs.sort_by_key(|(_, level, _)| crate::findings::level_rank(level));
    pairs.truncate(MAX_FINDING_RECORDS);
    pairs
        .into_iter()
        .map(|(rule_id, level, count)| {
            relay
                .record(CHECK_FINDING)
                .name("koto.state", Some(state))
                .name(CHECK_NAME_FIELD, Some(check_name))
                .int("koto.attempt", check.attempt)
                .int("koto.visit_attempt", check.visit_attempt)
                .name("koto.rule.id", Some(name_or_digest(rule_id).as_str()))
                .name(FINDING_LEVEL_FIELD, Some(level.as_str()))
                .int(FINDING_PAIR_COUNT_FIELD, Some(count))
                .name(
                    FINDING_SOURCE_FIELD,
                    Some(finding_source(check, check_name, rule_id, level)),
                )
        })
        .collect()
}

/// Who wrote the findings of one (rule id, level) pair: `fallback` for
/// koto's fallback finding, `check` for every finding the check printed. A
/// fallback is written only when the check printed no `error` finding, so
/// when the event logged one it is the only `error` finding named after the
/// check, and no finding the check printed shares its pair.
fn finding_source(
    check: &CheckEventFields,
    check_name: &str,
    rule_id: &str,
    level: &crate::findings::FindingLevel,
) -> &'static str {
    let fallback = check.fallback_logged
        && *level == crate::findings::FindingLevel::Error
        && rule_id == check_name;
    if fallback {
        "fallback"
    } else {
        "check"
    }
}

/// Whether the check event `payload` ran before the state's directive was
/// shown in its visit: `prior_log` (the log before the event) holds no
/// `instructions_delivered` for the event's state after `visit_seq`, the
/// event that opened the visit. Every printed directive appends one, so
/// this is true on arrival in the same invocation, on the first tick after
/// `koto init` (which prints none), and after a rewind or a loop back, each
/// of which opens a visit with no directive shown yet. `None` for a payload
/// that isn't a check event.
fn pre_directive(payload: &EventPayload, prior_log: &str, visit_seq: Option<u64>) -> Option<bool> {
    let state = match payload {
        EventPayload::GateEvaluated { state, .. }
        | EventPayload::DefaultActionExecuted { state, .. } => state,
        _ => return None,
    };
    #[derive(serde::Deserialize)]
    struct Delivered {
        seq: u64,
        #[serde(rename = "type")]
        event_type: String,
        payload: DeliveredState,
    }
    #[derive(serde::Deserialize)]
    struct DeliveredState {
        state: String,
    }
    let shown = prior_log
        .lines()
        .rev()
        .filter(|line| line.contains("\"instructions_delivered\""))
        .filter_map(|line| serde_json::from_str::<Delivered>(line.trim()).ok())
        .take_while(|d| visit_seq.is_none_or(|v| d.seq > v))
        .any(|d| d.event_type == "instructions_delivered" && d.payload.state == *state);
    Some(!shown)
}

fn session_started(
    session: &str,
    header: &StateFileHeader,
    run_id: Option<&str>,
    driver: Option<&str>,
    imported_from: Option<&str>,
) -> Record {
    let hash = Some(header.template_hash.as_str()).filter(|h| !h.is_empty());
    Record::new("session_started", session, &header.session_id, run_id)
        .id(
            "koto.parent.session.id",
            header.parent_session_id.as_deref(),
        )
        .id("koto.driver.session.id", driver)
        .name("koto.template.name", header.template_name.as_deref())
        .id("koto.template.hash", hash)
        .flag(
            "koto.fixture",
            fixture::is_fixture(header.template_source_dir.as_deref()),
        )
        // The source session's id: the same `from_session_id` the import's
        // `session_imported` event carries, under the same name.
        .id("koto.imported_from.session.id", imported_from)
}

/// The session's run id: the sidecar's cached value, or derived from the
/// header (and the parent chain for an older child) and cached now, next
/// to the driver the sidecar already holds. A sidecar with no run id (one
/// written for a driver before the run id resolved) is derived again, so a
/// parent header that was briefly unreadable is tried again on the next
/// record.
///
/// The same pass keeps a child's run template cached. A child whose
/// sidecar holds a run id and no template is looked up again too, and the
/// sidecar is rewritten only when a lookup found something it didn't hold.
/// A root is never looked up for a template: its own header answers.
fn cached_run_id(
    backend: &dyn SessionBackend,
    session_dir: &Path,
    header: &StateFileHeader,
) -> Option<String> {
    let cached = sidecar::read(session_dir).unwrap_or_default();
    let is_child = header.parent_workflow.is_some();
    let has_template = cached.run_template_name.is_some() || cached.run_template_hash.is_some();
    if cached.run_id.is_some() && (has_template || !is_child) {
        return cached.run_id;
    }
    // Something is missing: the run id, or a child's run template (a child
    // created before the template was cached, or whose sidecar was lost).
    // Both are looked up again and stored when the lookup finds more than
    // the sidecar holds, so the next record needs no walk. A child whose
    // ancestors are gone from this host finds nothing and is looked up
    // again by its next record; that lookup ends at the first missing
    // header.
    let run_id = cached
        .run_id
        .clone()
        .or_else(|| lineage::run_id(backend, header));
    let template = if has_template {
        lineage::RunTemplate {
            name: cached.run_template_name.clone(),
            hash: cached.run_template_hash.clone(),
        }
    } else {
        child_run_template(backend, header)
    };
    let found_more =
        (cached.run_id.is_none() && run_id.is_some()) || (!has_template && !template.is_empty());
    if found_more {
        let _ = sidecar::write(
            session_dir,
            &sidecar::Sidecar {
                run_id: run_id.clone(),
                driver: cached.driver,
                run_template_name: template.name,
                run_template_hash: template.hash,
            },
        );
    }
    run_id
}

/// The run template a child's sidecar caches: what its ancestors on this
/// host give (see `lineage::found_run_template`). A root caches none, since
/// its own header answers, so its sidecar keeps the bytes it always had.
fn child_run_template(
    backend: &dyn SessionBackend,
    header: &StateFileHeader,
) -> lineage::RunTemplate {
    if header.parent_workflow.is_none() {
        return lineage::RunTemplate::default();
    }
    lineage::found_run_template(backend, header)
}

/// The session's header: the first line of the log `commit` read under its
/// lock, or, should that not parse, the backend's own read.
fn header_of(
    commit: &CommitInfo,
    backend: &dyn SessionBackend,
    session: &str,
) -> anyhow::Result<StateFileHeader> {
    let parsed = commit
        .prior_log
        .lines()
        .next()
        .and_then(|line| serde_json::from_str::<StateFileHeader>(line.trim()).ok());
    match parsed {
        Some(header) => Ok(header),
        None => backend.read_header(session),
    }
}

/// The driver of this process when it differs from the one the session's
/// sidecar caches, or when the sidecar caches none: a change of driving
/// session that [`after_commit`] records. `None` when this process has no
/// driver, since no driver is never a change.
fn changed_driver(session_dir: &Path) -> Option<String> {
    let current = driver()?;
    let cached = sidecar::read(session_dir).and_then(|s| s.driver);
    (cached.as_deref() != Some(current.as_str())).then_some(current)
}

/// Journal a session that `init_state_file` has just committed:
/// `session_started`, then a `state_entered` for each state its initial
/// events enter. Writes the session's sidecar with its run id and creation
/// driver and, for a child, its run's template: this is when the parent is
/// on this host, so it is read from the parent's header or the parent's own
/// sidecar. `journal_root` is the store's journal home; `None` writes
/// nothing.
pub(crate) fn after_init(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    session: &str,
    header: &StateFileHeader,
    initial_events: &[Event],
) {
    let Some(journal_root) = emit::destination(journal_root) else {
        return;
    };
    let run_id = lineage::run_id(backend, header);
    let driver = driver();
    let mut records = vec![session_started(
        session,
        header,
        run_id.as_deref(),
        driver.as_deref(),
        None,
    )];
    records.extend(
        initial_events
            .iter()
            .filter_map(|e| record_for(&e.payload, session, header, run_id.as_deref())),
    );
    let template = child_run_template(backend, header);
    let session_dir = backend.session_dir(session);
    let _ = sidecar::write(
        &session_dir,
        &sidecar::Sidecar {
            run_id,
            driver,
            run_template_name: template.name,
            run_template_hash: template.hash,
        },
    );
    // After the sidecar, so a child's run template is cached before the
    // stamps look it up.
    emit::emit(
        &emit::EmitCtx {
            journal_root,
            session_dir: &session_dir,
            run_template: emit::run_template(backend, session, header),
        },
        &records,
        journal_lock_wait(),
    );
}

/// Journal a payload `append_event` has just committed to `session`'s log.
///
/// When this process runs under a driver other than the one the session's
/// sidecar caches (or the sidecar caches none), a `driver_seen` record comes
/// first, whatever the payload, and the sidecar is then rewritten with the
/// new driver. Two commands racing under the same new driver can each
/// write one; readers take the distinct values, so the duplicate is
/// harmless.
///
/// A payload that ends a visit (see `context_reads::closes_visit`: an
/// arrival, a rewind, a cancel, or the terminal tick's
/// `request_store.result`) first folds that visit's `context_read` events
/// out of `commit`'s copy of the log, and writes the resulting
/// `context_reads` after any `driver_seen` and before its own record, those
/// of late reads first. Once the batch is written, or the journal is turned
/// off, the reads are taken out of the read spool; a batch that couldn't be
/// written leaves them there for the next visit's end. A
/// `request_store.result` writes nothing else, so when its visit has no
/// reads left to write, it reads nothing more. Without a driver change, a
/// payload that is none of these (a state entry, a cancel, that result, a
/// check, decider or override event) writes nothing and reads nothing
/// beyond the sidecar.
///
/// A check event (`gate_evaluated`, `default_action_executed`) relays its
/// `check_evaluated` and `check_rule` records, or a `check_pending`; a
/// decider or override event its one record (see [`relayed`]). Each carries
/// `commit`'s `seq` as `koto.seq` and the visit the event belongs to as
/// `koto.visit.seq`. The header comes from `commit`'s copy of the
/// log, so nothing is read again. A commit's records are written as one
/// batch, flushed only when it holds an identity record (see [`write_within`]).
/// `journal_root` is the store's journal home; `None` writes nothing.
pub(crate) fn after_commit(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    session: &str,
    payload: &EventPayload,
    commit: &CommitInfo,
) {
    let Some(journal_root) = emit::destination(journal_root) else {
        return;
    };
    let session_dir = backend.session_dir(session);
    let new_driver = changed_driver(&session_dir);
    // The visit a closing commit ends, and its reads still to be written.
    // Folded before anything else is read, so a closing commit with nothing
    // to write (a `request_store.result` in a visit with no reads) stops
    // here.
    let reads = context_reads::closes_visit(payload)
        .then(|| commit.prior_visit_seq())
        .flatten()
        .map(|visit| {
            let reads = context_reads::take_visit(
                &commit.prior_log,
                visit,
                &commit.timestamp,
                &session_dir,
            );
            (visit, reads)
        });
    let (visit_seq, folds, taken) = match reads {
        Some((visit, reads)) => (Some(visit), [reads.late, reads.own], reads.taken),
        None => (None, [None, None], None),
    };
    // A read a reader's anchor recorded for another session, journaled
    // against the session it read.
    let anchor_read = context_reads::anchor_read(backend, session, payload);
    if new_driver.is_none()
        && folds.iter().all(Option::is_none)
        && anchor_read.is_none()
        && !journals(payload)
    {
        clear_spool(taken, session);
        return;
    }
    let header = match header_of(commit, backend, session) {
        Ok(h) => h,
        Err(e) => {
            warn_once(&format!(
                "could not read the header of session {}: {}",
                session,
                e.root_cause()
            ));
            return;
        }
    };
    let run_id = cached_run_id(backend, &session_dir, &header);
    let mut records = Vec::new();
    if let Some(d) = new_driver.as_deref() {
        records.push(
            Record::new(
                "driver_seen",
                session,
                &header.session_id,
                run_id.as_deref(),
            )
            .id("koto.driver.session.id", Some(d)),
        );
    }
    // A commit that ends a visit writes that visit's reads first, before
    // the `state_entered` or `cancelled` it maps to, and before them the late
    // ones, which are older.
    for fold in folds.into_iter().flatten() {
        records.extend(fold.into_records(&Relay {
            session,
            session_id: &header.session_id,
            run_id: run_id.as_deref(),
            seq: commit.seq,
            visit_seq,
        }));
    }
    records.extend(record_for(payload, session, &header, run_id.as_deref()));
    records.extend(anchor_read);
    // The visit is worked out only here, for a payload that relays records
    // of its own. Apart from the closing commits above, every other commit
    // skips the scan of the log.
    if relays(payload) || pairs(payload) {
        let relay = Relay {
            session,
            session_id: &header.session_id,
            run_id: run_id.as_deref(),
            seq: commit.seq,
            visit_seq: commit.visit_seq_for(payload),
        };
        let mut relayed_records = relayed(payload, &relay);
        if let Some(pre) = pre_directive(payload, &commit.prior_log, relay.visit_seq) {
            for r in relayed_records
                .iter_mut()
                .filter(|r| r.kind() == "check_evaluated")
            {
                r.fields.push((CHECK_PRE_DIRECTIVE_FIELD, Value::from(pre)));
            }
        }
        records.extend(relayed_records);
        records.extend(paired(payload, &relay, &commit.prior_log));
    }
    let written = emit::emit(
        &emit::EmitCtx {
            journal_root,
            session_dir: &session_dir,
            run_template: emit::run_template(backend, session, &header),
        },
        &records,
        journal_lock_wait(),
    );
    if written {
        clear_spool(taken, session);
    }
    // The cache moves only after the journal write, so a crash between the
    // two repeats the `driver_seen` on the next command rather than losing
    // it. A write that failed (and warned) is not retried: the cache moves
    // either way, as every journal write is best-effort.
    if new_driver.is_some() {
        // Only the driver moves: a cached run template stays.
        let cached = sidecar::read(&session_dir).unwrap_or_default();
        let _ = sidecar::write(
            &session_dir,
            &sidecar::Sidecar {
                run_id,
                driver: new_driver,
                run_template_name: cached.run_template_name,
                run_template_hash: cached.run_template_hash,
            },
        );
    }
}

/// Journal an arrival at the terminal state `final_state`. The terminal
/// tick calls this once per arrival, after the state's `state_entered`
/// and before any cleanup, with the root of the command's backend
/// (`Backend::journal_root`); `None` writes nothing.
///
/// Like every journal write it always returns: a record it can't write,
/// one whose lock stays held past [`JOURNAL_LOCK_WAIT`] included, is
/// skipped with the one warning, and the tick goes on to its index entry,
/// parent notice and cleanup as it would have.
pub(crate) fn terminal(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    session: &str,
    header: &StateFileHeader,
    final_state: &str,
) {
    let Some(journal_root) = emit::destination(journal_root) else {
        return;
    };
    let session_dir = backend.session_dir(session);
    let run_id = cached_run_id(backend, &session_dir, header);
    emit::emit(
        &emit::EmitCtx {
            journal_root,
            session_dir: &session_dir,
            run_template: emit::run_template(backend, session, header),
        },
        &[
            Record::new("terminal", session, &header.session_id, run_id.as_deref())
                .name("koto.terminal", Some(final_state)),
        ],
        journal_lock_wait(),
    );
}

/// The command that printed a response: `koto next` or `koto status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponseSource {
    Next,
    Status,
}

impl ResponseSource {
    fn as_str(self) -> &'static str {
        match self {
            ResponseSource::Next => "next",
            ResponseSource::Status => "status",
        }
    }
}

/// A `response` record: the state whose directive was printed, the command
/// that printed it, and the byte lengths of the printed `directive` and
/// `details` (0 when none was printed). Never the text itself.
fn response_record(
    relay: &Relay<'_>,
    state: &str,
    source: ResponseSource,
    directive: &str,
    details: Option<&str>,
) -> Record {
    relay
        .record("response")
        .name("koto.state", Some(state))
        .name("koto.response.source", Some(source.as_str()))
        .int(
            "koto.response.directive_bytes",
            Some(directive.len() as u64),
        )
        .int(
            "koto.response.details_bytes",
            Some(details.map_or(0, str::len) as u64),
        )
}

/// Journal a response that has just been printed: one `response` record for
/// `state`, the non-terminal state whose `directive` (and `details`, when it
/// carried them) the command printed. `koto next` calls this at its two
/// print sites, after the response and its `instructions_delivered` event,
/// and `koto status` at its end; a terminal, an error or a refusal prints no
/// directive and calls nothing. A chained `koto next` prints, and records,
/// only the state it stopped in.
///
/// The byte counts are the UTF-8 lengths of the strings the response
/// serialized, which are the printed JSON's strings after decoding: escapes
/// don't count, and text koto adds to the directive (the recovery pointer,
/// a notice) does.
///
/// The session's log is read once, straight from the session directory and
/// never through the backend's own read (which, for the cloud store, can
/// fetch the log from the remote). That one read gives the header, the
/// highest `seq` (`koto.seq`), and the state the log is in with the visit
/// that state's arrival opened (`koto.visit.seq`, by
/// [`persistence::visit_start`]'s rule). When the log's state isn't
/// `state`, another command advanced the session after this one printed,
/// and no record is written: its position would describe a different
/// state.
///
/// This hook writes nothing but the record. The run id comes from the
/// session's sidecar, or is derived from the header without caching it. For
/// `koto status` the journal's lock is waited for at most
/// [`RESPONSE_LOCK_WAIT`], so a writer that stopped while holding it can't
/// hold up the command an agent uses to recover; past that, the record is
/// skipped with the one warning. `koto next` waits as long as every other
/// journal write ([`JOURNAL_LOCK_WAIT`]), so its records aren't lost to a
/// busy journal but a stuck one can't hang it either. The record is written
/// without a flush, like the check records.
/// `journal_root` is the store's journal home; `None` writes nothing.
///
/// [`persistence::visit_start`]: crate::engine::persistence::visit_start
pub(crate) fn response(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    session: &str,
    state: &str,
    source: ResponseSource,
    directive: &str,
    details: Option<&str>,
) {
    use crate::engine::persistence::{current_visit, last_seq};
    let Some(journal_root) = emit::destination(journal_root) else {
        return;
    };
    let session_dir = backend.session_dir(session);
    let log =
        match std::fs::read_to_string(session_dir.join(crate::session::state_file_name(session))) {
            Ok(log) => log,
            Err(e) => {
                warn_once(&format!(
                    "could not read the log of session {}: {}",
                    session, e
                ));
                return;
            }
        };
    let header = log
        .lines()
        .next()
        .and_then(|line| serde_json::from_str::<StateFileHeader>(line.trim()).ok());
    let (Some(header), Some(seq)) = (header, last_seq(&log)) else {
        warn_once(&format!(
            "could not read the header and events of session {}",
            session
        ));
        return;
    };
    let Some((current, visit_seq)) = current_visit(&log) else {
        return;
    };
    if current != state {
        return;
    }
    let run_id = sidecar::read(&session_dir)
        .and_then(|c| c.run_id)
        .or_else(|| lineage::run_id(backend, &header));
    let relay = Relay {
        session,
        session_id: &header.session_id,
        run_id: run_id.as_deref(),
        seq,
        visit_seq: Some(visit_seq),
    };
    let lock_wait = match source {
        ResponseSource::Status => RESPONSE_LOCK_WAIT.min(journal_lock_wait()),
        ResponseSource::Next => journal_lock_wait(),
    };
    emit::emit(
        &emit::EmitCtx {
            journal_root,
            session_dir: &session_dir,
            run_template: emit::run_template(backend, session, &header),
        },
        &[response_record(&relay, state, source, directive, details)],
        lock_wait,
    );
}

/// Journal a session `koto session import` has just built: its
/// `session_started`, then one `state_entered` for `current_state`, the
/// state its carried log leaves it in, timed at the import as
/// [`after_init`] times a new session's initial state. The imported session
/// is a new run: its own id is its run id, and `imported_from` (the
/// `from_session_id` of the import's `session_imported` event) is recorded
/// as `koto.imported_from.session.id`. None of the source's records are
/// copied.
///
/// The import calls this once, after the session is in place and before
/// the source is marked, on the branch that built it; a retry that adopts
/// an already-placed session, or an import that rolls back, writes nothing.
pub(crate) fn imported(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    session: &str,
    header: &StateFileHeader,
    current_state: Option<&str>,
    imported_from: &str,
) {
    let Some(journal_root) = emit::destination(journal_root) else {
        return;
    };
    let run_id = Some(header.session_id.clone()).filter(|v| is_id(v));
    let driver = driver();
    let mut records = vec![session_started(
        session,
        header,
        run_id.as_deref(),
        driver.as_deref(),
        Some(imported_from),
    )];
    if let Some(state) = current_state {
        records.push(
            Record::new(
                "state_entered",
                session,
                &header.session_id,
                run_id.as_deref(),
            )
            .name("koto.state", Some(state)),
        );
    }
    // An imported session is its own run, so its header answers for the
    // run template and the sidecar caches none.
    let session_dir = backend.session_dir(session);
    let _ = sidecar::write(
        &session_dir,
        &sidecar::Sidecar {
            run_id,
            driver,
            ..sidecar::Sidecar::default()
        },
    );
    emit::emit(
        &emit::EmitCtx {
            journal_root,
            session_dir: &session_dir,
            run_template: emit::run_template(backend, session, header),
        },
        &records,
        journal_lock_wait(),
    );
}

#[cfg(test)]
mod tests;
