//! The records of a question on trial, held until `koto next` writes an
//! event of its own.
//!
//! A trial's answer never applies, so the engine's loop appends nothing for
//! it. The decider port passes its records on to a [`TrialHolder`]
//! ([`DeciderPort::hold_trial`](crate::engine::decider::DeciderPort::hold_trial)),
//! and the holder gives them to the session together with the first event that
//! `handle_next` appends through [`TrialHolder::append`]. An event appended in
//! another way, such as a finished batch's, goes into the log without them.
//! The holder outlives the port, and keeps the visit's `decider.lock` until
//! then, so no other `koto next` asks the same question in between.
//!
//! A command that ends before such an event loses the records, and the next
//! one on the visit may ask again.

use std::cell::RefCell;
use std::path::PathBuf;

use crate::decider::ledger::{append_or_warn, LedgerRecord};
use crate::engine::decider::VisitGuard;
use crate::engine::types::EventPayload;
use crate::session::{AppendedWith, HeldOutcome, HeldRecord, SessionBackend};

/// What one trial left to be written.
struct Held {
    records: Vec<HeldRecord>,
    session_id: Option<String>,
    /// Releases `decider.lock` when dropped.
    _guard: VisitGuard,
}

/// Holds a command's trial records. See the module documentation.
pub struct TrialHolder {
    ledger_root: Option<PathBuf>,
    held: RefCell<Option<Held>>,
}

impl TrialHolder {
    /// `ledger_root` (`~/.koto`) is where the ledger's `consulted` records
    /// go; `None` means there is no home directory.
    pub fn new(ledger_root: Option<PathBuf>) -> Self {
        TrialHolder {
            ledger_root,
            held: RefCell::new(None),
        }
    }

    /// Keep `records` and the visit's lock for the next
    /// [`append`](Self::append). `session_id` is the session header's.
    pub fn hold(&self, records: Vec<HeldRecord>, session_id: Option<String>, guard: VisitGuard) {
        self.held.replace(Some(Held {
            records,
            session_id,
            _guard: guard,
        }));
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
    /// consultation it wrote then gets its line in the ledger, and only
    /// after that is the lock released. Returns the event's result and the
    /// warning to print.
    fn hand_over(
        &self,
        name: &str,
        append: impl FnOnce(&[HeldRecord]) -> AppendedWith,
    ) -> (anyhow::Result<()>, Option<String>) {
        let Some(held) = self.held.take() else {
            return (append(&[]).event, None);
        };
        let appended = append(&held.records);
        let mut warning = None;
        for (record, outcome) in held.records.iter().zip(appended.held) {
            match (outcome, &record.payload) {
                (HeldOutcome::Written, EventPayload::DeciderConsulted(c)) => {
                    let session_id = held.session_id.as_deref();
                    let line = LedgerRecord::consulted(name, session_id, c.clone());
                    append_or_warn(self.ledger_root.as_deref(), &line);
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
        let lock = || try_decider_lock(tmp.path());
        let trials = TrialHolder::new(Some(root.clone()));
        // The visits 1 to 5 tell the consultations apart.
        let mut records = vec![held(removed("read"), "then")];
        records.extend((1..=5).map(|visit| held(consulted(visit), "then")));
        let guard = VisitGuard::new(lock().expect("the lock is free"));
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
