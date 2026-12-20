//! The start-copy keeper of `koto session needed`: a predecessor P keeps
//! its path while its successor S holds the owed signal
//! `koto/children-start-owed/<P-session-id>` and no completion marker
//! `koto/children-start-complete/<P-session-id>`. A successor with neither,
//! such as one made by a koto that had no start-copy, doesn't keep it.
//!
//! `koto init --supersede` writes the owed signal in S, copies P's reserved
//! area into S and then writes the completion marker. While the signal has
//! no marker beside it, P's copies may exist nowhere else, so removing its
//! directory could lose an open item. [`look`] reads, for each session
//! under the path, its supersede marker, here or else in the bucket (under
//! the cloud backend a session's context lives there); when the marker
//! names a successor this host holds under the id it records, the
//! completion marker is looked for in the successor, here first and then in
//! the bucket, and when it is missing, the owed signal the same way.
//!
//! A marker naming a successor this host doesn't hold, or one under another
//! id, hands nothing over, as routing reads it: the path isn't kept for it.
//! What can't be read is undecided, never taken as absent: a marker that
//! doesn't check out, a successor whose header can't be read, a completion
//! marker the bucket couldn't be asked about.

use std::path::Path;
use std::sync::Arc;

use super::asks::{self, Limit, Missed};
use super::{read_header, read_prefix, Answer, Bucket, PathReads};
use crate::decisions::children::start_copy::{complete_key, owed_key};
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
/// couldn't be judged, else `None`. Every read is local or a bucket read
/// inside the call's shared limit ([`get_within`]); nothing is written.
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
    // A missing completion marker keeps the path only when the successor's
    // start-copy was owed: its owed signal is there. A successor made by a
    // koto with no start-copy writes neither, and keeping its predecessor on
    // a marker that never comes would keep it forever.
    let Some(owed) = owed_key(&pred_sid) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let owed_here = crate::decisions::store::key_path(&base.join(&succ).join("ctx"), &owed);
    let owed_here = match std::fs::symlink_metadata(&owed_here) {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => {
            return Seen::Unread(format!(
                "the owed signal in {} isn't a regular file",
                shown(&succ)
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Seen::Unread(format!("the owed signal can't be read: {e}")),
    };
    let owed_or_clear = |owed: bool| {
        if owed {
            Seen::Owed { succ: succ.clone() }
        } else {
            Seen::Clear
        }
    };
    // The local copies are published best-effort under the cloud backend,
    // so only the bucket's answer settles that either is missing.
    match bucket {
        Bucket::None => owed_or_clear(owed_here),
        Bucket::Unavailable => Seen::Unread("the bucket can't be read".to_string()),
        Bucket::Reads(reads, limit) => {
            let Some(prefix) = read_prefix(base, &succ) else {
                return owed_or_clear(owed_here);
            };
            let object = format!("{prefix}/{succ}/ctx/{key}");
            match get_within(reads, *limit, object, MAX_COMPLETE_BYTES) {
                Ok(Some(_)) => return Seen::Clear,
                Ok(None) => {}
                Err(why) => return Seen::Unread(why),
            }
            if owed_here {
                return owed_or_clear(true);
            }
            let object = format!("{prefix}/{succ}/ctx/{owed}");
            match get_within(reads, *limit, object, MAX_COMPLETE_BYTES) {
                Ok(found) => owed_or_clear(found.is_some()),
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
    // under the path costs no request.
    let log = base.join(pred).join(state_file_name(pred));
    let fenced = std::fs::read_to_string(&log)
        .ok()
        .is_some_and(|content| superseded_by_in_log(&content).is_some());
    if !fenced {
        return Ok(None);
    }
    let (reads, limit) = match bucket {
        Bucket::Reads(reads, limit) => (reads, *limit),
        _ => return Err("the bucket can't be read".to_string()),
    };
    let Some(prefix) = read_prefix(base, pred) else {
        return Ok(None);
    };
    let object = format!("{prefix}/{pred}/ctx/{}", marker::SUPERSEDED_BY_KEY);
    match get_within(reads, limit, object, marker::MAX_MARKER_BYTES)? {
        None => Ok(None),
        Some(bytes) => marker::SupersedeMarker::parse(&bytes)
            .map(Some)
            .map_err(|e| format!("its supersede marker in the bucket {e}")),
    }
}

/// `key` read from the bucket ([`get_if_listed`]) inside the call's shared
/// `limit`, the one the copies look spends the rest of: the caller waits a
/// fixed time for the whole answer, so these reads may not add to it. The
/// read runs on a thread [`asks::run`] leaves behind once the limit passes;
/// a read cut off by the limit, or never started because the limit had
/// already passed, is unchecked, which the caller takes as undecided.
fn get_within(
    reads: &Arc<dyn PathReads>,
    limit: Limit,
    key: String,
    max: usize,
) -> Result<Option<Vec<u8>>, String> {
    let reads = Arc::clone(reads);
    let got = asks::run(vec![key], 1, limit, move |key: &String| {
        get_if_listed(reads.as_ref(), key, max)
    });
    match got.into_iter().next() {
        Some(Ok(answer)) => answer,
        Some(Err(Missed::Ended)) => Err("the bucket read ended without an answer".to_string()),
        Some(Err(Missed::Late)) | None => Err(format!(
            "the bucket didn't answer within the {}s limit",
            limit.whole().as_secs_f64()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::continues_bucket::{BucketReads, Listed};
    use crate::session::fleet::FleetBucket;
    use crate::session::hierarchy::UncheckedError;
    use std::time::{Duration, Instant};

    /// A bucket whose listings take `delay` and then show `key`, whose
    /// object is `b"x"`.
    struct Slow {
        delay: Duration,
        key: String,
    }

    impl BucketReads for Slow {
        fn list(&self, _prefix: &str) -> Result<Listed, UncheckedError> {
            unreachable!("only the marker reads are asked")
        }
        fn get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, UncheckedError> {
            unreachable!("only the marker reads are asked")
        }
        fn cached_template(&self, _hash: &str) -> Option<Vec<u8>> {
            None
        }
    }

    impl FleetBucket for Slow {
        fn fleet_list(&self, _prefix: &str) -> Result<Vec<crate::session::fleet::Listed>, String> {
            std::thread::sleep(self.delay);
            Ok(vec![crate::session::fleet::Listed {
                key: self.key.clone(),
                size: 1,
            }])
        }
        fn fleet_get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
            Ok(Some(b"x".to_vec()))
        }
        fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
            unreachable!("needed writes nothing")
        }
    }

    fn reads(delay: Duration) -> Arc<dyn PathReads> {
        Arc::new(Slow {
            delay,
            key: "p/s/ctx/k".to_string(),
        })
    }

    #[test]
    fn a_read_inside_the_limit_answers() {
        let got = get_within(
            &reads(Duration::ZERO),
            Limit::from_now(Duration::from_secs(30)),
            "p/s/ctx/k".to_string(),
            16,
        );
        assert_eq!(got, Ok(Some(b"x".to_vec())));
    }

    #[test]
    fn a_read_after_the_limit_passed_is_unchecked_and_never_asked() {
        let limit = Limit::from_now(Duration::ZERO);
        let got = get_within(&reads(Duration::ZERO), limit, "p/s/ctx/k".to_string(), 16);
        assert!(got.unwrap_err().contains("limit"));
    }

    #[test]
    fn a_read_the_limit_cuts_off_is_unchecked_once_it_passes() {
        let started = Instant::now();
        let got = get_within(
            &reads(Duration::from_secs(3)),
            Limit::from_now(Duration::from_millis(200)),
            "p/s/ctx/k".to_string(),
            16,
        );
        assert!(got.unwrap_err().contains("limit"));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }
}
