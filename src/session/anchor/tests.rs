//! Tests for anchors: every open branch, observe, the close walk and its
//! staging, the shared close check, and held-by links with activity.
//!
//! Single-writer checks compare SHA-256 hashes of every file of a session
//! before and after.

use super::*;
use crate::engine::types::SessionKind;
use std::collections::BTreeMap;
use std::time::Instant;

// ===== Harness =====

fn backend() -> (tempfile::TempDir, LocalBackend) {
    let tmp = tempfile::TempDir::new().unwrap();
    let b = LocalBackend::with_base_dir(tmp.path().join("sessions"));
    (tmp, b)
}

/// An ordinary session holding just a header.
fn make_session(b: &LocalBackend, name: &str) {
    let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    header.session_id = generate_session_id();
    b.create(name).unwrap();
    crate::engine::persistence::append_header(&state_path(b, name), &header).unwrap();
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

fn session_hashes(b: &LocalBackend, name: &str) -> BTreeMap<PathBuf, String> {
    hashes(&b.session_dir(name))
}

fn req(harness: &str, source: Source) -> OpenRequest {
    OpenRequest {
        harness_session: harness.to_string(),
        source,
        process: None,
        dispatched_by: None,
        dispatcher_prefix: None,
        observed_key: None,
        workspace: None,
        transcript_path: None,
        authority: None,
        wake: None,
        pointer_prefix: None,
    }
}

fn open_with(b: &LocalBackend, r: OpenRequest) -> OpenOutcome {
    open(b, &r).unwrap()
}

fn open_keyed(b: &LocalBackend, harness: &str, key: &str) -> OpenOutcome {
    open_with(
        b,
        OpenRequest {
            observed_key: Some(key.to_string()),
            ..req(harness, Source::Startup)
        },
    )
}

fn has_link(b: &LocalBackend, session: &str, kind: LinkKind, peer: &str) -> bool {
    b.ctx_exists(session, &links::link_key(kind, peer))
}

fn link_count(b: &LocalBackend, session: &str, kind: LinkKind) -> usize {
    links::read_links(b, session)
        .unwrap()
        .into_iter()
        .filter(|l| l.kind == kind)
        .count()
}

fn events_of(b: &LocalBackend, name: &str) -> Vec<Event> {
    b.read_events(name).unwrap().1
}

fn last_started(b: &LocalBackend, name: &str) -> AnchorStarted {
    started_events(b, name).pop().unwrap()
}

fn current_state(b: &LocalBackend, name: &str) -> Option<String> {
    let (_, events) = b.read_events(name).unwrap();
    events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::Transitioned { to, .. } => Some(to.clone()),
        _ => None,
    })
}

// ===== Header kind and templates =====

#[test]
fn header_kind_reads_absent_known_and_unknown_values() {
    let base = serde_json::json!({
        "schema_version": 1, "workflow": "w", "template_hash": "h",
        "created_at": "2026-01-01T00:00:00Z",
    });
    let plain: StateFileHeader = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(plain.kind, None);
    assert_eq!(plain.session_kind(), SessionKind::Ordinary);
    assert!(!serde_json::to_string(&plain).unwrap().contains("\"kind\""));

    for (value, kind) in [
        ("anchor", SessionKind::Anchor),
        ("anchor-close", SessionKind::AnchorClose),
        ("something-later", SessionKind::Ordinary),
    ] {
        let mut v = base.clone();
        v["kind"] = serde_json::json!(value);
        let h: StateFileHeader = serde_json::from_value(v).unwrap();
        assert_eq!(h.kind.as_deref(), Some(value));
        assert_eq!(h.session_kind(), kind, "{value}");
        let round: StateFileHeader =
            serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
        assert_eq!(round, h);
    }
}

#[test]
fn anchors_and_close_sessions_come_from_the_embedded_templates() {
    let (_tmp, b) = backend();
    let out = open_keyed(&b, "s1", "k1");
    assert_eq!(out.anchor, "anchor-s1");
    let header = b.read_header("anchor-s1").unwrap();
    assert_eq!(header.kind.as_deref(), Some("anchor"));
    assert_eq!(header.template_name.as_deref(), Some("koto-anchor"));
    // The compiled template lives in the session directory.
    assert!(b
        .session_dir("anchor-s1")
        .join(format!("{}.json", header.template_hash))
        .exists());
    assert_eq!(current_state(&b, "anchor-s1").as_deref(), Some("open"));

    let closed = close(&b, "k1", "s1").unwrap();
    assert_eq!(closed.recorded, vec!["anchor-s1".to_string()]);
    let ch = b.read_header("anchor-s1-closed").unwrap();
    assert_eq!(ch.kind.as_deref(), Some("anchor-close"));
    assert_eq!(
        current_state(&b, "anchor-s1-closed").as_deref(),
        Some("closed")
    );
    let compiled: crate::template::types::CompiledTemplate = serde_json::from_str(
        &std::fs::read_to_string(
            b.session_dir("anchor-s1-closed")
                .join(format!("{}.json", ch.template_hash)),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(compiled.states["closed"].terminal);
}

// ===== open =====

#[test]
fn first_open_is_new_and_a_repeat_continues_the_same_anchor() {
    let (_tmp, b) = backend();
    let first = open_with(&b, req("s1", Source::Startup));
    assert_eq!(first.anchor, "anchor-s1");
    assert_eq!(first.opened, Opened::New);
    assert!(!first.observed);

    let again = open_with(&b, req("s1", Source::Resume));
    assert_eq!(again.anchor, "anchor-s1");
    assert_eq!(again.opened, Opened::Continued);
    assert_eq!(list_anchors(&base_dir(&b)), vec!["anchor-s1".to_string()]);
    let started = started_events(&b, "anchor-s1");
    assert_eq!(started.len(), 2);
    assert_eq!(started[0].opened, "new");
    assert_eq!(started[1].opened, "continued");
    assert_eq!(started[1].source, "resume");
    assert_eq!(started[1].harness_session, "s1");
}

#[test]
fn an_idle_anchor_reads_open_again_once_the_new_start_event_lands() {
    let (_tmp, b) = backend();
    open_with(&b, req("s1", Source::Startup));
    age_log(&b, "anchor-s1");
    let path = state_path(&b, "anchor-s1");
    let before = SystemTime::now() - Duration::from_secs(1);

    let out = open_with(&b, req("s1", Source::Resume));
    assert_eq!(out.opened, Opened::Continued);
    assert_eq!(out.anchor, "anchor-s1");
    let last = last_event_time(&path, SystemTime::now()).unwrap();
    assert!(last >= before, "the new start event is the anchor's last");
}

/// Make `name` look long idle: every event's timestamp far in the past.
fn age_log(b: &LocalBackend, name: &str) {
    let path = state_path(b, name);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for line in lines.iter_mut().skip(1) {
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        v["timestamp"] = serde_json::json!("2020-01-01T00:00:00.000Z");
        *line = v.to_string();
    }
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

#[test]
fn a_removed_anchor_reopens_under_the_same_name() {
    let (_tmp, b) = backend();
    open_with(&b, req("s1", Source::Startup));
    b.cleanup("anchor-s1").unwrap();
    let out = open_with(&b, req("s1", Source::Compact));
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s1", Opened::Reopened)
    );

    b.cleanup("anchor-s1").unwrap();
    let out = open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/home/u/.claude/projects/p/s1.jsonl".to_string()),
            ..req("s1", Source::Resume)
        },
    );
    assert_eq!(out.opened, Opened::Reopened);
}

