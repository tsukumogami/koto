//! The question prompt a person's answer cites, and the seal a note line
//! carries. Checking a prompt against the harness's record, and the note
//! file and host identity, stay in koto.

use serde::{Deserialize, Serialize};

use super::body::DecisionBody;
use super::decider::Sourced;

/// The value of a prompt's verified mark.
pub const VERIFIED: &str = "verified";

/// The prompt a person's answer cites, as the answer stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    /// The harness session whose record holds the call.
    pub harness: String,
    /// The call's identifier in that record.
    pub call: String,
    /// The question's 1-based position among the questions the call asked.
    pub position: u32,
    /// Set by koto after every check passed: `verified`, labelled
    /// `observed`. No caller input sets it.
    pub mark: Sourced,
    /// Present when the evidence is a turn the person typed rather than a
    /// question-prompt call: `call` is then the turn's id and `position`
    /// is one. A reader that doesn't know the field reads the answer as a
    /// verified person answer, as it reads a prompt pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<TypedTurn>,
}

/// The typed turn a person's answer cites, as the answer stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypedTurn {
    /// The `timestamp` of the record entry that started the turn.
    pub at: String,
    /// The SHA-256 of the turn's typed text, as `sha256:<hex>`.
    pub digest: String,
    /// The turn's typed text, as the record holds it.
    pub text: String,
}

impl Prompt {
    /// The kind of evidence behind the answer, as readers print it:
    /// `typed-turn` for a reply the person typed in the session, `prompt`
    /// for a pick at a question prompt.
    pub fn evidence(&self) -> &'static str {
        if self.typed.is_some() {
            "typed-turn"
        } else {
            "prompt"
        }
    }

    /// The call position as a pointer prints it.
    pub fn display(&self) -> String {
        format!("{}/{}/{}", self.harness, self.call, self.position)
    }

    /// Whether `other` cites the same call position.
    pub fn same_position(&self, other: &Prompt) -> bool {
        self.harness == other.harness && self.call == other.call && self.position == other.position
    }
}

/// The seal a note line carries for answer `body` held in the session
/// directory named `holder`: SHA-256 over this host's identity, the
/// holder's name and the SHA-256 of the answer as stored. A line copied to
/// another host, to another session directory, or written for another body
/// doesn't match.
pub fn seal(host: &[u8; 32], holder: &str, body: &DecisionBody) -> String {
    use sha2::{Digest, Sha256};
    let stored = Sha256::digest(serde_json::to_vec(body).unwrap_or_default());
    let mut h = Sha256::new();
    h.update(host);
    h.update([0]);
    h.update(holder.as_bytes());
    h.update([0]);
    h.update(stored);
    hex::encode(h.finalize())
}

pub fn note_line(host: &[u8; 32], holder: &str, body: &DecisionBody) -> String {
    format!(
        "{} {} {}",
        body.session.id,
        body.id,
        seal(host, holder, body)
    )
}
