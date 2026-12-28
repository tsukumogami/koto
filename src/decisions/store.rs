//! The decision store: the id allocator, the create-only writer and the
//! listing of a session's two areas with the integrity checks every reader
//! applies (DESIGN-decision-record.md, Decision 1 and Security
//! Considerations).
//!
//! A decision is written inside the session's `ctx/manifest.lock` critical
//! section: the allocator reads both areas (and, under the cloud backend,
//! the bucket's copy of them), takes the highest id plus one, and the body
//! is published under that id before the lock is released, so two writers
//! in one session get distinct ids in commit order. Locally the body goes
//! to a synced temporary file in the session directory, outside
//! `ctx/koto/`, and is published with a create-only rename that never
//! replaces; the directory is synced before success is reported. Under the
//! cloud backend the bucket object is put first, with `If-None-Match: *`,
//! so a refusal there leaves no local key behind.
//!
//! A gate-passing command appends its event inside the same critical
//! section, with the body embedded in it ([`write_with`]). A writer that
//! stops between the event and the key leaves the event behind; the
//! session's next write, or its next `koto next` ([`repair`]), publishes
//! the embedded body under its id (DESIGN-decision-record.md, Decision 3).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::body::{DecisionBody, Recipient, MAX_BODY_BYTES};
use super::question_line::Known;
use super::{
    codes, is_decision_id, DecisionError, AIMED_AREA, COPIES_AREA, DECISIONS_AREA,
    MAX_AREA_ENTRIES, PACKS_AREA, REPLACED_MARKER, REPLACED_PROBLEM,
};
use crate::session::Backend;

pub use koto_session_reader::decisions::entry::{is_target_id, key_path, Area, Found, Listing};

/// `lstat` `path`: `Ok(None)` when it doesn't exist, `Ok(Some(()))` for a
/// real directory, `Err` for a symlink, a file or anything else there.
fn real_dir(path: &Path) -> Result<Option<()>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} can't be read: {e}", path.display())),
        Ok(m) if m.file_type().is_symlink() => Err(format!("{} is a symlink", path.display())),
        Ok(m) if !m.is_dir() => Err(format!("{} isn't a directory", path.display())),
        Ok(_) => Ok(Some(())),
    }
}

/// Read a decision file without following a symlink, confirming a regular
/// file on the open descriptor and refusing more than [`MAX_BODY_BYTES`].
pub fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("can't be opened as a regular file: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("can't be read: {e}"))?;
    if !meta.is_file() {
        return Err("isn't a regular file".to_string());
    }
    if meta.len() > MAX_BODY_BYTES as u64 {
        return Err(format!("is larger than {MAX_BODY_BYTES} bytes"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("can't be read: {e}"))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!("is larger than {MAX_BODY_BYTES} bytes"));
    }
    Ok(bytes)
}

/// The entries of the directory at `dir`, skipping nothing; `Err` when it
/// can't be listed or holds more than [`MAX_AREA_ENTRIES`].
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for entry in
        std::fs::read_dir(dir).map_err(|e| format!("{} can't be listed: {e}", dir.display()))?
    {
        let entry = entry.map_err(|e| format!("{} can't be listed: {e}", dir.display()))?;
        out.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
        if out.len() > MAX_AREA_ENTRIES {
            return Err(format!(
                "{} holds more than {MAX_AREA_ENTRIES} entries",
                dir.display()
            ));
        }
    }
    out.sort();
    Ok(out)
}

