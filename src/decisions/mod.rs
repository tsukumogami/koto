//! The decision record (DESIGN-decision-record.md).
//!
//! A decision is one create-only key in the deciding session's own context:
//! `koto/decisions/<id>` for every decision not aimed at another session's
//! decision, and `koto/aimed/<target-session-id>/<id>` for one that is (a
//! reversal, written by `koto decisions reverse`). `koto/packs/` is reserved and held
//! empty. The id is a dense, zero-padded [`ID_WIDTH`]-digit sequence, unique
//! across both areas of one session, so its byte order is the order the
//! session recorded its decisions in.
//!
//! Decision files sit outside the context manifest, as the pin does, so the
//! directory listing is the one source of truth, and no context-store write
//! or removal reaches them: [`crate::session::links::check_decision_key`]
//! refuses every writer under the three areas. Only [`store`] writes them.
//!
//! - [`attempts`]: judgments carrying `state` and `result`, the attempts
//!   read and the review of a provisional judgment.
//! - [`body`]: the decision body, its kinds, outcomes and subjects, and its
//!   size caps.
//! - [`decider`]: the decider, agent, run mode and authority, from koto's
//!   own variables and keys.
//! - [`chain`]: the chain snapshot over dispatched-by and held-by links,
//!   and the chain read that follows supersede markers forward.
//! - [`marker`]: the supersede marker `koto init --supersede` writes in
//!   the session it fences.
//! - [`store`]: the allocator, the create-only writer and the listing of a
//!   session's areas with their integrity checks.
//! - [`gate_pass`]: the decisions koto's own commands record with the
//!   events they append, and the gate-pass decider rules.
//! - [`place`]: where a session runs, seen from this koto home, which decides
//!   whether a person's answer is recorded here.
//! - [`place_read`]: what is read of a session, here and in the store, to
//!   tell its place.
//! - [`read`]: the pure read path behind `list` and `show`.
//! - [`replaced`]: the questions that replaced one handed on, and whether a
//!   person's answer to it still counts.
//! - [`standing`]: who may reverse what, where a reversal is recorded,
//!   racing reversals and each decision's status.

pub mod ask;
pub mod attempts;
pub mod attest;
pub mod body;
pub mod chain;
pub mod children;
pub mod decider;
pub mod fleet;
pub mod gate_pass;
pub mod history;
pub mod marker;
pub mod owner_chain;
pub mod packets;
pub mod place;
pub mod place_read;
pub mod precedent;
pub mod prompt;
mod question_line;
pub mod questions;
pub mod read;
pub mod replaced;
pub mod route;
pub mod standing;
pub mod store;
pub mod typed;

pub use koto_session_reader::decisions::{
    is_decision_area_key, is_decision_id, is_write_once_key, AIMED_AREA, COPIES_AREA,
    DECISIONS_AREA, FORMAT_VERSION, ID_WIDTH, MAX_AREA_ENTRIES, PACKS_AREA, REPLACED_MARKER,
    REPLACED_PROBLEM,
};

/// The four areas, as context-key prefixes without the trailing slash.
pub const AREAS: [&str; 4] = [DECISIONS_AREA, AIMED_AREA, COPIES_AREA, PACKS_AREA];

/// The question content area: one write-once file per question, keyed by
/// the escalate's decision id, holding the bytes a person was shown
/// ([`packets`]). It isn't a decision area: nothing in it is a decision
/// body, so the readers that iterate [`AREAS`] never see it, but it is as
/// write-once as they are.
pub const PACKETS_AREA: &str = "koto/packets";

/// How many bucket requests one session's read keeps in flight: its area
/// listings, then the GETs of the objects they list.
pub(crate) const OBJECT_WORKERS: usize = 8;

/// The variable the binary's tests set to inject a fault
/// ([`crate::cli::decisions::fault`] lists the points).
const FAULT_ENV: &str = "KOTO_TEST_DECISIONS_FAULT";

/// Whether the test seam asks for the fault `point`: a debug build reads
/// it, a release build never does. It lives here, not in the CLI, so the
/// decisions layer can read it without depending on the CLI.
pub(crate) fn fault(point: &str) -> bool {
    cfg!(debug_assertions) && std::env::var(FAULT_ENV).as_deref() == Ok(point)
}

