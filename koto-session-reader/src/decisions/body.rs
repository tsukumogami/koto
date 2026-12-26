//! The decision body: kinds and outcomes (PRD R1), the fields every
//! decision carries (R3) and the size caps, with the parse every reader
//! applies. Validating a caller's request stays in koto.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::chain::ChainSnapshot;
use super::decider::{Authority, Decider};
use super::{is_decision_id, FORMAT_VERSION};

/// The largest body a writer stores or a reader parses.
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// The largest reason, in bytes.
pub const MAX_REASON_BYTES: usize = 4 * 1024;

/// The most `basis` and `evidence` entries one decision carries.
pub const MAX_LIST_ENTRIES: usize = 64;

/// The values an escalation's `need` subject field takes: an ordinary
/// question (`decision`, the reading of an escalation with no `need`), or a
/// need its raiser can't settle for itself.
pub const NEEDS: [&str; 3] = ["decision", "credential", "reserved-step"];

/// The largest `label` an escalation carries, in bytes.
pub const MAX_LABEL_BYTES: usize = 128;

/// The kinds of need an escalation's `need_kind` subject field takes. An
/// escalation with no `need_kind` reads as an `ask`. The field is named
/// `need_kind`, not `kind`, because the open reads already print a `kind`
/// meaning the question's lifecycle state.
pub const NEED_KINDS: [&str; 4] = ["ask", "action", "check", "review"];

/// The closed set of meanings a need's option carries.
pub const MEANINGS: [&str; 4] = ["confirmed", "declined", "overturned", "done"];

/// The meanings a need of `kind` admits on its options, or `None` for a
/// kind outside [`NEED_KINDS`].
pub fn meanings_for(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        "ask" | "review" => Some(&["confirmed", "declined", "overturned"]),
        "action" => Some(&["done", "declined"]),
        "check" => Some(&["confirmed", "overturned"]),
        _ => None,
    }
}

/// The closed set of kinds and, for each, its closed set of outcomes (R1).
pub const KINDS: [(&str, &[&str]); 14] = [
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
    ("carried", &["carried"]),
    ("moot", &["moot"]),
    ("settled-on-intent", &["settled-on-intent"]),
];

/// The lifecycle kinds: entries aimed at a question that move it to
/// another holder (`carried`) or close it without an answer (`moot`,
/// `settled-on-intent`). Each is stored in the writer's aimed area for the
/// raiser, like an answer, and is judged against its writer rule on read.
pub const LIFECYCLE_KINDS: [&str; 3] = ["carried", "moot", "settled-on-intent"];

/// The subject fields each lifecycle kind requires, beside the question's
/// `session` and `id`, and the ones it may carry.
pub fn lifecycle_fields(kind: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match kind {
        "carried" => Some((&["from", "to", "reason"], &["stood_for"])),
        "moot" => Some((
            &["reason"],
            &["superseded_by", "disposition", "responsible", "released"],
        )),
        "settled-on-intent" => Some((&["words", "at", "relayed_by", "source_link"], &[])),
        _ => None,
    }
}

/// The outcomes `kind` allows, or `None` for a kind outside R1's set.
pub fn outcomes_of(kind: &str) -> Option<&'static [&'static str]> {
    KINDS.iter().find(|(k, _)| *k == kind).map(|(_, o)| *o)
}

/// The deciding session, as a body names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub name: String,
    pub id: String,
}

/// An earlier decision a decision relies on (R3's `basis`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasisRef {
    pub session: String,
    pub id: String,
}

/// A decision as it is stored. Field order is the order it serializes in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionBody {
    pub v: u32,
    pub id: String,
    pub session: SessionRef,
    /// UTC, to the millisecond, stamped by the writer from the clock.
    pub time: String,
    /// The workflow state the session was in, or empty.
    pub state: String,
    /// The sequence number of the session's last log event when the
    /// decision was recorded, 0 for an empty log.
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
    /// The harness's identifier for the tool call that recorded the
    /// decision (R30). The harness session and agent pointers are the
    /// decider's own `harness` and `agent` fields; nothing a pointer names
    /// is copied or fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<String>,
    /// The decision a `reverse` overrules, or a refused reversal aimed at,
    /// when koto found it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// A `reverse`'s standing: `verified` or `asserted` (R17).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<String>,
    /// The chain steps from the original's session up to the session the
    /// `reverse` is recorded in; empty when it is that session (R17).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<PathStep>>,
    /// A reversal's compensating change, or a record that none exists yet
    /// (R21).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compensating: Option<Compensating>,
    /// The outcome replacing a reversed `verdict` or `judgment` (R21).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    /// Why a reversal was refused, and the reversal that won when it lost
    /// a race (R18, R19).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    /// The question prompt a person's `answer` was checked against, with
    /// koto's verified mark (R62 to R68). Only a person's answer has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<super::prompt::Prompt>,
    /// The anchor of the session that wrote the entry, as koto resolved it
    /// when writing: the anchor holding the recording session, or the
    /// session itself when no anchor holds it. Never taken from the
    /// caller's arguments. A body written before koto stamped it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_by: Option<String>,
    /// A person's answer's signed attestation: the answering machine's
    /// signature over the question, the option, the question content's
    /// digest, the time and the answer's sequence on the question. Kept as
    /// stored, so a malformed one still parses as a body and reads as an
    /// unverified answer rather than an unreadable entry; koto checks it on
    /// every read against the reader's own trust list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation: Option<Value>,
    /// Why a person's answer carries no attestation, as the answering koto
    /// recorded it (`no_key`, `key_unusable`). A body written before
    /// attestations has neither field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<String>,
    /// Where a question was raised, as koto wrote it then. Never taken
    /// from the caller. A question raised before koto wrote it has none.
    /// Kept as stored, so one in a shape only a later koto knows costs
    /// neither the question nor the field; read it with
    /// [`DecisionBody::raised_in`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_in: Option<Value>,
}

