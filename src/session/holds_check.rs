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
//! 1,000 pointers. Each pointer missing costs one PUT, which never replaces
//! one another home wrote since the listing: that one can name a newer
//! session of the same name. A bucket without conditional writes can't hold
//! to that.
//!
//! It runs at `koto next` under the anchor and at `koto session anchor
//! open`. A complete comparison isn't repeated for [`EVERY`]; after one that
//! wasn't complete the next is due once the check window
//! (`session.cloud.check_window_secs`) has passed, and after a tick or an
//! init whose own pointer was refused it is due at once. The record of the
//! last one is a file of this host ([`sync_stamp::HOLDS_CHECK_FILE`]).
//!
//! A closed anchor is neither ticked under nor opened again, so its
//! successor compares what it holds, and keeps it on a list
//! ([`sync_stamp::HOLDS_EARLIER_FILE`]) until one such comparison was
//! complete. The list passes on to the next successor. It is for one bucket:
//! under another, or with no list yet, an anchor finds the ones before it
//! through their logs ([`earlier`]). So an open that ended early leaves none
//! out, and neither does one made under another bucket or by a koto that
//! kept no list.
//!
//! One anchor whose comparison fails doesn't stop those after it, as long as
//! time is left. The order is the same each time, so while failing ones use
//! the time up, the closed anchors behind them wait. The caller prints one
//! line about the failed ones on stderr ([`Unsettled`]) and goes on. All of
//! it ends [`TIME_LIMIT`] after it began, or later by the lookup of an anchor
//! whose header records no prefix (up to 10 seconds), and what is still
//! missing then is written by the next ones.
//!
//! It fails a command in one case: its writes ask for the bucket's version
//! floor like any other, so it can be the first to learn that the floor was
//! raised above this build, or that the bucket doesn't say what it is. The
//! command then ends as it does when one of its own writes learns that. When
//! only the time ran out over the question, the pointer isn't written and
//! the command's next write asks again.
//!
//! What it can't mend: a home where koto no longer runs under the anchor
//! compares nothing, and a session whose header records no bucket prefix
//! (created under the local store, or by a koto that recorded none) is
//! passed over, since nothing here says where the bucket keeps it. So is one
//! with no session id. The way back through the logs ends at an anchor that
//! was removed here, and after [`MAX_SUPERSEDE_HOPS`]: what was held before
//! that is compared by nobody, and nothing says so. An anchor another home
//! removed still gets pointers here; a read ignores them, and they stay in
//! the bucket.
//!
//! While this home's own holds folder of an anchor can't be used (it or a
//! folder above it is a symlink, or it can't be opened or created), koto
//! writes no pointer under that anchor. That is a comparison that failed like
//! any other: while a pointer is missing, the line on stderr names the folder
//! and comes back each time the check window has passed, with one listing
//! each time, until somebody repairs it.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crate::engine::types::SessionKind;
use crate::session::anchor::Before;
use crate::session::cloud::CloudBackend;
use crate::session::links::{link_key, LinkKind, MAX_SUPERSEDE_HOPS};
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
    /// How many further anchors the same command couldn't settle.
    pub others: usize,
}

impl fmt::Display for Unsettled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            anchor,
            missing,
            reason,
            others,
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
        write!(f, ": {reason}")?;
        if *others > 0 {
            write!(f, "; it is the first of {} such anchors", others + 1)?;
        }
        write!(
            f,
            "; koto tries again at a later `koto next` under that anchor or its \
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
/// anchors before it that weren't all compared yet. `None` when nothing is
/// known to be unsettled. A process that sends no request (`koto --offline`)
/// compares nothing and records nothing, so the next one that does compares.
pub fn run(cloud: &CloudBackend, anchor: &str) -> Option<Unsettled> {
    if cloud.is_read_only() || store_context::offline() {
        return None;
    }
    let until = Instant::now() + TIME_LIMIT;
    let mut failed = Vec::new();
    if let Look::Unsettled(why) = look(cloud, anchor, until) {
        failed.push(why);
    }
    settle_earlier(cloud, anchor, until, &mut failed);
    let others = failed.len().saturating_sub(1);
    let first = failed.into_iter().next()?;
    Some(Unsettled { others, ..first })
}

/// The anchors before `anchor` that are still to be compared, the latest
/// first, and whether that is all of them. They are on `anchor`'s list, or,
/// while it has none, each is named by the log of the one after it. That
/// walk ends at an anchor with a list of its own, whose names follow, at one
/// that isn't here, at one already seen, or after [`MAX_SUPERSEDE_HOPS`]. The
/// anchors beyond one that isn't here, or beyond that limit, are left out
/// without a word. A log that can't be read ends it too, and then the names
/// aren't all.
fn earlier(
    anchor: &str,
    list: impl Fn(&str) -> Option<Vec<String>>,
    before: impl Fn(&str) -> Before,
) -> (Vec<String>, bool) {
    let mut names: Vec<String> = Vec::new();
    let mut at = anchor.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        if let Some(listed) = list(&at) {
            for name in listed {
                if name != anchor && !names.contains(&name) {
                    names.push(name);
                }
            }
            break;
        }
        match before(&at) {
            Before::Unknown => return (names, false),
            Before::NotHere | Before::First => break,
            Before::After(name) if name == anchor || names.contains(&name) => break,
            Before::After(name) => {
                names.push(name.clone());
                at = name;
            }
        }
    }
    (names, true)
}

