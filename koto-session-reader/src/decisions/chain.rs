//! The chain a decision records, and the steps of a reversal's standing
//! path. Walking the chain reads link files and stays in koto.

use serde::{Deserialize, Serialize};

use super::marker::SupersedeMarker;
use crate::engine::types::SupersedeActor;

/// One session on a chain, and how the link that reached it was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainLink {
    pub session: String,
    pub via: String,
}

/// A chain as a decision records it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSnapshot {
    pub links: Vec<ChainLink>,
    pub incomplete: bool,
}

/// How a supersede hop is named in a standing path (PRD R41).
pub const VIA_SUPERSEDE: &str = "supersede";

/// One step of the path a reversal's standing came through: `to` is
/// reached from `session` by a link written `via`.
///
/// A supersede hop (`via` is [`VIA_SUPERSEDE`]) goes from the fenced
/// session to its successor, and also names the successor's session id
/// and the fence's actor and time, as the fenced session's marker records
/// them (R41). A link step carries none of the three, and a body written
/// before hops were recorded still reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathStep {
    pub session: String,
    pub via: String,
    pub to: String,
    /// The successor's session id, for a supersede hop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
    /// Who ran the command that fenced `session`, for a supersede hop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<SupersedeActor>,
    /// When the fence was appended, for a supersede hop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

impl PathStep {
    /// A step reached by a link written `via`.
    pub fn link(session: &str, via: &str, to: &str) -> Self {
        PathStep {
            session: session.to_string(),
            via: via.to_string(),
            to: to.to_string(),
            successor_id: None,
            actor: None,
            time: None,
        }
    }

    /// The supersede hop from `fenced` its marker records.
    pub fn hop(fenced: &str, marker: &SupersedeMarker) -> Self {
        PathStep {
            session: fenced.to_string(),
            via: VIA_SUPERSEDE.to_string(),
            to: marker.successor.name.clone(),
            successor_id: Some(marker.successor.id.clone()),
            actor: Some(marker.actor.clone()),
            time: Some(marker.time.clone()),
        }
    }

    /// Whether this step is a supersede hop.
    pub fn is_hop(&self) -> bool {
        self.via == VIA_SUPERSEDE
    }
}
