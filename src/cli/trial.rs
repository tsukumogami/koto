//! The records of what koto asked on trial, held until `koto next` writes an
//! event of its own, with the lock and the budgets that trials have to
//! themselves.
//!
//! A trial's answer never applies, so nothing is appended for it on its own.
//! The decider port passes a question's records on to a [`TrialHolder`]
//! ([`DeciderPort::hold_trial`](crate::engine::decider::DeciderPort::hold_trial)),
//! and the holder gives everything it has to the session together with the
//! next event that `handle_next` appends through [`TrialHolder::append`], in
//! the engine's loop or after it. An event appended in another way, such as a
//! finished batch's, goes into the log without them.
//!
//! The holder outlives the port. Until the records went out, each trial keeps
//! a share of the session's `classifier-trial.lock`, so no other `koto next`
//! asks the same thing in between. A trial never takes `decider.lock` and
//! draws from no budget of a stable use.
//!
//! All that a command's trials wait for shares one limit, which a
//! [`TrialAccount`] keeps: the lock, an extraction command and ending it, the
//! calls and a retry. When it's used up the run goes on without them.
//!
//! A command that ends before such an event loses the records, and the next
//! one on the visit may ask again. So does one whose event can't be written,
//! when the records weren't either. A hook on the command's way out says so.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cli::check_evaluator::{ConsultBudget, UnitBudget, LOCK_POLL};
use crate::cli::decider_port::{try_trial_lock, LockHold};
use crate::decider::ledger::{append_or_warn, LedgerRecord};
use crate::engine::decider::VisitGuard;
use crate::engine::types::EventPayload;
use crate::session::{AppendedWith, HeldOutcome, HeldRecord, SessionBackend};

/// What one `koto next` may spend on its trials.
const TRIAL_LIMIT: Duration = Duration::from_millis(2000);

/// No command, call or retry is started with less than this left.
const LEAST_TIME: Duration = Duration::from_millis(50);

/// Kept back from an extraction command, for ending it. An aim, not a bound: a
/// loaded machine can take longer.
const ENDING_TIME: Duration = Duration::from_millis(200);

/// Kept back from a state's checks when the state has a question on trial.
const QUESTION_TIME: Duration = Duration::from_millis(500);

/// Printed by a command that ends with records it didn't hand over, or that
/// were dropped with an event that failed.
const LOST: &str = "warning: koto next ended before it could record what the classifier was asked \
                    on trial; the next one may ask again";

/// The limit for a command's trials. Only a debug build can be given another.
#[cfg(debug_assertions)]
pub(crate) fn trial_limit() -> Duration {
    let set = std::env::var("KOTO_TEST_TRIAL_LIMIT_MS").ok();
    set.and_then(|ms| ms.parse().ok())
        .map_or(TRIAL_LIMIT, Duration::from_millis)
}

/// The limit for a command's trials.
#[cfg(not(debug_assertions))]
pub(crate) fn trial_limit() -> Duration {
    TRIAL_LIMIT
}

/// The time a command's trials have left. Only the time within a span, a piece
/// of trial work, is taken off it. The clock is passed in.
struct TrialAccount {
    /// Without the open span.
    left: Cell<Duration>,
    /// When the open span began, and what it may not use.
    span: Cell<Option<(Instant, Duration)>>,
}

impl TrialAccount {
    fn new(limit: Duration) -> Self {
        TrialAccount {
            left: Cell::new(limit),
            span: Cell::new(None),
        }
    }

    /// Begin a span that sees `reserve` less than there is. Spans don't nest.
    fn open(&self, now: Instant, reserve: Duration) {
        debug_assert!(self.span.get().is_none(), "a span is open");
        self.span.set(Some((now, reserve)));
    }

    fn close(&self, now: Instant) {
        if let Some((since, _)) = self.span.take() {
            let spent = now.saturating_duration_since(since);
            self.left.set(self.left.get().saturating_sub(spent));
        }
    }

    /// The time left, the open span counted.
    fn left(&self, now: Instant) -> Duration {
        let left = self.left.get();
        self.span.get().map_or(left, |(since, reserve)| {
            left.saturating_sub(now.saturating_duration_since(since))
                .saturating_sub(reserve)
        })
    }
}

