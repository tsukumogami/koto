//! The typed failures of the pushes that return one
//! (DESIGN-koto-cloud-write-integrity, phase 4): `push_state_after_write`,
//! `init_state_file_pushed`, `push_template`, `finalize_version_after_push`
//! and `flush_batch`, each against the endpoints a push meets when it fails.
//!
//! A refused connection (a port nobody listens on), a request that gets no
//! answer (a listener that never replies, under a short request timeout),
//! and a failed TLS handshake (a plain TCP server spoken to as `https`) are
//! `unreachable`; a bucket that answers 403 to everything is
//! `credentials_rejected`; and a conditional state-log PUT refused with 412
//! over a copy that diverged from the push is a conflict. Every test uses a
//! scratch directory and an endpoint of its own.

use std::path::Path;
use std::time::Duration;

use s3::creds::Credentials;
use s3::{Bucket, Region};

use super::refused_addr::refused_endpoint;
use super::test_support::{seed_session, PREFIX};
use super::*;
use crate::session::batch::Journal;
use crate::session::owed::{OwedClass, OwedObject};
use crate::session::SessionBackend;

#[path = "../../tests/support/fake_s3.rs"]
mod fake_s3;

use fake_s3::FakeS3;

const BUCKET: &str = "test-bucket";

/// The request timeout for the endpoint that never answers: short, so it
/// costs a test little.
const SILENT_TIMEOUT: Duration = Duration::from_millis(300);

/// The request timeout for every other endpoint: far longer than a loaded
/// host takes to answer, since a late answer reads as `unreachable`
/// whatever it says.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// The kinds of endpoint a push fails against.
#[derive(Debug, Clone, Copy)]
enum Broken {
    Refused,
    Silent,
    Tls,
    Denied,
}

const UNREACHABLE: [Broken; 3] = [Broken::Refused, Broken::Silent, Broken::Tls];

/// A running endpoint of `kind`, kept alive with its URL.
struct Endpoint {
    url: String,
    /// The request timeout a backend asks it under.
    timeout: Duration,
    _s3: Option<FakeS3>,
}

impl Endpoint {
    /// A backend storing sessions under `base` and syncing to this endpoint.
    fn backend(&self, base: &Path) -> CloudBackend {
        backend_with_timeout(base, &self.url, self.timeout)
    }
}

fn endpoint(kind: Broken) -> Endpoint {
    match kind {
        Broken::Refused => Endpoint {
            url: refused_endpoint(),
            timeout: ANSWER_TIMEOUT,
            _s3: None,
        },
        Broken::Silent => {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                let mut held = Vec::new();
                for conn in listener.incoming() {
                    held.push(conn);
                }
            });
            Endpoint {
                url,
                timeout: SILENT_TIMEOUT,
                _s3: None,
            }
        }
        Broken::Tls => {
            // Plain HTTP where the client expects a TLS handshake.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("https://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                use std::io::Write;
                for mut conn in listener.incoming().flatten() {
                    let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
            });
            Endpoint {
                url,
                timeout: ANSWER_TIMEOUT,
                _s3: None,
            }
        }
        Broken::Denied => {
            let s3 = FakeS3::start(BUCKET);
            s3.fail_all(403);
            Endpoint {
                url: s3.endpoint(),
                timeout: ANSWER_TIMEOUT,
                _s3: Some(s3),
            }
        }
    }
}

/// A backend storing sessions under `base` and syncing to `url`.
fn backend(base: &Path, url: &str) -> CloudBackend {
    backend_with_timeout(base, url, ANSWER_TIMEOUT)
}

fn backend_with_timeout(base: &Path, url: &str, timeout: Duration) -> CloudBackend {
    let region = Region::Custom {
        region: "us-east-1".to_string(),
        endpoint: url.to_string(),
    };
    let credentials =
        Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
    let bucket = Bucket::new(BUCKET, region, credentials)
        .unwrap()
        .with_path_style()
        .with_request_timeout(timeout)
        .unwrap();
    let local = LocalBackend::with_base_dir(base.to_path_buf());
    CloudBackend::with_parts(local, bucket, PREFIX.to_string())
}

fn expected_reason(kind: Broken) -> PushReason {
    match kind {
        Broken::Denied => PushReason::CredentialsRejected,
        _ => PushReason::Unreachable,
    }
}

/// `failure`'s reason, asserting it is the owed variant.
fn reason_of(failure: &PushFailure) -> PushReason {
    match failure {
        PushFailure::Owed { reason, .. } => *reason,
        other => panic!("want an owed failure, got {other:?}"),
    }
}

/// The typed failure of an `anyhow` push result.
fn typed(result: anyhow::Result<()>) -> PushFailure {
    let e = result.expect_err("the push must fail");
    PushFailure::of(&e)
        .unwrap_or_else(|| panic!("the error carries no typed failure: {e:#}"))
        .clone()
}

/// The state log of a session `id` as the bucket holds it after another
/// host wrote an event this host's copy lacks.
fn diverged_remote(local: &[u8]) -> Vec<u8> {
    let mut remote = local.to_vec();
    remote.extend_from_slice(
        br#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"from_elsewhere","payload":{}}"#,
    );
    remote.push(b'\n');
    remote
}

