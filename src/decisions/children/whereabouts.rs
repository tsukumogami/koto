//! Where the session a copy came from is now: in this host's store, in the
//! bucket, or gone.
//!
//! A session is told by its id, never by its name. `koto init
//! --replace-terminal` renames a finished session and the children named
//! after it, and a rewind renames a parent's children, so a copy can record
//! a name its child no longer has; and a later session can reuse the name.
//!
//! Nothing here takes a failed read for an answer. What can't be read is an
//! error, and each caller keeps or refuses on it.

use std::path::Path;

use super::local_of;
use crate::decisions::read::name_before_moves;
use crate::decisions::route::{Place, REQUEST_WAIT};
use crate::engine::persistence::{derive_state_from_log, parse_state_log, read_header};
use crate::engine::types::EventPayload;
use crate::session::continues_bucket::{terminals_of, MAX_STATE_BYTES, MAX_TEMPLATE_BYTES};
use crate::session::fleet::{is_session_name, is_workspace_prefix, shown, FleetBucket};
use crate::session::{state_file_name, Backend};

#[cfg(test)]
mod tests;

/// The most of a state file read to compare its header's session id.
const MAX_HEADER_BYTES: usize = 256 * 1024;

/// The most names the lookup of one child reads a header under. Past it the
/// lookup fails. How many children a command looks up is a limit of its own,
/// [`MAX_CHILD_LOOKUPS`](super::orphaned::MAX_CHILD_LOOKUPS).
pub(crate) const MAX_CANDIDATES: usize = 64;

// ===== This host's store =====

/// What this host's store says of one session id.
#[derive(Debug, Default)]
pub(crate) struct Here {
    /// The name the session has now.
    pub name: Option<String>,
    /// The sessions whose header can't be read, so whose id isn't known.
    unreadable: Vec<String>,
}

impl Here {
    /// The name the session recorded as `name` has now, `None` when this
    /// store doesn't hold it. `Err` when a session that could be it, going
    /// by its name, has a header that can't be read. Any other unreadable
    /// session says nothing about this one.
    pub fn of(&self, name: &str) -> Result<Option<&str>, String> {
        if let Some(now) = &self.name {
            return Ok(Some(now));
        }
        let plain = name_before_moves(name);
        match self
            .unreadable
            .iter()
            .find(|n| name_before_moves(n) == plain)
        {
            Some(n) => Err(format!(
                "'{}' can't be read, so koto can't tell whether it is child {}",
                shown(n),
                shown(name)
            )),
            None => Ok(None),
        }
    }
}

/// Look for session `id` in the store of `host`, under any name. Makes no
/// request. `Err` when the store can't be listed.
pub(crate) fn here(host: &Backend, id: &str) -> Result<Here, String> {
    let base = local_of(host).base_dir();
    let entries = match std::fs::read_dir(base) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Here::default()),
        Err(e) => return Err(format!("this host's sessions can't be listed: {e}")),
    };
    let mut out = Here::default();
    for entry in entries {
        let entry = entry.map_err(|e| format!("this host's sessions can't be listed: {e}"))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        match id_in(&entry.path().join(state_file_name(&name))) {
            Some(Ok(held)) if held == id => {
                out.name = Some(name);
                return Ok(out);
            }
            Some(Err(())) => out.unreadable.push(name),
            _ => {}
        }
    }
    Ok(out)
}

/// The session id the state file at `path` names: `None` when there is no
/// file, an error when its header can't be read.
fn id_in(path: &Path) -> Option<Result<String, ()>> {
    match std::fs::symlink_metadata(path) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            None
        }
        _ => Some(read_header(path).map(|h| h.session_id).map_err(|_| ())),
    }
}

// ===== The bucket =====

/// Where `bucket` holds session `id`, recorded as `name` under workspace
/// prefix `prefix`; `None` once it answered that it holds it under no name
/// a rename could have given it. `Err` for a failed or late read.
///
/// One listing of the names that start with `name`'s first segment, without
/// what a rename added to it, then one read of the header of each that
/// [`name_before_moves`] can't tell from `name`, the recorded name first.
/// Both renames koto makes (`--replace-terminal` and a rewind) keep the
/// prefix and the start of the name. A session migrated to another
/// workspace is found only while its source copy is there.
pub(crate) fn in_bucket(
    bucket: &dyn FleetBucket,
    prefix: &str,
    name: &str,
    id: &str,
) -> Result<Option<Place>, String> {
    if !is_workspace_prefix(prefix) || !is_session_name(name) {
        return Err(format!("child {} can't name a bucket key", shown(name)));
    }
    let failed = |e: String| {
        format!(
            "child {} can't be looked up in the bucket: {e}",
            shown(name)
        )
    };
    let plain = name_before_moves(name);
    let stem = name.split(['.', '~']).next().unwrap_or(name);
    let stem = name_before_moves(stem);
    let mut names: Vec<String> = bucket
        .fleet_names_within(prefix, &stem, REQUEST_WAIT)
        .map_err(failed)?
        .into_iter()
        .filter(|n| is_session_name(n) && name_before_moves(n) == plain)
        .collect();
    names.sort_by_key(|n| (n != name, n.clone()));
    if names.len() > MAX_CANDIDATES {
        return Err(failed(format!(
            "{} sessions there could be it, past the {MAX_CANDIDATES} koto reads",
            names.len()
        )));
    }
    let mut unread = None;
    for n in names {
        match id_at(bucket, &state_key(prefix, &n)) {
            Ok(Some(held)) if held == id => return Ok(Some(Place::new(prefix, n))),
            Ok(_) => {}
            Err(e) => unread = unread.or(Some(e)),
        }
    }
    match unread {
        Some(e) => Err(failed(e)),
        None => Ok(None),
    }
}

