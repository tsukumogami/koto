//! The supersede marker `koto init --supersede` writes in the session it
//! fences: its body and the checks a reader applies to it. Reading the
//! marker file and writing it stay with the caller.

use serde::{Deserialize, Serialize};

use super::{is_decision_id, FORMAT_VERSION};
use crate::engine::persistence::SupersedeFence;
use crate::engine::types::SupersedeActor;

/// The context key of the supersede marker, in the fenced session.
pub const SUPERSEDED_BY_KEY: &str = "koto/superseded-by";

/// The largest marker a reader accepts. A real one is a few hundred bytes;
/// the cap keeps a hostile file from costing a reader more than that.
pub const MAX_MARKER_BYTES: usize = 4 * 1024;

/// The successor a marker names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Successor {
    /// The successor's session name.
    pub name: String,
    /// The successor's session id, as its header records it.
    pub id: String,
}

/// The body of `koto/superseded-by`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupersedeMarker {
    /// The format version, [`FORMAT_VERSION`].
    pub v: u32,
    /// The session that took the fenced session's work over.
    pub successor: Successor,
    /// Who ran the command that fenced the session, as the fence records it.
    pub actor: SupersedeActor,
    /// When the fence was appended, as the fence records it.
    pub time: String,
    /// The highest decision id the fence saw in the fenced session, or
    /// `None` (`null`) when the session held no decision.
    pub decisions_through: Option<String>,
}

impl SupersedeMarker {
    /// The marker for `fence`, with the highest decision id it saw.
    pub fn new(fence: &SupersedeFence, decisions_through: Option<String>) -> Self {
        SupersedeMarker {
            v: FORMAT_VERSION,
            successor: Successor {
                name: fence.by.clone(),
                id: fence.by_session_id.clone(),
            },
            actor: fence.actor.clone(),
            time: fence.at.clone(),
            decisions_through,
        }
    }

    /// The bytes the marker is written as.
    pub fn to_bytes(&self) -> Vec<u8> {
        // A struct of strings and options always serializes.
        serde_json::to_vec(self).expect("a supersede marker serializes")
    }

    /// Parse and check a marker body: at most [`MAX_MARKER_BYTES`], version
    /// 1, no field it doesn't know, a successor name koto accepts, a
    /// session id that can name a directory, and a `decisions_through`
    /// that is `null` or a decision id.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_MARKER_BYTES {
            return Err(format!("is larger than {MAX_MARKER_BYTES} bytes"));
        }
        let marker: SupersedeMarker =
            serde_json::from_slice(bytes).map_err(|e| format!("doesn't parse: {e}"))?;
        marker.validate()?;
        Ok(marker)
    }

    fn validate(&self) -> Result<(), String> {
        if self.v != FORMAT_VERSION {
            return Err(format!("has version {}, not {FORMAT_VERSION}", self.v));
        }
        super::validate_workflow_name(&self.successor.name)
            .map_err(|e| format!("names an invalid successor: {e}"))?;
        if !super::entry::is_target_id(&self.successor.id) {
            return Err("names an invalid successor session id".to_string());
        }
        if self.time.is_empty() {
            return Err("records no time".to_string());
        }
        if let Some(through) = &self.decisions_through {
            if !is_decision_id(through) {
                return Err(format!("'{through}' isn't a decision id"));
            }
        }
        Ok(())
    }
}

/// Whether `key` is the marker key, or lies under it. Both components are
/// compared case-insensitively, as [`super::is_decision_area_key`] compares
/// them, so `KOTO/Superseded-By` can't reach the same file on a
/// case-insensitive filesystem, and a key under it can't put a directory
/// where the marker goes.
pub fn is_marker_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("superseded-by")
}
