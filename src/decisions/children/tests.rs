//! Tests for decision copies: the bundle, the envelope, the keys, the one
//! put, the write order around the spool, the owner chain and the first
//! copy time. Every test runs in its own temporary koto root.

use super::*;
use crate::decisions::body::SessionRef;
use crate::decisions::chain::ChainSnapshot;
use crate::decisions::decider::{Authority, Decider as BodyDecider, Source, Sourced};
use crate::decisions::store;
use crate::engine::types::{AnchorStarted, DispatcherCorrected, EventPayload, StateFileHeader};
use crate::session::fleet::POINTER_VERSION;
use serde_json::json;

// ===== Harness =====

pub(crate) struct Tree {
    pub(crate) _tmp: tempfile::TempDir,
    pub(crate) backend: Backend,
}

impl Tree {
    pub(crate) fn new() -> Tree {
        let tmp = tempfile::TempDir::new().unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().join("sessions"));
        Tree {
            _tmp: tmp,
            backend: Backend::Local(local),
        }
    }

    pub(crate) fn local(&self) -> &LocalBackend {
        local_of(&self.backend)
    }

    /// An anchor named `name`, dispatched by `parent` when given.
    pub(crate) fn anchor(&self, name: &str, parent: Option<&str>) -> String {
        let mut header: StateFileHeader = serde_json::from_value(json!({
            "schema_version": 1,
            "workflow": name,
            "template_hash": "abc",
            "created_at": "2026-01-01T00:00:00Z",
            "kind": "anchor",
        }))
        .unwrap();
        header.session_id = crate::engine::types::generate_session_id();
        let local = self.local();
        local.create(name).unwrap();
        crate::engine::persistence::append_header(&local.state_path(name), &header).unwrap();
        local
            .append_event(
                name,
                &EventPayload::AnchorStarted(AnchorStarted {
                    source: "startup".to_string(),
                    harness_session: "h".to_string(),
                    opened: "created".to_string(),
                    process: None,
                    workspace: None,
                    transcript: None,
                    predecessor: None,
                    reason: None,
                    dispatched_by: parent.map(str::to_string),
                    dispatcher_prefix: None,
                    origin: None,
                }),
                "2026-12-01T00:00:00.000Z",
            )
            .unwrap();
        header.session_id
    }

    pub(crate) fn reparent(&self, name: &str, old: &str, new: &str) {
        self.local()
            .append_event(
                name,
                &EventPayload::DispatcherCorrected(DispatcherCorrected {
                    old: Some(old.to_string()),
                    new: new.to_string(),
                    new_prefix: None,
                    cause: "correction".to_string(),
                }),
                "2026-12-01T00:00:01.000Z",
            )
            .unwrap();
    }

    pub(crate) fn prefix(&self) -> String {
        crate::session::fleet::local_store_prefix(self.local()).unwrap()
    }

    pub(crate) fn holder(&self, name: &str, sid: &str) -> Holder {
        Holder {
            prefix: self.prefix(),
            name: name.to_string(),
            session_id: sid.to_string(),
        }
    }

    pub(crate) fn ctx(&self, session: &str) -> PathBuf {
        self.local().ctx_path(session)
    }

    /// The copy of `decider`'s record `id` in `receiver`, for the child
    /// at `position`.
    pub(crate) fn copy_path(
        &self,
        receiver: &str,
        position: &str,
        decider_sid: &str,
        id: &str,
    ) -> PathBuf {
        key_path(
            &self.ctx(receiver),
            &format!("{AREA}/{}/{position}/{decider_sid}/{id}", self.prefix()),
        )
    }

    pub(crate) fn children_files(&self, receiver: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![self.ctx(receiver).join("koto").join("children")];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                if e.path().is_dir() {
                    stack.push(e.path());
                } else {
                    out.push(e.path());
                }
            }
        }
        out
    }

    pub(crate) fn write(&self, session: &str, kind: &str) -> Result<DecisionBody, DecisionError> {
        store::write(&self.backend, session, |id| {
            Ok(self.body(session, id, kind, "x"))
        })
    }

    /// [`body`], naming `session`'s own session id as a real record does: a
    /// receiving session refuses a copy whose record names no session id.
    pub(crate) fn body(&self, session: &str, id: &str, kind: &str, text: &str) -> DecisionBody {
        let mut b = body(session, id, kind, text);
        b.session.id = session_id_of(&self.backend, session).unwrap();
        b
    }

    /// Tear `name` down: its whole session directory goes.
    pub(crate) fn remove(&self, name: &str) {
        std::fs::remove_dir_all(SessionBackend::session_dir(self.local(), name)).unwrap();
    }

    pub(crate) fn session_dir(&self, name: &str) -> PathBuf {
        SessionBackend::session_dir(self.local(), name)
    }
}

/// A hash of every path and every file's bytes under the tree's root,
/// walked in sorted order.
pub(crate) fn store_hash(t: &Tree) -> u64 {
    use std::hash::{Hash, Hasher};
    let root = t._tmp.path();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut stack = vec![root.to_path_buf()];
    let mut paths = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    for path in paths {
        path.strip_prefix(root).unwrap().hash(&mut hasher);
        if path.is_file() {
            std::fs::read(&path).unwrap().hash(&mut hasher);
        }
    }
    hasher.finish()
}

pub(crate) fn body(session: &str, id: &str, kind: &str, text: &str) -> DecisionBody {
    // The names the tests use for a question and a settled choice, as the
    // kinds koto stores and reads back.
    let (kind, outcome) = match kind {
        "raise" => ("escalate", "escalated"),
        "settle" => ("judgment", "settled"),
        other => (other, "recorded"),
    };
    DecisionBody {
        v: crate::decisions::FORMAT_VERSION,
        id: id.into(),
        session: SessionRef {
            name: session.into(),
            id: String::new(),
        },
        time: "2026-12-04T10:00:00.000Z".into(),
        state: String::new(),
        log_seq: 0,
        kind: kind.into(),
        outcome: outcome.into(),
        subject: [("text".to_string(), json!(text))].into(),
        decider: BodyDecider::Check {
            name: Sourced::handed("x"),
            session: Sourced::observed(session),
        },
        authority: Authority {
            kind: "dispatch".into(),
            level: None,
            grants: Vec::new(),
            source: Source::Handed,
            dispatcher: "none".into(),
            run_mode: Sourced::observed("unknown"),
        },
        chain: ChainSnapshot {
            links: Vec::new(),
            incomplete: false,
        },
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: None,
        tool_call: None,
        target: None,
        standing: None,
        path: None,
        compensating: None,
        replacement: None,
        refusal: None,
        prompt: None,
        attestation: None,
        unsigned: None,
        raised_in: None,
        written_by: None,
    }
}