#[test]
fn an_observed_closed_anchor_gets_linked_successors() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    assert_eq!(close(&b, "k1", "s1").unwrap().recorded.len(), 1);
    let closed_before = session_hashes(&b, "anchor-s1");

    let out = open_keyed(&b, "s1", "k2");
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s1-s2", Opened::Successor)
    );
    assert!(has_link(
        &b,
        "anchor-s1-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
    let s = last_started(&b, "anchor-s1-s2");
    assert_eq!(s.predecessor.as_deref(), Some("anchor-s1"));
    assert_eq!(s.reason.as_deref(), Some(REASON_CLOSED));
    // The closed anchor is never written again.
    assert_eq!(session_hashes(&b, "anchor-s1"), closed_before);
    assert_eq!(current_of_family(&b, "anchor-s1"), "anchor-s1-s2");

    // A repeat continues the current successor.
    let again = open_with(&b, req("s1", Source::Resume));
    assert_eq!(
        (again.anchor.as_str(), again.opened),
        ("anchor-s1-s2", Opened::Continued)
    );

    // Closing the successor (its own key) opens -s3, linked to -s2.
    let walk = close_targets(&b, "k2", "s1");
    assert!(
        walk.is_empty(),
        "the root's key is k1, so k2 closes nothing"
    );
    write_close_for(&b, "anchor-s1-s2", "k2");
    let third = open_with(&b, req("s1", Source::Resume));
    assert_eq!(third.anchor, "anchor-s1-s3");
    assert!(has_link(
        &b,
        "anchor-s1-s3",
        LinkKind::DispatchedBy,
        "anchor-s1-s2"
    ));
    assert_eq!(current_of_family(&b, "anchor-s1"), "anchor-s1-s3");
}

/// Write a valid close session for `anchor` the way `close` does, for an
/// anchor the close walk wouldn't reach by harness id.
fn write_close_for(b: &LocalBackend, anchor: &str, key: &str) {
    assert!(close_one(b, &base_dir(b), anchor, key, &|_| Ok(())).unwrap());
    assert!(close_check(b, anchor).is_closed());
}

#[test]
fn a_successor_is_current_only_while_its_link_names_the_one_before() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    open_with(&b, req("s1", Source::Resume));
    // An -s3 with no link to -s2 doesn't extend the family.
    create_kind_session(
        &b,
        "anchor-s1-s3",
        ANCHOR_TEMPLATE,
        SessionKind::ANCHOR,
        None,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(current_of_family(&b, "anchor-s1"), "anchor-s1-s2");
}

#[test]
fn a_migrated_anchor_met_at_a_start_gets_a_linked_successor() {
    let (_tmp, b) = backend();
    open_with(&b, req("s1", Source::Startup));
    b.append_event(
        "anchor-s1",
        &EventPayload::SessionImported {
            from_workspace: "/elsewhere".to_string(),
            from_session: "anchor-s1".to_string(),
            from_session_id: "old".to_string(),
            machine_id: "m".to_string(),
            machine_name: None,
        },
        &now_iso8601(),
    )
    .unwrap();
    let out = open_with(&b, req("s1", Source::Resume));
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s1-s2", Opened::Successor)
    );
    assert!(has_link(
        &b,
        "anchor-s1-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
    assert_eq!(
        last_started(&b, "anchor-s1-s2").reason.as_deref(),
        Some(REASON_MIGRATED)
    );
}

#[test]
fn open_refuses_bad_ids_and_names_held_by_other_sessions() {
    let (tmp, b) = backend();
    make_session(&b, "anchor-taken");
    let before = hashes(tmp.path());
    for bad in ["", "a b", "x-closed", "x-s2", &"a".repeat(129), "a/b"] {
        let err = open(&b, &req(bad, Source::Startup)).unwrap_err();
        assert!(
            err.downcast_ref::<AnchorRefusal>().is_some(),
            "{bad:?}: {err}"
        );
    }
    let err = open(&b, &req("taken", Source::Startup)).unwrap_err();
    assert!(err.downcast_ref::<AnchorRefusal>().is_some(), "{err}");
    assert!(err.to_string().contains("isn't an anchor"), "{err}");
    // A malformed dispatcher is no longer refused: the anchor is created and
    // records it as unrecorded (see the origin tests below).
    let r = OpenRequest {
        observed_key: Some("bad key".to_string()),
        ..req("s9", Source::Startup)
    };
    let err = open(&b, &r).unwrap_err();
    assert!(err.downcast_ref::<AnchorRefusal>().is_some(), "{err}");
    assert_eq!(hashes(tmp.path()), before);
}

#[test]
fn the_dispatched_by_link_is_written_only_when_an_anchor_is_created() {
    let (_tmp, b) = backend();
    make_session(&b, "parent");
    let parent_before = session_hashes(&b, "parent");
    let created = open_with(
        &b,
        OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    assert_eq!(created.opened, Opened::New);
    assert!(has_link(
        &b,
        "anchor-s1",
        LinkKind::DispatchedBy,
        "anchor-parent"
    ));

    let out = open_with(
        &b,
        OpenRequest {
            dispatched_by: Some("parent".to_string()),
            ..req("s1", Source::Resume)
        },
    );
    assert_eq!(out.opened, Opened::Continued);
    assert!(!has_link(&b, "anchor-s1", LinkKind::DispatchedBy, "parent"));
    assert_eq!(
        last_started(&b, "anchor-s1").dispatched_by.as_deref(),
        Some("parent")
    );
    assert_eq!(session_hashes(&b, "parent"), parent_before);
}

#[test]
fn the_observed_marker_is_written_from_the_key_only_when_the_anchor_has_none() {
    let (_tmp, b) = backend();
    let out = open_with(&b, req("s1", Source::Startup));
    assert!(!out.observed);
    let out = open_keyed(&b, "s1", "k1");
    assert!(out.observed);
    assert_eq!(read_marker(&b, "anchor-s1").unwrap().key, "k1");
    open_keyed(&b, "s1", "k2");
    assert_eq!(read_marker(&b, "anchor-s1").unwrap().key, "k1");
}

#[test]
fn open_records_digests_never_the_token_or_the_path() {
    let (_tmp, b) = backend();
    open_with(
        &b,
        OpenRequest {
            process: Some("host-a:4242:1700000000".to_string()),
            transcript_path: Some("/secret/path/t.jsonl".to_string()),
            workspace: Some(PathBuf::from("/work")),
            ..req("s1", Source::Startup)
        },
    );
    let text = std::fs::read_to_string(state_path(&b, "anchor-s1")).unwrap();
    assert!(!text.contains("host-a"));
    // Match the pid with the start time it travels with: a bare "4242" also
    // turns up in timestamps, session ids and hashes the log legitimately
    // carries.
    assert!(!text.contains("4242:1700000000"));
    assert!(!text.contains("/secret/path"));
    let s = last_started(&b, "anchor-s1");
    assert_eq!(
        s.process.as_deref(),
        Some(digest("host-a:4242:1700000000").as_str())
    );
    assert_eq!(
        s.transcript.as_deref(),
        Some(digest("/secret/path/t.jsonl").as_str())
    );
    assert_eq!(s.workspace.as_deref(), Some("/work"));
    assert_eq!(s.process.unwrap().len(), DIGEST_HEX_LEN);
}

// ===== resume under a new id =====

#[test]
fn a_resume_under_a_new_id_links_through_the_transcript_digest() {
    let (_tmp, b) = backend();
    let transcript = "/p/transcripts/old-conv.jsonl";
    open_with(
        &b,
        OpenRequest {
            transcript_path: Some(transcript.to_string()),
            observed_key: Some("k1".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    let pred_before = session_hashes(&b, "anchor-s1");
    let out = open_with(
        &b,
        OpenRequest {
            transcript_path: Some(transcript.to_string()),
            ..req("s2", Source::Resume)
        },
    );
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s2", Opened::Successor)
    );
    assert!(has_link(
        &b,
        "anchor-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
    let s = last_started(&b, "anchor-s2");
    assert_eq!(s.predecessor.as_deref(), Some("anchor-s1"));
    assert_eq!(s.reason.as_deref(), Some(REASON_RESUME));
    // The predecessor's marker is never copied, and it is untouched.
    assert!(read_marker(&b, "anchor-s2").is_none());
    assert!(!out.observed);
    assert_eq!(session_hashes(&b, "anchor-s1"), pred_before);
}

#[test]
fn a_resume_under_a_new_id_links_through_the_transcript_stem() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let out = open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/p/s1.jsonl".to_string()),
            observed_key: Some("k9".to_string()),
            ..req("s2", Source::Resume)
        },
    );
    assert_eq!(out.opened, Opened::Successor);
    assert_eq!(
        last_started(&b, "anchor-s2").predecessor.as_deref(),
        Some("anchor-s1")
    );
    // Its marker is its own, from its own environment.
    assert_eq!(read_marker(&b, "anchor-s2").unwrap().key, "k9");
}

#[test]
fn a_resume_with_no_hint_match_opens_a_fresh_anchor() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let out = open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/p/unrelated.jsonl".to_string()),
            ..req("s2", Source::Resume)
        },
    );
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s2", Opened::New)
    );
    assert_eq!(link_count(&b, "anchor-s2", LinkKind::DispatchedBy), 0);
    assert!(last_started(&b, "anchor-s2").predecessor.is_none());
    assert!(read_marker(&b, "anchor-s2").is_none());
}