/// List the decision areas under the local `ctx_dir`, reading every file,
/// with no lock and no write.
pub fn list_local(ctx_dir: &Path) -> Listing {
    let mut listing = Listing::default();
    if let Err(e) = real_dir(&ctx_dir.join("koto")) {
        listing.problem = Some(e);
        return listing;
    }
    let read_area = |area: Area, dir: &Path, listing: &mut Listing| -> Result<(), String> {
        for (name, path) in entries(dir)? {
            let bytes = match std::fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => Err("is a symlink".to_string()),
                Ok(m) if !m.is_file() => Err("isn't a regular file".to_string()),
                Ok(_) => read_file(&path),
                Err(e) => Err(format!("can't be read: {e}")),
            };
            listing.found.push(Found {
                area: area.clone(),
                name,
                bytes: Some(bytes),
            });
        }
        Ok(())
    };

    let decisions = key_path(ctx_dir, DECISIONS_AREA);
    match real_dir(&decisions) {
        Ok(Some(())) => {
            if let Err(e) = read_area(Area::Decisions, &decisions, &mut listing) {
                listing.problem = Some(e);
                return listing;
            }
        }
        Ok(None) => {}
        Err(e) => {
            listing.problem = Some(e);
            return listing;
        }
    }

    for (root, by_id) in [
        (AIMED_AREA, Area::Aimed as fn(String) -> Area),
        (COPIES_AREA, Area::Copies as fn(String) -> Area),
    ] {
        let area_dir = key_path(ctx_dir, root);
        match real_dir(&area_dir) {
            Ok(Some(())) => match entries(&area_dir) {
                Ok(dirs) => {
                    for (id, path) in dirs {
                        if let Err(e) = real_dir(&path)
                            .and_then(|d| d.ok_or_else(|| format!("{} vanished", path.display())))
                        {
                            listing.problem = Some(e);
                            return listing;
                        }
                        if !is_target_id(&id) {
                            listing.problem =
                                Some(format!("{root} directory '{id}' isn't a session id"));
                            return listing;
                        }
                        if let Err(e) = read_area(by_id(id), &path, &mut listing) {
                            listing.problem = Some(e);
                            return listing;
                        }
                    }
                }
                Err(e) => {
                    listing.problem = Some(e);
                    return listing;
                }
            },
            Ok(None) => {}
            Err(e) => {
                listing.problem = Some(e);
                return listing;
            }
        }
    }

    let packs = key_path(ctx_dir, PACKS_AREA);
    match real_dir(&packs) {
        Ok(None) => {}
        Ok(Some(())) => match entries(&packs) {
            // The replace marker alone says the session was replaced; any
            // other entry is the reserved area holding something.
            Ok(e) if e.len() == 1 && e[0].0 == "replaced" => {
                listing.problem = Some(REPLACED_PROBLEM.to_string());
            }
            Ok(e) if e.is_empty() => {}
            _ => listing.problem = Some(format!("{PACKS_AREA}/ is reserved and holds entries")),
        },
        Err(e) => listing.problem = Some(e),
    }
    listing
}

/// A decision object as the bucket holds it: its context key, and its bytes
/// or why they couldn't be read.
pub type RemoteObject = (String, Result<Vec<u8>, String>);

/// Merge the bucket's copy of a session's areas into the local listing:
/// an object the local copy lacks is added; one whose bytes differ from the
/// local file marks that entry unreadable.
pub fn merge_remote(listing: &mut Listing, remote: Vec<RemoteObject>) {
    let mut index: BTreeMap<(Area, String), usize> = BTreeMap::new();
    for (i, f) in listing.found.iter().enumerate() {
        index.insert((f.area.clone(), f.name.clone()), i);
    }
    for (key, bytes) in remote {
        // The replace marker says where the decisions went, as it does in
        // the local copy: it isn't damage.
        if key == REPLACED_MARKER {
            listing
                .problem
                .get_or_insert_with(|| REPLACED_PROBLEM.to_string());
            continue;
        }
        let Some((area, name)) = Area::of_key(&key) else {
            listing.problem = Some(format!(
                "the bucket holds '{key}', which isn't a decision key"
            ));
            continue;
        };
        match index.get(&(area.clone(), name.clone())) {
            Some(&i) => {
                let local = &mut listing.found[i];
                let same = matches!((&local.bytes, &bytes), (Some(Ok(a)), Ok(b)) if a == b);
                if !same && matches!(local.bytes, Some(Ok(_))) {
                    local.bytes =
                        Some(Err("the bucket's copy differs from this host's".to_string()));
                }
            }
            None => listing.found.push(Found {
                area,
                name,
                bytes: Some(bytes),
            }),
        }
    }
}

/// The listing of `session`'s areas: the local copy, and under the cloud
/// backend the bucket's objects too. Writes nothing anywhere.
pub fn list(backend: &Backend, session: &str) -> Listing {
    list_with(backend, session, true)
}