pub(crate) fn read_bundle(path: &Path) -> Bundle {
    parse_bundle(&std::fs::read(path).unwrap()).unwrap()
}

pub(crate) fn stored(tree: &Tree, session: &str, id: &str) -> Vec<u8> {
    std::fs::read(key_path(&tree.ctx(session), &Area::Decisions.key(id))).unwrap()
}

fn pointer() -> PointerBody {
    PointerBody {
        v: POINTER_VERSION,
        holder_session_id: "s-1".into(),
        machine: "m".into(),
        at: "2026-12-04T10:00:00.000Z".into(),
    }
}

pub(crate) fn is_root() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

// ===== The bundle =====

#[test]
fn every_record_kind_is_copied_byte_for_byte() {
    let t = Tree::new();
    let p_sid = t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let kinds = [
        "raise", "settle", "withdraw", "answer", "moot", "carry", "escalate", "need_met",
    ];
    for kind in kinds {
        let written = t.write("child", kind).unwrap();
        let path = t.copy_path("parent", "child", &c_sid, &written.id);
        let bundle = read_bundle(&path);
        assert_eq!(
            bundle.record.body.as_bytes(),
            stored(&t, "child", &written.id).as_slice(),
            "{kind}"
        );
        assert_eq!(bundle.record.area, DECISIONS_AREA);
        assert_eq!(bundle.record.id, written.id);
        assert_eq!(bundle.position, t.holder("child", &c_sid));
        assert_eq!(bundle.decider.name, "child");
        assert_eq!(bundle.decider.session_id, c_sid);
        assert_eq!(bundle.decider.template_hash, "abc");
        assert_eq!(bundle.decider.owner_chain[0], t.holder("parent", &p_sid));
        assert_eq!(bundle.koto_version, env!("CARGO_PKG_VERSION"));
        assert!(!bundle.first_copy_at.is_empty());
        assert!(!spool::exists(t.local(), &c_sid, &written.id), "{kind}");
    }
    assert_eq!(t.children_files("parent").len(), kinds.len());
}

#[test]
fn an_aimed_record_is_copied_with_its_area() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let area = Area::Aimed("0f3c00000000000a".into());
    let written = store::write_in(&t.backend, "child", &area, |id| {
        Ok(t.body("child", id, "answer", "x"))
    })
    .unwrap();
    let bundle = read_bundle(&t.copy_path("parent", "child", &c_sid, &written.id));
    assert_eq!(bundle.record.area, area_root(&area));
    assert_eq!(area_of_root(&bundle.record.area), Some(area));
}

#[test]
fn the_question_content_aimed_entries_and_cited_events_are_carried() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let first = store::write_carrying(&t.backend, "child", Some(b"Which one?"), |id| {
        let mut b = t.body("child", id, "escalate", "x");
        b.evidence = vec![json!({"kind": "event", "session": "child", "seq": 1})];
        Ok(b)
    })
    .unwrap();
    let bundle = read_bundle(&t.copy_path("parent", "child", &c_sid, &first.id));
    assert_eq!(bundle.packets.get(&first.id).unwrap(), "Which one?");
    assert_eq!(bundle.events.len(), 1);
    assert_eq!(bundle.events[0]["seq"], 1);

    // The child's own entry aimed at the first record is carried with
    // the next copy of that record's area.
    let own = Area::Aimed(c_sid.clone());
    store::write_in(&t.backend, "child", &own, |id| {
        let mut b = t.body("child", id, "answer", "y");
        b.target = Some(crate::decisions::body::Target {
            name: "child".into(),
            id: c_sid.clone(),
            decision: first.id.clone(),
        });
        Ok(b)
    })
    .unwrap();
    let local = t.local();
    let listing = store::list_local(&local.ctx_path("child"));
    let first_body: DecisionBody = serde_json::from_slice(&stored(&t, "child", &first.id)).unwrap();
    let receiving = receiving_session(&t.backend, "child").unwrap().unwrap();
    let again = prepare(
        &t.backend,
        "child",
        &Area::Decisions,
        &first_body,
        &stored(&t, "child", &first.id),
        None,
        &receiving,
    )
    .unwrap();
    let bundle = parse_bundle(&again.bytes).unwrap();
    assert_eq!(bundle.aimed.len(), 1, "{:?}", listing.found.len());
    assert_eq!(bundle.aimed[0].area, area_root(&own));
    // The stored content is found when none is handed in.
    assert_eq!(bundle.packets.get(&first.id), None);
}

/// A copy carries the content of the questions its record cites, looked up
/// by decision id only: any other id in `basis` finds no file.
#[test]
fn a_copy_carries_cited_content_by_decision_id_only() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let cited = t.write("child", "escalate").unwrap();
    let hash = crate::decisions::packets::hash(b"Which one?");
    crate::decisions::packets::write(&t.backend, "child", &cited.id, &hash, b"Which one?").unwrap();
    let outside = t._tmp.path().join("outside.txt");
    std::fs::write(&outside, "kept outside the session").unwrap();
    let climbing = format!("{}{}", "../".repeat(40), &outside.to_str().unwrap()[1..]);
    let found = key_path(&t.ctx("child"), &crate::decisions::packets::key(&climbing));
    assert!(found.exists(), "the path leads to the file");

    let written = store::write(&t.backend, "child", |id| {
        let mut b = t.body("child", id, "raise", "y");
        b.basis = [&cited.id, &climbing]
            .map(|id| crate::decisions::body::BasisRef {
                session: c_sid.clone(),
                id: id.clone(),
            })
            .to_vec();
        Ok(b)
    })
    .unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let bundle = read_bundle(&path);
    let carried: Vec<_> = bundle.packets.iter().collect();
    assert_eq!(carried, [(&cited.id, &"Which one?".to_string())]);
    let read = crate::decisions::packets::read(&t.backend, "child", &climbing);
    assert_eq!(read, Ok(None));
}

#[test]
fn a_session_with_no_receiver_spools_and_copies_nothing() {
    let t = Tree::new();
    let sid = t.anchor("alone", None);
    t.write("alone", "raise").unwrap();
    assert!(spool::list(t.local(), &sid).is_empty());
    assert!(!spool::dir(t.local(), &sid).exists());
    assert!(t.children_files("alone").is_empty());
}

#[test]
fn a_gone_parent_receives_nothing() {
    let t = Tree::new();
    let sid = t.anchor("child", Some("gone-parent"));
    t.write("child", "raise").unwrap();
    assert!(spool::list(t.local(), &sid).is_empty());
}

// ===== The put =====

