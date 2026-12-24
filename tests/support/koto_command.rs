//! The one place a test names the koto binary.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/koto_command.rs"]
//! mod koto_command;
//! ```
//!
//! koto reads its session backend from `KOTO_SESSION_*` before the project
//! config a test writes, so a koto run that inherits the environment of a
//! shell with the cloud backend configured (`KOTO_SESSION_BACKEND=cloud` and
//! the `KOTO_SESSION_CLOUD_*` values) stores its sessions in that shell's
//! bucket, whatever the test set up. Every command built here has each
//! `KOTO_SESSION_*` variable removed; a test that means to exercise a
//! backend sets it on the command it gets back.
//!
//! A test that runs koto through another process (a shell, a tracer) passes
//! that process's command through [`scrub`], since koto inherits what its
//! parent has. `tests/koto_command_env.rs` fails the suite when a test file
//! names the binary anywhere but here, and proves that a cloud backend in
//! the environment never reaches a command built here.
//!
//! It also includes `test_home.rs`, so every test that runs koto starts with
//! a `HOME` of its own.
//!
//! The helpers also remove every `HOST_SESSION_ENV` name
//! (`host_session.rs`), the hosting Claude Code session's id and
//! `/workflows` directory, so a crate that only runs the binary can't hand
//! the caller's identity to koto. A test that wants one set, such as a
//! fixture session id, sets it on the command it gets back.

#![allow(dead_code)]

// A crate that also includes `host_session.rs` loads it twice; the second
// copy finds the home already redirected and does nothing.
#[allow(clippy::duplicate_mod)]
#[path = "test_home.rs"]
mod test_home;

// The one list of host variables, shared with the crates that include it
// directly. Its load-time clear runs in this crate too; a crate that also
// includes it clears an already clear environment again.
#[allow(clippy::duplicate_mod)]
#[path = "host_session.rs"]
mod host_session;

use std::ffi::OsString;
use std::path::PathBuf;

/// The prefix every session-backend variable koto reads shares.
pub const SESSION_ENV_PREFIX: &str = "KOTO_SESSION_";

/// The build settings `koto next --tick-env` takes. A tick whose caller sets
/// one that doesn't reach its commands adds `command_env_notice` to its
/// response, so a test runner that sets one (CI's toolchain setup sets
/// `CARGO_INCREMENTAL`) would change every response a test compares. Every
/// command built here has them removed; a test about them sets them on the
/// command it gets back.
pub const TICK_ENV_NAMES: [&str; 7] = [
    "CARGO_BUILD_JOBS",
    "CARGO_INCREMENTAL",
    "RUSTUP_TOOLCHAIN",
    "GOMAXPROCS",
    "GOTOOLCHAIN",
    "CARGO_TARGET_DIR",
    "GOTMPDIR",
];

/// The `KOTO_SESSION_*` names set in this process's environment, which a
/// child would otherwise inherit.
pub fn session_env_names() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_string_lossy().starts_with(SESSION_ENV_PREFIX))
        .collect()
}

/// The path of the koto binary under test, for a template command or a
/// `PATH` entry. Build the process that runs it with [`koto`], [`koto_std`]
/// or [`scrub`].
pub fn koto_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_koto"))
}

/// A koto command with no `KOTO_SESSION_*` or host-session variable
/// inherited.
pub fn koto() -> assert_cmd::Command {
    assert_cmd::Command::from_std(koto_std())
}

/// [`koto`] as a `std::process::Command`, for a test that spawns koto and
/// keeps the child running.
pub fn koto_std() -> std::process::Command {
    let mut cmd = std::process::Command::new(koto_bin());
    scrub(&mut cmd);
    cmd
}

/// Removes every inherited `KOTO_SESSION_*` variable, the tick settings and
/// every `HOST_SESSION_ENV` name from `cmd`, for a process that runs koto
/// itself. Set a variable on `cmd` after this call, not before: this removes
/// a host-session name whether or not it is set.
pub fn scrub(cmd: &mut std::process::Command) -> &mut std::process::Command {
    for name in session_env_names() {
        cmd.env_remove(name);
    }
    for name in TICK_ENV_NAMES {
        cmd.env_remove(name);
    }
    for name in host_session::HOST_SESSION_ENV {
        cmd.env_remove(name);
    }
    // The harness marks a background session with it, and a typed answer
    // is refused under that mark; a test sets it when it means to.
    cmd.env_remove("CLAUDE_CODE_SESSION_ATTENDED");
    // The koto root and the agent's anchors, which `test_home.rs` removes
    // from the test process; removed here too, so a command whose parent
    // kept them can't reach that root or link into that agent's tree. The
    // cloud credentials stay: the cloud suites run on them, and with no
    // `KOTO_SESSION_*` and no `KOTO_HOME` nothing selects the backend.
    cmd.env_remove("KOTO_HOME");
    for name in test_home::ANCHOR_ENV_NAMES {
        cmd.env_remove(name);
    }
    cmd.env(TEST_ACCOUNT_HOME, test_account_home());
    cmd
}

/// The variable a debug koto reads as the account home in place of the
/// account database's (`decisions::prompt::account_home`). A command that
/// clears its environment sets it again.
pub const TEST_ACCOUNT_HOME: &str = "KOTO_TEST_ACCOUNT_HOME";

/// This test process's stand-in account home: a temporary directory, made
/// on first use, that every debug koto the tests run reads harness records
/// under, so no test writes into the real `~/.claude/projects`. A release
/// koto ignores it; see `prompt_fixture::records_root`.
pub fn test_account_home() -> PathBuf {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!(
            "koto-test-account-home-{}-{nanos:x}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join(".claude/projects")).unwrap();
        dir
    })
    .clone()
}