/// [`list`], reaching the bucket only when `remote` is set. A scan that
/// reads every session on the host passes `false` for all but one pass, so
/// a command makes at most one bucket listing per session.
pub fn list_with(backend: &Backend, session: &str, remote: bool) -> Listing {
    let local_dir = match backend {
        Backend::Local(l) => l.ctx_path(session),
        Backend::Cloud(c) => c.local().ctx_path(session),
    };
    let mut listing = list_local(&local_dir);
    if let (true, Backend::Cloud(cloud)) = (remote, backend) {
        match cloud.decision_objects(session) {
            Ok(objects) => merge_remote(&mut listing, objects),
            Err(e) => {
                if listing.problem.is_none() {
                    listing.problem =
                        Some(format!("the bucket's decisions can't be listed: {e:#}"));
                }
            }
        }
    }
    listing
}

/// A bucket listing already made, kept so a read lists each part of a
/// session once: the objects, or the message of the listing's failure.
pub type Chunk = Result<Vec<RemoteObject>, String>;

/// `session`'s local listing with the bucket `chunks` merged in, as
/// [`list_with`] merges its one listing.
pub fn list_merged(backend: &Backend, session: &str, chunks: &[&Chunk]) -> Listing {
    let local_dir = match backend {
        Backend::Local(l) => l.ctx_path(session),
        Backend::Cloud(c) => c.local().ctx_path(session),
    };
    let mut listing = list_local(&local_dir);
    for chunk in chunks {
        match chunk {
            Ok(objects) => merge_remote(&mut listing, objects.clone()),
            Err(e) => {
                if listing.problem.is_none() {
                    listing.problem = Some(format!("the bucket's decisions can't be listed: {e}"));
                }
            }
        }
    }
    listing
}

/// Record a decision in `session`: allocate the next id under the
/// session's manifest lock, build the body for it with `build`, and publish
/// it create-only. Returns the body as stored.
pub fn write(
    backend: &Backend,
    session: &str,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
) -> Result<DecisionBody, DecisionError> {
    write_area(backend, session, &Area::Decisions, build, None, None, None)
}

/// [`write`] into `area`: `koto/decisions/`, or a reversal's
/// `koto/aimed/<target>/`.
pub fn write_in(
    backend: &Backend,
    session: &str,
    area: &Area,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
) -> Result<DecisionBody, DecisionError> {
    write_area(backend, session, area, build, None, None, None)
}

/// [`write_in`] for a pass-up, which doesn't record whom the question waited
/// on before it: `left`, for the home wake file's line.
pub fn write_pass(
    backend: &Backend,
    session: &str,
    area: &Area,
    left: &Recipient,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
) -> Result<DecisionBody, DecisionError> {
    let known = Some(Known::Left(left));
    write_area(backend, session, area, build, None, None, known)
}

/// [`write_in`] for a reversal of `original`, which the caller read before
/// this takes the session's lock: the home wake file's line is about the
/// question `original` is or changed, and the record doesn't say which.
pub fn write_reversal(
    backend: &Backend,
    session: &str,
    area: &Area,
    original: &DecisionBody,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
) -> Result<DecisionBody, DecisionError> {
    let known = Some(Known::Original(original));
    write_area(backend, session, area, build, None, None, known)
}

/// [`write_in`], with `commit` run once the body is built and size-checked,
/// before it is published.
pub fn write_in_with(
    backend: &Backend,
    session: &str,
    area: &Area,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
    commit: Commit<'_>,
) -> Result<DecisionBody, DecisionError> {
    write_area(backend, session, area, build, Some(commit), None, None)
}

/// A step [`write_with`] runs inside the critical section once the body is
/// built and size-checked, before the body is published: a gate-passing
/// command appends its event here with the body embedded in it, so the
/// event and the key are written in one critical section (DESIGN-decision-
/// record.md, Decision 3). An error leaves nothing published.
pub type Commit<'a> = &'a mut dyn FnMut(&DecisionBody) -> Result<(), DecisionError>;

/// The environment variable a debug build reads for its fault point.
const FAULT_ENV: &str = "KOTO_TEST_DECISION_FAULT";

/// In a debug build with `KOTO_TEST_DECISION_FAULT=<point>`, stop at
/// `point` as a killed process would: no destructor runs and nothing is
/// cleaned up. A release build never stops.
fn crash_at(point: &str) {
    if cfg!(debug_assertions) && std::env::var(FAULT_ENV).as_deref() == Ok(point) {
        eprintln!("{FAULT_ENV}: stopping at {point}");
        crate::exit::crash(86);
    }
}