#[test]
fn a_second_put_of_the_same_bytes_is_written() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let bytes = std::fs::read(&path).unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    let put = put_copy(&t.backend, &target, &bytes, None).unwrap();
    assert_eq!(
        put,
        Put::Present {
            key: target.key().to_string()
        }
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn different_bytes_at_the_plain_key_send_the_copy_to_the_suffixed_key() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let plain = std::fs::read(&path).unwrap();
    let mut other = parse_bundle(&plain).unwrap();
    other.written_at = "2026-01-01T00:00:00.000Z".into();
    let other = other.to_bytes().unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    let put = put_copy(&t.backend, &target, &other, None).unwrap();
    let alt = suffixed_key(target.key(), &other);
    assert_eq!(put, Put::Suffixed { key: alt.clone() });
    assert!(alt.ends_with(&crate::cache::sha256_hex(&other)[..16]));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        plain,
        "the plain key is untouched"
    );
    assert_eq!(
        std::fs::read(key_path(&t.ctx("parent"), &alt)).unwrap(),
        other
    );
    assert!(spool::list(t.local(), &c_sid).is_empty(), "no copy is owed");
    // The same suffixed bytes again count as written.
    assert_eq!(
        put_copy(&t.backend, &target, &other, None).unwrap(),
        Put::Suffixed { key: alt }
    );
}

#[test]
fn the_fence_runs_after_the_put_and_its_refusal_is_returned() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let bytes = std::fs::read(t.copy_path("parent", "child", &c_sid, &written.id)).unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    let refuse = |_: &Target| Err("fenced".to_string());
    assert_eq!(
        put_copy(&t.backend, &target, &bytes, Some(&refuse)).unwrap_err(),
        "fenced"
    );
    let pass = |_: &Target| Ok(());
    assert!(put_copy(&t.backend, &target, &bytes, Some(&pass)).is_ok());
}

#[test]
fn a_put_refuses_bytes_that_are_not_its_kind() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        "000000000001",
    )
    .unwrap();
    assert!(put_copy(&t.backend, &target, b"{}", None).is_err());
    assert!(t.children_files("parent").is_empty());
}

// ===== Refusals before any write =====

/// Nothing at all was written for a refused record in `child`.
fn nothing_written(t: &Tree, c_sid: &str) {
    assert!(store::list_local(&t.ctx("child")).found.is_empty());
    assert!(spool::list(t.local(), c_sid).is_empty());
    assert!(t.children_files("parent").is_empty());
    let (_, events) = t.local().read_events_local("child").unwrap();
    assert_eq!(events.len(), 1, "only the anchor's own start event");
}

#[test]
fn a_bundle_over_its_cap_refuses_before_any_write() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    // Control characters grow six-fold once escaped in the bundle.
    let content = "\u{1}".repeat(12_000);
    let err = store::write_carrying(&t.backend, "child", Some(content.as_bytes()), |id| {
        Ok(t.body("child", id, "escalate", "x"))
    })
    .unwrap_err();
    assert!(
        err.message.contains(&MAX_BUNDLE_BYTES.to_string()),
        "{}",
        err.message
    );
    assert!(err.message.contains("decision copy"), "{}", err.message);
    nothing_written(&t, &c_sid);
}

#[test]
fn a_body_over_its_cap_refuses_before_any_write() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let err = store::write(&t.backend, "child", |id| {
        Ok(t.body("child", id, "raise", &"y".repeat(17_000)))
    })
    .unwrap_err();
    assert!(err.message.contains("16384"), "{}", err.message);
    nothing_written(&t, &c_sid);
}

#[test]
fn text_shaped_like_a_secret_refuses_naming_the_check_and_the_field() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let secret = format!("gh{}_{}", "p", "A".repeat(30));
    let err = store::write_carrying(&t.backend, "child", Some(secret.as_bytes()), |id| {
        Ok(t.body("child", id, "escalate", "x"))
    })
    .unwrap_err();
    assert!(err.message.contains("secret check"), "{}", err.message);
    assert!(
        err.message.contains("packets.000000000001"),
        "{}",
        err.message
    );
    nothing_written(&t, &c_sid);

    let err = store::write(&t.backend, "child", |id| {
        Ok(t.body("child", id, "raise", &secret))
    })
    .unwrap_err();
    assert!(err.message.contains("record.body"), "{}", err.message);
    nothing_written(&t, &c_sid);
}

#[test]
fn a_bad_segment_builds_no_target() {
    let good = Holder {
        prefix: "0123456789abcdef".into(),
        name: "child".into(),
        session_id: "s-1".into(),
    };
    let receiver = Place::new("", "parent");
    assert!(Target::copy(receiver.clone(), &good, "s-1", "000000000001").is_some());
    let mut bad = good.clone();
    bad.prefix = "../../etc".into();
    assert!(Target::copy(receiver.clone(), &bad, "s-1", "000000000001").is_none());
    let mut bad = good.clone();
    bad.name = "a/b".into();
    assert!(Target::copy(receiver.clone(), &bad, "s-1", "000000000001").is_none());
    assert!(Target::copy(receiver.clone(), &good, "..", "000000000001").is_none());
    assert!(Target::copy(receiver.clone(), &good, "s-1", "1").is_none());
    assert!(Target::copy(Place::new("", "a/b"), &good, "s-1", "000000000001").is_none());
    assert!(Target::copy(Place::new("XYZ", "p"), &good, "s-1", "000000000001").is_none());
}

// ===== Write order, the spool and retries =====

#[test]
fn the_spool_is_written_before_the_commit_and_the_put_after_the_publish() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let local = LocalBackend::with_base_dir(t.local().base_dir().to_path_buf());
    let ctx = t.ctx("child");
    let parent_ctx = t.ctx("parent");
    let mut seen_spool = false;
    let mut commit = |b: &DecisionBody| -> Result<(), DecisionError> {
        seen_spool = spool::exists(&local, &c_sid, &b.id);
        assert!(!key_path(&ctx, &Area::Decisions.key(&b.id)).exists());
        assert!(!parent_ctx.join("koto").join("children").exists());
        Ok(())
    };
    let written = store::write_in_with(
        &t.backend,
        "child",
        &Area::Decisions,
        |id| Ok(t.body("child", id, "raise", "x")),
        &mut commit,
    )
    .unwrap();
    assert!(seen_spool, "the spool exists when the commit step runs");
    assert!(t.copy_path("parent", "child", &c_sid, &written.id).exists());
    assert!(!spool::exists(t.local(), &c_sid, &written.id));
}

