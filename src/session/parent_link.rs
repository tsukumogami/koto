//! The parent link: a record a child created with `koto init --parent`
//! holds, naming its parent (koto#461).
//!
//! A parent finds its children through their `parent_workflow` lineage and
//! through the `ChildCompleted` events in its log. A child can lose both:
//! its lineage can be removed before it finishes, so it never writes the
//! completion into the parent's log. A pinned child in that state is kept
//! by its own pin, but nothing reports it as the parent's. The parent link
//! is the record that outlives both: [`PARENT_KEY`], `koto/parent`, in the
//! child, written once at init.
//!
//! It is the child's own record, written by the command that creates the
//! child, so it adds no writer into another session. It sits outside
//! `koto/links/`, so the hierarchy never reads it as an edge: it keeps
//! nothing, and only reports read it. It is an ordinary context key with
//! writer `koto`, so cloud sync pushes it with the session, and `koto
//! session import` carries it to the copy as it carries every key it
//! doesn't drop ([`crate::session::import_links::dropped_on_import`]). Being
//! under the reserved `koto/` prefix, no agent can write it with `koto
//! context add`.

use std::fs;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::session::context::ContextStore;
use crate::session::context_log::{added_event, append_to_session_best_effort, WRITER_KOTO};
use crate::session::validate::validate_session_id;
use crate::session::SessionBackend;

/// The parent link's key in the child's context.
pub const PARENT_KEY: &str = "koto/parent";

/// The largest parent link read; a larger one names no parent.
pub const MAX_PARENT_BYTES: usize = 4 * 1024;

/// The `v` a parent link carries today.
pub const RECORD_VERSION: u32 = 1;

/// What a parent link holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentLink {
    pub v: u32,
    /// The parent's session name, as `koto init --parent` named it.
    pub session: String,
    /// The parent's header `session_id` when the child was created, so a
    /// later session under the same name isn't read as this child's parent.
    /// Absent when the parent's header recorded none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// When the child was created.
    pub at: String,
}

/// Write `child`'s parent link naming `parent`, in `child` only, with a
/// `context_added` event in `child`'s log like any koto-written key. A
/// child that already holds one keeps it.
pub fn write<S>(store: &S, child: &str, parent: &str) -> anyhow::Result<()>
where
    S: ContextStore + SessionBackend,
{
    validate_session_id(parent)?;
    if store.ctx_exists(child, PARENT_KEY) {
        return Ok(());
    }
    let session_id = store
        .read_header(parent)
        .ok()
        .map(|h| h.session_id)
        .filter(|id| !id.is_empty());
    let body = ParentLink {
        v: RECORD_VERSION,
        session: parent.to_string(),
        session_id,
        at: crate::engine::types::now_iso8601(),
    };
    let content = serde_json::to_vec(&body)?;
    store.add_with_writer(child, PARENT_KEY, &content, WRITER_KOTO)?;
    append_to_session_best_effort(
        store,
        child,
        &added_event(PARENT_KEY, &content, WRITER_KOTO),
    );
    Ok(())
}

/// The parent link `bytes` hold: `None` for bytes over
/// [`MAX_PARENT_BYTES`], that don't parse, or whose `session` isn't a valid
/// session name.
pub fn parent_of_bytes(bytes: &[u8]) -> Option<ParentLink> {
    if bytes.len() > MAX_PARENT_BYTES {
        return None;
    }
    let link: ParentLink = serde_json::from_slice(bytes).ok()?;
    validate_session_id(&link.session).ok()?;
    Some(link)
}

/// What a walked session's header says about it, as a parent link is
/// judged against it: its name, its header `session_id` (empty for none),
/// and when it was created.
#[derive(Debug, Clone, Copy)]
pub struct ParentSide<'a> {
    pub name: &'a str,
    pub session_id: &'a str,
    pub created_at: &'a str,
}