/// [`write`], with `commit` run after the body is built and size-checked
/// and before it is published. Before allocating, the critical section
/// repairs the session ([`repair`]), so the next id is allocated past any
/// decision an earlier writer committed in its event but never published.
pub fn write_with(
    backend: &Backend,
    session: &str,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
    commit: Option<Commit<'_>>,
) -> Result<DecisionBody, DecisionError> {
    write_area(
        backend,
        session,
        &Area::Decisions,
        build,
        commit,
        None,
        None,
    )
}

/// [`write`], with `content`, the question content written with the record
/// (an escalation's `koto/packets/<id>`), carried in the record's copy.
pub fn write_carrying(
    backend: &Backend,
    session: &str,
    content: Option<&[u8]>,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
) -> Result<DecisionBody, DecisionError> {
    write_area(
        backend,
        session,
        &Area::Decisions,
        build,
        None,
        content,
        None,
    )
}

/// The one writer behind [`write`], [`write_in`], [`write_pass`],
/// [`write_reversal`] and [`write_with`].
///
/// When some live session is responsible for `session`, every record also
/// gets a copy in that session's `ctx/koto/children/`
/// (DESIGN-teardown-handoff.md, Decision 1), in this order: the copy is
/// built and checked against its caps before anything is written, spooled
/// and synced, then the commit step (the event append) runs, then the
/// record is published, and once the lock is released the copy is put and
/// its spool removed. The put runs outside the lock because it writes into
/// another session's tree, possibly over the network, and holding this
/// session's lock across that would stall every writer here on the
/// parent's store; the spool is what makes the put safe to defer. A crash
/// at any point after the spool leaves the copy
/// owed, and the next write retries it, under the lock and after repair. A
/// record that needs a copy while an earlier one is still owed is refused.
fn write_area(
    backend: &Backend,
    session: &str,
    area: &Area,
    build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
    mut commit: Option<Commit<'_>>,
    content: Option<&[u8]>,
    known: Option<Known<'_>>,
) -> Result<DecisionBody, DecisionError> {
    if let Area::Aimed(target) = area {
        if !is_target_id(target) {
            return Err(DecisionError::invalid(
                "target",
                "the target session id can't name an aimed area",
            ));
        }
    }
    let (body, prepared) = under_session_lock(backend, session, || {
        let mut locked = match Locked::open(backend, session)? {
            Ok(l) => l,
            Err(e) => return Ok(Err(e)),
        };
        locked.write_one(area, build, commit.as_mut(), content, known)
    })?;
    send_prepared(backend, session, &body, prepared);
    Ok(body)
}

/// An extra create-only key written beside a [`Step`]'s record: its key,
/// named from the record's id, and its bytes.
pub type Extra<'a> = (Box<dyn Fn(&str) -> String + 'a>, Vec<u8>);

/// One step of [`write_sequence`]: a record built for its id, given the
/// records the earlier steps wrote, with the question content it carries
/// and the extra create-only keys written beside it, each named from the
/// record's id.
pub struct Step<'a> {
    pub area: Area,
    #[allow(clippy::type_complexity)]
    pub build: Box<dyn FnOnce(&str, &[DecisionBody]) -> Result<DecisionBody, DecisionError> + 'a>,
    pub content: Option<&'a [u8]>,
    /// `(key for the record's id, bytes)`, published create-only after
    /// the record, under the same lock.
    pub extras: Vec<Extra<'a>>,
}

/// Write `steps` in `session` under one hold of its manifest lock, with
/// consecutive ids, each as [`write_in`] writes a record (its copy
/// included). `before` runs first under the lock, after repair: it returns
/// `Some` to write nothing and hand that value back (the same act already
/// done, read under the lock so a concurrent run can't slip past it).
pub fn write_sequence<T>(
    backend: &Backend,
    session: &str,
    before: impl FnOnce() -> Result<Option<T>, DecisionError>,
    steps: Vec<Step<'_>>,
) -> Result<Result<Vec<DecisionBody>, T>, DecisionError> {
    let written = under_session_lock(backend, session, || {
        let mut locked = match Locked::open(backend, session)? {
            Ok(l) => l,
            Err(e) => return Ok(Err(e)),
        };
        match before() {
            Ok(Some(earlier)) => return Ok(Ok(Err(earlier))),
            Ok(None) => {}
            Err(e) => return Ok(Err(e)),
        }
        let mut bodies: Vec<DecisionBody> = Vec::new();
        let mut prepared_all = Vec::new();
        for step in steps {
            let prior = bodies.clone();
            let build = step.build;
            let (body, prepared) = match locked.write_one(
                &step.area,
                move |id| build(id, &prior),
                None,
                step.content,
                None,
            )? {
                Ok(w) => w,
                Err(e) => return Ok(Err(e)),
            };
            for (key_of, bytes) in &step.extras {
                if let Err(e) = publish_both(backend, session, &key_of(&body.id), bytes)? {
                    return Ok(Err(e));
                }
            }
            bodies.push(body.clone());
            prepared_all.push((body, prepared));
            // A writer killed between two steps leaves the earlier ones
            // published and the later ones not; the next run repairs it.
            crash_at("sequence-after-step");
        }
        Ok(Ok(Ok((bodies, prepared_all))))
    })?;
    match written {
        Err(earlier) => Ok(Err(earlier)),
        Ok((bodies, prepared_all)) => {
            for (body, prepared) in prepared_all {
                send_prepared(backend, session, &body, prepared);
            }
            Ok(Ok(bodies))
        }
    }
}

