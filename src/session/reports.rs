//! The sessions dispatched from a session (`koto session reports`).
//!
//! A session started with `--dispatched-by NAME` records the dispatch in its
//! own context (`koto/links/dispatched-by/NAME`). To find every session that
//! names a given dispatcher without reading every session, the dispatched
//! session's own process also leaves a pointer under the dispatcher:
//! `<sessions>/<NAME>/ctx/koto/dispatched/<child>`, holding
//! `{"v":1,"holder_session_id":"<child's session id>"}`. The pointer is a
//! bare file: it is in no manifest, takes no lock and emits no event.
//!
//! The read lists only the dispatcher's `ctx/koto/dispatched/` directory and
//! trusts a pointer only after the child's own header and its own
//! dispatched-by link agree with it. It never lists the sessions directory and
//! never writes, removes or repairs anything.

use std::fs;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use koto_session_reader::chain::DISPATCHED_AREA;
use koto_session_reader::source::CTX_DIR;

use crate::engine::types::StateFileHeader;
use crate::session::links::{LinkBody, LinkKind, MAX_LINK_BODY_BYTES};
use crate::session::state_file_name;

/// The path components, below a session's directory, of the directory that
/// holds the pointers to the sessions dispatched from it: `ctx/` and the
/// crate's [`DISPATCHED_AREA`], the one name the reader and this writer
/// share.
fn dispatched_parts() -> impl Iterator<Item = &'static str> {
    std::iter::once(CTX_DIR).chain(DISPATCHED_AREA.split('/'))
}

/// The most a state file's header line is read up to.
const MAX_HEADER_BYTES: u64 = 256 * 1024;

/// The most a pointer body is read up to.
const MAX_POINTER_BYTES: usize = 4 * 1024;

/// What a session's `ctx/koto/dispatched/` directory says about the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HolderState {
    /// The directory is there: every dispatch to this session since it was
    /// created is recorded, so an empty list means none recorded.
    Recorded,
    /// The directory isn't there: the session predates the record.
    PredatesRecord,
}

impl HolderState {
    /// The name the state is printed with.
    pub fn as_str(self) -> &'static str {
        match self {
            HolderState::Recorded => "recorded",
            HolderState::PredatesRecord => "predates_record",
        }
    }
}

/// One verified report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub name: String,
    pub session_id: String,
    pub at: Option<String>,
    pub via: Option<String>,
}

/// What `koto session reports --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reports {
    pub v: u32,
    pub store: &'static str,
    pub session: String,
    pub session_id: Option<String>,
    pub state: HolderState,
    pub complete: bool,
    pub unverified: usize,
    pub reports: Vec<Report>,
}

/// Why no reading could be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    /// The session doesn't exist.
    Unknown,
    /// The session exists but its header or pointer directory can't be read.
    Unreadable,
}

/// Where the read gets its facts. An implementation reads only the named
/// session's own files; there is deliberately no way to list the store.
pub trait ReportsSource {
    /// `Ok(Some(id))` when the session exists and its header reads (`id` is
    /// `None` when the header carries no session id); `Ok(None)` when there
    /// is no such session; `Err(())` when it exists but can't be read.
    #[allow(clippy::result_unit_err)]
    fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()>;

    /// The entry names in `holder`'s dispatched directory, or `Ok(None)` when
    /// it has none (the directory is missing or isn't a real directory).
    #[allow(clippy::result_unit_err)]
    fn entries(&self, holder: &str) -> Result<Option<Vec<String>>, ()>;

    /// The `holder_session_id` recorded by the pointer `entry` under
    /// `holder`, or `None` when the entry isn't a regular file with a
    /// well-formed body.
    fn pointer(&self, holder: &str, entry: &str) -> Option<String>;

    /// The readable dispatched-by link bodies in `child`'s own context.
    fn links(&self, child: &str) -> Vec<LinkBody>;
}

