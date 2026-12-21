//! What a session's reserved area still holds undecided, and which of it
//! outlives the child it came from.
//!
//! When a child is removed, the copy in its receiving session
//! (`ctx/koto/children/`) is the only record left of a question or need it
//! was waiting on, so the session holding the copy must stay until the item
//! is decided. Every site that decides whether a session may go takes its
//! answer from here: the hierarchy judge, the terminal tick, a parent's
//! sweep, `koto session cleanup` and the bucket check through
//! [`OrphanedCopies`], and `koto session needed` through
//! [`open_copies`], which also counts copies whose child is still there.
//!
//! An item is **open** when the reader says so: an accepted copy of a
//! question or need nothing closed, or accepted copies of one that differ.
//! A person's answer read from an accepted copy closes it, and so does an
//! inherit or dismissal by the holder, by the session responsible for the
//! holder, or by the one responsible for the child ([`super::settlers`]).
//!
//! A child is **gone** when the session the live record sits in is neither
//! in this host's store nor, when the bucket is asked, there at the
//! prefix its copy records. For a direct copy that session is the decider;
//! for a carried one it is the carrier, whose own area holds the item. A
//! session is told by its session id ([`super::whereabouts`]): one renamed
//! since its copy was written is still there, and a later one under its
//! name is another session.
//!
//! The same sites keep a session for what it owes ([`super::owed`]), so
//! [`HeldCopies`] carries both, and [`held`] reads both.
//!
//! Whatever can't be read keeps the holder, with the reason: a failed read
//! is never taken for "nothing here".

use std::collections::BTreeMap;
use std::path::Path;

use super::owed::{self, Owed};
use super::read::{self, Accepted, BucketSource, CopySource, LocalSource, Standing, MAX_KEY_DEPTH};
use super::settlers::Settlers;
use super::{local_of, whereabouts, Decider, AREA};
use crate::decisions::body::DecisionBody;
use crate::decisions::questions;
use crate::decisions::read::{read_session, Entry};
use crate::decisions::route::REQUEST_WAIT;
use crate::decisions::store::key_path;
use crate::session::fleet::{is_session_name, shown, FleetBucket};
use crate::session::local::LocalBackend;
use crate::session::{Backend, SessionBackend};

#[cfg(test)]
pub(crate) mod tests;

/// The most children one command asks the bucket about. Past it the rest
/// are reported as unread, which keeps the holder. How many names are tried
/// for each child is a limit of its own, `whereabouts::MAX_CANDIDATES`.
pub const MAX_CHILD_LOOKUPS: usize = 64;

// ===== The flag =====

/// Whether the session files at `ctx` hold any key under
/// `koto/children/`, stopping at the first find and opening no file. What
/// can't be listed, isn't a directory or is nested deeper than any copy key
/// counts as a find, so the reader says why instead of this look losing it.
pub fn holds_child_copies(ctx: &Path) -> bool {
    let root = key_path(ctx, AREA);
    match std::fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        _ => holds_a_key(&root, 1),
    }
}

/// Whether anything but empty directories sits at `path`, `depth` levels
/// below the children's area (`koto/children/`); [`holds_child_copies`] has
/// the rules.
pub(crate) fn holds_a_key(path: &Path, depth: usize) -> bool {
    let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if !is_dir || depth > MAX_KEY_DEPTH {
        return true;
    }
    let Ok(mut entries) = std::fs::read_dir(path) else {
        return true;
    };
    entries.any(|entry| entry.map_or(true, |e| holds_a_key(&e.path(), depth + 1)))
}

// ===== Open copies =====

/// The kind of item `body` is, as the lines that keep a session name it.
pub(crate) fn what_of(body: &DecisionBody) -> &'static str {
    if questions::counts_as_question(body) {
        "question"
    } else {
        "need"
    }
}

/// Whether `entries` hold an inherit or dismissal aimed at `identity`.
pub(crate) fn disposed(entries: &[Entry], identity: &str) -> bool {
    entries.iter().any(|e| match e {
        Entry::Decision(b) => {
            koto_session_reader::decisions::questions::is_disposition_moot(b)
                && b.target
                    .as_ref()
                    .is_some_and(|t| format!("{}/{}", t.id, t.decision) == identity)
        }
        Entry::Unreadable { .. } => false,
    })
}

/// The session a copy's live record sits in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Source {
    pub prefix: String,
    pub name: String,
    pub session_id: String,
}

impl Source {
    fn of(copy: &Accepted) -> Source {
        match &copy.carried {
            Some(c) => Source {
                prefix: c.carrier.prefix.clone(),
                name: c.carrier.name.clone(),
                session_id: c.carrier.session_id.clone(),
            },
            None => Source {
                prefix: copy.bundle.decider.prefix.clone(),
                name: copy.bundle.decider.name.clone(),
                session_id: copy.bundle.decider.session_id.clone(),
            },
        }
    }
}

