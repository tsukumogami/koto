//! Tests for the spool file itself: its head, its path and its checks.

use super::super::{Bundle, Decider, RecordPart, BUNDLE_VERSION};
use super::*;

const PREFIX: &str = "0123456789abcdef";

fn holder(name: &str, sid: &str) -> Holder {
    Holder {
        prefix: PREFIX.into(),
        name: name.into(),
        session_id: sid.into(),
    }
}

fn bundle(position: &Holder, decider_sid: &str, id: &str) -> Vec<u8> {
    Bundle {
        v: BUNDLE_VERSION,
        koto_version: "0".into(),
        written_at: "2026-12-04T10:00:00.000Z".into(),
        first_copy_at: "2026-12-04T10:00:00.000Z".into(),
        position: position.clone(),
        decider: Decider {
            prefix: PREFIX.into(),
            name: "child".into(),
            session_id: decider_sid.into(),
            template: String::new(),
            template_hash: "abc".into(),
            owner_chain: vec![holder("parent", "s-p")],
        },
        record: RecordPart {
            area: "koto/decisions".into(),
            id: id.into(),
            body: "{}".into(),
        },
        packets: Default::default(),
        aimed: Vec::new(),
        events: Vec::new(),
    }
    .to_bytes()
    .unwrap()
}

fn store() -> (tempfile::TempDir, LocalBackend) {
    let tmp = tempfile::TempDir::new().unwrap();
    let local = LocalBackend::with_base_dir(tmp.path().join("sessions"));
    (tmp, local)
}

fn target(position: &Holder, sid: &str, id: &str) -> Target {
    Target::copy(Place::new("", "parent"), position, sid, id).unwrap()
}

#[test]
fn a_spool_reads_back_the_exact_bytes_and_target() {
    let (tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    let t = target(&pos, "s-c", "000000000001");
    write(&local, "s-c", &t, &bytes).unwrap();
    assert!(path(&local, "s-c", "000000000001")
        .starts_with(tmp.path().join("fleet").join("owed-copies")));
    let back = read(&local, "s-c", "000000000001").unwrap().unwrap();
    assert_eq!(back.bytes, bytes);
    assert_eq!(back.target, t);
    assert_eq!(back.holder, pos);
    assert_eq!(list(&local, "s-c"), vec!["000000000001"]);
    remove(&local, "s-c", "000000000001");
    assert!(list(&local, "s-c").is_empty());
}

#[test]
fn a_second_spool_for_the_same_record_is_refused() {
    let (_tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    let t = target(&pos, "s-c", "000000000001");
    write(&local, "s-c", &t, &bytes).unwrap();
    assert!(write(&local, "s-c", &t, &bytes).is_err());
}

#[test]
fn a_spool_moved_to_another_record_is_refused() {
    let (_tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    write(&local, "s-c", &target(&pos, "s-c", "000000000001"), &bytes).unwrap();
    std::fs::rename(
        path(&local, "s-c", "000000000001"),
        path(&local, "s-c", "000000000002"),
    )
    .unwrap();
    let e = read(&local, "s-c", "000000000002").unwrap_err();
    assert!(e.contains("path"), "{e}");
}

#[test]
fn a_bundle_naming_another_record_is_refused_on_first_write() {
    let (_tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000007");
    let t = target(&pos, "s-c", "000000000001");
    // The head is built from the target and the bundle's position, which
    // agree; the record id disagreement is caught on read.
    write(&local, "s-c", &t, &bytes).unwrap();
    let e = read(&local, "s-c", "000000000001").unwrap_err();
    assert!(e.contains("record"), "{e}");
}

#[test]
fn names_that_are_not_decision_ids_are_left_out() {
    let (_tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    write(&local, "s-c", &target(&pos, "s-c", "000000000001"), &bytes).unwrap();
    std::fs::write(dir(&local, "s-c").join("notes"), b"x").unwrap();
    assert_eq!(list(&local, "s-c"), vec!["000000000001"]);
}

#[test]
fn a_decider_id_that_cannot_name_a_directory_is_refused() {
    let (_tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    let t = target(&pos, "s-c", "000000000001");
    assert!(write(&local, "..", &t, &bytes).is_err());
}

#[test]
fn a_spool_that_is_gone_reads_as_none_and_anything_else_there_is_an_error() {
    let (tmp, local) = store();
    let pos = holder("child", "s-c");
    let bytes = bundle(&pos, "s-c", "000000000001");
    write(&local, "s-c", &target(&pos, "s-c", "000000000001"), &bytes).unwrap();
    let p = path(&local, "s-c", "000000000001");

    // Nothing there: the copy was settled and its spool removed.
    let moved = tmp.path().join("moved");
    std::fs::rename(&p, &moved).unwrap();
    assert_eq!(read(&local, "s-c", "000000000001"), Ok(None));
    // A symlink, to the real spool or to nothing, is refused either way.
    std::os::unix::fs::symlink(&moved, &p).unwrap();
    assert!(read(&local, "s-c", "000000000001").is_err());
    std::fs::remove_file(&moved).unwrap();
    assert!(read(&local, "s-c", "000000000001").is_err());
    std::fs::remove_file(&p).unwrap();
    // Bytes that don't parse are refused.
    std::fs::write(&p, b"no head").unwrap();
    assert!(read(&local, "s-c", "000000000001").is_err());
}
