//! Tests for `koto session origin`'s read: each state on an anchor and on a
//! workflow session through its links, anchors written before koto recorded
//! origin, the choice among several links, a failed link write, and a store
//! that isn't the local one.

use super::*;
use crate::engine::types::{Event, StateFileHeader};
use crate::session::anchor::{
    self, OpenRequest, Source, ORIGIN_LINK_FAILED, ORIGIN_MALFORMED, ORIGIN_SELF,
};
use crate::session::context_log::WRITER_KOTO;
use crate::session::links::{LinkBody, LinkHints, Prefix};
use crate::session::local::LocalBackend;
use crate::session::SessionError;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ===== Harness =====

fn backend() -> (tempfile::TempDir, LocalBackend) {
    let tmp = tempfile::TempDir::new().unwrap();
    let b = LocalBackend::with_base_dir(tmp.path().join("sessions"));
    (tmp, b)
}

fn header(name: &str, kind: Option<&str>) -> StateFileHeader {
    let mut h: StateFileHeader = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    h.session_id = format!("id-{name}");
    h.kind = kind.map(str::to_string);
    h
}

/// A workflow session holding just a header.
fn make_session(b: &LocalBackend, name: &str) {
    b.create(name).unwrap();
    b.append_header(name, &header(name, None)).unwrap();
}

/// An anchor written by hand: a header with `kind: "anchor"` and one
/// `anchor_started` per payload, in order.
fn make_anchor(b: &LocalBackend, name: &str, started: &[serde_json::Value]) {
    b.create(name).unwrap();
    b.append_header(name, &header(name, Some("anchor")))
        .unwrap();
    for payload in started {
        let s: AnchorStarted = serde_json::from_value(payload.clone()).unwrap();
        b.append_event(
            name,
            &EventPayload::AnchorStarted(s),
            "2026-01-01T00:00:00.000Z",
        )
        .unwrap();
    }
}

fn started(opened: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut v = serde_json::json!({
        "source": "startup",
        "harness_session": "h",
        "opened": opened,
    });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

/// Write a `kind` link from `session` to `peer` with the given `at`, as
/// koto's own writer would.
fn link_at(b: &LocalBackend, session: &str, kind: LinkKind, peer: &str, at: &str) {
    let body = LinkBody {
        v: 1,
        session: peer.to_string(),
        session_id: None,
        workspace: None,
        prefix: Prefix::Absent,
        holder_session_id: None,
        at: at.to_string(),
        was: None,
        via: None,
    };
    b.add_with_writer(
        session,
        &links::link_key(kind, peer),
        &serde_json::to_vec(&body).unwrap(),
        WRITER_KOTO,
    )
    .unwrap();
}

fn link(b: &LocalBackend, session: &str, kind: LinkKind, peer: &str) {
    links::write_link(b, session, kind, peer, &LinkHints::default()).unwrap();
}

fn req(harness: &str, dispatched_by: Option<&str>) -> OpenRequest {
    OpenRequest {
        harness_session: harness.to_string(),
        source: Source::Startup,
        process: None,
        dispatched_by: dispatched_by.map(str::to_string),
        dispatcher_prefix: None,
        observed_key: None,
        workspace: None,
        transcript_path: None,
        authority: None,
        pointer_prefix: None,
    }
}

fn dispatched(by: &str, kind: DispatcherKind) -> Origin {
    Origin::Dispatched {
        dispatcher: by.to_string(),
        dispatcher_kind: kind,
        dispatcher_prefix: None,
        changed_by: None,
    }
}

fn unrecorded(named: &str, reason: &str) -> Origin {
    Origin::unrecorded(named, reason)
}

fn report<S: OriginStore>(store: &S, name: &str) -> OriginReport {
    origin_of(store, name).unwrap()
}

/// SHA-256 of every file under `dir`, by relative path.
fn hashes(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.insert(
                    p.strip_prefix(dir).unwrap().to_path_buf(),
                    crate::cache::sha256_hex(&bytes),
                );
            }
        }
    }
    out
}

// ===== Anchors =====

#[test]
fn an_anchor_reports_each_state_its_open_recorded() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("d1", Some("anchor-parent"))).unwrap();
    anchor::open(&b, &req("n1", None)).unwrap();
    anchor::open(&b, &req("n2", Some(""))).unwrap();
    anchor::open(&b, &req("m1", Some("a b"))).unwrap();
    anchor::open(&b, &req("s1", Some("anchor-s1"))).unwrap();

    let got = report(&b, "anchor-d1");
    assert_eq!(got.session, "anchor-d1");
    assert_eq!(got.via.as_deref(), Some("anchor-d1"));
    assert_eq!(
        got.origin,
        dispatched("anchor-parent", DispatcherKind::Anchor)
    );
    assert_eq!(report(&b, "anchor-n1").origin, Origin::NoDispatcher);
    assert_eq!(report(&b, "anchor-n2").origin, Origin::NoDispatcher);
    match report(&b, "anchor-m1").origin {
        Origin::Unrecorded { named, reason } => {
            assert_eq!(reason, ORIGIN_MALFORMED);
            assert!(named.starts_with("sha256:"), "{named}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        report(&b, "anchor-s1").origin,
        unrecorded("anchor-s1", ORIGIN_SELF)
    );
}

#[test]
fn the_json_carries_the_fields_of_each_state_only() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("j1", Some("anchor-parent"))).unwrap();
    anchor::open(&b, &req("j2", None)).unwrap();
    anchor::open(&b, &req("j3", Some("anchor-j3"))).unwrap();

    let v = serde_json::to_value(report(&b, "anchor-j1")).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "session": "anchor-j1",
            "via": "anchor-j1",
            "origin": {
                "state": "dispatched",
                "dispatcher": "anchor-parent",
                "dispatcher_kind": "anchor",
            },
            "ties": [{
                "peer": null,
                "kind": "unknown",
                "reason": REASON_SKIP_NOT_CHECKED,
                "since": v["ties"][0]["since"],
            }, {
                "peer": "anchor-parent",
                "kind": "dispatch",
                "since": v["ties"][0]["since"],
            }],
        })
    );
    let v = serde_json::to_value(report(&b, "anchor-j2")).unwrap();
    assert_eq!(v["origin"], serde_json::json!({"state": "none"}));
    let v = serde_json::to_value(report(&b, "anchor-j3")).unwrap();
    assert_eq!(
        v["origin"],
        serde_json::json!({
            "state": "unrecorded",
            "named": "anchor-j3",
            "reason": ORIGIN_SELF,
        })
    );

    make_session(&b, "lone");
    let v = serde_json::to_value(report(&b, "lone")).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"session": "lone", "via": null, "origin": {"state": "none"}, "ties": []})
    );
}

