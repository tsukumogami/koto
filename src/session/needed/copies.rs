//! The last look `koto session needed` takes under the cloud backend: the
//! copies of children's questions and needs that only the bucket holds.
//!
//! A child's item is copied to the session responsible for it when it is
//! raised, and under the cloud backend that copy goes to the bucket alone:
//! not even the host that wrote it keeps a trace. Once the child is removed,
//! the copy is the only record of an item nobody has decided, so a path
//! whose sessions hold one is needed, as it is under the local backend
//! (the copies rule of [`super::items`]).
//!
//! [`look`] runs only when nothing else keeps the path. When what is here
//! leaves the path undecided, only an open copy it finds changes that.
//!
//! It lists each session's reserved area
//! (`<prefix>/<name>/ctx/koto/children/`), skipping a session whose bucket
//! walk already listed it and found no copy, then reads the copies found,
//! with the pointers and links that vouch for them, and judges them by the
//! one open-copy rule ([`open_copies`]). An open copy that a responsible
//! session has settled keeps nothing ([`disposed`], [`Settlers`]).
//!
//! When none is open but the holder has a record koto refuses about a
//! question among its copies, or a file that shows whether an answer to one
//! counts can't be read ([`Noted`]), nothing can be decided, as for a
//! question of its own. The same goes for a signed answer passed over because
//! the session that asked its question isn't here, unless every copied
//! question that reads as closed was dismissed or inherited
//! ([`Copied::closed`]). Everything is listed or read; nothing is written.
//!
//! What can't be listed or read keeps the path, with a line of its own that
//! counts the sessions not checked and says why, and whether the time limit
//! was reached. A request the bucket throttled is one that failed, never an
//! absent copy.
//!
//! The limit bounds how many sessions a path can hold and still be let go.
//! On 2026-12-19, with 174 ms for a listing, the largest path on one
//! maintainer's host (316 sessions) took 2.0 s at [`AT_ONCE`] requests at
//! once, of the 3.5 s [`super::BUCKET_LIMIT`] allows. A path past the limit
//! stays needed on every call, and the count in the line is what shows it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::asks::{self, Limit, Missed};
use super::items::left_out::{Broken, Noted};
use super::items::{self, Copied, Kept, Reads, Refused};
use super::{read_header, Answer, Bucket, PathReads};
use crate::decisions::body::DecisionBody;
use crate::decisions::children::carry;
use crate::decisions::children::orphaned::{disposed, holds_child_copies, open_copies, OpenCopy};
use crate::decisions::children::read::{BucketSource, Standing};
use crate::decisions::children::settlers::Settlers;
use crate::decisions::children::AREA;
use crate::decisions::read::{read_session_with, Entry};
use crate::decisions::route::REQUEST_WAIT;
use crate::session::continues_bucket::is_workspace_prefix;
use crate::session::fleet::{shown_wait, FleetBucket, Listed};
use crate::session::local::{prefix_for_workspace, LocalBackend};
use crate::session::sync_stamp::Stamp;
use crate::session::Backend;

/// The most requests in flight at once. A constant for the reason
/// [`super::MAX_CONCURRENT_WALKS`] is one; higher than that, since each is
/// one small listing or read, not a walk of up to fifty.
pub(super) const AT_ONCE: usize = 64;

/// The most bytes of a session's name in the line about what wasn't
/// checked, so the reason after it still shows.
const MAX_SHOWN_NAME: usize = 40;

/// One bucket request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ask {
    /// Every object under a prefix.
    List(String),
    /// One object, and the most bytes of it to take. The request asks for
    /// that range alone, but the answer is read to its end before the cap
    /// applies, so a service that ignores the range sends the whole object.
    Get(String, usize),
}

/// What an [`Ask`] answered, with the reason when it failed.
enum Got {
    Listed(Result<Vec<Listed>, String>),
    Object(Result<Option<Vec<u8>>, String>),
}

impl Got {
    fn failed(&self) -> bool {
        matches!(self, Got::Listed(Err(_)) | Got::Object(Err(_)))
    }
}

fn ask(bucket: &dyn PathReads, ask: &Ask) -> Got {
    let once = || match ask {
        Ask::List(prefix) => Got::Listed(bucket.fleet_list(prefix)),
        Ask::Get(key, max) => Got::Object(bucket.fleet_get(key, *max)),
    };
    asks::twice(once, Got::failed)
}

/// The bucket as read so far. The open-copy rule reads it as if it were the
/// bucket; an object not read yet is noted in `wanted` and answers as a
/// failed read, so the caller fetches what was wanted, all at once, and
/// judges again until nothing is.
#[derive(Default)]
struct Gathered {
    lists: BTreeMap<String, Result<Vec<Listed>, String>>,
    objects: BTreeMap<String, Result<Option<Vec<u8>>, String>>,
    wanted: Mutex<BTreeSet<Ask>>,
    /// The limit passed with something still unanswered.
    late: bool,
}