/// Append an event to `id`'s local log that the bucket's copy lacks.
fn diverge_local(base: &Path, id: &str) {
    use std::io::Write;
    let path = base.join(id).join(state_file_name(id));
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(br#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"from_here","payload":{}}"#)
        .unwrap();
    f.write_all(b"\n").unwrap();
}

/// A bucket holding a copy of `id`'s log that diverged from the one
/// seeded under `base`.
fn conflicting_bucket(base: &Path, id: &str) -> FakeS3 {
    let local = seed_session(base, id, None);
    let s3 = FakeS3::start(BUCKET);
    s3.put(
        &format!("{PREFIX}/{id}/{}", state_file_name(id)),
        &diverged_remote(&local),
    );
    diverge_local(base, id);
    s3
}

fn open_batch(base: &Path, id: &str) {
    let journal = Journal::new(&base.join(id));
    let lock = journal.lock().unwrap().unwrap();
    journal.begin(&lock, b"{}").unwrap();
    journal.open(&lock).unwrap();
}

fn assert_lists(failure: &PushFailure, class: OwedClass) {
    let owed = failure.owed();
    assert!(
        owed.contains(&OwedObject::class(class)),
        "{class:?} not in {owed:?}"
    );
    assert!(
        owed.contains(&OwedObject::class(OwedClass::VersionRecord)),
        "no version record in {owed:?}"
    );
}

// -- push_state_after_write --

#[test]
fn push_state_after_write_types_each_failure() {
    for kind in UNREACHABLE.into_iter().chain([Broken::Denied]) {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(kind);
        let cloud = ep.backend(dir.path());
        seed_session(dir.path(), "s", None);
        let failure = typed(cloud.push_state_after_write("s"));
        assert_eq!(reason_of(&failure), expected_reason(kind), "{kind:?}");
        assert_lists(&failure, OwedClass::StateLog);
        // The caller sets it aside as the warning it always was.
        assert!(discard_owed(cloud.push_state_after_write("s")).is_ok());
    }
}

#[test]
fn push_state_after_write_is_a_conflict_when_the_copies_diverged() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = conflicting_bucket(dir.path(), "s");
    let cloud = backend(dir.path(), &s3.endpoint());
    let result = cloud.push_state_after_write("s");
    let e = result.as_ref().expect_err("the push must be refused");
    // It reads as the refusal it has always been.
    assert!(e.to_string().starts_with("session conflict:"), "{e:#}");
    assert!(is_hard_sync_error(e));
    let failure = typed(result);
    assert!(
        matches!(failure, PushFailure::Conflict { .. }),
        "{failure:?}"
    );
    assert_lists(&failure, OwedClass::StateLog);
    // A conflict is never set aside.
    assert!(discard_owed(cloud.push_state_after_write("s")).is_err());
}

// -- init_state_file --

/// Init `id` under `base`, from a template file beside it.
fn init(cloud: &CloudBackend, base: &Path, id: &str) -> Result<(), PushFailure> {
    try_init(cloud, base, id).expect("the local init succeeds")
}

/// [`init`], whose local init may be refused.
fn try_init(
    cloud: &CloudBackend,
    base: &Path,
    id: &str,
) -> Result<Result<(), PushFailure>, crate::session::SessionError> {
    use crate::engine::types::{Event, EventPayload};
    let scratch = tempfile::tempdir().unwrap();
    let header = super::test_support::header_of(&seed_session(scratch.path(), id, None));
    let template = base.join("template.json");
    std::fs::write(&template, b"{\"name\":\"t\"}").unwrap();
    let events = vec![Event {
        seq: 1,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        event_type: "workflow_initialized".to_string(),
        payload: EventPayload::WorkflowInitialized {
            template_path: template.display().to_string(),
            variables: Default::default(),
            spawn_entry: None,
            machine: None,
        },
        idempotency_hash: None,
    }];
    cloud.init_state_file_pushed(id, header, events)
}

#[test]
fn init_state_file_types_each_failure() {
    for kind in UNREACHABLE.into_iter().chain([Broken::Denied]) {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(kind);
        let cloud = ep.backend(dir.path());
        let failure = init(&cloud, dir.path(), "s").expect_err("the push must fail");
        assert_eq!(reason_of(&failure), expected_reason(kind), "{kind:?}");
        assert_lists(&failure, OwedClass::StateLog);
        assert_lists(&failure, OwedClass::Template);
    }
}

#[test]
fn init_state_file_is_a_conflict_when_the_copies_diverged() {
    let s3 = FakeS3::start(BUCKET);
    // The bucket's copy of the name holds an event this host's init lacks.
    let other = tempfile::tempdir().unwrap();
    let theirs = seed_session(other.path(), "s", None);
    s3.put(
        &format!("{PREFIX}/s/{}", state_file_name("s")),
        &diverged_remote(&theirs),
    );
    let dir = tempfile::tempdir().unwrap();
    let cloud = backend(dir.path(), &s3.endpoint());
    match init(&cloud, dir.path(), "s") {
        Err(PushFailure::Conflict { owed }) => {
            assert!(
                owed.contains(&OwedObject::class(OwedClass::StateLog)),
                "{owed:?}"
            )
        }
        other => panic!("want a conflict, got {other:?}"),
    }
    // The trait method discards the failure: the local init succeeded.
    let again = tempfile::tempdir().unwrap();
    let cloud = backend(again.path(), &s3.endpoint());
    let header = super::test_support::header_of(&theirs);
    assert!(cloud.init_state_file("s", header, Vec::new()).is_ok());
}

// -- relocate --

/// A rename whose listing fails owes everything the session's context list
/// names. A key there that leads out of the folder is left out: its file's
/// hash is recorded nowhere, and the rest is still owed.
#[test]
fn a_rename_that_moves_nothing_owes_no_file_from_elsewhere() {
    let s3 = FakeS3::start(BUCKET);
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("sessions");
    let private = b"a file of this machine's";
    std::fs::write(dir.path().join("outside.txt"), private).unwrap();
    seed_session(&base, "old", None);
    let ctx = base.join("old/ctx");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::write(ctx.join("note"), b"kept").unwrap();
    let entry = |bytes: &[u8]| {
        serde_json::json!({
            "created_at": "2026-01-01T00:00:00Z",
            "size": bytes.len(),
            "hash": crate::cache::sha256_hex(bytes),
        })
    };
    // The bad key sorts first, so it is met before the good one.
    let list = serde_json::json!({
        "keys": {"../../../outside.txt": entry(b"other"), "note": entry(b"kept")}
    });
    std::fs::write(ctx.join("manifest.json"), list.to_string()).unwrap();
    assert!(ctx.join("../../../outside.txt").is_file());
    s3.fail("LIST", &format!("{PREFIX}/old/"), 500);

    let said = backend(&base, &s3.endpoint())
        .relocate("old", "new")
        .unwrap_err()
        .to_string();
    assert!(said.contains("couldn't be moved"), "{said}");

    let to = base.join("new");
    let owed = std::fs::read_to_string(to.join("cloud-ctx-owed.json")).unwrap();
    assert!(owed.contains(&crate::cache::sha256_hex(b"kept")), "{owed}");
    let outside = crate::cache::sha256_hex(private);
    assert!(!owed.contains(&outside), "{owed}");
    assert!(!owed.contains("outside.txt"), "{owed}");
    for key in s3.keys() {
        let held = s3.object(&key).unwrap();
        let held = String::from_utf8_lossy(&held);
        assert!(!held.contains(&outside), "{key}");
        assert_ne!(held.as_bytes(), private, "{key}");
    }
}