#[test]
fn the_hint_join_never_replaces_the_name_match() {
    let (_tmp, b) = backend();
    let transcript = "/p/conv.jsonl";
    open_with(
        &b,
        OpenRequest {
            transcript_path: Some(transcript.to_string()),
            ..req("s1", Source::Startup)
        },
    );
    open_with(&b, req("s2", Source::Startup));
    let out = open_with(
        &b,
        OpenRequest {
            transcript_path: Some(transcript.to_string()),
            ..req("s2", Source::Resume)
        },
    );
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s2", Opened::Continued)
    );
    assert!(!has_link(
        &b,
        "anchor-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
}

// ===== /clear =====

fn token(start: u64) -> String {
    format!("host:1234:{start}")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn a_clear_links_to_the_anchor_its_process_ran_before_and_copies_its_marker() {
    let (_tmp, b) = backend();
    let tok = token(now_secs() - 60);
    open_with(
        &b,
        OpenRequest {
            process: Some(tok.clone()),
            observed_key: Some("k1".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    let pred_before = session_hashes(&b, "anchor-s1");
    let out = open_with(
        &b,
        OpenRequest {
            process: Some(tok),
            ..req("s2", Source::Clear)
        },
    );
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s2", Opened::Successor)
    );
    assert_eq!(out.previous.as_deref(), Some("anchor-s1"));
    assert!(out.inherit_until.is_some());
    assert!(out.observed);
    assert!(has_link(
        &b,
        "anchor-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
    assert_eq!(read_marker(&b, "anchor-s2").unwrap().key, "k1");
    let s = last_started(&b, "anchor-s2");
    assert_eq!(s.predecessor.as_deref(), Some("anchor-s1"));
    assert_eq!(s.reason.as_deref(), Some(REASON_CLEAR));
    assert_eq!(session_hashes(&b, "anchor-s1"), pred_before);
}

#[test]
fn a_clear_with_no_match_opens_an_unlinked_anchor() {
    let (_tmp, b) = backend();
    let out = open_with(
        &b,
        OpenRequest {
            process: Some(token(now_secs() - 60)),
            ..req("s2", Source::Clear)
        },
    );
    assert_eq!(out.opened, Opened::New);
    assert!(out.previous.is_none() && out.inherit_until.is_none());
    assert_eq!(link_count(&b, "anchor-s2", LinkKind::DispatchedBy), 0);
}

#[test]
fn a_clear_under_a_foreign_token_writes_no_link() {
    let (_tmp, b) = backend();
    let start = now_secs() - 60;
    open_with(
        &b,
        OpenRequest {
            process: Some(format!("host:1111:{start}")),
            observed_key: Some("k1".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    let out = open_with(
        &b,
        OpenRequest {
            process: Some(format!("host:2222:{start}")),
            ..req("s2", Source::Clear)
        },
    );
    assert_eq!(out.opened, Opened::New);
    assert!(out.previous.is_none());
    assert!(!has_link(
        &b,
        "anchor-s2",
        LinkKind::DispatchedBy,
        "anchor-s1"
    ));
    assert!(read_marker(&b, "anchor-s2").is_none());
}

#[test]
fn the_clear_scan_skips_anchors_not_changed_since_the_process_started() {
    let (_tmp, b) = backend();
    let tok = token(now_secs() + 3600);
    open_with(
        &b,
        OpenRequest {
            process: Some(tok.clone()),
            ..req("s1", Source::Startup)
        },
    );
    assert_eq!(find_clear_predecessor(&base_dir(&b), &tok), None);
    assert_eq!(find_clear_predecessor(&base_dir(&b), "no-start-time"), None);
}

#[test]
fn the_clear_scan_stays_under_250ms_on_2000_sessions_and_400_anchors() {
    let (_tmp, b) = backend();
    let base = base_dir(&b);
    std::fs::create_dir_all(&base).unwrap();
    let start = now_secs() - 600;
    let header = |name: &str, kind: Option<&str>| {
        let mut h = serde_json::json!({
            "schema_version": 1, "workflow": name, "template_hash": "h",
            "created_at": "2026-01-01T00:00:00Z", "session_id": name,
        });
        if let Some(k) = kind {
            h["kind"] = serde_json::json!(k);
        }
        h.to_string()
    };
    let write = |name: &str, body: String| {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(state_file_name(name)), body).unwrap();
    };
    for i in 0..2000 {
        let name = format!("wf-{i}");
        write(&name, header(&name, None) + "\n");
    }
    for i in 0..400 {
        let name = format!("anchor-a{i}");
        let started = serde_json::json!({
            "seq": 3, "timestamp": "2026-01-01T00:00:00.000Z", "type": "anchor_started",
            "payload": {"source": "startup", "harness_session": format!("a{i}"),
                        "opened": "new", "process": digest(&format!("other:{i}:{start}"))}
        });
        write(
            &name,
            format!("{}\n{}\n", header(&name, Some("anchor")), started),
        );
    }
    // The worst case: no anchor matches, so every recent one is read.
    let t = Instant::now();
    let found = find_clear_predecessor(&base, &token(start));
    let took = t.elapsed();
    assert_eq!(found, None);
    assert!(took < Duration::from_millis(250), "scan took {took:?}");
}

// ===== observe =====

#[test]
fn observe_key_writes_only_into_the_named_anchor_and_is_idempotent() {
    let (tmp, b) = backend();
    open_with(&b, req("s1", Source::Startup));
    open_with(&b, req("s2", Source::Startup));
    make_session(&b, "wf");
    let other = |name: &str| session_hashes(&b, name);
    let (s2, wf) = (other("anchor-s2"), other("wf"));

    let out = observe(&b, "anchor-s1", &Observe::Key("k1".to_string())).unwrap();
    assert_eq!(
        out,
        ObserveOutcome {
            observed: true,
            written: true
        }
    );
    assert_eq!(read_marker(&b, "anchor-s1").unwrap().key, "k1");
    let after = session_hashes(&b, "anchor-s1");
    let again = observe(&b, "anchor-s1", &Observe::Key("k1".to_string())).unwrap();
    assert_eq!(
        again,
        ObserveOutcome {
            observed: true,
            written: false
        }
    );
    assert_eq!(session_hashes(&b, "anchor-s1"), after);
    assert_eq!((other("anchor-s2"), other("wf")), (s2, wf));

    let before = hashes(tmp.path());
    for (anchor, key) in [
        ("anchor-s2", ""),
        ("anchor-s2", "bad key"),
        ("anchor-s2", &"k".repeat(129)),
        ("wf", "k1"),
        ("nope", "k1"),
    ] {
        let err = observe(&b, anchor, &Observe::Key(key.to_string())).unwrap_err();
        assert!(
            err.downcast_ref::<AnchorRefusal>().is_some(),
            "{anchor} {key:?}"
        );
    }
    assert_eq!(hashes(tmp.path()), before);
}

#[test]
fn observe_inherit_copies_the_marker_of_the_recorded_predecessor() {
    let (_tmp, b) = backend();
    let tok = token(now_secs() - 60);
    open_with(
        &b,
        OpenRequest {
            process: Some(tok.clone()),
            ..req("s1", Source::Startup)
        },
    );
    let out = open_with(
        &b,
        OpenRequest {
            process: Some(tok),
            ..req("s2", Source::Clear)
        },
    );
    assert!(!out.observed);
    assert_eq!(out.previous.as_deref(), Some("anchor-s1"));
    // The predecessor has no marker yet: nothing to copy.
    let none = observe(&b, "anchor-s2", &Observe::Inherit).unwrap();
    assert!(!none.observed);
    observe(&b, "anchor-s1", &Observe::Key("k1".to_string())).unwrap();
    let pred = session_hashes(&b, "anchor-s1");
    let got = observe(&b, "anchor-s2", &Observe::Inherit).unwrap();
    assert!(got.observed && got.written);
    assert_eq!(read_marker(&b, "anchor-s2").unwrap().key, "k1");
    assert_eq!(session_hashes(&b, "anchor-s1"), pred);
    // An anchor with no predecessor inherits nothing.
    open_with(&b, req("s3", Source::Startup));
    assert!(
        !observe(&b, "anchor-s3", &Observe::Inherit)
            .unwrap()
            .observed
    );
}

// ===== close =====

#[test]
fn close_records_the_anchor_in_a_close_session_and_leaves_the_anchor_untouched() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let before = session_hashes(&b, "anchor-s1");
    let out = close(&b, "k1", "s1").unwrap();
    assert_eq!(out.recorded, vec!["anchor-s1".to_string()]);
    assert_eq!(session_hashes(&b, "anchor-s1"), before);
    assert!(close_check(&b, "anchor-s1").is_closed());

    let record: CloseRecord =
        serde_json::from_slice(&b.get("anchor-s1-closed", CLOSE_RECORD_KEY).unwrap()).unwrap();
    assert_eq!(record.anchor, "anchor-s1");
    assert_eq!(
        record.anchor_session_id,
        b.read_header("anchor-s1").unwrap().session_id
    );
    assert_eq!(
        (record.kind.as_str(), record.key.as_str()),
        ("observed", "k1")
    );
    assert!(has_link(
        &b,
        "anchor-s1-closed",
        LinkKind::Closes,
        "anchor-s1"
    ));

    // Run again: nothing changes.
    let closed = session_hashes(&b, "anchor-s1-closed");
    let again = close(&b, "k1", "s1").unwrap();
    assert!(again.recorded.is_empty());
    assert_eq!(session_hashes(&b, "anchor-s1-closed"), closed);
    assert_eq!(session_hashes(&b, "anchor-s1"), before);
}

#[test]
fn close_with_no_matching_anchor_or_a_different_marker_records_nothing() {
    let (tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let before = hashes(tmp.path());
    assert!(close(&b, "k2", "s1").unwrap().recorded.is_empty());
    assert!(close(&b, "k1", "nobody").unwrap().recorded.is_empty());
    assert_eq!(hashes(tmp.path()), before);
    assert_eq!(close_check(&b, "anchor-s1"), CloseCheck::Open);
}

#[test]
fn close_refuses_malformed_keys_and_harness_ids() {
    let (_tmp, b) = backend();
    for (key, harness) in [("", "s1"), ("a b", "s1"), ("k", ""), ("k", "../x")] {
        let err = close(&b, key, harness).unwrap_err();
        assert!(
            err.downcast_ref::<AnchorRefusal>().is_some(),
            "{key:?} {harness:?}"
        );
    }
}

#[test]
fn a_child_anchor_with_the_same_key_stays_open() {
    let (_tmp, b) = backend();
    open_keyed(&b, "parent", "k1");
    open_with(
        &b,
        OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            observed_key: Some("k1".to_string()),
            ..req("child", Source::Startup)
        },
    );
    let child = session_hashes(&b, "anchor-child");
    assert_eq!(
        close(&b, "k1", "parent").unwrap().recorded,
        vec!["anchor-parent"]
    );
    assert_eq!(close(&b, "k1", "parent").unwrap().recorded.len(), 0);
    assert_eq!(close_check(&b, "anchor-child"), CloseCheck::Open);
    assert!(!state_path(&b, "anchor-child-closed").exists());
    assert_eq!(session_hashes(&b, "anchor-child"), child);
}

#[test]
fn a_clear_successor_closes_with_its_predecessor() {
    let (_tmp, b) = backend();
    let tok = token(now_secs() - 60);
    open_with(
        &b,
        OpenRequest {
            process: Some(tok.clone()),
            observed_key: Some("k1".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    open_with(
        &b,
        OpenRequest {
            process: Some(tok),
            ..req("s2", Source::Clear)
        },
    );
    let out = close(&b, "k1", "s1").unwrap();
    assert_eq!(out.recorded, vec!["anchor-s1", "anchor-s2"]);
    assert!(close_check(&b, "anchor-s2").is_closed());
}

#[test]
fn a_successor_opened_because_its_predecessor_read_closed_stays_open_on_a_repeat() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    // The same key reaches the successor through its environment.
    let out = open_keyed(&b, "s1", "k1");
    assert_eq!(out.anchor, "anchor-s1-s2");
    assert_eq!(close(&b, "k1", "s1").unwrap().recorded.len(), 0);
    assert_eq!(close_check(&b, "anchor-s1-s2"), CloseCheck::Open);
}

#[test]
fn a_resume_successor_closes_with_its_predecessor_only_on_its_own_matching_key() {
    let (_tmp, b) = backend();
    // A successor whose own environment carried the same key.
    open_keyed(&b, "s1", "k1");
    open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/p/s1.jsonl".to_string()),
            observed_key: Some("k1".to_string()),
            ..req("s2", Source::Resume)
        },
    );
    // Two successors opened from false hints: a different key, and none.
    open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/p/s1.jsonl".to_string()),
            observed_key: Some("k-other".to_string()),
            ..req("s3", Source::Resume)
        },
    );
    open_with(
        &b,
        OpenRequest {
            transcript_path: Some("/p/s1.jsonl".to_string()),
            ..req("s4", Source::Resume)
        },
    );
    let (s3, s4) = (
        session_hashes(&b, "anchor-s3"),
        session_hashes(&b, "anchor-s4"),
    );
    let out = close(&b, "k1", "s1").unwrap();
    assert_eq!(out.recorded, vec!["anchor-s1", "anchor-s2"]);
    assert_eq!(close_check(&b, "anchor-s3"), CloseCheck::Open);
    assert_eq!(close_check(&b, "anchor-s4"), CloseCheck::Open);
    assert_eq!(
        (
            session_hashes(&b, "anchor-s3"),
            session_hashes(&b, "anchor-s4")
        ),
        (s3, s4)
    );
}

#[test]
fn a_hand_cleaned_and_reopened_anchor_gets_a_fresh_close_session() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    let old_id = b.read_header("anchor-s1").unwrap().session_id;
    b.cleanup("anchor-s1").unwrap();

    let out = open_keyed(&b, "s1", "k1");
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s1", Opened::Reopened)
    );
    let new_id = b.read_header("anchor-s1").unwrap().session_id;
    assert_ne!(old_id, new_id);
    // The stale record names the old id, so the reopened anchor reads open.
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));
    assert!(!close_check(&b, "anchor-s1").is_closed());

    let out = close(&b, "k1", "s1").unwrap();
    assert_eq!(out.recorded, vec!["anchor-s1"]);
    assert!(close_check(&b, "anchor-s1").is_closed());
    let record: CloseRecord =
        serde_json::from_slice(&b.get("anchor-s1-closed", CLOSE_RECORD_KEY).unwrap()).unwrap();
    assert_eq!(record.anchor_session_id, new_id);
    // The stale one went with the staging entry.
    let leftovers: Vec<_> = std::fs::read_dir(base_dir(&b))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX))
        .collect();
    assert!(leftovers.is_empty());
}

