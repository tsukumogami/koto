//! Finding the event sink and making one call to it.
//!
//! The event sink is an optional executable at a fixed path under the
//! user's home, `$HOME/.local/libexec/fleet/event-sink`. koto hands it a
//! batch of session records on stdin and reads only its exit status. This
//! module answers two questions and nothing else: is there a sink koto may
//! run ([`discover`]), and what did one call do ([`send`]). What to send
//! and what to do about the answer belong to `queue`.
//!
//! ## Trust
//!
//! koto runs the sink on local ownership alone. The directory is resolved
//! to its canonical path, and every directory from there up to `/` must be
//! owned by the user or by root and writable by nobody else. The file must
//! be a regular file, not a symlink, owned by the user, executable, and
//! writable by nobody else. The sink is run by that canonical path, so only
//! the user or root could swap a component between the check and the run.
//! The file is checked again just before each run. `koto config sink`
//! reports what discovery finds, through the same function the sender's
//! lookup calls, and which check refused the sink when one did.
//!
//! No variable can point koto at another program. `HOME` locates the fixed
//! path, and `FLEET_EVENT_SINK=off` turns sending off; no other value of it
//! is read, and nothing else is.
//!
//! ## The call
//!
//! `event-sink send --scope koto-journal [--carry N]`, one record per line
//! on stdin. The sink runs in its own process group with `/` as its working
//! directory, no stdout or stderr, and an environment cleared to a short
//! allowlist, so a credential in the user's shell never reaches it. A call
//! that outlives its deadline is ended by killing that group and no other.
//!
//! A chunk can be larger than a pipe buffer, so stdin is fed by a thread of
//! its own while the calling thread watches the deadline. That thread is
//! joined only once it has finished. After an on-time exit it is given a
//! moment; after a kill, or if a child the sink left behind still holds the
//! pipe, it is left parked, which costs nothing and ends with the process.

use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

/// The sink's path under the home directory.
const SINK_DIR: &str = ".local/libexec/fleet";
const SINK_FILE: &str = "event-sink";

/// The one variable that switches sending, and the one value that does.
pub(crate) const SWITCH_ENV: &str = "FLEET_EVENT_SINK";
const SWITCH_OFF: &str = "off";

/// The scope koto's records are sent under.
const SCOPE: &str = "koto-journal";

/// The variables the sink is started with, each only when it is set. The
/// first six are what a program needs to find its files and print text;
/// the last three are the identity the sink stamps each record with.
const ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "CLAUDE_CODE_SESSION_ID",
    "NIWA_DISPATCH_ID",
    "NIWA_WORKSPACE",
];

/// How long a killed call's process group is given to empty.
const GROUP_EXIT_WAIT: Duration = Duration::from_millis(100);

/// How long a call that ended on time waits for its stdin writer before
/// leaving it, within the call's deadline.
const WRITER_WAIT: Duration = Duration::from_millis(50);

/// The canonical path of a sink that passed discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SinkPath(PathBuf);

impl SinkPath {
    /// A sink at `path`, for a test that installs its own.
    #[cfg(test)]
    pub(crate) fn for_test(path: PathBuf) -> Self {
        SinkPath(path)
    }
}

/// What one call to the sink did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Exit 0: the records were posted.
    Posted,
    /// Exit 2: sending is off at the sink.
    Off,
    /// Exit 3: the sink dropped the records.
    Dropped,
    /// Exit 4: posted, with some records invalid.
    PostedSomeInvalid,
    /// Exit 1, the contract's usage error, and with it any other code or a
    /// death by a signal koto didn't send: the call failed in a way the
    /// contract gives no further meaning to. Named for the one case the
    /// contract does name.
    Usage,
    /// The call outlived its deadline and its group was killed, or koto
    /// couldn't wait on it.
    Killed,
    /// The sink couldn't be started, or no longer passed its check.
    SpawnFailed,
}

/// Why a check refused a path on the way to the sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Owned by `uid`: not the user, nor root for a directory.
    Owner { uid: u32 },
    /// Writable by group or others, or, for the sink itself, with no
    /// execute bit. `mode` is the permission bits.
    Mode { mode: u32 },
    /// The sink is a symlink.
    Symlink,
    /// The sink is not a regular file.
    NotRegularFile,
    /// The sink's directory is not a directory.
    NotDirectory,
    /// The path couldn't be read.
    Unreadable { error: String },
}