// -- push_template --

/// A minimal compiled template: push_template now checks a template's bytes
/// against the session's `template_hash` and that they parse as a compiled
/// template before uploading, so these tests upload bytes that pass both.
const SAMPLE_TEMPLATE: &str = r#"{"format_version":1,"name":"t","version":"1.0","initial_state":"done","states":{"done":{"directive":"Done.","terminal":true}}}"#;

/// Seed session `id` and rewrite its header's `template_hash` to the hash of
/// [`SAMPLE_TEMPLATE`], returning those template bytes, so an upload of them
/// gets past push_template's check to the push the test is exercising.
fn seed_with_pushable_template(base: &Path, id: &str) -> Vec<u8> {
    seed_session(base, id, None);
    let bytes = SAMPLE_TEMPLATE.as_bytes().to_vec();
    let hash = crate::cache::sha256_hex(&bytes);
    let state = base.join(id).join(state_file_name(id));
    let text = std::fs::read_to_string(&state)
        .unwrap()
        .replacen("testhash", &hash, 1);
    std::fs::write(&state, text).unwrap();
    bytes
}

/// The name of a session's own copy of a template.
fn own_template_name() -> String {
    format!("{}.json", "0123456789abcdef".repeat(4))
}

#[test]
fn push_template_types_each_failure() {
    for kind in UNREACHABLE.into_iter().chain([Broken::Denied]) {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(kind);
        let cloud = ep.backend(dir.path());
        let bytes = seed_with_pushable_template(dir.path(), "s");
        let template = dir.path().join("s").join(own_template_name());
        std::fs::write(&template, &bytes).unwrap();
        let failure = cloud
            .push_template("s", &template.display().to_string())
            .expect_err("the push must fail");
        assert_eq!(reason_of(&failure), expected_reason(kind), "{kind:?}");
        assert_lists(&failure, OwedClass::Template);
    }
}

#[test]
fn push_template_clears_the_template_once_the_bucket_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    let bytes = seed_with_pushable_template(dir.path(), "s");
    let session = dir.path().join("s");
    owed::mark(&session, OwedClass::Template).unwrap();
    let template = dir.path().join("s").join(own_template_name());
    std::fs::write(&template, &bytes).unwrap();
    cloud
        .push_template("s", &template.display().to_string())
        .unwrap();
    assert!(owed::owed(&session).is_empty());
}

/// The bytes fit the hash and parse, but the file isn't one koto keeps a
/// template in.
#[test]
fn push_template_sends_no_file_kept_outside_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    let bytes = seed_with_pushable_template(dir.path(), "s");
    let elsewhere = tempfile::tempdir().unwrap();
    let template = elsewhere.path().join(own_template_name());
    std::fs::write(&template, &bytes).unwrap();
    let pushed = cloud.push_template("s", &template.display().to_string());
    assert!(s3.object(&format!("{PREFIX}/s/template.json")).is_none());
    let failure = pushed.expect_err("the push must be refused");
    assert_eq!(reason_of(&failure), PushReason::Refused);
}

// -- finalize_version_after_push --

fn seed_version(cloud: &CloudBackend, id: &str) {
    let mut v = crate::session::version::SessionVersion::new("machine".to_string());
    v.version = 2;
    v.save(&cloud.local_version_path(id)).unwrap();
}

#[test]
fn finalize_version_after_push_types_each_failure() {
    for kind in UNREACHABLE.into_iter().chain([Broken::Denied]) {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(kind);
        let cloud = ep.backend(dir.path());
        seed_session(dir.path(), "s", None);
        seed_version(&cloud, "s");
        let failure = cloud
            .finalize_version_after_push("s")
            .expect_err("the push must fail");
        assert_eq!(reason_of(&failure), expected_reason(kind), "{kind:?}");
        // Alone: nothing but the record itself is owed.
        assert_eq!(
            failure.owed(),
            [OwedObject::class(OwedClass::VersionRecord)],
            "{kind:?}"
        );
    }
}

#[test]
fn finalize_version_after_push_clears_the_record_once_the_bucket_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    seed_version(&cloud, "s");
    let session = dir.path().join("s");
    owed::mark(&session, OwedClass::VersionRecord).unwrap();
    cloud.finalize_version_after_push("s").unwrap();
    assert!(owed::owed(&session).is_empty());
}

// -- flush_batch --

#[test]
fn flush_batch_types_each_failure() {
    for kind in UNREACHABLE.into_iter().chain([Broken::Denied]) {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(kind);
        let cloud = ep.backend(dir.path());
        seed_session(dir.path(), "s", None);
        open_batch(dir.path(), "s");
        let failure = typed(cloud.flush_batch("s"));
        assert_eq!(reason_of(&failure), expected_reason(kind), "{kind:?}");
        // The open batch holds the log's writes.
        assert_lists(&failure, OwedClass::StateLog);
    }
}

#[test]
fn flush_batch_is_a_conflict_when_the_copies_diverged() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = conflicting_bucket(dir.path(), "s");
    let cloud = backend(dir.path(), &s3.endpoint());
    open_batch(dir.path(), "s");
    let result = cloud.flush_batch("s");
    let e = result.as_ref().expect_err("the flush must be refused");
    assert!(e.to_string().starts_with("session conflict:"), "{e:#}");
    let failure = typed(result);
    assert!(
        matches!(failure, PushFailure::Conflict { .. }),
        "{failure:?}"
    );
    assert_lists(&failure, OwedClass::StateLog);
}