#[test]
fn a_continue_never_supplies_the_origin() {
    let (_tmp, b) = backend();
    // A real continue with another dispatcher: the creating event stands.
    anchor::open(&b, &req("c1", None)).unwrap();
    anchor::open(&b, &req("c1", Some("anchor-later"))).unwrap();
    assert_eq!(report(&b, "anchor-c1").origin, Origin::NoDispatcher);

    // A log whose first event is a continue naming a dispatcher, with its
    // link present, and whose creating event comes after it.
    make_anchor(
        &b,
        "anchor-c2",
        &[
            started(
                "continued",
                serde_json::json!({
                    "dispatched_by": "anchor-x",
                    "origin": {"state": "dispatched", "dispatcher": "anchor-x"},
                }),
            ),
            started("new", serde_json::json!({"origin": {"state": "none"}})),
        ],
    );
    link(&b, "anchor-c2", LinkKind::DispatchedBy, "anchor-x");
    assert_eq!(report(&b, "anchor-c2").origin, Origin::NoDispatcher);

    // The same for the legacy read: the continue's `dispatched_by` is not
    // the creating event's.
    make_anchor(
        &b,
        "anchor-c3",
        &[
            started("new", serde_json::json!({})),
            started(
                "continued",
                serde_json::json!({"dispatched_by": "anchor-x"}),
            ),
        ],
    );
    link(&b, "anchor-c3", LinkKind::DispatchedBy, "anchor-x");
    assert_eq!(
        report(&b, "anchor-c3").origin,
        unrecorded("", REASON_LEGACY)
    );

    // Reopened and successor events are creating events too.
    for (name, opened) in [("anchor-r1", "reopened"), ("anchor-r1-s2", "successor")] {
        make_anchor(
            &b,
            name,
            &[started(
                opened,
                serde_json::json!({"origin": {"state": "dispatched", "dispatcher": "anchor-p"}}),
            )],
        );
        link(&b, name, LinkKind::DispatchedBy, "anchor-p");
        assert_eq!(
            report(&b, name).origin,
            dispatched("anchor-p", DispatcherKind::Anchor),
            "{opened}"
        );
    }
}

#[test]
fn an_anchor_from_before_origin_reads_by_the_legacy_rule() {
    let (_tmp, b) = backend();
    make_anchor(
        &b,
        "anchor-old1",
        &[started(
            "new",
            serde_json::json!({"dispatched_by": "anchor-parent"}),
        )],
    );
    link(&b, "anchor-old1", LinkKind::DispatchedBy, "anchor-parent");
    assert_eq!(
        report(&b, "anchor-old1").origin,
        dispatched("anchor-parent", DispatcherKind::Anchor)
    );

    make_anchor(&b, "anchor-old2", &[started("new", serde_json::json!({}))]);
    assert_eq!(
        report(&b, "anchor-old2").origin,
        unrecorded("", REASON_LEGACY)
    );

    // A legacy event naming a dispatcher with no link beside it.
    make_anchor(
        &b,
        "anchor-old3",
        &[started(
            "new",
            serde_json::json!({"dispatched_by": "anchor-parent"}),
        )],
    );
    assert_eq!(
        report(&b, "anchor-old3").origin,
        unrecorded("anchor-parent", REASON_LINK_NOT_FOUND)
    );

    // A log with no anchor_started at all names nobody either.
    make_anchor(&b, "anchor-old4", &[]);
    assert_eq!(
        report(&b, "anchor-old4").origin,
        unrecorded("", REASON_LEGACY)
    );
}

#[test]
fn a_named_dispatcher_without_its_link_is_unrecorded_on_the_anchor_and_its_sessions() {
    let (_tmp, b) = backend();
    let creating = [started(
        "new",
        serde_json::json!({
            "dispatched_by": "anchor-parent",
            "origin": {"state": "dispatched", "dispatcher": "anchor-parent"},
        }),
    )];
    make_anchor(&b, "anchor-nl1", &creating);
    assert_eq!(
        report(&b, "anchor-nl1").origin,
        unrecorded("anchor-parent", REASON_LINK_NOT_FOUND)
    );
    make_session(&b, "w1");
    link(&b, "w1", LinkKind::HeldBy, "anchor-nl1");
    let got = report(&b, "w1");
    assert_eq!(got.via.as_deref(), Some("anchor-nl1"));
    assert_eq!(
        got.origin,
        unrecorded("anchor-parent", REASON_LINK_NOT_FOUND)
    );

    // With the event recording the failure, its reason is given.
    make_anchor(&b, "anchor-nl2", &creating);
    b.append_event(
        "anchor-nl2",
        &EventPayload::OriginUnrecorded(crate::engine::types::OriginUnrecorded {
            named: "anchor-parent".to_string(),
            reason: ORIGIN_LINK_FAILED.to_string(),
        }),
        "2026-01-01T00:00:01.000Z",
    )
    .unwrap();
    assert_eq!(
        report(&b, "anchor-nl2").origin,
        unrecorded("anchor-parent", ORIGIN_LINK_FAILED)
    );
}

#[test]
fn a_successors_link_to_its_predecessor_is_not_its_dispatcher() {
    let (_tmp, b) = backend();
    make_anchor(&b, "anchor-b", &[started("new", serde_json::json!({}))]);
    make_anchor(
        &b,
        "anchor-b-s2",
        &[started(
            "successor",
            serde_json::json!({
                "predecessor": "anchor-b",
                "reason": "closed",
                "origin": {"state": "none"},
            }),
        )],
    );
    link(&b, "anchor-b-s2", LinkKind::DispatchedBy, "anchor-b");
    assert_eq!(report(&b, "anchor-b-s2").origin, Origin::NoDispatcher);

    // A successor named a dispatcher whose link is missing, while its
    // predecessor link is there: still unrecorded.
    make_anchor(
        &b,
        "anchor-b-s3",
        &[started(
            "successor",
            serde_json::json!({
                "predecessor": "anchor-b",
                "reason": "closed",
                "dispatched_by": "anchor-d",
                "origin": {"state": "dispatched", "dispatcher": "anchor-d"},
            }),
        )],
    );
    link(&b, "anchor-b-s3", LinkKind::DispatchedBy, "anchor-b");
    assert_eq!(
        report(&b, "anchor-b-s3").origin,
        unrecorded("anchor-d", REASON_LINK_NOT_FOUND)
    );
}