impl Gathered {
    /// Ask the bucket for each of `asks` and keep the answers.
    fn fetch(&mut self, bucket: &Arc<dyn PathReads>, limit: Limit, asks: Vec<Ask>) {
        let reads = Arc::clone(bucket);
        let got = asks::run(asks.clone(), AT_ONCE, limit, move |a: &Ask| {
            ask(reads.as_ref(), a)
        });
        for (asked, got) in asks.into_iter().zip(got) {
            let missed = match got {
                Ok(Got::Listed(listed)) => {
                    if let Ask::List(prefix) = asked {
                        self.lists.insert(prefix, listed);
                    }
                    continue;
                }
                Ok(Got::Object(object)) => {
                    if let Ask::Get(key, _) = asked {
                        self.objects.insert(key, object);
                    }
                    continue;
                }
                Err(Missed::Late) => {
                    self.late = true;
                    "no answer before the limit"
                }
                Err(Missed::Ended) => "the read ended without an answer",
            };
            match asked {
                Ask::List(prefix) => {
                    self.lists.insert(prefix, Err(missed.to_string()));
                }
                Ask::Get(key, _) => {
                    self.objects.insert(key, Err(missed.to_string()));
                }
            }
        }
    }

    fn take_wanted(&self) -> Vec<Ask> {
        let mut wanted = self.wanted.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *wanted).into_iter().collect()
    }

    fn want(&self, ask: Ask) -> String {
        self.wanted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ask);
        "not read yet".to_string()
    }
}

impl FleetBucket for Gathered {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        match self.lists.get(prefix) {
            Some(listed) => listed.clone(),
            None => Err(self.want(Ask::List(prefix.to_string()))),
        }
    }

    fn fleet_get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
        match self.objects.get(key) {
            Some(object) => object.clone(),
            None => Err(self.want(Ask::Get(key.to_string(), max))),
        }
    }

    fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
        Err("koto session needed writes nothing".to_string())
    }
}

/// One session under the path, and where the bucket may keep it.
struct Holder {
    name: String,
    /// The one prefix its header records, or, for a session from before
    /// headers recorded it, each prefix it may lie under.
    prefixes: Vec<String>,
}

/// The workspace prefixes the bucket may keep session `name` under. The
/// rule is [`CloudBackend::home_prefix`]'s: the prefix its header records,
/// else its anchor's prefix and the one its sync stamp names. That method
/// can't be asked here, since a read-only bucket reader always answers its
/// own prefix and has none.
///
/// [`CloudBackend::home_prefix`]: crate::session::cloud::CloudBackend::home_prefix
fn prefixes_of(base: &Path, name: &str) -> Vec<String> {
    let header = read_header(base, name).unwrap_or_default();
    let field = |pointer: &str| header.pointer(pointer).and_then(|v| v.as_str());
    if let Some(prefix) = field("/origin/store/prefix").filter(|p| is_workspace_prefix(p)) {
        return vec![prefix.to_string()];
    }
    let anchored = field("/execution_dir")
        .or_else(|| field("/origin/anchor"))
        .and_then(|dir| prefix_for_workspace(Path::new(dir)).ok());
    let stamped = Stamp::load(&base.join(name)).and_then(|s| {
        s.state_key
            .split('/')
            .next()
            .filter(|p| is_workspace_prefix(p))
            .map(str::to_string)
    });
    let mut prefixes: Vec<String> = anchored.into_iter().collect();
    prefixes.extend(stamped.filter(|s| !prefixes.contains(s)));
    prefixes
}

/// The listing that shows the copies `name` holds at `prefix`, as
/// [`BucketSource`] asks for it.
fn area_of(prefix: &str, name: &str) -> String {
    format!("{prefix}/{name}/ctx/{AREA}/")
}

/// The sessions that couldn't be checked, for the line.
#[derive(Default)]
struct Unchecked {
    count: usize,
    /// The first one's name, and why.
    first: Option<(String, String)>,
}

impl Unchecked {
    /// Count `name` as unchecked for `why`, kept on one line: a bucket's
    /// error body can hold line breaks, and the verb prints one line.
    fn add(&mut self, name: &str, why: String) {
        self.count += 1;
        self.first.get_or_insert_with(|| {
            let why: Vec<&str> = why
                .split(|c: char| c.is_whitespace() || c.is_control())
                .filter(|word| !word.is_empty())
                .collect();
            (name.to_string(), why.join(" "))
        });
    }