#[test]
fn a_flush_the_bucket_takes_leaves_nothing_owed_and_uploads_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    let session = dir.path().join("s");
    owed::mark(&session, OwedClass::StateLog).unwrap();
    open_batch(dir.path(), "s");
    cloud.flush_batch("s").unwrap();
    assert!(
        owed::owed(&session).is_empty(),
        "{:?}",
        owed::owed(&session)
    );
    assert!(
        s3.keys()
            .iter()
            .all(|k| !k.ends_with(owed::OWED_RECORD_FILE)),
        "{:?}",
        s3.keys()
    );
}

// -- the optional pointers class --

#[test]
fn a_pin_record_the_bucket_does_not_take_owes_only_the_pointers() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    // A pin set under the local backend: indexed, carried on the next push.
    crate::session::links::write_reserved_record(
        cloud.local(),
        "s",
        crate::session::pin::PIN_KEY,
        br#"{"id":"p1","reason":"keep","set_at":"2026-01-01T00:00:00Z","set_by":null}"#,
        true,
    )
    .unwrap();
    let pin_key = format!("{PREFIX}/s/ctx/{}", crate::session::pin::PIN_KEY);
    s3.fail("PUT", &pin_key, 500);
    let session = dir.path().join("s");
    // The push itself goes on: a pin not carried is only a warning.
    cloud.push_state_after_write("s").unwrap();
    assert_eq!(
        owed::owed(&session),
        [OwedObject::class(OwedClass::Pointers)]
    );
}

// -- settle_owed --

#[test]
fn settling_with_nothing_owed_sends_no_request() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    s3.clear_requests();
    cloud.settle_owed("s").unwrap();
    // A session with no copy here owes nothing either.
    cloud.settle_owed("absent").unwrap();
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}

#[test]
fn settling_pushes_each_owed_class_and_leaves_nothing_owed() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    let log = seed_session(dir.path(), "s", None);
    seed_version(&cloud, "s");
    let session = dir.path().join("s");
    owed::mark(&session, OwedClass::StateLog).unwrap();
    owed::mark(&session, OwedClass::VersionRecord).unwrap();
    cloud.settle_owed("s").unwrap();
    assert!(
        owed::owed(&session).is_empty(),
        "{:?}",
        owed::owed(&session)
    );
    assert_eq!(
        s3.object(&format!("{PREFIX}/s/{}", state_file_name("s"))),
        Some(log)
    );
    assert!(s3.object(&format!("{PREFIX}/s/version.json")).is_some());
}

#[test]
fn settling_stops_at_the_first_class_that_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    seed_version(&cloud, "s");
    let session = dir.path().join("s");
    owed::mark(&session, OwedClass::StateLog).unwrap();
    owed::mark(&session, OwedClass::VersionRecord).unwrap();
    s3.fail("PUT", &format!("{PREFIX}/s/{}", state_file_name("s")), 403);
    s3.clear_requests();
    let failure = typed(cloud.settle_owed("s"));
    assert_eq!(reason_of(&failure), PushReason::CredentialsRejected);
    assert_lists(&failure, OwedClass::StateLog);
    // The version record wasn't tried once the log failed.
    assert!(
        s3.requests()
            .iter()
            .all(|r| !r.key.ends_with("version.json")),
        "{:?}",
        s3.requests()
    );
}

#[test]
fn settling_a_record_that_does_not_parse_pushes_every_context_key() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    seed_session(dir.path(), "s", None);
    seed_version(&cloud, "s");
    for key in ["a.md", "b.md"] {
        cloud.local().add("s", key, key.as_bytes()).unwrap();
    }
    let session = dir.path().join("s");
    std::fs::write(session.join(owed::OWED_RECORD_FILE), b"{not json").unwrap();
    cloud.settle_owed("s").unwrap();
    for key in ["a.md", "b.md"] {
        assert_eq!(
            s3.object(&format!("{PREFIX}/s/ctx/{key}")),
            Some(key.as_bytes().to_vec()),
            "{key}"
        );
    }
    assert!(s3
        .object(&format!("{PREFIX}/s/ctx/manifest.json"))
        .is_some());
    assert!(
        owed::owed(&session).is_empty(),
        "{:?}",
        owed::owed(&session)
    );
}

// -- what a command wrote on its own account --

use crate::session::context::ContextStore;
use crate::session::store_context::{forget_own_writes_for_test, own_writes_for_test};

/// A session `s` seeded under `dir`, its backend and its bucket, with
/// nothing noted yet.
fn noting(dir: &Path) -> (CloudBackend, FakeS3) {
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir, &s3.endpoint());
    seed_session(dir, "s", None);
    seed_version(&cloud, "s");
    forget_own_writes_for_test();
    (cloud, s3)
}

fn rewound() -> crate::engine::types::EventPayload {
    crate::engine::types::EventPayload::Rewound {
        from: "b".into(),
        to: "a".into(),
        rationale: None,
        opens_epoch: None,
    }
}

const AT: &str = "2026-01-01T00:00:02Z";