// ===== Workflow sessions =====

#[test]
fn a_workflow_sessions_own_dispatched_by_link_comes_first() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("h1", None)).unwrap();
    make_session(&b, "w1");
    link(&b, "w1", LinkKind::HeldBy, "anchor-h1");
    link(&b, "w1", LinkKind::DispatchedBy, "coordinator");
    let got = report(&b, "w1");
    assert_eq!(got.via, None);
    assert_eq!(
        got.origin,
        dispatched("coordinator", DispatcherKind::Workflow)
    );
}

#[test]
fn a_workflow_session_reads_through_the_anchor_that_held_it() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("h1", Some("anchor-coord"))).unwrap();
    make_session(&b, "w1");
    let held = anchor::hold(&b, "w1", "anchor-h1", "init").unwrap();
    assert_eq!(held.linked, vec!["anchor-h1".to_string()]);
    let got = report(&b, "w1");
    assert_eq!(got.session, "w1");
    assert_eq!(got.via.as_deref(), Some("anchor-h1"));
    assert_eq!(
        got.origin,
        dispatched("anchor-coord", DispatcherKind::Anchor)
    );

    anchor::open(&b, &req("h2", None)).unwrap();
    make_session(&b, "w2");
    anchor::hold(&b, "w2", "anchor-h2", "init").unwrap();
    assert_eq!(report(&b, "w2").origin, Origin::NoDispatcher);
}

#[test]
fn a_held_by_anchor_that_is_gone_reports_anchor_not_found() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("gone", Some("anchor-coord"))).unwrap();
    make_session(&b, "w1");
    anchor::hold(&b, "w1", "anchor-gone", "init").unwrap();
    b.cleanup("anchor-gone").unwrap();
    let got = report(&b, "w1");
    assert_eq!(got.via.as_deref(), Some("anchor-gone"));
    assert_eq!(got.origin, unrecorded("", REASON_ANCHOR_NOT_FOUND));

    // An anchor that is there but can't be read is a failed read, not a
    // missing anchor.
    anchor::open(&b, &req("garbled", None)).unwrap();
    make_session(&b, "w3");
    anchor::hold(&b, "w3", "anchor-garbled", "init").unwrap();
    std::fs::write(
        b.session_dir("anchor-garbled")
            .join(crate::session::state_file_name("anchor-garbled")),
        "not a header\n",
    )
    .unwrap();
    let err = origin_of(&b, "w3").unwrap_err();
    assert!(err.downcast_ref::<OriginRefusal>().is_none(), "{err:#}");

    // A held-by link to a session that isn't an anchor reads the same.
    make_session(&b, "not-an-anchor");
    make_session(&b, "w2");
    link(&b, "w2", LinkKind::HeldBy, "not-an-anchor");
    assert_eq!(
        report(&b, "w2").origin,
        unrecorded("", REASON_ANCHOR_NOT_FOUND)
    );
}

#[test]
fn the_held_by_link_written_first_is_followed() {
    let (_tmp, b) = backend();
    anchor::open(&b, &req("aaa", Some("anchor-later-coord"))).unwrap();
    anchor::open(&b, &req("zzz", Some("anchor-first-coord"))).unwrap();
    make_session(&b, "w1");
    // The earlier link names the anchor whose name sorts last, so the name
    // fallback alone would pick the other one.
    link_at(
        &b,
        "w1",
        LinkKind::HeldBy,
        "anchor-zzz",
        "2026-01-01T00:00:00.000Z",
    );
    link_at(
        &b,
        "w1",
        LinkKind::HeldBy,
        "anchor-aaa",
        "2026-01-02T00:00:00.000Z",
    );
    let got = report(&b, "w1");
    assert_eq!(got.via.as_deref(), Some("anchor-zzz"));
    assert_eq!(
        got.origin,
        dispatched("anchor-first-coord", DispatcherKind::Anchor)
    );

    // Equal `at` values fall back to the lowest peer name; so do two
    // unreadable ones, and a readable one beats an unreadable one.
    make_session(&b, "w2");
    for peer in ["anchor-zzz", "anchor-aaa"] {
        link_at(&b, "w2", LinkKind::HeldBy, peer, "2026-01-01T00:00:00.000Z");
    }
    assert_eq!(report(&b, "w2").via.as_deref(), Some("anchor-aaa"));
    make_session(&b, "w3");
    for peer in ["anchor-zzz", "anchor-aaa"] {
        link_at(&b, "w3", LinkKind::HeldBy, peer, "not a time");
    }
    assert_eq!(report(&b, "w3").via.as_deref(), Some("anchor-aaa"));
    make_session(&b, "w4");
    link_at(&b, "w4", LinkKind::HeldBy, "anchor-aaa", "not a time");
    link_at(
        &b,
        "w4",
        LinkKind::HeldBy,
        "anchor-zzz",
        "2026-01-01T00:00:00.000Z",
    );
    assert_eq!(report(&b, "w4").via.as_deref(), Some("anchor-zzz"));

    // The same choice among dispatched-by links.
    make_session(&b, "w5");
    link_at(
        &b,
        "w5",
        LinkKind::DispatchedBy,
        "zeta",
        "2026-01-01T00:00:00.000Z",
    );
    link_at(
        &b,
        "w5",
        LinkKind::DispatchedBy,
        "alpha",
        "2026-01-03T00:00:00.000Z",
    );
    assert_eq!(
        report(&b, "w5").origin,
        dispatched("zeta", DispatcherKind::Workflow)
    );
}

#[test]
fn a_workflow_session_with_neither_link_reports_none() {
    let (_tmp, b) = backend();
    make_session(&b, "w1");
    // A continues link joins no origin.
    make_session(&b, "w0");
    links::write_continues(&b, "w1", "w0", &Default::default()).unwrap();
    let got = report(&b, "w1");
    assert_eq!(got.via, None);
    assert_eq!(got.origin, Origin::NoDispatcher);
}

#[test]
fn a_bad_name_or_a_missing_session_is_refused() {
    let (_tmp, b) = backend();
    for name in ["", "../x", "a b"] {
        let err = origin_of(&b, name).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<OriginRefusal>(),
                Some(OriginRefusal::InvalidName(_))
            ),
            "{name:?}: {err}"
        );
    }
    let err = origin_of(&b, "nope").unwrap_err();
    assert_eq!(
        err.downcast_ref::<OriginRefusal>(),
        Some(&OriginRefusal::NoSuchSession)
    );
}