/// `left` for an extraction command, less what ending it may take; `None` when
/// it isn't worth starting.
fn command_time(left: Duration) -> Option<Duration> {
    let limit = left.saturating_sub(ENDING_TIME);
    (limit >= LEAST_TIME).then_some(limit)
}

/// A piece of trial work, on the account until it's dropped.
pub(crate) struct TrialSpan<'t>(&'t TrialAccount);

impl Drop for TrialSpan<'_> {
    fn drop(&mut self) {
        self.0.close(Instant::now());
    }
}

/// What the command's trials left to be written.
#[derive(Default)]
struct Held {
    /// In the order they were made.
    records: Vec<HeldRecord>,
    session_id: Option<String>,
    /// Each trial's share of the lock, released when the last is dropped.
    guards: Vec<VisitGuard>,
}

/// Holds a command's trial records. See the module documentation.
pub struct TrialHolder {
    ledger_root: Option<PathBuf>,
    held: RefCell<Held>,
    /// The trial lock while a trial of this command holds it. Weak, so that
    /// the holder alone never keeps it.
    lock: RefCell<Weak<LockHold>>,
    budget: ConsultBudget,
    unit_budget: UnitBudget,
    account: TrialAccount,
    /// Whether records were dropped with an event that failed. Stays set.
    lost: Cell<bool>,
    /// Whether records are held or lost, for the exit hook, which outlives the
    /// holder. `None` until something is held and the hook registered.
    unwritten: RefCell<Option<Arc<AtomicBool>>>,
}

impl TrialHolder {
    /// `ledger_root` (`~/.koto`) is where the ledger's records go; `None`
    /// means there is no home directory. `limit` is what the trials may spend.
    pub fn new(ledger_root: Option<PathBuf>, limit: Duration) -> Self {
        TrialHolder {
            ledger_root,
            held: RefCell::default(),
            lock: RefCell::default(),
            budget: ConsultBudget::new(),
            unit_budget: UnitBudget::new(),
            account: TrialAccount::new(limit),
            lost: Cell::new(false),
            unwritten: RefCell::default(),
        }
    }

    /// Note whether records are held. The first time some are, the hook that
    /// warns of their loss is registered. An earlier loss stands.
    fn note_held(&self, any: bool) {
        let mut unwritten = self.unwritten.borrow_mut();
        if let Some(flag) = unwritten.as_ref() {
            flag.store(any || self.lost.get(), Ordering::SeqCst);
        } else if any {
            let flag = Arc::new(AtomicBool::new(true));
            *unwritten = Some(Arc::clone(&flag));
            crate::exit::register(move || {
                if flag.load(Ordering::SeqCst) {
                    eprintln!("{LOST}");
                }
            });
        }
    }