/// Each write to a session's directory is noted, whether it's pushed at once
/// or waits in a batch, and a batch's own marker isn't.
#[test]
fn every_kind_of_write_to_a_session_is_noted() {
    type Write = fn(&CloudBackend) -> anyhow::Result<()>;
    let local = crate::workflows_surface::PUBLISH_LOCATION_KEY;
    assert!(is_host_local_key(local));
    let writes: [(&str, bool, Write); 9] = [
        ("append", true, |c| c.append_event("s", &rewound(), AT)),
        ("add", true, |c| c.add("s", "a.md", b"a")),
        ("remove", true, |c| c.remove("s", "held.md")),
        ("header", true, |c| c.rewrite_header("s", &|h| h)),
        ("host-local add", false, |c| {
            c.add("s", crate::workflows_surface::PUBLISH_LOCATION_KEY, b"x")
        }),
        ("host-local remove", false, |c| {
            c.remove("s", crate::workflows_surface::PUBLISH_LOCATION_KEY)
        }),
        ("append header", false, |c| {
            let bytes = std::fs::read(c.session_dir("s").join(state_file_name("s")))?;
            let header = super::test_support::header_of(&bytes);
            std::fs::create_dir_all(c.session_dir("s"))?;
            c.append_header("s", &header)
        }),
        ("relocate here only", false, |c| {
            c.relocate_local_only("s", "t")
        }),
        ("relocate", false, |c| c.relocate("s", "t").map(drop)),
    ];
    let mut wrong = Vec::new();
    for (what, deferrable, write) in writes {
        for deferred in [false, true] {
            if deferred && !deferrable {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let (cloud, _s3) = noting(dir.path());
            cloud.local().add("s", "held.md", b"held").unwrap();
            cloud.local().add("s", local, b"x").unwrap();
            let _guard = deferred.then(|| cloud.defer_writes_to("s"));
            // What a write that starts the log anew returns isn't the
            // point: it is noted before it is tried.
            let _ = write(&cloud);
            let (count, asked) = own_writes_for_test(&dir.path().join("s"));
            if count == 0 {
                wrong.push(format!("{what}, deferred: {deferred}: not noted"));
            }
            if deferred && asked {
                wrong.push(format!("{what}: the batch's marker was noted"));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}

/// A rename is this command's write under the new name too.
#[test]
fn a_rename_is_noted_under_both_names() {
    let dir = tempfile::tempdir().unwrap();
    let (cloud, _s3) = noting(dir.path());
    cloud.relocate_local_only("s", "t").unwrap();
    for name in ["s", "t"] {
        assert_eq!(own_writes_for_test(&dir.path().join(name)).0, 1, "{name}");
    }
}

/// An append the log's fence, its session id or its store refuses wrote
/// nothing, pushed at once or deferred.
#[test]
fn an_append_refused_before_its_line_is_not_a_write() {
    use crate::engine::persistence::{append_supersede_fence, SupersedeFence};
    for deferred in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, _s3) = noting(dir.path());
        let session = dir.path().join("s");
        let log = session.join(state_file_name("s"));
        let fence = SupersedeFence {
            by: "next".to_string(),
            by_session_id: "id-next".to_string(),
            actor: Default::default(),
            at: AT.to_string(),
            replaced: false,
            place: None,
            root: None,
            attempt: None,
            package: None,
        };
        append_supersede_fence(&log, &fence, AT, Duration::from_secs(1)).unwrap();
        let before = std::fs::read(&log).unwrap();
        let _guard = deferred.then(|| cloud.defer_writes_to("s"));
        let e = cloud.append_event("s", &rewound(), AT).unwrap_err();
        assert!(refused_before_append(&e), "{e:#}");
        assert_eq!(std::fs::read(&log).unwrap(), before);
        assert_eq!(
            own_writes_for_test(&session),
            (0, false),
            "deferred: {deferred}"
        );
        // The mark stays: it may be another writer's.
        assert!(owed::any_required(&owed::owed(&session)));
    }
}

#[test]
fn each_typed_refusal_of_an_append_is_one_from_before_the_line() {
    let changed = crate::session::id_check::SessionIdChanged {
        name: "s".into(),
        read: "1".into(),
        found: "2".into(),
    };
    let mismatch = crate::session::store_context::StoreMismatch {
        session: "s".into(),
        recorded: crate::session::store_context::StoreRef::local(),
        resolved: crate::session::store_context::StoreRef::cloud(Some("b".into())),
    };
    assert!(refused_before_append(&anyhow::Error::new(changed)));
    assert!(refused_before_append(&anyhow::Error::new(mismatch)));
    // A line that may be there: the append's own failure.
    assert!(!refused_before_append(&anyhow::anyhow!(
        "failed to sync state file"
    )));
}

/// A header rewrite that never got the log's lock left the header as it was.
#[test]
fn a_header_rewrite_refused_by_a_busy_log_is_not_a_write() {
    for deferred in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, _s3) = noting(dir.path());
        let session = dir.path().join("s");
        let log = session.join(state_file_name("s"));
        let _held =
            crate::engine::persistence::hold_log_lock(&log, Duration::from_secs(1)).unwrap();
        let _guard = deferred.then(|| cloud.defer_writes_to("s"));
        let e = cloud.rewrite_header("s", &|h| h).unwrap_err();
        assert!(
            crate::engine::persistence::state_log_busy(&e).is_some(),
            "{e:#}"
        );
        assert_eq!(
            own_writes_for_test(&session),
            (0, false),
            "deferred: {deferred}"
        );
    }
}

/// A header rewrite refused because another host wrote the session first,
/// which opening the batch finds.
#[test]
fn a_header_rewrite_refused_by_a_conflict_is_not_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let (cloud, s3) = noting(dir.path());
    let mut theirs = crate::session::version::SessionVersion::new("other".to_string());
    theirs.version = 9;
    s3.put(
        &format!("{PREFIX}/s/version.json"),
        &serde_json::to_vec(&theirs).unwrap(),
    );
    let _guard = cloud.defer_writes_to("s");
    let e = cloud.rewrite_header("s", &|h| h).unwrap_err();
    assert!(is_hard_sync_error(&e), "{e:#}");
    assert_eq!(
        own_writes_for_test(&dir.path().join("s")),
        (0, false),
        "{e:#}"
    );
}

/// An append or a header rewrite that fails with the log as it was wrote
/// nothing. Bytes that aren't text make both fail as they read the log.
#[test]
fn a_write_that_left_the_log_as_it_was_is_not_a_write() {
    type Write = fn(&CloudBackend) -> anyhow::Result<()>;
    let writes: [(&str, Write); 2] = [
        ("append", |c| c.append_event("s", &rewound(), AT)),
        ("header", |c| c.rewrite_header("s", &|h| h)),
    ];
    let mut wrong = Vec::new();
    for (what, write) in writes {
        for deferred in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (cloud, _s3) = noting(dir.path());
            let session = dir.path().join("s");
            let log = session.join(state_file_name("s"));
            let mut bytes = std::fs::read(&log).unwrap();
            bytes.extend_from_slice(b"\xff\n");
            std::fs::write(&log, &bytes).unwrap();
            let _guard = deferred.then(|| cloud.defer_writes_to("s"));
            let e = write(&cloud).expect_err(what);
            assert!(!refused_before_append(&e), "{what}: {e:#}");
            assert_eq!(std::fs::read(&log).unwrap(), bytes, "{what}");
            // The write got as far as its mark.
            assert!(
                owed::pending(&session, OwedClass::StateLog).is_some(),
                "{what}: {e:#}"
            );
            let noted = own_writes_for_test(&session);
            if noted != (0, false) {
                wrong.push((what, deferred, noted));
            }
        }
    }
    assert_eq!(wrong, [], "noted as writes");
}