/// `run` over every item of `items`, at most `workers` threads at once,
/// each result in its item's place, every item run whatever the others
/// returned. Bucket reads and writes that don't depend on each other (a
/// session's area listings and objects, the aimed records of each target,
/// the aimed index's backfill) go through it, since against a distant
/// bucket asking one after another costs one round trip each (koto#954).
/// It reports nothing to the read deadline; `standing`'s `concurrently`
/// counts each job as a session asked and answered on top of it. Not the
/// cloud backend's private `in_parallel`, which runs writes in chunks and
/// stops at a failing chunk.
pub(crate) fn fan_out<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    run: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if items.len() <= 1 || workers <= 1 {
        return items.iter().map(run).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Vec<std::sync::Mutex<Option<R>>> =
        items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                let r = run(item);
                *done[i].lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
            });
        }
    });
    done.into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(|p| p.into_inner())
                .expect("every item ran")
        })
        .collect()
}

/// The id `n` formats to.
pub fn format_id(n: u64) -> String {
    format!("{n:0width$}", width = ID_WIDTH)
}

/// The typed error codes the decision commands print.
pub mod codes {
    /// No decider could be established: no `--by`, no id-shaped harness
    /// session identifier and no readable anchor.
    pub const DECIDER_MISSING: &str = "decider_missing";
    /// The key a decision would be written under already exists.
    pub const DECISION_EXISTS: &str = "decision_exists";
    /// The kind, outcome, subject or another field isn't allowed.
    pub const INVALID_DECISION: &str = "invalid_decision";
    /// The decision isn't there.
    pub const DECISION_NOT_FOUND: &str = "decision_not_found";
    /// The bucket can't hold write-once decisions.
    pub const BUCKET_UNSUPPORTED: &str = "decision_bucket_unsupported";
    /// A reversal was refused; the output names the reason from
    /// [`super::standing::reasons`].
    pub const REVERSAL_REFUSED: &str = "reversal_refused";
    /// A person's answer failed a check against the harness's record of
    /// its question prompt; the message names the check.
    pub const PROMPT_UNVERIFIED: &str = "prompt_unverified";
    /// The question prompt a person's answer cites ended without an answer
    /// to the question, which is still open.
    pub const PROMPT_UNANSWERED: &str = "prompt_unanswered";
    /// A person's answer in the anchor that asked was refused because the
    /// anchor's log doesn't say which agent sessions it was opened for.
    pub const AGENT_SESSION_UNKNOWN: &str = "agent_session_unknown";
    /// A raise or pass-up was refused because the recording session's
    /// children pointer is owed and the bucket answers: the next koto
    /// command run in the session writes it.
    pub const POINTER_OWED: &str = "pointer_owed";
    /// A raise or pass-up named a session or anchor outside the tree the
    /// recording session sits in.
    pub const RECIPIENT_OUTSIDE_TREE: &str = "recipient_outside_tree";
    /// A raise or pass-up named a session or anchor no session answers to,
    /// in this host's store or in the bucket beside the tree.
    pub const RECIPIENT_UNKNOWN: &str = "recipient_unknown";
    /// A raise or pass-up named no recipient, and every dispatcher above
    /// the recording session has ended with no live successor.
    pub const NO_LIVE_OWNER: &str = "no_live_owner";
    /// The sessions routing has to read couldn't be read; nothing was
    /// decided and nothing was written.
    pub const ROUTING_UNREADABLE: &str = "routing_unreadable";
    /// Another koto command held the session's manifest lock for the whole
    /// of the writer's bounded wait; the message names the lock and, from
    /// its stamp, the holder's pid, command and how long it has held it.
    /// Nothing was written.
    pub const STORE_LOCK_HELD: &str = "store_lock_held";
    /// An ask, check or review raised or passed to a person cites no
    /// undecided attempt of the writer's own run tied to it
    /// ([`super::attempts::raise_attempt`], [`super::attempts::readdress_attempt`]).
    /// Nothing was written.
    pub const ATTEMPT_REQUIRED: &str = "attempt_required";
    /// The content a person would answer from misses a part, or holds one
    /// that is empty or more than one paragraph ([`super::ask::check_shape`]).
    /// The field names the part. Nothing was written.
    pub const ASK_INCOMPLETE: &str = "ask_incomplete";
    /// A person's answer to a question that was handed on: a question that
    /// replaced it can't be read here, so nothing says whether the answer
    /// still counts ([`super::replaced`]). Nothing was written.
    pub const REPLACEMENT_UNREADABLE: &str = "replacement_unreadable";
    /// A person's answer given in another koto home than the one the asking
    /// session runs in ([`super::place_read`]). Nothing was written.
    pub const SESSION_ELSEWHERE: &str = "session_elsewhere";
    /// A person's answer when koto can't tell which koto home the asking
    /// session runs in; the output names the reason. Nothing was written.
    pub const SESSION_PLACE_UNREAD: &str = "session_place_unread";
}