#[test]
fn the_read_writes_nothing() {
    let (tmp, b) = backend();
    anchor::open(&b, &req("h1", Some("anchor-coord"))).unwrap();
    make_session(&b, "w1");
    anchor::hold(&b, "w1", "anchor-h1", "init").unwrap();
    let before = hashes(tmp.path());
    report(&b, "w1");
    report(&b, "anchor-h1");
    assert_eq!(hashes(tmp.path()), before);
}

// ===== A failed link write =====

/// A local store whose dispatched-by link writes fail with an error
/// carrying [`STORE_SECRET`], as a remote store's error text might carry an
/// endpoint or a credential fragment.
struct LinkFails {
    inner: LocalBackend,
}

const STORE_SECRET: &str = "MARKER-endpoint-s3.example.internal-tok_7f3a9c";

impl SessionBackend for LinkFails {
    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        self.inner.create(id)
    }
    fn session_dir(&self, id: &str) -> PathBuf {
        self.inner.session_dir(id)
    }
    fn exists(&self, id: &str) -> bool {
        self.inner.exists(id)
    }
    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        self.inner.cleanup(id)
    }
    fn list(&self) -> anyhow::Result<Vec<crate::session::SessionInfo>> {
        self.inner.list()
    }
    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()> {
        self.inner.append_header(id, header)
    }
    fn append_event(&self, id: &str, payload: &EventPayload, ts: &str) -> anyhow::Result<()> {
        self.inner.append_event(id, payload, ts)
    }
    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        events: Vec<Event>,
    ) -> Result<(), SessionError> {
        self.inner.init_state_file(id, header, events)
    }
    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        self.inner.read_events(id)
    }
    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        self.inner.read_header(id)
    }
    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError> {
        self.inner.ensure_pushed(id)
    }
    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.inner.relocate(from, to)
    }
    fn lock_state_file(&self, id: &str) -> Result<crate::session::SessionLock, SessionError> {
        self.inner.lock_state_file(id)
    }
}

impl OriginStore for LinkFails {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(session, key)
    }
    fn keys_answered(&self, _session: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

impl ContextStore for LinkFails {
    fn add(&self, session: &str, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.inner.add(session, key, content)
    }
    fn add_with_writer(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        if key.starts_with(&format!("koto/links/{}/", LinkKind::DispatchedBy.as_str())) {
            anyhow::bail!("PUT {key} failed: 403 from {STORE_SECRET}");
        }
        self.inner.add_with_writer(session, key, content, writer)
    }
    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(session, key)
    }
    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        self.inner.ctx_exists(session, key)
    }
    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        self.inner.remove(session, key)
    }
    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        self.inner.list_keys(session, prefix)
    }
}

#[test]
fn after_a_failed_link_write_the_answer_is_unrecorded_and_carries_no_part_of_the_error() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = LinkFails {
        inner: LocalBackend::with_base_dir(tmp.path().join("sessions")),
    };
    // The double's error really does carry the marker through the link
    // writer, so its absence below is the open's and the read's doing.
    make_session(&store.inner, "probe");
    let err = links::write_link_via(
        &store,
        "probe",
        LinkKind::DispatchedBy,
        "anchor-parent",
        &LinkHints::default(),
        Some("anchor"),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains(STORE_SECRET), "{err:#}");

    anchor::open(&store, &req("f1", Some("anchor-parent"))).unwrap();
    make_session(&store.inner, "w1");
    anchor::hold(&store, "w1", "anchor-f1", "init").unwrap();

    for name in ["anchor-f1", "w1"] {
        let got = report(&store, name);
        assert_eq!(got.via.as_deref(), Some("anchor-f1"), "{name}");
        assert_eq!(
            got.origin,
            unrecorded("anchor-parent", ORIGIN_LINK_FAILED),
            "{name}"
        );
        let json = serde_json::to_string(&got).unwrap();
        for part in [
            "MARKER",
            "endpoint",
            "s3.example",
            "internal",
            "tok_7f3a9c",
            "failed: 403",
            "PUT",
        ] {
            assert!(!json.contains(part), "{name}: {part} in {json}");
        }
        // A bare "403" also turns up in the ties' times, such as a since of
        // "04:54:59.403Z", so look for it with those left out. Nothing else
        // in the report changes from run to run.
        let mut untimed = got;
        for tie in &mut untimed.ties {
            tie.since = None;
        }
        let json = serde_json::to_string(&untimed).unwrap();
        assert!(!json.contains("403"), "{name}: 403 in {json}");
    }
}

// ===== A store that isn't the local one =====

/// A store held in memory, with no sessions directory behind it: its
/// `session_dir` names a path that never exists, and every write fails. A
/// read that went to the local files, or that wrote anything, fails here.
#[derive(Default)]
struct Remote {
    sessions: HashMap<String, (StateFileHeader, Vec<Event>)>,
    keys: HashMap<(String, String), Vec<u8>>,
    forbidden_calls: Mutex<Vec<String>>,
}

impl Remote {
    fn session(&mut self, name: &str, kind: Option<&str>, events: Vec<serde_json::Value>) {
        let events = events
            .into_iter()
            .enumerate()
            .map(|(i, mut e)| {
                e["seq"] = serde_json::json!(i + 1);
                e["timestamp"] = serde_json::json!("2026-01-01T00:00:00.000Z");
                serde_json::from_value::<Event>(e).unwrap()
            })
            .collect();
        self.sessions
            .insert(name.to_string(), (header(name, kind), events));
    }

    fn key(&mut self, session: &str, kind: LinkKind, peer: &str) {
        let body = serde_json::json!({
            "v": 1,
            "session": peer,
            "session_id": null,
            "workspace": null,
            "at": "2026-01-01T00:00:00.000Z",
        });
        self.keys.insert(
            (session.to_string(), links::link_key(kind, peer)),
            serde_json::to_vec(&body).unwrap(),
        );
    }

    fn refuse(&self, what: String) -> anyhow::Error {
        self.forbidden_calls.lock().unwrap().push(what.clone());
        anyhow::anyhow!("write refused: {what}")
    }
}