/// A log that a failed write left longer, or another file in its place, may
/// hold what was written; one that can't be read tells nothing.
#[test]
fn a_log_is_unchanged_only_when_it_is_the_same_file_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    assert!(!unchanged_since(&log, file_stamp(&log)), "no file");
    std::fs::write(&log, b"one\n").unwrap();
    let before = file_stamp(&log);
    assert!(unchanged_since(&log, before));
    std::fs::write(&log, b"one\npart").unwrap();
    assert!(!unchanged_since(&log, before), "part of a line went in");

    let before = file_stamp(&log);
    let modified = std::fs::metadata(&log).unwrap().modified().unwrap();
    let other = dir.path().join("other");
    std::fs::write(&other, b"two\npart").unwrap();
    let file = std::fs::File::options().write(true).open(&other).unwrap();
    file.set_modified(modified).unwrap();
    std::fs::rename(&other, &log).unwrap();
    assert!(!unchanged_since(&log, before), "another file is there");
}

/// A write cut back off the log leaves its bytes as they were, at another
/// time. A repair that stays, or another file in the log's place, doesn't.
#[test]
fn a_log_is_taken_back_only_when_it_holds_what_it_held() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    assert!(!taken_back_since(&log, file_stamp(&log)), "no file");
    std::fs::write(&log, b"one").unwrap();
    let before = file_stamp(&log);
    let append = || std::fs::File::options().append(true).open(&log).unwrap();
    std::io::Write::write_all(&mut append(), b"\npart").unwrap();
    append().set_len(3).unwrap();
    append()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    assert!(!unchanged_since(&log, before));
    assert!(taken_back_since(&log, before));

    append().set_len(4).unwrap();
    assert!(!taken_back_since(&log, before), "a repair stays");

    let other = dir.path().join("other");
    std::fs::write(&other, b"two").unwrap();
    std::fs::rename(&other, &log).unwrap();
    assert!(!taken_back_since(&log, before), "another file is there");
}

/// An append the disk had no room for puts nothing in the log, whose
/// modification time moves all the same. It is no write, so the command
/// answers with the append's own error and not that a push is owed.
#[test]
fn an_append_refused_by_a_full_disk_is_not_a_write() {
    use crate::engine::persistence::full_disk;
    for deferred in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, _s3) = noting(dir.path());
        let session = dir.path().join("s");
        let log = session.join(state_file_name("s"));
        let (bytes, before) = (std::fs::read(&log).unwrap(), file_stamp(&log));
        let _guard = deferred.then(|| cloud.defer_writes_to("s"));
        let e = full_disk::during(|| cloud.append_event("s", &rewound(), AT)).unwrap_err();
        assert!(
            format!("{e:#}").contains("failed to write event to"),
            "{e:#}"
        );
        assert!(PushFailure::of(&e).is_none(), "{e:#}");
        assert_eq!(std::fs::read(&log).unwrap(), bytes);
        assert!(!unchanged_since(&log, before), "the time moved");
        assert_eq!(
            own_writes_for_test(&session),
            (0, false),
            "deferred: {deferred}"
        );
    }
}

/// The same for the event of a `koto context add`: the add leaves no mark of
/// its own on the log, and one that was there before stays.
#[test]
fn an_add_refused_by_a_full_disk_leaves_no_mark_on_the_log() {
    use crate::engine::persistence::full_disk;
    let added = crate::engine::types::EventPayload::ContextAdded {
        key: "a.md".into(),
        hash: "0".repeat(64),
        size: 1,
        writer: None,
    };
    for owed_before in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, _s3) = noting(dir.path());
        let session = dir.path().join("s");
        let log = session.join(state_file_name("s"));
        if owed_before {
            owed::mark(&session, OwedClass::StateLog).unwrap();
        }
        let mark = owed::pending(&session, OwedClass::StateLog);
        assert_eq!(mark.is_some(), owed_before);
        let (bytes, before) = (std::fs::read(&log).unwrap(), file_stamp(&log));
        let e = full_disk::during(|| cloud.add_context_locked("s", &mut || Ok(()), &added, AT))
            .unwrap_err();
        assert!(e.is::<ContextEventFailed>(), "{e:#}");
        assert_eq!(std::fs::read(&log).unwrap(), bytes);
        assert!(!unchanged_since(&log, before), "the time moved");
        assert_eq!(
            owed::pending(&session, OwedClass::StateLog).is_some(),
            owed_before,
            "{e:#}"
        );
    }
}

/// A folder of keys is no key: neither a removal of it nor an add under its
/// name changes anything, and no more does an add below a key.
#[test]
fn a_key_that_clashes_with_a_folder_or_a_file_is_not_a_write() {
    type Write = fn(&CloudBackend) -> anyhow::Result<()>;
    let writes: [(&str, Write); 3] = [
        ("remove a folder", |c| c.remove("s", "n")),
        ("add over a folder", |c| c.add("s", "n", b"x")),
        ("add below a file", |c| c.add("s", "held.md/x", b"x")),
    ];
    let mut wrong = Vec::new();
    for (what, write) in writes {
        for deferred in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (cloud, _s3) = noting(dir.path());
            cloud.local().add("s", "n/x.md", b"x").unwrap();
            cloud.local().add("s", "held.md", b"held").unwrap();
            let manifest = dir.path().join("s/ctx/manifest.json");
            let before = std::fs::read(&manifest).unwrap();
            let _guard = deferred.then(|| cloud.defer_writes_to("s"));
            write(&cloud).expect_err(what);
            assert_eq!(std::fs::read(&manifest).unwrap(), before, "{what}");
            let noted = own_writes_for_test(&dir.path().join("s")).0;
            if noted != 0 {
                wrong.push((what, deferred, noted));
            }
        }
    }
    // A key that stays on this host has a branch of its own.
    let dir = tempfile::tempdir().unwrap();
    let (cloud, _s3) = noting(dir.path());
    let key = crate::workflows_surface::PUBLISH_LOCATION_KEY;
    cloud.local().add("s", "held.md", b"held").unwrap();
    std::fs::create_dir_all(dir.path().join("s/ctx").join(key)).unwrap();
    cloud.remove("s", key).expect_err("a folder");
    let noted = own_writes_for_test(&dir.path().join("s")).0;
    if noted != 0 {
        wrong.push(("remove a host-local folder", false, noted));
    }
    assert_eq!(wrong, [], "noted as writes");
}

