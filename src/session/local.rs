use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context;
use koto_session_reader::source::{CTX_DIR, MANIFEST_FILE, MANIFEST_LOCK_FILE};

use crate::cache::sha256_hex;
use crate::engine::atomic_fs::{self, FileMode, Flush, StagedFile};
use crate::engine::home_wake::HomeWake;
use crate::engine::persistence;
use crate::engine::types::{now_iso8601, Event, EventPayload, StateFileHeader};
use crate::session::context::{ContextStore, KeyMeta, Manifest};
use crate::session::validate::{
    check_session_name, session_folder, shown_name, validate_context_key, validate_session_id,
};
use crate::session::{
    state_file_name, CheckedListing, SessionBackend, SessionError, SessionInfo, SessionLock,
};

/// Filename prefix for `init_state_file` tempfiles.
///
/// The full tempfile name is `<prefix><random><suffix>`, for example
/// `.koto-init-aBcDeF.tmp`. Sweep tooling that garbage-collects crashed
/// initialisations relies on this exact prefix+suffix pair.
pub(crate) const INIT_TMP_PREFIX: &str = ".koto-init-";

/// Filename suffix for `init_state_file` tempfiles. Paired with
/// [`INIT_TMP_PREFIX`].
pub(crate) const INIT_TMP_SUFFIX: &str = ".tmp";

/// Where a context write puts a key's new content before it replaces the
/// old, in the session's directory. One name is enough: every write of it
/// holds the manifest lock. One a stopped write left is replaced by the next.
const CONTENT_TMP_FILE: &str = ".koto-context.tmp";

/// The same for the context manifest.
const MANIFEST_TMP_FILE: &str = ".koto-manifest.tmp";

/// A context write that failed before its content was in place: the key
/// holds what it held before, or is still absent, and the manifest is as it
/// was. A caller that recorded the write ahead of it takes that back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentNotStored {
    /// The key's content file.
    pub path: PathBuf,
    /// What stopped the write.
    pub cause: String,
}

impl std::fmt::Display for ContentNotStored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "failed to write content file: {}: {}",
            self.path.display(),
            self.cause
        )
    }
}

impl std::error::Error for ContentNotStored {}

/// Filesystem-backed session storage.
///
/// Stores sessions at `<base_dir>/<id>/` where `base_dir` is typically
/// `~/.koto/sessions/`.
pub struct LocalBackend {
    base_dir: PathBuf,
    /// The directory this store's run journal is written in (see
    /// `crate::telemetry`). The journal lives with the store it
    /// describes: [`LocalBackend::new`] sets it to the koto root (`~/.koto`
    /// unless `KOTO_HOME` moves it), the home its
    /// sessions live in, and a store on an explicit base directory
    /// ([`LocalBackend::with_base_dir`]) journals inside that base, so a
    /// redirected store never writes the real home's journal. Session
    /// listing skips plain files at the base level, so the journal file
    /// there is never read as a session.
    journal_root: Option<PathBuf>,
    /// Where this store tells a program following it of its changes (see
    /// `crate::engine::home_wake`). Silent unless the store is the one the
    /// user works in, so a staging folder on an explicit base writes no line.
    home_wake: HomeWake,
}

/// A name `session`'s log or record holds that can't be a file or folder
/// name ([`LocalBackend::recorded_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableRecordedName {
    pub session: String,
    /// Where the log or record holds it, such as `parent_workflow`.
    pub place: &'static str,
    pub name: String,
}

impl std::fmt::Display for UnusableRecordedName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session '{}': the {} in its log, {}, isn't one koto gives a session, so it wasn't \
             used in a path. Leave the session as it is, start a new one for the work, and check \
             who can write to the store",
            self.session,
            self.place,
            shown_name(&self.name)
        )
    }
}

impl std::error::Error for UnusableRecordedName {}

/// The name of another session that `session`'s log holds at `place`, when
/// it is one koto gives a session.
///
/// The store refuses any other name itself. A caller that needs the session
/// asks this first, so its message says whose log holds the name and where.
pub(crate) fn recorded_session_name<'a>(
    session: &str,
    place: &'static str,
    name: &'a str,
) -> Result<&'a str, UnusableRecordedName> {
    if check_session_name(name).is_ok() {
        return Ok(name);
    }
    Err(UnusableRecordedName {
        session: session.to_string(),
        place,
        name: name.to_string(),
    })
}

/// Check every session `session`'s log names that its commands go on to
/// read or write: its parent and the children it registered. An empty
/// parent counts as none, as it does wherever the field is read.
pub(crate) fn check_recorded_sessions(
    session: &str,
    header: &StateFileHeader,
    events: &[Event],
) -> Result<(), UnusableRecordedName> {
    if let Some(parent) = header.parent_workflow.as_deref().filter(|p| !p.is_empty()) {
        recorded_session_name(session, "parent_workflow", parent)?;
    }
    for e in events {
        if let EventPayload::ChildRegistered(r) = &e.payload {
            recorded_session_name(session, "name of a registered child", &r.name)?;
        }
    }
    Ok(())
}

impl LocalBackend {
    /// `dir` joined with `name`, a session's name or id, or a file named
    /// after one, that `session`'s log or record holds at `place`.
    ///
    /// A log can come from a bucket, so such a name is checked before it
    /// becomes a path: it has to be one part, in the characters koto gives
    /// names and ids, or the result could be a folder that isn't a
    /// session's. A name a person or this machine's own listing gave uses
    /// [`SessionBackend::session_dir`].
    pub(crate) fn recorded_path(
        session: &str,
        place: &'static str,
        dir: &Path,
        name: &str,
    ) -> Result<PathBuf, UnusableRecordedName> {
        if !name.contains('/') && crate::session::object_names::is_plain(name) {
            return Ok(dir.join(name));
        }
        Err(UnusableRecordedName {
            session: session.to_string(),
            place,
            name: name.to_string(),
        })
    }

    /// Remove the session's directory and nothing else. The cloud backend's
    /// cleanup ends here: the staging a cloud replace keeps beside a name is
    /// that replace's to finish.
    pub(crate) fn remove_dir(&self, id: &str) -> anyhow::Result<()> {
        validate_session_id(id)?;
        let dir = session_folder(&self.base_dir, id);
        if dir.exists() {
            crate::telemetry::before_session_removal(&dir);
            crate::session::id_check::forget_id(&dir.join(state_file_name(id)));
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// Create a backend rooted at `<koto root>/sessions/` (`~/.koto/sessions/`
    /// unless `KOTO_HOME` moves the root; see [`crate::koto_home`]).
    ///
    /// Sessions from the old per-repo layout (`~/.koto/sessions/<repo-id>/`)
    /// are migrated to the flat layout on first use.
    pub fn new() -> anyhow::Result<Self> {
        use koto_session_reader::source::{locate_sessions_dir, BackendKind, SessionsDir};
        // The root's own sessions directory, which the cloud backend's local
        // mirror also uses, so `KOTO_SESSIONS_BASE` doesn't move it.
        let located = locate_sessions_dir(Some(BackendKind::Cloud))?;
        let home_wake = HomeWake::of_store(&located);
        let SessionsDir::UnderRoot {
            root: koto_home,
            dir: base_dir,
        } = located
        else {
            anyhow::bail!("the cloud backend's sessions directory is always under the koto root");
        };
        migrate_if_needed(&base_dir);
        Ok(Self {
            base_dir,
            journal_root: Some(koto_home),
            home_wake,
        })
    }

    /// Create a backend with an explicit base directory.
    ///
    /// Used by tests that need to control the storage location, and by
    /// `build_local_backend` in `src/cli/mod.rs` for the `KOTO_SESSIONS_BASE`
    /// store. A store built here journals inside its own base directory
    /// (`<base>/_run_journal.jsonl`), so it is journaled like any other store
    /// and never writes the real home's journal.
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self {
            journal_root: Some(base_dir.clone()),
            base_dir,
            home_wake: HomeWake::silent(),
        }
    }

    /// Create a backend with an explicit base directory whose run journal
    /// is written under `journal_root`. For tests that need both a scratch
    /// store and a journal to read back.
    pub fn with_base_dir_and_journal(base_dir: PathBuf, journal_root: PathBuf) -> Self {
        Self {
            base_dir,
            journal_root: Some(journal_root),
            home_wake: HomeWake::silent(),
        }
    }

    /// This store, telling of its changes through `home_wake`.
    pub fn with_home_wake(mut self, home_wake: HomeWake) -> Self {
        self.home_wake = home_wake;
        self
    }

    /// The directory this store's run journal is written in.
    pub(crate) fn journal_root(&self) -> Option<&Path> {
        self.journal_root.as_deref()
    }

    /// The path of `id`'s state log.
    pub(crate) fn state_path(&self, id: &str) -> PathBuf {
        session_folder(&self.base_dir, id).join(state_file_name(id))
    }

    /// What runs after every committed append to `id`'s log, once the line
    /// is synced. Best-effort: neither step fails the commit.
    ///
    /// Run with no lock on `id` held: materializing the `/workflows` surface
    /// appends a nested `context_added`, which takes the log's append lock.
    pub(crate) fn after_commit(
        &self,
        id: &str,
        payload: &EventPayload,
        commit: &persistence::CommitInfo,
    ) {
        self.home_wake.committed(id, payload);
        // Journal the committed payload (best-effort, after the commit, so a
        // failed append never writes a record), with the seq it took and the
        // log it was appended to. See `crate::telemetry`.
        crate::telemetry::after_commit(self.journal_root(), self, id, payload, commit);
        // Materialize the native Claude Code `/workflows` artifact off the one
        // commit funnel (opt-in, best-effort: never fails the commit). `self`
        // is both the SessionBackend (header chain) and the ContextStore
        // (published locations). See `crate::workflows_surface`.
        crate::workflows_surface::materialize_after_commit(self, self, id);
    }

    /// The line of [`SessionBackend::append_event`] for a caller holding
    /// `id`'s append lock through `held`: the append goes in under it,
    /// without taking the lock again, and `held` is released once it is in.
    ///
    /// The after-commit steps don't run here. The caller runs
    /// [`LocalBackend::after_commit`] with the returned commit once it has
    /// released every lock of its own on `id`: they append a nested
    /// `context_added`, which takes the append lock again and would wait
    /// forever on its own process, or, under another lock the caller holds,
    /// take the two in an order another writer reverses.
    pub(crate) fn commit_event_held(
        &self,
        id: &str,
        held: persistence::HeldLogLock,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<persistence::CommitInfo> {
        let commit = persistence::append_event_tracked_held(
            &held,
            &self.state_path(id),
            payload,
            timestamp,
        )?;
        drop(held);
        Ok(commit)
    }

    /// [`SessionBackend::add_context_locked`] with the wait for `id`'s
    /// manifest lock and then its append lock bounded by `wait` in all.
    ///
    /// The manifest lock comes first, as it does for every context write: a
    /// decision writer holds it and then takes the append lock, so an add
    /// holding the append lock while it waited on the manifest lock could
    /// wait on that writer forever. The store write inside runs under the
    /// manifest lock this thread holds rather than taking it again. A
    /// manifest lock still held elsewhere once `wait` has passed is
    /// [`persistence::StateLogBusy`], with nothing stored.
    ///
    /// A session whose directory is missing gets no lock (the lock files
    /// have nowhere to go) and fails at the header read, as it did with no
    /// lock, having created nothing.
    pub(crate) fn add_context_locked_within(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &EventPayload,
        timestamp: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<()> {
        check_session_name(id)?;
        let path = self.state_path(id);
        let commit = if self.session_dir(id).is_dir() {
            let started = std::time::Instant::now();
            let locked = self.with_manifest_lock_within(id, wait, || {
                let remaining = wait.saturating_sub(started.elapsed());
                commit_context_add(id, &path, store_write, event, timestamp, remaining)
            })?;
            let Some(commit) = locked else {
                let waited = started.elapsed();
                return Err(persistence::StateLogBusy::new(path, waited).into());
            };
            commit
        } else {
            commit_context_add(id, &path, store_write, event, timestamp, wait)?
        };
        // The event is in and every lock is released: the after-commit
        // steps append a nested `context_added`, which takes them again.
        self.after_commit(id, event, &commit);
        Ok(())
    }

    /// The directory sessions are stored under.
    ///
    /// Exposed so maintenance verbs that work on the store as a whole --
    /// `koto session recover` walking the migration quarantine, for one --
    /// can address it without duplicating the home-directory lookup.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }
}

impl SessionBackend for LocalBackend {
    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        validate_session_id(id)?;
        let dir = session_folder(&self.base_dir, id);

        // Ensure the koto root (~/.koto/ or KOTO_HOME) exists with
        // restricted permissions.
        ensure_koto_root(&self.base_dir)?;

        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn session_dir(&self, id: &str) -> PathBuf {
        session_folder(&self.base_dir, id)
    }

    fn home_wake(&self) -> HomeWake {
        self.home_wake.clone()
    }

    fn exists(&self, id: &str) -> bool {
        self.state_path(id).exists()
    }

    /// Remove the session, after the staging of every replace of it that
    /// can never finish. A sealed attempt still to finish keeps its staging:
    /// the seal already handed the name's writes to the successor there, and
    /// running the replace again places it even once the source is gone.
    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        validate_session_id(id)?;
        crate::session::replace::local::sweep_dead_attempts(self, id);
        self.remove_dir(id)
    }

    fn list(&self) -> anyhow::Result<Vec<SessionInfo>> {
        Ok(self.walk()?.sessions)
    }

    /// A directory with no state log holds no session, so only one that has
    /// a log counts as unread.
    fn list_checked(&self) -> anyhow::Result<CheckedListing> {
        let mut listing = self.walk()?;
        listing.unread.retain(|id| self.exists(id));
        Ok(listing)
    }

    fn store_identity(&self) -> Option<crate::engine::types::SessionStoreIdentity> {
        Some(crate::engine::types::SessionStoreIdentity {
            kind: "local".to_string(),
            base: fs::canonicalize(&self.base_dir).unwrap_or_else(|_| self.base_dir.clone()),
            bucket: None,
            prefix: None,
        })
    }

    fn count_unreadable(&self) -> usize {
        let entries = match fs::read_dir(&self.base_dir) {
            Ok(entries) => entries,
            Err(_) => return 0,
        };

        let mut count = 0;
        for entry in entries.flatten() {
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir {
                continue;
            }
            let dir_name = match entry.file_name().to_str() {
                Some(n) => n.to_string(),
                None => continue,
            };
            // Skip epoch-branched sessions, mirroring the dashboard scan filter.
            if dir_name.contains('~') {
                continue;
            }
            let state_path = entry.path().join(state_file_name(&dir_name));
            if !state_path.exists() {
                continue;
            }
            // Present but unparseable header: this is the silent-drop case.
            if persistence::read_header(&state_path).is_err() {
                count += 1;
            }
        }
        count
    }

    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()> {
        check_session_name(id)?;
        let path = self.state_path(id);
        persistence::append_header(&path, header)
    }

    fn append_event(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        check_session_name(id)?;
        let path = self.state_path(id);
        let commit = persistence::append_event_tracked(&path, payload, timestamp)?;
        self.after_commit(id, payload, &commit);
        Ok(())
    }

    fn add_context_locked(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.add_context_locked_within(
            id,
            store_write,
            event,
            timestamp,
            persistence::LOG_REPLACE_LOCK_WAIT,
        )
    }

    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        check_session_name(id)?;
        let path = self.state_path(id);
        let read = persistence::read_events(&path)?;
        note_id_read(&path, &read.0);
        Ok(read)
    }

    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        check_session_name(id)?;
        let path = self.state_path(id);
        let header = persistence::read_header(&path)?;
        note_id_read(&path, &header);
        Ok(header)
    }

    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        initial_events: Vec<Event>,
    ) -> Result<(), SessionError> {
        // `validate_session_id` returns anyhow::Error today; it's a
        // caller-input problem, not an I/O failure, so route it through
        // the Other variant.
        validate_session_id(id).map_err(SessionError::Other)?;

        // Ensure the session directory exists so the tempfile can live on
        // the same filesystem as the final target. Also ensures the .koto
        // root exists with restricted permissions.
        ensure_koto_root(&self.base_dir).map_err(SessionError::Other)?;
        let session_dir = session_folder(&self.base_dir, id);
        fs::create_dir_all(&session_dir).map_err(|e| {
            SessionError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "failed to create session directory {}: {}",
                    session_dir.display(),
                    e
                ),
            ))
        })?;

        let target = session_dir.join(state_file_name(id));

        // Serialize the bundle (header line + one JSONL line per event)
        // into an in-memory buffer. The header itself carries no seq
        // field; events use the caller-supplied seq numbers verbatim.
        //
        // `StateFileHeader` and `Event` are crate-owned types whose fields
        // are all straightforward JSON-representable primitives (no maps
        // with non-string keys, no floats that could be NaN, no custom
        // serializers that error). `serde_json::to_string` on them cannot
        // fail in practice, so we expect() rather than propagate.
        let mut buf = String::new();
        let header_line =
            serde_json::to_string(&header).expect("StateFileHeader serialize is infallible");
        buf.push_str(&header_line);
        buf.push('\n');
        for event in &initial_events {
            let line =
                crate::engine::step_home::event_line(event).expect("Event serialize is infallible");
            buf.push_str(&line);
            buf.push('\n');
        }

        // Write the bundle to a tempfile in the session directory so the
        // final rename/link is same-filesystem. The prefix/suffix come
        // from `INIT_TMP_PREFIX` / `INIT_TMP_SUFFIX` so sweep tooling and
        // tests agree on the glob. `keep()` defuses the auto-delete so we
        // can drive the final rename ourselves.
        let tmp = tempfile::Builder::new()
            .prefix(INIT_TMP_PREFIX)
            .suffix(INIT_TMP_SUFFIX)
            .tempfile_in(&session_dir)
            .map_err(SessionError::Io)?;
        {
            let mut file = tmp.as_file();
            file.write_all(buf.as_bytes()).map_err(SessionError::Io)?;
            file.sync_data().map_err(SessionError::Io)?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Creating the state file is this function's job: appends
                // refuse a log that isn't already there. Mode 0600 matches
                // what `append_header` sets on a file it creates.
                let perms = fs::Permissions::from_mode(0o600);
                fs::set_permissions(tmp.path(), perms).map_err(SessionError::Io)?;
            }
        }

        // Detach the tempfile so it is NOT deleted on drop. We will
        // either move it into place (Linux renameat2 or non-Linux link)
        // or explicitly unlink it on failure.
        let (_file, tmp_path) = tmp.keep().map_err(|e| SessionError::Io(e.error))?;

        match atomic_create_rename(&tmp_path, &target) {
            Ok(()) => {
                // This process made the session, so the id it writes to
                // under this name is the new one, whatever an earlier
                // session of the name it read and removed carried.
                crate::session::id_check::created_id(&target, &header.session_id);
                self.home_wake.session_changed(id);
                // The lock every tick of the session holds shared, created
                // empty now so a tick never has to add it to the session's
                // directory. Only after the state file landed: an init that
                // collided leaves nothing behind. Best-effort, as a tick
                // creates it when it's missing. Opened as every taker opens
                // it, so a link planted at its name isn't followed.
                #[cfg(unix)]
                let _ = crate::session::tick_lock::open(&session_dir);
                #[cfg(not(unix))]
                let _ = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(session_dir.join(crate::session::TICK_LOCK_FILE));
                // The session now exists: journal its creation and initial
                // state (best-effort, never fails the init).
                crate::telemetry::after_init(
                    self.journal_root(),
                    self,
                    id,
                    &header,
                    &initial_events,
                );
                // A finished record left by an earlier session of this name
                // describes a run that this one replaces; `koto status` must
                // answer for the new session, so the record goes.
                if let Err(e) = crate::session::finished::remove(&self.base_dir, id) {
                    eprintln!("warning: could not remove the finished record for {id}: {e:#}");
                }
                Ok(())
            }
            Err(e) => {
                // On every error path the tempfile is still at `tmp_path`
                // (renameat2/link/rename leave the source untouched on
                // failure), so unconditional removal is safe.
                let _ = fs::remove_file(&tmp_path);
                Err(e)
            }
        }
    }

    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        validate_session_id(from)?;
        validate_session_id(to)?;

        let from_dir = session_folder(&self.base_dir, from);
        let from_state = from_dir.join(state_file_name(from));

        // Source must exist (directory + state file).
        anyhow::ensure!(
            from_dir.exists() && from_state.exists(),
            "source session '{}' does not exist",
            from
        );

        let to_dir = session_folder(&self.base_dir, to);

        // Target must NOT exist (collision guard).
        anyhow::ensure!(!to_dir.exists(), "target session '{}' already exists", to);

        // Step 1: Rename the session directory.
        fs::rename(&from_dir, &to_dir).with_context(|| {
            format!(
                "failed to rename {} -> {}",
                from_dir.display(),
                to_dir.display()
            )
        })?;

        // Steps 2 and 3: rename the state file inside the (now renamed)
        // directory and rewrite the header's identity fields.
        rename_state_file(&to_dir, from, to)?;
        rewrite_header_identity(&to_dir, to)?;

        // This host's notes of the person's answers it checked name the
        // directory. Without this, an answered question would read as open
        // again in the moved session.
        if let Some(home) = crate::koto_home::koto_home() {
            if let Err(e) = crate::decisions::prompt::carry_verified_here(&home, &to_dir, from, to)
            {
                eprintln!(
                    "warning: some answers checked on this host read unverified in '{to}': {e}"
                );
            }
        }

        // A live session now holds `to`, so a finished record left under that
        // name must not answer for it once it is removed later; `init_state_file`
        // makes the same removal for a new session. The session moved here is
        // live, so it has no record of its own to carry along.
        if let Err(e) = crate::session::finished::remove(&self.base_dir, to) {
            eprintln!("warning: could not remove the finished record for {to}: {e:#}");
        }

        Ok(())
    }

    #[cfg(unix)]
    fn lock_state_file(&self, id: &str) -> Result<SessionLock, SessionError> {
        use std::os::unix::io::AsRawFd;

        validate_session_id(id).map_err(SessionError::Other)?;

        let path = self.state_path(id);

        // Open read-only so the lock can be acquired without mutating
        // the state file. The file must already exist; callers are
        // expected to invoke this only on initialised workflows.
        let file = fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(SessionError::Io)?;

        // SAFETY: `fd` is a borrow tied to `file`, which outlives the
        // call. `libc::flock` with `LOCK_EX | LOCK_NB` either returns
        // 0 (acquired) or -1 with `errno == EWOULDBLOCK` when another
        // holder already owns the lock. No other failure mode maps to
        // a "contention" condition.
        let fd = file.as_raw_fd();
        let ret = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if ret != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                // `flock` does not report the holder's PID. We leave
                // `holder_pid: None` so upstream callers can still
                // render a consistent typed error; a future probe via
                // `fcntl(F_OFD_GETLK)` can populate it without an API
                // change.
                return Err(SessionError::Locked { holder_pid: None });
            }
            return Err(SessionError::Io(err));
        }

        Ok(SessionLock {
            _file: file,
            #[cfg(debug_assertions)]
            _held: persistence::held_state_locks::hold(&path),
        })
    }

    #[cfg(not(unix))]
    fn lock_state_file(&self, _id: &str) -> Result<SessionLock, SessionError> {
        Err(SessionError::Other(anyhow::anyhow!(
            "lock_state_file is only supported on Unix platforms"
        )))
    }

    fn ensure_pushed(&self, _id: &str) -> Result<(), SessionError> {
        // Local storage has no remote half: append_event already made
        // the write durable on disk, so there is nothing left to push.
        Ok(())
    }
}