fn usable(name: &str) -> bool {
    crate::discover::validate_workflow_name(name).is_ok()
}

/// Read the sessions recorded as dispatched from `name`.
pub fn read(source: &dyn ReportsSource, name: &str) -> Result<Reports, ReadError> {
    let holder_id = match source.header_id(name) {
        Ok(Some(id)) => id,
        Ok(None) => return Err(ReadError::Unknown),
        Err(()) => return Err(ReadError::Unreadable),
    };
    let entries = match source.entries(name) {
        Ok(entries) => entries,
        Err(()) => return Err(ReadError::Unreadable),
    };
    let Some(mut entries) = entries else {
        return Ok(Reports {
            v: 1,
            store: "local",
            session: name.to_string(),
            session_id: holder_id,
            state: HolderState::PredatesRecord,
            complete: false,
            unverified: 0,
            reports: Vec::new(),
        });
    };
    entries.sort();
    entries.dedup();
    let mut reports = Vec::new();
    let mut unverified = 0usize;
    for entry in &entries {
        // A leftover temporary file of a write in flight.
        if entry.starts_with('.') {
            continue;
        }
        match verify(source, name, holder_id.as_deref(), entry) {
            Some(report) => reports.push(report),
            None => unverified += 1,
        }
    }
    reports.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Reports {
        v: 1,
        store: "local",
        session: name.to_string(),
        session_id: holder_id,
        state: HolderState::Recorded,
        complete: unverified == 0,
        unverified,
        reports,
    })
}

/// A pointer counts only when the child's own header carries the id the
/// pointer records and the child holds a dispatched-by link whose body names
/// the holder's session id (matched by id, so a holder that was moved aside
/// still verifies).
fn verify(
    source: &dyn ReportsSource,
    holder: &str,
    holder_id: Option<&str>,
    entry: &str,
) -> Option<Report> {
    if !usable(entry) || entry == holder {
        return None;
    }
    let recorded = source.pointer(holder, entry)?;
    let child_id = match source.header_id(entry) {
        Ok(Some(Some(id))) => id,
        _ => return None,
    };
    if child_id != recorded {
        return None;
    }
    let holder_id = holder_id?;
    let link = source
        .links(entry)
        .into_iter()
        .find(|link| link.session_id.as_deref() == Some(holder_id))?;
    Some(Report {
        name: entry.to_string(),
        session_id: child_id,
        at: Some(link.at).filter(|at| !at.is_empty()),
        via: link.via,
    })
}

/// A [`ReportsSource`] over the local sessions directory. It reads only
/// `<base>/<name>/...` for the names it is asked about, takes no lock and
/// writes nothing.
pub struct LocalSource {
    pub base: PathBuf,
}

