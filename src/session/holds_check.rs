//! Compare the sessions an anchor holds in this home with the holds
//! pointers the bucket has under that anchor, and write each missing one
//! again (koto#1442).
//!
//! A read in another home finds a held session only through its pointer,
//! `<Ap>/<anchor>/ctx/koto/holds/<Wp>/<workflow>`. A tick writes one when
//! this host keeps no copy of it ([`anchor::ensure_holds_pointer`]), so a
//! pointer the bucket lost afterwards stayed lost, and the session's
//! questions were missing from every other home's list. koto never deletes a
//! single holds pointer, so one that is missing was never removed on
//! purpose.
//!
//! What should be there is read from this home alone: every session with a
//! held-by link to the anchor. A name that carries one costs one `lstat`.
//! What is there is one listing of the anchor's holds area, a request per
//! 1,000 pointers. Each pointer missing costs one PUT.
//!
//! It runs at `koto next` under the anchor and at `koto session anchor
//! open`. A complete comparison isn't repeated for [`EVERY`]; after one that
//! failed or ran out of time the next is due once the check window
//! (`session.cloud.check_window_secs`) has passed, and after a tick or an
//! init whose own pointer was refused it is due at once. The record of the
//! last one is a file of this host ([`sync_stamp::HOLDS_CHECK_FILE`]).
//!
//! A closed anchor is neither ticked under nor opened again, so its
//! successor compares what it holds ([`take_over`]), and keeps it on a list
//! ([`sync_stamp::HOLDS_EARLIER_FILE`]) until one such comparison was
//! complete. The list passes on to the next successor.
//!
//! It never fails a command: the caller prints [`Unsettled`] on stderr and
//! goes on. It ends [`TIME_LIMIT`] after it began, and what is still
//! missing then is written by the next ones.
//!
//! What it can't mend: a home where koto no longer runs under the anchor
//! compares nothing, and a session whose header records no bucket prefix
//! (created under the local store, or by a koto that recorded none) is
//! passed over, since nothing here says where the bucket keeps it. So is one
//! whose pointer this host can't build or keep, such as a session with no
//! session id: trying again changes nothing there.

use std::collections::BTreeSet;
use std::fmt;
use std::time::{Duration, Instant, SystemTime};

use crate::session::cloud::CloudBackend;
use crate::session::links::{link_key, LinkKind};
use crate::session::{anchor, fleet, store_context, sync_stamp, SessionBackend};

/// How long a complete comparison stands.
pub const EVERY: Duration = Duration::from_secs(600);

/// How long koto waits for the listing of an anchor's holds pointers.
pub const LIST_WAIT: Duration = Duration::from_secs(3);

/// How long one command compares at most, listings and writes together. The
/// lookup of an anchor whose header records no prefix can add to it.
pub const TIME_LIMIT: Duration = Duration::from_secs(5);

/// How many pointers are written at once.
const WRITERS: usize = 8;

/// A comparison that couldn't settle every session the anchor holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsettled {
    pub anchor: String,
    /// How many pointers are still missing, and of how many sessions;
    /// `None` when koto couldn't tell.
    pub missing: Option<(usize, usize)>,
    pub reason: String,
}

impl fmt::Display for Unsettled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            anchor,
            missing,
            reason,
        } = self;
        match missing {
            Some((missing, held)) => write!(
                f,
                "{missing} of the {held} sessions anchor '{anchor}' holds here have no pointer \
                 in the bucket, so a read on another machine may miss their questions"
            )?,
            None => write!(
                f,
                "could not tell whether the bucket has a pointer for every session anchor \
                 '{anchor}' holds here; a read on another machine may miss questions"
            )?,
        }
        write!(
            f,
            ": {reason}; koto tries again at a later `koto next` under that anchor or its \
             successor, or when one of them is opened"
        )
    }
}

/// A session held here whose pointer belongs in the bucket.
struct Held {
    name: String,
    prefix: String,
    session_id: String,
}

/// Make the next comparison of `anchor` due at once, after a command whose
/// own pointer under it was refused.
pub fn make_due(cloud: &CloudBackend, anchor: &str) {
    sync_stamp::forget_holds_check(&cloud.session_dir(anchor));
}

