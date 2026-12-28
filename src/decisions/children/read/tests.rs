//! Tests for the reader of the reserved area: the key parse, the
//! membership check, one pointer read per child, the groups a copy that
//! isn't accepted falls into, the open state and the display helpers. Most
//! run over an in-memory source that counts its reads; none touches a real
//! koto root.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;

use super::super::{Decider, Envelope, RecordPart, BUNDLE_VERSION, MAX_BUNDLE_BYTES};
use super::*;
use crate::decisions::body::SessionRef;
use crate::decisions::chain::ChainSnapshot;
use crate::decisions::decider::{Authority, Decider as BodyDecider, Source, Sourced};
use crate::decisions::store;
use crate::engine::types::{AnchorStarted, EventPayload, StateFileHeader};
use crate::session::fleet::{Listed, POINTER_VERSION};
use crate::session::local::LocalBackend;
use serde_json::{json, Value};

// ===== Harness =====

pub(in crate::decisions::children) const CP: &str = "0123456789abcdef";
const OTHER: &str = "fedcba9876543210";
pub(in crate::decisions::children) const POS_SID: &str = "s-pos";
pub(in crate::decisions::children) const DEC_SID: &str = "s-dec";

/// An in-memory reserved area that counts the reads made of it.
#[derive(Default)]
struct Mem {
    copies: BTreeMap<String, Vec<u8>>,
    /// Keys listed with no copy behind them.
    listed_only: Vec<String>,
    /// Keys whose read fails.
    failing: BTreeSet<String>,
    pointers: BTreeMap<(String, String), PointerRead>,
    /// The delivery links, by child and child session id.
    links: BTreeMap<(String, String), PointerRead>,
    gets: RefCell<Vec<String>>,
    pointer_reads: Cell<usize>,
    link_reads: Cell<usize>,
}

impl Mem {
    fn put(&mut self, key: &str, bytes: Vec<u8>) {
        self.copies.insert(key.to_string(), bytes);
    }

    fn pointer(&mut self, child: &str, read: PointerRead) {
        self.pointers
            .insert((CP.to_string(), child.to_string()), read);
    }

    fn holder_pointer(&mut self, child: &str, holder: &str) {
        self.pointer(child, PointerRead::Bytes(pointer_bytes(holder)));
    }

    /// The delivery link for session `sid` of `child`, reading as `read`.
    fn link(&mut self, child: &str, sid: &str, read: PointerRead) {
        self.links
            .insert((child.to_string(), sid.to_string()), read);
    }
}

impl CopySource for Mem {
    fn list(&self) -> Result<Vec<String>, String> {
        let mut keys: Vec<String> = self.copies.keys().cloned().collect();
        keys.extend(self.listed_only.iter().cloned());
        Ok(keys)
    }

    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String> {
        let k = key.key();
        self.gets.borrow_mut().push(k.clone());
        if self.failing.contains(&k) {
            return Err("can't be read: the test said so".to_string());
        }
        Ok(self.copies.get(&k).cloned())
    }

    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead {
        self.pointer_reads.set(self.pointer_reads.get() + 1);
        self.pointers
            .get(&(child_prefix.to_string(), child.to_string()))
            .cloned()
            .unwrap_or(PointerRead::Missing)
    }

    fn get_link(&self, child_prefix: &str, child: &str, session_id: &str) -> PointerRead {
        assert_eq!(child_prefix, CP);
        self.link_reads.set(self.link_reads.get() + 1);
        self.links
            .get(&(child.to_string(), session_id.to_string()))
            .cloned()
            .unwrap_or(PointerRead::Missing)
    }
}

pub(in crate::decisions::children) fn pointer_body(holder: &str) -> PointerBody {
    PointerBody {
        v: POINTER_VERSION,
        holder_session_id: holder.into(),
        machine: "m".into(),
        at: "2026-12-04T09:00:00.000Z".into(),
    }
}

pub(in crate::decisions::children) fn pointer_bytes(holder: &str) -> Vec<u8> {
    serde_json::to_vec(&pointer_body(holder)).unwrap()
}