/// A decision command's refusal: a code from [`codes`], the field it names
/// when there is one, and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionError {
    pub code: &'static str,
    pub field: Option<String>,
    pub message: String,
    /// For [`codes::STORE_LOCK_HELD`], the held lock and its holder alone,
    /// without the message's advice, so a command that appended its own
    /// event before the decision can say what was and wasn't written.
    pub lock_held: Option<String>,
    /// What the printed refusal carries beside its code, field and message,
    /// by key.
    pub details: Vec<(&'static str, serde_json::Value)>,
}

impl DecisionError {
    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        Self {
            code: codes::INVALID_DECISION,
            field: Some(field.to_string()),
            message: message.into(),
            lock_held: None,
            details: Vec::new(),
        }
    }

    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            field: None,
            message: message.into(),
            lock_held: None,
            details: Vec::new(),
        }
    }

    /// The warning a command prints when it appended `what` (its own event)
    /// and the decision written after it failed. A held lock gets its own
    /// wording: the event is in, the decision isn't, and running the command
    /// again would append `what` a second time.
    pub fn after_event_warning(&self, session: &str, what: &str) -> String {
        match &self.lock_held {
            Some(held) => format!(
                "warning: the {what} was recorded in '{session}', but not as a decision: {held}. \
                 Don't run the command again, which would record the {what} a second time; \
                 to add the decision, run `koto decisions record` with `--kind judgment` once \
                 that command ends"
            ),
            None => format!(
                "warning: the {what} recorded in '{session}' wasn't recorded as a decision: {}",
                self.message
            ),
        }
    }
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DecisionError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_areas_are_recognised_whatever_their_case() {
        assert!(is_decision_area_key("koto/decisions/000000000001"));
        assert!(is_decision_area_key("KOTO/Decisions/000000000001"));
        assert!(is_decision_area_key("koto/aimed/abc/000000000001"));
        assert!(is_decision_area_key("koto/packs"));
        assert!(is_decision_area_key("koto/decisions"));
        assert!(is_decision_area_key("koto/packets/000000000001"));
        assert!(is_decision_area_key("KOTO/PACKETS"));
        assert!(!is_decision_area_key("koto/links/held-by/a"));
        assert!(!is_decision_area_key("decisions/000000000001"));
        assert!(!is_decision_area_key("koto/decisionsx/1"));
    }

    #[test]
    fn the_marker_is_write_once_and_not_a_decision_area() {
        assert!(is_write_once_key("koto/superseded-by"));
        assert!(is_write_once_key("Koto/SUPERSEDED-BY"));
        assert!(is_write_once_key("koto/decisions/000000000001"));
        assert!(!is_decision_area_key("koto/superseded-by"));
        assert!(!is_write_once_key("koto/superseded-carry-complete"));
        assert!(!is_write_once_key("koto/links/held-by/a"));
    }

    #[test]
    fn write_once_key_covers_children_area() {
        assert!(is_write_once_key("koto/children/x/y/z/000000000001"));
        assert!(is_write_once_key("Koto/CHILDREN/x/y/z/000000000001"));
        assert!(!is_decision_area_key("koto/children/x/y/z/000000000001"));
        assert!(!is_write_once_key("koto/links/held-by/a"));
    }

    #[test]
    fn ids_are_twelve_digits() {
        assert_eq!(format_id(42), "000000000042");
        assert!(is_decision_id("000000000042"));
        assert!(!is_decision_id("42"));
        assert!(!is_decision_id("00000000004a"));
        assert!(!is_decision_id("0000000000420"));
    }
}