/// Compare what `anchor` holds here with the bucket and write what is
/// missing there, when a comparison is due, and then the same for the
/// anchors before it that are still on its list. `None` when nothing is
/// known to be unsettled.
pub fn run(cloud: &CloudBackend, anchor: &str) -> Option<Unsettled> {
    if cloud.is_read_only() {
        return None;
    }
    let until = Instant::now() + TIME_LIMIT;
    match look(cloud, anchor, until) {
        Look::Unsettled(unsettled) => Some(unsettled),
        Look::Settled | Look::NotDue => settle_earlier(cloud, anchor, until),
    }
}

/// [`run`] for `successor`, just opened after `earlier`: it holds nothing
/// yet, so what `earlier` holds is compared, and stays on the successor's
/// list, with what was still on `earlier`'s own, until that is complete.
pub fn take_over(cloud: &CloudBackend, successor: &str, earlier: &str) -> Option<Unsettled> {
    if cloud.is_read_only() {
        return None;
    }
    let mut names = vec![earlier.to_string()];
    names.extend(sync_stamp::load_earlier_anchors(
        &cloud.session_dir(earlier),
    ));
    // The list first, so that an open stopped on the way loses nothing.
    sync_stamp::save_earlier_anchors(&cloud.session_dir(successor), &names);
    make_due(cloud, earlier);
    settle_earlier(cloud, successor, Instant::now() + TIME_LIMIT)
}

/// Compare the anchors on `anchor`'s list and take each one that is settled
/// off it. It stops at the first that isn't, since the bucket is most likely
/// not answering, and when too little of the time is left for a listing.
fn settle_earlier(cloud: &CloudBackend, anchor: &str, until: Instant) -> Option<Unsettled> {
    let dir = cloud.session_dir(anchor);
    let names = sync_stamp::load_earlier_anchors(&dir);
    let mut unsettled = None;
    let left: Vec<String> = names
        .iter()
        .filter(|name| {
            if unsettled.is_some() || Instant::now() + LIST_WAIT > until {
                return true;
            }
            match look(cloud, name, until) {
                Look::Settled => false,
                Look::NotDue => true,
                Look::Unsettled(why) => {
                    unsettled = Some(why);
                    true
                }
            }
        })
        .cloned()
        .collect();
    if left != names {
        sync_stamp::save_earlier_anchors(&dir, &left);
    }
    unsettled
}

/// What [`look`] found.
enum Look {
    /// Every pointer koto can write is in place, or there is none to write.
    Settled,
    /// The last comparison still stands.
    NotDue,
    Unsettled(Unsettled),
}

/// One comparison of one anchor, when it is due, ending at `until`.
fn look(cloud: &CloudBackend, anchor: &str, until: Instant) -> Look {
    if !anchor::is_anchor(cloud, anchor) {
        return Look::Settled;
    }
    let dir = cloud.session_dir(anchor);
    let bucket = cloud.bucket_name();
    let last = sync_stamp::load_holds_check(&dir, &bucket, SystemTime::now());
    if !due(last, cloud.check_window()) {
        return Look::NotDue;
    }
    let settled = match held_here(cloud, anchor, &bucket) {
        // Nothing was compared, so nothing is recorded: a record made when
        // the anchor opened would put off the first comparison that counts.
        Ok(held) if held.is_empty() => return Look::Settled,
        Ok(held) => compare(cloud, anchor, &held, until),
        Err(e) => Err((None, e)),
    };
    // The time it ended, so that one that used all of its time isn't due
    // again at once.
    sync_stamp::save_holds_check(&dir, &bucket, settled.is_ok(), SystemTime::now());
    match settled {
        Ok(()) => Look::Settled,
        Err((missing, reason)) => Look::Unsettled(Unsettled {
            anchor: anchor.to_string(),
            missing,
            reason: one_line(&reason),
        }),
    }
}

/// `text` on one line: a bucket's error can carry the lines of its answer.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a comparison is due, `last` being how long ago the last one was
/// made and whether it was complete. A window of 0 makes every one due.
fn due(last: Option<(Duration, bool)>, window: Duration) -> bool {
    match last {
        None => true,
        Some(_) if window.is_zero() => true,
        Some((age, true)) => age >= EVERY,
        Some((age, false)) => age >= window,
    }
}

type Failure = (Option<(usize, usize)>, String);