impl SessionBackend for Remote {
    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        Err(self.refuse(format!("create {id}")))
    }
    fn session_dir(&self, id: &str) -> PathBuf {
        PathBuf::from("/nonexistent/koto-origin-remote-double").join(id)
    }
    fn exists(&self, id: &str) -> bool {
        self.sessions.contains_key(id)
    }
    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        Err(self.refuse(format!("cleanup {id}")))
    }
    fn list(&self) -> anyhow::Result<Vec<crate::session::SessionInfo>> {
        Ok(Vec::new())
    }
    fn append_header(&self, id: &str, _header: &StateFileHeader) -> anyhow::Result<()> {
        Err(self.refuse(format!("append_header {id}")))
    }
    fn append_event(&self, id: &str, _payload: &EventPayload, _ts: &str) -> anyhow::Result<()> {
        Err(self.refuse(format!("append_event {id}")))
    }
    fn init_state_file(
        &self,
        id: &str,
        _header: StateFileHeader,
        _events: Vec<Event>,
    ) -> Result<(), SessionError> {
        Err(SessionError::Other(self.refuse(format!("init {id}"))))
    }
    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        self.sessions
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no session {id}"))
    }
    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        Ok(self.read_events(id)?.0)
    }
    fn ensure_pushed(&self, _id: &str) -> Result<(), SessionError> {
        Ok(())
    }
    fn relocate(&self, from: &str, _to: &str) -> anyhow::Result<()> {
        Err(self.refuse(format!("relocate {from}")))
    }
    fn lock_state_file(&self, id: &str) -> Result<crate::session::SessionLock, SessionError> {
        Err(SessionError::Other(self.refuse(format!("lock {id}"))))
    }
}

impl Remote {
    fn peek(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.keys
            .get(&(session.to_string(), key.to_string()))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no key {key}"))
    }
}

/// The read the origin verb uses instead of `get`, which writes nothing.
impl OriginStore for Remote {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.peek(session, key)
    }
    fn keys_answered(&self, _session: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

impl ContextStore for Remote {
    fn add(&self, session: &str, key: &str, _content: &[u8]) -> anyhow::Result<()> {
        Err(self.refuse(format!("add {session} {key}")))
    }
    fn add_with_writer(
        &self,
        session: &str,
        key: &str,
        _content: &[u8],
        _writer: &str,
    ) -> anyhow::Result<()> {
        Err(self.refuse(format!("add {session} {key}")))
    }
    /// Counted as a write: the cloud backend's `get` may push this host's
    /// copy of the key to the bucket, so the origin read must never use it.
    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.forbidden_calls
            .lock()
            .unwrap()
            .push(format!("get (may push) {session} {key}"));
        self.peek(session, key)
    }
    /// Counted as a write too: a read that answered from it couldn't tell a
    /// failed read from a missing key.
    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        self.forbidden_calls
            .lock()
            .unwrap()
            .push(format!("ctx_exists {session} {key}"));
        self.keys
            .contains_key(&(session.to_string(), key.to_string()))
    }
    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        Err(self.refuse(format!("remove {session} {key}")))
    }
    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        let mut keys: Vec<String> = self
            .keys
            .keys()
            .filter(|(s, k)| s == session && prefix.is_none_or(|p| k.starts_with(p)))
            .map(|(_, k)| k.clone())
            .collect();
        keys.sort();
        Ok(keys)
    }
}

#[test]
fn the_read_goes_through_the_configured_store_and_not_the_local_files() {
    let mut remote = Remote::default();
    let creating = |origin: serde_json::Value| {
        serde_json::json!({
            "type": "anchor_started",
            "payload": started("new", serde_json::json!({"origin": origin})),
        })
    };
    remote.session(
        "anchor-r1",
        Some("anchor"),
        vec![creating(
            serde_json::json!({"state": "dispatched", "dispatcher": "anchor-coord"}),
        )],
    );
    remote.key("anchor-r1", LinkKind::DispatchedBy, "anchor-coord");
    remote.session(
        "anchor-r2",
        Some("anchor"),
        vec![
            creating(serde_json::json!({"state": "dispatched", "dispatcher": "anchor-coord"})),
            serde_json::json!({
                "type": "origin_unrecorded",
                "payload": {"named": "anchor-coord", "reason": ORIGIN_LINK_FAILED},
            }),
        ],
    );
    // The event recording the failed link explains a missing link only: a
    // link written there later settles the anchor as dispatched (koto#1126).
    remote.key("anchor-r2", LinkKind::DispatchedBy, "anchor-coord");
    remote.session("w1", None, Vec::new());
    remote.key("w1", LinkKind::HeldBy, "anchor-r1");
    remote.session("w2", None, Vec::new());
    remote.key("w2", LinkKind::HeldBy, "anchor-r2");
    // Two held-by links, so their bodies are read to choose: equal `at`
    // values, so the lowest name wins.
    remote.session("w5", None, Vec::new());
    remote.key("w5", LinkKind::HeldBy, "anchor-r2");
    remote.key("w5", LinkKind::HeldBy, "anchor-r1");
    remote.session("w3", None, Vec::new());
    remote.key("w3", LinkKind::DispatchedBy, "coordinator");
    remote.session("w4", None, Vec::new());
    remote.key("w4", LinkKind::HeldBy, "anchor-missing");

    let r1 = report(&remote, "anchor-r1");
    assert_eq!(
        r1.origin,
        dispatched("anchor-coord", DispatcherKind::Anchor)
    );
    let w1 = report(&remote, "w1");
    assert_eq!(w1.via.as_deref(), Some("anchor-r1"));
    assert_eq!(
        w1.origin,
        dispatched("anchor-coord", DispatcherKind::Anchor)
    );
    assert_eq!(
        report(&remote, "w2").origin,
        dispatched("anchor-coord", DispatcherKind::Anchor)
    );
    assert_eq!(
        report(&remote, "w3").origin,
        dispatched("coordinator", DispatcherKind::Workflow)
    );
    assert_eq!(
        report(&remote, "w4").origin,
        unrecorded("", REASON_ANCHOR_NOT_FOUND)
    );
    let w5 = report(&remote, "w5");
    assert_eq!(w5.via.as_deref(), Some("anchor-r1"));
    assert_eq!(
        w5.origin,
        dispatched("anchor-coord", DispatcherKind::Anchor)
    );
    // Nothing went through `get`, which may push, or `ctx_exists`, which
    // can't report a failed read; and nothing was written.
    assert_eq!(
        *remote.forbidden_calls.lock().unwrap(),
        Vec::<String>::new()
    );
    assert!(!Path::new("/nonexistent/koto-origin-remote-double").exists());
}

// ===== The cost of the downward walk =====

/// A local store that counts the reads [`below`] makes: each event-log
/// read by session, and each key listing by session and prefix.
struct Counted {
    inner: LocalBackend,
    events: Mutex<BTreeMap<String, usize>>,
    listings: Mutex<BTreeMap<(String, String), usize>>,
}