/// A session's write state under its manifest lock: where its copies go
/// and the next id.
struct Locked<'b> {
    backend: &'b Backend,
    session: &'b str,
    receiving: Option<super::children::Receiving>,
    next: u64,
}

impl<'b> Locked<'b> {
    /// Repair the session, retry owed copies and read the next id.
    fn open(backend: &'b Backend, session: &'b str) -> anyhow::Result<Result<Self, DecisionError>> {
        use super::children;
        repair_locked(backend, session)?;
        let owed = match children::session_id_of(backend, session) {
            Ok(sid) => children::retry_spooled(backend, session, &sid),
            Err(_) => Vec::new(),
        };
        let receiving = match children::receiving_session(backend, session) {
            Ok(r) => r,
            Err(e) => {
                return Ok(Err(DecisionError::new(
                    children::codes::COPY_UNRESOLVED,
                    format!(
                        "nothing was written in '{session}': the session responsible for it \
                         can't be read, so its decision copy can't be placed: {e}"
                    ),
                )))
            }
        };
        if receiving.is_some() && !owed.is_empty() {
            return Ok(Err(children::owed_error(session, &owed)));
        }
        let listing = list(backend, session);
        if let Some(problem) = &listing.problem {
            return Ok(Err(DecisionError::new(
                    codes::INVALID_DECISION,
                    format!("'{session}' holds decision files koto can't read, so it records no more: {problem}"),
                )));
        }
        let ids = listing.ids();
        if ids.len() >= MAX_AREA_ENTRIES {
            return Ok(Err(DecisionError::new(
                codes::INVALID_DECISION,
                format!("'{session}' holds {MAX_AREA_ENTRIES} decisions, the most one session may"),
            )));
        }
        let next = ids
            .iter()
            .filter_map(|id| id.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        Ok(Ok(Locked {
            backend,
            session,
            receiving,
            next,
        }))
    }

    /// Build, check, spool, commit and publish one record at the next id.
    #[allow(clippy::type_complexity)]
    fn write_one(
        &mut self,
        area: &Area,
        build: impl FnOnce(&str) -> Result<DecisionBody, DecisionError>,
        commit: Option<&mut Commit<'_>>,
        content: Option<&[u8]>,
        known: Option<Known<'_>>,
    ) -> anyhow::Result<Result<(DecisionBody, Option<super::children::Prepared>), DecisionError>>
    {
        use super::children;
        let (backend, session) = (self.backend, self.session);
        let id = super::format_id(self.next);
        let body = match build(&id) {
            Ok(b) => b,
            Err(e) => return Ok(Err(e)),
        };
        let bytes = body.to_bytes()?;
        if bytes.len() > MAX_BODY_BYTES {
            return Ok(Err(DecisionError::invalid(
                "body",
                format!("the decision body is larger than {MAX_BODY_BYTES} bytes"),
            )));
        }
        let prepared = match &self.receiving {
            Some(r) => match children::prepare(backend, session, area, &body, &bytes, content, r) {
                Ok(p) => Some(p),
                Err(e) => return Ok(Err(e)),
            },
            None => None,
        };
        if let Some(p) = &prepared {
            if let Err(e) = children::spool_prepared(backend, session, p) {
                return Ok(Err(e));
            }
            crash_at("after-spool");
        }
        if let Some(commit) = commit {
            if let Err(e) = commit(&body) {
                return Ok(Err(e));
            }
            crash_at("after-event");
        }
        let key = area.key(&id);
        let published = publish_knowing(backend, session, &key, &bytes, known)?;
        if published.is_ok() {
            self.next += 1;
        }
        Ok(published.map(|()| (body, prepared)))
    }
}

/// Put a record's copy once the lock is released.
fn send_prepared(
    backend: &Backend,
    session: &str,
    body: &DecisionBody,
    prepared: Option<super::children::Prepared>,
) {
    if let Some(p) = prepared {
        crash_at("after-publish");
        match super::children::send_after_lock(backend, session, &p) {
            Ok(super::children::Sent::Delivered(_)) => {}
            Ok(super::children::Sent::Refused(why)) => {
                super::children::warn_refused(session, p.target.key(), &why);
            }
            Err(e) => eprintln!(
                "warning: decision {} is recorded, but its copy at {} isn't put yet ({e}); \
                 the next decision command in '{session}' retries it",
                body.id,
                p.target.key()
            ),
        }
    }
}

/// Run `f` under `session`'s manifest lock, the lock every decision and
/// context write in the session takes, waiting for it as a decision writer
/// may (koto#938): a line on stderr naming the lock and its holder after
/// [`LOCK_NOTE_AFTER`], and [`codes::STORE_LOCK_HELD`], with `f` never run,
/// once [`LOCK_WAIT`] has passed. Every decision write goes through here.
pub(super) fn under_session_lock<T>(
    backend: &Backend,
    session: &str,
    f: impl FnOnce() -> anyhow::Result<Result<T, DecisionError>>,
) -> Result<T, DecisionError> {
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    let locked = local
        .with_manifest_lock_reporting(session, LOCK_NOTE_AFTER, lock_wait(), || {
            crash_at("locked");
            f()
        })
        .map_err(|e| DecisionError::new("decision_write_failed", format!("{e:#}")))?;
    match locked {
        Ok(written) => written,
        Err(held) => Err(DecisionError {
            lock_held: Some(held.to_string()),
            details: Vec::new(),
            ..DecisionError::new(
                codes::STORE_LOCK_HELD,
                format!(
                    "nothing was written in '{session}': {held}. Every decision and context \
                     write in a session takes this lock; run the command again once that one \
                     ends"
                ),
            )
        }),
    }
}

/// How long a decision writer waits on its session's manifest lock before it
/// says on stderr who holds it.
const LOCK_NOTE_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a decision writer waits on its session's manifest lock before it
/// refuses with [`codes::STORE_LOCK_HELD`] (koto#938): inside the ten
/// seconds a caller such as `shirabe question attempt` gives a write, so
/// the caller gets the refusal and its reason instead of stopping a write
/// that says nothing.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// The environment variable a debug build reads for a shorter [`LOCK_WAIT`],
/// in milliseconds, so a test of the refusal doesn't wait six seconds.
const LOCK_WAIT_ENV: &str = "KOTO_TEST_DECISION_LOCK_WAIT_MS";

fn lock_wait() -> std::time::Duration {
    if cfg!(debug_assertions) {
        if let Some(ms) = std::env::var(LOCK_WAIT_ENV)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            return std::time::Duration::from_millis(ms);
        }
    }
    LOCK_WAIT
}