fn state_key(prefix: &str, name: &str) -> String {
    format!("{prefix}/{name}/{}", state_file_name(name))
}

/// The session id the state file at `key` names; `None` when there is none,
/// as under a name only leftovers of a session are kept.
fn id_at(bucket: &dyn FleetBucket, key: &str) -> Result<Option<String>, String> {
    let Some(bytes) = bucket.fleet_get_within(key, MAX_HEADER_BYTES, REQUEST_WAIT)? else {
        return Ok(None);
    };
    let line = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
    serde_json::from_slice::<serde_json::Value>(line)
        .ok()
        .and_then(|h| Some(h.get("session_id")?.as_str()?.to_string()))
        .map(Some)
        .ok_or_else(|| "its header names no session id".to_string())
}

// ===== A run only the bucket holds =====

/// What the log the bucket holds of a run shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushedRun {
    Terminal,
    Cancelled,
    /// It was read and doesn't show the run finished; what it shows, as a
    /// clause.
    NotFinished(String),
}

/// How the run at `at` stands by the log `bucket` holds, judged as a run on
/// this host is: cancelled when it was, finished when its state is terminal
/// in its template. The template is the one `cached` has under the hash the
/// log names, else the copy beside the log when it has that hash.
///
/// `Err` when the log or the template can't be read, or the session was
/// migrated to another workspace and left this log behind: either way it
/// says nothing about the run.
pub(crate) fn pushed_run(
    bucket: &dyn FleetBucket,
    cached: impl Fn(&str) -> Option<Vec<u8>>,
    at: &Place,
) -> Result<PushedRun, String> {
    // A listing, since a GET of an absent object is asked twice.
    let marker = format!(
        "{}/{}/{}",
        at.prefix,
        at.name,
        crate::session::cloud::MIGRATED_MARKER
    );
    let moved = bucket.fleet_list_within(&marker, REQUEST_WAIT)?;
    if moved.iter().any(|o| o.key == marker) {
        return Err(
            "it was migrated to another workspace, and its log there no longer says how it stands"
                .to_string(),
        );
    }
    let log = read_whole(
        bucket,
        &state_key(&at.prefix, &at.name),
        MAX_STATE_BYTES,
        "its log",
    )?
    .ok_or_else(|| "its log went while it was read; run the command again".to_string())?;
    let (header, events) =
        parse_state_log(&log).map_err(|e| format!("its log can't be parsed: {e:#}"))?;
    if events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
    {
        return Ok(PushedRun::Cancelled);
    }
    let Some(state) = derive_state_from_log(&events) else {
        return Ok(PushedRun::NotFinished(
            "its log there names no state".to_string(),
        ));
    };
    let hash = &header.template_hash;
    let terminals = match cached(hash).and_then(|b| terminals_of(&b, hash)) {
        Some(terminals) => Some(terminals),
        None => read_whole(
            bucket,
            &format!(
                "{}/{}/{}",
                at.prefix,
                at.name,
                crate::session::cloud::TEMPLATE_OBJECT
            ),
            MAX_TEMPLATE_BYTES,
            "its template",
        )?
        .and_then(|b| terminals_of(&b, hash)),
    };
    Ok(match terminals {
        Some(t) if t.contains(&state) => PushedRun::Terminal,
        Some(_) => PushedRun::NotFinished(format!(
            "its log there shows it still running at state '{state}'"
        )),
        None => PushedRun::NotFinished(format!(
            "its log there is at state '{state}', with no template to say whether that ends it"
        )),
    })
}

/// The object at `key`, whole; an error past `max` bytes.
fn read_whole(
    bucket: &dyn FleetBucket,
    key: &str,
    max: usize,
    what: &str,
) -> Result<Option<Vec<u8>>, String> {
    let bytes = bucket
        .fleet_get_within(key, max, REQUEST_WAIT)
        .map_err(|e| format!("{what} can't be read: {e}"))?;
    match bytes {
        Some(b) if b.len() > max => Err(format!("{what} is larger than {max} bytes")),
        other => Ok(other),
    }
}