// ===== staging =====

fn staging_entries(b: &LocalBackend) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(base_dir(b))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

#[test]
fn a_staged_entry_removed_before_the_rename_fails_the_run_and_a_later_close_succeeds() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let anchor = session_hashes(&b, "anchor-s1");
    let err = close_with_hook(&b, "k1", "s1", &|staged| {
        std::fs::remove_dir_all(staged)?;
        Ok(())
    })
    .unwrap_err();
    assert!(err.to_string().contains("missing"), "{err:#}");
    assert!(!close_check(&b, "anchor-s1").is_closed());
    assert!(!b.exists("anchor-s1-closed"));
    assert_eq!(session_hashes(&b, "anchor-s1"), anchor);

    assert_eq!(close(&b, "k1", "s1").unwrap().recorded, vec!["anchor-s1"]);
    assert!(close_check(&b, "anchor-s1").is_closed());
}

#[test]
fn an_interrupted_write_leaves_the_anchor_open_and_the_next_close_succeeds() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let err = close_with_hook(&b, "k1", "s1", &|_| anyhow::bail!("interrupted")).unwrap_err();
    assert!(err.to_string().contains("interrupted"));
    assert_eq!(close_check(&b, "anchor-s1"), CloseCheck::Open);
    // The partial entry is left for a later sweep, and nothing lists it.
    assert_eq!(staging_entries(&b).len(), 1);
    let listed: Vec<String> = b.list().unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(listed, vec!["anchor-s1".to_string()]);

    assert_eq!(close(&b, "k1", "s1").unwrap().recorded, vec!["anchor-s1"]);
    assert!(close_check(&b, "anchor-s1").is_closed());
    // The fresh leftover is not swept yet.
    assert_eq!(staging_entries(&b).len(), 1);
}

#[test]
fn the_sweep_removes_old_entries_and_clamps_future_dated_ones() {
    let (_tmp, b) = backend();
    let base = base_dir(&b);
    std::fs::create_dir_all(&base).unwrap();
    let now = SystemTime::now();
    let old = base.join(format!("{STAGING_PREFIX}old"));
    let fresh = base.join(format!("{STAGING_PREFIX}fresh"));
    let future = base.join(format!("{STAGING_PREFIX}future"));
    for d in [&old, &fresh, &future] {
        std::fs::create_dir_all(d.join("inner")).unwrap();
    }
    let set = |p: &Path, t: SystemTime| std::fs::File::open(p).unwrap().set_modified(t).unwrap();
    set(&old, now - Duration::from_secs(11 * 60));
    set(&future, now + Duration::from_secs(365 * 86_400));

    sweep_staging(&base, now);
    assert!(!old.exists(), "an entry past the age is swept");
    assert!(fresh.exists(), "a fresh entry may be a close in progress");
    assert!(future.exists(), "a future-dated entry is clamped first");
    let clamped = std::fs::metadata(&future).unwrap().modified().unwrap();
    assert!(clamped <= now + Duration::from_secs(1));

    // Once the age has passed since the clamp, it goes.
    sweep_staging(&base, now + Duration::from_secs(11 * 60));
    assert!(!future.exists());
    assert!(!fresh.exists());
}

#[test]
fn a_sweep_leaves_another_closes_fresh_entry_and_that_close_completes() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    open_keyed(&b, "s2", "k2");
    // While s1's close holds a fresh staged entry, s2's close sweeps.
    let out = close_with_hook(&b, "k1", "s1", &|_| {
        let other = close(&b, "k2", "s2").unwrap();
        assert_eq!(other.recorded, vec!["anchor-s2"]);
        Ok(())
    })
    .unwrap();
    assert_eq!(out.recorded, vec!["anchor-s1"]);
    assert!(close_check(&b, "anchor-s1").is_closed());
    assert!(close_check(&b, "anchor-s2").is_closed());
    assert!(staging_entries(&b).is_empty());
}

#[test]
fn two_closes_at_once_both_succeed_and_leave_one_valid_close_session() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let b = std::sync::Arc::new(b);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let b = b.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                close_with_hook(&*b, "k1", "s1", &|_| {
                    barrier.wait();
                    Ok(())
                })
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let recorded: usize = results
        .iter()
        .map(|r| r.as_ref().expect("both closes succeed").recorded.len())
        .sum();
    assert!(recorded >= 1);
    assert!(close_check(&*b, "anchor-s1").is_closed());
    let closes: Vec<_> = b
        .list()
        .unwrap()
        .into_iter()
        .filter(|s| s.id.ends_with(CLOSED_SUFFIX))
        .collect();
    assert_eq!(closes.len(), 1);
    assert!(staging_entries(&b).is_empty());
}

#[test]
fn staging_entries_are_never_listed_as_sessions() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    let _ = close_with_hook(&b, "k1", "s1", &|_| anyhow::bail!("stop"));
    assert_eq!(staging_entries(&b).len(), 1);
    // The staged session is complete, but under the reserved prefix.
    let ids: Vec<String> = b.list().unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(ids, vec!["anchor-s1".to_string()]);
    assert_eq!(b.count_unreadable(), 0);
}

// ===== the shared close check =====

/// Rewrite the first line of `name`'s state file through `f`.
fn edit_header(b: &LocalBackend, name: &str, f: impl Fn(&mut serde_json::Value)) {
    let path = state_path(b, name);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut h: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    f(&mut h);
    lines[0] = h.to_string();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

fn closed_fixture() -> (tempfile::TempDir, LocalBackend) {
    let (tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    assert!(close_check(&b, "anchor-s1").is_closed());
    (tmp, b)
}

#[test]
fn the_close_check_taints_on_each_failing_condition() {
    // Wrong kind.
    let (_t, b) = closed_fixture();
    edit_header(&b, "anchor-s1-closed", |h| {
        h["kind"] = serde_json::json!("anchor")
    });
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // No kind at all.
    let (_t, b) = closed_fixture();
    edit_header(&b, "anchor-s1-closed", |h| {
        h.as_object_mut().unwrap().remove("kind");
    });
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // The header names another session.
    let (_t, b) = closed_fixture();
    edit_header(&b, "anchor-s1-closed", |h| {
        h["workflow"] = serde_json::json!("other")
    });
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // The anchor id differs.
    let (_t, b) = closed_fixture();
    edit_header(&b, "anchor-s1", |h| {
        h["session_id"] = serde_json::json!("another-id")
    });
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // The key differs from the anchor's marker.
    let (_t, b) = closed_fixture();
    let marker = serde_json::json!({"v": 1, "key": "k-other", "at": now_iso8601()});
    b.add_with_writer(
        "anchor-s1",
        OBSERVED_KEY,
        marker.to_string().as_bytes(),
        WRITER_KOTO,
    )
    .unwrap();
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // The manifest doesn't list the record.
    let (_t, b) = closed_fixture();
    let manifest = b
        .session_dir("anchor-s1-closed")
        .join("ctx")
        .join("manifest.json");
    let mut m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    m["keys"].as_object_mut().unwrap().remove(CLOSE_RECORD_KEY);
    std::fs::write(&manifest, m.to_string()).unwrap();
    assert!(b.ctx_dir_has_file("anchor-s1-closed", CLOSE_RECORD_KEY));
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));

    // The record names another anchor.
    let (_t, b) = closed_fixture();
    let mut record: CloseRecord =
        serde_json::from_slice(&b.get("anchor-s1-closed", CLOSE_RECORD_KEY).unwrap()).unwrap();
    record.anchor = "anchor-x".to_string();
    b.add_with_writer(
        "anchor-s1-closed",
        CLOSE_RECORD_KEY,
        &serde_json::to_vec(&record).unwrap(),
        WRITER_KOTO,
    )
    .unwrap();
    assert!(matches!(
        close_check(&b, "anchor-s1"),
        CloseCheck::Tainted(_)
    ));
}