/// Compare the anchors before `anchor` that are still to be compared, keep
/// the ones that aren't settled as its list, and add why to `failed`. It
/// goes on after one that failed, and stops when too little of the time is
/// left for a listing, as after one the bucket never answered; the rest stay
/// on the list. While some of the names aren't known no list is kept, and the
/// next one looks again.
fn settle_earlier(cloud: &CloudBackend, anchor: &str, until: Instant, failed: &mut Vec<Unsettled>) {
    let dir = cloud.session_dir(anchor);
    let bucket = cloud.bucket_name();
    let list = |name: &str| sync_stamp::load_earlier_anchors(&cloud.session_dir(name), &bucket);
    let (names, all) = earlier(anchor, list, |name| anchor::before(cloud, name));
    if all && list(anchor).is_none() {
        // The list first, so that a command stopped on the way loses
        // nothing. The one just before may have lost pointers since its own
        // last comparison.
        sync_stamp::save_earlier_anchors(&dir, &bucket, &names);
        if let Some(before) = names.first() {
            make_due(cloud, before);
        }
    }
    let left: Vec<String> = names
        .iter()
        .filter(|name| {
            if Instant::now() + LIST_WAIT > until {
                return true;
            }
            match look(cloud, name, until) {
                Look::Settled => return false,
                Look::Later => {}
                Look::Unsettled(why) => failed.push(why),
            }
            true
        })
        .cloned()
        .collect();
    if all && left != names {
        sync_stamp::save_earlier_anchors(&dir, &bucket, &left);
    }
}

/// What [`look`] found.
enum Look {
    /// Every pointer koto can write is in place, or there is none to write.
    Settled,
    /// The last comparison still stands, or the anchor's own log can't be
    /// read: it is looked at again later.
    Later,
    Unsettled(Unsettled),
}