/// The koto home a question was raised in and its machine's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaisedIn {
    /// The koto home's random id, or absent when that home had none koto
    /// could write. It proves nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_id: Option<String>,
    /// The machine's name when the question was raised, for a person to
    /// read: names change, and two machines can share one.
    pub machine: String,
}

/// The decision a reversal is aimed at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// The original deciding session's name.
    pub name: String,
    /// Its session id, which names the `koto/aimed/<id>/` directory.
    pub id: String,
    /// The original decision's id.
    pub decision: String,
}

pub use super::chain::PathStep;

/// A compensating change; `link` is `null` when none exists yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compensating {
    pub link: Option<String>,
}

/// Why a reversal was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// One of the reasons in [`super::standing::reasons`].
    pub reason: String,
    /// The reversal that won, for `already_reversed` and `lost_race`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<BasisRef>,
    /// The session's own reversal that lost, for `lost_race`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversal: Option<BasisRef>,
}

impl DecisionBody {
    /// Where the question was raised, or `None` when it doesn't say or says
    /// it in a shape this koto can't read.
    pub fn raised_in(&self) -> Option<RaisedIn> {
        RaisedIn::deserialize(self.raised_in.as_ref()?).ok()
    }

    /// The bytes a writer stores: compact JSON with a trailing newline.
    pub fn to_bytes(&self) -> anyhow::Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Parse stored bytes, refusing a body over [`MAX_BODY_BYTES`], one in
    /// another format version and one whose `id` isn't a decision id.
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
        if let Some((required, optional)) = lifecycle_fields(&body.kind) {
            if body
                .target
                .as_ref()
                .is_none_or(|t| !is_decision_id(&t.decision))
            {
                return Err(format!(
                    "a '{}' body lacks the question it is aimed at",
                    body.kind
                ));
            }
            let text = |f: &str| {
                body.subject
                    .get(f)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty())
            };
            if let Some(f) = required.iter().find(|f| !text(f)) {
                return Err(format!("a '{}' body lacks its {f}", body.kind));
            }
            let allowed = |f: &str| {
                f == "session" || f == "id" || required.contains(&f) || optional.contains(&f)
            };
            if let Some(f) = body.subject.keys().find(|f| !allowed(f)) {
                return Err(format!(
                    "a '{}' body carries an unknown field {f}",
                    body.kind
                ));
            }
            if body.written_by.as_deref().is_none_or(str::is_empty) {
                return Err(format!("a '{}' body doesn't name its writer", body.kind));
            }
        }
        if let Some(p) = &body.prompt {
            let person = matches!(body.decider, super::decider::Decider::Person { .. });
            if body.kind != "answer" || !person {
                return Err("only a person's answer carries a question prompt".to_string());
            }
            if p.mark.value != super::prompt::VERIFIED
                || p.mark.source != super::decider::Source::Observed
                || p.position == 0
            {
                return Err("an answer's question prompt isn't one koto verified".to_string());
            }
        }
        Ok(body)
    }
}

/// An escalation's recipient as it reads back: typed when the stored value
/// is `session:<name>`, `anchor:<name>` or `person:<handle>` with a name or
/// handle koto accepts, and untyped otherwise, which every recipient
/// written before the types existed is.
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
            "session" if super::validate_workflow_name(rest).is_ok() => {
                Some(Recipient::Session(rest.to_string()))
            }
            "anchor" if super::validate_workflow_name(rest).is_ok() => {
                Some(Recipient::Anchor(rest.to_string()))
            }
            "person" if super::decider::handle_ok(rest) => {
                Some(Recipient::Person(rest.to_string()))
            }
            _ => None,
        });
        typed.unwrap_or_else(|| Recipient::Untyped(value.to_string()))
    }

    /// The recipient as `show`, `list` and `open` print it: the kind and
    /// the name or handle as separate fields, so a caller compares fields
    /// and never splits the stored string.
    pub fn to_json(&self) -> Value {
        use serde_json::json;
        match self {
            Recipient::Session(n) => json!({"typed": true, "kind": "session", "name": n}),
            Recipient::Anchor(n) => json!({"typed": true, "kind": "anchor", "name": n}),
            Recipient::Person(h) => json!({"typed": true, "kind": "person", "handle": h}),
            Recipient::Untyped(v) => json!({"typed": false, "value": v}),
        }
    }
}