/// What discovery found. Only [`Discovery::Accepted`] is a sink koto runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Discovery {
    /// The switch variable says `off`.
    Off,
    /// `HOME` is unset or not absolute, so there is no fixed path.
    NoHome,
    /// Nothing at the fixed path `path`.
    NotInstalled { path: PathBuf },
    /// A sink is at `sink`, and `path`, the sink or a directory above it,
    /// failed a check for `reason`.
    Refused {
        sink: PathBuf,
        path: PathBuf,
        reason: Refusal,
    },
    /// A sink koto may run.
    Accepted(SinkPath),
}

impl Discovery {
    /// The sink, when discovery accepted one. A unit test's lookup is the
    /// thread's own, so only the real lookup calls this.
    #[cfg_attr(test, allow(dead_code))]
    fn accepted(self) -> Option<SinkPath> {
        match self {
            Discovery::Accepted(sink) => Some(sink),
            _ => None,
        }
    }
}

impl SinkPath {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

/// Why the file whose metadata is `meta` is not a sink `uid` may run, or
/// `Ok` when it is: a regular file (never a symlink: `meta` comes from
/// `lstat`), owned by `uid`, with an execute bit, and with no write bit for
/// group or others. The owner must be `uid` itself, so a koto running as
/// root refuses a sink another user owns.
pub(crate) fn check_file(meta: &std::fs::Metadata, uid: u32) -> Result<(), Refusal> {
    let mode = meta.permissions().mode();
    if meta.file_type().is_symlink() {
        Err(Refusal::Symlink)
    } else if !meta.file_type().is_file() {
        Err(Refusal::NotRegularFile)
    } else if meta.uid() != uid {
        Err(Refusal::Owner { uid: meta.uid() })
    } else if mode & 0o111 == 0 || mode & 0o022 != 0 {
        Err(Refusal::Mode {
            mode: mode & 0o7777,
        })
    } else {
        Ok(())
    }
}

/// Whether the file whose metadata is `meta` is a sink `uid` may run (see
/// [`check_file`]).
pub(crate) fn trusted(meta: &std::fs::Metadata, uid: u32) -> bool {
    check_file(meta, uid).is_ok()
}

/// Why the directory whose metadata is `meta` is not one a sink may sit
/// under, or `Ok` when it is: a directory owned by `uid` or by root, with
/// no write bit for group or others. A sticky world-writable directory such
/// as `/tmp` fails: its write bit is what matters, not who may delete from
/// it.
pub(crate) fn check_dir(meta: &std::fs::Metadata, uid: u32) -> Result<(), Refusal> {
    let mode = meta.permissions().mode();
    if !meta.file_type().is_dir() {
        Err(Refusal::NotDirectory)
    } else if meta.uid() != uid && meta.uid() != 0 {
        Err(Refusal::Owner { uid: meta.uid() })
    } else if mode & 0o022 != 0 {
        Err(Refusal::Mode {
            mode: mode & 0o7777,
        })
    } else {
        Ok(())
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether `e` means there is nothing at the path: no such entry, or a
/// component that isn't a directory.
fn is_absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR)
}

/// What discovery finds under `home` for a koto running as `uid`.
///
/// `switch` is the value of the switch variable. Nothing here reads the
/// environment, so the checks can be tested against any directory.
fn discover_in(
    home: Option<&std::ffi::OsStr>,
    switch: Option<&std::ffi::OsStr>,
    uid: u32,
) -> Discovery {
    if switch.is_some_and(|v| v == SWITCH_OFF) {
        return Discovery::Off;
    }
    let Some(home) = home.map(Path::new).filter(|h| h.is_absolute()) else {
        return Discovery::NoHome;
    };
    let fixed = home.join(SINK_DIR);
    // Resolve the directory first, so every check below is of the path the
    // sink will be run by, with no symlink left in it to swap.
    let dir = match std::fs::canonicalize(&fixed) {
        Ok(dir) => dir,
        Err(e) if is_absent(&e) => {
            return Discovery::NotInstalled {
                path: fixed.join(SINK_FILE),
            }
        }
        Err(e) => {
            return Discovery::Refused {
                sink: fixed.join(SINK_FILE),
                path: fixed,
                reason: Refusal::Unreadable {
                    error: e.to_string(),
                },
            }
        }
    };
    let path = dir.join(SINK_FILE);
    let refused = |at: &Path, reason| Discovery::Refused {
        sink: path.clone(),
        path: at.to_path_buf(),
        reason,
    };
    let unreadable = |at: &Path, e: std::io::Error| {
        refused(
            at,
            Refusal::Unreadable {
                error: e.to_string(),
            },
        )
    };
    // A directory that fails a check refuses only a sink that is there:
    // with no file at the path, nothing is installed.
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if is_absent(&e) => return Discovery::NotInstalled { path },
        Err(e) => return unreadable(&path, e),
    }
    let mut ancestor = Some(dir.as_path());
    while let Some(d) = ancestor {
        match std::fs::symlink_metadata(d) {
            Ok(meta) => {
                if let Err(reason) = check_dir(&meta, uid) {
                    return refused(d, reason);
                }
            }
            Err(e) => return unreadable(d, e),
        }
        ancestor = d.parent();
    }
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => match check_file(&meta, uid) {
            Ok(()) => Discovery::Accepted(SinkPath(path)),
            Err(reason) => refused(&path, reason),
        },
        Err(e) if is_absent(&e) => Discovery::NotInstalled { path },
        Err(e) => unreadable(&path, e),
    }
}