pub(in crate::decisions::children) fn record(
    name: &str,
    sid: &str,
    id: &str,
    kind: &str,
    subject: Value,
) -> DecisionBody {
    DecisionBody {
        v: crate::decisions::FORMAT_VERSION,
        id: id.into(),
        session: SessionRef {
            name: name.into(),
            id: sid.into(),
        },
        time: "2026-12-04T10:00:00.000Z".into(),
        state: String::new(),
        log_seq: 0,
        kind: kind.into(),
        outcome: "recorded".into(),
        subject: serde_json::from_value(subject).unwrap(),
        decider: BodyDecider::Check {
            name: Sourced::handed("x"),
            session: Sourced::observed(name),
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

pub(in crate::decisions::children) fn note(id: &str) -> DecisionBody {
    record(
        "child",
        DEC_SID,
        id,
        "judgment",
        json!({"text": format!("note {id}")}),
    )
}

pub(in crate::decisions::children) fn question(id: &str, name: &str) -> DecisionBody {
    record(
        "child",
        DEC_SID,
        id,
        "escalate",
        json!({"question": name, "text": format!("what about {name}?"), "recipient": "session:parent"}),
    )
}

pub(in crate::decisions::children) fn holder(prefix: &str, name: &str, sid: &str) -> Holder {
    Holder {
        prefix: prefix.into(),
        name: name.into(),
        session_id: sid.into(),
    }
}

/// A bundle of `body` from the child `child` at prefix [`CP`], whose
/// copying started when this bundle was written.
pub(in crate::decisions::children) fn bundle_of(child: &str, body: &DecisionBody) -> Bundle {
    Bundle {
        v: BUNDLE_VERSION,
        koto_version: "test".into(),
        written_at: "2026-12-04T10:00:01.000Z".into(),
        first_copy_at: "2026-12-04T10:00:01.000Z".into(),
        position: holder(CP, child, POS_SID),
        decider: Decider {
            prefix: CP.into(),
            name: body.session.name.clone(),
            session_id: body.session.id.clone(),
            template: String::new(),
            template_hash: String::new(),
            owner_chain: Vec::new(),
        },
        record: RecordPart {
            area: "koto/decisions".into(),
            id: body.id.clone(),
            body: serde_json::to_string(body).unwrap(),
        },
        packets: BTreeMap::new(),
        aimed: Vec::new(),
        events: Vec::new(),
    }
}

pub(in crate::decisions::children) fn key_of(child: &str, decider_sid: &str, id: &str) -> String {
    format!("{AREA}/{CP}/{child}/{decider_sid}/{id}")
}

/// The child `child`'s copy of `body`: its key and bytes.
pub(in crate::decisions::children) fn copy_of(
    child: &str,
    body: &DecisionBody,
) -> (String, Vec<u8>) {
    (
        key_of(child, &body.session.id, &body.id),
        bundle_of(child, body).to_bytes().unwrap(),
    )
}

/// A host for the open-state reads: an empty local store in a temp dir.
pub(crate) struct Host {
    _tmp: tempfile::TempDir,
    pub(crate) backend: Backend,
}

impl Host {
    pub(crate) fn new() -> Host {
        let tmp = tempfile::TempDir::new().unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().join("sessions"));
        Host {
            _tmp: tmp,
            backend: Backend::Local(local),
        }
    }

    fn standing(&self) -> Standing<'_> {
        Standing {
            receiver: "parent".into(),
            own: Vec::new(),
            host: &self.backend,
        }
    }

    pub(crate) fn local(&self) -> &LocalBackend {
        local_of(&self.backend)
    }

    /// A session `name` with an anchor header, and its session id.
    pub(crate) fn anchor(&self, name: &str) -> String {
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
                    dispatched_by: None,
                    dispatcher_prefix: None,
                    origin: None,
                }),
                "2026-12-01T00:00:00.000Z",
            )
            .unwrap();
        header.session_id
    }
}

fn enumerate_all(mem: &Mem, child: Option<&str>) -> Copies {
    let host = Host::new();
    enumerate(mem, child, &host.standing()).unwrap()
}

fn keys(group: &[Refused]) -> Vec<&str> {
    group.iter().map(|r| r.key.as_str()).collect()
}

// ===== The key =====

#[test]
fn membership_parses_a_direct_and_a_carried_key_segment_by_segment() {
    let direct = CopyKey::parse(&key_of("child", DEC_SID, "000000000001")).unwrap();
    assert_eq!(direct.child_prefix, CP);
    assert_eq!(direct.child, "child");
    assert_eq!(direct.carrier_session_id, None);
    assert_eq!(direct.identity(), format!("{DEC_SID}/000000000001"));
    assert_eq!(direct.kind(), Kind::Bundle);

    let suffixed = format!(
        "{}~0123456789abcdef",
        key_of("child", DEC_SID, "000000000001")
    );
    let k = CopyKey::parse(&suffixed).unwrap();
    assert_eq!(k.suffix.as_deref(), Some("0123456789abcdef"));
    assert_eq!(k.key(), suffixed);
    assert_eq!(k.plain(), key_of("child", DEC_SID, "000000000001"));

    let carried = format!("{AREA}/{CP}/parent/s-p/{CARRIED}/{DEC_SID}/000000000002");
    let k = CopyKey::parse(&carried).unwrap();
    assert_eq!(k.carrier_session_id.as_deref(), Some("s-p"));
    assert_eq!(k.kind(), Kind::Envelope);
    assert_eq!(k.key(), carried);
}