    /// Begin a piece of trial work. When the state's question on trial
    /// `follows` it, some of the time is kept for that.
    pub(crate) fn span(&self, follows: bool) -> TrialSpan<'_> {
        let reserve = if follows {
            QUESTION_TIME
        } else {
            Duration::ZERO
        };
        self.account.open(Instant::now(), reserve);
        TrialSpan(&self.account)
    }

    /// The most a call made now may take.
    pub(crate) fn time_left(&self) -> Duration {
        self.account.left(Instant::now())
    }

    /// Whether there is time to begin a call or a retry.
    pub(crate) fn may_call(&self) -> bool {
        self.time_left() >= LEAST_TIME
    }

    /// The most an extraction command started now may take; `None` when there
    /// is no time to start one.
    pub(crate) fn command_limit(&self) -> Option<Duration> {
        command_time(self.time_left())
    }

    /// A share of the trial lock in `session_dir`: of the one this command
    /// already holds, or of a new one, which is waited for as long as there is
    /// time and tried at least once. `None` when another command keeps it.
    /// Unlike the wait for `decider.lock`, this one sends no queued records.
    pub fn lock(&self, session_dir: &Path) -> Option<Rc<LockHold>> {
        if let Some(hold) = self.lock.borrow().upgrade() {
            return Some(hold);
        }
        let deadline = Instant::now() + self.time_left();
        let hold = loop {
            if let Some(hold) = try_trial_lock(session_dir) {
                break Rc::new(hold);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            std::thread::sleep(LOCK_POLL.min(left));
        };
        self.lock.replace(Rc::downgrade(&hold));
        Some(hold)
    }

    /// The calls this command's trials may make, questions and checks
    /// together.
    pub fn budget(&self) -> &ConsultBudget {
        &self.budget
    }

    /// The unit consultations this command's trials may make.
    pub fn unit_budget(&self) -> &UnitBudget {
        &self.unit_budget
    }

    /// Keep `records` and the trial's share of the lock for the next
    /// [`append`](Self::append), after what is held already. `session_id` is
    /// the session header's, the same for all of a command's trials.
    pub fn hold(&self, records: Vec<HeldRecord>, session_id: Option<String>, guard: VisitGuard) {
        let mut held = self.held.borrow_mut();
        held.records.extend(records);
        held.session_id = session_id;
        held.guards.push(guard);
        self.note_held(!held.records.is_empty());
    }

    /// Append `payload` to the session `name`, with whatever is held. The
    /// result is that of `payload` alone: a record that couldn't be written
    /// gives a warning and fails nothing.
    pub fn append(
        &self,
        backend: &dyn SessionBackend,
        name: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        let (result, warning) = self.hand_over(name, |held| {
            backend.append_event_with(name, payload, timestamp, held)
        });
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        result
    }

    /// Give `append` the held records, once, whatever becomes of them. Each
    /// consultation or graded criterion it wrote then gets its line in the
    /// ledger, and only after that is the lock released. Returns the event's
    /// result and the warning to print. When there is none and records were
    /// dropped with an event that failed, the exit hook warns.
    pub(crate) fn hand_over(
        &self,
        name: &str,
        append: impl FnOnce(&[HeldRecord]) -> AppendedWith,
    ) -> (anyhow::Result<()>, Option<String>) {
        let held = self.held.take();
        self.note_held(false);
        let session_id = held.session_id.as_deref();
        let line = |line: LedgerRecord| append_or_warn(self.ledger_root.as_deref(), &line);
        let appended = append(&held.records);
        let mut warning = None;
        let mut dropped = false;
        for (record, outcome) in held.records.iter().zip(appended.held) {
            match (outcome, &record.payload) {
                (HeldOutcome::Written, EventPayload::DeciderConsulted(c)) => {
                    line(LedgerRecord::consulted(name, session_id, c.clone()));
                }
                (HeldOutcome::Written, EventPayload::DeciderChecked(c)) => {
                    line(LedgerRecord::checked(name, session_id, c.clone()));
                }
                (HeldOutcome::Failed(e), _) => {
                    let text = "warning: failed to record what the classifier was asked on trial";
                    warning.get_or_insert(format!("{text}: {e}"));
                }
                // Nothing is said of it when the event was written: until a
                // session store can write a record, that is every trial.
                (HeldOutcome::Dropped, _) => dropped = true,
                _ => {}
            }
        }
        if dropped && appended.event.is_err() && warning.is_none() {
            self.lost.set(true);
            self.note_held(false);
        }
        (appended.event, warning)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::decider_port::try_decider_lock;
    use crate::decider::check::DeciderCheck;
    use crate::decider::ledger::ledger_path;
    use crate::decider::record::{ConsultationOutcome, DeciderConsultation};
    use crate::decider::types::SettingOrigin;
    use crate::engine::types::StateFileHeader;
    use crate::session::append_with;
    use crate::session::local::LocalBackend;

    fn removed(key: &str) -> EventPayload {
        EventPayload::ContextRemoved {
            key: key.to_string(),
            writer: None,
        }
    }

    fn consulted(visit_seq: u64) -> EventPayload {
        EventPayload::DeciderConsulted(DeciderConsultation {
            state: "review".to_string(),
            visit_seq,
            provider: "fake".to_string(),
            model: "m".to_string(),
            input_sha256: None,
            outcome: ConsultationOutcome::NotApplied,
            error_class: None,
            latency_ms: 1,
            directive_bytes: 1,
            endpoint_origin: SettingOrigin::Default,
            fields: Default::default(),
            input_tokens: None,
            output_tokens: None,
            unread_usage_attempts: 0,
            reason: None,
            input_label: None,
            input_bytes: None,
        })
    }

    fn checked(visit_seq: u64) -> EventPayload {
        let check: DeciderCheck = serde_json::from_value(serde_json::json!({
            "state": "review", "visit_seq": visit_seq, "gate": "tone", "rule_id": "r",
            "rule_ref": "docs/r.md", "declaration_hash": "h", "mode": "shadow", "threshold": 0.9,
            "outcome": "fail", "blocked": false, "provider": "fake", "model": "m",
            "probabilities": {}, "attempts": 1, "latency_ms": 1,
        }))
        .unwrap();
        EventPayload::DeciderChecked(check)
    }

    /// Hand over what `trials` holds; the store writes every record. Returns
    /// what it was given.
    fn hand_over_all(trials: &TrialHolder) -> Vec<HeldRecord> {
        let mut seen = Vec::new();
        let (result, warning) = trials.hand_over("wf", |given| {
            seen = given.to_vec();
            AppendedWith {
                event: Ok(()),
                held: given.iter().map(|_| HeldOutcome::Written).collect(),
            }
        });
        assert!(result.is_ok() && warning.is_none());
        seen
    }

    fn held(payload: EventPayload, timestamp: &str) -> HeldRecord {
        HeldRecord {
            payload,
            timestamp: timestamp.to_string(),
            visit_seq: 2,
        }
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// The most a test allows something to take; only a hung run gets there.
    #[cfg(unix)]
    const HUNG: Duration = Duration::from_secs(60);

    /// What `lock` gives, for a lock the test itself let go. It can take a
    /// moment: a process that another test starts shares the lock until its
    /// program runs.
    #[cfg(unix)]
    fn soon<T>(lock: impl Fn() -> Option<T>) -> T {
        let since = Instant::now();
        loop {
            if let Some(hold) = lock() {
                return hold;
            }
            let waited = since.elapsed();
            assert!(waited < HUNG, "still taken after {waited:?}");
            std::thread::sleep(LOCK_POLL);
        }
    }

    #[test]
    fn only_the_time_in_a_span_is_taken_off_the_account() {
        let start = Instant::now();
        let at = |millis| start + ms(millis);
        let account = TrialAccount::new(ms(2000));
        assert_eq!(account.left(at(700)), ms(2000), "before any span");
        account.open(at(1000), Duration::ZERO);
        assert_eq!(account.left(at(1000)), ms(2000));
        assert_eq!(account.left(at(1300)), ms(1700), "it falls in the span");
        account.close(at(1400));
        assert_eq!(account.left(at(9000)), ms(1600), "between two spans");
        account.open(at(9000), Duration::ZERO);
        assert_eq!(account.left(at(9100)), ms(1500), "the spans add up");
        assert_eq!(account.left(at(20_000)), Duration::ZERO);
        account.close(at(20_000));
        assert_eq!(account.left(at(20_000)), Duration::ZERO);
    }

    #[test]
    fn a_states_checks_leave_500_ms_for_its_question() {
        let start = Instant::now();
        let at = |millis| start + ms(millis);
        // What the checks may use, and what is there for a question after it.
        for (reserve, given, left) in [(QUESTION_TIME, 1500, 500), (Duration::ZERO, 2000, 0)] {
            let account = TrialAccount::new(TRIAL_LIMIT);
            account.open(start, reserve);
            assert_eq!(account.left(start), ms(given));
            assert_eq!(command_time(account.left(start)), Some(ms(given - 200)));
            assert_eq!(account.left(at(given)), Duration::ZERO);
            account.close(at(given));
            account.open(at(5000), Duration::ZERO);
            assert_eq!(account.left(at(5000)), ms(left));
        }
        let holder = TrialHolder::new(None, QUESTION_TIME);
        let span = holder.span(true);
        assert_eq!(holder.time_left(), Duration::ZERO);
        drop(span);
    }

    #[test]
    fn a_command_gets_the_time_left_less_that_for_ending_it() {
        assert_eq!(command_time(ms(2000)), Some(ms(1800)));
        assert_eq!(command_time(ms(250)), Some(ms(50)));
        assert_eq!(command_time(ms(249)), None);
        assert_eq!(command_time(Duration::ZERO), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_written_record_reaches_the_ledger() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("koto");
        let lock = || try_trial_lock(tmp.path());
        let trials = TrialHolder::new(Some(root.clone()), TRIAL_LIMIT);
        // The visits 1 to 5 tell the consultations apart.
        let mut records = vec![held(removed("read"), "then")];
        records.extend((1..=5).map(|visit| held(consulted(visit), "then")));
        let guard = VisitGuard::new(trials.lock(tmp.path()).expect("the lock is free"));
        trials.hold(records.clone(), Some("id-1".to_string()), guard);

        let (result, warning) = trials.hand_over("wf", |given| {
            assert_eq!(given, records);
            assert!(lock().is_none(), "the lock is kept until now");
            AppendedWith {
                event: Err(anyhow::anyhow!("the event's own")),
                held: vec![
                    HeldOutcome::Written,
                    HeldOutcome::Written,
                    HeldOutcome::Dropped,
                    HeldOutcome::Failed(anyhow::anyhow!("first")),
                    HeldOutcome::Failed(anyhow::anyhow!("second")),
                    HeldOutcome::Written,
                ],
            }
        });
        assert_eq!(result.unwrap_err().to_string(), "the event's own");
        let warning = warning.expect("one warning");
        assert!(warning.ends_with(": first"), "{warning}");
        drop(soon(lock));
        let ledger = || std::fs::read_to_string(ledger_path(&root)).unwrap();
        let visits: Vec<(serde_json::Value, serde_json::Value)> = ledger()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .map(|l| (l["session_id"].clone(), l["visit_seq"].clone()))
            .collect();
        assert_eq!(
            visits,
            [("id-1".into(), 1.into()), ("id-1".into(), 5.into())]
        );

        let before = ledger();
        let (result, warning) = trials.hand_over("wf", |given| {
            assert!(given.is_empty(), "handed over once");
            AppendedWith {
                event: Ok(()),
                held: Vec::new(),
            }
        });
        assert!(result.is_ok() && warning.is_none());
        assert_eq!(ledger(), before);
    }

    /// Two trials of one command: the later one replaces nothing, takes no
    /// second lock, and the lock is free only when both went out.
    #[cfg(unix)]
    #[test]
    fn several_trials_go_out_in_order_under_one_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let trials = TrialHolder::new(Some(tmp.path().join("koto")), TRIAL_LIMIT);
        let other = TrialHolder::new(None, Duration::ZERO);
        let records = [checked(1), removed("read"), consulted(1)].map(|p| held(p, "then"));

        let first = trials.lock(tmp.path()).expect("the lock is free");
        assert!(other.lock(tmp.path()).is_none(), "another command's trial");
        assert!(
            try_decider_lock(tmp.path()).is_some(),
            "a stable use's lock is free"
        );
        trials.hold(records[..1].to_vec(), None, VisitGuard::new(first));
        let second = trials.lock(tmp.path()).expect("this command's own");
        trials.hold(records[1..].to_vec(), None, VisitGuard::new(second));
        assert!(other.lock(tmp.path()).is_none(), "kept for both");

        assert_eq!(hand_over_all(&trials), records);
        drop(soon(|| other.lock(tmp.path())));
        assert!(hand_over_all(&trials).is_empty(), "handed over once");
    }

    /// A trial that left no record keeps nothing locked, and the command's
    /// next one takes the lock anew.
    #[cfg(unix)]
    #[test]
    fn a_trial_that_left_nothing_lets_the_lock_go() {
        let tmp = tempfile::TempDir::new().unwrap();
        // With no time each lock is tried once.
        let trials = TrialHolder::new(None, Duration::ZERO);
        let other = TrialHolder::new(None, Duration::ZERO);
        drop(trials.lock(tmp.path()).expect("the lock is free"));
        let taken = soon(|| other.lock(tmp.path()));
        assert!(trials.lock(tmp.path()).is_none(), "no stale share");
        drop(taken);
        drop(soon(|| trials.lock(tmp.path())));
    }

    #[test]
    fn only_a_written_check_reaches_the_ledger() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("koto");
        let trials = TrialHolder::new(Some(root.clone()), TRIAL_LIMIT);
        let records = (1..=3).map(|visit| held(checked(visit), "then")).collect();
        trials.hold(records, Some("id-1".to_string()), VisitGuard::none());
        let (result, warning) = trials.hand_over("wf", |_| {
            assert!(!ledger_path(&root).exists(), "no line before the event");
            AppendedWith {
                event: Ok(()),
                held: vec![
                    HeldOutcome::Dropped,
                    HeldOutcome::Written,
                    HeldOutcome::Failed(anyhow::anyhow!("full")),
                ],
            }
        });
        assert!(result.is_ok() && warning.is_some());
        let ledger = std::fs::read_to_string(ledger_path(&root)).unwrap();
        let lines: Vec<serde_json::Value> = ledger
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{ledger}");
        assert_eq!(
            (&lines[0]["kind"], &lines[0]["visit_seq"]),
            (&"checked".into(), &2.into())
        );
        assert_eq!(lines[0]["session_id"], "id-1");
    }

    /// Records that went down with the event are lost and the exit hook says
    /// so, unless a warning of their own was printed.
    #[test]
    fn a_record_lost_with_its_event_is_warned_of_once() {
        let failed = || HeldOutcome::Failed(anyhow::anyhow!("full"));
        let give = |trials: &TrialHolder, written: bool, outcome: HeldOutcome| {
            trials.hold(
                vec![held(removed("read"), "then")],
                None,
                VisitGuard::none(),
            );
            let event = match written {
                true => Ok(()),
                false => Err(anyhow::anyhow!("the event's own")),
            };
            let held = vec![outcome];
            let (_, warning) = trials.hand_over("wf", |_| AppendedWith { event, held });
            let flag = trials.unwritten.borrow();
            let at_exit = flag.as_ref().unwrap().load(Ordering::SeqCst);
            (warning.is_some(), at_exit)
        };
        // Whether the hand-over gives a warning, and whether the exit does.
        for (written, outcome, expected) in [
            (false, HeldOutcome::Dropped, (false, true)),
            (false, failed(), (true, false)),
            (true, HeldOutcome::Dropped, (false, false)),
        ] {
            let trials = TrialHolder::new(None, TRIAL_LIMIT);
            let case = format!("event written: {written}, {outcome:?}");
            assert_eq!(give(&trials, written, outcome), expected, "{case}");
        }

        let trials = TrialHolder::new(None, TRIAL_LIMIT);
        give(&trials, false, HeldOutcome::Dropped);
        let later = give(&trials, true, HeldOutcome::Written);
        assert_eq!(later, (false, true), "the earlier loss stands");
    }

    #[test]
    fn a_held_record_keeps_its_time() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        backend.create("wf").unwrap();
        let header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "workflow": "wf", "template_hash": "0", "created_at": "now",
        }))
        .unwrap();
        backend.init_state_file("wf", header, Vec::new()).unwrap();
        let trials = TrialHolder::new(Some(tmp.path().join("koto")), TRIAL_LIMIT);
        let (earlier, now) = ("2026-01-01T00:00:01.000Z", "2026-01-01T00:00:09.000Z");
        trials.hold(vec![held(consulted(2), earlier)], None, VisitGuard::none());
        let append = |p: &EventPayload, t: &str| backend.append_event("wf", p, t);
        let (result, warning) = trials.hand_over("wf", |given| {
            append_with(append, &removed("event"), now, given, true)
        });
        assert!(result.is_ok() && warning.is_none());
        let (_, events) = backend.read_events("wf").unwrap();
        let times: Vec<(&str, &str)> = events
            .iter()
            .map(|e| (e.event_type.as_str(), e.timestamp.as_str()))
            .collect();
        assert_eq!(
            times,
            [("decider_consulted", earlier), ("context_removed", now)]
        );
    }
}