#[test]
fn a_failed_commit_leaves_a_spool_the_next_command_discards() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let mut commit =
        |_: &DecisionBody| -> Result<(), DecisionError> { Err(DecisionError::new("x", "boom")) };
    store::write_in_with(
        &t.backend,
        "child",
        &Area::Decisions,
        |id| Ok(t.body("child", id, "raise", "x")),
        &mut commit,
    )
    .unwrap_err();
    assert_eq!(spool::list(t.local(), &c_sid), vec!["000000000001"]);
    assert!(store::list_local(&t.ctx("child")).found.is_empty());

    let written = t.write("child", "settle").unwrap();
    assert_eq!(written.id, "000000000001");
    let bundle = read_bundle(&t.copy_path("parent", "child", &c_sid, &written.id));
    assert_eq!(
        bundle.record.body.as_bytes(),
        stored(&t, "child", &written.id).as_slice(),
        "the discarded spool's bytes were never put"
    );
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// The deciding session's id names a folder in the owed copies' area only
/// when it has an id's form: another one lists and reads nothing.
#[test]
fn an_id_that_cant_name_a_spool_owes_nothing() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    let outside = spool::root(t.local()).join("../outside");
    std::fs::create_dir_all(spool::root(t.local())).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("000000000001"), "not a spool").unwrap();

    assert!(retry_spooled(&t.backend, "child", "../outside").is_empty());
    let read = spool::read(t.local(), "../outside", "000000000001");
    assert_eq!(
        read.unwrap_err(),
        "the deciding session's id can't name a spool"
    );
    assert!(outside.join("000000000001").exists());
}

#[test]
fn a_crash_after_the_event_leaves_a_record_repair_republishes_and_its_spool() {
    // The commit embeds the record in an event; a crash before the publish
    // leaves the event, the spool and no key. The next command's repair
    // publishes the record from the event, and the spool, whose bytes match
    // it, is then put.
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let local = LocalBackend::with_base_dir(t.local().base_dir().to_path_buf());
    let mut commit = |b: &DecisionBody| -> Result<(), DecisionError> {
        local
            .append_event(
                "child",
                &EventPayload::GateOverrideRecorded {
                    state: "a".into(),
                    gate: "g".into(),
                    rationale: "r".into(),
                    override_applied: json!({}),
                    actual_output: json!({}),
                    timestamp: "2026-12-04T10:00:00.000Z".into(),
                    decision: Some(serde_json::to_value(b).unwrap()),
                },
                "2026-12-04T10:00:00.000Z",
            )
            .unwrap();
        Ok(())
    };
    let written = store::write_in_with(
        &t.backend,
        "child",
        &Area::Decisions,
        |id| {
            let mut b = t.body("child", id, "gate-pass", "x");
            b.outcome = "passed".into();
            b.session.id = c_sid.clone();
            b.subject = [
                ("workflow".to_string(), json!("child")),
                ("state".to_string(), json!("a")),
                ("gate".to_string(), json!("g")),
            ]
            .into();
            Ok(b)
        },
        &mut commit,
    )
    .unwrap();
    let record = key_path(&t.ctx("child"), &Area::Decisions.key(&written.id));
    let copy = t.copy_path("parent", "child", &c_sid, &written.id);
    let copy_bytes = std::fs::read(&copy).unwrap();

    // Put the tree back to where a crash after the event leaves it.
    std::fs::remove_file(&record).unwrap();
    std::fs::remove_file(&copy).unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    spool::write(t.local(), &c_sid, &target, &copy_bytes).unwrap();

    let next = t.write("child", "settle").unwrap();
    assert_ne!(next.id, written.id, "the repaired id is not reused");
    assert!(record.exists(), "repair republished the record");
    let bundle = read_bundle(&copy);
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        copy_bytes,
        "the spooled bytes"
    );
    assert_eq!(
        bundle.record.body.as_bytes(),
        std::fs::read(&record).unwrap().as_slice()
    );
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

#[test]
fn a_committed_record_whose_copy_was_never_put_is_retried() {
    // A crash after the publish and before the put leaves a committed
    // record and its spool: the next command puts the spooled bytes.
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    spool::write(t.local(), &c_sid, &target, &bytes).unwrap();

    t.write("child", "settle").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the same bytes");
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

#[test]
fn an_unreachable_receiver_leaves_the_copy_owed_until_it_can_be_put() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let ctx = t.ctx("parent");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o500)).unwrap();

    let first = t.write("child", "raise").unwrap();
    assert!(
        stored(&t, "child", &first.id).len() > 2,
        "the record committed"
    );
    let raw = spool::raw(t.local(), &c_sid, &first.id).unwrap();
    let spooled = spool::read(t.local(), &c_sid, &first.id).unwrap().unwrap();
    let key = spooled.target.key().to_string();
    assert!(raw.ends_with(&spooled.bytes));

    let err = t.write("child", "settle").unwrap_err();
    assert_eq!(err.code, codes::COPY_OWED);
    assert!(err.message.contains(&key), "{}", err.message);
    assert_eq!(store::list_local(&t.ctx("child")).found.len(), 1);
    assert_eq!(
        spool::read(t.local(), &c_sid, &first.id).unwrap().unwrap(),
        spooled
    );

    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o700)).unwrap();
    let second = t.write("child", "settle").unwrap();
    assert_eq!(
        std::fs::read(t.copy_path("parent", "child", &c_sid, &first.id)).unwrap(),
        spooled.bytes
    );
    assert!(t.copy_path("parent", "child", &c_sid, &second.id).exists());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

#[test]
fn a_spool_whose_position_disagrees_with_its_key_is_refused_and_not_put() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    // A target for another position, holding this child's bundle, is
    // refused on first write.
    let other = t.holder("other", &c_sid);
    let target = Target::copy(Place::new("", "parent"), &other, &c_sid, &written.id).unwrap();
    assert!(spool::write(t.local(), &c_sid, &target, &bytes).is_err());
    assert!(!spool::exists(t.local(), &c_sid, &written.id));
    // Forge one by hand from a good spool, and the retry refuses it.
    let good = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    spool::write(t.local(), &c_sid, &good, &bytes).unwrap();
    let raw = spool::raw(t.local(), &c_sid, &written.id).unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, rest) = text.split_once('\n').unwrap();
    let forged = head
        .replace("\"name\":\"child\"", "\"name\":\"other\"")
        .replace("/child/", "/other/");
    std::fs::remove_file(spool::path(t.local(), &c_sid, &written.id)).unwrap();
    std::fs::write(
        spool::path(t.local(), &c_sid, &written.id),
        format!("{forged}\n{rest}"),
    )
    .unwrap();
    let e = spool::read(t.local(), &c_sid, &written.id).unwrap_err();
    assert!(e.contains("position"), "{e}");

    let owed = retry_spooled(&t.backend, "child", &c_sid);
    assert_eq!(owed.len(), 1);
    assert!(t.children_files("parent").is_empty(), "nothing is put");
}

