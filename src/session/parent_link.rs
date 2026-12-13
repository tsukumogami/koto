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

impl ParentLink {
    /// Whether this link names the session `name` whose header records
    /// `session_id` (empty for none): the name matches, and so does the id
    /// when both sides recorded one. A session that took the name later,
    /// under another id, isn't this child's parent.
    pub fn names(&self, name: &str, session_id: &str) -> bool {
        self.session == name
            && match &self.session_id {
                Some(id) if !session_id.is_empty() => id == session_id,
                _ => true,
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
        // The parent it was created under, or one whose header has no id.
        assert!(link.names("X", "id-1"));
        assert!(link.names("X", ""));
        // A later session under the same name, or another name.
        assert!(!link.names("X", "id-2"));
        assert!(!link.names("Y", "id-1"));
        // A link written without the parent's id names any X.
        let no_id = ParentLink {
            session_id: None,
            ..link
        };
        assert!(no_id.names("X", "id-2"));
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
