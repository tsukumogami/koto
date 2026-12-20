//! The start-copy keeper of `koto session needed`: a predecessor whose
//! decision copies its successor hasn't copied yet keeps its path.
//!
//! `koto init --supersede` copies the predecessor's reserved area into the
//! successor and then writes `koto/children-start-complete/<P-session-id>`
//! in the successor. Until that marker is there, the predecessor's copies
//! may exist nowhere else, so removing its directory could lose an open
//! item. [`look`] reads, for each session under the path, its supersede
//! marker, here or else in the bucket (under the cloud backend a session's
//! context lives there); when the marker names a successor this host holds under the id
//! it records, the completion marker is looked for in the successor, here
//! first and then in the bucket.
//!
//! A marker naming a successor this host doesn't hold, or one under another
//! id, hands nothing over, as routing reads it: the path isn't kept for it.
//! What can't be read is undecided, never taken as absent: a marker that
//! doesn't check out, a successor whose header can't be read, a completion
//! marker the bucket couldn't be asked about.

use std::path::Path;

use super::{read_header, read_prefix, Answer, Bucket};
use crate::decisions::children::start_copy::complete_key;
use crate::decisions::marker;
use crate::decisions::route::get_if_listed;
use crate::engine::persistence::superseded_by_in_log;
use crate::session::fleet::shown;
use crate::session::state_file_name;

/// The most bytes of a completion marker read from the bucket.
const MAX_COMPLETE_BYTES: usize = 4096;

/// What one session under the path says.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// Nothing to keep the path for.
    Clear,
    /// Its successor hasn't the copies yet.
    Owed { succ: String },
    /// Whether it is owed can't be told: why.
    Unread(String),
}

/// `Needed` for the first session under the path whose successor hasn't
/// copied its decision copies yet, else `Undecided` for the first that
/// couldn't be judged, else `None`. Every read is local or one bucket GET;
/// nothing is written.
pub(super) fn look(base: &Path, under: &[String], bucket: &Bucket) -> Option<Answer> {
    let mut unread: Option<String> = None;
    for pred in under {
        match judge(base, pred, bucket) {
            Seen::Clear => {}
            Seen::Owed { succ } => {
                return Some(Answer::Needed(format!(
                    "needed: session {}'s decision copies aren't copied into its successor {} yet",
                    shown(pred),
                    shown(&succ)
                )));
            }
            Seen::Unread(why) => {
                unread.get_or_insert(format!(
                    "can't decide: whether session {}'s decision copies are in its successor \
                     isn't known: {why}",
                    shown(pred)
                ));
            }
        }
    }
    unread.map(Answer::Undecided)
}

fn judge(base: &Path, pred: &str, bucket: &Bucket) -> Seen {
    let ctx = base.join(pred).join("ctx");
    let found = match marker::read(&ctx) {
        Ok(Some(found)) => found,
        Ok(None) => match bucket_marker(base, pred, bucket) {
            Ok(Some(found)) => found,
            Ok(None) => return Seen::Clear,
            Err(why) => return Seen::Unread(why),
        },
        Err(why) => return Seen::Unread(why),
    };
    let succ = found.successor.name;
    if !base.join(&succ).exists() {
        return Seen::Clear;
    }
    let succ_header = match read_header(base, &succ) {
        Ok(h) => h,
        Err(why) => return Seen::Unread(format!("its successor {} {why}", shown(&succ))),
    };
    if succ_header["session_id"].as_str() != Some(found.successor.id.as_str()) {
        return Seen::Clear;
    }
    let pred_sid = match read_header(base, pred) {
        Ok(h) => match h["session_id"].as_str() {
            Some(sid) => sid.to_string(),
            None => return Seen::Unread("its header names no session id".to_string()),
        },
        Err(why) => return Seen::Unread(why),
    };
    let Some(key) = complete_key(&pred_sid) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let local = crate::decisions::store::key_path(&base.join(&succ).join("ctx"), &key);
    match std::fs::symlink_metadata(&local) {
        Ok(meta) if meta.is_file() => return Seen::Clear,
        Ok(_) => {
            return Seen::Unread(format!(
                "the completion marker in {} isn't a regular file",
                shown(&succ)
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Seen::Unread(format!("the completion marker can't be read: {e}")),
    }
    // The local copy is published best-effort under the cloud backend, so
    // only the bucket's answer settles that it is missing.
    match bucket {
        Bucket::None => Seen::Owed { succ },
        Bucket::Unavailable => Seen::Unread("the bucket can't be read".to_string()),
        Bucket::Reads(reads, _) => {
            let Some(prefix) = read_prefix(base, &succ) else {
                return Seen::Owed { succ };
            };
            let object = format!("{prefix}/{succ}/ctx/{key}");
            match get_if_listed(reads.as_ref(), &object, MAX_COMPLETE_BYTES) {
                Ok(Some(_)) => Seen::Clear,
                Ok(None) => Seen::Owed { succ },
                Err(why) => Seen::Unread(why),
            }
        }
    }
}

/// `pred`'s supersede marker as the bucket holds it, when this host's copy
/// has none. Under the cloud backend a session's context lives in the
/// bucket, so the local copy usually holds no marker even once it is
/// fenced. Asked by listing the exact key first, so a session with no
/// marker (the usual case) costs one listing. With no bucket there is
/// nothing more to ask; with one that can't be read, nothing is known.
fn bucket_marker(
    base: &Path,
    pred: &str,
    bucket: &Bucket,
) -> Result<Option<marker::SupersedeMarker>, String> {
    if matches!(bucket, Bucket::None) {
        return Ok(None);
    }
    // Only a session whose log here holds the supersede fence is asked
    // about: `init --supersede` appends the fence before it writes the
    // marker, so a log with no fence has no marker, and every other session
    // under the path costs no request. That keeps this check out of the
    // call's bucket limit, which the copies look shares out.
    let log = base.join(pred).join(state_file_name(pred));
    let fenced = std::fs::read_to_string(&log)
        .ok()
        .is_some_and(|content| superseded_by_in_log(&content).is_some());
    if !fenced {
        return Ok(None);
    }
    let reads = match bucket {
        Bucket::Reads(reads, _) => reads,
        _ => return Err("the bucket can't be read".to_string()),
    };
    let Some(prefix) = read_prefix(base, pred) else {
        return Ok(None);
    };
    let object = format!("{prefix}/{pred}/ctx/{}", marker::SUPERSEDED_BY_KEY);
    match get_if_listed(reads.as_ref(), &object, marker::MAX_MARKER_BYTES)? {
        None => Ok(None),
        Some(bytes) => marker::SupersedeMarker::parse(&bytes)
            .map(Some)
            .map_err(|e| format!("its supersede marker in the bucket {e}")),
    }
}
