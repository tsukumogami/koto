//! The decider, its source labels and the authority, as a decision body
//! stores them. Resolving a decider from koto's variables and flags stays
//! in koto.

use serde::{Deserialize, Serialize};

/// The longest handle or check name stored, in bytes.
pub const MAX_HANDLE_BYTES: usize = 256;

/// The surface of a person's answer entered through a program acting for
/// them. Only the program route writes it; the shared `--surface` flag
/// refuses it.
pub const PROGRAM_SURFACE: &str = "program";

/// The surface of a person's answer whose harness record shows that a program
/// hosts the session it was given in. Only koto's own read of the record
/// writes it; the shared `--surface` flag refuses it.
pub const HOSTED_SURFACE: &str = "hosted";

/// Where an identity value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Observed,
    Handed,
}

/// A value and its source label (R9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sourced {
    pub value: String,
    pub source: Source,
}

impl Sourced {
    pub fn observed(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            source: Source::Observed,
        }
    }

    pub fn handed(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            source: Source::Handed,
        }
    }
}

/// The deciding session as koto observes it: its name, the harness session
/// identifier (empty unless id-shaped, R47) and the anchor (empty unless
/// `KOTO_ANCHOR` names a readable one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entering {
    pub session: Sourced,
    pub harness: Sourced,
    pub anchor: Sourced,
}

/// A person named on a `relay` without a link that qualifies: kept as a
/// handed note while the entering session is the decider (R9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonNote {
    pub handle: Sourced,
    pub surface: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Who decided (R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Decider {
    Session {
        session: Sourced,
        harness: Sourced,
        anchor: Sourced,
        agent: Sourced,
        /// Whether koto filled the decider in for a gate pass nobody named
        /// one for (R24). `koto decisions record` never defaults.
        defaulted: bool,
        /// Whether nothing established a decider: the session decider of a
        /// `refused` gate pass, with empty harness and anchor and agent
        /// `unknown` (R24). Absent from the body when false.
        #[serde(default, skip_serializing_if = "is_false")]
        unestablished: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<PersonNote>,
    },
    Person {
        handle: Sourced,
        surface: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<String>,
        entering: Entering,
        /// The program that entered the person's answer for them, present
        /// only with surface [`PROGRAM_SURFACE`]. Absent from the body when
        /// unset, so a person decider without one reads as it always has.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        program: Option<String>,
    },
    Check {
        name: Sourced,
        /// The session that ran the check.
        session: Sourced,
    },
}

impl Decider {
    /// `session`, `person` or `check`.
    pub fn kind(&self) -> &'static str {
        match self {
            Decider::Session { .. } => "session",
            Decider::Person { .. } => "person",
            Decider::Check { .. } => "check",
        }
    }

    pub fn unestablished(&self) -> bool {
        matches!(
            self,
            Decider::Session {
                unestablished: true,
                ..
            }
        )
    }

    pub fn defaulted(&self) -> bool {
        matches!(
            self,
            Decider::Session {
                defaulted: true,
                ..
            }
        )
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The decider of a gate pass refused for want of one (R24): the koto
/// session with empty harness and anchor, agent `unknown`, marked
/// `unestablished`.
pub fn unestablished(session: &str) -> Decider {
    Decider::Session {
        session: Sourced::observed(session),
        harness: Sourced::observed(""),
        anchor: Sourced::observed(""),
        agent: Sourced::observed("unknown"),
        defaulted: false,
        unestablished: true,
        note: None,
    }
}

/// The authority the decider held (R11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authority {
    /// `dispatch` for a session or check decider, `person` for a person.
    pub kind: String,
    /// Copied from the anchor's authority record; `null` when it records
    /// none. The record keeps no level today, so this is `null` until it
    /// does.
    pub level: Option<String>,
    /// The authority names the anchor's record holds, copied.
    pub grants: Vec<String>,
    /// Always `handed`: the anchor's record holds what its start was given.
    pub source: Source,
    /// The session the deciding session's nearest dispatched-by link names,
    /// or `none`.
    pub dispatcher: String,
    pub run_mode: Sourced,
}

/// Whether `value` is a handle or check name koto stores: non-empty once
/// trimmed, at most [`MAX_HANDLE_BYTES`] and free of control characters
/// (R8).
pub fn handle_ok(value: &str) -> bool {
    !(value.trim().is_empty()
        || value.len() > MAX_HANDLE_BYTES
        || value.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A person decider as every koto before the program route wrote it.
    const PERSON: &str = r#"{"kind":"person","handle":{"value":"dana","source":"handed"},"surface":"terminal","entering":{"session":{"value":"w","source":"observed"},"harness":{"value":"","source":"observed"},"anchor":{"value":"","source":"observed"}}}"#;

    /// A person decider entered through a program.
    const PROGRAM: &str = r#"{"kind":"person","handle":{"value":"dana","source":"handed"},"surface":"program","entering":{"session":{"value":"w","source":"observed"},"harness":{"value":"","source":"observed"},"anchor":{"value":"","source":"observed"}},"program":"owner-app"}"#;

    /// The previous release's decider shape: no `program` field and no
    /// `deny_unknown_fields`, as that reader parses a body.
    #[allow(dead_code)]
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "lowercase")]
    enum OldDecider {
        Session {
            session: Sourced,
        },
        Person {
            handle: Sourced,
            surface: String,
            #[serde(default)]
            link: Option<String>,
            entering: Entering,
        },
        Check {
            name: Sourced,
        },
    }

    #[test]
    fn a_person_decider_without_a_program_serializes_as_it_always_has() {
        let d: Decider = serde_json::from_str(PERSON).unwrap();
        assert!(matches!(&d, Decider::Person { program: None, .. }));
        assert_eq!(serde_json::to_string(&d).unwrap(), PERSON);
    }

    #[test]
    fn a_program_decider_round_trips_its_surface_and_program() {
        let d: Decider = serde_json::from_str(PROGRAM).unwrap();
        let Decider::Person {
            surface, program, ..
        } = &d
        else {
            panic!("not a person: {d:?}");
        };
        assert_eq!(surface, PROGRAM_SURFACE);
        assert_eq!(program.as_deref(), Some("owner-app"));
        assert_eq!(serde_json::to_string(&d).unwrap(), PROGRAM);
        let again: Decider = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(again, d);
    }

    #[test]
    fn the_previous_reader_parses_a_program_decider() {
        let old: OldDecider = serde_json::from_str(PROGRAM).unwrap();
        let OldDecider::Person { surface, .. } = old else {
            panic!("not read as a person");
        };
        assert_eq!(surface, PROGRAM_SURFACE);
    }
}