trait CtxFile {
    fn ctx_dir_has_file(&self, session: &str, key: &str) -> bool;
}

impl CtxFile for LocalBackend {
    fn ctx_dir_has_file(&self, session: &str, key: &str) -> bool {
        self.session_dir(session).join("ctx").join(key).exists()
    }
}

// ===== held-by and activity =====

#[test]
fn hold_writes_one_held_by_link_and_a_second_anchor_adds_a_second() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    open_with(&b, req("a2", Source::Startup));
    make_session(&b, "wf");
    make_session(&b, "bystander");
    let (a2, by) = (
        session_hashes(&b, "anchor-a2"),
        session_hashes(&b, "bystander"),
    );

    let first = hold(&b, "wf", "anchor-a1", "next").unwrap();
    assert_eq!(first.linked, vec!["anchor-a1"]);
    assert!(has_link(&b, "wf", LinkKind::HeldBy, "anchor-a1"));
    assert_eq!(session_hashes(&b, "anchor-a2"), a2);
    assert_eq!(session_hashes(&b, "bystander"), by);

    let wf = session_hashes(&b, "wf");
    let again = hold(&b, "wf", "anchor-a1", "next").unwrap();
    assert!(again.linked.is_empty());
    assert_eq!(session_hashes(&b, "wf"), wf);

    let second = hold(&b, "wf", "anchor-a2", "next").unwrap();
    assert_eq!(second.linked, vec!["anchor-a2"]);
    assert_eq!(link_count(&b, "wf", LinkKind::HeldBy), 2);
    assert_eq!(session_hashes(&b, "bystander"), by);
}

#[test]
fn hold_writes_nothing_for_a_name_that_isnt_an_anchor() {
    let (tmp, b) = backend();
    make_session(&b, "wf");
    make_session(&b, "plain");
    open_with(&b, req("a1", Source::Startup));
    let before = hashes(tmp.path());
    for name in ["plain", "missing", "wf"] {
        assert_eq!(
            hold(&b, "wf", name, "init").unwrap(),
            HoldOutcome::default()
        );
    }
    // An anchor never holds a held-by link, to itself or another anchor.
    assert_eq!(
        hold(&b, "anchor-a1", "anchor-a1", "next").unwrap(),
        HoldOutcome::default()
    );
    open_with(&b, req("a2", Source::Startup));
    let before_a2 = hashes(tmp.path());
    assert_eq!(
        hold(&b, "anchor-a2", "anchor-a1", "next").unwrap(),
        HoldOutcome::default()
    );
    assert_eq!(hashes(tmp.path()), before_a2);
    assert_ne!(before, before_a2);
}

#[test]
fn a_closed_anchor_with_a_successor_also_holds_through_the_successor() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    open_with(&b, req("s1", Source::Resume));
    make_session(&b, "wf");
    // The successor last started long ago, so the throttle lets one through.
    age_log(&b, "anchor-s1-s2");
    let closed = session_hashes(&b, "anchor-s1");
    let out = hold(&b, "wf", "anchor-s1", "next").unwrap();
    assert_eq!(out.linked, vec!["anchor-s1", "anchor-s1-s2"]);
    assert_eq!(out.activity.as_deref(), Some("anchor-s1-s2"));
    assert!(has_link(&b, "wf", LinkKind::HeldBy, "anchor-s1-s2"));
    assert_eq!(session_hashes(&b, "anchor-s1"), closed);
}

// ===== Holds pointers =====

fn holds_dir(b: &LocalBackend, anchor: &str) -> PathBuf {
    b.session_dir(anchor).join("ctx").join(HOLDS_AREA)
}

fn pointer_path(b: &LocalBackend, anchor: &str, workflow: &str) -> PathBuf {
    holds_dir(b, anchor).join(workflow)
}

/// The checks and writes `ensure_holds_pointer` made on this thread while
/// `f` ran.
fn holds_io<T>(f: impl FnOnce() -> T) -> (T, (usize, usize)) {
    let before = HOLDS_IO.with(|c| c.get());
    let out = f();
    let after = HOLDS_IO.with(|c| c.get());
    (out, (after.0 - before.0, after.1 - before.1))
}

fn holds_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn the_first_hold_publishes_one_pointer_and_still_records_activity() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    age_log(&b, "anchor-a1");
    let events_before = events_of(&b, "anchor-a1").len();

    let (out, io) = holds_io(|| hold(&b, "wf", "anchor-a1", "init").unwrap());
    assert_eq!(out.pointer.as_deref(), Some("anchor-a1"));
    assert_eq!(out.activity.as_deref(), Some("anchor-a1"));
    assert_eq!(io, (1, 1));
    // The pointer appends nothing to the anchor's log: the one new event is
    // the activity.
    let events = events_of(&b, "anchor-a1");
    assert_eq!(events.len(), events_before + 1);
    assert!(matches!(
        events.last().unwrap().payload,
        EventPayload::AnchorActivity(_)
    ));

    let bytes = std::fs::read(pointer_path(&b, "anchor-a1", "wf")).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 3, "{body}");
    assert_eq!(body["v"], 1);
    assert_eq!(
        body["holder_session_id"],
        b.read_header("wf").unwrap().session_id.as_str()
    );
    let at = body["at"].as_str().unwrap();
    assert!(at.ends_with('Z') && at.len() == "2026-01-01T00:00:00.000Z".len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(pointer_path(&b, "anchor-a1", "wf"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(holds_entries(&holds_dir(&b, "anchor-a1")), vec!["wf"]);
}

#[test]
fn a_tick_that_finds_the_pointer_costs_one_check_and_no_write() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    hold(&b, "wf", "anchor-a1", "init").unwrap();
    let pointer = std::fs::read(pointer_path(&b, "anchor-a1", "wf")).unwrap();

    let (out, io) = holds_io(|| hold(&b, "wf", "anchor-a1", "next").unwrap());
    assert!(out.pointer.is_none() && out.linked.is_empty());
    assert_eq!(io, (1, 0));
    // The first pointer and its `at` stay.
    assert_eq!(
        std::fs::read(pointer_path(&b, "anchor-a1", "wf")).unwrap(),
        pointer
    );
}

#[test]
fn a_deleted_pointer_comes_back_on_the_next_tick() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    hold(&b, "wf", "anchor-a1", "init").unwrap();
    std::fs::remove_file(pointer_path(&b, "anchor-a1", "wf")).unwrap();

    let (out, io) = holds_io(|| hold(&b, "wf", "anchor-a1", "next").unwrap());
    assert!(out.linked.is_empty());
    assert_eq!(out.pointer.as_deref(), Some("anchor-a1"));
    assert_eq!(io, (1, 1));
    assert!(pointer_path(&b, "anchor-a1", "wf").is_file());
}

#[test]
fn a_closed_anchor_with_a_successor_gets_no_pointer_and_the_successor_does() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    open_with(&b, req("s1", Source::Resume));
    make_session(&b, "wf");
    let (out, io) = holds_io(|| hold(&b, "wf", "anchor-s1", "next").unwrap());
    assert_eq!(out.pointer.as_deref(), Some("anchor-s1-s2"));
    assert_eq!(io, (1, 1));
    assert!(pointer_path(&b, "anchor-s1-s2", "wf").is_file());
    assert!(!holds_dir(&b, "anchor-s1").exists());
}

#[test]
fn a_closed_anchor_with_no_successor_gains_only_its_pointer_and_activity() {
    let (_tmp, b) = backend();
    open_keyed(&b, "s1", "k1");
    close(&b, "k1", "s1").unwrap();
    make_session(&b, "wf");
    assert!(close_check(&b, "anchor-s1").is_closed());
    assert_eq!(current_of_family(&b, "anchor-s1"), "anchor-s1");
    // The anchor last started long ago, so the throttle lets one through.
    age_log(&b, "anchor-s1");
    let dir = b.session_dir("anchor-s1");
    let state = state_path(&b, "anchor-s1")
        .strip_prefix(&dir)
        .unwrap()
        .to_path_buf();
    let pointer = pointer_path(&b, "anchor-s1", "wf")
        .strip_prefix(&dir)
        .unwrap()
        .to_path_buf();
    let log_before = std::fs::read_to_string(state_path(&b, "anchor-s1")).unwrap();
    let events_before = events_of(&b, "anchor-s1").len();
    let mut before = session_hashes(&b, "anchor-s1");
    assert!(before.remove(&state).is_some());

    let out = hold(&b, "wf", "anchor-s1", "next").unwrap();
    assert_eq!(out.linked, vec!["anchor-s1"]);
    assert_eq!(out.pointer.as_deref(), Some("anchor-s1"));
    assert_eq!(out.activity.as_deref(), Some("anchor-s1"));

    // The pointer is there, naming wf.
    let body: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(&pointer)).unwrap()).unwrap();
    assert_eq!(
        body["holder_session_id"],
        b.read_header("wf").unwrap().session_id.as_str()
    );
    // The log only gained the one activity event, after what it held.
    let log_after = std::fs::read_to_string(state_path(&b, "anchor-s1")).unwrap();
    assert!(log_after.starts_with(&log_before));
    let events = events_of(&b, "anchor-s1");
    assert_eq!(events.len(), events_before + 1);
    assert!(matches!(
        events.last().unwrap().payload,
        EventPayload::AnchorActivity(_)
    ));
    // Every other file under the anchor is as it was.
    let mut after = session_hashes(&b, "anchor-s1");
    assert!(after.remove(&state).is_some());
    assert!(after.remove(&pointer).is_some());
    assert_eq!(after, before);
    assert!(close_check(&b, "anchor-s1").is_closed());

    // A second tick finds the pointer, and the throttle holds the activity:
    // nothing under the anchor changes.
    let settled = session_hashes(&b, "anchor-s1");
    let again = hold(&b, "wf", "anchor-s1", "next").unwrap();
    assert_eq!(again, HoldOutcome::default());
    assert_eq!(session_hashes(&b, "anchor-s1"), settled);
}