/// What discovery finds for this process, looked at now. The sender's
/// lookup ([`discover`]) caches this once per process; `koto config sink`
/// reports it. It runs nothing and writes nothing.
pub(crate) fn diagnose() -> Discovery {
    discover_in(
        std::env::var_os("HOME").as_deref(),
        std::env::var_os(SWITCH_ENV).as_deref(),
        euid(),
    )
}

/// The sink koto may run, found once per process on the first lookup.
/// `None` when there is none, when it fails a check, or when the switch
/// variable says `off`.
#[cfg(not(test))]
pub(crate) fn discover() -> Option<SinkPath> {
    static FOUND: std::sync::OnceLock<Option<SinkPath>> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| diagnose().accepted()).clone()
}

// A unit test never looks at the real home: its thread has no sink until it
// installs one.
#[cfg(test)]
thread_local! {
    static TEST_SINK: std::cell::RefCell<Option<SinkPath>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn discover() -> Option<SinkPath> {
    TEST_SINK.with(|s| s.borrow().clone())
}

/// Give this thread a sink, or take it away.
#[cfg(test)]
pub(crate) fn set_sink_for_test(sink: Option<SinkPath>) {
    TEST_SINK.with(|s| *s.borrow_mut() = sink);
}

/// Call the sink once with `lines`, one record each, and `carry` as its
/// `--carry` when it is above zero. The call is ended at `deadline`.
///
/// The sink's own check is repeated first, so a file replaced since
/// discovery is not run. koto reads nothing but the exit status.
pub(crate) fn send(path: &SinkPath, lines: &[&str], carry: u64, deadline: Instant) -> Outcome {
    match std::fs::symlink_metadata(&path.0) {
        Ok(meta) if trusted(&meta, euid()) => {}
        _ => return Outcome::SpawnFailed,
    }
    let mut cmd = Command::new(&path.0);
    cmd.args(["send", "--scope", SCOPE]);
    if carry > 0 {
        cmd.arg("--carry").arg(carry.to_string());
    }
    cmd.env_clear();
    for name in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // A group of its own, so a timeout can end the sink and whatever
        // it started without touching koto's own group.
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return Outcome::SpawnFailed,
    };
    // The group id is the child's pid, since it leads its own group.
    let pgid = i32::try_from(child.id()).unwrap_or(0);

    // A chunk can be larger than a pipe buffer, so the thread that watches
    // the deadline can't also be the one writing. The writer owns the
    // bytes and the pipe; a sink that stops reading ends it with EPIPE.
    let mut payload = Vec::with_capacity(lines.iter().map(|l| l.len() + 1).sum());
    for line in lines {
        payload.extend_from_slice(line.as_bytes());
        payload.push(b'\n');
    }
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
            // Dropping `stdin` closes the pipe, which is the sink's EOF.
        })
    });

    let wait = deadline.saturating_duration_since(Instant::now());
    let outcome = match child.wait_timeout(wait) {
        Ok(Some(status)) => match status.code() {
            Some(0) => Outcome::Posted,
            Some(2) => Outcome::Off,
            Some(3) => Outcome::Dropped,
            Some(4) => Outcome::PostedSomeInvalid,
            _ => Outcome::Usage,
        },
        // Out of time, or the wait itself failed: end the call.
        Ok(None) | Err(_) => {
            kill_group(pgid);
            let _ = child.wait();
            crate::action::wait_for_group_exit(pgid, GROUP_EXIT_WAIT);
            Outcome::Killed
        }
    };

    // The writer has finished, or will as soon as the pipe's last reader is
    // gone. A sink that exited on time but left a child holding the pipe
    // could block it for good, so the writer is never waited on without a
    // bound: a parked thread costs nothing and ends with the process.
    //
    // After a kill it isn't waited on at all. The group is gone, so its
    // write has already failed, and the time past the deadline is spoken
    // for: the group wait above and the drop count's lock are what the
    // flush's 3.0 s allows. A call that ended on time gives the writer a
    // moment, never past the deadline.
    if let Some(writer) = writer {
        if outcome != Outcome::Killed {
            let until = (Instant::now() + WRITER_WAIT).min(deadline);
            while !writer.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if writer.is_finished() {
            let _ = writer.join();
        }
    }
    outcome
}