    /// The answer, when any session wasn't checked. `limit` is given when it
    /// was reached. The counts and the limit come before the name and the
    /// reason, so a cut never drops them.
    fn answer(self, of: usize, limit: Option<Limit>) -> Option<Answer> {
        let (name, why) = self.first?;
        let reached = limit.map_or(String::new(), |l| {
            format!(" (the {} limit was reached)", shown_wait(l.whole()))
        });
        Some(Answer::Undecided(format!(
            "can't decide: {} of {of} sessions' bucket copies weren't checked{reached}; \
             session {}: {why}",
            self.count,
            items::cut(&name, MAX_SHOWN_NAME),
        )))
    }
}

/// Look in the bucket for an open copy held by a session of `under`, the
/// sessions anchored under the path. `empty` names those whose whole prefix
/// a bucket walk of this call listed and found no copy in. `None` when none
/// holds one, every session having been checked.
pub(super) fn look(
    base: &Path,
    under: &[String],
    empty: &BTreeSet<String>,
    bucket: &Bucket,
) -> Option<Answer> {
    let (bucket, limit) = match bucket {
        Bucket::None => return None,
        Bucket::Unavailable => {
            let mut unchecked = Unchecked::default();
            for name in under {
                unchecked.add(name, "the bucket can't be reached".to_string());
            }
            return unchecked.answer(under.len(), None);
        }
        Bucket::Reads(bucket, limit) => (bucket, *limit),
    };
    let store = Backend::Local(LocalBackend::with_base_dir(base.to_path_buf()));
    let holders: Vec<Holder> = under
        .iter()
        .filter(|name| !empty.contains(*name))
        .map(|name| Holder {
            name: name.clone(),
            prefixes: prefixes_of(base, name),
        })
        .collect();

    let mut gathered = Gathered::default();
    let lists = holders
        .iter()
        .flat_map(|h| h.prefixes.iter().map(|p| Ask::List(area_of(p, &h.name))))
        .collect();
    gathered.fetch(bucket, limit, lists);

    // Most sessions hold no copy, and their listing settles them.
    let holding: Vec<&Holder> = holders
        .iter()
        .filter(|h| {
            h.prefixes.is_empty()
                || ctx_of(&store, &h.name).is_some_and(|ctx| holds_child_copies(&ctx))
                || h.prefixes.iter().any(|p| {
                    !matches!(gathered.lists.get(&area_of(p, &h.name)), Some(Ok(l)) if l.is_empty())
                })
        })
        .collect();
    let mut reads = Reads::new(&store);
    let mut unlisted: BTreeMap<&str, String> = BTreeMap::new();
    let mut own: BTreeMap<&str, Vec<Entry>> = BTreeMap::new();
    for h in &holding {
        reads.rely(&h.name);
        let entries = match reads.entries(&h.name) {
            Ok(entries) => entries.to_vec(),
            Err(why) => {
                unlisted.insert(&h.name, why);
                Vec::new()
            }
        };
        own.insert(&h.name, entries);
    }

    // A round reads what the one before it found missing: the copies with
    // their pointers, then the links of the copies no pointer vouches for.
    // Every object asked for is kept, read or failed, so the rounds end.
    let judged = loop {
        let judged: Vec<(&Holder, Judged)> = holding
            .iter()
            .map(|h| (*h, judge(&store, &gathered, h, &own[h.name.as_str()])))
            .collect();
        let wanted = gathered.take_wanted();
        if wanted.is_empty() {
            break judged;
        }
        gathered.fetch(bucket, limit, wanted);
    };

    let mut kept: Vec<Kept> = Vec::new();
    let mut unchecked = Unchecked::default();
    // The first refused record about a question its session holds a copy of,
    // or file that can't be read behind what the rules made of the copy.
    let mut refused: Option<String> = None;
    // The first signed answer passed over that may open a copied question.
    let mut passed_over: Option<String> = None;
    let mut responsible: Option<Result<Option<String>, String>> = None;
    // A copy is released by the session responsible for its holder, or by
    // the one responsible for the child that raised it: they differ once
    // the holder was moved aside.
    let mut settlers = Settlers::default();
    for (holder, judged) in judged {
        reads.add_refused(&holder.name, judged.refused);
        if refused.is_none() {
            refused = reads
                .refused_on_copies(&holder.name, &judged.copied)
                .or(judged.broken);
        }
        if !judged.open.is_empty() || judged.passed_over.is_some() {
            let whom = items::responsible_name(&store, &holder.name);
            let decided = match &whom {
                Ok(Some(r)) => read_session_with(&store, r, false),
                _ => Vec::new(),
            };
            let mut released = |copy: &OpenCopy| {
                disposed(&decided, &copy.identity)
                    || settlers.settled(&store, copy, &mut |s| read_session_with(&store, s, false))
            };
            if let Some((line, closed)) = judged.passed_over {
                if passed_over.is_none() && !closed.iter().all(&mut released) {
                    passed_over = Some(line);
                }
            }
            let before = kept.len();
            for copy in judged.open {
                if released(&copy) {
                    continue;
                }
                kept.push(Kept {
                    session: holder.name.clone(),
                    what: copy.what,
                    identity: copy.identity,
                });
            }
            if kept.len() > before {
                responsible.get_or_insert(whom);
            }
        }
        if judged.uncarried {
            kept.push(Kept {
                session: holder.name.clone(),
                what: items::UNCARRIED,
                identity: carry::MARK_KEY.to_string(),
            });
            if responsible.is_none() {
                responsible = Some(items::responsible_name(&store, &holder.name));
            }
        }
        let unlisted = unlisted.remove(holder.name.as_str());
        if let Some(why) = judged.unread.or(unlisted) {
            unchecked.add(&holder.name, why);
        }
    }
    if !kept.is_empty() {
        let responsible = responsible.unwrap_or(Ok(None));
        return Some(Answer::Needed(items::kept_line(&kept, &responsible)));
    }
    if let Some(why) = refused.or(passed_over) {
        return Some(Answer::Undecided(format!("can't decide: {why}")));
    }
    unchecked.answer(under.len(), gathered.late.then_some(limit))
}

