//! Finding out where a session of a shared store runs: what is read before
//! a person's answer is recorded, in as few requests as the store allows.
//! [`crate::decisions::place`] decides by it.
//!
//! One listing of the session's place in the store comes first. When it
//! shows the log this host last synced, and the copy here still begins with
//! those bytes, the copy here is the whole log and nothing more is read,
//! however large it is. Otherwise the end of the store's log is read, and
//! more of it when that end holds no step. A last step that names no koto
//! home takes the version record too.
//!
//! A session that was carried on or replaced by a newer one, or imported under
//! another workspace, is looked up there, in the same way. Its own log is closed, so
//! when the other session isn't found, koto can't tell the place. Neither can
//! it when the store held the log and no longer does: the session was removed,
//! and what this host has is only a copy.
//!
//! Nothing is written, here or in the store, and no listing covers more than
//! one session.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::config::CloudConfig;
use crate::decisions::body::DecisionBody;
use crate::decisions::place::{
    by_home, by_two_signs, is_cancelled, last_step, last_step_line, machine_named, Doubt, LastStep,
    Place, ThisHome, VersionRecord,
};
use crate::decisions::store;
use crate::engine::persistence::{superseded_by_in_log, SupersedeFence};
use crate::engine::supersede_chain::{newest_member, MAX_CHAIN_HOPS};
use crate::session::anchor::ANCHOR_PREFIX;
use crate::session::cloud::{
    floor_bucket, is_not_found, is_workspace_prefix, marker_target_str, CloudBackend, HomePointer,
    HOME_POINTER, MIGRATED_MARKER,
};
use crate::session::continues_bucket::CONTINUED_BY;
use crate::session::gated::GatedBucket;
use crate::session::owed;
use crate::session::owed::{owed, OwedClass};
use crate::session::remote_feed::{failure_class, FailureClass};
use crate::session::state_file_name;
use crate::session::store_context::{allowed, recorded_in_header_line, StoreRef};
use crate::session::summary::SessionSummary;
use crate::session::sync_stamp::{normalize_etag, Stamp};
use crate::session::validate::{session_folder, session_part, validate_session_id};
use crate::session::version::SessionVersion;

/// How much of the end of a log is read first. The last step is nearly always
/// in it, and at 1 MB/s it takes a quarter of a second.
pub const FIRST_READ: u64 = 256 * 1024;

/// How far back from its end a log is read when the first read holds no
/// step. At 1 MB/s that is about two seconds, which leaves the command's limit
/// room for the other requests.
pub const FURTHEST_READ: u64 = 2 * 1024 * 1024;

/// How much of a log's start is read for its header or its first event: as
/// much as of its end, since both hold what the caller passed as variables.
const START_READ: u64 = 256 * 1024;

/// The largest of a session's small objects that is read. koto writes none
/// near it.
const MAX_SMALL_OBJECT: u64 = 64 * 1024;

const VERSION_FILE: &str = "version.json";
const SUMMARY_FILE: &str = "summary.json";
const MANIFEST: &str = "ctx/manifest.json";

/// An object as a listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    /// Without its quotes; empty when the listing gave none.
    pub etag: String,
    pub size: u64,
}

/// The requests the look-up makes, each one answered or failed for good.
pub trait Store {
    /// The objects whose key starts with `under` and has no further `/`, and
    /// the prefixes that do, each ending in `/`. A listing that breaks off
    /// before its end has failed.
    fn list(&self, under: &str) -> Result<Vec<Listed>, FailureClass>;
    /// The object at `key`, or `None` when there is none.
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, FailureClass>;
    /// Bytes `start..=end` of the object at `key`, or to its end.
    fn range(&self, key: &str, start: u64, end: Option<u64>) -> Result<Vec<u8>, FailureClass>;
}

