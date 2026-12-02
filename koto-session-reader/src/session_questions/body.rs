//! A copy of koto's stored decision body, as the question rules read it.
//!
//! Copied from koto's `src/decisions/body.rs`, `decider.rs`, `chain.rs`,
//! `prompt.rs`, `mod.rs` and `discover.rs` (koto#877 moves the originals
//! here and drops this copy). The serde attributes and field order must stay
//! koto's: a person's answer reads verified only when the seal over this
//! type's serialization matches the one koto wrote, so a drift here reads
//! every such answer as a remote session's. `tests/session_questions_pin_test.rs`
//! fails when a copied region of koto changes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::types::SupersedeActor;

// ---- koto src/decisions/mod.rs ----

pub const ID_WIDTH: usize = 12;
pub const FORMAT_VERSION: u32 = 1;

/// Whether `id` is a decision id: exactly [`ID_WIDTH`] ASCII digits.
pub fn is_decision_id(id: &str) -> bool {
    id.len() == ID_WIDTH && id.bytes().all(|b| b.is_ascii_digit())
}

// ---- koto src/discover.rs ----

const MAX_NAME_LENGTH: usize = 255;

/// koto's session-name rule, as a yes or no.
pub fn valid_workflow_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_LENGTH {
        return false;
    }
    if name.bytes().any(|b| b == 0) || name.contains('~') {
        return false;
    }
    name.chars().enumerate().all(|(i, c)| {
        if i == 0 {
            c.is_ascii_alphanumeric()
        } else {
            c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_'
        }
    })
}

// ---- koto src/decisions/decider.rs ----

pub const MAX_HANDLE_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Observed,
    Handed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sourced {
    pub value: String,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entering {
    pub session: Sourced,
    pub harness: Sourced,
    pub anchor: Sourced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonNote {
    pub handle: Sourced,
    pub surface: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Decider {
    Session {
        session: Sourced,
        harness: Sourced,
        anchor: Sourced,
        agent: Sourced,
        defaulted: bool,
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
    },
    Check {
        name: Sourced,
        session: Sourced,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authority {
    pub kind: String,
    pub level: Option<String>,
    pub grants: Vec<String>,
    pub source: Source,
    pub dispatcher: String,
    pub run_mode: Sourced,
}

/// Whether `value` is a handle koto accepts.
pub fn check_handle(value: &str) -> bool {
    !(value.trim().is_empty()
        || value.len() > MAX_HANDLE_BYTES
        || value.chars().any(char::is_control))
}

// ---- koto src/decisions/chain.rs ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainLink {
    pub session: String,
    pub via: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSnapshot {
    pub links: Vec<ChainLink>,
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathStep {
    pub session: String,
    pub via: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<SupersedeActor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

// ---- koto src/decisions/prompt.rs ----

pub const VERIFIED: &str = "verified";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    pub harness: String,
    pub call: String,
    pub position: u32,
    pub mark: Sourced,
}

// ---- koto src/decisions/body.rs ----

pub const MAX_BODY_BYTES: usize = 16 * 1024;

pub const KINDS: [(&str, &[&str]); 11] = [
    ("accept", &["accepted", "rejected"]),
    ("merge", &["merged"]),
    ("gate-pass", &["passed"]),
    ("escalate", &["escalated"]),
    ("decline-escalation", &["kept"]),
    ("judgment", &["settled"]),
    ("verdict", &["pass", "fail", "inconclusive"]),
    ("reverse", &["reversed"]),
    ("refused", &["refused"]),
    ("answer", &["answered", "settled", "withdrawn"]),
    ("readdress", &["passed"]),
];

pub fn outcomes_of(kind: &str) -> Option<&'static [&'static str]> {
    KINDS.iter().find(|(k, _)| *k == kind).map(|(_, o)| *o)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub name: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasisRef {
    pub session: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionBody {
    pub v: u32,
    pub id: String,
    pub session: SessionRef,
    pub time: String,
    pub state: String,
    pub log_seq: u64,
    pub kind: String,
    pub outcome: String,
    pub subject: BTreeMap<String, Value>,
    pub decider: Decider,
    pub authority: Authority,
    pub chain: ChainSnapshot,
    #[serde(default)]
    pub basis: Vec<BasisRef>,
    #[serde(default)]
    pub evidence: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<PathStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compensating: Option<Compensating>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Prompt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub name: String,
    pub id: String,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compensating {
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<BasisRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversal: Option<BasisRef>,
}

impl DecisionBody {
    /// Parse stored bytes with koto's integrity checks.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_BODY_BYTES {
            return Err(format!("body is larger than {MAX_BODY_BYTES} bytes"));
        }
        let body: DecisionBody =
            serde_json::from_slice(bytes).map_err(|e| format!("body doesn't parse: {e}"))?;
        if body.v != FORMAT_VERSION {
            return Err(format!("body is format version {}", body.v));
        }
        if !is_decision_id(&body.id) {
            return Err("body's id isn't a decision id".to_string());
        }
        if outcomes_of(&body.kind).is_none_or(|o| !o.contains(&body.outcome.as_str())) {
            return Err("body's kind or outcome isn't one koto knows".to_string());
        }
        if body.kind == "reverse" {
            let target_ok = body
                .target
                .as_ref()
                .is_some_and(|t| is_decision_id(&t.decision));
            let standing_ok = body
                .standing
                .as_deref()
                .is_some_and(|s| s == "verified" || s == "asserted");
            if !target_ok || !standing_ok || body.path.is_none() {
                return Err("a reversal's body lacks its target, standing or path".to_string());
            }
        }
        if body.kind == "answer"
            && body
                .target
                .as_ref()
                .is_none_or(|t| !is_decision_id(&t.decision))
        {
            return Err("an answer's body lacks the question it answers".to_string());
        }
        if body.kind == "readdress"
            && body
                .target
                .as_ref()
                .is_none_or(|t| !is_decision_id(&t.decision))
        {
            return Err("a pass-up's body lacks the question it passes up".to_string());
        }
        if let Some(p) = &body.prompt {
            let person = matches!(body.decider, Decider::Person { .. });
            if body.kind != "answer" || !person {
                return Err("only a person's answer carries a question prompt".to_string());
            }
            if p.mark.value != VERIFIED || p.mark.source != Source::Observed || p.position == 0 {
                return Err("an answer's question prompt isn't one koto verified".to_string());
            }
        }
        Ok(body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    Session(String),
    Anchor(String),
    Person(String),
    Untyped(String),
}

impl Recipient {
    pub fn parse(value: &str) -> Self {
        let typed = value.split_once(':').and_then(|(kind, rest)| match kind {
            "session" if valid_workflow_name(rest) => Some(Recipient::Session(rest.to_string())),
            "anchor" if valid_workflow_name(rest) => Some(Recipient::Anchor(rest.to_string())),
            "person" if check_handle(rest) => Some(Recipient::Person(rest.to_string())),
            _ => None,
        });
        typed.unwrap_or_else(|| Recipient::Untyped(value.to_string()))
    }
}
