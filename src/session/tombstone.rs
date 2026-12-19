//! What retention leaves of a session `koto session replace` sealed.
//!
//! A sealed source's decisions, context and links live on in its successor,
//! so prune doesn't need them; what it keeps is the tombstone: the sealed
//! log, whose last line names the successor, and `ctx/koto/packs/replaced`,
//! which tells a decision reader the session was replaced. Writers refuse
//! the sealed log, so the two files never change again
//! (DESIGN-session-replace.md, Retention).

use std::path::Path;

use crate::decisions::REPLACED_MARKER;
use crate::engine::persistence::read_fence;
use crate::session::state_file_name;

/// Whether the session directory `dir` of session `name` is a replaced
/// source: its log ends in a replace seal and it holds the replaced marker.
/// A log that can't be read is not.
pub fn is_replaced(dir: &Path, name: &str) -> bool {
    dir.join("ctx").join(REPLACED_MARKER).is_file()
        && read_fence(&dir.join(state_file_name(name)))
            .ok()
            .flatten()
            .is_some_and(|f| f.is_replace_seal())
}

/// Remove everything in `dir` but the session's log and its replaced
/// marker. A symlink is removed, never followed.
pub fn strip(dir: &Path, name: &str) -> std::io::Result<()> {
    let log = state_file_name(name);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        if file_name == log.as_str() {
            continue;
        }
        if file_name == "ctx" && entry.file_type()?.is_dir() {
            strip_ctx(&entry.path())?;
            continue;
        }
        remove(&entry.path())?;
    }
    Ok(())
}

/// Keep `koto/packs/replaced` under the context directory `ctx`, and
/// remove the rest.
fn strip_ctx(ctx: &Path) -> std::io::Result<()> {
    let keep = ctx.join(REPLACED_MARKER);
    let mut stack = vec![ctx.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path == keep {
                continue;
            }
            if entry.file_type()?.is_dir() && keep.starts_with(&path) {
                stack.push(path);
                continue;
            }
            remove(&path)?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}
