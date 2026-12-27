//! Clears the cloud credentials from the library's unit test process.
//!
//! `test_home.rs` clears every `KOTO_SESSION_*` variable as a test binary
//! loads, but koto also takes its cloud credentials from `AWS_ACCESS_KEY_ID`
//! and `AWS_SECRET_ACCESS_KEY` when its own are unset. It can't clear those
//! for every binary: `tests/cloud_integration_test.rs` gets its credentials
//! from its caller. No unit test does, so `src/lib.rs` includes this module
//! under `#[cfg(test)]`, and it removes every `AWS_*` variable before `main`,
//! while the process has one thread. A unit test that needs one sets it, in
//! the process that reads it: a test that runs this binary again as a child
//! can't pass one along, since the child clears them as it loads.
//!
//! The test below fails when either cleanup is gone. It is here, in the
//! library's binary, because `tests/session_store_env.rs` shows the same only
//! for a binary of its own. It would go with this module, so
//! `tests/test_home_env.rs` fails when `src/lib.rs` stops including it.
//!
//! Unix only, as `test_home.rs` is.

/// The prefix of the credential variables.
const AWS_PREFIX: &str = "AWS_";

extern "C" fn remove_credentials() {
    let names: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_string_lossy().starts_with(AWS_PREFIX))
        .collect();
    for name in names {
        std::env::remove_var(name);
    }
}

#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
static REMOVE_ON_LOAD: extern "C" fn() = remove_credentials;

/// Set on a re-run of this binary, so the probe reports only there.
const PROBE: &str = "KOTO_TEST_LIB_ENV_PROBE";

/// Names koto doesn't read, under the two prefixes. Never use a real
/// setting's name here: a broken cleanup would hand it to the library.
const MARKERS: [&str; 2] = ["AWS_TEST_MARKER", "KOTO_SESSION_TEST_MARKER"];

/// The store variables [`seen_by_a_library_test`] gives the re-run. That
/// function sets them by name, so a store variable added there goes here too.
const STORE: [&str; 3] = [
    "KOTO_HOME",
    "KOTO_SESSIONS_BASE",
    "KOTO_SESSION_TEST_MARKER",
];

/// Prints the names, never the values, of the store and credential variables
/// this process has. Does nothing outside the re-run.
#[test]
fn probe_prints_the_store_and_credential_variables() {
    if std::env::var_os(PROBE).is_none() {
        return;
    }
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        let chosen = ["KOTO_HOME", "KOTO_SESSIONS_BASE"].contains(&&*name);
        if chosen || name.starts_with("KOTO_SESSION_") || name.starts_with(AWS_PREFIX) {
            println!("saw {name}");
        }
    }
}

/// What a library test sees when the shell that starts this binary has the
/// markers, a `KOTO_HOME` and a `KOTO_SESSIONS_BASE`. With `redirected`, the binary starts as a test
/// process's child does, which keeps the store variables it was given.
fn seen_by_a_library_test(redirected: bool) -> Vec<String> {
    let scratch = tempfile::tempdir().unwrap();
    let probe = concat!(
        module_path!(),
        "::probe_prints_the_store_and_credential_variables"
    );
    let probe = probe.split_once("::").unwrap().1;
    let mut cmd = crate::test_home::rerun_this_binary();
    cmd.args(["--exact", "--nocapture", probe])
        .env(PROBE, "1")
        .env("KOTO_HOME", scratch.path())
        .env("KOTO_SESSIONS_BASE", scratch.path())
        .envs(MARKERS.map(|name| (name, "1")));
    if !redirected {
        cmd.env_remove(crate::test_home::TEST_HOME_ENV);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the probe didn't run:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut seen: Vec<String> = stdout
        .lines()
        .filter_map(|line| line.split_once("saw "))
        .map(|(_, name)| name.to_string())
        .collect();
    seen.sort();
    seen
}

/// Whether the re-run kept each of the [`STORE`] variables it was given.
fn has_every_store_variable(seen: &[String]) -> bool {
    STORE.iter().all(|name| seen.iter().any(|s| s == name))
}

#[test]
fn a_library_test_sees_no_store_or_credential_variable_it_did_not_set() {
    let kept = seen_by_a_library_test(true);
    assert!(
        has_every_store_variable(&kept),
        "the probe doesn't report what its process has, so a clean run proves \
         nothing: it saw {kept:?}"
    );
    let seen = seen_by_a_library_test(false);
    assert!(
        seen.is_empty(),
        "library tests see {seen:?} from the shell that runs them, so one that \
         builds a session backend could reach a real bucket; src/lib.rs must \
         include tests/support/test_home.rs and \
         tests/support/lib_cloud_credentials.rs under #[cfg(test)]"
    );
}

/// `cargo test` runs other tests on other threads of this process, and one of
/// them can have `HOME` changed at any time. This test changes it itself, for
/// as long as the re-run lasts, so the outcome doesn't hang on timing.
#[test]
fn a_rerun_keeps_what_it_was_given_while_home_is_changed() {
    let other = tempfile::tempdir().unwrap();
    let _home = crate::test_home::HomeGuard::set(other.path());
    let kept = seen_by_a_library_test(true);
    assert!(
        has_every_store_variable(&kept),
        "the re-run took itself for a fresh start and removed the store \
         variables it was given: it saw {kept:?}"
    );
}