impl Store for GatedBucket {
    fn list(&self, under: &str) -> Result<Vec<Listed>, FailureClass> {
        let pages = GatedBucket::list(self, under.to_string(), Some("/".to_string()))
            .map_err(|e| failure_class(&e))?;
        // The client stops at a page that names no next one, even when it says
        // that there is more.
        if pages.last().is_none_or(|last| last.is_truncated) {
            return Err(FailureClass::Unreachable);
        }
        let mut listed = Vec::new();
        for page in pages {
            listed.extend(page.contents.into_iter().map(|object| {
                Listed {
                    etag: object
                        .e_tag
                        .as_deref()
                        .map(normalize_etag)
                        .unwrap_or_default(),
                    key: object.key,
                    size: object.size,
                }
            }));
            let folders = page.common_prefixes.into_iter().flatten();
            listed.extend(folders.map(|folder| Listed {
                key: folder.prefix,
                etag: String::new(),
                size: 0,
            }));
        }
        Ok(listed)
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, FailureClass> {
        match self.get_object(key) {
            Ok(object) => Ok(Some(object.bytes().to_vec())),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(failure_class(&e)),
        }
    }

    fn range(&self, key: &str, start: u64, end: Option<u64>) -> Result<Vec<u8>, FailureClass> {
        self.get_object_range(key, start, end)
            .map(|part| part.bytes().to_vec())
            .map_err(|e| failure_class(&e))
    }
}

/// What the look-up found for a question's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The session that counts: the one asked for, or the newest one that
    /// carries it on.
    pub session: String,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It runs in this koto home, or nothing says where it runs.
    Record,
    /// Neither this host nor the store's place for it holds it, and the
    /// question isn't here either. The command's own checks refuse that.
    NotFound,
    Elsewhere {
        /// As in [`Place::Elsewhere`].
        machine: Option<String>,
        /// The machine the log says it was started on or last imported to.
        log_names: Option<String>,
        /// Whether one `koto next` here would settle it, if this is the home
        /// the last step was taken in and it got another id since: the step
        /// names this very machine, and the session can still be ticked.
        may_tick_here: bool,
    },
    Unread(Unread),
}

/// Why koto can't tell where the session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    /// The store wasn't reached, or didn't answer.
    Store(FailureClass),
    /// What was read leaves it open.
    Doubt {
        doubt: Doubt,
        course: Course,
        /// Whether there is a copy here and the store has everything it has,
        /// so taking over the store's copy loses nothing.
        nothing_missing: bool,
        /// Whether the store still holds the log and the list of context keys
        /// this host last synced.
        as_last_synced: bool,
    },
    /// The part of the log that was read holds no step.
    TooFarBack { course: Course },
    /// The log can't be read.
    Log,
    /// The store's log has changed, and the copy here has a step koto didn't
    /// find in it.
    BothChanged {
        /// The session whose log it is, as in [`Unread::TwoPlaces`].
        session: String,
        /// Whether a flush here can help and replaces nothing: the store's log
        /// is the same session's, and the log waits here to be sent and no
        /// context file does. A flush sends those too, and could replace a
        /// newer one in the store.
        may_flush: bool,
    },
    /// The store's log belongs to another session than the copy here, though
    /// the name is the same: the session was removed in another home, say, and
    /// its name used again there.
    AnotherSession {
        /// The name, as in [`Unread::TwoPlaces`].
        session: String,
    },
    /// The store held its log and no longer does, as after the session was
    /// removed in another home. The copy here says nothing of that.
    LogGone {
        /// The session whose log it is, as in [`Unread::TwoPlaces`].
        session: String,
    },
    /// Another session took its place, and koto didn't find that one.
    NotFollowed {
        how: Followed,
        /// The other session's name, when what names it can be one.
        name: Option<String>,
    },
    /// Two places in the store hold its log, and nothing on this host says
    /// which one is the session's.
    TwoPlaces {
        /// The session whose log it is: the one asked for, or a newer one
        /// that carries it on.
        session: String,
        /// The folder it runs in. From there its place is known.
        folder: PathBuf,
        /// Whether this machine has that folder.
        folder_is_here: bool,
    },
    /// The question is on this host, and its session's log is neither here
    /// nor in the store where this host would look for it.
    NoLog {
        /// The machine the question was raised on, by its record.
        raised_on: Option<String>,
    },
}

impl Unread {
    /// The refusal's `reason`.
    pub fn reason(&self) -> &'static str {
        match self {
            Unread::Store(class) => class.name(),
            Unread::Doubt {
                doubt: Doubt::CopiedHome,
                ..
            } => "copied_home",
            Unread::Doubt { .. }
            | Unread::TooFarBack { .. }
            | Unread::Log
            | Unread::BothChanged { .. }
            | Unread::AnotherSession { .. }
            | Unread::LogGone { .. }
            | Unread::NotFollowed { .. }
            | Unread::TwoPlaces { .. }
            | Unread::NoLog { .. } => "unreadable",
        }
    }
}

impl From<FailureClass> for Unread {
    fn from(class: FailureClass) -> Self {
        Unread::Store(class)
    }
}

/// How another session took one's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Followed {
    /// By `koto init --supersede`.
    Superseded,
    /// By `koto session replace`, under the same name or another.
    Replaced,
    /// By `koto session import`.
    Imported,
}