#[test]
fn a_symlink_at_the_spool_path_is_refused() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        "000000000001",
    )
    .unwrap();
    let written = t.write("child", "raise").unwrap();
    let bytes = std::fs::read(t.copy_path("parent", "child", &c_sid, &written.id)).unwrap();
    std::fs::create_dir_all(spool::dir(t.local(), &c_sid)).unwrap();
    let elsewhere = t._tmp.path().join("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, spool::path(t.local(), &c_sid, "000000000001")).unwrap();
    assert!(spool::write(t.local(), &c_sid, &target, &bytes).is_err());
    assert!(!elsewhere.exists());
}

#[test]
fn a_spool_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let bytes = std::fs::read(t.copy_path("parent", "child", &c_sid, &written.id)).unwrap();
    let target = Target::copy(
        Place::new("", "parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    spool::write(t.local(), &c_sid, &target, &bytes).unwrap();
    let mode = std::fs::metadata(spool::path(t.local(), &c_sid, &written.id))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

// ===== The child's own records =====

#[test]
fn the_owner_chain_is_nearest_first_and_follows_a_reparent() {
    let t = Tree::new();
    let g_sid = t.anchor("grand", None);
    let p1 = t.anchor("parent-one", Some("grand"));
    let p2 = t.anchor("parent-two", None);
    let c_sid = t.anchor("child", Some("parent-one"));

    let first = t.write("child", "raise").unwrap();
    let bundle = read_bundle(&t.copy_path("parent-one", "child", &c_sid, &first.id));
    let expected = vec![t.holder("parent-one", &p1), t.holder("grand", &g_sid)];
    assert_eq!(bundle.decider.owner_chain, expected);
    assert_eq!(owner_chain(t.local(), "child").unwrap(), expected);

    t.reparent("child", "parent-one", "parent-two");
    let second = t.write("child", "settle").unwrap();
    let bundle = read_bundle(&t.copy_path("parent-two", "child", &c_sid, &second.id));
    assert_eq!(
        bundle.decider.owner_chain,
        vec![t.holder("parent-two", &p2)]
    );
    assert_eq!(
        owner_chain(t.local(), "child").unwrap(),
        bundle.decider.owner_chain
    );
}

#[test]
fn the_first_copy_time_is_written_once() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let first = t.write("child", "raise").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = t.write("child", "settle").unwrap();
    let a = read_bundle(&t.copy_path("parent", "child", &c_sid, &first.id));
    let b = read_bundle(&t.copy_path("parent", "child", &c_sid, &second.id));
    assert_eq!(a.first_copy_at, b.first_copy_at);
    assert_ne!(a.written_at, b.written_at);
    assert_eq!(first_copy_at(t.local(), "child").unwrap(), a.first_copy_at);
}

// ===== The responsible session =====

fn local_place(name: &str) -> Place {
    Place::new("", name)
}

fn resolve(t: &Tree, child: &str) -> Result<route::Responsible, String> {
    route::responsible_for(&StoreReads::new(&t.backend), &local_place(child))
}

#[test]
fn the_resolver_follows_the_recorded_chain_and_writes_nothing() {
    let t = Tree::new();
    let g_sid = t.anchor("grand", None);
    let p_sid = t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    t.write("child", "settle").unwrap();
    assert_eq!(
        owner_chain(t.local(), "child").unwrap(),
        vec![t.holder("parent", &p_sid), t.holder("grand", &g_sid)]
    );

    t.remove("parent");
    let before = store_hash(&t);
    assert_eq!(
        resolve(&t, "child"),
        Ok(route::Responsible::Reached(local_place("grand")))
    );
    assert_eq!(store_hash(&t), before, "the resolver changed the store");
}

#[test]
fn a_child_with_no_chain_resolves_like_live_owner() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.anchor("orphan", Some("gone-parent"));
    let reads = StoreReads::new(&t.backend);
    for name in ["child", "orphan"] {
        assert!(owner_chain(t.local(), name).unwrap().is_empty());
    }

    let (position, seen) = route::position_of(&reads, &local_place("child")).unwrap();
    let owner = route::live_owner(&reads, &position, &seen).unwrap();
    assert_eq!(resolve(&t, "child"), Ok(route::Responsible::Reached(owner)));

    let (position, seen) = route::position_of(&reads, &local_place("orphan")).unwrap();
    assert_eq!(
        route::live_owner(&reads, &position, &seen),
        Err(RouteError::NoLiveOwner {
            climbed: vec!["gone-parent".to_string()]
        })
    );
    assert_eq!(
        resolve(&t, "orphan"),
        Ok(route::Responsible::Unreached {
            climbed: vec!["gone-parent".to_string()]
        })
    );
}

#[test]
fn a_grandparent_receives_when_the_direct_parent_is_gone() {
    let t = Tree::new();
    let g_sid = t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    let c_sid = t.anchor("child", Some("parent"));
    let first = t.write("child", "raise").unwrap();
    assert!(t.copy_path("parent", "child", &c_sid, &first.id).exists());

    t.remove("parent");
    let second = t.write("child", "settle").unwrap();
    let path = t.copy_path("grand", "child", &c_sid, &second.id);
    let bundle = read_bundle(&path);
    assert_eq!(
        bundle.record.body.as_bytes(),
        stored(&t, "child", &second.id).as_slice()
    );
    assert_eq!(t.children_files("grand"), vec![path]);
    assert!(
        !t.session_dir("parent").exists(),
        "nothing under the parent"
    );
    assert!(spool::list(t.local(), &c_sid).is_empty());
    assert_eq!(
        owner_chain(t.local(), "child").unwrap(),
        vec![t.holder("grand", &g_sid)]
    );
}

#[test]
fn a_re_aimed_spool_keeps_its_bytes_and_changes_the_target_key() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    let c_sid = t.anchor("child", Some("parent"));
    let ctx = t.ctx("parent");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o500)).unwrap();

    let first = t.write("child", "raise").unwrap();
    let spooled = spool::read(t.local(), &c_sid, &first.id).unwrap().unwrap();
    assert_eq!(spooled.target.receiver(), &local_place("parent"));
    let before = key_path(&t.ctx("parent"), spooled.target.key());

    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o700)).unwrap();
    t.remove("parent");
    let owed = retry_spooled(&t.backend, "child", &c_sid);
    assert!(owed.is_empty(), "{owed:?}");

    let after = t.copy_path("grand", "child", &c_sid, &first.id);
    assert_ne!(after, before, "the copy's target moved");
    assert_eq!(
        after,
        key_path(&t.ctx("grand"), spooled.target.key()),
        "the same key, in the session now responsible"
    );
    assert_eq!(
        std::fs::read(&after).unwrap(),
        spooled.bytes,
        "the same bytes"
    );
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

