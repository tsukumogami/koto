//! The backward walk of a session's anchor chain (DESIGN-session-mode.md,
//! Decision 2).
//!
//! A runner id's anchor is the current anchor of the family
//! `anchor-<runner id>` names. Its creating `anchor_started` event names
//! the anchor it succeeds, when a resume, a cleared context, a close or a
//! migration gave the session a new anchor, and the walk follows those
//! names back until the chain starts. It opens only the chain's own
//! anchors, never scans the store, and reads each one's mode file with no
//! lock: the file is only ever replaced by rename.

use std::path::Path;

use crate::session::anchor::{
    self, anchor_name, current_of_family, is_anchor, recorded_predecessor, valid_token,
    ANCHOR_PREFIX,
};
use crate::session::context::ContextStore;
use crate::session::mode::{read_mode_file, ModeError, ModeFile};
use crate::session::SessionBackend;

/// The most anchors a walk reads; a chain with one more is unreadable.
pub const MAX_CHAIN: usize = 256;

/// One anchor of a chain and the mode file it holds, if any.
#[derive(Debug, Clone)]
pub struct Link {
    pub anchor: String,
    pub file: Option<ModeFile>,
}

/// A walked chain, newest anchor first.
#[derive(Debug, Clone)]
pub struct Chain {
    pub links: Vec<Link>,
    /// How many anchors the walk opened, so a test or the bench can see it
    /// never left the chain.
    pub anchors_opened: usize,
}

impl Chain {
    /// Whether the chain holds an anchor of `runner_id`'s family.
    pub fn holds(&self, runner_id: &str) -> bool {
        let base = anchor_name(runner_id);
        self.links
            .iter()
            .any(|l| anchor::family_base(&l.anchor) == base)
    }
}

/// The anchor a write under `runner_id` goes to: the current anchor of its
/// family. `no_anchor` when there is none, `invalid_value` for an id koto's
/// grammar refuses.
pub fn anchor_of<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    runner_id: &str,
) -> Result<String, ModeError> {
    if !valid_token(runner_id) {
        return Err(ModeError::InvalidValue(format!(
            "runner id '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
            runner_id.chars().take(64).collect::<String>()
        )));
    }
    let base = anchor_name(runner_id);
    if !is_anchor(store, &base) {
        return Err(ModeError::NoAnchor(format!(
            "no anchor on this host for runner id '{runner_id}'"
        )));
    }
    Ok(current_of_family(store, &base))
}

/// Walk `runner_id`'s chain back from its current anchor. A predecessor
/// that is no longer an anchor here ends the chain; one whose name isn't a
/// session name, a mode file that can't be read, or a 257th anchor makes
/// the whole read `store_unreadable`.
pub fn walk<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    runner_id: &str,
) -> Result<Chain, ModeError> {
    let mut current = anchor_of(store, runner_id)?;
    let mut links = Vec::new();
    loop {
        let file = read_mode_file(&store.session_dir(&current))?;
        let predecessor = recorded_predecessor(store, &current).map(|(p, _)| p);
        links.push(Link {
            anchor: current,
            file,
        });
        let Some(pred) = predecessor else { break };
        if !pred.starts_with(ANCHOR_PREFIX)
            || crate::discover::validate_workflow_name(&pred).is_err()
        {
            return Err(ModeError::StoreUnreadable(format!(
                "anchor '{}' names a predecessor that isn't an anchor name",
                links.last().map(|l| l.anchor.as_str()).unwrap_or_default()
            )));
        }
        if !is_anchor(store, &pred) {
            break;
        }
        if links.len() == MAX_CHAIN {
            return Err(ModeError::StoreUnreadable(format!(
                "the chain of runner id '{runner_id}' is longer than {MAX_CHAIN} anchors"
            )));
        }
        current = pred;
    }
    Ok(Chain {
        anchors_opened: links.len(),
        links,
    })
}

/// Seed an anchor straight into the local store under `base` (a sessions
/// directory), naming `predecessor` as the anchor it succeeds, for tests
/// and benches that need long chains or large stores quickly. It writes
/// what `koto session anchor open` writes for the walk to read: a header of
/// kind `anchor` and one `anchor_started` event. Never used by a command.
#[doc(hidden)]
pub fn seed_anchor(base: &Path, runner_id: &str, predecessor: Option<&str>) -> std::io::Result<()> {
    let name = anchor_name(runner_id);
    let dir = base.join(&name);
    std::fs::create_dir_all(&dir)?;
    let header = serde_json::json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": "seed",
        "created_at": "2026-01-01T00:00:00Z",
        "kind": "anchor",
    });
    let mut payload = serde_json::json!({
        "source": "startup",
        "harness_session": runner_id,
        "opened": "new",
    });
    if let Some(pred) = predecessor {
        payload["source"] = "clear".into();
        payload["opened"] = "successor".into();
        payload["predecessor"] = pred.into();
        payload["reason"] = "clear".into();
    }
    let event = serde_json::json!({
        "seq": 1,
        "timestamp": "2026-01-01T00:00:00.000Z",
        "type": "anchor_started",
        "payload": payload,
    });
    std::fs::write(
        dir.join(crate::session::state_file_name(&name)),
        format!("{header}\n{event}\n"),
    )
}