/// How a session goes on, which decides what a refusal suggests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Course {
    /// By `koto next`.
    Ticks,
    /// Not any more: it has ended.
    Ended,
    /// It is an agent session's own record, which no `koto next` runs.
    Anchor,
    /// Not known: the store's log may be another session's than the copy
    /// here, so a command that writes to the name could replace one of them.
    Unsure,
}

/// Look up where `session`, which raised `question`, runs, seen from this
/// koto home, in the shared store `config` names. No request is waited for
/// past `until`.
///
/// The look-up has a handle of the bucket for itself, since an end time once
/// set cuts every later request of the handle, the command's own writes
/// among them. `Err` is a store that isn't configured to be asked at all.
pub fn look_up(
    backend: &CloudBackend,
    config: &CloudConfig,
    session: &str,
    question: &str,
    until: Instant,
) -> anyhow::Result<Found> {
    let bucket = floor_bucket(config)?;
    bucket.end_requests_at(until);
    let reader = Reader {
        store: &bucket,
        bucket: &bucket.name(),
        here: &ThisHome::now(),
        sessions: backend.local_base_dir(),
        own_prefix: backend.own_prefix(),
        candidates: &|name| backend.local_home_candidates(name),
    };
    let mut found = reader.look(session);
    if found.outcome == Outcome::NotFound {
        let folder = session_folder(backend.local_base_dir(), session);
        if let Some(raised_on) = question_in(&folder, question) {
            found.outcome = Outcome::Unread(Unread::NoLog { raised_on });
        }
    }
    Ok(found)
}

/// The machine the question `id` was raised on, as far as its record tells,
/// when the session folder `folder` holds it.
fn question_in(folder: &Path, id: &str) -> Option<Option<String>> {
    let listing = store::list_local(&folder.join("ctx"));
    let question = listing
        .found
        .into_iter()
        .find(|found| found.area == store::Area::Decisions && found.name == id)?;
    let raised_on = question
        .bytes
        .and_then(Result::ok)
        .and_then(|bytes| serde_json::from_slice::<DecisionBody>(&bytes).ok())
        .and_then(|body| body.raised_in())
        .map(|raised_in| raised_in.machine)
        .filter(|name| crate::session::version::validate_machine_name(name).is_ok());
    Some(raised_on)
}

/// Look-ups from one koto home in one store.
pub struct Reader<'a, S: Store> {
    pub store: &'a S,
    /// The bucket's name.
    pub bucket: &'a str,
    pub here: &'a ThisHome,
    /// The folder of this host's copies.
    pub sessions: &'a Path,
    /// The workspace prefix of the directory the command runs in.
    pub own_prefix: &'a str,
    /// The prefixes this host's copy of a session may have its place under,
    /// told without a request; none when there is no copy.
    pub candidates: &'a dyn Fn(&str) -> Vec<String>,
}

/// One session at its place in the store.
struct Member {
    prefix: String,
    name: String,
    /// What the store lists for it.
    objects: Vec<Listed>,
    local: Option<Copy>,
    /// The summary in the store, once it was asked for.
    summary: OnceCell<Option<SessionSummary>>,
    /// The start of the store's log, once it was asked for.
    start: OnceCell<Vec<u8>>,
}

/// This host's copy of a session.
struct Copy {
    dir: PathBuf,
    log: Vec<u8>,
    stamp: Option<Stamp>,
}

/// The end of a log, or all of it.
struct Part {
    bytes: Vec<u8>,
    whole: bool,
    /// Whether it may be another session's log than the copy here: one of the
    /// two has no session id, and they share no step.
    may_be_another: bool,
}

impl Member {
    fn key(&self, object: &str) -> String {
        format!("{}/{}/{object}", self.prefix, session_part(&self.name))
    }

    fn listed(&self, object: &str) -> Option<&Listed> {
        let key = self.key(object);
        self.objects.iter().find(|listed| listed.key == key)
    }

    fn log(&self) -> Option<&Listed> {
        self.listed(&state_file_name(&self.name))
    }
}

impl Copy {
    /// The stamp, when it is for the log at `key`.
    fn stamp_for(&self, key: &str) -> Option<&Stamp> {
        self.stamp.as_ref().filter(|stamp| stamp.state_key == key)
    }

    /// Whether the store still holds the log this copy was last synced with
    /// and the copy only adds to it.
    fn extends(&self, stored: &Listed) -> bool {
        self.stamp_for(&stored.key).is_some_and(|stamp| {
            !stored.etag.is_empty()
                && stamp.state_etag.as_deref() == Some(stored.etag.as_str())
                && (stamp.matches(&self.log) || stamp.extended_by(&self.log))
        })
    }