#[test]
fn a_reaimed_target_rechecks_its_receiver() {
    let position = Holder {
        prefix: "0123456789abcdef".into(),
        name: "child".into(),
        session_id: "s-1".into(),
    };
    let target = Target::copy(local_place("parent"), &position, "s-1", "000000000001").unwrap();
    let reaimed = target.reaimed(local_place("grand")).unwrap();
    assert_eq!(reaimed.receiver(), &local_place("grand"));
    assert_eq!(reaimed.key(), target.key());
    assert_eq!(reaimed.kind(), target.kind());
    assert!(target.reaimed(local_place("a/b")).is_none());
    assert!(target.reaimed(Place::new("XYZ", "grand")).is_none());
}

#[test]
fn an_unreached_chain_writes_the_record_with_no_spool() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    let c_sid = t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    assert_eq!(owner_chain(t.local(), "child").unwrap().len(), 2);
    // The first copy's spool is gone; its empty directory goes too.
    std::fs::remove_dir(spool::dir(t.local(), &c_sid)).unwrap();

    t.remove("parent");
    t.remove("grand");
    assert_eq!(
        resolve(&t, "child"),
        Ok(route::Responsible::Unreached {
            climbed: vec!["parent".to_string(), "grand".to_string()]
        })
    );
    // The write returning Ok is the check that the child isn't refused.
    let second = t.write("child", "settle").unwrap();
    let held: DecisionBody = serde_json::from_slice(&stored(&t, "child", &second.id)).unwrap();
    assert_eq!(held.id, second.id, "the record is written");
    assert!(!spool::dir(t.local(), &c_sid).exists(), "no spool");
}

// ===== The envelope =====

fn some_bundle(t: &Tree) -> (Vec<u8>, String) {
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    (
        std::fs::read(t.copy_path("parent", "child", &c_sid, &written.id)).unwrap(),
        c_sid,
    )
}

#[test]
fn an_envelope_round_trips_the_bundle_bytes_and_every_level() {
    let t = Tree::new();
    let (bundle, c_sid) = some_bundle(&t);
    let first = t.holder("parent", "s-p");
    let second = t.holder("grand", "s-g");
    let env = Envelope::wrap(&bundle, first.clone(), pointer())
        .unwrap()
        .rewrap(second.clone(), pointer())
        .unwrap();
    let bytes = env.to_bytes().unwrap();
    let back = parse_envelope(&bytes).unwrap();
    assert_eq!(back.bundle, bundle, "byte for byte");
    assert_eq!(back.via, vec![second, first]);
    assert_eq!(back.pointers.len(), 2);
    assert_eq!(back.inner().unwrap().decider.session_id, c_sid);
}

#[test]
fn an_envelope_over_its_cap_is_refused_and_a_full_bundle_still_fits() {
    let t = Tree::new();
    let (bundle, _) = some_bundle(&t);
    let mut big = parse_bundle(&bundle).unwrap();
    let base = big.to_bytes().unwrap().len();
    big.packets.insert(
        "000000000009".into(),
        "z".repeat(MAX_BUNDLE_BYTES - base - 40),
    );
    let big_bytes = big.to_bytes().unwrap();
    assert!(big_bytes.len() <= MAX_BUNDLE_BYTES);
    assert!(big_bytes.len() > MAX_BUNDLE_BYTES - 100);
    let env = Envelope::wrap(&big_bytes, t.holder("parent", "s-p"), pointer())
        .unwrap()
        .rewrap(t.holder("grand", "s-g"), pointer())
        .unwrap();
    assert!(env.to_bytes().unwrap().len() <= MAX_ENVELOPE_BYTES);

    let mut env = env;
    for i in 0..400 {
        env = env
            .rewrap(t.holder(&format!("level-{i}"), "s-x"), pointer())
            .unwrap();
    }
    let e = env.to_bytes().unwrap_err();
    assert!(e.contains(&MAX_ENVELOPE_BYTES.to_string()), "{e}");
    assert!(parse_envelope(&vec![b' '; MAX_ENVELOPE_BYTES + 1]).is_err());
}

#[test]
fn a_carried_key_is_flat_and_a_rewrap_keeps_the_tail() {
    let holder = Holder {
        prefix: "0123456789abcdef".into(),
        name: "parent".into(),
        session_id: "s-p".into(),
    };
    let t = Target::carried(Place::new("", "grand"), &holder, "s-d", "000000000003").unwrap();
    assert_eq!(
        t.key(),
        "koto/children/0123456789abcdef/parent/s-p/carried/s-d/000000000003"
    );
    let next = Holder {
        prefix: "fedcba9876543210".into(),
        name: "grand".into(),
        session_id: "s-g".into(),
    };
    let t2 = Target::carried(Place::new("", "great"), &next, "s-d", "000000000003").unwrap();
    assert_eq!(
        t2.key(),
        "koto/children/fedcba9876543210/grand/s-g/carried/s-d/000000000003"
    );
    assert_eq!(t2.key().matches(CARRIED).count(), 1);
    assert_eq!(t2.kind(), Kind::Envelope);
}

#[test]
fn an_envelope_is_put_by_the_same_rules() {
    let t = Tree::new();
    let (bundle, c_sid) = some_bundle(&t);
    let gp = t.anchor("grand", None);
    let env = Envelope::wrap(&bundle, t.holder("parent", "s-p"), pointer())
        .unwrap()
        .to_bytes()
        .unwrap();
    let target = Target::carried(
        Place::new("", "grand"),
        &t.holder("parent", "s-p"),
        &c_sid,
        "000000000001",
    )
    .unwrap();
    assert!(matches!(
        put_copy(&t.backend, &target, &env, None).unwrap(),
        Put::Written { .. }
    ));
    assert!(matches!(
        put_copy(&t.backend, &target, &env, None).unwrap(),
        Put::Present { .. }
    ));
    let other = Envelope::wrap(&bundle, t.holder("parent", "s-other"), pointer())
        .unwrap()
        .to_bytes()
        .unwrap();
    assert!(matches!(
        put_copy(&t.backend, &target, &other, None).unwrap(),
        Put::Suffixed { .. }
    ));
    let _ = gp;
}

#[test]
fn an_envelope_with_a_bad_bundle_is_rejected() {
    let wire = json!({
        "v": ENVELOPE_VERSION,
        "bundle": {"v": 1},
        "via": [{"prefix": "0123456789abcdef", "name": "p", "session_id": "s"}],
        "pointers": [pointer()],
    });
    let e = parse_envelope(&serde_json::to_vec(&wire).unwrap()).unwrap_err();
    assert!(e.contains("bundle"), "{e}");
}

#[test]
fn the_render_label_marks_the_record_as_the_childs() {
    let t = Tree::new();
    let (bundle, c_sid) = some_bundle(&t);
    let label = render_label(&parse_bundle(&bundle).unwrap());
    assert!(label.starts_with("child-authored"));
    assert!(label.contains(&c_sid));
}