#[test]
fn membership_never_reads_an_invalid_key_and_builds_none_from_its_text() {
    let mut mem = Mem::default();
    let bad = [
        (
            format!("{AREA}/NOTHEX0123456789/child/{DEC_SID}/000000000001"),
            reasons::KEY_PREFIX,
        ),
        (
            format!("{AREA}/{CP}/bad name/{DEC_SID}/000000000001"),
            reasons::KEY_NAME,
        ),
        (
            format!("{AREA}/{CP}/child/{DEC_SID}/12"),
            reasons::KEY_RECORD,
        ),
        (
            format!("{AREA}/{CP}/child/{DEC_SID}/000000000001~xyz"),
            reasons::KEY_SUFFIX,
        ),
        (
            format!("{AREA}/{CP}/child/{DEC_SID}/000000000001/extra"),
            reasons::KEY_SHAPE,
        ),
        (
            format!("{AREA}/{CP}/child/s\u{7}x/000000000001"),
            reasons::KEY_CONTROL,
        ),
        (
            format!("{AREA}/{CP}/child/../000000000001"),
            reasons::KEY_SESSION_ID,
        ),
        ("koto/other/x".to_string(), reasons::KEY_AREA),
    ];
    for (key, reason) in &bad {
        assert_eq!(CopyKey::parse(key), Err(*reason), "{key}");
        let (_, bytes) = copy_of("child", &note("000000000001"));
        mem.put(key, bytes);
    }
    let copies = enumerate_all(&mem, None);
    assert_eq!(copies.invalid.len(), bad.len());
    assert!(copies.accepted.is_empty());
    assert!(mem.gets.borrow().is_empty(), "{:?}", mem.gets.borrow());
    assert_eq!(mem.pointer_reads.get(), 0);
    for r in &copies.invalid {
        assert!(r.child.is_none());
        assert!(!r.key.chars().any(char::is_control), "{:?}", r.key);
    }

    // The single read refuses the same way, reading nothing.
    let mem = Mem::default();
    let refused = read_copy(&mem, &bad[0].0).unwrap_err();
    assert_eq!(refused, Refusal::Invalid(reasons::KEY_PREFIX));
    assert_eq!(mem.pointer_reads.get(), 0);
    assert!(mem.gets.borrow().is_empty());
}

// ===== The single read =====

#[test]
fn membership_accepts_a_copy_and_returns_its_identity_without_the_childs_store() {
    let mut mem = Mem::default();
    let body = note("000000000007");
    let (key, bytes) = copy_of("child", &body);
    mem.put(&key, bytes.clone());
    mem.holder_pointer("child", POS_SID);

    let a = read_copy(&mem, &key).unwrap();
    assert_eq!(a.identity, format!("{DEC_SID}/000000000007"));
    assert_eq!(a.key, key);
    assert_eq!(a.kind, Kind::Bundle);
    assert_eq!(a.child, holder(CP, "child", POS_SID));
    assert_eq!(a.record.id, "000000000007");
    assert_eq!(a.sha256, crate::cache::sha256_hex(&bytes));
    assert!(a.carried.is_none());
    assert_eq!(mem.pointer_reads.get(), 1);

    // The key without its area root reads the same copy.
    let short = key.strip_prefix(&format!("{AREA}/")).unwrap();
    assert_eq!(read_copy(&mem, short).unwrap().identity, a.identity);
}

#[test]
fn membership_refuses_when_each_condition_is_flipped() {
    let body = note("000000000001");
    let (key, bytes) = copy_of("child", &body);
    let base = || {
        let mut mem = Mem::default();
        mem.put(&key, bytes.clone());
        mem.holder_pointer("child", POS_SID);
        mem
    };
    assert!(read_copy(&base(), &key).is_ok());

    // No pointer.
    let mut mem = base();
    mem.pointers.clear();
    assert_eq!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unlinked(reasons::POINTER_MISSING.into())
    );

    // A pointer naming another holder.
    let mut mem = base();
    mem.holder_pointer("child", "s-someone-else");
    assert_eq!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unlinked(reasons::POINTER_OTHER.into())
    );

    // The bundle's position isn't the key's.
    let mut mem = base();
    let mut moved = bundle_of("child", &body);
    moved.position.name = "elsewhere".into();
    mem.put(&key, moved.to_bytes().unwrap());
    assert_eq!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unreadable(reasons::POSITION.into())
    );

    // The decider's session id isn't the key's.
    let mut mem = base();
    let other_key = key_of("child", "s-other", "000000000001");
    mem.put(&other_key, bytes.clone());
    assert_eq!(
        read_copy(&mem, &other_key).unwrap_err(),
        Refusal::Unreadable(reasons::DECIDER.into())
    );

    // The record id isn't the key's.
    let mut mem = base();
    let wrong_id = key_of("child", DEC_SID, "000000000002");
    mem.put(&wrong_id, bytes.clone());
    assert_eq!(
        read_copy(&mem, &wrong_id).unwrap_err(),
        Refusal::Unreadable(reasons::RECORD_ID.into())
    );

    // A bundle over its cap.
    let mut mem = base();
    let mut big = bundle_of("child", &body);
    big.packets
        .insert("000000000009".into(), "z".repeat(MAX_BUNDLE_BYTES));
    mem.put(&key, big.to_bytes().unwrap());
    match read_copy(&mem, &key).unwrap_err() {
        Refusal::Unreadable(r) => assert!(r.contains(&MAX_BUNDLE_BYTES.to_string()), "{r}"),
        other => panic!("{other:?}"),
    }

    // A record naming another session id than its bundle.
    let mut mem = base();
    let mut lying = bundle_of("child", &body);
    let mut inner = body.clone();
    inner.session.id = "s-other".into();
    lying.record.body = serde_json::to_string(&inner).unwrap();
    mem.put(&key, lying.to_bytes().unwrap());
    assert_eq!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unreadable(reasons::RECORD_SELF.into())
    );
}