impl SessionBackend for Counted {
    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        self.inner.create(id)
    }
    fn session_dir(&self, id: &str) -> PathBuf {
        self.inner.session_dir(id)
    }
    fn exists(&self, id: &str) -> bool {
        self.inner.exists(id)
    }
    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        self.inner.cleanup(id)
    }
    fn list(&self) -> anyhow::Result<Vec<crate::session::SessionInfo>> {
        self.inner.list()
    }
    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()> {
        self.inner.append_header(id, header)
    }
    fn append_event(&self, id: &str, payload: &EventPayload, ts: &str) -> anyhow::Result<()> {
        self.inner.append_event(id, payload, ts)
    }
    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        events: Vec<Event>,
    ) -> Result<(), SessionError> {
        self.inner.init_state_file(id, header, events)
    }
    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        *self
            .events
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default() += 1;
        self.inner.read_events(id)
    }
    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        self.inner.read_header(id)
    }
    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError> {
        self.inner.ensure_pushed(id)
    }
    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.inner.relocate(from, to)
    }
    fn lock_state_file(&self, id: &str) -> Result<crate::session::SessionLock, SessionError> {
        self.inner.lock_state_file(id)
    }
}

impl OriginStore for Counted {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(session, key)
    }
    fn keys_answered(&self, _session: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

impl ContextStore for Counted {
    fn add(&self, session: &str, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.inner.add(session, key, content)
    }
    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(session, key)
    }
    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        self.inner.ctx_exists(session, key)
    }
    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        self.inner.remove(session, key)
    }
    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        *self
            .listings
            .lock()
            .unwrap()
            .entry((session.to_string(), prefix.unwrap_or("").to_string()))
            .or_default() += 1;
        self.inner.list_keys(session, prefix)
    }
}

/// koto#837: the walk under `decisions open --at` reads each session's
/// links once per kind, and each anchor's log once however many sessions
/// it holds. Before the fix it read a held session's held-by links twice
/// and its anchor's whole log once per held session, so the walk over a
/// store grew with sessions times their anchors' logs.
#[test]
fn the_downward_walk_reads_each_anchor_once_and_each_link_kind_once() {
    const HELD: usize = 12;
    let (_tmp, b) = backend();
    anchor::open(&b, &req("h1", Some("anchor-coord"))).unwrap();
    let mut sessions = vec!["anchor-h1".to_string()];
    for i in 0..HELD {
        let name = format!("w{i}");
        make_session(&b, &name);
        anchor::hold(&b, &name, "anchor-h1", "init").unwrap();
        sessions.push(name);
    }
    let store = Counted {
        inner: b,
        events: Mutex::new(BTreeMap::new()),
        listings: Mutex::new(BTreeMap::new()),
    };
    let positions = std::collections::BTreeSet::from(["anchor-coord".to_string()]);

    let got = below(&store, &sessions, &positions);

    let want: std::collections::BTreeSet<String> = sessions.iter().cloned().collect();
    assert_eq!(got, want);
    let events = store.events.lock().unwrap();
    assert_eq!(
        events.get("anchor-h1").copied(),
        Some(1),
        "the anchor's log was read {events:?}"
    );
    let listings = store.listings.lock().unwrap();
    let repeated: Vec<_> = listings.iter().filter(|(_, n)| **n > 1).collect();
    assert!(repeated.is_empty(), "listed more than once: {repeated:?}");
}

// ===== An anchor whose link is missing (koto#1126) =====

/// An anchor whose creating event names `dispatcher` with no dispatched-by
/// link to it; with `failed`, followed by the event an open appends when
/// that link's write failed.
fn unlinked(b: &LocalBackend, name: &str, dispatcher: &str, failed: bool) {
    make_anchor(
        b,
        name,
        &[started(
            "new",
            serde_json::json!({
                "dispatched_by": dispatcher,
                "origin": {"state": "dispatched", "dispatcher": dispatcher},
            }),
        )],
    );
    if failed {
        unrecorded_event(b, name, dispatcher, ORIGIN_LINK_FAILED);
    }
}

fn unrecorded_event(b: &LocalBackend, name: &str, dispatcher: &str, reason: &str) {
    b.append_event(
        name,
        &EventPayload::OriginUnrecorded(crate::engine::types::OriginUnrecorded {
            named: named_preview(dispatcher),
            reason: reason.to_string(),
        }),
        "2026-01-01T00:00:01.000Z",
    )
    .unwrap();
}

fn names(v: &[&str]) -> std::collections::BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// How many events in `name`'s log aren't a context key's record: what an
/// origin read could take into account.
fn event_count(b: &LocalBackend, name: &str) -> usize {
    b.read_events(name)
        .unwrap()
        .1
        .iter()
        .filter(|e| !matches!(e.payload, EventPayload::ContextAdded { .. }))
        .count()
}

#[test]
fn a_link_written_after_a_recorded_failure_makes_the_anchor_dispatched() {
    let (_tmp, b) = backend();
    unlinked(&b, "anchor-f", "anchor-parent", true);
    make_session(&b, "w1");
    link(&b, "w1", LinkKind::HeldBy, "anchor-f");
    for name in ["anchor-f", "w1"] {
        assert_eq!(
            report(&b, name).origin,
            unrecorded("anchor-parent", ORIGIN_LINK_FAILED),
            "{name}"
        );
    }

    // As `koto session link` writes it.
    link(&b, "anchor-f", LinkKind::DispatchedBy, "anchor-parent");
    for name in ["anchor-f", "w1"] {
        assert_eq!(
            report(&b, name).origin,
            dispatched("anchor-parent", DispatcherKind::Anchor),
            "{name}"
        );
    }

    // The next open's repair owes it too, and writes the link alone: no
    // origin event is added.
    unlinked(&b, "anchor-g", "anchor-parent", true);
    let before = event_count(&b, "anchor-g");
    assert_eq!(
        anchor::repair_dispatcher_link(&b, "anchor-g")
            .unwrap()
            .as_deref(),
        Some("anchor-parent")
    );
    assert_eq!(event_count(&b, "anchor-g"), before);
    assert_eq!(
        report(&b, "anchor-g").origin,
        dispatched("anchor-parent", DispatcherKind::Anchor)
    );
    assert_eq!(
        anchor::repair_dispatcher_link(&b, "anchor-g").unwrap(),
        None
    );
}