// ===== Admission: the delivery link =====

/// The path of `receiver`'s delivery link for the child session `sid` named
/// `child`.
pub(crate) fn link_path(t: &Tree, receiver: &str, child: &str, sid: &str) -> PathBuf {
    key_path(
        &t.ctx(receiver),
        &child_link_key(&t.prefix(), child, sid).unwrap(),
    )
}

/// Plant at `receiver`, as `sid`'s link, one whose body names another
/// session: nothing then vouches for `sid`, and create-only writes can't
/// mend it. Removing it lets the next delivery write the right one.
pub(crate) fn plant_wrong_link(t: &Tree, receiver: &str, child: &str, sid: &str) -> PathBuf {
    let path = link_path(t, receiver, child, sid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, pointer_bytes("s-someone-else").unwrap()).unwrap();
    path
}

#[test]
fn admit_links_only_the_senders_position_under_the_receiver_routing_found() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("elsewhere", None);
    let c_sid = t.anchor("child", Some("parent"));
    let own = aim(&t.backend, "child").unwrap().unwrap();
    let position = t.holder("child", &c_sid);
    assert_eq!(own.receiver, local_place("parent"));
    assert_eq!(own.position.as_ref(), Some(&position));

    // Another session, an earlier session of the child's own name, another
    // receiver, and no route at all: refused, and nothing is written.
    let before = store_hash(&t);
    let parent = local_place("parent");
    let cases = [
        (Some(&own), &parent, t.holder("sibling", "s-sib")),
        (Some(&own), &parent, t.holder("child", "s-earlier")),
        (Some(&own), &local_place("elsewhere"), position.clone()),
        (None, &parent, position.clone()),
    ];
    for (aim, receiver, holder) in cases {
        let got = admit(&t.backend, aim, receiver, &holder);
        assert!(
            matches!(got, Ok(Admission::Refused(_))),
            "{holder:?} at {receiver:?}: {got:?}"
        );
        assert_eq!(store_hash(&t), before, "{holder:?} at {receiver:?} wrote");
    }

    // Its own position under its own receiver: linked, then found linked.
    for _ in 0..2 {
        let got = admit(&t.backend, Some(&own), &parent, &position);
        assert!(
            matches!(got, Ok(Admission::Accepted(read::Voucher::Link))),
            "{got:?}"
        );
    }
    assert!(link_path(&t, "parent", "child", &c_sid).is_file());
    // Its pointer, once written, is enough by itself.
    crate::session::fleet::write_pointer(&t.backend, "child");
    let got = admit(&t.backend, None, &parent, &position);
    assert!(
        matches!(got, Ok(Admission::Accepted(read::Voucher::Pointer))),
        "{got:?}"
    );
}

#[test]
fn a_link_that_cant_be_written_or_read_leaves_the_copy_owed() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    for mode in [0o500, 0o000] {
        let t = Tree::new();
        t.anchor("parent", None);
        let c_sid = t.anchor("child", Some("parent"));
        let link = link_path(&t, "parent", "child", &c_sid);
        let dir = link.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let lock = |m| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m));
        lock(mode).unwrap();
        let first = t.write("child", "raise").unwrap();
        assert!(spool::exists(t.local(), &c_sid, &first.id), "{mode:o}");
        assert!(t.children_files("parent").is_empty(), "{mode:o}: not put");
        assert!(
            !unchecked::is_marked(t.local(), "child").unwrap(),
            "{mode:o}: a failed write isn't a refusal"
        );

        lock(0o700).unwrap();
        assert!(retry_spooled(&t.backend, "child", &c_sid).is_empty());
        assert!(link.is_file(), "{mode:o}");
        assert!(t.copy_path("parent", "child", &c_sid, &first.id).is_file());
        assert!(spool::list(t.local(), &c_sid).is_empty(), "{mode:o}");
    }
}

/// A refused copy isn't owed, which would refuse every later record in the
/// child: the child is marked instead, and goes on recording.
#[test]
fn a_refused_copy_marks_the_child_and_lets_it_record_again() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    plant_wrong_link(&t, "parent", "child", &c_sid);

    let first = t.write("child", "raise").unwrap();
    assert!(spool::list(t.local(), &c_sid).is_empty());
    assert!(unchecked::is_marked(t.local(), "child").unwrap());
    assert!(owed::held(t.local(), "child").keeps(), "the child is kept");
    let second = t.write("child", "settle").unwrap();
    assert_ne!(first.id, second.id);

    // A spool an earlier command left goes the same way on its retry.
    let path = t.copy_path("parent", "child", &c_sid, &first.id);
    let target = Target::copy(
        local_place("parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &first.id,
    )
    .unwrap();
    unchecked::clear(t.local(), "child").unwrap();
    spool::write(t.local(), &c_sid, &target, &std::fs::read(path).unwrap()).unwrap();
    let retried = retry_spooled_with(&t.backend, "child", &c_sid, &mut Direct(&t.backend));
    assert_eq!(retried.owed, vec![]);
    assert_eq!(retried.refused.len(), 1, "{retried:?}");
    assert!(unchecked::is_marked(t.local(), "child").unwrap());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// Two sessions whose headers hold one id: an owed copy stays with the one
/// it names, neither sent nor removed for the other, which can't add to it.
/// A session that was renamed settles the copy it owed under its old name,
/// also when a new session has that name.
#[test]
fn an_owed_copy_stays_with_the_session_it_names() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let target = Target::copy(
        local_place("parent"),
        &t.holder("child", &c_sid),
        &c_sid,
        &written.id,
    )
    .unwrap();
    spool::write(t.local(), &c_sid, &target, &bytes).unwrap();
    let spooled = std::fs::read(spool::path(t.local(), &c_sid, &written.id)).unwrap();

    t.anchor("copied", Some("parent"));
    let take_id = |mut h: StateFileHeader| {
        h.session_id = c_sid.clone();
        h
    };
    t.local().rewrite_header("copied", &take_id).unwrap();
    let retry = |name: &str| retry_spooled_with(&t.backend, name, &c_sid, &mut Direct(&t.backend));
    let retried = retry("copied");
    assert_eq!(retried.owed.len(), 1, "{retried:?}");
    assert!(retried.owed[0].1.contains("belongs to 'child'"));
    assert!(t.write("copied", "raise").is_err());
    let why = may_spool(t.local(), "copied", &c_sid).unwrap_err();
    assert!(why.contains("belongs to 'child'"), "{why}");
    let now = std::fs::read(spool::path(t.local(), &c_sid, &written.id)).unwrap();
    assert_eq!(now, spooled, "the owed copy is unchanged");
    assert!(!path.exists(), "and wasn't sent");
    t.local().cleanup("copied").unwrap();

    let log = t.local().state_path("child");
    let kept = std::fs::read(&log).unwrap();
    std::fs::write(&log, "no header").unwrap();
    let why = may_spool(t.local(), "copied", &c_sid).unwrap_err();
    assert!(why.contains("can't be read"), "{why}");
    std::fs::write(&log, kept).unwrap();

    // The new `child` is written as another command would leave it: this
    // process has read the old one's id under that name.
    let mut newer = t.local().read_header("child").unwrap();
    t.local().relocate("child", "moved").unwrap();
    newer.session_id = crate::engine::types::generate_session_id();
    t.local().create("child").unwrap();
    crate::engine::persistence::append_header(&t.local().state_path("child"), &newer).unwrap();
    let retried = retry("moved");
    assert_eq!(retried.owed, vec![], "{retried:?}");
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// A carried copy is never spooled: its carrier's own area entry is what a
/// later carry builds it from again (`carry`), so the spool refuses one and
/// writes nothing, and a retry has nothing of it to send.
#[test]
fn a_carried_copy_is_never_spooled() {
    let t = Tree::new();
    let (bundle, inner) = some_bundle(&t);
    t.anchor("grand", None);
    let sid = t.anchor("carrier", Some("grand"));
    let holder = t.holder("carrier", &sid);
    let bytes = Envelope::wrap(&bundle, holder.clone(), pointer())
        .unwrap()
        .to_bytes()
        .unwrap();
    let id = parse_bundle(&bundle).unwrap().record.id;
    let target = Target::carried(local_place("grand"), &holder, &inner, &id).unwrap();

    let refused = spool::write(t.local(), &inner, &target, &bytes).unwrap_err();
    assert!(refused.contains("never spooled"), "{refused}");
    assert!(spool::list(t.local(), &inner).is_empty());
    let retried = retry_spooled_with(&t.backend, "carrier", &inner, &mut Direct(&t.backend));
    assert_eq!((retried.owed, retried.refused), (vec![], vec![]));
    assert!(t.children_files("grand").is_empty());
}

/// A copy whose own bytes fail the reader's check isn't put: no receiving
/// session could accept it.
#[test]
fn a_copy_that_fails_its_own_check_is_refused_and_not_put() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    // As a record written before its session was renamed: it names another.
    let written = store::write(&t.backend, "child", |id| {
        let mut b = t.body("child", id, "raise", "x");
        b.session.name = "child-before".into();
        Ok(b)
    })
    .unwrap();
    assert!(t.children_files("parent").is_empty());
    assert!(spool::list(t.local(), &c_sid).is_empty());
    assert!(unchecked::is_marked(t.local(), "child").unwrap());
    assert!(!written.id.is_empty());
}