#[cfg(unix)]
#[test]
fn a_symlinked_holds_area_is_never_written_through() {
    let (tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let koto = b.session_dir("anchor-a1").join("ctx").join("koto");
    std::fs::create_dir_all(&koto).unwrap();
    std::os::unix::fs::symlink(&elsewhere, koto.join("holds")).unwrap();

    let out = hold(&b, "wf", "anchor-a1", "init").unwrap();
    assert_eq!(out.linked, vec!["anchor-a1"]);
    assert!(out.pointer.is_none());
    assert!(holds_entries(&elsewhere).is_empty());
    assert!(std::fs::symlink_metadata(koto.join("holds"))
        .unwrap()
        .file_type()
        .is_symlink());
}

#[cfg(unix)]
#[test]
fn a_symlinked_anchor_ctx_is_refused_too() {
    let (tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let ctx = b.session_dir("anchor-a1").join("ctx");
    let _ = std::fs::remove_dir_all(&ctx);
    std::os::unix::fs::symlink(&elsewhere, &ctx).unwrap();

    let sid = b.read_header("wf").unwrap().session_id;
    assert!(ensure_holds_pointer(&b, "anchor-a1", "wf", &sid).is_err());
    assert!(holds_entries(&elsewhere).is_empty());
}

#[test]
fn a_removed_anchor_directory_is_not_recreated() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    let sid = b.read_header("wf").unwrap().session_id;
    std::fs::remove_dir_all(b.session_dir("anchor-a1")).unwrap();
    assert!(ensure_holds_pointer(&b, "anchor-a1", "wf", &sid).is_err());
    assert!(!b.session_dir("anchor-a1").exists());
}

#[test]
fn a_pointer_needs_a_session_id_and_valid_names() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    let sid = generate_session_id();
    assert!(ensure_holds_pointer(&b, "anchor-a1", "wf", "").is_err());
    assert!(ensure_holds_pointer(&b, "anchor-a1", "../wf", &sid).is_err());
    assert!(ensure_holds_pointer(&b, "../anchor-a1", "wf", &sid).is_err());
    assert!(!holds_dir(&b, "anchor-a1").exists());
}

#[cfg(unix)]
#[test]
fn publishing_over_an_existing_pointer_keeps_the_first_and_leaves_no_temp() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    let base = b.session_dir("anchor-a1").parent().unwrap().to_path_buf();
    let first = publish_holds_pointer(&base, "anchor-a1", "wf", b"first", || Ok(())).unwrap();
    assert_eq!(first, PointerWrite::Written);
    let second = publish_holds_pointer(&base, "anchor-a1", "wf", b"second", || Ok(())).unwrap();
    assert_eq!(second, PointerWrite::Lost);
    assert_eq!(
        std::fs::read(pointer_path(&b, "anchor-a1", "wf")).unwrap(),
        b"first"
    );
    assert_eq!(holds_entries(&holds_dir(&b, "anchor-a1")), vec!["wf"]);
}

#[cfg(unix)]
#[test]
fn a_failed_step_before_the_publish_writes_no_pointer() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    let base = b.session_dir("anchor-a1").parent().unwrap().to_path_buf();
    let out = publish_holds_pointer(&base, "anchor-a1", "wf", b"x", || {
        Err(anyhow::anyhow!("the bucket said no"))
    });
    assert!(out.is_err());
    assert!(holds_entries(&holds_dir(&b, "anchor-a1")).is_empty());
}

#[cfg(unix)]
#[test]
fn racing_first_writes_leave_exactly_one_pointer() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    make_session(&b, "wf");
    let sid = b.read_header("wf").unwrap().session_id;
    let b = std::sync::Arc::new(b);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (b, barrier, sid) = (b.clone(), barrier.clone(), sid.clone());
            std::thread::spawn(move || {
                barrier.wait();
                ensure_holds_pointer(&*b, "anchor-a1", "wf", &sid).unwrap()
            })
        })
        .collect();
    let results: Vec<PointerWrite> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == PointerWrite::Written)
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(holds_entries(&holds_dir(&b, "anchor-a1")), vec!["wf"]);
}

#[test]
fn only_new_anchors_and_successors_carry_the_holds_mark() {
    let (_tmp, b) = backend();
    let mark = |b: &LocalBackend, name: &str| b.read_header(name).unwrap().holds_recorded;

    open_keyed(&b, "s1", "k1");
    assert_eq!(mark(&b, "anchor-s1"), Some(true));
    let header_line = |b: &LocalBackend, name: &str| {
        std::fs::read_to_string(state_path(b, name))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string()
    };
    let first = header_line(&b, "anchor-s1");
    assert!(first.contains("\"holds_recorded\":true"), "{first}");

    // A continued anchor's header is never rewritten.
    open_with(&b, req("c1", Source::Startup));
    let continued_first = header_line(&b, "anchor-c1");
    assert_eq!(
        open_with(&b, req("c1", Source::Resume)).opened,
        Opened::Continued
    );
    assert_eq!(header_line(&b, "anchor-c1"), continued_first);

    // A successor carries it; the close session doesn't.
    close(&b, "k1", "s1").unwrap();
    assert_eq!(mark(&b, "anchor-s1-closed"), None);
    let succ = open_keyed(&b, "s1", "k2");
    assert_eq!(succ.opened, Opened::Successor);
    assert_eq!(mark(&b, &succ.anchor), Some(true));

    // A reopened anchor doesn't.
    open_with(&b, req("r1", Source::Startup));
    b.cleanup("anchor-r1").unwrap();
    let reopened = open_with(&b, req("r1", Source::Compact));
    assert_eq!(reopened.opened, Opened::Reopened);
    assert_eq!(mark(&b, "anchor-r1"), None);
    assert!(!header_line(&b, "anchor-r1").contains("holds_recorded"));
}

#[test]
fn opening_an_anchor_leaves_no_holds_area() {
    let (_tmp, b) = backend();
    let new = open_keyed(&b, "s1", "k1");
    open_with(&b, req("c1", Source::Startup));
    let cont = open_with(&b, req("c1", Source::Resume));
    close(&b, "k1", "s1").unwrap();
    let succ = open_keyed(&b, "s1", "k2");
    open_with(&b, req("r1", Source::Startup));
    b.cleanup("anchor-r1").unwrap();
    let reopened = open_with(&b, req("r1", Source::Compact));
    assert_eq!(
        [new.opened, cont.opened, succ.opened, reopened.opened],
        [
            Opened::New,
            Opened::Continued,
            Opened::Successor,
            Opened::Reopened
        ]
    );
    for anchor in [
        "anchor-s1",
        "anchor-c1",
        "anchor-s1-s2",
        "anchor-r1",
        "anchor-s1-closed",
    ] {
        assert!(!holds_dir(&b, anchor).exists(), "{anchor} has a holds area");
    }
}

#[test]
fn activity_is_throttled_to_a_tenth_of_the_idle_period_from_the_last_event() {
    let (_tmp, b) = backend();
    open_with(&b, req("a1", Source::Startup));
    let idle = Duration::from_secs(10);
    let t0 = SystemTime::now() + Duration::from_secs(5);
    let count = |b: &LocalBackend| {
        events_of(b, "anchor-a1")
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::AnchorActivity(_)))
            .count()
    };
    // Every 200 ms for 3 s: at most one event per second.
    let mut written = Vec::new();
    for i in 0..15u64 {
        let now = t0 + Duration::from_millis(200 * i);
        if record_activity(&b, "anchor-a1", "wf", "next", idle, now).unwrap() {
            written.push(now);
        }
    }
    assert_eq!(count(&b), written.len());
    assert!(written.len() <= 3 && !written.is_empty(), "{written:?}");
    for pair in written.windows(2) {
        assert!(pair[1].duration_since(pair[0]).unwrap() >= Duration::from_secs(1));
    }
    let last = events_of(&b, "anchor-a1").pop().unwrap();
    assert!(matches!(
        &last.payload,
        EventPayload::AnchorActivity(AnchorActivity { session, command })
            if session == "wf" && command == "next"
    ));
}

#[test]
fn the_idle_period_falls_back_to_the_default_on_a_malformed_value() {
    assert_eq!(
        crate::session::duration::parse_age("10s"),
        Some(Duration::from_secs(10))
    );
    // `idle_period` reads the process environment, which other tests
    // share; the parse it relies on is checked here instead.
    assert_eq!(crate::session::duration::parse_age("soon"), None);
    assert_eq!(
        crate::session::duration::parse_age("0s"),
        Some(Duration::ZERO)
    );
}

#[test]
fn names_and_suffixes() {
    assert_eq!(family_base("anchor-x-s2"), "anchor-x");
    assert_eq!(family_base("anchor-x-s10"), "anchor-x");
    assert_eq!(family_base("anchor-x"), "anchor-x");
    assert_eq!(family_base("anchor-x-s1"), "anchor-x-s1");
    assert_eq!(family_base("anchor-x-s02"), "anchor-x-s02");
    assert_eq!(close_name("anchor-x-s2"), "anchor-x-s2-closed");
    assert!(valid_token("abc-DEF_123"));
    assert!(!valid_token("a.b"));
}

// ===== Release authority =====

#[test]
fn authority_names_are_trimmed_lowercased_deduped_and_bounded() {
    let s = |v: &[&str]| v.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(parse_authority(""), (s(&[]), s(&[])));
    assert_eq!(parse_authority(" , ,"), (s(&[]), s(&[])));
    assert_eq!(
        parse_authority(" Release-Pin ,bogus,release-pin, BOGUS"),
        (s(&["release-pin"]), s(&["bogus"]))
    );
    let long = "x".repeat(MAX_AUTHORITY_NAME + 10);
    let (_, unknown) = parse_authority(&long);
    assert_eq!(unknown, vec!["x".repeat(MAX_AUTHORITY_NAME)]);
    let many: Vec<String> = (0..MAX_AUTHORITY_NAMES + 4)
        .map(|i| format!("n{i}"))
        .collect();
    let (names, unknown) = parse_authority(&format!("{},release-pin", many.join(",")));
    assert!(names.is_empty(), "release-pin past the cap is dropped");
    assert_eq!(unknown.len(), MAX_AUTHORITY_NAMES);
}