/// Publish `bytes` at `key`: under the cloud backend the bucket object
/// first, with `If-None-Match: *`, so a refusal there leaves no local key,
/// then the local file, and then the home wake file's line when the key
/// changes a question ([`super::question_line`]).
pub(crate) fn publish_both(
    backend: &Backend,
    session: &str,
    key: &str,
    bytes: &[u8],
) -> anyhow::Result<Result<(), DecisionError>> {
    publish_knowing(backend, session, key, bytes, None)
}

/// [`publish_both`], with what the writer has `known` for the line.
fn publish_knowing(
    backend: &Backend,
    session: &str,
    key: &str,
    bytes: &[u8],
    known: Option<Known<'_>>,
) -> anyhow::Result<Result<(), DecisionError>> {
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    if let Backend::Cloud(cloud) = backend {
        if let Err(e) = cloud.put_decision_object(session, key, bytes) {
            return Ok(Err(e));
        }
    }
    match publish(
        &crate::session::SessionBackend::session_dir(local, session),
        &local.ctx_path(session),
        key,
        bytes,
    ) {
        Ok(()) => {
            super::question_line::stored(backend, session, key, bytes, known);
            Ok(Ok(()))
        }
        Err(PublishError::Exists) => Ok(Err(DecisionError::new(
            codes::DECISION_EXISTS,
            format!("decision key '{key}' already exists in '{session}'"),
        ))),
        Err(PublishError::Io(e)) => Err(e),
    }
}