#[test]
fn membership_checks_a_suffix_against_the_bytes() {
    let body = note("000000000001");
    let (plain, bytes) = copy_of("child", &body);
    let right = suffixed_key(&plain, &bytes);
    let wrong = format!("{plain}~0000000000000000");
    let mut mem = Mem::default();
    mem.put(&right, bytes.clone());
    mem.put(&wrong, bytes.clone());
    mem.holder_pointer("child", POS_SID);

    assert_eq!(read_copy(&mem, &right).unwrap().key, right);
    assert_eq!(
        read_copy(&mem, &wrong).unwrap_err(),
        Refusal::Unreadable(reasons::SUFFIX_MISMATCH.into())
    );
}

#[test]
fn membership_a_failed_pointer_read_is_unread_never_missing() {
    let body = note("000000000001");
    let (key, bytes) = copy_of("child", &body);
    let mut mem = Mem::default();
    mem.put(&key, bytes);
    mem.pointer("child", PointerRead::Failed("timed out".into()));
    match read_copy(&mem, &key).unwrap_err() {
        Refusal::Unread(r) => assert!(r.contains("timed out"), "{r}"),
        other => panic!("{other:?}"),
    }
    mem.pointer("child", PointerRead::Bytes(b"{not json".to_vec()));
    assert!(matches!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unread(_)
    ));

    // On this host's files: a pointer that is a directory can't be read,
    // and a missing one is missing.
    let tmp = tempfile::TempDir::new().unwrap();
    let ctx = tmp.path().join("ctx");
    let path = key_path(&ctx, &key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bundle_of("child", &body).to_bytes().unwrap()).unwrap();
    let source = LocalSource::new(ctx.clone());
    assert_eq!(
        read_copy(&source, &key).unwrap_err(),
        Refusal::Unlinked(reasons::POINTER_MISSING.into())
    );
    let pointer = key_path(&ctx, &format!("{DISPATCHED_AREA}/{CP}/child"));
    std::fs::create_dir_all(&pointer).unwrap();
    assert!(matches!(
        read_copy(&source, &key).unwrap_err(),
        Refusal::Unread(_)
    ));
    std::fs::remove_dir(&pointer).unwrap();
    std::fs::write(&pointer, pointer_bytes(POS_SID)).unwrap();
    assert!(read_copy(&source, &key).is_ok());
}

// ===== The enumeration =====

#[test]
fn membership_reads_one_pointer_for_every_copy_of_a_child() {
    let mut mem = Mem::default();
    for id in ["000000000001", "000000000002", "000000000003"] {
        let (k, b) = copy_of("child", &note(id));
        mem.put(&k, b);
    }
    mem.holder_pointer("child", POS_SID);
    let copies = enumerate_all(&mem, None);
    assert_eq!(copies.accepted.len(), 3);
    assert_eq!(mem.pointer_reads.get(), 1, "three copies, one pointer read");

    // A second child costs one more.
    let mut second = note("000000000004");
    second.session.name = "other".into();
    let (k, b) = copy_of("other", &second);
    mem.put(&k, b);
    mem.holder_pointer("other", POS_SID);
    mem.pointer_reads.set(0);
    let copies = enumerate_all(&mem, None);
    assert_eq!(copies.accepted.len(), 4);
    assert_eq!(mem.pointer_reads.get(), 2);
}

#[test]
fn membership_sorts_what_isnt_accepted_into_its_own_group() {
    fn add(mem: &mut Mem, child: &str, id: &str) -> String {
        let mut b = note(id);
        b.session.name = child.into();
        let (k, bytes) = copy_of(child, &b);
        mem.put(&k, bytes);
        k
    }
    let mut mem = Mem::default();
    let unlinked = add(&mut mem, "nopointer", "000000000001");
    let unread = add(&mut mem, "failing", "000000000002");
    mem.pointer("failing", PointerRead::Failed("timed out".into()));
    let garbled = add(&mut mem, "garbled", "000000000003");
    mem.pointer("garbled", PointerRead::Bytes(b"[]".to_vec()));
    let failing_copy = add(&mut mem, "brokencopy", "000000000004");
    mem.failing.insert(failing_copy.clone());
    mem.holder_pointer("brokencopy", POS_SID);
    let gone = key_of("gone", DEC_SID, "000000000005");
    mem.listed_only.push(gone.clone());
    mem.holder_pointer("gone", POS_SID);
    let ok = add(&mut mem, "fine", "000000000006");
    mem.holder_pointer("fine", POS_SID);

    let copies = enumerate_all(&mem, None);
    assert_eq!(copies.accepted.len(), 1);
    assert_eq!(copies.accepted[0].copy.key, ok);
    assert_eq!(keys(&copies.unlinked), vec![unlinked.as_str()]);
    assert_eq!(copies.unlinked[0].reason, reasons::POINTER_MISSING);
    assert_eq!(
        keys(&copies.unread),
        vec![unread.as_str(), garbled.as_str()]
    );
    let mut unreadable = keys(&copies.unreadable);
    unreadable.sort();
    assert_eq!(unreadable, vec![failing_copy.as_str(), gone.as_str()]);
    let gone_reason = &copies
        .unreadable
        .iter()
        .find(|r| r.key == gone)
        .unwrap()
        .reason;
    assert_eq!(gone_reason, reasons::COPY_GONE);
    assert!(copies.conflicting.is_empty() && copies.invalid.is_empty());
    for r in copies.unlinked.iter().chain(&copies.unread) {
        assert!(r.child.is_some());
    }
}