impl LocalBackend {
    /// The store's sessions in name order, and the directories whose header
    /// couldn't be read, one with no state log among them.
    fn walk(&self) -> anyhow::Result<CheckedListing> {
        let mut found = CheckedListing::default();

        let entries = match fs::read_dir(&self.base_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "failed to read directory {}: {}",
                    self.base_dir.display(),
                    e
                ))
            }
        };

        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }

            let dir_name = match entry.file_name().to_str() {
                Some(n) => n.to_string(),
                None => continue,
            };
            // A close session being staged is not a session yet.
            if dir_name.starts_with(crate::session::anchor::STAGING_PREFIX) {
                continue;
            }

            // A directory with no state file fails the read and is skipped
            // with the unreadable ones, so no separate existence check: one
            // fewer `stat` per session on a walk of the whole store.
            let state_path = entry.path().join(state_file_name(&dir_name));
            match persistence::read_header(&state_path) {
                Ok(header) => {
                    let session_id = (!header.session_id.is_empty()).then_some(header.session_id);
                    found.sessions.push(SessionInfo {
                        id: dir_name,
                        created_at: header.created_at,
                        template_hash: header.template_hash,
                        parent_workflow: header.parent_workflow,
                        template_source_status: None,
                        template_source_dir: header.template_source_dir,
                        execution_dir: header.execution_dir,
                        session_id,
                        kind: header.kind,
                    });
                }
                Err(_) => {
                    // `list()` silently skips a session with an unreadable or
                    // corrupt header. It is called on every dashboard refresh
                    // tick, so emitting a per-session warning here would flood
                    // the TUI's alternate screen via stderr. Unreadable
                    // sessions are tallied separately by `count_unreadable()`
                    // and surfaced once (the `--once` note and the TUI's
                    // rendered count).
                    found.unread.push(dir_name);
                }
            }
        }

        found.sessions.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    /// Return the `ctx/` directory path for a session.
    fn ctx_dir(&self, session: &str) -> PathBuf {
        session_folder(&self.base_dir, session).join(CTX_DIR)
    }

    /// Return the manifest path for a session's context store.
    fn manifest_path(&self, session: &str) -> PathBuf {
        self.ctx_dir(session).join(MANIFEST_FILE)
    }

    /// Return the manifest lock file path.
    fn manifest_lock_path(&self, session: &str) -> PathBuf {
        self.ctx_dir(session).join(MANIFEST_LOCK_FILE)
    }

    /// Return the content file path for a given key.
    fn content_path(&self, session: &str, key: &str) -> PathBuf {
        self.ctx_dir(session).join(key)
    }

    /// Read the manifest, returning a default empty manifest if the file
    /// doesn't exist.
    pub(crate) fn read_manifest(&self, session: &str) -> anyhow::Result<Manifest> {
        check_session_name(session)?;
        let path = self.manifest_path(session);
        match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .with_context(|| format!("failed to parse manifest: {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Manifest::default()),
            Err(e) => Err(anyhow::anyhow!(
                "failed to read manifest {}: {}",
                path.display(),
                e
            )),
        }
    }

    /// Read at most `bound` leading bytes of a key's content, for bounded
    /// display. See [`crate::session::Backend::read_context_prefix`] for
    /// the contract; this is the one implementation, and the cloud
    /// backend delegates to its local store so no variant ever reaches
    /// the bucket from here.
    pub(crate) fn read_context_prefix(
        &self,
        session: &str,
        key: &str,
        bound: usize,
    ) -> anyhow::Result<Option<crate::session::PrefixRead>> {
        check_session_name(session)?;
        validate_context_key(key)?;
        let path = self.content_path(session, key);

        // lstat before any open: an `open` on a FIFO blocks until a writer
        // appears, so the regular-file check must precede it, and a
        // symlink at the leaf is rejected rather than followed.
        let lmeta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "failed to stat content for key '{}': {}",
                    key,
                    e
                ))
            }
        };
        if !lmeta.is_file() {
            anyhow::bail!("content for key '{}' is not a regular file", key);
        }

        // O_NOFOLLOW guards only the final component: a symlinked
        // intermediate directory (planted by something other than koto)
        // would still be followed, so the resolved parent must stay under
        // the session's resolved ctx/ root.
        let ctx_root = self
            .ctx_dir(session)
            .canonicalize()
            .with_context(|| format!("failed to resolve ctx dir for session '{}'", session))?;
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("content path for key '{}' has no parent", key))?
            .canonicalize()
            .with_context(|| format!("failed to resolve content path for key '{}'", key))?;
        if !parent.starts_with(&ctx_root) {
            anyhow::bail!(
                "content path for key '{}' escapes the session's ctx directory",
                key
            );
        }

        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
        };
        #[cfg(not(unix))]
        let file = fs::OpenOptions::new().read(true).open(&path);
        let file = file.with_context(|| format!("failed to open content for key '{}'", key))?;

        // fstat the handle to close the check-to-open race.
        let fmeta = file
            .metadata()
            .with_context(|| format!("failed to stat open content for key '{}'", key))?;
        if !fmeta.is_file() {
            anyhow::bail!("content for key '{}' is not a regular file", key);
        }

        use std::io::Read;
        let mut bytes = Vec::new();
        file.take(bound as u64 + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("failed to read content for key '{}'", key))?;
        let complete = bytes.len() <= bound;
        bytes.truncate(bound);
        Ok(Some(crate::session::PrefixRead { bytes, complete }))
    }

    /// Write the manifest whole or not at all. The caller holds the manifest
    /// lock.
    fn write_manifest(&self, session: &str, manifest: &Manifest) -> anyhow::Result<()> {
        let staged = self.stage_manifest(session, manifest)?;
        self.publish_manifest(session, staged)
    }

    /// Put `manifest` on disk beside `session`'s, for
    /// [`publish_manifest`](Self::publish_manifest) to put in its place. The
    /// caller holds the manifest lock, so the temporary file's name is its
    /// own. It is in the session's directory, not under `ctx/`, where every
    /// name could be a key's.
    fn stage_manifest(&self, session: &str, manifest: &Manifest) -> anyhow::Result<StagedFile> {
        let json =
            serde_json::to_string_pretty(manifest).context("failed to serialize manifest")?;
        self.stage_manifest_bytes(session, json.as_bytes())
    }

    /// The bytes of `session`'s manifest, `None` when it has none.
    pub(crate) fn manifest_bytes(&self, session: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let path = self.manifest_path(session);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Replace `session`'s manifest with `bytes`, the bucket's copy of it.
    /// The caller holds the manifest lock.
    pub(crate) fn replace_manifest_bytes(&self, session: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let staged = self.stage_manifest_bytes(session, bytes)?;
        self.publish_manifest(session, staged)
    }

    fn stage_manifest_bytes(&self, session: &str, bytes: &[u8]) -> anyhow::Result<StagedFile> {
        let path = self.manifest_path(session);
        let tmp = self.session_dir(session).join(MANIFEST_TMP_FILE);
        atomic_fs::stage(&path, &tmp, bytes, FileMode::Private, Flush::Nothing).with_context(|| {
            format!(
                "failed to write the context manifest beside {}",
                path.display()
            )
        })
    }

    /// Rename a staged manifest into place.
    fn publish_manifest(&self, session: &str, staged: StagedFile) -> anyhow::Result<()> {
        staged.publish().map_err(|e| {
            anyhow::anyhow!(
                "failed to rename manifest temp file to {}: {}",
                self.manifest_path(session).display(),
                e
            )
        })
    }

    /// Put `content` on disk beside the copy of `key` this host holds, for
    /// `publish` to put in its place. Under the manifest lock, like
    /// [`stage_manifest`](Self::stage_manifest).
    ///
    /// The one flush among the content, the manifest and their renames is
    /// here, and it is meant to stay the only one (the session's log and a
    /// batch's journal flush their own lines). Without it a power loss could leave the key empty under its
    /// name. The manifest and the two renames aren't flushed: the worst a
    /// power loss does there is bring the old value back whole, or cost the
    /// manifest, as it always could. Flushing those too made a small add
    /// take four times as long, and buys nothing for a killed process or a
    /// full disk, which the renames cover.
    pub(crate) fn stage_content(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
    ) -> std::io::Result<StagedFile> {
        atomic_fs::stage(
            &self.content_path(session, key),
            &self.session_dir(session).join(CONTENT_TMP_FILE),
            content,
            FileMode::Keep,
            Flush::Content,
        )
    }

    /// Change session `session`'s local manifest with `change`, under the
    /// manifest lock every context write takes, and write it back. For
    /// koto's standalone reserved records ([`crate::session::links::write_reserved_record`]),
    /// which write their own file and need only the entry kept in step.
    pub(crate) fn update_manifest_locked(
        &self,
        session: &str,
        change: impl FnOnce(&mut Manifest),
    ) -> anyhow::Result<()> {
        self.with_manifest_lock(session, || {
            let mut manifest = self.read_manifest(session)?;
            change(&mut manifest);
            self.write_manifest(session, &manifest)
        })
    }

    /// [`update_manifest_locked`](Self::update_manifest_locked) with the
    /// wait for the lock bounded by `wait`: `Ok(false)`, with nothing
    /// changed, when another process still holds it once `wait` has passed.
    /// For a best-effort writer that must not wait without bound while it
    /// holds a lock that comes after the manifest lock, as the carry of a
    /// pin record during a flush does. A hold of this thread's covers it at
    /// once.
    pub(crate) fn update_manifest_locked_within(
        &self,
        session: &str,
        wait: std::time::Duration,
        change: impl FnOnce(&mut Manifest),
    ) -> anyhow::Result<bool> {
        let updated = self.with_manifest_lock_within(session, wait, || {
            let mut manifest = self.read_manifest(session)?;
            change(&mut manifest);
            self.write_manifest(session, &manifest)
        })?;
        Ok(updated.is_some())
    }

    /// Run `f` inside `session`'s `ctx/manifest.lock` critical section,
    /// the lock every context write takes. The decision writer allocates
    /// and publishes under it, so two writers in one session serialize and
    /// their ids follow commit order (DESIGN-decision-record.md, Decision 1).
    ///
    /// A thread that already holds the lock runs `f` under that hold, so a
    /// context write inside the section doesn't wait on it.
    pub(crate) fn with_manifest_lock<T>(
        &self,
        session: &str,
        f: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        check_session_name(session)?;
        let ctx_dir = self.ctx_dir(session);
        fs::create_dir_all(&ctx_dir)
            .with_context(|| format!("failed to create ctx directory: {}", ctx_dir.display()))?;
        let _lock = self.lock_manifest(session)?;
        f()
    }

    /// [`with_manifest_lock`](Self::with_manifest_lock) with the wait for
    /// the lock bounded by `wait`: `Ok(None)`, with `f` never run, when
    /// another process still holds the lock once `wait` has passed.
    ///
    /// `koto init --supersede` takes the predecessor's manifest lock this
    /// way and its append lock inside it, so it never waits without limit
    /// on either. A decision writer takes the same two locks in the same
    /// order (the manifest lock in [`crate::decisions::store`], then the
    /// append lock for a gate-passing event), so the two can't deadlock.
    pub(crate) fn with_manifest_lock_within<T>(
        &self,
        session: &str,
        wait: std::time::Duration,
        f: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        check_session_name(session)?;
        let ctx_dir = self.ctx_dir(session);
        fs::create_dir_all(&ctx_dir)
            .with_context(|| format!("failed to create ctx directory: {}", ctx_dir.display()))?;
        let Some(_lock) = self.lock_manifest_within(session, wait)? else {
            return Ok(None);
        };
        f().map(Some)
    }

    /// [`with_manifest_lock`](Self::with_manifest_lock) for a writer whose
    /// caller can't wait long (koto#938): it waits at most `wait`, and once
    /// it has waited `note_after` it says on stderr which lock it waits on
    /// and who holds it, so a caller that stops it first still has the
    /// reason. `Ok(Err(..))`, with `f` never run, when the lock is still
    /// held once `wait` has passed.
    pub(crate) fn with_manifest_lock_reporting<T>(
        &self,
        session: &str,
        note_after: std::time::Duration,
        wait: std::time::Duration,
        f: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<Result<T, LockHeld>> {
        check_session_name(session)?;
        let ctx_dir = self.ctx_dir(session);
        fs::create_dir_all(&ctx_dir)
            .with_context(|| format!("failed to create ctx directory: {}", ctx_dir.display()))?;
        let path = self.manifest_lock_path(session);
        let started = std::time::Instant::now();
        let first = note_after.min(wait);
        if let Some(_lock) = self.lock_manifest_within(session, first)? {
            return f().map(Ok);
        }
        eprintln!(
            "koto: waiting for {}, which another koto command{} holds",
            path.display(),
            crate::lock_holder::describe(&path)
        );
        let rest = wait.saturating_sub(started.elapsed());
        if let Some(_lock) = self.lock_manifest_within(session, rest)? {
            return f().map(Ok);
        }
        Ok(Err(LockHeld {
            holder: crate::lock_holder::read(&path),
            path,
            waited: started.elapsed(),
        }))
    }

    /// Take `session`'s manifest lock, whose directory the caller created,
    /// waiting as long as it takes. When this thread already holds it, the
    /// outer hold covers the caller and nothing is taken.
    fn lock_manifest(&self, session: &str) -> anyhow::Result<ManifestLock> {
        let path = self.manifest_lock_path(session);
        if held_manifest_locks::held_by_this_thread(&path) {
            return Ok(ManifestLock::nested());
        }
        #[cfg(unix)]
        let file = {
            let mut file = Self::acquire_flock(&path)?;
            // Who holds it, for a writer that has to wait (koto#938); a
            // stamp that can't be written leaves the lock held all the same.
            let _ = crate::lock_holder::stamp(&mut file);
            file
        };
        Ok(ManifestLock {
            #[cfg(unix)]
            file: Some(file),
            _held: Some(held_manifest_locks::hold(&path)),
        })
    }

    /// [`lock_manifest`](Self::lock_manifest) with the wait bounded by
    /// `wait`: `Ok(None)` when another process still holds the lock once
    /// `wait` has passed.
    fn lock_manifest_within(
        &self,
        session: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<Option<ManifestLock>> {
        let path = self.manifest_lock_path(session);
        if held_manifest_locks::held_by_this_thread(&path) {
            return Ok(Some(ManifestLock::nested()));
        }
        #[cfg(unix)]
        let Some(mut file) = Self::acquire_flock_within(&path, wait)?
        else {
            return Ok(None);
        };
        #[cfg(unix)]
        let _ = crate::lock_holder::stamp(&mut file);
        #[cfg(not(unix))]
        let _ = wait;
        Ok(Some(ManifestLock {
            #[cfg(unix)]
            file: Some(file),
            _held: Some(held_manifest_locks::hold(&path)),
        }))
    }

    /// [`acquire_flock`](Self::acquire_flock) with the wait bounded by
    /// `wait`: `Ok(None)` when the lock is still held elsewhere once `wait`
    /// has passed. The same import-swap check applies once it is held.
    #[cfg(unix)]
    fn acquire_flock_within(
        path: &Path,
        wait: std::time::Duration,
    ) -> anyhow::Result<Option<fs::File>> {
        use std::os::unix::io::AsRawFd;

        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("failed to open lock file: {}", path.display()))?;
        match crate::engine::jsonl_append::lock_exclusive(
            file.as_raw_fd(),
            Some(wait),
            std::time::Instant::now(),
        ) {
            Ok(()) => {}
            Err(e) if crate::engine::jsonl_append::lock_timeout(&e).is_some() => return Ok(None),
            Err(e) => {
                return Err(e.context(format!("failed to acquire flock on {}", path.display())))
            }
        }
        {
            use std::os::unix::fs::MetadataExt;
            let held = file.metadata().ok().map(|m| (m.dev(), m.ino()));
            let now = fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
            if held.is_none() || held != now {
                return Err(anyhow::anyhow!(
                    "{} was replaced while waiting for its lock; run the command again",
                    path.display()
                ));
            }
        }
        Ok(Some(file))
    }

    /// The `ctx/` directory of `session`.
    pub(crate) fn ctx_path(&self, session: &str) -> PathBuf {
        self.ctx_dir(session)
    }

    /// Acquire an exclusive advisory flock on the given path (blocking).
    ///
    /// Creates the lock file if it doesn't exist. Returns the open File
    /// handle; the lock is released when the file is dropped.
    #[cfg(unix)]
    pub(crate) fn acquire_flock(path: &Path) -> anyhow::Result<fs::File> {
        use std::os::unix::io::AsRawFd;

        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("failed to open lock file: {}", path.display()))?;

        let fd = file.as_raw_fd();
        let ret = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if ret != 0 {
            return Err(anyhow::anyhow!(
                "failed to acquire flock on {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        // A same-host import can swap the session's directory while this
        // waits. The lock is then on the old copy's file, and writing by
        // path would land in the new session, so refuse instead.
        {
            use std::os::unix::fs::MetadataExt;
            let held = file.metadata().ok().map(|m| (m.dev(), m.ino()));
            let now = fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
            if held.is_none() || held != now {
                return Err(anyhow::anyhow!(
                    "{} was replaced while waiting for its lock; run the command again",
                    path.display()
                ));
            }
        }
        Ok(file)
    }

    /// Release an advisory flock. Called explicitly for clarity, though
    /// dropping the file handle also releases the lock.
    #[cfg(unix)]
    fn release_flock(file: &fs::File) {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        unsafe { libc::flock(fd, libc::LOCK_UN) };
    }
}

impl LocalBackend {
    /// `e` as the failure of a write of `key` that stored nothing.
    pub(crate) fn not_stored(&self, session: &str, key: &str, e: anyhow::Error) -> anyhow::Error {
        ContentNotStored {
            path: self.content_path(session, key),
            cause: format!("{e:#}"),
        }
        .into()
    }

    /// Write `content` under `key`, recording `writer` in the manifest. The
    /// agent writer is refused the reserved `koto/` area before anything is
    /// written.
    fn add_as(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: Option<&str>,
    ) -> anyhow::Result<()> {
        check_session_name(session)?;
        if let Some(writer) = writer {
            crate::session::links::check_writer_key(key, writer)?;
        }
        crate::session::links::check_decision_key(key)?;
        validate_context_key(key)?;
        crate::session::object_names::check_stored_key(session, key)?;

        let content_path = self.content_path(session, key);
        // Per-key advisory flock prevents concurrent writes to the same key.
        let key_lock_path = content_path.with_extension(
            content_path
                .extension()
                .map(|e| format!("{}.lock", e.to_string_lossy()))
                .unwrap_or_else(|| "lock".to_string()),
        );

        // Whether the new content is in place. Until it is, the key holds
        // what it held before, and any failure is a `ContentNotStored`.
        let stored = std::cell::Cell::new(false);
        // The manifest lock first, as every context write takes it (it
        // creates the ctx directory it lives in), then the key's lock. The
        // content and the manifest that lists it are both on disk before
        // either replaces what was there, so running out of room changes
        // neither; the content goes first, so no manifest lists a key whose
        // file isn't there.
        self.with_manifest_lock(session, || {
            // A replace in between leaves another session's log here.
            crate::session::id_check::check_id_log(session, &self.state_path(session))?;
            // Parent dirs for hierarchical keys.
            if let Some(parent) = content_path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create directory: {}", parent.display()))?;
            }
            #[cfg(unix)]
            let _key_lock = Self::acquire_flock(&key_lock_path)?;

            let mut manifest = self.read_manifest(session)?;
            manifest.keys.insert(
                key.to_string(),
                KeyMeta {
                    created_at: now_iso8601(),
                    size: content.len() as u64,
                    hash: sha256_hex(content),
                    writer: writer.map(str::to_string),
                },
            );
            let staged_content = self.stage_content(session, key, content)?;
            let staged_manifest = self.stage_manifest(session, &manifest)?;
            staged_content.publish()?;
            stored.set(true);
            self.publish_manifest(session, staged_manifest)
        })
        .map_err(|e| {
            // Another session under the name is its own answer.
            if stored.get() || e.is::<crate::session::id_check::SessionIdChanged>() {
                return e;
            }
            self.not_stored(session, key, e)
        })?;
        self.home_wake.stored(session, key, content, writer);
        Ok(())
    }
}

impl ContextStore for LocalBackend {
    fn add(&self, session: &str, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.add_as(session, key, content, None)
    }

    fn add_with_writer(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        self.add_as(session, key, content, Some(writer))
    }

    fn meta(&self, session: &str, key: &str) -> Option<KeyMeta> {
        if validate_context_key(key).is_err() {
            return None;
        }
        self.read_manifest(session).ok()?.keys.remove(key)
    }

    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        check_session_name(session)?;
        validate_context_key(key)?;

        let content_path = self.content_path(session, key);
        fs::read(&content_path).with_context(|| {
            format!(
                "failed to read context key '{}' for session '{}': {}",
                key,
                session,
                content_path.display()
            )
        })
    }

    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        if validate_context_key(key).is_err() {
            return false;
        }
        self.content_path(session, key).exists()
    }

    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        check_session_name(session)?;
        crate::session::links::check_decision_key(key)?;
        validate_context_key(key)?;

        let content_path = self.content_path(session, key);
        let key_lock_path = content_path.with_extension(
            content_path
                .extension()
                .map(|e| format!("{}.lock", e.to_string_lossy()))
                .unwrap_or_else(|| "lock".to_string()),
        );

        // A session whose context was never written holds no key to remove,
        // and taking the manifest lock would create the lock file. Its ctx/
        // may exist holding only the dispatched marker, so the absence of
        // both a manifest and the content file counts as well. Only a path
        // that is really absent counts: a stat that fails for another reason
        // (a ctx/ without search permission) is an error, not an absent key.
        let absent = |path: &Path| -> anyhow::Result<bool> {
            path.try_exists().map(|found| !found).map_err(|e| {
                anyhow::anyhow!("failed to read context store {}: {}", path.display(), e)
            })
        };
        if absent(&self.ctx_dir(session))?
            || (absent(&self.manifest_path(session))? && absent(&content_path)?)
        {
            return Ok(());
        }

        // The manifest lock first, as every context write takes it, then
        // the content file, the per-key lock file and the manifest entry.
        let mut held = None;
        self.with_manifest_lock(session, || {
            crate::session::id_check::check_id_log(session, &self.state_path(session))?;
            if content_path.exists() {
                if self.home_wake.tells_of_removing(key) {
                    held = fs::read(&content_path).ok();
                }
                fs::remove_file(&content_path).with_context(|| {
                    format!("failed to remove content file: {}", content_path.display())
                })?;
            }
            let _ = fs::remove_file(&key_lock_path);

            // A key the manifest doesn't list leaves it as it is. A deferred
            // cloud removal takes this lock in a session with no ctx
            // directory, creating one, and an empty manifest written here
            // would go up over the bucket's at the next push.
            let mut manifest = self.read_manifest(session)?;
            if manifest.keys.remove(key).is_none() {
                return Ok(());
            }
            self.write_manifest(session, &manifest)
        })?;
        if let Some(content) = held {
            self.home_wake.removed(session, key, &content);
        }
        Ok(())
    }

    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        let manifest = self.read_manifest(session)?;
        let mut keys: Vec<String> = manifest
            .keys
            .keys()
            .filter(|k| match prefix {
                Some(p) => k.starts_with(p),
                None => true,
            })
            .cloned()
            .collect();
        keys.sort();
        Ok(keys)
    }
}

