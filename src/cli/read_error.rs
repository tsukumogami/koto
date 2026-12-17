//! The refusal a versioned read prints when it can't answer.
//!
//! A read that can't answer never prints an answer-shaped document: a
//! reader that took an empty answer for "nothing is waiting" or "no
//! blocking need" would act on a broken store as though it were a quiet
//! one. It exits non-zero and prints one object on stdout,
//! `{"v": 1, "error": {"code": "<code>", "message": "..."}}`, with no field
//! of the answer beside it. A reader treats any non-zero exit, any `error`
//! object and any `v` it doesn't know as "can't tell".
//!
//! Shared by every read that prints the `v: 1` shape (`koto wait show`
//! first), so the codes and exits mean the same thing everywhere.

use crate::exit::exit;

/// Why a versioned read couldn't answer. The message is the caller's,
/// given to [`to_json`](Self::to_json) or [`emit`](Self::emit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRefusal {
    /// No session by the name given. Exit 1.
    UnknownSession,
    /// No anchor for the harness session id given. Exit 1.
    NoAnchor,
    /// The session's log or the store couldn't be read or parsed. Exit 3.
    StoreUnreadable,
}

impl ReadRefusal {
    /// The `code` the error object carries.
    pub fn code(&self) -> &'static str {
        match self {
            ReadRefusal::UnknownSession => "unknown_session",
            ReadRefusal::NoAnchor => "no_anchor",
            ReadRefusal::StoreUnreadable => "store_unreadable",
        }
    }

    /// The process exit status.
    pub fn exit_code(&self) -> i32 {
        match self {
            ReadRefusal::UnknownSession | ReadRefusal::NoAnchor => 1,
            ReadRefusal::StoreUnreadable => 3,
        }
    }

    /// The error object in the read's `v: 1` shape.
    pub fn to_json(&self, message: &str) -> serde_json::Value {
        serde_json::json!({
            "v": 1,
            "error": {"code": self.code(), "message": message},
        })
    }

    /// Print the error object on stdout (the `--format v1` shape, the only
    /// one a versioned read has) and exit with [`exit_code`](Self::exit_code).
    pub fn emit(&self, message: &str) -> ! {
        crate::read_deadline::settle();
        println!("{}", self.to_json(message));
        exit(self.exit_code());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_refusal_has_its_code_and_exit() {
        let cases = [
            (ReadRefusal::UnknownSession, "unknown_session", 1),
            (ReadRefusal::NoAnchor, "no_anchor", 1),
            (ReadRefusal::StoreUnreadable, "store_unreadable", 3),
        ];
        for (refusal, code, exit) in cases {
            assert_eq!(refusal.code(), code);
            assert_eq!(refusal.exit_code(), exit);
            let v1 = refusal.to_json("why");
            assert_eq!(
                v1,
                serde_json::json!({"v": 1, "error": {"code": code, "message": "why"}}),
                "no answer field beside the error"
            );
        }
    }
}