// ===== The delivery links =====

/// Every pairing of what the pointer and the link read as, with whether
/// the copy is accepted, unlinked or unread.
#[test]
fn membership_accepts_by_pointer_or_by_a_link_for_exactly_that_id() {
    let names = |sid: &str| PointerRead::Bytes(pointer_bytes(sid));
    let failed = || PointerRead::Failed("timed out".into());
    let garbled = || PointerRead::Bytes(b"[]".to_vec());
    let cases: Vec<(&str, PointerRead, PointerRead, &str)> = vec![
        ("both name it", names(POS_SID), names(POS_SID), "accepted"),
        (
            "pointer alone",
            names(POS_SID),
            PointerRead::Missing,
            "accepted",
        ),
        ("pointer, bad link", names(POS_SID), failed(), "accepted"),
        (
            "link alone",
            PointerRead::Missing,
            names(POS_SID),
            "accepted",
        ),
        (
            "link beside another's pointer",
            names("s-x"),
            names(POS_SID),
            "accepted",
        ),
        (
            "link beside a failed pointer",
            failed(),
            names(POS_SID),
            "accepted",
        ),
        (
            "link beside a garbled pointer",
            garbled(),
            names(POS_SID),
            "accepted",
        ),
        (
            "neither",
            PointerRead::Missing,
            PointerRead::Missing,
            reasons::POINTER_MISSING,
        ),
        (
            "another's pointer",
            names("s-x"),
            PointerRead::Missing,
            reasons::POINTER_OTHER,
        ),
        (
            "a link naming another",
            PointerRead::Missing,
            names("s-x"),
            reasons::LINK_OTHER,
        ),
        ("failed pointer", failed(), PointerRead::Missing, "unread"),
        (
            "failed pointer, link naming another",
            failed(),
            names("s-x"),
            "unread",
        ),
        ("failed link", PointerRead::Missing, failed(), "unread"),
        ("garbled link", names("s-x"), garbled(), "unread"),
    ];
    for (what, pointer, link, want) in cases {
        let (key, bytes) = copy_of("child", &question("000000000001", "q1"));
        let mut mem = Mem::default();
        mem.put(&key, bytes);
        mem.pointer("child", pointer);
        mem.link("child", POS_SID, link);
        let parsed = CopyKey::parse(&key).unwrap();
        let held = Judge::new(&mem).holds(&parsed);
        match (read_copy(&mem, &key), want) {
            (Ok(a), "accepted") => {
                assert_eq!(a.child.session_id, POS_SID, "{what}");
                assert_eq!(held, Ok(true), "{what}");
            }
            (Err(Refusal::Unread(_)), "unread") => assert!(held.is_err(), "{what}"),
            (Err(Refusal::Unlinked(why)), want) => {
                assert_eq!(why, want, "{what}");
                assert_eq!(held, Ok(false), "{what}");
            }
            (got, want) => panic!("{what}: wanted {want}, got {got:?}"),
        }
        let copies = enumerate_all(&mem, None);
        let groups = (
            copies.accepted.len(),
            copies.unlinked.len(),
            copies.unread.len(),
        );
        let want = match want {
            "accepted" => (1, 0, 0),
            "unread" => (0, 0, 1),
            _ => (0, 1, 0),
        };
        assert_eq!(groups, want, "{what}");
    }
}

#[test]
fn membership_a_link_vouches_for_no_other_session_of_that_name() {
    let (key, bytes) = copy_of("child", &note("000000000001"));
    let mut mem = Mem::default();
    mem.put(&key, bytes);
    mem.link("child", "s-x", PointerRead::Bytes(pointer_bytes("s-x")));
    let Err(Refusal::Unlinked(why)) = read_copy(&mem, &key) else {
        panic!("a link for another session let the copy in");
    };
    assert_eq!(why, reasons::POINTER_MISSING);
}

/// Two sessions of one name, the first named by the pointer and the second
/// by its link: both are heard, each judged on its own, and a third that
/// nothing names isn't.
#[test]
fn membership_judges_each_copy_of_a_name_on_its_own() {
    let mut mem = Mem::default();
    for (sid, id) in [
        ("s-1", "000000000001"),
        ("s-2", "000000000002"),
        ("s-2", "000000000003"),
        ("s-3", "000000000004"),
    ] {
        let mut bundle = bundle_of("child", &note(id));
        bundle.position.session_id = sid.into();
        mem.put(&key_of("child", DEC_SID, id), bundle.to_bytes().unwrap());
    }
    mem.holder_pointer("child", "s-1");
    mem.link("child", "s-2", PointerRead::Bytes(pointer_bytes("s-2")));
    let copies = enumerate_all(&mem, None);
    let heard: Vec<&str> = copies
        .accepted
        .iter()
        .map(|i| i.copy.child.session_id.as_str())
        .collect();
    assert_eq!(heard, vec!["s-1", "s-2", "s-2"]);
    assert_eq!(copies.unlinked.len(), 1);
    assert_eq!(copies.unlinked[0].reason, reasons::POINTER_OTHER);
    assert_eq!(mem.pointer_reads.get(), 1);
    assert_eq!(mem.link_reads.get(), 2, "one link read for each holder");

    let second = enumerate_all(&mem, Some("s-2"));
    assert_eq!(second.accepted.len(), 2);
    assert!(second.unlinked.is_empty(), "another session's copy");
    let third = enumerate_all(&mem, Some("s-3"));
    assert!(third.accepted.is_empty());
    assert_eq!(third.unlinked.len(), 1);
}