#[test]
fn an_open_records_the_authority_it_was_handed_and_only_with_the_flag() {
    let (_t, b) = backend();
    let with = |authority: Option<&str>| OpenRequest {
        authority: authority.map(str::to_string),
        ..req("a1", Source::Startup)
    };
    let anchor = open(&b, &with(None)).unwrap().anchor;
    let dir = b.session_dir(&anchor);
    assert_eq!(read_authority(&dir), AuthorityRead::Missing);
    open(&b, &with(Some(""))).unwrap();
    assert_eq!(read_authority(&dir), AuthorityRead::Missing);
    open(&b, &with(Some("release-pin,bogus"))).unwrap();
    let AuthorityRead::Record(r) = read_authority(&dir) else {
        panic!("no record");
    };
    assert_eq!(r.names, vec!["release-pin".to_string()]);
    assert_eq!(r.unknown, vec!["bogus".to_string()]);
    assert_eq!(r.source, "startup");
    // No flag: the record stays.
    open(&b, &with(None)).unwrap();
    assert!(matches!(read_authority(&dir), AuthorityRead::Record(r) if !r.is_empty()));
    // The flag with nothing handed clears it. The record is a bare file the
    // manifest doesn't list.
    open(&b, &with(Some(""))).unwrap();
    assert!(matches!(read_authority(&dir), AuthorityRead::Record(r) if r.is_empty()));
    assert!(b.meta(&anchor, AUTHORITY_KEY).is_none());
}

// ===== Wake program =====

fn wake(program: &str, on: &str) -> WakeWatcher {
    WakeWatcher::parse(Some(program), Some(on)).unwrap()
}

/// The program and path recorded on `name`, as their files hold them.
fn recorded_wake(b: &LocalBackend, name: &str) -> (Option<String>, Option<String>) {
    let read = |key| std::fs::read_to_string(b.session_dir(name).join("ctx").join(key)).ok();
    (read(WAKE_WATCHER_KEY), read(WAKE_WATCHER_ON_KEY))
}

#[test]
fn a_wake_program_is_taken_whole_or_not_at_all() {
    let name = "x".repeat(MAX_PROGRAM_NAME);
    let path = format!("/{}", "x".repeat(MAX_WATCHER_ON_PATH - 1));
    assert_eq!(
        WakeWatcher::parse(Some(&name), Some(&path)),
        Some(WakeWatcher {
            program: Some(name.clone()),
            on: Some(path.clone()),
        })
    );
    // Nothing handed, or a path with no program, is none at all.
    for (program, on) in [
        (None, None),
        (Some(""), Some("")),
        (None, Some("/on")),
        (Some(""), Some("/on")),
    ] {
        assert_eq!(
            WakeWatcher::parse(program, on),
            Some(WakeWatcher::default()),
            "{program:?} {on:?}"
        );
    }
    let (long_name, long_path) = (format!("{name}x"), format!("{path}x"));
    for (program, on) in [
        ("a b", "/on"),
        ("a/b", "/on"),
        ("caf\u{e9}", "/on"),
        ("a\n", "/on"),
        (long_name.as_str(), "/on"),
        ("waker", "on"),
        ("waker", "~/on"),
        ("waker", "/a\nb"),
        ("waker", "/a\u{85}b"),
        ("waker", long_path.as_str()),
        ("", "relative"),
    ] {
        assert_eq!(
            WakeWatcher::parse(Some(program), Some(on)),
            None,
            "{program:?} {on:?}"
        );
    }
}

#[test]
fn an_open_records_the_wake_program_it_was_handed_or_clears_it() {
    let (_t, b) = backend();
    let with = |wake: Option<WakeWatcher>, source| OpenRequest {
        wake,
        ..req("a1", source)
    };
    let some = |s: &str| Some(s.to_string());
    open(&b, &with(Some(wake("waker", "/on")), Source::Startup)).unwrap();
    assert_eq!(recorded_wake(&b, "anchor-a1"), (some("waker"), some("/on")));
    // An open handed none leaves it, and the manifest never lists it.
    open(&b, &with(None, Source::Compact)).unwrap();
    assert_eq!(recorded_wake(&b, "anchor-a1"), (some("waker"), some("/on")));
    assert!(b.meta("anchor-a1", WAKE_WATCHER_KEY).is_none());
    assert!(b.meta("anchor-a1", WAKE_WATCHER_ON_KEY).is_none());
    // Another program replaces both, the path it has none of included.
    let other = WakeWatcher::parse(Some("other"), None).unwrap();
    open(&b, &with(Some(other), Source::Resume)).unwrap();
    assert_eq!(recorded_wake(&b, "anchor-a1"), (some("other"), None));
    open(&b, &with(Some(WakeWatcher::default()), Source::Resume)).unwrap();
    assert_eq!(recorded_wake(&b, "anchor-a1"), (None, None));
}

/// A resume whose anchor closed opens a successor; a reader finds the
/// program from the session's id, so it's the root that holds it.
#[test]
fn a_successors_open_records_the_wake_program_on_the_root() {
    let (_t, b) = backend();
    open_keyed(&b, "a1", "k1");
    close(&b, "k1", "a1").unwrap();
    let out = open_with(
        &b,
        OpenRequest {
            wake: Some(wake("waker", "/on")),
            ..req("a1", Source::Resume)
        },
    );
    assert_eq!(out.anchor, "anchor-a1-s2");
    assert_eq!(
        recorded_wake(&b, "anchor-a1"),
        (Some("waker".to_string()), Some("/on".to_string()))
    );
    assert_eq!(recorded_wake(&b, "anchor-a1-s2"), (None, None));
    assert_eq!(
        read_wake_watcher(&b.session_dir("anchor-a1")).map(|w| w.program),
        Some("waker".to_string())
    );
}

#[test]
fn a_recorded_wake_program_is_off_unless_its_file_is_there_with_something_in_it() {
    let (t, b) = backend();
    let on = t.path().join("on");
    let open_wake = |w: WakeWatcher| {
        open_with(
            &b,
            OpenRequest {
                wake: Some(w),
                ..req("a1", Source::Startup)
            },
        )
    };
    open_wake(wake("waker", on.to_str().unwrap()));
    let dir = b.session_dir("anchor-a1");
    let off = || read_wake_watcher(&dir).unwrap().is_off();
    assert!(off(), "no file");
    std::fs::write(&on, "").unwrap();
    assert!(off(), "an empty file");
    std::fs::write(&on, "x").unwrap();
    assert!(!off(), "a file with something in it");
    let real = t.path().join("real");
    std::fs::rename(&on, &real).unwrap();
    std::os::unix::fs::symlink(&real, &on).unwrap();
    assert!(off(), "a symlink to one");
    std::fs::remove_file(&on).unwrap();
    std::fs::create_dir(&on).unwrap();
    assert!(off(), "a directory");
    // A recorded path that can't be read back can't say the program is on.
    std::fs::write(dir.join("ctx").join(WAKE_WATCHER_ON_KEY), "relative").unwrap();
    assert!(off(), "a path koto wouldn't record");
    // With no path recorded, nothing says it's off.
    open_wake(WakeWatcher::parse(Some("waker"), None).unwrap());
    assert!(!off(), "no path");
    // A name koto wouldn't record, or one behind a symlink, is no program.
    let name = dir.join("ctx").join(WAKE_WATCHER_KEY);
    std::fs::write(&name, "a b").unwrap();
    assert_eq!(read_wake_watcher(&dir), None);
    std::fs::remove_file(&name).unwrap();
    std::fs::write(&real, "waker").unwrap();
    std::os::unix::fs::symlink(&real, &name).unwrap();
    assert_eq!(read_wake_watcher(&dir), None);
}

// ===== Origin =====

fn open_dispatched(b: &LocalBackend, harness: &str, value: &str) -> OpenOutcome {
    open_with(
        b,
        OpenRequest {
            dispatched_by: Some(value.to_string()),
            ..req(harness, Source::Startup)
        },
    )
}

fn first_started(b: &LocalBackend, name: &str) -> AnchorStarted {
    started_events(b, name).remove(0)
}

fn unrecorded(named: &str, reason: &str) -> AnchorOrigin {
    AnchorOrigin::Unrecorded {
        named: named.to_string(),
        reason: reason.to_string(),
    }
}