#[test]
fn an_unrecorded_event_with_any_other_reason_stays_as_read() {
    let (_tmp, b) = backend();
    unlinked(&b, "anchor-f", "anchor-parent", false);
    unrecorded_event(&b, "anchor-f", "anchor-parent", "some other reason");
    link(&b, "anchor-f", LinkKind::DispatchedBy, "anchor-parent");
    assert_eq!(
        report(&b, "anchor-f").origin,
        unrecorded("anchor-parent", "some other reason")
    );
    assert!(above(&b, "anchor-f").is_empty());
    assert_eq!(
        anchor::repair_dispatcher_link(&b, "anchor-f").unwrap(),
        None
    );
}

#[test]
fn an_anchor_with_no_link_stands_below_the_dispatcher_its_log_names() {
    let (_tmp, b) = backend();
    make_anchor(
        &b,
        "anchor-r",
        &[started(
            "new",
            serde_json::json!({"origin": {"state": "none"}}),
        )],
    );
    make_anchor(
        &b,
        "anchor-p",
        &[started(
            "new",
            serde_json::json!({
                "dispatched_by": "anchor-r",
                "origin": {"state": "dispatched", "dispatcher": "anchor-r"},
            }),
        )],
    );
    link(&b, "anchor-p", LinkKind::DispatchedBy, "anchor-r");
    // Two missing links in a row: one recorded as failed, one not.
    unlinked(&b, "anchor-f", "anchor-p", true);
    unlinked(&b, "anchor-g", "anchor-f", false);
    make_session(&b, "w");
    link(&b, "w", LinkKind::HeldBy, "anchor-g");

    assert_eq!(above(&b, "anchor-f"), vec!["anchor-p".to_string()]);
    assert_eq!(above(&b, "anchor-g"), vec!["anchor-f".to_string()]);
    assert_eq!(above(&b, "w"), vec!["anchor-g".to_string()]);
    let all: Vec<String> = ["anchor-r", "anchor-p", "anchor-f", "anchor-g", "w"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        below(&b, &all, &names(&["anchor-r"])),
        names(&["anchor-p", "anchor-f", "anchor-g", "w"])
    );
    assert_eq!(
        below(&b, &all, &names(&["anchor-f"])),
        names(&["anchor-g", "w"])
    );
    // The origin still says the link is missing.
    assert_eq!(
        report(&b, "anchor-g").origin,
        unrecorded("anchor-f", REASON_LINK_NOT_FOUND)
    );
    assert_eq!(
        report(&b, "w").origin,
        unrecorded("anchor-f", REASON_LINK_NOT_FOUND)
    );
}

#[test]
fn a_dispatcher_name_longer_than_the_preview_places_the_anchor_by_its_full_name() {
    let (_tmp, b) = backend();
    let long = format!("anchor-{}", "d".repeat(80));
    unlinked(&b, "anchor-f", &long, true);
    assert_eq!(above(&b, "anchor-f"), vec![long.clone()]);
    let Origin::Unrecorded { named, .. } = report(&b, "anchor-f").origin else {
        panic!("not unrecorded");
    };
    assert!(
        named.len() < long.len() && long.starts_with(&named),
        "{named}"
    );
}

#[test]
fn a_changed_dispatcher_wins_over_the_one_whose_link_is_missing() {
    let (_tmp, b) = backend();
    unlinked(&b, "anchor-f", "anchor-p", true);
    b.append_event(
        "anchor-f",
        &EventPayload::DispatcherCorrected(crate::engine::types::DispatcherCorrected {
            old: Some("anchor-p".to_string()),
            new: "anchor-q".to_string(),
            new_prefix: None,
            cause: "adopted".to_string(),
        }),
        "2026-01-01T00:00:02.000Z",
    )
    .unwrap();
    assert_eq!(above(&b, "anchor-f"), vec!["anchor-q".to_string()]);
    assert_eq!(
        anchor::repair_dispatcher_link(&b, "anchor-f").unwrap(),
        None
    );
}

#[test]
fn anchors_naming_each_other_with_no_links_end_the_walk() {
    let (_tmp, b) = backend();
    unlinked(&b, "anchor-x", "anchor-y", true);
    unlinked(&b, "anchor-y", "anchor-x", false);
    make_session(&b, "w");
    link(&b, "w", LinkKind::HeldBy, "anchor-x");
    let all: Vec<String> = ["anchor-x", "anchor-y", "w"].map(String::from).to_vec();
    assert_eq!(
        below(&b, &all, &names(&["anchor-x"])),
        names(&["anchor-y", "w"])
    );
    assert_eq!(
        below(&b, &all, &names(&["anchor-y"])),
        names(&["anchor-x", "w"])
    );
}

#[test]
fn a_dispatcher_the_open_refused_places_the_anchor_nowhere() {
    let (_tmp, b) = backend();
    for (name, reason) in [("anchor-s", ORIGIN_SELF), ("anchor-m", ORIGIN_MALFORMED)] {
        make_anchor(
            &b,
            name,
            &[started(
                "new",
                serde_json::json!({
                    "origin": {"state": "unrecorded", "named": name, "reason": reason},
                }),
            )],
        );
        assert!(above(&b, name).is_empty(), "{name}");
    }
}

/// koto#837's bound holds with the link missing: the placement comes from
/// the same read of the anchor's log as its origin.
#[test]
fn the_downward_walk_reads_an_unlinked_anchor_once() {
    const HELD: usize = 12;
    let (_tmp, b) = backend();
    unlinked(&b, "anchor-h1", "anchor-coord", true);
    let mut sessions = vec!["anchor-h1".to_string()];
    for i in 0..HELD {
        let name = format!("w{i}");
        make_session(&b, &name);
        anchor::hold(&b, &name, "anchor-h1", "init").unwrap();
        sessions.push(name);
    }
    let store = Counted {
        inner: b,
        events: Mutex::new(BTreeMap::new()),
        listings: Mutex::new(BTreeMap::new()),
    };

    let got = below(&store, &sessions, &names(&["anchor-coord"]));

    let want: std::collections::BTreeSet<String> = sessions.iter().cloned().collect();
    assert_eq!(got, want);
    let events = store.events.lock().unwrap();
    assert_eq!(events.get("anchor-h1").copied(), Some(1), "{events:?}");
    let listings = store.listings.lock().unwrap();
    let repeated: Vec<_> = listings.iter().filter(|(_, n)| **n > 1).collect();
    assert!(repeated.is_empty(), "listed more than once: {repeated:?}");
}

// ===== Ties =====

fn unknown(peer: Option<&str>, reason: &str, since: Option<&str>) -> Tie {
    Tie {
        peer: peer.map(str::to_string),
        kind: TieKind::Unknown,
        reason: Some(reason.to_string()),
        since: since.map(str::to_string),
        replaced: None,
    }
}