// ===== A spool removed between the retry's list and its read (koto#1110) =====

/// A copy owed by `child` to `parent`: the parent's area is unwritable
/// while the child records, then restored. Returns the child's session id,
/// the record id, the copy's path and the spooled bytes.
fn owed_by_child(t: &Tree) -> (String, String, std::path::PathBuf, Vec<u8>) {
    use std::os::unix::fs::PermissionsExt;
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let ctx = t.ctx("parent");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o500)).unwrap();
    let first = t.write("child", "raise").unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &first.id);
    let bytes = spool::raw(t.local(), &c_sid, &first.id).unwrap();
    let cut = bytes.iter().position(|b| *b == b'\n').unwrap();
    (c_sid, first.id, path, bytes[cut + 1..].to_vec())
}

/// Between the next retry's list and its read, deliver the copy and remove
/// its spool, as a command sending after its lock is released does.
pub(crate) fn deliver_after_the_list(
    spool: std::path::PathBuf,
    copy: std::path::PathBuf,
    bytes: Vec<u8>,
) {
    AFTER_SPOOL_LIST.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::write(&copy, &bytes).unwrap();
            std::fs::remove_file(&spool).unwrap();
        }))
    });
}

#[test]
fn a_spool_delivered_between_the_list_and_the_read_does_not_refuse_the_write() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, id, copy, bytes) = owed_by_child(&t);
    deliver_after_the_list(
        spool::path(t.local(), &c_sid, &id),
        copy.clone(),
        bytes.clone(),
    );

    let second = t.write("child", "settle");
    assert!(
        AFTER_SPOOL_LIST.with(|h| h.borrow().is_none()),
        "the hook ran"
    );
    let second = second.unwrap_or_else(|e| panic!("{}: {}", e.code, e.message));
    assert_eq!(std::fs::read(&copy).unwrap(), bytes);
    assert!(t.copy_path("parent", "child", &c_sid, &second.id).exists());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// Put `what` at the spool path of `child`'s owed record and check the
/// retry keeps it owed and leaves it in place.
fn stays_owed(t: &Tree, c_sid: &str, id: &str) {
    let path = spool::path(t.local(), c_sid, id);
    let owed = retry_spooled(&t.backend, "child", c_sid);
    assert_eq!(owed.len(), 1, "{owed:?}");
    assert!(owed[0].1.starts_with("the spool is refused: "), "{owed:?}");
    assert!(std::fs::symlink_metadata(&path).is_ok(), "left in place");
    let err = t.write("child", "settle").unwrap_err();
    assert_eq!(err.code, codes::COPY_OWED, "{}", err.message);
}

#[test]
fn a_spool_that_is_there_but_does_not_parse_stays_owed() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, id, _, _) = owed_by_child(&t);
    let path = spool::path(t.local(), &c_sid, &id);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"not a spool\n{}").unwrap();
    stays_owed(&t, &c_sid, &id);
}

#[test]
fn a_spool_that_is_there_but_cannot_be_read_stays_owed() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    let (c_sid, id, _, _) = owed_by_child(&t);
    let path = spool::path(t.local(), &c_sid, &id);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    stays_owed(&t, &c_sid, &id);
}

#[test]
fn a_symlink_at_the_spool_path_stays_owed_whether_or_not_it_points_anywhere() {
    if is_root() {
        return;
    }
    for dangling in [false, true] {
        let t = Tree::new();
        let (c_sid, id, _, _) = owed_by_child(&t);
        let path = spool::path(t.local(), &c_sid, &id);
        let elsewhere = t._tmp.path().join("elsewhere");
        std::fs::rename(&path, &elsewhere).unwrap();
        if dangling {
            std::fs::remove_file(&elsewhere).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        stays_owed(&t, &c_sid, &id);
    }
}

#[test]
fn a_directory_at_the_spool_path_stays_owed() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, id, _, _) = owed_by_child(&t);
    let path = spool::path(t.local(), &c_sid, &id);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    stays_owed(&t, &c_sid, &id);
}