#[test]
fn a_new_anchor_records_each_origin_state_and_never_refuses_the_dispatcher() {
    let (_tmp, b) = backend();

    let out = open_dispatched(&b, "d1", "anchor-parent");
    let dispatched = AnchorOrigin::Dispatched {
        dispatcher: "anchor-parent".to_string(),
    };
    assert_eq!(out.origin.as_ref(), Some(&dispatched));
    let started = first_started(&b, "anchor-d1");
    assert_eq!(started.origin.as_ref(), Some(&dispatched));
    assert_eq!(started.dispatched_by.as_deref(), Some("anchor-parent"));
    assert!(has_link(
        &b,
        "anchor-d1",
        LinkKind::DispatchedBy,
        "anchor-parent"
    ));

    for (harness, value) in [("n1", None), ("n2", Some(""))] {
        let out = open_with(
            &b,
            OpenRequest {
                dispatched_by: value.map(str::to_string),
                ..req(harness, Source::Startup)
            },
        );
        assert_eq!(out.origin, Some(AnchorOrigin::NoDispatcher), "{value:?}");
        let started = first_started(&b, &out.anchor);
        assert_eq!(started.origin, Some(AnchorOrigin::NoDispatcher));
        assert_eq!(started.dispatched_by, None);
        assert_eq!(link_count(&b, &out.anchor, LinkKind::DispatchedBy), 0);
    }

    let long_plain = "x".repeat(MAX_DISPATCHER_BYTES + 1);
    for (harness, value, named) in [
        ("m1", "_x".to_string(), "_x".to_string()),
        ("m2", long_plain.clone(), "x".repeat(64)),
        ("m3", "a b".to_string(), named_preview("a b")),
        ("m4", "a/b".to_string(), named_preview("a/b")),
    ] {
        let out = open_dispatched(&b, harness, &value);
        let want = unrecorded(&named, ORIGIN_MALFORMED);
        assert_eq!(out.opened, Opened::New, "{value:?}");
        assert_eq!(out.origin.as_ref(), Some(&want), "{value:?}");
        let started = first_started(&b, &out.anchor);
        assert_eq!(started.origin.as_ref(), Some(&want), "{value:?}");
        assert_eq!(started.dispatched_by, None, "{value:?}");
        assert_eq!(link_count(&b, &out.anchor, LinkKind::DispatchedBy), 0);
    }

    let out = open_dispatched(&b, "self1", "anchor-self1");
    let want = unrecorded("anchor-self1", ORIGIN_SELF);
    assert_eq!(out.origin.as_ref(), Some(&want));
    let started = first_started(&b, "anchor-self1");
    assert_eq!(started.origin.as_ref(), Some(&want));
    assert_eq!(started.dispatched_by, None);
    assert_eq!(link_count(&b, "anchor-self1", LinkKind::DispatchedBy), 0);
}

#[test]
fn a_long_valid_name_is_dispatched_and_one_over_the_byte_bound_is_not() {
    let (_tmp, b) = backend();
    // The link key's own length rule caps a peer below the 256-byte bound,
    // so the bound only ever adds to what validation already refuses; a
    // long name the link rule accepts is still dispatched.
    let longest = format!("a{}", "b".repeat(199));
    assert!(links::validate_peer(LinkKind::DispatchedBy, &longest).is_ok());
    let out = open_dispatched(&b, "l1", &longest);
    assert_eq!(
        out.origin,
        Some(AnchorOrigin::Dispatched {
            dispatcher: longest.clone()
        })
    );
    let over = "a".repeat(MAX_DISPATCHER_BYTES + 1);
    let out = open_dispatched(&b, "l2", &over);
    assert_eq!(
        out.origin.as_ref().map(AnchorOrigin::state),
        Some("unrecorded")
    );
}

#[test]
fn the_named_preview_is_bounded_and_hashes_values_outside_the_plain_name_set() {
    assert_eq!(named_preview("anchor-x.y_z"), "anchor-x.y_z");
    assert_eq!(named_preview(&"q".repeat(300)), "q".repeat(64));
    for hostile in [
        "a\nanchor=anchor-forged",
        "a\u{1b}[31mred",
        "it's $(rm -rf x)",
        "caf\u{e9}",
    ] {
        let named = named_preview(hostile);
        assert!(named.starts_with("sha256:"), "{hostile:?}: {named}");
        assert!(
            named.ends_with(&format!("({} bytes)", hostile.len())),
            "{named}"
        );
        assert!(!named.chars().any(char::is_control), "{named:?}");
        assert!(!named.contains("anchor="), "{named}");
        assert!(!named.contains("rm -rf"), "{named}");
    }
}

#[test]
fn origin_is_written_on_every_creating_event_and_never_on_a_continue() {
    let (_tmp, b) = backend();
    let dispatched = AnchorOrigin::Dispatched {
        dispatcher: "anchor-parent".to_string(),
    };

    // New, then continued.
    open_with(
        &b,
        OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            observed_key: Some("k1".to_string()),
            ..req("s1", Source::Startup)
        },
    );
    let out = open_dispatched(&b, "s1", "anchor-other");
    assert_eq!(out.opened, Opened::Continued);
    assert_eq!(out.origin, None);
    let events = started_events(&b, "anchor-s1");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].origin.as_ref(), Some(&dispatched));
    assert_eq!(events[1].origin, None);
    // The continue still records the valid value it inherited, as before.
    assert_eq!(events[1].dispatched_by.as_deref(), Some("anchor-other"));
    // A malformed value on a continue is not put in the legacy field.
    open_dispatched(&b, "s1", "bad value");
    assert_eq!(last_started(&b, "anchor-s1").dispatched_by, None);
    assert_eq!(last_started(&b, "anchor-s1").origin, None);

    // A successor opened because its predecessor read closed.
    close(&b, "k1", "s1").unwrap();
    let out = open_dispatched(&b, "s1", "anchor-parent");
    assert_eq!(
        (out.anchor.as_str(), out.opened),
        ("anchor-s1-s2", Opened::Successor)
    );
    assert_eq!(out.origin.as_ref(), Some(&dispatched));
    assert_eq!(
        first_started(&b, "anchor-s1-s2").origin.as_ref(),
        Some(&dispatched)
    );
    // Naming the family's first anchor from its successor is naming itself.
    let (_tmp2, b2) = backend();
    open_keyed(&b2, "f1", "k1");
    close(&b2, "k1", "f1").unwrap();
    let out = open_dispatched(&b2, "f1", "anchor-f1");
    assert_eq!(out.anchor, "anchor-f1-s2");
    assert_eq!(out.origin, Some(unrecorded("anchor-f1", ORIGIN_SELF)));

    // A successor after a `/clear`.
    let tok = token(now_secs() - 60);
    open_with(
        &b,
        OpenRequest {
            process: Some(tok.clone()),
            ..req("c1", Source::Startup)
        },
    );
    let out = open_with(
        &b,
        OpenRequest {
            process: Some(tok),
            ..req("c2", Source::Clear)
        },
    );
    assert_eq!(out.opened, Opened::Successor);
    assert_eq!(out.origin, Some(AnchorOrigin::NoDispatcher));
    assert_eq!(
        first_started(&b, "anchor-c2").origin,
        Some(AnchorOrigin::NoDispatcher)
    );

    // A reopened anchor: removed, then started again by a compaction.
    open_with(&b, req("r1", Source::Startup));
    b.cleanup("anchor-r1").unwrap();
    let out = open_with(
        &b,
        OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            ..req("r1", Source::Compact)
        },
    );
    assert_eq!(out.opened, Opened::Reopened);
    assert_eq!(out.origin.as_ref(), Some(&dispatched));
    assert_eq!(
        first_started(&b, "anchor-r1").origin.as_ref(),
        Some(&dispatched)
    );
}

#[test]
fn a_log_written_before_origin_existed_still_loads_and_replays() {
    let (_tmp, b) = backend();
    let name = "anchor-old1";
    b.create(name).unwrap();
    let text = format!(
        "{}\n{}\n{}\n",
        r#"{"schema_version":1,"workflow":"anchor-old1","template_hash":"h","created_at":"2026-01-01T00:00:00Z","kind":"anchor"}"#,
        r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"anchor_started","payload":{"source":"startup","harness_session":"old1","opened":"new","dispatched_by":"anchor-parent"}}"#,
        r#"{"seq":2,"timestamp":"2026-01-01T00:00:01Z","type":"anchor_started","payload":{"source":"resume","harness_session":"old1","opened":"continued"}}"#,
    );
    std::fs::write(state_path(&b, name), text).unwrap();
    let (_, events) = b.read_events(name).unwrap();
    assert_eq!(events.len(), 2);
    let started = started_events(&b, name);
    assert_eq!(started.len(), 2);
    assert_eq!(started[0].origin, None);
    assert_eq!(started[0].dispatched_by.as_deref(), Some("anchor-parent"));
    assert!(!events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::OriginUnrecorded(_))));
}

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
fn a_failed_link_write_is_recorded_once_and_its_error_text_reaches_no_event() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = LinkFails {
        inner: LocalBackend::with_base_dir(tmp.path().join("sessions")),
    };
    // The double's error really does carry the marker through the link
    // writer, so its absence below is the open's doing.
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

    let out = open(
        &store,
        &OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            ..req("w1", Source::Startup)
        },
    )
    .unwrap();
    assert_eq!(out.anchor, "anchor-w1");
    assert_eq!(out.opened, Opened::New);
    assert_eq!(
        out.origin,
        Some(unrecorded("anchor-parent", ORIGIN_LINK_FAILED))
    );
    assert!(!store.ctx_exists(
        "anchor-w1",
        &links::link_key(LinkKind::DispatchedBy, "anchor-parent")
    ));

    let (_, events) = store.read_events("anchor-w1").unwrap();
    let recorded: Vec<&OriginUnrecorded> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::OriginUnrecorded(o) => Some(o),
            _ => None,
        })
        .collect();
    assert_eq!(
        recorded,
        vec![&OriginUnrecorded {
            named: "anchor-parent".to_string(),
            reason: ORIGIN_LINK_FAILED.to_string(),
        }]
    );
    // The creating event still says who was named.
    let started = started_events(&store, "anchor-w1");
    assert_eq!(
        started[0].origin,
        Some(AnchorOrigin::Dispatched {
            dispatcher: "anchor-parent".to_string()
        })
    );
    let log = std::fs::read_to_string(state_path(&store, "anchor-w1")).unwrap();
    assert!(!log.contains("MARKER"), "{log}");
    // Match the status as the store's error phrases it: a bare "403" also
    // turns up in timestamps, session ids and hashes the log legitimately
    // carries, such as a created_at of "03:41:40.403Z".
    assert!(!log.contains("failed: 403"), "{log}");

    // A continue writes no second one.
    open(
        &store,
        &OpenRequest {
            dispatched_by: Some("anchor-parent".to_string()),
            ..req("w1", Source::Resume)
        },
    )
    .unwrap();
    let (_, events) = store.read_events("anchor-w1").unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::OriginUnrecorded(_)))
            .count(),
        1
    );
}