/// This host's `ctx/` for session `name`.
fn ctx_of(store: &Backend, name: &str) -> Option<PathBuf> {
    match store {
        Backend::Local(local) => Some(local.ctx_path(name)),
        Backend::Cloud(_) => None,
    }
}

/// What one session's reserved area holds, as far as it was read.
struct Judged {
    open: Vec<OpenCopy>,
    /// The records of every copy read, open or not.
    copied: Vec<DecisionBody>,
    /// The records of those copies koto refuses.
    refused: Vec<Refused>,
    /// The line for a file that can't be read, behind what the question
    /// rules made of those copies.
    broken: Option<String>,
    /// The line for a signed answer they passed over, with the copied
    /// questions that read as closed beside it.
    passed_over: Option<(String, Vec<OpenCopy>)>,
    /// Whether its entries aren't all carried up yet to the session
    /// responsible for it.
    uncarried: bool,
    /// The first thing that couldn't be read.
    unread: Option<String>,
}

/// Judge what `holder` holds at each place the bucket may keep it, merged
/// at the first with this host's own files for it, as the rest of koto
/// reads them.
fn judge(store: &Backend, gathered: &Gathered, holder: &Holder, own: &[Entry]) -> Judged {
    let mut out = Judged {
        open: Vec::new(),
        copied: Vec::new(),
        refused: Vec::new(),
        broken: None,
        passed_over: None,
        uncarried: false,
        unread: None,
    };
    if holder.prefixes.is_empty() {
        out.unread = Some("where the bucket keeps it is unknown".to_string());
    }
    let noted = Noted::new(store);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (i, prefix) in holder.prefixes.iter().enumerate() {
        let ctx = ctx_of(store, &holder.name).filter(|_| i == 0);
        // The wait is the real bucket's; `gathered` answers at once.
        let Some(source) = BucketSource::new(gathered, prefix, &holder.name, ctx, REQUEST_WAIT)
        else {
            out.unread
                .get_or_insert_with(|| "its name can't name a bucket key".to_string());
            continue;
        };
        let standing = Standing {
            receiver: holder.name.clone(),
            own: own.to_vec(),
            host: &noted,
        };
        let area = Copied::new(&source);
        let judged = open_copies(&area, &standing);
        let anchors = area.anchors(&standing.own);
        let closed = area.closed(&judged, &standing.own);
        let (records, refused) = area.into_records();
        match noted.broken(&anchors) {
            Some(broken @ Broken::Question(_)) => {
                let line = || (broken.copy_line(), Vec::new());
                out.passed_over.get_or_insert_with(line).1.extend(closed);
            }
            Some(broken) => {
                out.broken.get_or_insert_with(|| broken.copy_line());
            }
            None => {}
        }
        out.copied.extend(records);
        out.refused.extend(refused);
        match judged {
            Ok(copies) => {
                for copy in copies.open {
                    if seen.insert(copy.identity.clone()) {
                        out.open.push(copy);
                    }
                }
                if let Some(why) = copies.unread.first() {
                    // `copy <key> <reason>`: the key alone would fill the
                    // line.
                    let reason = why.splitn(3, ' ').nth(2).unwrap_or(why);
                    out.unread
                        .get_or_insert_with(|| format!("a copy: {reason}"));
                }
                match carry::pending(store, &source, &holder.name, copies.entries) {
                    Ok(Some(_)) => out.uncarried = true,
                    Ok(None) => {}
                    Err(why) => {
                        out.unread.get_or_insert(why);
                    }
                }
            }
            Err(why) => {
                out.unread.get_or_insert(why);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
