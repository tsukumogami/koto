//! Gives every test process a home directory of its own, so no test reads
//! or writes the home of the user running the suite.
//!
//! koto keeps two things under the home directory: `get_or_create_machine_id`
//! writes `machine.id` into `~/.koto/config.toml`, the developer's live koto
//! config, and the template cache goes to `$XDG_CACHE_HOME/koto` or
//! `~/.cache/koto`, which the developer's own koto runs share. A test that
//! reaches either without a `HOME` of its own writes there.
//!
//! As its binary loads, this module creates a temporary directory, points
//! `HOME` at it and removes `XDG_CACHE_HOME`, so the cache follows `HOME`,
//! and removes the directory when the process exits. It runs before `main`
//! while the process has one thread, as `host_session.rs` does. A koto run a
//! test starts inherits that `HOME` unless the test gives it its own. It
//! also removes `KOTO_SESSIONS_BASE` and every `KOTO_SESSION_*` variable,
//! which point koto's session store elsewhere: a koto gate sets the first on
//! the suites it starts, and a shell configured for the cloud backend sets
//! the others. It also sets `KOTO_TEST_HOME`, which a re-run of the test
//! binary inherits: a process that finds it set keeps the `HOME` and the
//! store variables its parent gave it, but only when the marker names the
//! `HOME` it was given and that is a directory under the system temp
//! directory: a marker exported by a shell, beside the real `HOME`, is
//! ignored and the home redirected as usual. The redirect also removes
//! `KOTO_HOME` and the anchor variables `KOTO_ANCHOR` and
//! `KOTO_DISPATCHER_ANCHOR`.
//!
//! `koto_command.rs` and `host_session.rs` include it, so every test that
//! runs koto gets it without naming it; a test crate that includes neither
//! includes it directly, and `src/lib.rs` includes it for the unit tests.
//! `tests/test_home_env.rs` fails the suite when a test crate doesn't get it,
//! and proves that a machine id written in-process and a template compiled
//! by the koto binary land outside the `HOME` the process started with.
//! `tests/session_store_env.rs` proves that a test process started with the
//! store variables set sees none of them.
//!
//! Unix only: on Windows `dirs::home_dir` doesn't read `HOME`.
//!
//! A test that needs a `HOME` other than the process's sets it with
//! [`HomeGuard`], or itself while it holds [`lock_home`]. `cargo test` runs
//! the tests of one binary on several threads of one process, and `HOME`
//! belongs to the process, so the guard holds that one lock for as long as
//! `HOME` is changed.
//!
//! A test that starts its own binary again, and needs that re-run to keep the
//! store or anchor variables it is given, takes the command from
//! [`rerun_this_binary`], not from `current_exe` directly. The re-run keeps
//! them only while its `HOME` is the directory the marker names, and the
//! `HOME` it would inherit is another test's whenever one holds the guard. A
//! test that gives the re-run a `HOME` of its own sets the marker with it. A
//! re-run that gives the same result from a fresh home needs neither.

#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Set once a process's home is redirected; its children inherit it.
pub const TEST_HOME_ENV: &str = "KOTO_TEST_HOME";

/// The local session directory koto uses in place of the one under `HOME`.
const SESSIONS_BASE_ENV: &str = "KOTO_SESSIONS_BASE";

/// The prefix of every session-backend variable koto reads.
const SESSION_ENV_PREFIX: &str = "KOTO_SESSION_";

/// The variables naming the agent session's anchor and its dispatcher's,
/// which koto links new sessions and anchors to.
pub const ANCHOR_ENV_NAMES: [&str; 2] = ["KOTO_ANCHOR", "KOTO_DISPATCHER_ANCHOR"];

/// Whether this process was started by a test process that already
/// redirected its home: the marker names the `HOME` it was given, a
/// directory under the system temp directory. A marker alone isn't
/// enough. A shell that exports it, or a run that inherits one from
/// elsewhere, would otherwise keep the real `HOME`, `KOTO_HOME` and store
/// variables, and a cloud-configured `KOTO_HOME` reaches the real bucket
/// (koto#1040).
fn inherited_home_is_ours() -> bool {
    let (Some(marker), Some(home)) = (std::env::var_os(TEST_HOME_ENV), std::env::var_os("HOME"))
    else {
        return false;
    };
    let marker = PathBuf::from(marker);
    marker.as_os_str() == home && marker.starts_with(std::env::temp_dir()) && marker.is_dir()
}

