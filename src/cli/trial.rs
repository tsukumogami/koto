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
//! A command that ends before such an event loses the records, and the next
//! one on the visit may ask again.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use crate::cli::check_evaluator::{ConsultBudget, UnitBudget};
use crate::cli::decider_port::{try_trial_lock, LockHold};
use crate::decider::ledger::{append_or_warn, LedgerRecord};
use crate::engine::decider::VisitGuard;
use crate::engine::types::EventPayload;
use crate::session::{AppendedWith, HeldOutcome, HeldRecord, SessionBackend};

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
}

impl TrialHolder {
    /// `ledger_root` (`~/.koto`) is where the ledger's records go; `None`
    /// means there is no home directory.
    pub fn new(ledger_root: Option<PathBuf>) -> Self {
        TrialHolder {
            ledger_root,
            held: RefCell::default(),
            lock: RefCell::default(),
            budget: ConsultBudget::new(),
            unit_budget: UnitBudget::new(),
        }
    }

    /// A share of the trial lock in `session_dir`: of the one this command
    /// already holds, or of a new one, which is tried once and never waited
    /// for. `None` when another command has it.
    pub fn lock(&self, session_dir: &Path) -> Option<Rc<LockHold>> {
        if let Some(hold) = self.lock.borrow().upgrade() {
            return Some(hold);
        }
        let hold = Rc::new(try_trial_lock(session_dir)?);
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
    /// result and the warning to print.
    fn hand_over(
        &self,
        name: &str,
        append: impl FnOnce(&[HeldRecord]) -> AppendedWith,
    ) -> (anyhow::Result<()>, Option<String>) {
        let held = self.held.take();
        let session_id = held.session_id.as_deref();
        let line = |line: LedgerRecord| append_or_warn(self.ledger_root.as_deref(), &line);
        let appended = append(&held.records);
        let mut warning = None;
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
                // Nothing is said of a dropped record: until a session store
                // can write one, that is every trial.
                _ => {}
            }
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

    #[cfg(unix)]
    #[test]
    fn only_a_written_record_reaches_the_ledger() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("koto");
        let lock = || try_trial_lock(tmp.path());
        let trials = TrialHolder::new(Some(root.clone()));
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
        assert!(lock().is_some(), "the lock is released");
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
        let trials = TrialHolder::new(Some(tmp.path().join("koto")));
        let other = TrialHolder::new(None);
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
        assert!(other.lock(tmp.path()).is_some(), "released");
        assert!(hand_over_all(&trials).is_empty(), "handed over once");
    }

    /// A trial that left no record keeps nothing locked, and the command's
    /// next one takes the lock anew.
    #[cfg(unix)]
    #[test]
    fn a_trial_that_left_nothing_lets_the_lock_go() {
        let tmp = tempfile::TempDir::new().unwrap();
        let trials = TrialHolder::new(None);
        let other = TrialHolder::new(None);
        drop(trials.lock(tmp.path()).expect("the lock is free"));
        let taken = other.lock(tmp.path()).expect("let go");
        assert!(trials.lock(tmp.path()).is_none(), "no stale share");
        drop(taken);
        assert!(trials.lock(tmp.path()).is_some());
    }

    #[test]
    fn only_a_written_check_reaches_the_ledger() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("koto");
        let trials = TrialHolder::new(Some(root.clone()));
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
        let trials = TrialHolder::new(Some(tmp.path().join("koto")));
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
