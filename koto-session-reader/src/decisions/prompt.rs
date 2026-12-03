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
}

impl Prompt {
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
