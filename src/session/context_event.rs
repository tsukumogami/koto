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
/// `left` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEventFailed {
    pub session: String,
    pub key: String,
    pub(crate) left: LogLeft,
    pub cause: String,
}

impl ContextEventFailed {
    /// `e`, the failure of the append of `event` to the log of `session`
    /// after its content was stored, as this error. An `event` that adds no
    /// context key leaves `e` as it is.
    ///
    /// The caller passes no refusal of the whole write (a fence, another
    /// session under the name, a session conflict): that one has its own
    /// type and its own advice.
    pub(crate) fn wrap(session: &str, event: &EventPayload, e: anyhow::Error) -> anyhow::Error {
        let EventPayload::ContextAdded { key, .. } = event else {
            return e;
        };
        let left = match e.downcast_ref::<AppendFailed>() {
            Some(failed) => failed.left,
            // A corrupted log refuses the next append too.
            None if e.is::<EngineError>() => LogLeft::Unappendable,
            None => LogLeft::Appendable,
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
            LogLeft::Appendable => write!(
                f,
                ", but its context_added event couldn't be written to the session's log: \
                 {cause}. Run the same command again to add the event."
            ),
            LogLeft::Unappendable => write!(
                f,
                ", but its context_added event couldn't be written to the session's log: {cause}"
            ),
            LogLeft::Unfinished => write!(
                f,
                ", but its context_added event isn't in the session's log, which ends in an \
                 unfinished line: {cause}"
            ),
            LogLeft::Whole => write!(
                f,
                " and its context_added event is in the session's log, but koto couldn't \
                 confirm that the log is on disk: {cause}"
            ),
        }
    }
}

impl std::error::Error for ContextEventFailed {}

/// `koto context add` stored `key` of `session` on this host, and the bucket
/// didn't confirm its upload, for `cause` (koto#1369).
///
/// The add goes on to write its event and then fails with this error, so it
/// only surfaces once the whole write is on this host. That's why it names
/// the flush: a second add would write a second event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextUploadFailed {
    pub(crate) session: String,
    pub(crate) key: String,
    pub(crate) cause: String,
}

impl std::fmt::Display for ContextUploadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cloud sync: context key '{}' of session '{}' and its context_added event are \
             stored on this host, but its upload to the bucket failed and the bucket's manifest \
             leaves it out until a later push uploads it; run `koto session flush {}` once the \
             bucket answers: {}",
            self.key, self.session, self.session, self.cause
        )
    }
}

impl std::error::Error for ContextUploadFailed {}