/// The decisions embedded in `events`: the `decision` a gate-passing
/// command's event carries.
pub fn embedded(events: &[crate::engine::types::Event]) -> Vec<&serde_json::Value> {
    use crate::engine::types::EventPayload;
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::GateOverrideRecorded { decision, .. }
            | EventPayload::DirectedTransition { decision, .. } => decision.as_ref(),
            EventPayload::DeciderCheckAnswered(a) => a.decision.as_ref(),
            _ => None,
        })
        .collect()
}

/// Whether a decision embedded in `events` has no key on this host: the
/// cheap check a tick runs before it takes the lock to [`repair`].
pub fn needs_repair(
    backend: &Backend,
    session: &str,
    events: &[crate::engine::types::Event],
) -> bool {
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    let ctx = local.ctx_path(session);
    embedded(events).into_iter().any(|d| {
        d["id"]
            .as_str()
            .filter(|id| is_decision_id(id))
            .is_some_and(|id| {
                std::fs::symlink_metadata(key_path(&ctx, &Area::Decisions.key(id))).is_err()
            })
    })
}

/// Publish every decision embedded in `session`'s events whose key is
/// missing (its writer stopped between the event and the key), under the
/// session's manifest lock. A body that fails the checks a fresh record
/// gets ([`super::body::validate_stored`]) is skipped with a warning.
pub fn repair(backend: &Backend, session: &str) -> Result<(), DecisionError> {
    under_session_lock(backend, session, || {
        repair_locked(backend, session)?;
        Ok(Ok(()))
    })
}

/// Run `f` under `session`'s manifest lock once [`repair`]'s work has run,
/// as a decision write opens. `koto session ensure` retries and backfills
/// copies through here: without the repair, a record whose writer stopped
/// between its event and its key would read as never committed, and its
/// spooled copy would be discarded rather than put.
pub(crate) fn under_lock_repaired<T>(
    backend: &Backend,
    session: &str,
    f: impl FnOnce() -> T,
) -> Result<T, DecisionError> {
    under_session_lock(backend, session, || {
        repair_locked(backend, session)?;
        Ok(Ok(f()))
    })
}

/// [`repair`]'s work, run with the manifest lock already held.
fn repair_locked(backend: &Backend, session: &str) -> anyhow::Result<()> {
    use crate::session::SessionBackend;
    // Records an earlier command left without their key.
    let _older = crate::session::store_context::push_older_writes();
    let Ok((header, events)) = backend.read_events(session) else {
        // A log that can't be read is the command's to report.
        return Ok(());
    };
    let embedded = embedded(&events);
    if embedded.is_empty() {
        return Ok(());
    }
    let listing = list(backend, session);
    if listing.problem.is_some() {
        // The write that follows refuses on the same listing.
        return Ok(());
    }
    let mut ids: std::collections::BTreeSet<String> = listing.ids().into_iter().collect();
    for value in embedded {
        let body: DecisionBody = match serde_json::from_value(value.clone()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "warning: a decision embedded in the log of '{session}' doesn't parse, \
                     so it isn't repaired: {e}"
                );
                continue;
            }
        };
        if ids.contains(&body.id) {
            continue;
        }
        if let Err(e) = super::body::validate_stored(&body, session, &header.session_id) {
            eprintln!(
                "warning: decision {} embedded in the log of '{session}' fails its checks, \
                 so it isn't repaired: {}",
                body.id, e.message
            );
            continue;
        }
        let bytes = body.to_bytes()?;
        let key = Area::Decisions.key(&body.id);
        if let Err(e) = publish_both(backend, session, &key, &bytes)? {
            eprintln!(
                "warning: decision {} of '{session}' isn't repaired: {}",
                body.id, e.message
            );
            continue;
        }
        ids.insert(body.id);
    }
    Ok(())
}

enum PublishError {
    Exists,
    Io(anyhow::Error),
}