/// One open item a reserved area holds a copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenCopy {
    /// `<raiser's session id>/<decision id>`.
    pub identity: String,
    /// `question` or `need`.
    pub what: &'static str,
    /// Where its live record sits while that session exists.
    pub source: Source,
    /// The session that raised it, as the copy records it.
    pub raiser: Decider,
}

/// The open items of a reserved area, and the copies it couldn't read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OpenCopies {
    pub open: Vec<OpenCopy>,
    /// `copy <key> <reason>`, one per copy or pointer that couldn't be read.
    pub unread: Vec<String>,
    /// How many entries a carry takes from the area, open or not
    /// ([`super::carry::carried_entries`]).
    pub entries: usize,
}

/// The one open-copy rule: every accepted open copy `source` reads, every
/// question or need whose accepted copies differ, and every copy that
/// couldn't be read. A copy that fails the membership check, or whose key
/// is invalid, is in neither list. `Err` when the area can't be listed.
pub(crate) fn open_copies(
    source: &dyn CopySource,
    standing: &Standing<'_>,
) -> Result<OpenCopies, String> {
    let copies = read::enumerate(source, None, standing)?;
    let of = |a: &Accepted, what| OpenCopy {
        identity: a.identity.clone(),
        what,
        source: Source::of(a),
        raiser: a.bundle.decider.clone(),
    };
    let mut open: Vec<OpenCopy> = copies
        .accepted
        .iter()
        .filter(|i| i.open)
        .map(|i| of(&i.copy, what_of(&i.copy.record)))
        .collect();
    for c in copies.conflicting.iter().filter(|c| c.question) {
        open.extend(c.copies.first().map(|a| of(a, what_of(&a.record))));
    }
    let unread = copies
        .unread
        .iter()
        .chain(&copies.unreadable)
        .map(|r| format!("copy {} {}", r.key, r.reason))
        .collect();
    let entries = super::carry::carried_entries(&copies).len();
    Ok(OpenCopies {
        open,
        unread,
        entries,
    })
}

// ===== Orphaned copies =====

/// An open item whose child is gone: the copy is the only record left.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Orphaned {
    /// `<raiser's session id>/<decision id>`.
    pub identity: String,
    /// `question` or `need`.
    pub what: &'static str,
    /// The removed session its live record sat in.
    pub child: String,
    /// That session's workspace prefix.
    pub child_prefix: String,
}

/// What a session is kept for among the copies it holds and owes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldCopies {
    /// The orphaned open items, by identity.
    pub orphaned: Vec<Orphaned>,
    /// The copies it owes the session responsible for it.
    pub owed: Owed,
    /// What couldn't be read to tell, one line each.
    pub unreadable: Vec<String>,
}

impl HeldCopies {
    pub const EMPTY: HeldCopies = HeldCopies {
        orphaned: Vec::new(),
        owed: Owed::EMPTY,
        unreadable: Vec::new(),
    };

    /// Whether the session is kept for them.
    pub fn keeps(&self) -> bool {
        !self.orphaned.is_empty() || self.owed.keeps() || !self.unreadable.is_empty()
    }

    /// The orphaned items' identities.
    pub fn identities(&self) -> Vec<String> {
        self.orphaned.iter().map(|o| o.identity.clone()).collect()
    }

    /// Add `other`'s, each once, in order.
    pub fn merge(&mut self, other: HeldCopies) {
        self.orphaned.extend(other.orphaned);
        self.owed.merge(other.owed);
        self.unreadable.extend(other.unreadable);
        self.normalize();
    }

    /// Sort both lists, each entry once.
    fn normalize(&mut self) {
        self.orphaned.sort();
        self.orphaned.dedup();
        self.unreadable.sort();
        self.unreadable.dedup();
    }

    /// The commands that take over or close what `holder` is kept for: the
    /// item's identity when there is one, `<identity>` when there are more.
    /// `None` with no orphaned item.
    pub fn settle_commands(&self, holder: &str) -> Option<(String, String)> {
        let identity = match self.orphaned.as_slice() {
            [] => return None,
            [one] => shown(&one.identity),
            _ => "<identity>".to_string(),
        };
        Some(settle_commands(&identity, &shown(holder)))
    }

    /// Why the session is kept, as a clause that follows its name.
    pub fn text(&self) -> String {
        let mut each = Vec::new();
        if !self.orphaned.is_empty() {
            each.push(orphaned_text(&self.orphaned));
        }
        if self.owed.keeps() {
            each.push(self.owed.text());
        }
        if !self.unreadable.is_empty() {
            let lines: Vec<String> = self.unreadable.iter().map(|u| shown(u)).collect();
            each.push(format!(
                "may hold a removed child's undecided items or owe a copy, since {}",
                lines.join("; ")
            ));
        }
        each.join("; ")
    }