/// An add that finds another session under its name stores nothing and is no
/// write. What this command stored before it stays one.
#[test]
fn an_add_refused_because_its_session_was_replaced_is_not_a_write() {
    /// Give the log of `s` under `dir` the session id `id`.
    fn set_id(dir: &Path, id: &str) {
        let log = dir.join("s").join(state_file_name("s"));
        let text = std::fs::read_to_string(&log).unwrap();
        let (header, events) = text.split_once('\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_str(header).unwrap();
        header["session_id"] = id.into();
        std::fs::write(&log, format!("{header}\n{events}")).unwrap();
    }
    let mut wrong = Vec::new();
    for deferred in [false, true] {
        for stored in [0, 1] {
            let dir = tempfile::tempdir().unwrap();
            let (cloud, _s3) = noting(dir.path());
            set_id(dir.path(), "first");
            cloud.local().read_header("s").unwrap();
            let _guard = deferred.then(|| cloud.defer_writes_to("s"));
            if stored == 1 {
                cloud.add("s", "stored.md", b"x").unwrap();
            }
            set_id(dir.path(), "second");

            let refused = cloud.add("s", "refused.md", b"x").expect_err("replaced");

            assert!(session_id_changed(&refused), "{refused:#}");
            let session = dir.path().join("s");
            assert!(!session.join("ctx/refused.md").exists());
            let noted = own_writes_for_test(&session).0;
            if noted != stored {
                wrong.push((deferred, stored, noted));
            }
        }
    }
    assert_eq!(wrong, [], "(deferred, stored before, noted)");
}

/// A decision is its record. The pointer that goes up ahead of an aimed one
/// and the probe of conditional writes are not, and a record the bucket
/// refused isn't there.
#[test]
fn a_decision_is_a_write_once_the_bucket_took_its_record() {
    let key = format!("koto/aimed/{}/000000000001", "t".repeat(16));
    let dir = tempfile::tempdir().unwrap();
    let (cloud, s3) = noting(dir.path());
    let object = format!("{PREFIX}/s/ctx/{key}");
    let pointer = aimed_pointer(&format!("{PREFIX}/s/"), &key).expect("an aimed record");
    s3.fail("PUT", &object, 403);
    cloud
        .put_decision_object("s", &key, b"{}")
        .expect_err("refused");
    assert!(s3.object(&pointer).is_some(), "{:?}", s3.keys());
    let session = dir.path().join("s");
    assert_eq!(own_writes_for_test(&session), (0, false), "refused");

    s3.clear_faults();
    cloud.put_decision_object("s", &key, b"{}").unwrap();
    assert_eq!(own_writes_for_test(&session), (0, true), "taken");
}

/// Removing a key neither copy has changes nothing.
#[test]
fn removing_a_key_nobody_has_is_not_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let (cloud, s3) = noting(dir.path());
    s3.put(&format!("{PREFIX}/s/ctx/manifest.json"), br#"{"keys":{}}"#);
    cloud.remove("s", "absent.md").unwrap();
    assert_eq!(own_writes_for_test(&dir.path().join("s")), (0, false));
}

/// Pushing what an earlier command wrote is no write of this one's, by any
/// of the ways it's pushed.
#[test]
fn a_push_of_older_writes_is_not_a_write() {
    type Push = fn(&CloudBackend) -> anyhow::Result<()>;
    let pushes: [(&str, bool, Push); 4] = [
        ("settle", false, |c| c.settle_owed("s")),
        ("flush", true, |c| c.flush_pending("s")),
        ("settle an open batch", true, |c| c.settle_owed("s")),
        ("a kept key", false, |c| {
            c.store_key("s", "held.md", None).map(drop)
        }),
    ];
    let mut wrong = Vec::new();
    for (what, open, push) in pushes {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, s3) = noting(dir.path());
        let session = dir.path().join("s");
        cloud.local().add("s", "held.md", b"held").unwrap();
        let hash = sync_stamp::sha256_hex(b"held");
        sync_stamp::mark_owed(&session, "held.md", &hash).unwrap();
        owed::mark(&session, OwedClass::StateLog).unwrap();
        owed::mark(&session, OwedClass::ContextManifest).unwrap();
        if open {
            open_batch(dir.path(), "s");
        }
        forget_own_writes_for_test();
        s3.clear_requests();
        push(&cloud).unwrap();
        assert!(
            s3.requests().iter().any(|r| r.method == "PUT"),
            "{what} pushed nothing"
        );
        let noted = own_writes_for_test(&session);
        if noted != (0, false) {
            wrong.push((what, noted));
        }
    }
    assert_eq!(wrong, [], "noted as writes");
}

/// A push that fails marks what it pushed owed again, for a write noted when
/// it was made.
#[test]
fn a_failed_push_of_older_writes_is_not_a_write() {
    type Push = fn(&CloudBackend);
    let pushes: [(&str, bool, Push); 5] = [
        ("settle", false, |c| assert!(c.settle_owed("s").is_err())),
        ("flush", true, |c| assert!(c.flush_pending("s").is_err())),
        ("a kept key", false, |c| {
            assert!(matches!(
                c.store_key("s", "held.md", None),
                Ok(KeyPush::Failed(_))
            ))
        }),
        ("one key", false, |c| {
            // The bucket's requests are noted by the write that pushes it.
            let _older = push_older_writes();
            let home = c.home("s");
            assert!(
                sync::try_push_context_key(c.local(), &c.bucket, &home, "s", "held.md", &[])
                    .is_err()
            )
        }),
        ("the whole session", false, |c| {
            let _older = push_older_writes();
            assert!(c.force_push_session("s").is_err())
        }),
    ];
    let mut wrong = Vec::new();
    for (what, open, push) in pushes {
        // On a thread of its own: a noted failure stays for the thread.
        let noted = std::thread::spawn(move || {
            let dir = tempfile::tempdir().unwrap();
            let (cloud, s3) = noting(dir.path());
            let session = dir.path().join("s");
            cloud.local().add("s", "held.md", b"held").unwrap();
            if open {
                open_batch(dir.path(), "s");
                let journal = Journal::new(&session);
                let lock = journal.lock().unwrap().unwrap();
                let add = batch::Op::Add {
                    key: "held.md".into(),
                };
                journal.record(&lock, &add).unwrap();
            }
            owed::mark(&session, OwedClass::StateLog).unwrap();
            forget_own_writes_for_test();
            s3.fail_all(500);
            push(&cloud);
            assert!(owed::any_required(&owed::owed(&session)), "{what}");
            own_writes_for_test(&session)
        })
        .join()
        .unwrap_or_else(|_| panic!("{what}"));
        if noted != (0, false) {
            wrong.push((what, noted));
        }
    }
    assert_eq!(wrong, [], "noted as writes");
}