/// The directory at `path`, if it is a real one: `Ok(true)` for a directory,
/// `Ok(false)` when nothing is there or what is there is a symlink or not a
/// directory.
fn real_dir(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// `<base>/<name>` followed by `parts`, each of which must be a real
/// directory: `Ok(None)` when one is missing or is a link.
fn real_dir_below(base: &Path, name: &str, parts: &[&str]) -> std::io::Result<Option<PathBuf>> {
    let mut path = base.join(name);
    for part in parts {
        path.push(part);
        if !real_dir(&path)? {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

/// Read at most `limit + 1` bytes of the regular file at `path`; `None` for
/// anything else, or a file that can't be read.
fn read_regular(path: &Path, limit: usize) -> Option<Vec<u8>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {}
        _ => return None,
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

#[derive(Deserialize)]
struct PointerBody {
    v: u32,
    holder_session_id: String,
}

impl ReportsSource for LocalSource {
    fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()> {
        let dir = self.base.join(name);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        }
        let path = dir.join(state_file_name(name));
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Err(()),
        }
        let file = fs::File::open(&path).map_err(|_| ())?;
        let mut line = String::new();
        std::io::BufReader::new(file.take(MAX_HEADER_BYTES))
            .read_line(&mut line)
            .map_err(|_| ())?;
        let header: StateFileHeader = serde_json::from_str(line.trim()).map_err(|_| ())?;
        Ok(Some(Some(header.session_id).filter(|id| !id.is_empty())))
    }

    fn entries(&self, holder: &str) -> Result<Option<Vec<String>>, ()> {
        let parts: Vec<&str> = dispatched_parts().collect();
        let dir = match real_dir_below(&self.base, holder, &parts) {
            Ok(Some(dir)) => dir,
            Ok(None) => return Ok(None),
            Err(_) => return Err(()),
        };
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|_| ())? {
            let entry = entry.map_err(|_| ())?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(Some(names))
    }

    fn pointer(&self, holder: &str, entry: &str) -> Option<String> {
        let mut path = self.base.join(holder);
        path.extend(dispatched_parts());
        path.push(entry);
        let bytes = read_regular(&path, MAX_POINTER_BYTES)?;
        if bytes.len() > MAX_POINTER_BYTES {
            return None;
        }
        let body: PointerBody = serde_json::from_slice(&bytes).ok()?;
        (body.v == 1).then_some(body.holder_session_id)
    }

    fn links(&self, child: &str) -> Vec<LinkBody> {
        let parts = ["ctx", "koto", "links", LinkKind::DispatchedBy.as_str()];
        let dir = match real_dir_below(&self.base, child, &parts) {
            Ok(Some(dir)) => dir,
            _ => return Vec::new(),
        };
        let Ok(read) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = read
            .filter_map(|entry| entry.ok())
            .filter(|entry| !entry.file_name().to_string_lossy().ends_with(".lock"))
            .map(|entry| entry.path())
            .collect();
        files.sort();
        files
            .iter()
            .filter_map(|path| read_regular(path, MAX_LINK_BODY_BYTES))
            .filter(|bytes| bytes.len() <= MAX_LINK_BODY_BYTES)
            .filter_map(|bytes| serde_json::from_slice::<LinkBody>(&bytes).ok())
            .collect()
    }
}

/// Give the new local session `session` its empty dispatched directory, the
/// mark that dispatches to it are recorded. Best-effort: a session without it
/// reads as predating the record, so a failure is dropped.
pub fn make_dispatched_marker(base: &Path, session: &str) {
    let mut dir = base.join(session);
    dir.extend(dispatched_parts());
    let _ = fs::create_dir_all(&dir);
}

/// The body of a pointer, written with its fields in this order.
#[derive(Serialize)]
struct PointerOut<'a> {
    v: u32,
    holder_session_id: &'a str,
}

/// Record that `child` (whose header says `child_id`) was dispatched from
/// `holder`: write `<base>/<holder>/ctx/koto/dispatched/<child>`.
///
/// `Ok(true)` when written, `Ok(false)` when `holder` has no dispatched
/// directory here (it predates the record, or lives on another host), which
/// is not an error. The directory is never created. Every component below
/// `base` is opened without following a symlink, the body goes to a
/// dot-named temporary file (mode 0600, create-only) and is renamed into
/// place, replacing an earlier pointer of the same child. The temporary file
/// is removed on every failure.
#[cfg(unix)]
pub fn write_pointer(
    base: &Path,
    holder: &str,
    child: &str,
    child_id: &str,
) -> std::io::Result<bool> {
    unix::write_pointer(base, holder, child, child_id)
}

/// Without directory handles there is no safe write, so no pointer is
/// written on this host.
#[cfg(not(unix))]
pub fn write_pointer(
    _base: &Path,
    _holder: &str,
    _child: &str,
    _child_id: &str,
) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::io::{Error, ErrorKind, Result, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::{dispatched_parts, PointerOut};

    fn c(name: &[u8]) -> Result<CString> {
        CString::new(name).map_err(|_| Error::from(ErrorKind::InvalidInput))
    }

    fn check(ret: libc::c_int) -> Result<libc::c_int> {
        if ret < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(ret)
        }
    }

    /// Open directory `name` under `dir`, following a symlink only when
    /// `nofollow` is false.
    fn open_dir(dir: libc::c_int, name: &CString, nofollow: bool) -> Result<OwnedFd> {
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if nofollow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: `name` is a valid C string; a returned descriptor is owned
        // by nothing else, so `OwnedFd` takes it.
        let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags) })?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Refuse `fd` unless this process's user owns it.
    fn own(fd: &OwnedFd) -> Result<()> {
        // SAFETY: `stat` is plain data, and `fd` is open for the call.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
        if st.st_uid != unsafe { libc::geteuid() } {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        Ok(())
    }

    pub(super) fn write_pointer(
        base: &Path,
        holder: &str,
        child: &str,
        child_id: &str,
    ) -> Result<bool> {
        let mut body = serde_json::to_string(&PointerOut {
            v: 1,
            holder_session_id: child_id,
        })
        .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        body.push('\n');

        // A missing directory anywhere on the way means the holder predates
        // the record (or isn't on this host): nothing to write, nothing to
        // say.
        let opened = (|| -> Result<OwnedFd> {
            let mut dir = open_dir(libc::AT_FDCWD, &c(base.as_os_str().as_bytes())?, false)?;
            for part in std::iter::once(holder).chain(dispatched_parts().map(|p| -> &str { p })) {
                dir = open_dir(dir.as_raw_fd(), &c(part.as_bytes())?, true)?;
                own(&dir)?;
            }
            Ok(dir)
        })();
        let dir = match opened {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };

        let tmp = c(format!(
            ".koto-dispatched-{}",
            crate::engine::types::generate_session_id()
        )
        .as_bytes())?;
        let target = c(child.as_bytes())?;
        let unlink_tmp = || {
            // SAFETY: `tmp` is a valid C string and `dir` is open.
            unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
        };
        // SAFETY: as above; the descriptor is owned by the `File` built from
        // it.
        let fd = check(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        })?;
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if let Err(e) = file
            .write_all(body.as_bytes())
            .and_then(|_| file.sync_all())
        {
            unlink_tmp();
            return Err(e);
        }
        drop(file);
        // SAFETY: both names are valid C strings and `dir` is open.
        let renamed = check(unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                dir.as_raw_fd(),
                target.as_ptr(),
            )
        });
        match renamed {
            Ok(_) => {
                // SAFETY: `dir` is open; a failed sync only loses durability.
                unsafe { libc::fsync(dir.as_raw_fd()) };
                Ok(true)
            }
            Err(e) => {
                unlink_tmp();
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::links::Prefix;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Mem {
        headers: HashMap<String, Option<String>>,
        /// `None` for a holder with no dispatched directory.
        dirs: HashMap<String, Vec<String>>,
        pointers: HashMap<(String, String), String>,
        links: HashMap<String, Vec<LinkBody>>,
    }

    fn link(to: &str, to_id: Option<&str>, at: &str, via: &str) -> LinkBody {
        LinkBody {
            v: 1,
            session: to.to_string(),
            session_id: to_id.map(str::to_string),
            workspace: None,
            prefix: Prefix::default(),
            holder_session_id: None,
            at: at.to_string(),
            was: None,
            via: Some(via.to_string()),
        }
    }

    impl Mem {
        fn session(&mut self, name: &str) {
            self.headers
                .insert(name.to_string(), Some(format!("id-{name}")));
        }

        fn holder(&mut self, name: &str) {
            self.session(name);
            self.dirs.insert(name.to_string(), Vec::new());
        }

        /// `child` is dispatched from `holder`, pointer and link both.
        fn dispatch(&mut self, holder: &str, child: &str, via: &str) {
            self.session(child);
            self.dirs.get_mut(holder).unwrap().push(child.to_string());
            self.pointers.insert(
                (holder.to_string(), child.to_string()),
                format!("id-{child}"),
            );
            self.links.entry(child.to_string()).or_default().push(link(
                holder,
                Some(&format!("id-{holder}")),
                "2026-01-01T00:00:00Z",
                via,
            ));
        }
    }

    impl ReportsSource for Mem {
        fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()> {
            Ok(self.headers.get(name).cloned())
        }

        fn entries(&self, holder: &str) -> Result<Option<Vec<String>>, ()> {
            Ok(self.dirs.get(holder).cloned())
        }

        fn pointer(&self, holder: &str, entry: &str) -> Option<String> {
            self.pointers
                .get(&(holder.to_string(), entry.to_string()))
                .cloned()
        }

        fn links(&self, child: &str) -> Vec<LinkBody> {
            self.links.get(child).cloned().unwrap_or_default()
        }
    }

    fn names(reports: &Reports) -> Vec<&str> {
        reports.reports.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn verified_children_are_listed_sorted_by_name() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "b", "init");
        mem.dispatch("d", "a", "link");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a", "b"]);
        assert_eq!(reports.state, HolderState::Recorded);
        assert!(reports.complete);
        assert_eq!(reports.unverified, 0);
        assert_eq!(reports.session_id.as_deref(), Some("id-d"));
        assert_eq!(reports.reports[0].session_id, "id-a");
        assert_eq!(reports.reports[0].via.as_deref(), Some("link"));
        assert_eq!(
            reports.reports[0].at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
    }

    #[test]
    fn a_holder_without_the_directory_predates_the_record() {
        let mut mem = Mem::default();
        mem.session("d");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.state, HolderState::PredatesRecord);
        assert!(!reports.complete);
        assert!(reports.reports.is_empty());
    }

    #[test]
    fn an_empty_recorded_holder_is_complete() {
        let mut mem = Mem::default();
        mem.holder("d");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.state, HolderState::Recorded);
        assert!(reports.complete);
        assert!(reports.reports.is_empty());
    }

    #[test]
    fn unknown_holder_is_unknown() {
        let mem = Mem::default();
        assert_eq!(read(&mem, "nope").unwrap_err(), ReadError::Unknown);
    }

    #[test]
    fn a_pointer_naming_another_id_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.pointers
            .insert(("d".to_string(), "a".to_string()), "forged".to_string());
        let reports = read(&mem, "d").unwrap();
        assert!(reports.reports.is_empty());
        assert_eq!(reports.unverified, 1);
        assert!(!reports.complete);
    }

    #[test]
    fn a_child_without_a_link_to_the_holder_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.links.remove("a");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
        mem.links.insert(
            "a".to_string(),
            vec![link("d", Some("another-id"), "t", "init")],
        );
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
        assert!(reports.reports.is_empty());
    }

    #[test]
    fn the_link_is_matched_by_id_not_by_its_key_name() {
        // The holder was moved aside: the link names it by its old name but
        // carries its id.
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.links.insert(
            "a".to_string(),
            vec![link("old-name", Some("id-d"), "t", "init")],
        );
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
    }

    #[test]
    fn a_pointer_for_a_missing_session_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.headers.remove("a");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
    }

    #[test]
    fn a_malformed_pointer_or_bad_name_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        // Present in the directory, but no readable body.
        mem.dirs.get_mut("d").unwrap().push("m".to_string());
        // Not a session name.
        mem.dirs.get_mut("d").unwrap().push("bad name".to_string());
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
        assert_eq!(reports.unverified, 2);
    }

    #[test]
    fn a_dot_named_leftover_is_skipped_and_not_counted() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.dirs
            .get_mut("d")
            .unwrap()
            .push(".koto-dispatched-tmp".to_string());
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
        assert_eq!(reports.unverified, 0);
        assert!(reports.complete);
    }

    #[test]
    fn a_child_without_a_header_id_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.headers.insert("a".to_string(), None);
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
    }
}