    /// What lets `holder` go, as a clause that follows `until`.
    pub fn until(&self, holder: &str) -> String {
        let mut each = Vec::new();
        if let Some((inherit, dismiss)) = self.settle_commands(holder) {
            each.push(format!(
                "each is taken over with {inherit} or closed with {dismiss}"
            ));
        }
        if self.owed.keeps() {
            each.push("koto session ensure has delivered what it owes".to_string());
        }
        if each.is_empty() {
            each.push("they can be read".to_string());
        }
        each.join(" and ")
    }
}

/// The commands that take item `identity` over in `session`, or close it
/// there.
pub(crate) fn settle_commands(identity: &str, session: &str) -> (String, String) {
    (
        format!("koto decisions inherit {identity} --in {session}"),
        format!(
            "koto decisions dismiss {identity} --in {session} --disposition \
             <obsolete|duplicate|answered_elsewhere|invalid> --reason <text>"
        ),
    )
}

/// `holds the only copy of open question <identity> from removed child
/// <child>[, ...]`: the clause every report gives after the holder's name.
pub fn orphaned_text(copies: &[Orphaned]) -> String {
    let items: Vec<String> = copies
        .iter()
        .map(|o| {
            format!(
                "open {} {} from removed child {}",
                o.what,
                shown(&o.identity),
                shown(&o.child)
            )
        })
        .collect();
    format!("holds the only copy of {}", items.join(", "))
}

/// What the bucket answered about each child asked about so far.
#[derive(Debug, Default)]
struct Children {
    seen: BTreeMap<Source, Result<bool, String>>,
}

impl Children {
    /// Whether the session `child` names still exists: in the store of
    /// `host`, or in `bucket` when there is one, under the name it has now
    /// ([`super::whereabouts`]). `Err` when it can't be told.
    ///
    /// Only the bucket's answer is remembered. This host's is read each
    /// time: the command asking may have removed the child since it last
    /// asked, and an answer from before that would let the holder of its
    /// last copy go.
    fn exists(
        &mut self,
        host: &Backend,
        bucket: Option<&dyn FleetBucket>,
        child: &Source,
    ) -> Result<bool, String> {
        // Under the name its copy records, nearly always: no scan then.
        if is_session_name(&child.name)
            && host.exists(&child.name)
            && super::session_id_of(host, &child.name)? == child.session_id
        {
            return Ok(true);
        }
        let here = whereabouts::here(host, &child.session_id)?;
        if here.of(&child.name)?.is_some() {
            return Ok(true);
        }
        let Some(bucket) = bucket else {
            return Ok(false);
        };
        if let Some(hit) = self.seen.get(child) {
            return hit.clone();
        }
        if self.seen.len() >= MAX_CHILD_LOOKUPS {
            return Err(format!(
                "child {} wasn't looked up in the bucket: {MAX_CHILD_LOOKUPS} others were, \
                 the most one command asks about",
                shown(&child.name)
            ));
        }
        let answer = whereabouts::in_bucket(bucket, &child.prefix, &child.name, &child.session_id)
            .map(|place| place.is_some());
        self.seen.insert(child.clone(), answer.clone());
        answer
    }
}

/// The reader of orphaned copies one command owns: each holder's area is
/// read once and the bucket asked about each child once, however many sites
/// ask.
pub struct OrphanedCopies {
    /// This host's store. Every read but the bucket's own is made of it.
    host: Backend,
    held: BTreeMap<String, HeldCopies>,
    children: Children,
    areas_read: usize,
}

impl OrphanedCopies {
    /// What `holder` is kept for on this host:
    /// [`OrphanedCopies::orphaned_open`] with what it owes.
    pub fn held(&mut self, holder: &str, holds_child_copies: bool) -> HeldCopies {
        let mut held = self.orphaned_open(holder, holds_child_copies);
        held.merge(owed::held(local_of(&self.host), holder));
        held
    }

    /// A reader over the session store at `base`.
    pub fn new(base: &Path) -> Self {
        OrphanedCopies {
            host: Backend::Local(LocalBackend::with_base_dir(base.to_path_buf())),
            held: BTreeMap::new(),
            children: Children::default(),
            areas_read: 0,
        }
    }

    /// How many reserved areas were read so far.
    pub fn areas_read(&self) -> usize {
        self.areas_read
    }

    /// The open items `holder`'s reserved area on this host holds whose
    /// child is gone, and what couldn't be read to tell.
    /// `holds_child_copies` is the flag the caller's own read of the
    /// session gave ([`holds_child_copies`]): without it nothing is read.
    /// Makes no request, so a child this host doesn't hold counts as gone.
    pub fn orphaned_open(&mut self, holder: &str, holds_child_copies: bool) -> HeldCopies {
        if !holds_child_copies {
            return HeldCopies::EMPTY;
        }
        if let Some(hit) = self.held.get(holder) {
            return hit.clone();
        }
        let source = LocalSource::new(local_of(&self.host).ctx_path(holder));
        let found = self.judge(None, &source, holder);
        self.held.insert(holder.to_string(), found.clone());
        found
    }