/// A write that sends nothing leaves the version record owed with it. That
/// mark is no write by itself: the write is refused if its log is busy.
#[test]
fn the_version_record_of_an_unsent_write_is_not_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = FakeS3::start(BUCKET);
    let cloud = backend(dir.path(), &s3.endpoint());
    // The process keeps the name, so no other test may use it.
    let id = "sends-nothing";
    crate::session::store_context::set_offline_session(id);
    seed_session(dir.path(), id, None);
    seed_version(&cloud, id);
    forget_own_writes_for_test();
    cloud.count_version(id, &mut WriteMarks::default()).unwrap();
    let session = dir.path().join(id);
    assert!(owed::pending(&session, OwedClass::VersionRecord).is_some());
    assert_eq!(own_writes_for_test(&session), (0, false));
}

/// An init another one beat to the name wrote nothing, though it had marked
/// its objects owed. A link that leads nowhere stands in for the log the
/// other one created: it isn't there for the check before the marks, and
/// still takes the name when this init puts its own log in place.
#[test]
fn an_init_that_lost_its_name_is_not_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let (cloud, _s3) = noting(dir.path());
    let session = dir.path().join("t");
    std::fs::create_dir(&session).unwrap();
    let log = session.join(state_file_name("t"));
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &log).unwrap();
    let refused = try_init(&cloud, dir.path(), "t").expect_err("the name is taken");
    assert!(
        matches!(refused, crate::session::SessionError::Collision),
        "{refused}"
    );
    assert_eq!(own_writes_for_test(&session), (0, false));
}

/// An init that created its session is this command's write, whatever
/// becomes of its push.
#[test]
fn an_init_is_noted() {
    for refused in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, s3) = noting(dir.path());
        if refused {
            s3.fail_writes(403);
        }
        let _ = init(&cloud, dir.path(), "t");
        assert_eq!(
            own_writes_for_test(&dir.path().join("t")).0,
            1,
            "refused: {refused}"
        );
    }
}

/// Clearing the marker of a batch that began and never opened.
#[test]
fn clearing_a_batch_that_never_opened_is_not_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let (cloud, s3) = noting(dir.path());
    let session = dir.path().join("s");
    let journal = Journal::new(&session);
    let lock = journal.lock().unwrap().unwrap();
    journal.begin(&lock, b"{}").unwrap();
    drop(lock);
    let marker = format!("{PREFIX}/s/{BATCH_MARKER}");
    s3.put(&marker, b"{}");
    cloud.try_clear_unopened_batch("s");
    assert_eq!(s3.object(&marker), None, "the marker is gone");
    assert_eq!(own_writes_for_test(&session), (0, false));
}

// -- a child's log that ends in an unfinished line, here or in the bucket --

/// `koto session resolve --children auto` judges a child by the whole lines of
/// both logs.
#[test]
fn a_child_is_reconciled_by_whole_lines() {
    const PART: &[u8] = b"{\"seq\":9,\"type\":\"caf\xc3";
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let short = seed_session(base, "c", None);
    let long = diverged_remote(&short);
    let torn = |log: &[u8]| [log, PART].concat();
    let path = base.join("c").join(state_file_name("c"));
    let key = format!("{PREFIX}/c/{}", state_file_name("c"));

    for (here, there, expected, here_after, there_after) in [
        // The bucket's copy is put right.
        (
            short.clone(),
            torn(&short),
            ChildResolution::AcceptedLocal,
            short.clone(),
            short.clone(),
        ),
        (
            long.clone(),
            torn(&short),
            ChildResolution::AcceptedLocal,
            long.clone(),
            long.clone(),
        ),
        // Only whole lines come from it.
        (
            short.clone(),
            torn(&long),
            ChildResolution::AcceptedRemote,
            long.clone(),
            torn(&long),
        ),
        (
            torn(&short),
            long.clone(),
            ChildResolution::AcceptedRemote,
            long.clone(),
            long.clone(),
        ),
        // The line here stays for the next write to cut, and isn't sent.
        (
            torn(&short),
            short.clone(),
            ChildResolution::Identical,
            torn(&short),
            short.clone(),
        ),
        (
            torn(&long),
            short.clone(),
            ChildResolution::AcceptedLocal,
            torn(&long),
            long.clone(),
        ),
        (
            torn(&short),
            torn(&short),
            ChildResolution::AcceptedLocal,
            torn(&short),
            short.clone(),
        ),
    ] {
        let s3 = FakeS3::start(BUCKET);
        s3.put(&key, &there);
        std::fs::write(&path, &here).unwrap();
        let cloud = backend(base, &s3.endpoint());
        let shown = |log: &[u8]| String::from_utf8_lossy(log).to_string();
        let case = format!("here: {}\nthere: {}", shown(&here), shown(&there));
        assert_eq!(cloud.reconcile_child("c", "auto"), expected, "{case}");
        assert_eq!(
            shown(&std::fs::read(&path).unwrap()),
            shown(&here_after),
            "{case}"
        );
        assert_eq!(
            shown(&s3.object(&key).unwrap()),
            shown(&there_after),
            "{case}"
        );
    }
}