    /// Whether the log of this copy waits to be sent and no context file, nor
    /// their manifest, does.
    fn only_log_is_unsent(&self) -> bool {
        let unsent = owed(&self.dir);
        let waits = |class| unsent.iter().any(|object| object.object == class);
        waits(OwedClass::StateLog)
            && !waits(OwedClass::Context)
            && !waits(OwedClass::ContextManifest)
    }

    /// Whether the last step of this copy is known to be in the store's log,
    /// whose end is `part`: this host synced it, or it is there to see.
    fn last_step_is_in(&self, key: &str, part: &Part) -> bool {
        let synced = self.stamp_for(key).is_some_and(|stamp| {
            stamp.matches(&self.log)
                || stamp.extended_by(&self.log)
                    // The byte before the added lines ends the last synced
                    // one, and takes the first line's part, which isn't read.
                    && matches!(
                        last_step(&self.log[(stamp.state_len as usize).saturating_sub(1)..]),
                        LastStep::NotInPart
                    )
        });
        synced
            || match last_step(&self.log) {
                LastStep::NotInPart => true,
                LastStep::Damaged => false,
                LastStep::Found(_) | LastStep::ReplacedUnnamed => self.last_step_shows_in(part),
            }
    }

    /// Whether the last step of this copy is one of the lines of `part`.
    fn last_step_shows_in(&self, part: &Part) -> bool {
        last_step_line(&self.log)
            .is_some_and(|step| part.bytes.split(|&b| b == b'\n').any(|line| line == step))
    }
}