    /// [`OrphanedCopies::orphaned_open`] of the area `holder` has in
    /// `bucket` under workspace prefix `prefix`, with this host's own files
    /// of it, where copies are written under the cloud backend. A child
    /// this host doesn't hold is looked up at the prefix its copy records,
    /// once however many copies and holders name it. The area is
    /// read again at each call, so a check right before a delete sees what
    /// was written since the last one.
    pub fn orphaned_open_in(
        &mut self,
        bucket: &dyn FleetBucket,
        prefix: &str,
        holder: &str,
        holds_child_copies: bool,
    ) -> HeldCopies {
        if !holds_child_copies {
            return HeldCopies::EMPTY;
        }
        let local = local_of(&self.host);
        let ctx = local.exists(holder).then(|| local.ctx_path(holder));
        match BucketSource::new(bucket, prefix, holder, ctx, REQUEST_WAIT) {
            Some(source) => self.judge(Some(bucket), &source, holder),
            None => unlisted("the session can't name a bucket key"),
        }
    }

    /// The rule over `source`, asking `bucket` about a child this host
    /// doesn't hold.
    fn judge(
        &mut self,
        bucket: Option<&dyn FleetBucket>,
        source: &dyn CopySource,
        holder: &str,
    ) -> HeldCopies {
        self.areas_read += 1;
        let standing = Standing {
            receiver: holder.to_string(),
            own: read_session(&self.host, holder),
            host: &self.host,
        };
        let copies = match open_copies(source, &standing) {
            Ok(copies) => copies,
            Err(why) => return unlisted(&why),
        };
        let mut out = HeldCopies {
            unreadable: copies.unread,
            ..HeldCopies::EMPTY
        };
        // Whatever it holds stays owed upward until a carry puts it in the
        // session responsible for it, answered and settled items included.
        match super::carry::pending(&self.host, source, holder, copies.entries) {
            Ok(None) => {}
            Ok(Some(carry)) => {
                out.owed.anchor = anchor_of(&self.host, holder);
                out.owed.carry = Some(carry);
            }
            Err(why) => out.unreadable.push(why),
        }
        // The entries of the session responsible for the holder, where an
        // inherit or dismissal of what it holds is recorded once the holder
        // has stopped. Read only when an item is left to ask about.
        let mut responsible: Option<Vec<Entry>> = None;
        let mut settlers = Settlers::default();
        for item in copies.open {
            match self.children.exists(&self.host, bucket, &item.source) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(why) => {
                    out.unreadable.push(why);
                    continue;
                }
            }
            let entries =
                responsible.get_or_insert_with(|| responsible_entries(&self.host, holder));
            if disposed(entries, &item.identity)
                || settlers.settled(&self.host, &item, &mut |s| read_session(&self.host, s))
            {
                continue;
            }
            out.orphaned.push(Orphaned {
                identity: item.identity,
                what: item.what,
                child: item.source.name,
                child_prefix: item.source.prefix,
            });
        }
        out.normalize();
        out
    }
}

/// The directory `holder` is anchored at, for the command that carries its
/// entries; `None` when this host doesn't hold it or its header records none.
fn anchor_of(host: &Backend, holder: &str) -> Option<String> {
    local_of(host)
        .read_header(holder)
        .ok()
        .and_then(|h| h.execution_dir)
        .map(|dir| dir.to_string_lossy().into_owned())
}

fn unlisted(why: &str) -> HeldCopies {
    HeldCopies {
        unreadable: vec![format!("its reserved area can't be read: {why}")],
        ..HeldCopies::EMPTY
    }
}

/// The decision entries of the session responsible for `holder`; none when
/// no session is reachable or it can't be resolved, which closes nothing.
fn responsible_entries(host: &Backend, holder: &str) -> Vec<Entry> {
    match crate::session::needed::items::responsible_name(host, holder) {
        Ok(Some(name)) => read_session(host, &name),
        _ => Vec::new(),
    }
}

/// [`OrphanedCopies::held`] for one question about `holder`, with the flag
/// read from its files on this host. Under the cloud backend
/// copies are written to the bucket only, so the bucket check asks about
/// those ([`OrphanedCopies::orphaned_open_in`]).
pub fn held(backend: &Backend, holder: &str) -> HeldCopies {
    let local = local_of(backend);
    let flag = holds_child_copies(&local.ctx_path(holder));
    OrphanedCopies::new(local.base_dir()).held(holder, flag)
}