/// With no pointer, a copy that can't be fetched may still be one a link
/// vouches for, so it isn't waved through as unlinked; one whose bytes are
/// garbage is, as before.
#[test]
fn membership_a_failed_copy_read_under_no_pointer_is_unread() {
    let (key, bytes) = copy_of("child", &note("000000000001"));
    let garbage = key_of("child", DEC_SID, "000000000002");
    let mut mem = Mem::default();
    mem.put(&key, bytes);
    mem.put(&garbage, b"nonsense".to_vec());
    mem.failing.insert(key.clone());
    let copies = enumerate_all(&mem, None);
    assert_eq!(keys(&copies.unread), vec![key.as_str()]);
    assert_eq!(keys(&copies.unlinked), vec![garbage.as_str()]);
    let judge = Judge::new(&mem);
    assert!(judge.holds(&CopyKey::parse(&key).unwrap()).is_err());
    assert_eq!(judge.holds(&CopyKey::parse(&garbage).unwrap()), Ok(false));
}

#[test]
fn membership_a_conflicting_pair_counts_as_open_and_like_bytes_are_one_copy() {
    let q = question("000000000001", "q1");
    let (plain, bytes) = copy_of("child", &q);
    let mut changed = bundle_of("child", &q);
    changed
        .packets
        .insert("000000000001".into(), "other content".into());
    let changed = changed.to_bytes().unwrap();
    let mut mem = Mem::default();
    mem.put(&plain, bytes.clone());
    mem.put(&suffixed_key(&plain, &changed), changed);
    mem.holder_pointer("child", POS_SID);

    let copies = enumerate_all(&mem, None);
    assert!(copies.accepted.is_empty());
    assert_eq!(copies.conflicting.len(), 1);
    let c = &copies.conflicting[0];
    assert_eq!(c.identity, format!("{DEC_SID}/000000000001"));
    assert!(c.question, "a conflicting question counts as open");
    assert_eq!(c.copies.len(), 2);

    // The same bytes at the plain and the suffixed key are one copy.
    let mut mem = Mem::default();
    mem.put(&plain, bytes.clone());
    mem.put(&suffixed_key(&plain, &bytes), bytes);
    mem.holder_pointer("child", POS_SID);
    let copies = enumerate_all(&mem, None);
    assert_eq!(copies.accepted.len(), 1);
    assert!(copies.conflicting.is_empty());
}

#[test]
fn membership_a_child_filter_by_name_reads_no_other_bundle() {
    let mut mem = Mem::default();
    for child in ["cpa", "cpb"] {
        let mut b = note("000000000001");
        b.session.name = child.into();
        let (k, bytes) = copy_of(child, &b);
        mem.put(&k, bytes);
        mem.holder_pointer(child, POS_SID);
    }
    // An invalid key is left out of a filtered listing, unread.
    mem.put(
        &format!("{AREA}/{CP}/bad name/{DEC_SID}/000000000001"),
        b"x".to_vec(),
    );

    let copies = enumerate_all(&mem, Some("cpa"));
    assert_eq!(copies.accepted.len(), 1);
    assert_eq!(copies.accepted[0].copy.child.name, "cpa");
    assert!(copies.invalid.is_empty());
    assert_eq!(mem.pointer_reads.get(), 1);
    let gets = mem.gets.borrow();
    assert!(gets.iter().all(|k| k.contains("/cpa/")), "{gets:?}");
}

#[test]
fn membership_a_child_filter_by_session_id_keeps_the_pointer_holder() {
    let mut mem = Mem::default();
    for (child, sid) in [("cpa", "s-a"), ("cpb", "s-b")] {
        let mut b = note("000000000001");
        b.session.name = child.into();
        let mut bundle = bundle_of(child, &b);
        bundle.position.session_id = sid.into();
        mem.put(
            &key_of(child, DEC_SID, "000000000001"),
            bundle.to_bytes().unwrap(),
        );
        mem.holder_pointer(child, sid);
    }
    let copies = enumerate_all(&mem, Some("s-b"));
    assert_eq!(copies.accepted.len(), 1);
    assert_eq!(copies.accepted[0].copy.child.name, "cpb");
    let nothing = enumerate_all(&mem, Some("s-none"));
    assert!(nothing.accepted.is_empty());
}