/// The steps of `koto context add` under the append lock of the log at
/// `path`, session `id`'s, waited for at most `wait`: the header check, the
/// store write and the append. The lock is released once the event is in. An
/// append that fails is a
/// [`ContextEventFailed`](super::context_event::ContextEventFailed), since
/// the content is stored by then.
fn commit_context_add(
    id: &str,
    path: &Path,
    store_write: &mut dyn FnMut() -> anyhow::Result<()>,
    event: &EventPayload,
    timestamp: &str,
    wait: std::time::Duration,
) -> anyhow::Result<persistence::CommitInfo> {
    let held = persistence::hold_log_lock(path, wait)?;
    persistence::read_header(path)?;
    store_write()?;
    persistence::append_event_tracked_held(&held, path, event, timestamp).map_err(|e| {
        if super::cloud::refused_before_append(&e) {
            return e;
        }
        super::context_event::ContextEventFailed::wrap(id, event, e)
    })
}

/// The manifest locks each thread of this process holds, by the lock file's
/// path. A context write nested inside a held manifest lock (the store write
/// of `koto context add`, a write under a decision writer's lock) runs under
/// that hold: a second `flock` of the file on a descriptor of its own would
/// wait on the first forever. Unlike `held_state_locks` this changes what
/// runs, so release builds keep it too. It is kept per thread, so another
/// thread of this process still takes the `flock` and waits its turn.
mod held_manifest_locks {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::thread::ThreadId;

