//! The refusal shape a v1 read prints when it can't answer.
//!
//! A reader of a `--format v1` answer needs to tell "nothing is recorded
//! there" from "koto couldn't read the store". Each read that takes
//! `--format v1` refuses through [`ReadRefusal`], which prints one JSON
//! object on stdout and exits with the code its kind names:
//!
//! ```json
//! {"v":1,"error":{"code":"unknown_session","message":"..."}}
//! ```
//!
//! `unknown_session` and `no_anchor` exit 1: the store was read and holds
//! no such session or anchor. `store_unreadable` exits 3: the store
//! couldn't be read, so nothing is known about what it holds.

use serde_json::json;

/// The version of the refusal object.
pub const FORMAT_VERSION: u32 = 1;

/// Why a v1 read refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRefusal {
    /// The store was read and holds no session by the name given.
    UnknownSession,
    /// The name is an anchor's and the store holds no anchor by it.
    NoAnchor,
    /// The store couldn't be read.
    StoreUnreadable,
}

impl ReadRefusal {
    /// The code the refusal object carries.
    pub fn code(self) -> &'static str {
        match self {
            ReadRefusal::UnknownSession => "unknown_session",
            ReadRefusal::NoAnchor => "no_anchor",
            ReadRefusal::StoreUnreadable => "store_unreadable",
        }
    }

    /// The exit code the refusal ends the process with.
    pub fn exit_code(self) -> i32 {
        match self {
            ReadRefusal::UnknownSession | ReadRefusal::NoAnchor => 1,
            ReadRefusal::StoreUnreadable => 3,
        }
    }

    /// The refusal object, with `message` as its text.
    pub fn to_json(self, message: &str) -> serde_json::Value {
        json!({
            "v": FORMAT_VERSION,
            "error": {"code": self.code(), "message": message},
        })
    }

    /// Print the refusal object on stdout and end the process.
    pub fn emit(self, message: &str) -> ! {
        crate::read_deadline::settle();
        println!(
            "{}",
            serde_json::to_string(&self.to_json(message)).unwrap_or_default()
        );
        crate::exit::exit(self.exit_code());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_has_its_code_and_exit() {
        let cases = [
            (ReadRefusal::UnknownSession, "unknown_session", 1),
            (ReadRefusal::NoAnchor, "no_anchor", 1),
            (ReadRefusal::StoreUnreadable, "store_unreadable", 3),
        ];
        for (kind, code, exit) in cases {
            assert_eq!(kind.code(), code);
            assert_eq!(kind.exit_code(), exit);
        }
    }

    #[test]
    fn the_object_has_exactly_v_and_error() {
        let out = ReadRefusal::NoAnchor.to_json("no anchor named 'anchor-x'");
        let top: Vec<&String> = out.as_object().unwrap().keys().collect();
        assert_eq!(top, ["error", "v"]);
        assert_eq!(out["v"], 1);
        let error: Vec<&String> = out["error"].as_object().unwrap().keys().collect();
        assert_eq!(error, ["code", "message"]);
        assert_eq!(out["error"]["code"], "no_anchor");
        assert_eq!(out["error"]["message"], "no anchor named 'anchor-x'");
    }
}