impl<S: Store> Reader<'_, S> {
    /// Look up where `session` runs.
    pub fn look(&self, session: &str) -> Found {
        // A fence stands once it's written, so the copies here show the way to
        // the newest session among them without a request.
        let mut asked =
            newest_member(self.sessions, session).unwrap_or_else(|| session.to_string());
        let outcome = self.follow(&mut asked).unwrap_or_else(Outcome::Unread);
        if let Outcome::Unread(
            Unread::TwoPlaces { session, .. }
            | Unread::BothChanged { session, .. }
            | Unread::AnotherSession { session }
            | Unread::LogGone { session },
        ) = &outcome
        {
            asked.clone_from(session);
        }
        Found {
            session: asked,
            outcome,
        }
    }

    /// [`Reader::look`], with `session` moved on to each newer one.
    fn follow(&self, session: &mut String) -> Result<Outcome, Unread> {
        let Some((mut member, mut part)) = self.find(session, self.own_prefix)? else {
            return Ok(Outcome::NotFound);
        };
        let mut seen = HashSet::from([(member.prefix.clone(), member.name.clone())]);
        for _ in 0..MAX_CHAIN_HOPS {
            let next = match self.imported_to(&member)? {
                Some(target) => Some(target),
                None => self.carried_on_by(&member, &part)?,
            };
            let Some((next, next_part)) = next else {
                return self.decide(&member, &part);
            };
            if !seen.insert((next.prefix.clone(), next.name.clone())) {
                break;
            }
            *session = next.name.clone();
            (member, part) = (next, next_part);
        }
        // Sessions that lead back to each other, or more of them than are
        // followed: none that was read is the one that goes on.
        Err(Unread::Log)
    }

    /// The session `name` and the end of its log, wherever this host's copy
    /// says its place is, else under `prefix`. `None` when it is neither there
    /// nor here.
    fn find(&self, name: &str, prefix: &str) -> Result<Option<(Member, Part)>, Unread> {
        let mut prefixes = (self.candidates)(name);
        let has_copy = !prefixes.is_empty();
        if !has_copy {
            prefixes.push(prefix.to_string());
        }
        let mut members = Vec::new();
        for prefix in &prefixes {
            members.push(self.member(prefix, name)?);
        }
        let holding = members.iter().filter(|m| m.log().is_some()).count();
        if holding > 1 {
            return Err(Self::two_places(&members));
        }
        let at = members
            .iter()
            .position(|m| m.log().is_some())
            .or_else(|| members.iter().position(|m| self.held(m)))
            .unwrap_or(0);
        let member = members.swap_remove(at);
        if holding == 0 && !has_copy {
            return self.pointed_to(&member);
        }
        if holding == 0 && member.local.is_none() {
            return Ok(None);
        }
        let part = self.read_log(&member)?;
        Ok(Some((member, part)))
    }

    /// Why koto can't tell when more than one of `members`, a session's
    /// possible places, holds its log. Only a copy here whose header names a
    /// folder has more than one.
    fn two_places(members: &[Member]) -> Unread {
        let member_and_copy = members.iter().find_map(|m| Some((m, m.local.as_ref()?)));
        let Some((member, copy)) = member_and_copy else {
            return Unread::Log;
        };
        let Some(folder) = folder_in_header(&copy.log) else {
            return Unread::Log;
        };
        Unread::TwoPlaces {
            session: member.name.clone(),
            folder_is_here: folder.is_dir(),
            folder,
        }
    }

    /// The session's own place, when `member` is only a pointer to it.
    fn pointed_to(&self, member: &Member) -> Result<Option<(Member, Part)>, Unread> {
        if member.listed("koto/").is_none() {
            return Ok(None);
        }
        let Some(pointer) = self
            .store
            .get(&member.key(HOME_POINTER))?
            .and_then(|bytes| serde_json::from_slice::<HomePointer>(&bytes).ok())
            .filter(|pointer| is_workspace_prefix(&pointer.home) && !pointer.session_id.is_empty())
        else {
            return Ok(None);
        };
        self.at(&pointer.home, &member.name, &pointer.session_id)
    }

    /// The session `name` as the store lists it under `prefix`, with this
    /// host's copy when that is its place.
    fn member(&self, prefix: &str, name: &str) -> Result<Member, Unread> {
        let objects = self
            .store
            .list(&format!("{prefix}/{}/", session_part(name)))?;
        let local = if (self.candidates)(name).iter().any(|p| p == prefix) {
            let dir = session_folder(self.sessions, name);
            match std::fs::read(dir.join(state_file_name(name))) {
                Ok(log) => Some(Copy {
                    stamp: Stamp::load(&dir),
                    dir,
                    log,
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err(Unread::Log),
            }
        } else {
            None
        };
        Ok(Member {
            prefix: prefix.to_string(),
            name: name.to_string(),
            objects,
            local,
            summary: OnceCell::new(),
            start: OnceCell::new(),
        })
    }

    /// The session `name` under `prefix` and the end of its log, when it is
    /// there and has the id `session_id`.
    fn at(
        &self,
        prefix: &str,
        name: &str,
        session_id: &str,
    ) -> Result<Option<(Member, Part)>, Unread> {
        let member = self.member(prefix, name)?;
        if member.log().is_none() && member.local.is_none() {
            return Ok(None);
        }
        let part = self.read_log(&member)?;
        Ok(self
            .has_id(&member, &part, session_id)?
            .then_some((member, part)))
    }

    /// Whether the member's header has the id `session_id`.
    fn has_id(&self, member: &Member, part: &Part, session_id: &str) -> Result<bool, Unread> {
        let start = match &member.local {
            _ if part.whole => &part.bytes,
            Some(copy) => &copy.log,
            None => self.start(member)?,
        };
        let id = header_session_id(start);
        Ok(id.as_deref() == Some(session_id))
    }

    /// The end of the member's log: this host's copy when the store has no
    /// newer one, else what the store holds.
    fn read_log(&self, member: &Member) -> Result<Part, Unread> {
        let here = |copy: &Copy| Part {
            bytes: copy.log.clone(),
            whole: true,
            may_be_another: false,
        };
        let stored = match (member.log(), &member.local) {
            (None, Some(_)) if self.held(member) => {
                let session = member.name.clone();
                return Err(Unread::LogGone { session });
            }
            (None, Some(copy)) => return Ok(here(copy)),
            // Neither holds it, which every caller has looked at before.
            (None, None) => return Err(Unread::Log),
            (Some(stored), Some(copy)) if copy.extends(stored) => return Ok(here(copy)),
            (Some(stored), _) => stored,
        };
        let from = stored.size.saturating_sub(FIRST_READ);
        let mut part = Part {
            bytes: self.store.range(&stored.key, from, None)?,
            whole: from == 0,
            may_be_another: false,
        };
        if !part.whole && last_step(&part.bytes) == LastStep::NotInPart {
            let further = stored.size.saturating_sub(FURTHEST_READ);
            let mut bytes = self.store.range(&stored.key, further, Some(from - 1))?;
            bytes.append(&mut part.bytes);
            part = Part {
                bytes,
                whole: further == 0,
                may_be_another: false,
            };
        }
        let Some(copy) = &member.local else {
            return Ok(part);
        };
        let session = member.name.clone();
        let same = self.is_the_same_session(member, copy, &part)?;
        if same == Some(false) {
            return Err(Unread::AnotherSession { session });
        }
        if copy.last_step_is_in(&stored.key, &part) {
            part.may_be_another = same.is_none();
            return Ok(part);
        }
        Err(Unread::BothChanged {
            session,
            may_flush: same == Some(true) && copy.only_log_is_unsent(),
        })
    }

    /// Whether the store held the log of `member` once, by what this host
    /// noted when it synced its copy. A copy whose header names another bucket
    /// was synced there, if at all.
    fn held(&self, member: &Member) -> bool {
        let Some(copy) = &member.local else {
            return false;
        };
        let header = copy.log.split(|&b| b == b'\n').next().unwrap_or_default();
        let recorded = recorded_in_header_line(&String::from_utf8_lossy(header));
        let this = StoreRef::cloud(Some(self.bucket.to_string()));
        if recorded.is_some_and(|recorded| !allowed(&recorded, &this)) {
            return false;
        }
        let key = member.key(&state_file_name(&member.name));
        match &copy.stamp {
            Some(stamp) if stamp.state_key != key => false,
            Some(stamp) if stamp.state_etag.is_some() => true,
            // No stamp, which is written only if that works, or one that knows
            // of no log. The version record then tells that a push came
            // through. That can have been a context file's after the log's own
            // push failed; the log still waits here then, beside the version
            // record in the store.
            _ => {
                let synced = matches!(
                    SessionVersion::load(&copy.dir.join(VERSION_FILE)),
                    Ok(Some(record)) if record.last_sync_base > 0
                );
                let log_waits = || {
                    owed(&copy.dir)
                        .iter()
                        .any(|object| object.object == OwedClass::StateLog)
                };
                synced && (member.listed(VERSION_FILE).is_none() || !log_waits())
            }
        }
    }

    /// Whether the store's log, whose end is `part`, is the same session's as
    /// `copy`; `None` when one of them has no id. A step they share tells it,
    /// and only without one is the store's header asked for.
    fn is_the_same_session(
        &self,
        member: &Member,
        copy: &Copy,
        part: &Part,
    ) -> Result<Option<bool>, Unread> {
        if copy.last_step_shows_in(part) {
            return Ok(Some(true));
        }
        let Some(here) = header_session_id(&copy.log) else {
            return Ok(None);
        };
        let start = if part.whole {
            &part.bytes
        } else {
            self.start(member)?
        };
        Ok(header_session_id(start).map(|stored| stored == here))
    }

    /// Where `koto session import` took the session, when it did. The old copy
    /// is closed then, so an import that isn't found leaves the place open. The
    /// marker comes from the store, so it is checked before a key is built from
    /// it.
    fn imported_to(&self, member: &Member) -> Result<Option<(Member, Part)>, Unread> {
        let Some(marker) = self.small(member, MIGRATED_MARKER)? else {
            return Ok(None);
        };
        let target = |field| marker_target_str(&marker, field).filter(|v| !v.is_empty());
        let name = target("session").filter(|name| usable_name(name));
        let found = match (target("prefix"), &name, target("session_id")) {
            (Some(prefix), Some(name), Some(id)) if is_workspace_prefix(&prefix) => {
                self.at(&prefix, name, &id)?
            }
            _ => None,
        };
        let how = Followed::Imported;
        found.map(Some).ok_or(Unread::NotFollowed { how, name })
    }

    /// The session that took this one's place, by the fence in its log. The
    /// fence closes the log for good, so a session that isn't found leaves the
    /// place open: it may run elsewhere with its log not in the store yet, or
    /// `koto init` broke off before creating it.
    ///
    /// One that replaced this session took over its decisions, so its open
    /// questions too, under whichever name. `koto session replace` refuses a
    /// session with an open question only when this host has a copy of it.
    fn carried_on_by(
        &self,
        member: &Member,
        part: &Part,
    ) -> Result<Option<(Member, Part)>, Unread> {
        let fence = fence_in(&part.bytes).or_else(|| fence_in(&member.local.as_ref()?.log));
        let Some(fence) = fence else {
            return Ok(None);
        };
        let (how, found) = if fence.replaced {
            let place = fence.place.as_ref().filter(|place| {
                place.name == fence.by
                    && usable_name(&place.name)
                    && is_workspace_prefix(&place.prefix)
            });
            let found = match place {
                Some(place) => self.at(&place.prefix, &place.name, &fence.by_session_id)?,
                None => None,
            };
            (Followed::Replaced, found)
        } else if usable_name(&fence.by) {
            (Followed::Superseded, self.newer(member, &fence)?)
        } else {
            (Followed::Superseded, None)
        };
        let name = Some(fence.by).filter(|name| usable_name(name));
        found.map(Some).ok_or(Unread::NotFollowed { how, name })
    }

    /// The session `fence` names: where this host's copy says, or in the place
    /// `member` has. One started from another folder has another place, which
    /// the reference it keeps beside `member` names.
    fn newer(
        &self,
        member: &Member,
        fence: &SupersedeFence,
    ) -> Result<Option<(Member, Part)>, Unread> {
        if let Some((next, part)) = self.find(&fence.by, &member.prefix)? {
            if self.has_id(&next, &part, &fence.by_session_id)? {
                return Ok(Some((next, part)));
            }
        }
        // The listing shows one folder for each place that has a session
        // continuing `member`.
        let references = member.key(&format!("ctx/{CONTINUED_BY}"));
        for folder in self.store.list(&references)? {
            let prefix = folder
                .key
                .strip_prefix(&references)
                .and_then(|rest| rest.strip_suffix('/'))
                .filter(|prefix| is_workspace_prefix(prefix) && *prefix != member.prefix);
            let Some(prefix) = prefix else { continue };
            if let Some(found) = self.at(prefix, &fence.by, &fence.by_session_id)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn decide(&self, member: &Member, part: &Part) -> Result<Outcome, Unread> {
        let place = match last_step(&part.bytes) {
            LastStep::Damaged => return Err(Unread::Log),
            LastStep::NotInPart if !part.whole => {
                return Err(Unread::TooFarBack {
                    course: self.course(member, part),
                })
            }
            LastStep::Found(Some(home)) => by_home(&home, self.here),
            LastStep::ReplacedUnnamed => Place::Unknown(Doubt::Replaced),
            LastStep::Found(None) | LastStep::NotInPart => by_two_signs(
                &self.version_record(member)?,
                self.name_in_log(member, part)?.as_deref(),
                self.here,
            ),
        };
        match place {
            Place::Here | Place::Unsaid => Ok(Outcome::Record),
            Place::Elsewhere {
                machine,
                maybe_before_a_new_id,
            } => Ok(Outcome::Elsewhere {
                machine,
                log_names: self.name_already_read(member, part).flatten(),
                may_tick_here: maybe_before_a_new_id && self.course(member, part) == Course::Ticks,
            }),
            Place::Unknown(doubt) => Err(Unread::Doubt {
                course: self.course(member, part),
                nothing_missing: !part.may_be_another && nothing_missing(member),
                as_last_synced: doubt == Doubt::VersionRecord
                    && !part.may_be_another
                    && self.as_last_synced(member),
                doubt,
            }),
        }
    }

    /// The store's version record, or this host's for a session the store
    /// doesn't hold.
    fn version_record(&self, member: &Member) -> Result<VersionRecord, Unread> {
        if member.log().is_none() {
            let record = member
                .local
                .as_ref()
                .map(|copy| SessionVersion::load(&copy.dir.join(VERSION_FILE)));
            return Ok(match record {
                None | Some(Ok(None)) => VersionRecord::Absent,
                Some(Ok(Some(record))) => VersionRecord::By(record.machine_id),
                Some(Err(_)) => VersionRecord::Unreadable,
            });
        }
        if member.listed(VERSION_FILE).is_none() {
            return Ok(VersionRecord::Absent);
        }
        Ok(self
            .small(member, VERSION_FILE)?
            .and_then(|bytes| serde_json::from_slice::<SessionVersion>(&bytes).ok())
            .filter(|record| !record.machine_id.is_empty())
            .map_or(VersionRecord::Unreadable, |record| {
                VersionRecord::By(record.machine_id)
            }))
    }

    /// The machine name in the member's log, by the cheapest read that tells
    /// it: what was read already, the summary, then the log's start.
    fn name_in_log(&self, member: &Member, part: &Part) -> Result<Option<String>, Unread> {
        if let Some(name) = self.name_already_read(member, part) {
            return Ok(name);
        }
        if let Some(summary) = self.summary(member)? {
            return Ok(summary
                .machine
                .filter(|name| crate::session::version::validate_machine_name(name).is_ok()));
        }
        if part.whole {
            return Ok(None);
        }
        self.start(member)?;
        Ok(name_at_start(member).flatten())
    }

    /// The start of the store's log, asked for once.
    fn start<'m>(&self, member: &'m Member) -> Result<&'m Vec<u8>, Unread> {
        if let Some(start) = member.start.get() {
            return Ok(start);
        }
        let key = member.key(&state_file_name(&member.name));
        let start = self.store.range(&key, 0, Some(START_READ - 1))?;
        Ok(member.start.get_or_init(|| start))
    }

    fn name_already_read(&self, member: &Member, part: &Part) -> Option<Option<String>> {
        machine_named(&part.bytes)
            .or_else(|| machine_named(&member.local.as_ref()?.log))
            .or_else(|| name_at_start(member))
    }

    /// The member's summary in the store, asked for once.
    fn summary(&self, member: &Member) -> Result<Option<SessionSummary>, Unread> {
        if let Some(summary) = member.summary.get() {
            return Ok(summary.clone());
        }
        let summary = self
            .small(member, SUMMARY_FILE)?
            .and_then(|bytes| SessionSummary::parse(&bytes, &member.prefix, &member.name).ok());
        Ok(member.summary.get_or_init(|| summary).clone())
    }

    /// How the member goes on. Only a refusal's text needs it, so a store
    /// that can't tell leaves it at `koto next`.
    fn course(&self, member: &Member, part: &Part) -> Course {
        if part.may_be_another {
            return Course::Unsure;
        }
        if member.name.starts_with(ANCHOR_PREFIX) {
            return Course::Anchor;
        }
        // `koto next` refuses a session with a cancel anywhere in its log, also
        // after a rewind (koto#1372), so any cancel ends it here too. The
        // summary doesn't show one. A cancel that lies before the part that was
        // read isn't seen: a cancelled session still takes context keys, which
        // can push it that far back.
        if is_cancelled(&part.bytes) {
            return Course::Ended;
        }
        let ended = match &member.local {
            Some(copy) if part.whole && part.bytes == copy.log => {
                SessionSummary::build(&member.name, &member.prefix, &copy.log, &copy.dir, "")
                    .is_some_and(|summary| summary.is_terminal)
            }
            _ => self
                .summary(member)
                .ok()
                .flatten()
                .is_some_and(|summary| summary.is_terminal),
        };
        if ended {
            Course::Ended
        } else {
            Course::Ticks
        }
    }

    /// Whether the store holds the log and the context manifest this host
    /// last synced, by their ETags. A store that can't be asked doesn't.
    fn as_last_synced(&self, member: &Member) -> bool {
        let Some((stored, stamp)) = member.log().and_then(|stored| {
            let stamp = member.local.as_ref()?.stamp_for(&stored.key)?;
            Some((stored, stamp))
        }) else {
            return false;
        };
        if stored.etag.is_empty() || stamp.state_etag.as_deref() != Some(stored.etag.as_str()) {
            return false;
        }
        let key = member.key(MANIFEST);
        self.store.list(&key).is_ok_and(|listed| {
            let manifest = listed.into_iter().find(|object| object.key == key);
            manifest.map(|object| object.etag) == stamp.manifest_etag
        })
    }

    /// One of the member's small objects, `None` when the listing doesn't
    /// show it or shows one too large to be koto's.
    fn small(&self, member: &Member, object: &str) -> Result<Option<Vec<u8>>, Unread> {
        match member.listed(object) {
            Some(listed) if listed.size <= MAX_SMALL_OBJECT => Ok(self.store.get(&listed.key)?),
            _ => Ok(None),
        }
    }
}

/// Whether this host has a copy and it holds nothing the store lacks, by this
/// host's files alone: the log is the one last synced, no later write is
/// numbered, and nothing required is owed. With no copy here the name may be
/// another session's on this host, which koto doesn't look into.
fn nothing_missing(member: &Member) -> bool {
    let Some(copy) = &member.local else {
        return false;
    };
    let key = member.key(&state_file_name(&member.name));
    copy.stamp_for(&key)
        .is_some_and(|stamp| stamp.matches(&copy.log))
        && matches!(
            SessionVersion::load(&copy.dir.join(VERSION_FILE)),
            Ok(Some(record)) if record.version == record.last_sync_base
        )
        && !owed::any_required(&owed::owed(&copy.dir))
}

/// The machine name in the start of the member's log, if that was read.
fn name_at_start(member: &Member) -> Option<Option<String>> {
    machine_named(member.start.get()?)
}

fn fence_in(part: &[u8]) -> Option<SupersedeFence> {
    superseded_by_in_log(&String::from_utf8_lossy(part))
}

/// A name from a fence that a key and a path may be built from.
fn usable_name(name: &str) -> bool {
    validate_session_id(name).is_ok() && crate::discover::validate_workflow_name(name).is_ok()
}

fn header_of(log: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice(log.split(|&b| b == b'\n').next()?).ok()
}

fn header_session_id(log: &[u8]) -> Option<String> {
    Some(header_of(log)?.get("session_id")?.as_str()?.to_string())
}

/// The folder the session runs in, by the same fields its place in the store
/// is told from.
fn folder_in_header(log: &[u8]) -> Option<PathBuf> {
    let header = header_of(log)?;
    let field = |pointer: &str| header.pointer(pointer)?.as_str().map(PathBuf::from);
    field("/execution_dir").or_else(|| field("/origin/anchor"))
}

#[cfg(test)]
mod tests;