const CREATED: &str = "2026-01-01T00:00:00.000Z";

/// The ties `name`'s own log and links give. The anchors here are written by
/// hand with no process and no machine, so each also says that skipped
/// anchors weren't checked.
fn recorded(b: &LocalBackend, name: &str) -> Vec<Tie> {
    let not_checked = |t: &Tie| t.reason.as_deref() == Some(REASON_SKIP_NOT_CHECKED);
    let (unchecked, ties): (Vec<Tie>, Vec<Tie>) =
        report(b, name).ties.into_iter().partition(not_checked);
    assert_eq!(
        unchecked,
        [unknown(None, REASON_SKIP_NOT_CHECKED, Some(CREATED))]
    );
    ties
}

/// A succession carries the reason koto recorded, whichever it is.
#[test]
fn a_succession_carries_the_recorded_reason() {
    for reason in ["clear", "resume", "closed", "migrated"] {
        let (_tmp, b) = backend();
        let event = started(
            "successor",
            serde_json::json!({
                "predecessor": "anchor-a",
                "reason": reason,
                "origin": {"state": "none"},
            }),
        );
        make_anchor(&b, "anchor-b", &[event]);
        link(&b, "anchor-b", LinkKind::DispatchedBy, "anchor-a");
        assert_eq!(
            recorded(&b, "anchor-b"),
            [Tie::new(
                TieKind::Succession,
                "anchor-a".to_string(),
                Some(CREATED.to_string())
            )
            .because(reason)]
        );
    }
}

/// An anchor from before koto recorded origin: naming nobody, it may have
/// lost its dispatcher; naming one, it is a dispatch only with the link.
#[test]
fn an_older_record_is_a_dispatch_only_when_it_names_one_and_the_link_is_there() {
    let (_tmp, b) = backend();
    make_anchor(&b, "anchor-a", &[started("new", serde_json::json!({}))]);
    assert_eq!(
        recorded(&b, "anchor-a"),
        [unknown(None, REASON_LEGACY, Some(CREATED))]
    );

    let named = started("new", serde_json::json!({"dispatched_by": "anchor-lead"}));
    make_anchor(&b, "anchor-b", &[named]);
    assert_eq!(
        recorded(&b, "anchor-b"),
        [unknown(
            Some("anchor-lead"),
            REASON_LINK_NOT_FOUND,
            Some(CREATED)
        )]
    );
    link(&b, "anchor-b", LinkKind::DispatchedBy, "anchor-lead");
    assert_eq!(
        recorded(&b, "anchor-b"),
        [Tie::new(
            TieKind::Dispatch,
            "anchor-lead".to_string(),
            Some(CREATED.to_string())
        )]
    );
}

/// A dispatcher the open wasn't given a valid name for, and one whose link it
/// couldn't write, both keep the reason `origin` gives, the second even when a
/// later change names it as the dispatcher before.
#[test]
fn an_unrecorded_origin_is_an_unknown_tie_with_its_reason() {
    let (_tmp, b) = backend();
    let origin = serde_json::json!({
        "origin": {"state": "unrecorded", "named": "x", "reason": ORIGIN_MALFORMED}
    });
    make_anchor(&b, "anchor-a", &[started("new", origin)]);
    assert_eq!(
        recorded(&b, "anchor-a"),
        [unknown(None, ORIGIN_MALFORMED, Some(CREATED))]
    );

    let by_lead = serde_json::json!({
        "dispatched_by": "anchor-lead",
        "origin": {"state": "dispatched", "dispatcher": "anchor-lead"},
    });
    make_anchor(&b, "anchor-b", &[started("new", by_lead)]);
    let failed = EventPayload::OriginUnrecorded(crate::engine::types::OriginUnrecorded {
        named: "anchor-lead".to_string(),
        reason: ORIGIN_LINK_FAILED.to_string(),
    });
    b.append_event("anchor-b", &failed, CREATED).unwrap();
    let lost = unknown(Some("anchor-lead"), ORIGIN_LINK_FAILED, Some(CREATED));
    assert_eq!(recorded(&b, "anchor-b"), std::slice::from_ref(&lost));
    let changed = EventPayload::DispatcherCorrected(
        serde_json::from_value(serde_json::json!({
            "old": "anchor-lead", "new": "anchor-other", "cause": "correction",
        }))
        .unwrap(),
    );
    b.append_event("anchor-b", &changed, CREATED).unwrap();
    let ties = recorded(&b, "anchor-b");
    assert_eq!(ties.len(), 2, "{ties:?}");
    assert_eq!(ties[0], lost);
    assert_eq!(ties[1].kind, TieKind::Correction);
}

/// The anchor a run was held by is gone, so what stood above it isn't known.
#[test]
fn a_run_whose_anchor_is_gone_has_an_unknown_tie() {
    let (_tmp, b) = backend();
    make_session(&b, "run");
    link(&b, "run", LinkKind::HeldBy, "anchor-gone");
    assert_eq!(
        report(&b, "run").ties,
        [unknown(None, REASON_ANCHOR_NOT_FOUND, None)]
    );
}

/// An adopted-by link beside no change event is unknown, unless its adopter
/// was the dispatcher already, when koto writes the link alone.
#[test]
fn an_adoption_link_with_no_event_is_unknown_unless_it_changed_nothing() {
    let (_tmp, b) = backend();
    let by_lead = started(
        "new",
        serde_json::json!({
            "dispatched_by": "anchor-lead",
            "origin": {"state": "dispatched", "dispatcher": "anchor-lead"},
        }),
    );
    make_anchor(&b, "anchor-a", &[by_lead]);
    link(&b, "anchor-a", LinkKind::DispatchedBy, "anchor-lead");
    link(&b, "anchor-a", LinkKind::AdoptedBy, "anchor-lead");
    let dispatch = recorded(&b, "anchor-a");
    assert_eq!(dispatch.len(), 1, "{dispatch:?}");
    assert_eq!(dispatch[0].kind, TieKind::Dispatch);

    let at = "2025-01-01T00:00:00.000Z";
    link_at(&b, "anchor-a", LinkKind::AdoptedBy, "anchor-other", at);
    assert_eq!(
        recorded(&b, "anchor-a"),
        [
            // Oldest first, by the link's own time.
            unknown(Some("anchor-other"), REASON_CHANGE_UNREADABLE, Some(at)),
            dispatch[0].clone(),
        ]
    );
}