/// [`publish`] for another write-once key koto keeps beside the decision
/// areas, the supersede marker ([`super::marker`]): `Ok(true)` when this
/// call published `bytes` at `key`, `Ok(false)` when something already sat
/// there, which is left as it is.
pub(crate) fn publish_create_only(
    session_dir: &Path,
    ctx_dir: &Path,
    key: &str,
    bytes: &[u8],
) -> anyhow::Result<bool> {
    match publish(session_dir, ctx_dir, key, bytes) {
        Ok(()) => Ok(true),
        Err(PublishError::Exists) => Ok(false),
        Err(PublishError::Io(e)) => Err(e),
    }
}

/// Write `bytes` to a synced temporary file in `session_dir` (outside
/// `ctx/koto/`) and publish it at `key` under `ctx_dir` with a create-only
/// rename, then sync the area directory.
fn publish(
    session_dir: &Path,
    ctx_dir: &Path,
    key: &str,
    bytes: &[u8],
) -> Result<(), PublishError> {
    let io = |e: std::io::Error, what: &str| PublishError::Io(anyhow::anyhow!("{what}: {e}"));
    let dst = key_path(ctx_dir, key);
    let parent = dst
        .parent()
        .expect("a decision key has a parent")
        .to_path_buf();
    // Refuse an area root or any directory above it that is a symlink, so
    // the write can't be steered outside the session.
    let mut dir = ctx_dir.to_path_buf();
    for component in key.split('/').take(key.split('/').count() - 1) {
        dir = dir.join(component);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(PublishError::Io(anyhow::anyhow!(
                    "{} isn't a real directory",
                    dir.display()
                )))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&dir)
                    .or_else(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            Ok(())
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|e| io(e, "creating the decision area"))?;
            }
            Err(e) => return Err(io(e, "reading the decision area")),
        }
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-decision-")
        .suffix(".tmp")
        .tempfile_in(session_dir)
        .map_err(|e| io(e, "creating a temporary decision file"))?;
    tmp.write_all(bytes)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| io(e, "writing the temporary decision file"))?;
    let (_, tmp_path) = tmp
        .keep()
        .map_err(|e| io(e.error, "keeping the temporary decision file"))?;
    match crate::engine::atomic_fs::atomic_create_rename_strict(&tmp_path, &dst) {
        Ok(()) => {}
        Err(crate::engine::atomic_fs::AtomicCreateError::Collision) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(PublishError::Exists);
        }
        Err(crate::engine::atomic_fs::AtomicCreateError::Io(e)) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(io(e, "publishing the decision"));
        }
    }
    if let Ok(d) = std::fs::File::open(&parent) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_keys_round_trip() {
        assert_eq!(
            Area::of_key("koto/decisions/000000000001"),
            Some((Area::Decisions, "000000000001".to_string()))
        );
        assert_eq!(
            Area::of_key("koto/aimed/abc/000000000002"),
            Some((Area::Aimed("abc".to_string()), "000000000002".to_string()))
        );
        assert_eq!(Area::of_key("koto/decisions/a/b"), None);
        assert_eq!(Area::of_key("koto/links/x"), None);
    }

    #[test]
    fn a_header_session_id_names_an_aimed_area_and_a_climb_does_not() {
        assert!(is_target_id("1a304ea0-f1ad-4779-acef-105b4dface95"));
        assert!(is_target_id("target-session"));
        assert!(!is_target_id(""));
        assert!(!is_target_id(".."));
        assert!(!is_target_id("../x"));
        assert!(!is_target_id("a/b"));
        assert!(!is_target_id(&"a".repeat(129)));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_area_root_makes_the_listing_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let ctx = dir.path().join("ctx");
        std::fs::create_dir_all(ctx.join("koto")).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, ctx.join("koto/decisions")).unwrap();
        assert!(list_local(&ctx).problem.is_some());
    }

    #[test]
    fn publish_never_replaces() {
        let dir = tempfile::TempDir::new().unwrap();
        let ctx = dir.path().join("ctx");
        std::fs::create_dir_all(&ctx).unwrap();
        let key = "koto/decisions/000000000001";
        assert!(publish(dir.path(), &ctx, key, b"one").is_ok());
        assert!(matches!(
            publish(dir.path(), &ctx, key, b"two"),
            Err(PublishError::Exists)
        ));
        assert_eq!(std::fs::read(ctx.join(key)).unwrap(), b"one");
        // No temporary file is left behind in the session directory.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".koto-decision-")
            })
            .collect();
        assert!(leftovers.is_empty());
    }
}