/// One comparison of one anchor, when it is due, ending at `until`.
fn look(cloud: &CloudBackend, anchor: &str, until: Instant) -> Look {
    match anchor::kind_of(cloud, anchor) {
        Some(SessionKind::Anchor) => {}
        // It's here and can't be read, so it isn't taken off a list.
        None if anchor::before(cloud, anchor) != Before::NotHere => return Look::Later,
        _ => return Look::Settled,
    }
    let dir = cloud.session_dir(anchor);
    let bucket = cloud.bucket_name();
    let last = sync_stamp::load_holds_check(&dir, &bucket, SystemTime::now());
    if !due(last, cloud.check_window()) {
        return Look::Later;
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
            others: 0,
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

/// What is wrong with this home's holds folder of the anchor in `dir`, below
/// which a pointer failed with `e`. koto opens none of the folders through a
/// symlink, and the system's own word for that is "Not a directory".
fn folder_fault(dir: &Path, e: &anyhow::Error) -> String {
    let mut at = dir.to_path_buf();
    for part in std::iter::once("ctx").chain(anchor::HOLDS_AREA.split('/')) {
        at.push(part);
        if std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_symlink()) {
            return format!(
                "{} is a symlink, and koto writes nothing below one",
                at.display()
            );
        }
    }
    format!("the folder {} can't be used: {e:#}", at.display())
}

/// How many pointers are missing, and of how many sessions, when koto can
/// tell, and why.
type Failure = (Option<(usize, usize)>, String);

fn compare(
    cloud: &CloudBackend,
    anchor: &str,
    held: &[Held],
    until: Instant,
) -> Result<(), Failure> {
    let unknown = |reason: String| (None, reason);
    // No answer of the command speaks of these pointers.
    let _older = store_context::push_older_writes();
    // An anchor whose header records no prefix costs a lookup, with the
    // limits every lookup has (10 seconds). A shorter one isn't safe: its
    // failure is remembered, and what the command writes to the anchor
    // later would go under this directory's prefix.
    let (home, _) = cloud
        .home_within(anchor, Duration::MAX, Duration::MAX)
        .map_err(unknown)?
        .ok_or_else(|| unknown("the bucket has two copies of the anchor".to_string()))?;
    if Instant::now() >= until {
        return Err(unknown("looking up the anchor took too long".to_string()));
    }
    let root = fleet::holds_root(&home, anchor);
    let there: BTreeSet<(String, String)> = cloud
        .list_whole_within(
            &root,
            LIST_WAIT.min(until.saturating_duration_since(Instant::now())),
        )
        .map_err(unknown)?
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
        let put = anchor::PointerPut::Missing { until };
        match anchor::write_holds_pointer(cloud, anchor, &h.name, &h.session_id, put) {
            Ok(_) => None,
            Err(e) if anchor::bucket_refused(&e) => Some(format!("{e:#}")),
            // The bucket has it, and that is all a read elsewhere needs.
            Err(e) if e.is::<anchor::PointerSent>() => None,
            Err(e) if e.is::<std::io::Error>() => {
                Some(folder_fault(&cloud.session_dir(anchor), &e))
            }
            // One that can't be built is never written, so it doesn't keep
            // the anchor on a list.
            Err(_) => None,
        }
    })
    .into_iter()
    .flatten()
    .collect();
    let missing = failed.len();
    match failed.into_iter().next() {
        Some(first) => Err((Some((missing, held.len())), first)),
        None => Ok(()),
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

    /// [`earlier`] of `d`, where `logs` says what came before each anchor
    /// and `lists` what is on the list of each that has one.
    fn walk(logs: &[(&str, Before)], lists: &[(&str, &[&str])]) -> (Vec<String>, bool) {
        let list = |at: &str| {
            let (_, names) = lists.iter().find(|(name, _)| *name == at)?;
            Some(names.iter().map(|n| n.to_string()).collect())
        };
        let before = |at: &str| match logs.iter().find(|(name, _)| *name == at) {
            Some((_, Before::After(name))) => Before::After(name.clone()),
            Some((_, Before::First)) => Before::First,
            Some((_, Before::Unknown)) => Before::Unknown,
            Some((_, Before::NotHere)) | None => Before::NotHere,
        };
        earlier("d", list, before)
    }

    fn after(name: &str) -> Before {
        Before::After(name.to_string())
    }

    #[test]
    fn the_walk_to_the_earlier_anchors_ends_where_it_should() {
        let logs = [("d", after("c")), ("c", after("b")), ("b", Before::First)];
        let names = |of: &[&str]| of.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(walk(&logs, &[]), (names(&["c", "b"]), true));
        // Its own list settles it, an empty one too.
        assert_eq!(walk(&logs, &[("d", &["b"])]), (names(&["b"]), true));
        assert_eq!(walk(&logs, &[("d", &[])]), (names(&[]), true));
        // An earlier one's list takes the place of the rest of the walk.
        assert_eq!(walk(&logs, &[("c", &["a"])]), (names(&["c", "a"]), true));
        assert_eq!(walk(&logs, &[("c", &[])]), (names(&["c"]), true));
        // One that isn't here ends it, and so does a circle.
        assert_eq!(walk(&logs[..1], &[]), (names(&["c"]), true));
        let circle = [("d", after("c")), ("c", after("b")), ("b", after("d"))];
        assert_eq!(walk(&circle, &[]), (names(&["c", "b"]), true));
        // A log that can't be read leaves the rest unknown.
        let unread = [("d", after("c")), ("c", Before::Unknown)];
        assert_eq!(walk(&unread, &[]), (names(&["c"]), false));
        assert_eq!(walk(&[("d", Before::Unknown)], &[]), (names(&[]), false));
    }

    #[test]
    fn the_walk_to_the_earlier_anchors_has_a_limit() {
        let before = |at: &str| Before::After(format!("{at}x"));
        let (names, all) = earlier("d", |_| None, before);
        assert_eq!((names.len(), all), (MAX_SUPERSEDE_HOPS, true));
    }

    #[test]
    fn the_line_says_how_many_are_missing_or_that_koto_could_not_tell() {
        let mut u = Unsettled {
            anchor: "anchor-a".into(),
            missing: Some((2, 7)),
            reason: "PUT refused".into(),
            others: 0,
        };
        let line = u.to_string();
        assert!(line.starts_with("2 of the 7 sessions anchor 'anchor-a' holds"));
        assert!(line.contains("PUT refused"), "{line}");
        assert!(!line.contains("such anchors"), "{line}");
        u.others = 2;
        let line = u.to_string();
        assert!(line.contains("first of 3 such anchors"), "{line}");
        u.missing = None;
        assert!(u.to_string().starts_with("could not tell whether"));
    }
}