fn compare(
    cloud: &CloudBackend,
    anchor: &str,
    held: &[Held],
    until: Instant,
) -> Result<(), Failure> {
    // No answer of the command speaks of these pointers.
    let _older = store_context::push_older_writes();
    // An anchor whose header records no prefix costs a lookup, with the
    // limits every lookup has (10 seconds). A shorter one isn't safe: its
    // failure is remembered, and what the command writes to the anchor
    // later would go under this directory's prefix.
    let (home, _) = cloud
        .home_within(anchor, Duration::MAX, Duration::MAX)
        .map_err(|e| (None, e))?
        .ok_or_else(|| (None, "the bucket has two copies of the anchor".to_string()))?;
    if Instant::now() >= until {
        return Err((None, "looking up the anchor took too long".to_string()));
    }
    let root = fleet::holds_root(&home, anchor);
    let there: BTreeSet<(String, String)> = cloud
        .list_whole_within(
            &root,
            LIST_WAIT.min(until.saturating_duration_since(Instant::now())),
        )
        .map_err(|e| (None, e))?
        .iter()
        .filter_map(|o| fleet::parse_pointer_key(o.key.strip_prefix(&root)?).ok())
        .collect();
    let missing: Vec<&Held> = held
        .iter()
        .filter(|h| !there.contains(&(h.prefix.clone(), h.name.clone())))
        .collect();
    let failed: Vec<String> = crate::decisions::fan_out(&missing, WRITERS, |h| {
        if Instant::now() >= until {
            return Some(format!("it stopped after {} seconds", TIME_LIMIT.as_secs()));
        }
        anchor::write_holds_pointer(cloud, anchor, &h.name, &h.session_id, until)
            .err()
            .filter(anchor::bucket_refused)
            .map(|e| format!("{e:#}"))
    })
    .into_iter()
    .flatten()
    .collect();
    match failed.first() {
        None => Ok(()),
        Some(first) => Err((Some((failed.len(), held.len())), first.clone())),
    }
}

/// The sessions of this home that hold a held-by link to `anchor` and whose
/// header says where `bucket` keeps them.
fn held_here(cloud: &CloudBackend, anchor: &str, bucket: &str) -> Result<Vec<Held>, String> {
    let base = anchor::base_dir(cloud);
    let link = link_key(LinkKind::HeldBy, anchor);
    let unreadable = |e: std::io::Error| format!("{} can't be read: {e}", base.display());
    let mut held = Vec::new();
    for entry in std::fs::read_dir(&base).map_err(unreadable)? {
        let Ok(name) = entry.map_err(unreadable)?.file_name().into_string() else {
            continue;
        };
        // The link first: nearly every session of a home belongs to other
        // anchors, and this is all one of those costs.
        let path = base.join(&name).join("ctx").join(&link);
        let linked = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
        if !linked || name == anchor || !fleet::is_session_name(&name) {
            continue;
        }
        let Some((prefix, session_id)) = anchor::bucket_identity(cloud, &name, bucket) else {
            continue;
        };
        held.push(Held {
            name,
            prefix,
            session_id,
        });
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(5);
    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_complete_comparison_stands_for_ten_minutes() {
        assert!(due(None, WINDOW));
        assert!(!due(Some((Duration::ZERO, true)), WINDOW));
        assert!(!due(Some((EVERY - SECOND, true)), WINDOW));
        assert!(due(Some((EVERY, true)), WINDOW));
    }

    #[test]
    fn one_that_failed_stands_for_the_check_window() {
        assert!(!due(Some((WINDOW - SECOND, false)), WINDOW));
        assert!(due(Some((WINDOW, false)), WINDOW));
    }

    #[test]
    fn a_window_of_zero_makes_every_comparison_due() {
        assert!(due(Some((Duration::ZERO, true)), Duration::ZERO));
        assert!(due(Some((Duration::ZERO, false)), Duration::ZERO));
    }

    #[test]
    fn the_line_says_how_many_are_missing_or_that_koto_could_not_tell() {
        let mut u = Unsettled {
            anchor: "anchor-a".into(),
            missing: Some((2, 7)),
            reason: "PUT refused".into(),
        };
        let line = u.to_string();
        assert!(line.starts_with("2 of the 7 sessions anchor 'anchor-a' holds"));
        assert!(line.contains("PUT refused"), "{line}");
        u.missing = None;
        assert!(u.to_string().starts_with("could not tell whether"));
    }
}