/// Held by every test that changes `HOME`, for as long as it is changed.
static HOME_LOCK: Mutex<()> = Mutex::new(());

/// Takes the one lock for changing `HOME` in this process. A test that
/// panicked while it held the lock poisons it. The `()` inside can't be left
/// half-changed, so the poison is ignored and the next test goes on.
///
/// The lock isn't reentrant: a test takes it once, here or through
/// [`HomeGuard::set`], never both.
pub fn lock_home() -> MutexGuard<'static, ()> {
    HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Points `HOME` at a directory for one test, and restores it on drop, a
/// panic's unwind included. Holds [`lock_home`] meanwhile, so tests that set
/// `HOME` run one after another. A test that uses `HOME` without setting it
/// doesn't wait for the lock: it can see another test's `HOME` and write there,
/// so point this at a directory that can be written to.
pub struct HomeGuard {
    prev: Option<OsString>,
    // Released after `drop` below has restored `HOME`: a struct's fields are
    // dropped once its own `drop` returns.
    _lock: MutexGuard<'static, ()>,
}

impl HomeGuard {
    pub fn set(path: &Path) -> Self {
        let lock = lock_home();
        let prev = std::env::var_os("HOME");
        std::env::set_var("HOME", path);
        HomeGuard { prev, _lock: lock }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
    }
}

/// A command that starts this test binary again with the home this process
/// was given at load, whatever another test has `HOME` set to when it starts.
/// Use it for every re-run that is meant to keep its environment: one that
/// inherits another test's `HOME` takes itself for a fresh start and removes
/// the store variables it was given (see the module's text). It takes no
/// lock, so a test that holds [`lock_home`] can call it.
///
/// # Panics
///
/// When the marker isn't set, rather than let the re-run inherit `HOME`. The
/// module sets it before `main`, so a test removed it. On Windows nothing
/// redirects the home or sets the marker, so the command is left as it is.
pub fn rerun_this_binary() -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    if cfg!(unix) {
        let home = std::env::var_os(TEST_HOME_ENV).unwrap_or_else(|| {
            panic!(
                "{TEST_HOME_ENV} isn't set, so a re-run of this test binary \
                 can't be given this process's home; test_home.rs sets it as \
                 the binary loads, so a test must have removed it"
            )
        });
        cmd.env("HOME", home);
    }
    cmd
}

/// The directory this process created, removed at exit.
static CREATED: OnceLock<PathBuf> = OnceLock::new();

#[cfg(unix)]
extern "C" fn redirect_home() {
    if inherited_home_is_ours() {
        return;
    }
    let dir = match tempfile::Builder::new().prefix("koto-test-home-").tempdir() {
        Ok(dir) => dir.keep(),
        Err(e) => {
            eprintln!("test_home: cannot create a home for this test process: {e}");
            std::process::abort();
        }
    };
    std::env::set_var("HOME", &dir);
    // A KOTO_HOME from the shell would move the koto root past this HOME,
    // and its config.toml can select the cloud backend.
    std::env::remove_var("KOTO_HOME");
    // An agent's shell names its anchor and its dispatcher's: a koto run
    // that inherits them links what it creates into that agent's tree.
    for name in ANCHOR_ENV_NAMES {
        std::env::remove_var(name);
    }
    std::env::remove_var("XDG_CACHE_HOME");
    // The session store follows these before HOME: a koto gate sets
    // KOTO_SESSIONS_BASE on every command it runs, and a shell can carry a
    // cloud backend in KOTO_SESSION_*. A test that wants a store sets it on
    // the command it runs.
    let store_vars: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            let name = name.to_string_lossy();
            name == SESSIONS_BASE_ENV || name.starts_with(SESSION_ENV_PREFIX)
        })
        .collect();
    for name in store_vars {
        std::env::remove_var(name);
    }
    std::env::set_var(TEST_HOME_ENV, &dir);
    let _ = CREATED.set(dir);
    // SAFETY: registers a plain `extern "C"` function with no arguments.
    unsafe {
        libc::atexit(remove_home);
    }
}

#[cfg(unix)]
extern "C" fn remove_home() {
    if let Some(dir) = CREATED.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(unix)]
#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
static REDIRECT_ON_LOAD: extern "C" fn() = redirect_home;
