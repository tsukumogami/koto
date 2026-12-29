//! The error of a `koto context add` that stored its content and couldn't
//! write the `context_added` event to the session's log on this host
//! (koto#1340).
//!
//! Neither "applied" nor "not applied" is true of such an add, so its error
//! says which part is there and whether a second run adds the other. Both
//! stores return this one type, so the text doesn't depend on the store.
//! What the bucket is owed isn't part of it: a flush can't write the event.

use crate::engine::errors::EngineError;
use crate::engine::persistence::{AppendFailed, LogLeft};
use crate::engine::types::EventPayload;

/// `koto context add` stored `key`, and the append of its `context_added`
/// event to the log of `session` failed with `cause`, which left the log as
/// `left` says; `None` when nothing says how the log was left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEventFailed {
    pub session: String,
    pub key: String,
    pub(crate) left: Option<LogLeft>,
    pub cause: String,
}

impl ContextEventFailed {
    /// `e`, the failure of the append of `event` to the log of `session`
    /// after its content was stored, as this error. An `event` that adds no
    /// context key leaves `e` as it is.
    ///
    /// A refusal of the append ([`refused_before_append`]) stays as it is
    /// too: it has its own type and its own advice.
    ///
    /// Only an [`AppendFailed`] says that a second run adds the event. An
    /// error of another type may come from after the line went in, where a
    /// second run would write a second event, so it promises nothing. A new
    /// failure that is known to leave the log as it was has to say so with an
    /// `AppendFailed`.
    pub(crate) fn wrap(session: &str, event: &EventPayload, e: anyhow::Error) -> anyhow::Error {
        if refused_before_append(&e) {
            return e;
        }
        let left = match e.downcast_ref::<AppendFailed>() {
            Some(failed) => Some(failed.left),
            // A corrupted log refuses the next append too.
            None if e.is::<EngineError>() => Some(LogLeft::Unappendable),
            None => None,
        };
        Self::with_left(session, event, e, left)
    }

    /// [`ContextEventFailed::wrap`] for the failure `e` of a step that comes
    /// before the append, whatever its type: nothing of `event` is in the log.
    pub(crate) fn not_begun(
        session: &str,
        event: &EventPayload,
        e: anyhow::Error,
    ) -> anyhow::Error {
        Self::with_left(session, event, e, Some(LogLeft::Appendable))
    }

    fn with_left(
        session: &str,
        event: &EventPayload,
        e: anyhow::Error,
        left: Option<LogLeft>,
    ) -> anyhow::Error {
        let EventPayload::ContextAdded { key, .. } = event else {
            return e;
        };
        ContextEventFailed {
            session: session.to_string(),
            key: key.clone(),
            left,
            cause: format!("{e:#}"),
        }
        .into()
    }
}

impl std::fmt::Display for ContextEventFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "context key '{}' of session '{}' is stored",
            self.key, self.session
        )?;
        let cause = &self.cause;
        match self.left {
            Some(LogLeft::Appendable) => write!(
                f,
                ", but its context_added event couldn't be written to the session's log: \
                 {cause}. Run the same command again to add the event."
            ),
            Some(LogLeft::Unappendable) => write!(
                f,
                ", but its context_added event couldn't be written to the session's log: {cause}"
            ),
            Some(LogLeft::Unfinished) => write!(
                f,
                ", but its context_added event isn't in the session's log, which ends in an \
                 unfinished line: {cause}"
            ),
            Some(LogLeft::Whole) => write!(
                f,
                " and its context_added event is in the session's log, but koto couldn't \
                 confirm that the log is on disk: {cause}"
            ),
            None => write!(
                f,
                ", but koto can't tell whether its context_added event is in the session's log: \
                 {cause}"
            ),
        }
    }
}

impl std::error::Error for ContextEventFailed {}

/// Whether `e` refused an append before its line went in: the log holds a
/// fence, or its header names another session or another store. Any other
/// failure of an append may have left the line there.
pub(super) fn refused_before_append(e: &anyhow::Error) -> bool {
    crate::engine::persistence::session_superseded(e).is_some()
        || super::store_context::store_mismatch(e).is_some()
        || super::id_check::session_id_changed(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added() -> EventPayload {
        EventPayload::ContextAdded {
            key: "note.md".to_string(),
            hash: "0".repeat(64),
            size: 1,
            writer: None,
        }
    }

    /// An error that doesn't say how it left the log may come from after the
    /// line went in.
    #[test]
    fn an_error_of_an_unknown_type_promises_nothing() {
        let e = ContextEventFailed::wrap("s", &added(), anyhow::anyhow!("no idea"));
        let text = e.to_string();
        assert!(text.contains("is stored"), "{text}");
        assert!(text.ends_with("no idea"), "{text}");
        assert!(!text.contains("again"), "{text}");
        assert!(!text.contains("couldn't be written"), "{text}");
    }

    /// The step before the append failed, so a second run adds the event.
    #[test]
    fn a_failure_before_the_append_says_to_run_the_add_again() {
        let e = ContextEventFailed::not_begun("s", &added(), anyhow::anyhow!("no lock"));
        let text = e.to_string();
        assert!(text.contains("couldn't be written"), "{text}");
        assert!(
            text.ends_with("no lock. Run the same command again to add the event."),
            "{text}"
        );
    }
}