#[test]
fn membership_checks_a_carried_envelope_at_its_outer_level_only() {
    let body = note("000000000003");
    let inner_bytes = bundle_of("child", &body).to_bytes().unwrap();
    let inner_level = holder(CP, "middle", "s-mid");
    let carrier = holder(CP, "parent", "s-par");
    let envelope = Envelope::wrap(&inner_bytes, inner_level.clone(), pointer_body("s-x"))
        .unwrap()
        .rewrap(carrier.clone(), pointer_body("s-y"))
        .unwrap()
        .to_bytes()
        .unwrap();
    let key = format!("{AREA}/{CP}/parent/s-par/{CARRIED}/{DEC_SID}/000000000003");
    let mut mem = Mem::default();
    mem.put(&key, envelope.clone());
    mem.holder_pointer("parent", "s-par");

    let a = read_copy(&mem, &key).unwrap();
    assert_eq!(a.kind, Kind::Envelope);
    assert_eq!(a.identity, format!("{DEC_SID}/000000000003"));
    let carried = a.carried.unwrap();
    assert_eq!(carried.carrier, carrier);
    assert_eq!(carried.vouched, vec![inner_level]);
    assert_eq!(a.bundle.position.name, "child");

    // The pointer must name the carrier.
    mem.holder_pointer("parent", POS_SID);
    assert_eq!(
        read_copy(&mem, &key).unwrap_err(),
        Refusal::Unlinked(reasons::POINTER_OTHER.into())
    );

    // A key whose carrier isn't the envelope's outer level.
    let other = format!("{AREA}/{CP}/parent/s-other/{CARRIED}/{DEC_SID}/000000000003");
    mem.put(&other, envelope);
    mem.holder_pointer("parent", "s-other");
    assert_eq!(
        read_copy(&mem, &other).unwrap_err(),
        Refusal::Unreadable(reasons::CARRIER.into())
    );
}

// ===== Open or closed, and the display helpers =====

#[test]
fn membership_judges_a_copied_question_open_and_a_note_not_a_question() {
    let mut mem = Mem::default();
    for body in [question("000000000001", "q1"), note("000000000002")] {
        let (k, b) = copy_of("child", &body);
        mem.put(&k, b);
    }
    mem.holder_pointer("child", POS_SID);
    let copies = enumerate_all(&mem, None);
    let by_id = |id: &str| {
        copies
            .accepted
            .iter()
            .find(|i| i.copy.record.id == id)
            .unwrap()
    };
    let q = by_id("000000000001");
    assert!(q.open);
    assert_eq!(q.standing, Some("open"));
    let n = by_id("000000000002");
    assert!(!n.open);
    assert_eq!(n.standing, None);
}

#[test]
fn membership_a_persons_answer_reads_as_attested() {
    let mut answer = record(
        "child",
        DEC_SID,
        "000000000002",
        "answer",
        json!({"text": "yes"}),
    );
    assert!(
        !is_person_answer(&answer),
        "a check's answer isn't a person's"
    );
    answer.decider = serde_json::from_value(json!({
        "kind": "person",
        "handle": {"value": "dana", "source": "handed"},
        "surface": "terminal",
        "entering": {
            "session": {"value": "w", "source": "observed"},
            "harness": {"value": "", "source": "observed"},
            "anchor": {"value": "", "source": "observed"}
        }
    }))
    .unwrap();
    assert!(is_person_answer(&answer));
    let mut judgment = answer.clone();
    judgment.kind = "judgment".into();
    assert!(!is_person_answer(&judgment));
}

#[test]
fn membership_may_be_missing_only_when_copying_started_late() {
    let mut mem = Mem::default();
    // The record that started the copying: written a moment before its
    // copy, whose bundle carries the first-copy time.
    let (k, b) = copy_of("child", &note("000000000001"));
    mem.put(&k, b);
    mem.holder_pointer("child", POS_SID);
    assert!(enumerate_all(&mem, None).may_be_missing().is_empty());

    // A record from before the first-copy time, copied later. The
    // first-copy time is written once, so its bundle carries the same one.
    let mut late = bundle_of("child", &note("000000000002"));
    late.written_at = "2026-12-05T00:00:01.000Z".into();
    mem.put(
        &key_of("child", DEC_SID, "000000000002"),
        late.to_bytes().unwrap(),
    );
    let missing = enumerate_all(&mem, None).may_be_missing();
    assert_eq!(missing.len(), 1, "{missing:?}");
    let m = &missing[0];
    assert_eq!(m.child, (CP.to_string(), "child".to_string()));
    assert_eq!(m.decider, "child");
    assert_eq!(m.decider_session_id, DEC_SID);
    assert_eq!(m.earliest, "2026-12-04T10:00:00.000Z");
    assert_eq!(m.first_copy_at, "2026-12-04T10:00:01.000Z");
    assert_eq!(
        m.line(),
        "records before 2026-12-04T10:00:01.000Z may be missing"
    );
}