    static HELD: Mutex<Vec<(ThreadId, PathBuf)>> = Mutex::new(Vec::new());

    /// The lock file's path with its directory resolved, so two spellings
    /// of one store name one lock. The directory exists by the time a lock
    /// is looked up or taken.
    fn identity(path: &Path) -> PathBuf {
        match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => std::fs::canonicalize(dir)
                .map(|dir| dir.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        }
    }

    fn held() -> std::sync::MutexGuard<'static, Vec<(ThreadId, PathBuf)>> {
        HELD.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks `path` as held by the current thread until dropped.
    pub(super) struct Held {
        entry: (ThreadId, PathBuf),
    }

    pub(super) fn hold(path: &Path) -> Held {
        let entry = (std::thread::current().id(), identity(path));
        held().push(entry.clone());
        Held { entry }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            let mut entries = held();
            if let Some(i) = entries.iter().position(|e| *e == self.entry) {
                entries.swap_remove(i);
            }
        }
    }

    pub(super) fn held_by_this_thread(path: &Path) -> bool {
        let entry = (std::thread::current().id(), identity(path));
        held().contains(&entry)
    }
}

/// A lock another koto command still held when a bounded wait for it
/// ended: the lock file, who its stamp says holds it, and how long the
/// waiter waited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHeld {
    pub path: PathBuf,
    pub holder: Option<crate::lock_holder::Holder>,
    pub waited: std::time::Duration,
}

impl std::fmt::Display for LockHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another koto command{} holds {}, and it was still held after {:.1} seconds",
            self.holder
                .as_ref()
                .map(crate::lock_holder::Holder::parenthesis)
                .unwrap_or_default(),
            self.path.display(),
            self.waited.as_secs_f64()
        )
    }
}

/// A session's manifest lock, held until dropped: the `flock` and this
/// thread's record of it, or neither when this thread already held the lock
/// and the hold is the outer one's.
struct ManifestLock {
    _held: Option<held_manifest_locks::Held>,
    #[cfg(unix)]
    file: Option<fs::File>,
}

#[cfg(unix)]
impl Drop for ManifestLock {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            // Clear the stamp before letting go, so a waiter that reads it
            // after the next holder takes the lock, and before that holder
            // stamps, finds no holder rather than this one.
            let _ = file.set_len(0);
            LocalBackend::release_flock(file);
        }
    }
}

impl ManifestLock {
    /// The hold of a lock this thread already holds.
    fn nested() -> Self {
        ManifestLock {
            _held: None,
            #[cfg(unix)]
            file: None,
        }
    }
}

/// Record `header`'s session id as the one this process first read of the
/// log at `path` (`crate::session::id_check`). Only the first read counts.
fn note_id_read(path: &Path, header: &StateFileHeader) {
    crate::session::id_check::note_id(path, &header.session_id);
}

/// Derive a repo-id from a working directory path.
///
/// Canonicalizes the path, hashes with SHA-256, and returns the first
/// 16 hex characters. Two paths that resolve to the same canonical
/// location produce the same repo-id.
pub(crate) fn repo_id(working_dir: &Path) -> anyhow::Result<String> {
    let canonical = fs::canonicalize(working_dir)
        .map_err(|e| anyhow::anyhow!("failed to canonicalize {}: {}", working_dir.display(), e))?;
    let hash = sha256_hex(canonical.to_string_lossy().as_bytes());
    Ok(hash[..16].to_string())
}

/// Derive the remote prefix of a workspace that may not exist on this
/// machine; defined beside the dashboard's read of a session's import record.
pub(crate) use koto_session_reader::session::local::prefix_for_workspace;

/// Rename a session's state file inside `dir` from the `from` identity to
/// the `to` identity.
///
/// A session directory and the state file it holds carry the same name
/// (`<id>/koto-<id>.state.jsonl`), so renaming the directory alone leaves a
/// session that `exists()` and `list()` both look straight past. Every caller
/// that renames a session directory has to follow with this.
pub(crate) fn rename_state_file(dir: &Path, from: &str, to: &str) -> anyhow::Result<()> {
    let old_state = dir.join(state_file_name(from));
    let new_state = dir.join(state_file_name(to));
    fs::rename(&old_state, &new_state).with_context(|| {
        format!(
            "failed to rename state file {} -> {}",
            old_state.display(),
            new_state.display()
        )
    })
}

/// Rewrite the `workflow` and `parent_workflow` fields of the header line in
/// `dir`'s state file so they agree with the session's new identity `to`.
///
/// `parent_workflow` is derived from the name rather than carried over,
/// because a session's parent is the dotted prefix of its own id: renaming
/// `a.b` to `c.b` moves it under `c`. A new name with no dot has no parent.
///
/// Fails when the header cannot be read. Callers that only rename live
/// sessions (`relocate`) treat that as fatal; callers that may be handed an
/// already-corrupt state file (recovery) decide for themselves.
pub(crate) fn rewrite_header_identity(dir: &Path, to: &str) -> anyhow::Result<()> {
    rewrite_header_identity_within(dir, to, persistence::LOG_REPLACE_LOCK_WAIT)
}

/// [`rewrite_header_identity`] with the lock wait bounded by `wait`. The
/// read and the replacement happen under the log's append lock, so an append
/// can't land between them and be overwritten (koto#239); a lock still held
/// once `wait` has passed is [`persistence::StateLogBusy`], with nothing
/// written.
pub(crate) fn rewrite_header_identity_within(
    dir: &Path,
    to: &str,
    wait: std::time::Duration,
) -> anyhow::Result<()> {
    let state = dir.join(state_file_name(to));

    persistence::with_log_replace_lock(&state, wait, || {
        let mut header = persistence::read_header(&state)
            .with_context(|| format!("failed to read header from {}", state.display()))?;

        header.workflow = to.to_string();
        header.parent_workflow = to.rsplit_once('.').map(|(parent, _)| parent.to_string());

        // Read the entire file, replace the first line, write it back.
        let content = fs::read_to_string(&state)
            .with_context(|| format!("failed to read state file {}", state.display()))?;
        let mut lines: Vec<&str> = content.lines().collect();

        let new_header_line =
            serde_json::to_string(&header).expect("StateFileHeader serialize is infallible");

        if lines.is_empty() {
            anyhow::bail!("state file {} is empty", state.display());
        }
        lines[0] = &new_header_line;

        let new_content = lines.join("\n") + "\n";
        persistence::replace_log_bytes(&state, new_content.as_bytes())
            .with_context(|| format!("failed to write updated state file {}", state.display()))
    })
}

/// Directory that holds old-layout sessions whose name was already taken
/// at the flat level when migration ran.
///
/// Dot-prefixed on purpose: `list()` only reports a directory that holds a
/// state file at `<dir>/<state_file_name(dir_name)>`, and this container
/// holds per-repo subdirectories rather than a state file, so it never
/// surfaces as a session.
///
/// Quarantine is a holding pen, not a destination:
/// [`crate::session::recover`] walks this tree and moves what it finds back
/// into the flat namespace under a name that no longer collides.
pub(crate) const MIGRATION_CONFLICT_DIR: &str = ".migration-conflicts";

/// Pick a free path for a quarantined session under `dir`.
///
/// Returns `dir/<name>` when nothing is there, otherwise `dir/<name>.1`,
/// `dir/<name>.2`, and so on. Quarantine moves data the user may still
/// need, so it never writes over an existing entry.
fn quarantine_destination(dir: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let first = dir.join(name);
    if !first.exists() {
        return Some(first);
    }
    for n in 1..1000u32 {
        let mut candidate = name.to_os_string();
        candidate.push(format!(".{n}"));
        let path = dir.join(candidate);
        if !path.exists() {
            return Some(path);
        }
    }
    None
}

/// Migrate sessions from the old per-repo layout to the flat layout.
///
/// The old layout placed sessions under `base/<repo-id>/` where `<repo-id>`
/// was exactly 16 lowercase hexadecimal characters. This function detects
/// such subdirectories and moves their contents up one level to `base/`.
///
/// When the flat level already holds a session of the same name, the
/// old-layout copy is moved -- never deleted -- to
/// `base/.migration-conflicts/<repo-id>/<name>/`, and the notice names that
/// destination. Moving it is what lets the old-layout directory drain so
/// the trailing `remove_dir` succeeds; leaving it in place kept the
/// directory alive and reprinted the same notice on every invocation.
///
/// Quarantining a session takes it out of the flat namespace, so the run
/// closes with one line pointing at `koto session recover`, which is what
/// puts those sessions back within reach.
fn migrate_if_needed(base: &Path) {
    let entries = match fs::read_dir(base) {
        Ok(e) => e,
        Err(_) => return,
    };

    let mut quarantined_count = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = match entry.file_name().into_string() {
            Ok(n) => n,
            Err(_) => continue,
        };
        // Detect old-layout dirs: exactly 16 lowercase hex characters.
        if name.len() != 16
            || !name
                .chars()
                .all(|c: char| c.is_ascii_digit() || matches!(c, 'a'..='f'))
        {
            continue;
        }

        let old_dir = path;
        let sessions = match fs::read_dir(&old_dir) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let mut migrated_count = 0usize;
        for session_entry in sessions.flatten() {
            let session_name = session_entry.file_name();
            let dest = base.join(&session_name);
            if dest.exists() {
                let quarantine_dir = base.join(MIGRATION_CONFLICT_DIR).join(&name);
                if let Err(e) = fs::create_dir_all(&quarantine_dir) {
                    eprintln!(
                        "koto: migration conflict {}: session already exists at {}, and the quarantine directory {} could not be created: {}",
                        session_name.to_string_lossy(),
                        dest.display(),
                        quarantine_dir.display(),
                        e
                    );
                    continue;
                }
                let Some(quarantined) = quarantine_destination(&quarantine_dir, &session_name)
                else {
                    eprintln!(
                        "koto: migration conflict {}: session already exists at {}, and no free name was left under {}",
                        session_name.to_string_lossy(),
                        dest.display(),
                        quarantine_dir.display()
                    );
                    continue;
                };
                match fs::rename(session_entry.path(), &quarantined) {
                    Ok(()) => {
                        quarantined_count += 1;
                        eprintln!(
                            "koto: migration conflict {}: session already exists at {}; the old-layout copy was moved to {}",
                            session_name.to_string_lossy(),
                            dest.display(),
                            quarantined.display()
                        )
                    }
                    Err(e) => eprintln!(
                        "koto: migration conflict {}: session already exists at {}, and the old-layout copy could not be moved to {}: {}",
                        session_name.to_string_lossy(),
                        dest.display(),
                        quarantined.display(),
                        e
                    ),
                }
            } else {
                match fs::rename(session_entry.path(), &dest) {
                    Ok(()) => migrated_count += 1,
                    Err(e) => {
                        eprintln!(
                            "koto: migration error moving {}: {}",
                            session_name.to_string_lossy(),
                            e
                        );
                    }
                }
            }
        }

        if migrated_count > 0 {
            eprintln!(
                "koto: migrated sessions from {} to {}",
                old_dir.display(),
                base.display()
            );
        }
        let _ = fs::remove_dir(&old_dir);
    }

    if quarantined_count > 0 {
        eprintln!(
            "koto: {} session(s) were moved aside as name collisions and are not listed; \
             run `koto session recover` to see them",
            quarantined_count
        );
    }
}