impl ParentLink {
    /// Whether this link, held by a child whose own header recorded
    /// `child_parent_id` as its parent's id, names the session `parent`.
    ///
    /// The name must match. The parent's id the child recorded is the
    /// link's `session_id`, or, when the link holds none, the child header's
    /// `parent_session_id`; when that and the parent's header id are both
    /// present they must match. When no id can be compared, the child must
    /// not predate the parent: a child created before the session now
    /// holding the name belongs to an earlier session of that name, so a
    /// session that took a cleaned-up parent's name claims none of its
    /// children (koto#951). A time that doesn't parse decides nothing.
    pub fn names(&self, parent: ParentSide<'_>, child_parent_id: Option<&str>) -> bool {
        if self.session != parent.name {
            return false;
        }
        let recorded = self
            .session_id
            .as_deref()
            .or(child_parent_id)
            .filter(|id| !id.is_empty());
        match recorded {
            Some(id) if !parent.session_id.is_empty() => id == parent.session_id,
            _ => {
                use crate::engine::types::parse_timestamp_to_systemtime as at;
                match (at(&self.at), at(parent.created_at)) {
                    (Some(child), Some(parent)) => child >= parent,
                    _ => true,
                }
            }
        }
    }
}

/// The parent link of the session in `session_dir`, read from this host's
/// copy: `None` when it holds none, or one that is a symlink, not a regular
/// file, or unreadable as [`parent_of_bytes`] says.
pub fn read_at(session_dir: &Path) -> Option<ParentLink> {
    let path = session_dir.join("ctx").join(PARENT_KEY);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut buf = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(MAX_PARENT_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    parent_of_bytes(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parent_link_names_its_parent_and_nothing_else_reads_as_one() {
        let link = ParentLink {
            v: RECORD_VERSION,
            session: "X".to_string(),
            session_id: Some("id-1".to_string()),
            at: "2026-12-13T00:00:00Z".to_string(),
        };
        let bytes = serde_json::to_vec(&link).unwrap();
        assert_eq!(parent_of_bytes(&bytes), Some(link.clone()));
        let side = |name, session_id, created_at| ParentSide {
            name,
            session_id,
            created_at,
        };
        let before = "2026-12-12T00:00:00.000Z";
        let after = "2026-12-14T00:00:00.000Z";
        // The parent it was created under, or one whose header has no id
        // and that is older than the child.
        assert!(link.names(side("X", "id-1", before), None));
        assert!(link.names(side("X", "", before), None));
        // A later session under the same name, or another name.
        assert!(!link.names(side("X", "id-2", before), None));
        assert!(!link.names(side("Y", "id-1", before), None));
        // The link's id wins over the child header's.
        assert!(link.names(side("X", "id-1", after), Some("id-2")));
        // A link written without the parent's id falls back to the child
        // header's parent id, then to the times.
        let no_id = ParentLink {
            session_id: None,
            ..link
        };
        assert!(no_id.names(side("X", "id-2", before), Some("id-2")));
        assert!(!no_id.names(side("X", "id-2", before), Some("id-1")));
        assert!(no_id.names(side("X", "id-2", before), None));
        assert!(!no_id.names(side("X", "id-2", after), None));
        assert!(no_id.names(side("X", "id-2", "not a time"), None));
        assert_eq!(parent_of_bytes(b"garbage"), None);
        assert_eq!(
            parent_of_bytes(br#"{"v":1,"session":"../x","at":""}"#),
            None
        );
        assert_eq!(parent_of_bytes(&vec![b' '; MAX_PARENT_BYTES + 1]), None);
    }

    #[test]
    fn read_at_reads_a_regular_file_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        assert_eq!(read_at(dir), None);
        fs::create_dir_all(dir.join("ctx/koto")).unwrap();
        let body = br#"{"v":1,"session":"X","at":"2026-12-13T00:00:00Z"}"#;
        fs::write(tmp.path().join("target"), body).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("target"), dir.join("ctx/koto/parent"))
                .unwrap();
            assert_eq!(read_at(dir), None);
            fs::remove_file(dir.join("ctx/koto/parent")).unwrap();
        }
        fs::write(dir.join("ctx/koto/parent"), body).unwrap();
        assert_eq!(read_at(dir).map(|l| l.session).as_deref(), Some("X"));
    }

    #[test]
    fn an_import_carries_the_parent_link() {
        assert!(!crate::session::import_links::dropped_on_import(PARENT_KEY));
    }
}