#[test]
fn membership_lists_a_cross_prefix_child_and_shows_the_original_until_it_is_gone() {
    let host = Host::new();
    let sid = host.anchor("child");
    host.anchor("parent");
    let written = store::write(&host.backend, "child", |id| {
        Ok(record(
            "child",
            &sid,
            id,
            "judgment",
            json!({"text": "kept"}),
        ))
    })
    .unwrap();
    let stored = std::fs::read_to_string(key_path(
        &host.local().ctx_path("child"),
        &format!("koto/decisions/{}", written.id),
    ))
    .unwrap();
    let prefix = crate::session::fleet::local_store_prefix(host.local()).unwrap();

    // The child sits at another workspace's prefix; its decider is the
    // session on this host.
    let body: DecisionBody = serde_json::from_str(&stored).unwrap();
    let mut bundle = bundle_of("child", &body);
    bundle.position.prefix = OTHER.into();
    bundle.decider.prefix = prefix.clone();
    bundle.record.body = stored.clone();
    let key = format!("{AREA}/{OTHER}/child/{sid}/{}", written.id);
    let ctx = host.local().ctx_path("parent");
    let path = key_path(&ctx, &key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bundle.to_bytes().unwrap()).unwrap();
    let pointer = key_path(&ctx, &format!("{DISPATCHED_AREA}/{OTHER}/child"));
    std::fs::create_dir_all(pointer.parent().unwrap()).unwrap();
    std::fs::write(&pointer, pointer_bytes(POS_SID)).unwrap();

    let source = LocalSource::new(ctx);
    let copies = enumerate(&source, None, &host.standing()).unwrap();
    assert_eq!(copies.accepted.len(), 1, "{:?}", copies.unlinked);
    let a = &copies.accepted[0].copy;
    assert_eq!(a.child, holder(OTHER, "child", POS_SID));
    assert_eq!(a.identity, format!("{sid}/{}", written.id));

    assert_eq!(original_in(&host.backend, &a.bundle), Some(stored));
    let mut elsewhere = a.bundle.clone();
    elsewhere.decider.prefix = OTHER.into();
    assert_eq!(original_in(&host.backend, &elsewhere), None);
    let mut other_sid = a.bundle.clone();
    other_sid.decider.session_id = "s-not-it".into();
    assert_eq!(original_in(&host.backend, &other_sid), None);

    host.local().cleanup("child").unwrap();
    assert_eq!(original_in(&host.backend, &a.bundle), None);
    let again = read_copy(&source, &key).unwrap();
    assert_eq!(again.identity, a.identity, "the copy outlives the child");
}

#[test]
fn membership_a_symlinked_area_is_refused_and_a_missing_one_is_empty() {
    let tmp = tempfile::TempDir::new().unwrap();
    let ctx = tmp.path().join("ctx");
    let source = LocalSource::new(ctx.clone());
    assert_eq!(source.list().unwrap(), Vec::<String>::new());
    let real = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(ctx.join("koto")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&real, ctx.join("koto").join("children")).unwrap();
        assert!(source.list().is_err());
    }
}

// ===== The bucket =====

#[derive(Default)]
struct Bucket {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    fail_list: bool,
}

impl FleetBucket for Bucket {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        if self.fail_list {
            return Err("the listing timed out".into());
        }
        Ok(self
            .objects
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| Listed {
                key: k.clone(),
                size: v.len() as u64,
            })
            .collect())
    }

    fn fleet_get(&self, key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
        Ok(self.objects.lock().unwrap().get(key).cloned())
    }

    fn fleet_create(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        let mut o = self.objects.lock().unwrap();
        if o.contains_key(key) {
            return Ok(false);
        }
        o.insert(key.into(), bytes.to_vec());
        Ok(true)
    }
}

#[test]
fn membership_the_bucket_source_merges_this_hosts_copies_once_each() {
    let rp = "1111111111111111";
    let bucket = Bucket::default();
    let (both, both_bytes) = copy_of("child", &note("000000000001"));
    let (only_bucket, ob_bytes) = copy_of("child", &note("000000000002"));
    let (only_local, ol_bytes) = copy_of("child", &note("000000000003"));
    {
        let mut o = bucket.objects.lock().unwrap();
        o.insert(format!("{rp}/parent/ctx/{both}"), both_bytes.clone());
        o.insert(format!("{rp}/parent/ctx/{only_bucket}"), ob_bytes);
        o.insert(
            pointer_key(rp, "parent", CP, "child").unwrap(),
            pointer_bytes(POS_SID),
        );
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let ctx = tmp.path().join("ctx");
    for (k, b) in [(&both, b"stale".to_vec()), (&only_local, ol_bytes)] {
        let p = key_path(&ctx, k);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    }

    let source = BucketSource::new(&bucket, rp, "parent", Some(ctx.clone()), REQUEST_WAIT).unwrap();
    let mut listed = source.list().unwrap();
    listed.sort();
    let mut want = vec![both.clone(), only_bucket.clone(), only_local.clone()];
    want.sort();
    assert_eq!(listed, want);
    let both_key = CopyKey::parse(&both).unwrap();
    assert_eq!(
        source.get_copy(&both_key).unwrap(),
        Some(both_bytes),
        "a key both hold is read from the bucket"
    );
    let host = Host::new();
    let copies = enumerate(&source, None, &host.standing()).unwrap();
    assert_eq!(copies.accepted.len(), 3);

    let failing = Bucket {
        fail_list: true,
        ..Bucket::default()
    };
    let source = BucketSource::new(&failing, rp, "parent", None, REQUEST_WAIT).unwrap();
    assert!(source.list().is_err());
    assert!(BucketSource::new(&failing, "nothex", "parent", None, REQUEST_WAIT).is_none());
}