/// Atomically move `src` to `dst` with "fail if destination exists"
/// semantics.
///
/// The platform code lives in [`crate::engine::atomic_fs`] because the
/// request store needs the identical primitive and the engine must not
/// reach into the session layer. This wrapper only maps the neutral
/// error into the session vocabulary: a pre-existing destination
/// becomes `SessionError::Collision` so callers can distinguish races
/// from other I/O failures without inspecting the underlying
/// `io::Error`.
fn atomic_create_rename(src: &Path, dst: &Path) -> Result<(), SessionError> {
    use crate::engine::atomic_fs::AtomicCreateError;

    crate::engine::atomic_fs::atomic_create_rename(src, dst).map_err(|e| match e {
        AtomicCreateError::Collision => SessionError::Collision,
        AtomicCreateError::Io(e) => SessionError::from(e),
    })
}

/// Ensure the koto root above `base_dir` exists with mode 0700.
///
/// The root is the one `KOTO_HOME` sets when `base_dir` lies under it, and
/// otherwise the nearest ancestor named `.koto` (`~/.koto` by default).
/// Creates all intermediate directories if needed, and sets restrictive
/// permissions on the root when it creates it.
pub(crate) fn ensure_koto_root(base_dir: &Path) -> anyhow::Result<()> {
    let koto_dir = crate::koto_home::koto_home_override()
        .filter(|root| base_dir.starts_with(root))
        .or_else(|| {
            base_dir
                .ancestors()
                .find(|p| p.file_name().is_some_and(|n| n == ".koto"))
                .map(Path::to_path_buf)
        });

    if let Some(koto_path) = koto_dir {
        crate::koto_home::ensure_private_root(&koto_path)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    /// Joins in the store's files that are right as they are: a context key
    /// and a file's name under it, a key whose two names the function checks
    /// just above, and koto's own probe folder, a constant and no session's
    /// name.
    const KNOWN_JOINS: &[&str] = &[
        "format!(\"{}/{PROBE_FOLDER}/decisions-{}\", self.prefix, &nonce[..16])",
        "format!(\"{key}/{name}\")",
        "format!(\n            \"{anchor_prefix}/{anchor}/ctx/{}/{}/{workflow}\"",
    ];

    use super::*;
    use tempfile::TempDir;

    /// An identity rewrite meeting a held append lock reports the log busy
    /// and leaves it as it was; once the lock is free it goes through
    /// (koto#239).
    #[cfg(unix)]
    #[test]
    fn an_identity_rewrite_under_a_held_append_lock_is_busy() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("b");
        fs::create_dir_all(&dir).unwrap();
        let state = dir.join(state_file_name("b"));
        fs::write(
            &state,
            "{\"schema_version\":1,\"workflow\":\"a\",\"template_hash\":\"abc\",\"created_at\":\"2025-01-01T00:00:00Z\"}\n",
        )
        .unwrap();
        let before = fs::read(&state).unwrap();
        let held = persistence::hold_append_lock(&state);
        let err = rewrite_header_identity_within(&dir, "b", std::time::Duration::from_millis(200))
            .unwrap_err();
        assert!(persistence::state_log_busy(&err).is_some(), "{err:#}");
        assert_eq!(fs::read(&state).unwrap(), before);
        drop(held);
        rewrite_header_identity_within(&dir, "b", std::time::Duration::from_millis(200)).unwrap();
        assert_eq!(persistence::read_header(&state).unwrap().workflow, "b");
    }

    fn context_added(key: &str, content: &[u8]) -> EventPayload {
        EventPayload::ContextAdded {
            key: key.to_string(),
            hash: crate::cache::sha256_hex(content),
            size: content.len() as u64,
            writer: Some(crate::session::context_log::WRITER_AGENT.to_string()),
        }
    }

    /// `context add` on a session whose log lock another process holds past
    /// the wait is busy, retryably, and stores nothing: the store write runs
    /// only once the lock is held (koto#728).
    #[cfg(unix)]
    #[test]
    fn a_context_add_under_a_held_append_lock_is_busy_and_stores_nothing() {
        use crate::session::context::ContextStore;
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "s", "2025-01-01T00:00:00Z");
        let backend = test_backend(tmp.path());
        let state = backend.state_path("s");
        let before = fs::read(&state).unwrap();
        let event = context_added("k", b"v");

        let holder =
            persistence::hold_append_lock_for(&state, std::time::Duration::from_millis(600));
        let mut wrote = false;
        let err = backend
            .add_context_locked_within(
                "s",
                &mut || {
                    wrote = true;
                    backend.add_confirmed("s", "k", b"v", "agent")
                },
                &event,
                "2025-01-01T00:00:01Z",
                std::time::Duration::from_millis(100),
            )
            .unwrap_err();
        holder.join().unwrap();
        assert!(persistence::state_log_busy(&err).is_some(), "{err:#}");
        assert!(err.to_string().contains("run the command again"), "{err}");
        assert!(!wrote);
        assert!(!backend.ctx_exists("s", "k"));
        assert_eq!(fs::read(&state).unwrap(), before);

        // Once the lock is free, the same add stores the content and logs it.
        backend
            .add_context_locked_within(
                "s",
                &mut || backend.add_confirmed("s", "k", b"v", "agent"),
                &event,
                "2025-01-01T00:00:01Z",
                std::time::Duration::from_millis(100),
            )
            .unwrap();
        assert!(backend.ctx_exists("s", "k"));
        let (_, events) = backend.read_events("s").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "context_added");
    }

    /// A session with no directory fails at the header read with no lock to
    /// take, and the add creates nothing: no directory, no sidecar, no
    /// stored content.
    #[test]
    fn a_context_add_on_a_missing_session_creates_nothing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let mut wrote = false;
        backend
            .add_context_locked(
                "gone",
                &mut || {
                    wrote = true;
                    Ok(())
                },
                &context_added("k", b"v"),
                "2025-01-01T00:00:01Z",
            )
            .unwrap_err();
        assert!(!wrote);
        assert!(!tmp.path().join("gone").exists());
    }

    /// `add_as` takes the manifest lock before it writes anything: while
    /// another descriptor holds the lock, the content file isn't there yet.
    #[cfg(unix)]
    #[test]
    fn add_as_takes_the_manifest_lock_before_it_writes_the_content_file() {
        use std::os::unix::io::AsRawFd;
        use std::sync::Arc;
        let tmp = TempDir::new().unwrap();
        let backend = Arc::new(test_backend(tmp.path()));
        fs::create_dir_all(backend.ctx_dir("s")).unwrap();
        let held = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(backend.manifest_lock_path("s"))
            .unwrap();
        // SAFETY: the fd belongs to `held`, which outlives the call.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);

        let writer = Arc::clone(&backend);
        let add = std::thread::spawn(move || writer.add_as("s", "k.md", b"v", None));
        std::thread::sleep(std::time::Duration::from_millis(200));
        let written_early = backend.content_path("s", "k.md").exists();
        drop(held);
        add.join().unwrap().unwrap();

        assert!(
            !written_early,
            "the content file was written before the manifest lock was held"
        );
        assert_eq!(fs::read(backend.content_path("s", "k.md")).unwrap(), b"v");
    }

    /// A context write inside a manifest lock its own thread holds runs
    /// under that hold instead of waiting on it forever.
    #[test]
    fn a_context_add_under_its_own_manifest_lock_does_not_wait_on_itself() {
        use std::sync::{mpsc, Arc};
        let tmp = TempDir::new().unwrap();
        let backend = Arc::new(test_backend(tmp.path()));
        fs::create_dir_all(tmp.path().join("s")).unwrap();

        let (done, finished) = mpsc::channel();
        let writer = Arc::clone(&backend);
        let nested = std::thread::spawn(move || {
            let out = writer.with_manifest_lock("s", || writer.add_as("s", "k.md", b"v", None));
            let _ = done.send(out);
        });
        match finished.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(out) => out.unwrap(),
            Err(_) => panic!("a context add under its own manifest lock waited on itself"),
        }
        nested.join().unwrap();
        assert_eq!(fs::read(backend.content_path("s", "k.md")).unwrap(), b"v");
        let manifest = backend.read_manifest("s").unwrap();
        assert!(manifest.keys.contains_key("k.md"));
    }

    /// A bounded manifest update gives up once its wait has passed while
    /// another descriptor holds the lock, changing nothing, and runs at once
    /// under a hold of its own thread's.
    #[cfg(unix)]
    #[test]
    fn a_bounded_manifest_update_gives_up_on_a_lock_held_elsewhere() {
        use std::os::unix::io::AsRawFd;
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("s")).unwrap();
        backend.add_as("s", "k.md", b"v", None).unwrap();
        let held = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(backend.manifest_lock_path("s"))
            .unwrap();
        // SAFETY: the fd belongs to `held`, which outlives the call.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);

        let wait = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        let updated = backend
            .update_manifest_locked_within("s", wait, |m| {
                m.keys.remove("k.md");
            })
            .unwrap();
        assert!(
            !updated,
            "the update ran while another descriptor held the lock"
        );
        assert!(started.elapsed() >= wait);
        assert!(backend
            .read_manifest("s")
            .unwrap()
            .keys
            .contains_key("k.md"));
        drop(held);

        let nested = backend
            .with_manifest_lock("s", || {
                backend.update_manifest_locked_within("s", wait, |m| {
                    m.keys.remove("k.md");
                })
            })
            .unwrap();
        assert!(nested, "the update didn't run under its own thread's hold");
        assert!(!backend
            .read_manifest("s")
            .unwrap()
            .keys
            .contains_key("k.md"));
    }

    /// Helper: create a LocalBackend using a temp directory as base.
    fn test_backend(dir: &Path) -> LocalBackend {
        LocalBackend::with_base_dir(dir.to_path_buf())
    }

    /// Helper: write a minimal state file header into a session directory.
    fn write_state_file(base_dir: &Path, id: &str, created_at: &str) {
        let session_dir = base_dir.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: created_at.to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();
    }

    /// Helper: write a state file header with an explicit
    /// `template_source_dir`, for `template_source_status` tests.
    fn write_state_file_with_template_source_dir(
        base_dir: &Path,
        id: &str,
        template_source_dir: Option<PathBuf>,
    ) {
        let session_dir = base_dir.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();
    }

    // -- scenario 1: create session directory --

    #[test]
    fn create_makes_directory() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let path = backend.create("myworkflow").unwrap();
        assert!(path.is_dir());
        assert_eq!(path, tmp.path().join("myworkflow"));
    }

    #[test]
    fn create_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let p1 = backend.create("wf").unwrap();
        let p2 = backend.create("wf").unwrap();
        assert_eq!(p1, p2);
        assert!(p1.is_dir());
    }

    // -- scenario 2: validation rejects invalid IDs --

    #[test]
    fn create_rejects_invalid_id() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(backend.create("1bad").is_err());
        assert!(backend.create(".hidden").is_err());
        assert!(backend.create("..").is_err());
        assert!(backend.create("a/b").is_err());
        assert!(backend.create("").is_err());
    }

    /// Every function that takes a session's name, given one that isn't,
    /// fails or finds nothing, and leaves the disk as it was.
    #[test]
    fn a_name_that_isnt_a_sessions_reads_and_writes_nothing() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        fs::create_dir_all(&base).unwrap();
        let backend = test_backend(&base);
        write_state_file(&base, "real", "2026-01-01T00:00:00Z");
        let log = fs::read(base.join("real/koto-real.state.jsonl")).unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(outside.join("ctx")).unwrap();
        // A log and a manifest where each name would lead.
        fs::write(tmp.path().join("koto-...state.jsonl"), &log).unwrap();
        fs::write(outside.join("koto-o.state.jsonl"), &log).unwrap();
        fs::create_dir_all(tmp.path().join("ctx")).unwrap();
        for dir in [tmp.path(), &outside] {
            fs::write(dir.join("ctx/manifest.json"), b"{\"keys\":{}}").unwrap();
            fs::write(dir.join("ctx/k"), b"v").unwrap();
        }
        let all = || {
            let mut out: Vec<PathBuf> = Vec::new();
            let mut left = vec![tmp.path().to_path_buf()];
            while let Some(d) = left.pop() {
                for e in fs::read_dir(d).unwrap().flatten() {
                    if e.path().is_dir() {
                        left.push(e.path());
                    }
                    out.push(e.path());
                }
            }
            out.sort();
            out
        };
        let before = all();
        let header = backend.read_header("real").unwrap();
        let payload = EventPayload::WorkflowCancelled {
            state: "s".into(),
            reason: "r".into(),
            replaced_by: None,
            replaced_by_session_id: None,
        };
        for bad in [
            "..",
            ".",
            "",
            outside.to_str().unwrap(),
            "../outside",
            "a b",
        ] {
            assert!(!backend.exists(bad), "{bad:?}");
            assert!(backend.create(bad).is_err(), "{bad:?}");
            assert!(backend.cleanup(bad).is_err(), "{bad:?}");
            assert!(backend.remove_dir(bad).is_err(), "{bad:?}");
            assert!(backend.append_header(bad, &header).is_err(), "{bad:?}");
            assert!(
                backend
                    .append_event(bad, &payload, "2026-01-01T00:00:00Z")
                    .is_err(),
                "{bad:?}"
            );
            assert!(backend.read_events(bad).is_err(), "{bad:?}");
            assert!(backend.read_header(bad).is_err(), "{bad:?}");
            assert!(backend.lock_state_file(bad).is_err(), "{bad:?}");
            assert!(backend.add(bad, "k", b"x").is_err(), "{bad:?}");
            assert!(backend.get(bad, "k").is_err(), "{bad:?}");
            assert!(backend.remove(bad, "k").is_err(), "{bad:?}");
            assert!(!backend.ctx_exists(bad, "k"), "{bad:?}");
            assert!(backend.meta(bad, "k").is_none(), "{bad:?}");
            assert!(
                backend.list_keys(bad, None).map_or(true, |k| k.is_empty()),
                "{bad:?}"
            );
            assert_eq!(all(), before, "{bad:?}");
        }
    }

    /// The store's files make a session's path or object name only through
    /// the functions that check the name. A line that joins one itself is
    /// what a new function would add, so it fails here.
    #[test]
    fn no_store_function_joins_a_session_name_itself() {
        let sources = [
            ("local.rs", include_str!("local.rs")),
            ("cloud.rs", include_str!("cloud.rs")),
            ("sync.rs", include_str!("sync.rs")),
        ];
        let joined = regex::Regex::new(
            r#"base_dir(\(\))?\s*\.join\((&?)(id|name|session|sid|child|parent)\)|format!\(\s*"\{(\w*)\}/\{(\w*)\}[/"]"#,
        )
        .unwrap();
        for (file, text) in sources {
            let code = ["\n#[cfg(test)]\nmod ", "\n#[cfg(test)]\npub(crate) mod "]
                .iter()
                .filter_map(|m| text.find(m))
                .min()
                .map_or(text, |end| &text[..end]);
            for found in joined.find_iter(code) {
                let from = code[..found.start()].rfind('\n').map_or(0, |i| i + 1);
                let line = code[..from].matches('\n').count() + 1;
                // The statement the match is in.
                let rest = &code[found.start()..];
                let said = &rest[..rest.find(';').unwrap_or(rest.len()).min(400)];
                assert!(
                    said.contains("session_part(")
                        || KNOWN_JOINS.iter().any(|k| said.starts_with(k)),
                    "src/session/{file}:{line} puts a name in a path or an object's name itself; \
                     use session_folder or session_part: {said}"
                );
            }
        }
    }

    // -- scenario 3: validation accepts valid IDs --

    #[test]
    fn create_accepts_valid_ids() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(backend.create("alpha").is_ok());
        assert!(backend.create("my-workflow").is_ok());
        assert!(backend.create("v2.1").is_ok());
        assert!(backend.create("test_run").is_ok());
        assert!(backend.create("A").is_ok());
    }

    // -- scenario 4: repo_id stability and format --

    #[test]
    fn repo_id_produces_16_hex_chars() {
        let tmp = TempDir::new().unwrap();
        let id = repo_id(tmp.path()).unwrap();
        assert_eq!(id.len(), 16);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn repo_id_is_stable() {
        let tmp = TempDir::new().unwrap();
        let id1 = repo_id(tmp.path()).unwrap();
        let id2 = repo_id(tmp.path()).unwrap();
        assert_eq!(id1, id2);
    }

    #[test]
    fn repo_id_differs_for_different_dirs() {
        let tmp1 = TempDir::new().unwrap();
        let tmp2 = TempDir::new().unwrap();
        let id1 = repo_id(tmp1.path()).unwrap();
        let id2 = repo_id(tmp2.path()).unwrap();
        assert_ne!(id1, id2);
    }

    #[test]
    fn repo_id_fails_for_nonexistent_dir() {
        let result = repo_id(Path::new("/nonexistent/path/that/does/not/exist"));
        assert!(result.is_err());
    }

    // -- prefix_for_workspace: repo_id where the path resolves, the literal
    // path's hash where it doesn't --

    #[test]
    fn prefix_for_workspace_equals_repo_id_for_an_existing_dir() {
        let tmp = TempDir::new().unwrap();
        let checkout = tmp.path().join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        assert_eq!(
            prefix_for_workspace(&checkout).unwrap(),
            repo_id(&checkout).unwrap()
        );
        // A spelling that canonicalizes to the same directory agrees too.
        let dotted = tmp.path().join("checkout").join(".");
        assert_eq!(
            prefix_for_workspace(&dotted).unwrap(),
            repo_id(&checkout).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn prefix_for_workspace_follows_a_symlink_like_repo_id() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            prefix_for_workspace(&link).unwrap(),
            repo_id(&real).unwrap()
        );
    }

    #[test]
    fn prefix_for_workspace_hashes_the_literal_path_when_it_does_not_resolve() {
        let path = Path::new("/srv/elsewhere/ws-a");
        assert!(!path.exists());
        let expected = &sha256_hex(b"/srv/elsewhere/ws-a")[..16];
        assert_eq!(prefix_for_workspace(path).unwrap(), expected);
    }

    #[test]
    fn prefix_for_workspace_refuses_a_relative_path() {
        let err = prefix_for_workspace(Path::new("ws-a")).unwrap_err();
        assert!(err.to_string().contains("must be absolute"), "{err}");
    }

    // -- scenario 5: exists checks for state file --

    #[test]
    fn exists_false_when_no_directory() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(!backend.exists("nosuch"));
    }

    #[test]
    fn exists_false_when_directory_but_no_state_file() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        backend.create("empty").unwrap();
        assert!(!backend.exists("empty"));
    }

    #[test]
    fn exists_true_when_state_file_present() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file(tmp.path(), "present", "2026-01-01T00:00:00Z");
        assert!(backend.exists("present"));
    }

    // -- scenario 6: cleanup removes directory --

    #[test]
    fn cleanup_removes_session_directory() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file(tmp.path(), "doomed", "2026-01-01T00:00:00Z");
        assert!(tmp.path().join("doomed").exists());

        backend.cleanup("doomed").unwrap();
        assert!(!tmp.path().join("doomed").exists());
    }

    // -- scenario 7: cleanup idempotent on missing --

    #[test]
    fn cleanup_idempotent_on_missing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        // Should not error even though "ghost" was never created.
        assert!(backend.cleanup("ghost").is_ok());
    }

    // -- scenario 8: list returns sessions with metadata --

    #[test]
    fn count_unreadable_counts_corrupt_headers_only() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Two readable sessions.
        write_state_file(tmp.path(), "good-a", "2026-01-01T00:00:00Z");
        write_state_file(tmp.path(), "good-b", "2026-01-02T00:00:00Z");

        // One session whose header does not parse.
        let corrupt_dir = tmp.path().join("corrupt");
        fs::create_dir_all(&corrupt_dir).unwrap();
        fs::write(
            corrupt_dir.join(state_file_name("corrupt")),
            "not valid json header\n",
        )
        .unwrap();

        assert_eq!(
            backend.count_unreadable(),
            1,
            "only the corrupt session should be counted"
        );
        // The readable sessions are still listed; the corrupt one is not.
        assert_eq!(backend.list().unwrap().len(), 2);
    }

    #[test]
    fn list_returns_sessions_with_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        write_state_file(tmp.path(), "beta", "2026-02-01T00:00:00Z");
        write_state_file(tmp.path(), "alpha", "2026-01-01T00:00:00Z");

        let sessions = backend.list().unwrap();
        assert_eq!(sessions.len(), 2);
        // Sorted by id
        assert_eq!(sessions[0].id, "alpha");
        assert_eq!(sessions[0].created_at, "2026-01-01T00:00:00Z");
        assert_eq!(sessions[1].id, "beta");
        assert_eq!(sessions[1].created_at, "2026-02-01T00:00:00Z");
    }

    #[test]
    fn list_reports_none_when_no_template_source_dir_recorded() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        write_state_file_with_template_source_dir(tmp.path(), "no-source", None);

        let sessions = backend.list().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].template_source_status, None);
    }

    /// `list()` carries the recorded `template_source_dir` and leaves the
    /// check of it to `koto session list`, which prints it: a walk of the
    /// whole store stats no template directory (koto#938). The check
    /// itself is covered through the command in
    /// `tests/stale_template_source_dir_cli_test.rs`.
    #[test]
    fn list_carries_the_template_source_dir_without_checking_it() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        let source_dir = tmp.path().join("template-source");
        fs::create_dir_all(&source_dir).unwrap();
        write_state_file_with_template_source_dir(
            tmp.path(),
            "has-source",
            Some(source_dir.clone()),
        );
        let missing_dir = tmp.path().join("does-not-exist");
        write_state_file_with_template_source_dir(
            tmp.path(),
            "missing-source",
            Some(missing_dir.clone()),
        );

        let sessions = backend.list().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "has-source");
        assert_eq!(sessions[0].template_source_dir, Some(source_dir));
        assert_eq!(sessions[1].template_source_dir, Some(missing_dir));
        assert!(sessions.iter().all(|s| s.template_source_status.is_none()));
    }

    // -- scenario 9: list skips directories without state files --

    #[test]
    fn list_skips_directories_without_state_files() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Create a directory without a state file
        fs::create_dir_all(tmp.path().join("orphan")).unwrap();

        // Create a proper session
        write_state_file(tmp.path(), "valid", "2026-01-01T00:00:00Z");

        let sessions = backend.list().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "valid");
    }

    #[test]
    fn list_returns_empty_when_base_dir_missing() {
        let backend = LocalBackend::with_base_dir(PathBuf::from("/tmp/nonexistent-koto-test-dir"));
        let sessions = backend.list().unwrap();
        assert!(sessions.is_empty());
    }

    #[test]
    fn list_skips_files_in_base_dir() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Write a regular file (not a directory) in the base dir
        fs::write(tmp.path().join("stray-file.txt"), "hello").unwrap();

        write_state_file(tmp.path(), "real", "2026-01-01T00:00:00Z");

        let sessions = backend.list().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "real");
    }

    // -- session_dir --

    #[test]
    fn a_recorded_name_is_one_part_in_the_characters_koto_uses() {
        let dir = Path::new("/store");
        let at = |name: &str| LocalBackend::recorded_path("s", "session_id", dir, name);
        for good in [
            "n",
            "parent.child",
            "n~2",
            "N_r1",
            "0a1b2c3d-0000-4000-8000-000000000000",
            "koto-0a1b.json",
        ] {
            assert_eq!(at(good).unwrap(), dir.join(good));
        }
        for bad in [
            "",
            ".",
            "..",
            "/etc",
            "../up",
            "n/ctx/evil",
            "a/",
            ".hidden",
            "a\\b",
            "a b",
        ] {
            let e = at(bad).unwrap_err();
            assert_eq!(e.name, bad);
            let said = e.to_string();
            assert!(
                said.contains("session 's'") && said.contains("session_id"),
                "{said}"
            );
            assert!(said.contains("start a new one for the work"), "{said}");
            assert!(
                !said.contains("--keep") && !said.contains("replace"),
                "{said}"
            );
        }
    }

    #[test]
    fn session_dir_returns_correct_path() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let dir = backend.session_dir("myworkflow");
        assert_eq!(dir, tmp.path().join("myworkflow"));
    }

    // -- state_file_name --

    #[test]
    fn state_file_name_format() {
        assert_eq!(state_file_name("hello"), "koto-hello.state.jsonl");
        assert_eq!(
            state_file_name("my-workflow"),
            "koto-my-workflow.state.jsonl"
        );
    }

    // ===== ContextStore tests =====

    // -- scenario-1: add/get round-trip --

    #[test]
    fn ctx_add_get_round_trip() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        let content = b"hello context";
        backend.add("sess", "scope.md", content).unwrap();

        let retrieved = backend.get("sess", "scope.md").unwrap();
        assert_eq!(retrieved, content);
    }

    #[test]
    fn ctx_add_overwrites_existing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"v1").unwrap();
        backend.add("sess", "scope.md", b"v2").unwrap();

        let retrieved = backend.get("sess", "scope.md").unwrap();
        assert_eq!(retrieved, b"v2");
    }

    // -- scenario-8: hierarchical key creates directory structure --

    #[test]
    fn ctx_hierarchical_key_creates_dirs() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        let content = b"deep content";
        backend
            .add("sess", "research/r1/lead-cli-ux.md", content)
            .unwrap();

        // Verify directory structure was created.
        assert!(tmp
            .path()
            .join("sess/ctx/research/r1/lead-cli-ux.md")
            .exists());
        assert!(tmp.path().join("sess/ctx/research/r1").is_dir());

        let retrieved = backend.get("sess", "research/r1/lead-cli-ux.md").unwrap();
        assert_eq!(retrieved, content);
    }

    // -- ctx_exists --

    #[test]
    fn ctx_exists_true_when_present() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"data").unwrap();
        assert!(backend.ctx_exists("sess", "scope.md"));
    }

    #[test]
    fn ctx_exists_false_when_missing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(!backend.ctx_exists("sess", "missing.md"));
    }

    #[test]
    fn ctx_exists_false_for_invalid_key() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(!backend.ctx_exists("sess", "../escape"));
    }

    // -- remove --

    #[test]
    fn ctx_remove_deletes_content_and_manifest_entry() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"data").unwrap();
        assert!(backend.ctx_exists("sess", "scope.md"));

        backend.remove("sess", "scope.md").unwrap();
        assert!(!backend.ctx_exists("sess", "scope.md"));

        // Manifest should no longer list the key.
        let keys = backend.list_keys("sess", None).unwrap();
        assert!(keys.is_empty());
    }

    #[test]
    fn ctx_remove_idempotent_on_missing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        // No ctx dir at all -- should not error.
        assert!(backend.remove("sess", "scope.md").is_ok());
    }

    // -- list_keys --

    #[test]
    fn ctx_list_keys_returns_all_sorted() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "beta.md", b"b").unwrap();
        backend.add("sess", "alpha.md", b"a").unwrap();
        backend.add("sess", "research/r1/lead.md", b"r").unwrap();

        let keys = backend.list_keys("sess", None).unwrap();
        assert_eq!(keys, vec!["alpha.md", "beta.md", "research/r1/lead.md"]);
    }

    #[test]
    fn ctx_list_keys_with_prefix() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"s").unwrap();
        backend.add("sess", "research/r1/a.md", b"a").unwrap();
        backend.add("sess", "research/r1/b.md", b"b").unwrap();

        let keys = backend.list_keys("sess", Some("research/")).unwrap();
        assert_eq!(keys, vec!["research/r1/a.md", "research/r1/b.md"]);
    }

    #[test]
    fn ctx_list_keys_empty_when_no_manifest() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let keys = backend.list_keys("sess", None).unwrap();
        assert!(keys.is_empty());
    }

    // -- manifest integrity --

    #[test]
    fn ctx_manifest_tracks_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        let content = b"hello world";
        backend.add("sess", "scope.md", content).unwrap();

        let manifest = backend.read_manifest("sess").unwrap();
        let meta = manifest.keys.get("scope.md").expect("key should exist");
        assert_eq!(meta.size, content.len() as u64);
        assert_eq!(meta.hash, sha256_hex(content));
        assert!(!meta.created_at.is_empty());
    }

    // -- scenario-9: key validation rejects path traversal --

    #[test]
    fn ctx_add_rejects_path_traversal() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        assert!(backend.add("sess", "../escape.md", b"x").is_err());
        assert!(backend.add("sess", "foo/../../etc/passwd", b"x").is_err());
        assert!(backend.add("sess", "./current.md", b"x").is_err());
    }

    // -- scenario-10: key exceeding 255 chars rejected --

    #[test]
    fn ctx_add_rejects_long_key() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        let long_key = "a".repeat(256);
        assert!(backend.add("sess", &long_key, b"x").is_err());
    }

    // -- get on missing key --

    #[test]
    fn ctx_get_missing_key_returns_error() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        assert!(backend.get("sess", "nonexistent.md").is_err());
    }

    // -- concurrent writes to different keys --

    #[test]
    fn ctx_concurrent_writes_to_different_keys() {
        use std::sync::Arc;
        use std::thread;

        let tmp = TempDir::new().unwrap();
        let backend = Arc::new(test_backend(tmp.path()));
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        let mut handles = Vec::new();
        for i in 0..4 {
            let b = Arc::clone(&backend);
            let key = format!("file{}.md", i);
            let content = format!("content-{}", i);
            handles.push(thread::spawn(move || {
                b.add("sess", &key, content.as_bytes()).unwrap();
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        // All keys should be present.
        let keys = backend.list_keys("sess", None).unwrap();
        assert_eq!(keys.len(), 4);
        for i in 0..4 {
            let key = format!("file{}.md", i);
            let expected = format!("content-{}", i);
            let got = backend.get("sess", &key).unwrap();
            assert_eq!(got, expected.as_bytes());
        }
    }

    // ===== init_state_file tests =====

    /// Helper: build a minimal (header, events) bundle for a session id.
    fn sample_bundle(id: &str) -> (StateFileHeader, Vec<Event>) {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-04-13T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let events = vec![
            Event {
                seq: 1,
                timestamp: "2026-04-13T00:00:00Z".to_string(),
                event_type: "workflow_initialized".to_string(),
                payload: EventPayload::WorkflowInitialized {
                    template_path: "/tmp/tpl.md".to_string(),
                    variables: std::collections::HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
                idempotency_hash: None,
            },
            Event {
                seq: 2,
                timestamp: "2026-04-13T00:00:01Z".to_string(),
                event_type: "transitioned".to_string(),
                payload: EventPayload::Transitioned {
                    from: None,
                    to: "start".to_string(),
                    condition_type: "initial".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
                idempotency_hash: None,
            },
        ];
        (header, events)
    }

    // -- happy path: init writes a readable state file --

    #[test]
    fn init_state_file_writes_header_and_events() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("wf");

        backend
            .init_state_file("wf", header.clone(), events)
            .unwrap();

        assert!(backend.exists("wf"));
        let (got_header, got_events) = backend.read_events("wf").unwrap();
        assert_eq!(got_header, header);
        assert_eq!(got_events.len(), 2);
        assert_eq!(got_events[0].seq, 1);
        assert_eq!(got_events[1].seq, 2);
    }

    #[test]
    fn init_state_file_rejects_invalid_id() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("ok");
        assert!(backend
            .init_state_file("../escape", header, events)
            .is_err());
    }

    // -- scenario-1 + scenario-3: first-writer-wins under concurrency --

    #[test]
    fn init_state_file_first_writer_wins_under_contention() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let tmp = TempDir::new().unwrap();
        let backend = Arc::new(test_backend(tmp.path()));
        let barrier = Arc::new(Barrier::new(8));

        let mut handles = Vec::new();
        for i in 0..8 {
            let b = Arc::clone(&backend);
            let bar = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                // Each thread has a different event payload so that a
                // silent overwrite would produce different content.
                let header = StateFileHeader {
                    command_environment: None,
                    schema_version: 1,
                    workflow: "race".to_string(),
                    template_hash: format!("hash-{}", i),
                    created_at: "2026-04-13T00:00:00Z".to_string(),
                    parent_workflow: None,
                    template_source_dir: None,
                    template_source_file: None,
                    origin: None,
                    execution_dir: None,
                    session_id: String::new(),
                    intent: None,
                    template_name: None,
                    needs_agent: None,
                    role: None,
                    inputs: None,
                    coordinator_of_record: None,
                    requested_by: None,
                    assignment_claim: None,
                    dispatch_epoch: 0,
                    priority: None,
                    deadline: None,
                    retry_count: None,
                    agent_config: None,
                    kind: None,
                    holds_recorded: None,
                    absorbed: Vec::new(),
                    root: None,
                    root_session_id: None,
                    parent_session_id: None,
                    respawn_generation: None,
                };
                let events = vec![Event {
                    seq: 1,
                    timestamp: "2026-04-13T00:00:00Z".to_string(),
                    event_type: "workflow_initialized".to_string(),
                    payload: EventPayload::WorkflowInitialized {
                        template_path: format!("/tmp/tpl-{}.md", i),
                        variables: std::collections::HashMap::new(),
                        spawn_entry: None,
                        machine: None,
                    },
                    idempotency_hash: None,
                }];
                bar.wait();
                b.init_state_file("race", header, events)
            }));
        }

        let mut wins = 0;
        let mut already_exists = 0;
        for h in handles {
            match h.join().unwrap() {
                Ok(()) => wins += 1,
                Err(SessionError::Collision) => already_exists += 1,
                Err(e) => panic!("unexpected error (want Collision): {:?}", e),
            }
        }
        assert_eq!(wins, 1, "exactly one init must commit");
        assert_eq!(already_exists, 7, "every loser must report Collision");

        // The committed content must be internally consistent (no torn
        // writes / interleaved payloads): the header's template_hash
        // must match the template_path in the single event.
        let (header, events) = backend.read_events("race").unwrap();
        assert!(header.template_hash.starts_with("hash-"));
        let idx: &str = header.template_hash.strip_prefix("hash-").unwrap();
        assert_eq!(events.len(), 1);
        if let EventPayload::WorkflowInitialized { template_path, .. } = &events[0].payload {
            assert_eq!(template_path, &format!("/tmp/tpl-{}.md", idx));
        } else {
            panic!("expected WorkflowInitialized payload");
        }
    }

    // -- scenario-1: two sequential calls on the same path --

    #[test]
    fn init_state_file_second_call_returns_collision() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (h1, e1) = sample_bundle("wf");
        backend.init_state_file("wf", h1, e1).unwrap();

        let (h2, e2) = sample_bundle("wf");
        let err = backend
            .init_state_file("wf", h2, e2)
            .expect_err("second init must fail");
        assert!(
            matches!(err, SessionError::Collision),
            "want SessionError::Collision, got: {:?}",
            err
        );
    }

    // -- scenario-2: crash between tempfile write and rename leaves no
    //    partial state file, and a fresh init on the path succeeds. We
    //    simulate the crash by dropping a bogus tempfile in the session
    //    dir (as would remain after a kill -9 between write and rename).

    #[test]
    fn init_state_file_fresh_init_succeeds_after_stale_tempfile() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Simulate a crashed prior run: session dir exists with a stray
        // `.koto-init-*.tmp` file, but no state file.
        let session_dir = tmp.path().join("wf");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(
            session_dir.join(".koto-init-stale.tmp"),
            b"partial content from prior crash",
        )
        .unwrap();

        // The target state file must NOT be visible as a session.
        assert!(!backend.exists("wf"));

        // A fresh init on the same name succeeds and writes the real
        // bundle.
        let (header, events) = sample_bundle("wf");
        backend
            .init_state_file("wf", header.clone(), events)
            .unwrap();
        assert!(backend.exists("wf"));
        let (got_header, got_events) = backend.read_events("wf").unwrap();
        assert_eq!(got_header, header);
        assert_eq!(got_events.len(), 2);
    }

    // -- scenario-2: no target state file is left when the bundle is
    //    never renamed. This exercises the invariant "a crash before
    //    rename never leaves the real state file on disk" by directly
    //    calling the helper with a bogus rename target.
    //    (Covered implicitly by the fresh_init_succeeds_after_stale
    //    test above; additionally assert the state file doesn't appear
    //    until init completes.)

    #[test]
    fn init_state_file_is_not_visible_until_rename_completes() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Before init, no session exists.
        assert!(!backend.exists("wf"));

        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();

        // After init, the state file is present exactly once and at the
        // final path.
        let state_path = tmp.path().join("wf").join(state_file_name("wf"));
        assert!(state_path.exists());

        // No leftover .tmp files in the session directory.
        let stray: Vec<_> = fs::read_dir(tmp.path().join("wf"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            stray.is_empty(),
            "init must not leave .tmp files behind on success: {:?}",
            stray.iter().map(|e| e.file_name()).collect::<Vec<_>>()
        );
    }

    // -- scenario-3: exercise the non-Linux link()+unlink() fallback on
    //    platforms where it is the active branch. We can't realistically
    //    flip Linux onto the link() path from a test, so we gate this
    //    test to platforms that actually use it.

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn init_state_file_link_unlink_fallback_first_writer_wins() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (h1, e1) = sample_bundle("wf");
        backend.init_state_file("wf", h1, e1).unwrap();

        let (h2, e2) = sample_bundle("wf");
        let err = backend
            .init_state_file("wf", h2, e2)
            .expect_err("second init must fail on link() path");
        assert!(
            matches!(err, SessionError::Collision),
            "want SessionError::Collision on link() path, got: {:?}",
            err
        );
    }

    // -- manifest crash recovery: orphaned content without manifest entry --

    #[test]
    fn ctx_orphaned_content_without_manifest_is_harmless() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        // Simulate a crash after writing content but before updating manifest:
        // manually create a content file without a manifest entry.
        let ctx_dir = tmp.path().join("sess").join("ctx");
        fs::create_dir_all(&ctx_dir).unwrap();
        fs::write(ctx_dir.join("orphan.md"), b"orphaned").unwrap();

        // list_keys only reports what's in the manifest.
        let keys = backend.list_keys("sess", None).unwrap();
        assert!(keys.is_empty());

        // A new add should work fine, creating or updating the manifest.
        backend.add("sess", "real.md", b"real content").unwrap();
        let keys = backend.list_keys("sess", None).unwrap();
        assert_eq!(keys, vec!["real.md"]);

        // The orphaned file is still readable directly but not tracked.
        assert!(ctx_dir.join("orphan.md").exists());
    }

    // ===== lock_state_file tests =====

    #[cfg(unix)]
    #[test]
    fn a_lock_waited_on_across_a_swap_of_its_file_refuses() {
        use std::os::unix::io::AsRawFd;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("manifest.lock");
        fs::write(&path, b"").unwrap();
        let held = fs::File::open(&path).unwrap();
        // SAFETY: the fd belongs to `held`, which outlives the call.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);

        let waiter_path = path.clone();
        let waiter = std::thread::spawn(move || LocalBackend::acquire_flock(&waiter_path));
        std::thread::sleep(std::time::Duration::from_millis(300));
        // The directory swap a same-host import makes: another file now
        // sits at the path while the waiter holds the old one open.
        fs::rename(&path, tmp.path().join("old.lock")).unwrap();
        fs::write(&path, b"").unwrap();
        drop(held);

        let err = waiter.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("replaced while waiting"), "{err}");

        // A lock on a file left in place is taken as before.
        LocalBackend::acquire_flock(&path).unwrap();
    }

    /// scenario-4: two back-to-back acquisitions observe
    /// first-wins / second-contends semantics immediately, with no
    /// blocking. The second call must return `SessionError::Locked`
    /// rather than waiting for the first guard to drop.
    #[test]
    fn lock_state_file_second_acquire_returns_locked() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();

        let _guard = backend
            .lock_state_file("wf")
            .expect("first acquire must succeed");

        let start = std::time::Instant::now();
        let err = backend
            .lock_state_file("wf")
            .expect_err("second acquire must fail while first is held");
        let elapsed = start.elapsed();

        assert!(
            matches!(err, SessionError::Locked { holder_pid: None }),
            "want SessionError::Locked {{ holder_pid: None }}, got: {:?}",
            err
        );
        // Non-blocking: kernel returns EWOULDBLOCK immediately. Allow
        // a generous budget for CI jitter, but catch a regression to
        // a blocking LOCK_EX.
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "second acquire must be non-blocking (took {:?})",
            elapsed
        );
    }

    /// An idempotent append to a state file this thread holds the tick lock
    /// on would block on itself forever; debug builds panic instead. A plain
    /// append under the guard is fine, and once the guard drops the
    /// idempotent append goes through.
    #[cfg(debug_assertions)]
    #[test]
    fn idempotent_append_under_the_same_threads_tick_lock_panics_instead_of_hanging() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();
        let path = backend.base_dir.join("wf").join(state_file_name("wf"));
        let payload = EventPayload::ContextRemoved {
            key: "k".to_string(),
            writer: None,
        };

        let guard = backend.lock_state_file("wf").unwrap();
        backend
            .append_event("wf", &payload, "2026-01-01T00:00:00Z")
            .expect("a plain append takes only the sidecar lock");
        let caught = std::panic::catch_unwind(|| {
            persistence::append_event_idempotent(
                &path,
                &payload,
                "2026-01-01T00:00:00Z",
                "s",
                Some("h"),
            )
        });
        let message = caught.expect_err("must panic, not deadlock or succeed");
        let message = message
            .downcast_ref::<String>()
            .map(String::as_str)
            .unwrap_or_default();
        assert!(message.contains("would deadlock"), "{message}");
        drop(guard);

        persistence::append_event_idempotent(
            &path,
            &payload,
            "2026-01-01T00:00:00Z",
            "s",
            Some("h"),
        )
        .expect("with the guard gone the idempotent append goes through");
    }

    /// scenario-4 continuation: dropping the guard releases the lock,
    /// so a subsequent acquisition succeeds.
    #[test]
    fn lock_state_file_releases_on_drop() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();

        {
            let _guard = backend.lock_state_file("wf").expect("acquire succeeds");
        } // guard dropped here; lock released

        let _guard2 = backend
            .lock_state_file("wf")
            .expect("re-acquire after drop must succeed");
    }

    /// Missing state file surfaces as an I/O error, not a Locked
    /// variant. Callers should only lock after initialisation has
    /// committed a state file.
    #[test]
    fn lock_state_file_missing_file_reports_io_not_found() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        let err = backend
            .lock_state_file("nonexistent")
            .expect_err("must fail when state file is absent");
        match err {
            SessionError::Io(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("want SessionError::Io(NotFound), got: {:?}", other),
        }
    }

    /// scenario-32: cross-process contention. We fork a child process
    /// (via `std::process::Command` re-executing the current test
    /// binary with a sentinel env var) that holds the lock for a
    /// bounded window, then attempt to acquire from the parent. The
    /// parent must observe `SessionError::Locked`.
    ///
    /// Using a re-exec rather than a bare thread is deliberate:
    /// `flock` is a per-open-file-description lock on modern Linux,
    /// and a cross-thread test inside one process does not exercise
    /// the cross-PID release-on-death semantics that matter in
    /// production. The accompanying `lock_state_file_cross_thread`
    /// test covers intra-process contention as well.
    #[test]
    #[cfg(unix)]
    fn lock_state_file_cross_process_contention() {
        use std::process::Command;
        use std::time::Duration;

        // Child mode: re-exec of this test binary with
        // KOTO_LOCK_HOLDER_DIR set takes the lock, prints "LOCKED",
        // sleeps, then exits. The sentinel env var stops the child
        // from also recursing into the parent branch.
        if let Ok(dir) = std::env::var("KOTO_LOCK_HOLDER_DIR") {
            let backend = LocalBackend::with_base_dir(PathBuf::from(&dir));
            let _guard = backend
                .lock_state_file("wf")
                .expect("child: acquire must succeed");
            println!("LOCKED");
            // Hold the lock long enough for the parent to attempt
            // acquisition and observe contention.
            std::thread::sleep(Duration::from_millis(800));
            return;
        }

        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();

        let current_exe = std::env::current_exe().expect("current_exe");
        let mut child = Command::new(&current_exe)
            .args([
                "--exact",
                "--nocapture",
                "session::local::tests::lock_state_file_cross_process_contention",
            ])
            .env("KOTO_LOCK_HOLDER_DIR", tmp.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn child test process");

        // Wait for the child to signal it has acquired the lock. The
        // child prints "LOCKED" after a successful acquire; we block
        // the current thread on a single line read so we don't race.
        use std::io::BufRead;
        let stdout = child.stdout.take().expect("child stdout");
        let mut reader = std::io::BufReader::new(stdout);
        let mut seen_locked = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let mut line = String::new();
            let n = reader.read_line(&mut line).expect("read child stdout line");
            if n == 0 {
                break;
            }
            if line.trim() == "LOCKED" {
                seen_locked = true;
                break;
            }
        }
        assert!(seen_locked, "child did not report LOCKED in time");

        // Parent attempts to acquire while the child holds the lock.
        // `flock` is per-open-file-description in the cross-process
        // case, so this must fail with Locked.
        let err = backend
            .lock_state_file("wf")
            .expect_err("parent acquire must contend with child");
        assert!(
            matches!(err, SessionError::Locked { .. }),
            "want SessionError::Locked, got: {:?}",
            err
        );

        // Clean up the child so the test harness doesn't inherit it.
        let _ = child.wait();
    }

    /// Intra-process (cross-thread) contention. Useful belt-and-braces
    /// coverage: `LocalBackend::lock_state_file` opens a fresh file
    /// handle per call, so two threads in the same process also hold
    /// separate open-file-descriptions and should contend.
    #[test]
    fn lock_state_file_cross_thread_contention() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let tmp = TempDir::new().unwrap();
        let backend = Arc::new(test_backend(tmp.path()));
        let (header, events) = sample_bundle("wf");
        backend.init_state_file("wf", header, events).unwrap();

        // Thread A takes the lock and signals the barrier, then holds
        // it while thread B attempts to acquire.
        let barrier = Arc::new(Barrier::new(2));
        let release = Arc::new(std::sync::Mutex::new(false));
        let cvar = Arc::new(std::sync::Condvar::new());

        let a_backend = Arc::clone(&backend);
        let a_bar = Arc::clone(&barrier);
        let a_release = Arc::clone(&release);
        let a_cvar = Arc::clone(&cvar);
        let a = thread::spawn(move || {
            let _guard = a_backend.lock_state_file("wf").expect("thread A acquire");
            a_bar.wait();
            // Hold the lock until the main thread signals via the
            // condvar. Avoids sleeping for an arbitrary duration.
            let mut done = a_release.lock().unwrap();
            while !*done {
                done = a_cvar.wait(done).unwrap();
            }
        });

        barrier.wait();
        let err = backend
            .lock_state_file("wf")
            .expect_err("thread B acquire must contend");
        assert!(
            matches!(err, SessionError::Locked { .. }),
            "want SessionError::Locked, got: {:?}",
            err
        );

        *release.lock().unwrap() = true;
        cvar.notify_all();
        a.join().unwrap();

        // With A's guard dropped, a fresh acquire must succeed. Retry
        // briefly to absorb the kernel's own per-OFD close-to-unlock
        // latency (the flock on an OFD is released by the kernel
        // asynchronously in some scheduling windows; holding the
        // result of the assertion to exactly one attempt is too
        // strict for the semantic we want to test, which is "the lock
        // eventually becomes acquirable again").
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match backend.lock_state_file("wf") {
                Ok(_guard) => break,
                Err(SessionError::Locked { .. }) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("re-acquire after A drops must succeed: {:?}", e),
            }
        }
    }

    // ===== relocate tests =====

    /// Helper: write a state file with a parent_workflow.
    fn write_state_file_with_parent(base_dir: &Path, id: &str, parent: Option<&str>) {
        let session_dir = base_dir.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: parent.map(|s| s.to_string()),
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();
    }

    #[test]
    fn relocate_clears_a_finished_record_under_the_target_name() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "parent.task-a", Some("parent"));
        let stale = crate::session::finished::FinishedRecord {
            v: crate::session::finished::RECORD_VERSION,
            name: "parent~1.task-a".to_string(),
            session_id: Some("id-old".to_string()),
            execution_dir: None,
            state: "done".to_string(),
            status: crate::session::finished::STATUS_TERMINAL.to_string(),
            failure: false,
            result: None,
            truncated: false,
            finished_at: "2026-10-12T00:00:00.000Z".to_string(),
            removed_by: crate::session::finished::REMOVED_BY_TERMINAL.to_string(),
            replaced_by: None,
        };
        crate::session::finished::write(tmp.path(), &stale).unwrap();

        backend
            .relocate("parent.task-a", "parent~1.task-a")
            .unwrap();

        assert!(
            crate::session::finished::read(tmp.path(), "parent~1.task-a")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn relocate_renames_directory_and_state_file() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "parent.task-a", Some("parent"));

        backend
            .relocate("parent.task-a", "parent-v1.task-a")
            .unwrap();

        // Old session gone.
        assert!(!backend.exists("parent.task-a"));
        assert!(!tmp.path().join("parent.task-a").exists());

        // New session present.
        assert!(backend.exists("parent-v1.task-a"));
        assert!(tmp.path().join("parent-v1.task-a").exists());
        assert!(tmp
            .path()
            .join("parent-v1.task-a")
            .join(state_file_name("parent-v1.task-a"))
            .exists());
    }

    #[test]
    fn relocate_updates_header_workflow_and_parent() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "parent.task-a", Some("parent"));

        backend
            .relocate("parent.task-a", "parent-v1.task-a")
            .unwrap();

        let header = backend.read_header("parent-v1.task-a").unwrap();
        assert_eq!(header.workflow, "parent-v1.task-a");
        assert_eq!(header.parent_workflow, Some("parent-v1".to_string()));
        // Other fields preserved.
        assert_eq!(header.template_hash, "testhash");
        assert_eq!(header.created_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn relocate_sets_parent_none_when_no_dot() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "old-name", None);

        backend.relocate("old-name", "new-name").unwrap();

        let header = backend.read_header("new-name").unwrap();
        assert_eq!(header.workflow, "new-name");
        assert_eq!(header.parent_workflow, None);
    }

    #[test]
    fn relocate_collision_rejected() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "source", None);
        write_state_file_with_parent(tmp.path(), "target", None);

        let result = backend.relocate("source", "target");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("already exists"));

        // Both sessions are untouched.
        assert!(backend.exists("source"));
        assert!(backend.exists("target"));
    }

    #[test]
    fn relocate_missing_source_rejected() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        let result = backend.relocate("nonexistent", "target");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("does not exist"));
    }

    #[test]
    fn relocate_result_readable_via_read_events() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());
        write_state_file_with_parent(tmp.path(), "src-wf", None);

        // Append an event so we can verify events survive the rename.
        let payload = EventPayload::WorkflowInitialized {
            template_path: "test-tmpl".to_string(),
            variables: std::collections::HashMap::new(),
            spawn_entry: None,
            machine: None,
        };
        backend
            .append_event("src-wf", &payload, "2026-01-01T00:00:01Z")
            .unwrap();

        backend.relocate("src-wf", "dst-wf").unwrap();

        let (header, events) = backend.read_events("dst-wf").unwrap();
        assert_eq!(header.workflow, "dst-wf");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "workflow_initialized");
    }

    #[test]
    fn relocate_preserves_session_id() {
        let tmp = TempDir::new().unwrap();
        let backend = test_backend(tmp.path());

        let original_session_id = "550e8400-e29b-41d4-a716-446655440000";
        let session_dir = tmp.path().join("old-wf");
        fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name("old-wf"));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "old-wf".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: original_session_id.to_string(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();

        backend.relocate("old-wf", "new-wf").unwrap();

        let relocated_header = backend.read_header("new-wf").unwrap();
        assert_eq!(
            relocated_header.session_id, original_session_id,
            "session_id must survive relocate unchanged"
        );
    }

    // -- scenario N: migrate_if_needed --

    #[test]
    fn migrate_noop_when_no_old_layout_dirs() {
        let tmp = TempDir::new().unwrap();
        // No old-layout subdirs exist — function should be a no-op
        migrate_if_needed(tmp.path());
        // No sessions created
        let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
        assert!(entries.is_empty());
    }

    #[test]
    fn migrate_moves_sessions_up_one_level() {
        let tmp = TempDir::new().unwrap();
        // Create old-layout structure: base/abcdef1234567890/mysession/
        let old_dir = tmp.path().join("abcdef1234567890");
        let session_dir = old_dir.join("mysession");
        fs::create_dir_all(&session_dir).unwrap();
        // Write a dummy file so the session dir isn't empty
        fs::write(session_dir.join("state.jsonl"), b"test").unwrap();

        migrate_if_needed(tmp.path());

        // Session should be at base/mysession
        assert!(tmp.path().join("mysession").exists());
        // Old-layout dir should be gone (or empty)
        assert!(!tmp
            .path()
            .join("abcdef1234567890")
            .join("mysession")
            .exists());
    }

    #[test]
    fn migrate_quarantines_collision_and_keeps_its_contents() {
        let tmp = TempDir::new().unwrap();
        // Create old-layout session
        let repo_id = "abcdef1234567890";
        let old_dir = tmp.path().join(repo_id);
        let old_session = old_dir.join("conflict");
        fs::create_dir_all(&old_session).unwrap();
        fs::write(old_session.join("old.jsonl"), b"old").unwrap();

        // Create conflicting session at base level
        let existing_session = tmp.path().join("conflict");
        fs::create_dir_all(&existing_session).unwrap();
        fs::write(existing_session.join("new.jsonl"), b"new").unwrap();

        migrate_if_needed(tmp.path());

        // Conflicting session at base level is untouched.
        assert_eq!(
            fs::read(tmp.path().join("conflict").join("new.jsonl")).unwrap(),
            b"new"
        );
        // The old-layout copy was moved aside, not deleted, and its
        // contents survived the move byte for byte.
        let quarantined = tmp
            .path()
            .join(MIGRATION_CONFLICT_DIR)
            .join(repo_id)
            .join("conflict");
        assert_eq!(fs::read(quarantined.join("old.jsonl")).unwrap(), b"old");
        // The old-layout directory drained and was removed, so the
        // condition is gone rather than reported again next time.
        assert!(!old_dir.exists());
    }

    #[test]
    fn migrate_collision_is_a_noop_on_the_second_run() {
        let tmp = TempDir::new().unwrap();
        let old_session = tmp.path().join("abcdef1234567890").join("conflict");
        fs::create_dir_all(&old_session).unwrap();
        fs::write(old_session.join("old.jsonl"), b"old").unwrap();
        fs::create_dir_all(tmp.path().join("conflict")).unwrap();

        migrate_if_needed(tmp.path());
        let after_first: Vec<_> = walk_sorted(tmp.path());
        migrate_if_needed(tmp.path());
        let after_second: Vec<_> = walk_sorted(tmp.path());

        // Nothing left for the second run to find or report.
        assert_eq!(after_first, after_second);
        assert!(!tmp.path().join("abcdef1234567890").exists());
    }

    #[test]
    fn migrate_quarantines_two_collisions_independently() {
        let tmp = TempDir::new().unwrap();
        let repo_a = "abcdef1234567890";
        let repo_b = "0123456789abcdef";
        for (repo, session, body) in [(repo_a, "alpha", &b"a"[..]), (repo_b, "beta", &b"b"[..])] {
            let old = tmp.path().join(repo).join(session);
            fs::create_dir_all(&old).unwrap();
            fs::write(old.join("old.jsonl"), body).unwrap();
            fs::create_dir_all(tmp.path().join(session)).unwrap();
        }

        migrate_if_needed(tmp.path());

        let conflicts = tmp.path().join(MIGRATION_CONFLICT_DIR);
        assert_eq!(
            fs::read(conflicts.join(repo_a).join("alpha").join("old.jsonl")).unwrap(),
            b"a"
        );
        assert_eq!(
            fs::read(conflicts.join(repo_b).join("beta").join("old.jsonl")).unwrap(),
            b"b"
        );
        assert!(!tmp.path().join(repo_a).exists());
        assert!(!tmp.path().join(repo_b).exists());
    }

    #[test]
    fn quarantine_never_overwrites_an_existing_entry() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let name = std::ffi::OsStr::new("conflict");

        assert_eq!(quarantine_destination(dir, name).unwrap(), dir.join(name));
        fs::create_dir_all(dir.join("conflict")).unwrap();
        assert_eq!(
            quarantine_destination(dir, name).unwrap(),
            dir.join("conflict.1")
        );
        fs::create_dir_all(dir.join("conflict.1")).unwrap();
        assert_eq!(
            quarantine_destination(dir, name).unwrap(),
            dir.join("conflict.2")
        );
    }

    #[test]
    fn quarantine_container_is_not_listed_as_a_session() {
        let tmp = TempDir::new().unwrap();
        let old_session = tmp.path().join("abcdef1234567890").join("conflict");
        fs::create_dir_all(&old_session).unwrap();
        fs::write(old_session.join("old.jsonl"), b"old").unwrap();
        // A real session at the flat level, so `list()` has something to find.
        write_state_file(tmp.path(), "conflict", "2026-01-01T00:00:00Z");

        migrate_if_needed(tmp.path());

        let backend = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let ids: Vec<String> = backend.list().unwrap().into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["conflict".to_string()]);
    }

    /// A session whose name was taken at the flat level is set aside by the
    /// migration, not lost: `koto session recover` finds it in the
    /// quarantine with the name it would answer to.
    #[test]
    fn a_quarantined_session_is_found_by_the_recover_report() {
        use crate::session::recover;

        let tmp = TempDir::new().unwrap();
        let repo_id = "abcdef1234567890";

        // Two different repositories used the same workflow name. One of
        // them is already at the flat level; the other is still in the old
        // layout with a real state file.
        write_state_file(tmp.path(), "deploy", "2026-01-01T00:00:00Z");
        let old_dir = tmp.path().join(repo_id);
        fs::create_dir_all(&old_dir).unwrap();
        write_state_file(&old_dir, "deploy", "2025-06-01T00:00:00Z");

        migrate_if_needed(tmp.path());

        let backend = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let after_migration: Vec<String> =
            backend.list().unwrap().into_iter().map(|s| s.id).collect();
        assert_eq!(
            after_migration,
            vec!["deploy".to_string()],
            "the migration cannot list both, which is the condition being recovered from"
        );

        // `koto session recover` reports it, under the name it would answer
        // to, and moves nothing.
        let quarantined = recover::scan(tmp.path());
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            quarantined[0].proposed_id().as_deref(),
            Some("rabcdef1234567890-deploy")
        );
        assert!(quarantined[0].path.exists());
    }

    /// Every path under `root`, relative and sorted, for comparing a
    /// directory tree before and after an operation.
    fn walk_sorted(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                out.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
        out.sort();
        out
    }
}
