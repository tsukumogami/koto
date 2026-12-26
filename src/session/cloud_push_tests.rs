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
fn push_state_after_write_is_a_conflict_when_the_412_survives_the_retry() {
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
    cloud
        .init_state_file_pushed(id, header, events)
        .expect("the local init succeeds")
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
fn init_state_file_is_a_conflict_when_the_412_survives_the_retry() {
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
fn flush_batch_is_a_conflict_when_the_412_survives_the_retry() {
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
