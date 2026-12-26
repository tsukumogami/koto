//! A `koto next` refused before it wrote anything, while another writer of the
//! session still owes the bucket: it prints its own envelope with its own exit
//! code.
//!
//! The test isn't in `push_owed_test.rs` because
//! `tests/error_code_reference_test.rs` holds every code asserted there to
//! exit 3 and to a row in the reference with a Meaning and a Next step, and
//! these two `koto next` codes exit 2 and 1 and are listed without one.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
// The other tests of a session that owes a push use the rest of it.
#[allow(dead_code)]
#[path = "support/push_fixture.rs"]
mod push_fixture;

use push_fixture::*;

/// A tick refused before it wrote anything prints its own envelope, with
/// the exit code of the envelope's error code.
#[test]
fn a_refused_tick_prints_its_own_envelope() {
    // Evidence the state doesn't take.
    let f = Fixture::new();
    f.init("s");
    let other = OtherWriter::start(&f, "s");
    let before = f.local_log("s");
    let out = f.next("s", r#"{"choice":"neither"}"#);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["error"]["code"], "invalid_submission", "{object}");
    assert!(object.get("applied").is_none(), "{object}");
    assert_owed_line_last(&out, "s");
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");

    // A session another command is moving.
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("tick.lock"));
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[("KOTO_TEST_TICK_WAIT_MS", "200")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["error"]["code"], "concurrent_access", "{object}");
    assert!(object.get("applied").is_none(), "{object}");
    assert_owed_line_last(&out, "s");
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");
    drop(other);
}
