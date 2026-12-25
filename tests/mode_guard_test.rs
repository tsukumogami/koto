//! The guard tests use to change a path's mode (koto#886): the mode it found
//! is put back when the guard drops, also while a panic unwinds, so a test
//! that fails leaves no path behind that can't be removed.

#![cfg(unix)]

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::panic::{catch_unwind, resume_unwind};
use std::path::Path;

use tempfile::TempDir;

#[path = "support/mode_guard.rs"]
mod mode_guard;
// Gives this test process a HOME of its own (tests/test_home_env.rs checks
// every test crate does).
#[path = "support/test_home.rs"]
mod test_home;

use mode_guard::ModeGuard;

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A mode no caller would restore by habit, so the test tells the mode the
/// guard found from a fixed one.
const BEFORE: u32 = 0o710;

#[test]
fn a_panic_while_a_path_is_hidden_leaves_it_with_the_mode_it_had() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("hidden");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("file"), "").unwrap();
    std::fs::set_permissions(&dir, Permissions::from_mode(BEFORE)).unwrap();

    let mut while_hidden = None;
    let read = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _hidden = ModeGuard::set(&dir, 0o000);
        while_hidden = Some(mode_of(&dir));
        resume_unwind(Box::new("the read under test panicked"));
    }));
    let left = mode_of(&dir);
    // Whatever the guard did, this test leaves nothing behind that its own
    // temporary folder can't remove.
    std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

    assert!(read.is_err());
    assert_eq!(while_hidden, Some(0o000));
    assert_eq!(left, BEFORE, "left at {left:o}");
}

#[test]
fn a_mode_that_cant_be_restored_fails_the_test_unless_it_is_already_failing() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("removed");
    let lose_the_path = |then: fn()| {
        std::fs::create_dir(&dir).unwrap();
        let said = catch_unwind(|| {
            let _hidden = ModeGuard::set(&dir, 0o000);
            std::fs::remove_dir(&dir).unwrap();
            then();
        });
        *said.unwrap_err().downcast::<String>().unwrap()
    };

    let said = lose_the_path(|| {});
    assert!(said.starts_with("can't restore the mode of "), "{said}");
    // The first panic is the one reported, and the process lives on.
    let said = lose_the_path(|| resume_unwind(Box::new("the first".to_string())));
    assert_eq!(said, "the first");
}