/// SIGKILL the group `pgid`, the one the sink was started in. Sent only to
/// a group id above 1: 0 would be koto's own group and 1 is init's.
fn kill_group(pgid: i32) {
    if pgid > 1 {
        // SAFETY: SIGKILL to the process group this module created for the
        // sink it spawned; `pgid` is that child's pid.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn meta(path: &Path) -> std::fs::Metadata {
        std::fs::symlink_metadata(path).unwrap()
    }

    #[test]
    fn check_file_requires_the_owner_a_regular_file_an_execute_bit_and_no_shared_write() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("sink");
        std::fs::write(&file, "x").unwrap();
        let me = euid();
        let with = |mode: u32| {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            meta(&file)
        };
        let mode = |mode: u32| Err(Refusal::Mode { mode });
        assert_eq!(check_file(&with(0o700), me), Ok(()));
        assert_eq!(check_file(&with(0o755), me), Ok(()));
        assert_eq!(check_file(&with(0o500), me), Ok(()));
        assert!(trusted(&with(0o700), me));
        // No execute bit.
        assert_eq!(check_file(&with(0o600), me), mode(0o600));
        assert!(!trusted(&with(0o600), me));
        // Writable by group, or by others.
        assert_eq!(check_file(&with(0o770), me), mode(0o770));
        assert_eq!(check_file(&with(0o702), me), mode(0o702));
        // Owned by someone else: checked through the uid argument, so no
        // chown is needed. A root koto refuses a user's sink too.
        let owner = Err(Refusal::Owner { uid: me });
        assert_eq!(check_file(&with(0o700), me.wrapping_add(1)), owner);
        if me != 0 {
            assert_eq!(check_file(&with(0o700), 0), owner);
        }
        // A directory and a symlink are not regular files.
        assert_eq!(
            check_file(&meta(tmp.path()), me),
            Err(Refusal::NotRegularFile)
        );
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(check_file(&meta(&link), me), Err(Refusal::Symlink));
        assert!(!trusted(&meta(&link), me));
    }

    #[test]
    fn check_dir_allows_the_user_or_root_and_no_shared_write() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let me = euid();
        let with = |mode: u32| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            meta(&dir)
        };
        let mode = |mode: u32| Err(Refusal::Mode { mode });
        assert_eq!(check_dir(&with(0o700), me), Ok(()));
        assert_eq!(check_dir(&with(0o755), me), Ok(()));
        assert_eq!(check_dir(&with(0o775), me), mode(0o775));
        assert_eq!(check_dir(&with(0o757), me), mode(0o757));
        // Sticky and world-writable, as `/tmp` is.
        assert_eq!(check_dir(&with(0o1777), me), mode(0o1777));
        // Another user's directory, unless that user is root.
        let other = if me == 0 { 1 } else { me.wrapping_add(1) };
        assert_eq!(
            check_dir(&with(0o755), other),
            Err(Refusal::Owner { uid: me })
        );
        // A file where a directory should be.
        let file = tmp.path().join("f");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(check_dir(&meta(&file), me), Err(Refusal::NotDirectory));
        // The root directory is root's and passes for anyone.
        if meta(Path::new("/")).permissions().mode() & 0o022 == 0 {
            assert_eq!(check_dir(&meta(Path::new("/")), me), Ok(()));
        }
    }

    // The checks on a real layout (a passing sink, a symlink, a writable
    // file or parent, a home under a sticky directory, the switch's other
    // values) are driven through the koto binary in
    // `tests/event_sink_discovery_test.rs`, where the build directory gives
    // a home whose ancestors pass. Here: the answers that need no layout
    // that passes, and an owner, which needs a uid other than the file's.
    #[test]
    fn discovery_says_why_it_finds_no_sink() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let me = euid();
        let sink = home.join(SINK_DIR).join(SINK_FILE);
        let at = |home: &Path, uid: u32| discover_in(Some(home.as_os_str()), None, uid);
        assert_eq!(discover_in(None, None, me), Discovery::NoHome);
        assert_eq!(
            discover_in(Some(OsStr::new("relative/home")), None, me),
            Discovery::NoHome
        );
        // A home with no sink directory, then with an empty one. The
        // temporary directory above this home fails the directory check,
        // and still nothing is refused: no sink is there.
        let none = Discovery::NotInstalled { path: sink.clone() };
        assert_eq!(at(&home, me), none);
        std::fs::create_dir_all(home.join(SINK_DIR)).unwrap();
        assert_eq!(at(&home, me), none);
        // The switch is read before anything else.
        assert_eq!(
            discover_in(Some(home.as_os_str()), Some(OsStr::new("off")), me),
            Discovery::Off
        );
        // A sink under directories another user owns is refused at the
        // first one that isn't that user's or root's: the sink's own.
        std::fs::write(&sink, "x").unwrap();
        std::fs::set_permissions(&sink, std::fs::Permissions::from_mode(0o700)).unwrap();
        if me != 0 {
            assert_eq!(
                at(&home, me.wrapping_add(1)),
                Discovery::Refused {
                    sink: sink.clone(),
                    path: home.join(SINK_DIR),
                    reason: Refusal::Owner { uid: me },
                }
            );
        }
        // The fixed directory is a file, so nothing can be installed in it.
        let flat = home.join("flat");
        std::fs::create_dir_all(flat.join(".local/libexec")).unwrap();
        std::fs::write(flat.join(SINK_DIR), "x").unwrap();
        assert_eq!(
            at(&flat, me),
            Discovery::NotInstalled {
                path: flat.join(SINK_DIR).join(SINK_FILE)
            }
        );
    }

    #[test]
    fn send_maps_exit_codes_and_refuses_a_file_that_no_longer_passes() {
        use crate::telemetry::event_sink_stub::Stub;
        let tmp = tempfile::tempdir().unwrap();
        let stub = Stub::install(&tmp.path().join("sink"), &tmp.path().join("ctl"));
        let sink = SinkPath(stub.path.clone());
        let later = || Instant::now() + Duration::from_secs(60);
        let cases = [
            (0, Outcome::Posted),
            (1, Outcome::Usage),
            (2, Outcome::Off),
            (3, Outcome::Dropped),
            (4, Outcome::PostedSomeInvalid),
            (9, Outcome::Usage),
        ];
        let codes: Vec<i32> = cases.iter().map(|(code, _)| *code).collect();
        stub.exit_codes(&codes);
        for (code, outcome) in cases {
            assert_eq!(send(&sink, &["{}"], 0, later()), outcome, "exit {code}");
        }
        // The arguments, the carry and the lines arrive as sent.
        assert_eq!(
            send(&sink, &["{\"a\":1}", "{\"b\":2}"], 7, later()),
            Outcome::Usage
        );
        let calls = stub.calls();
        assert_eq!(calls.len(), 7);
        assert_eq!(calls[0].argv, vec!["send", "--scope", "koto-journal"]);
        assert_eq!(calls[0].carry(), None);
        assert_eq!(
            calls[6].argv,
            vec!["send", "--scope", "koto-journal", "--carry", "7"]
        );
        assert_eq!(calls[6].lines, vec!["{\"a\":1}", "{\"b\":2}"]);

        // A file that no longer passes its check is not run.
        std::fs::set_permissions(&stub.path, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(send(&sink, &["{}"], 0, later()), Outcome::SpawnFailed);
        std::fs::remove_file(&stub.path).unwrap();
        assert_eq!(send(&sink, &["{}"], 0, later()), Outcome::SpawnFailed);
        assert_eq!(stub.call_count(), 7);
    }

    #[test]
    fn send_kills_a_call_that_outlives_its_deadline() {
        use crate::telemetry::event_sink_stub::Stub;
        let tmp = tempfile::tempdir().unwrap();
        let stub = Stub::install(&tmp.path().join("sink"), &tmp.path().join("ctl"));
        stub.sleeps(&["120"]);
        let started = Instant::now();
        let outcome = send(
            &SinkPath(stub.path.clone()),
            &["{}"],
            0,
            Instant::now() + Duration::from_millis(1500),
        );
        assert_eq!(outcome, Outcome::Killed);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
        let calls = stub.calls();
        assert_eq!(calls.len(), 1);
        assert!(!calls[0].done, "the call ran to its own exit");
    }
}
