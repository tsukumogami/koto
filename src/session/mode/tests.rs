//! Tests for the mode record, the chain walk and the read rule, on anchors
//! seeded in a scratch local store with an injected clock.

use super::*;
use crate::session::anchor_chain::{seed_anchor, MAX_CHAIN};
use crate::session::local::LocalBackend;

fn store() -> (tempfile::TempDir, LocalBackend) {
    let tmp = tempfile::TempDir::new().unwrap();
    let b = LocalBackend::with_base_dir(tmp.path().join("sessions"));
    (tmp, b)
}

fn base(b: &LocalBackend) -> std::path::PathBuf {
    b.session_dir("x").parent().unwrap().to_path_buf()
}

fn seed(b: &LocalBackend, id: &str, pred: Option<&str>) {
    seed_anchor(&base(b), id, pred.map(anchor::anchor_name).as_deref()).unwrap();
}

/// 2026-12-17T20:00:00Z plus `secs`.
fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_537_600 + secs)
}

const OUT: SessionScope = SessionScope::Outside;

fn inside(own: &str) -> SessionScope {
    SessionScope::Inside {
        own: Some(own.to_string()),
    }
}

fn read(b: &LocalBackend, id: &str, now: SystemTime) -> Answer {
    get(b, id, now, None).unwrap().answer
}

fn mode_path(b: &LocalBackend, id: &str) -> std::path::PathBuf {
    anchor::anchor_key_path(b, &anchor::anchor_name(id), MODE_KEY)
}

#[test]
fn session_mode_no_record_reads_interactive() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let a = read(&b, "s1", at(0));
    let json = serde_json::to_value(&a).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "v": 1, "runner_id": "s1", "anchored": true, "source": "koto",
            "read_at": "2026-12-17T20:00:00.000Z", "interactive": true,
            "because": "no-record", "record": null, "leases": [], "ended": null,
            "agent_switch": null, "activity": null,
        })
    );
    assert!(!mode_path(&b, "s1").exists(), "a read writes nothing");
}

#[test]
fn session_mode_persons_auto_reads_hand() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let r = set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "shell", at(0)).unwrap();
    assert!(!r.answer.interactive);
    assert_eq!(r.answer.because, Because::Hand);
    let a = read(&b, "s1", at(5));
    assert_eq!(a.because, Because::Hand);
    assert_eq!(
        a.record,
        Some(Record {
            mode: Mode::Auto,
            origin: Origin::Hand,
            set_by: Setter::Person,
            label: "shell".into(),
            set_at: "2026-12-17T20:00:00.000Z".into(),
        })
    );
}

#[test]
fn session_mode_follows_the_chain_and_a_newer_set_wins() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    set(&b, &OUT, "a", Mode::Auto, Setter::Person, "shell", at(0)).unwrap();
    let under_b = read(&b, "b", at(1));
    assert_eq!(under_b.because, Because::Hand);
    assert_eq!(under_b.record, read(&b, "a", at(1)).record);

    set(
        &b,
        &OUT,
        "b",
        Mode::Interactive,
        Setter::Person,
        "desk",
        at(2),
    )
    .unwrap();
    let under_b = read(&b, "b", at(3));
    assert!(under_b.interactive);
    assert_eq!(under_b.record.unwrap().label, "desk");
    // The older id still reads its own record.
    assert!(!read(&b, "a", at(3)).interactive);
}

#[test]
fn session_mode_agent_auto_beside_a_persons_record() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    set(
        &b,
        &OUT,
        "a",
        Mode::Interactive,
        Setter::Person,
        "shell",
        at(0),
    )
    .unwrap();
    let r = set(
        &b,
        &OUT,
        "b",
        Mode::Auto,
        Setter::Agent,
        "agent:done",
        at(10),
    )
    .unwrap();
    let a = r.answer;
    assert!(a.interactive);
    assert_eq!(a.because, Because::Hand);
    assert_eq!(a.record.as_ref().unwrap().set_by, Setter::Person);
    assert_eq!(
        a.agent_switch,
        Some(AgentSwitch {
            label: "agent:done".into(),
            set_at: "2026-12-17T20:00:10.000Z".into(),
        })
    );
    // A person's later set clears the switch.
    let a = set(&b, &OUT, "b", Mode::Auto, Setter::Person, "shell", at(20))
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Hand);
    assert!(!a.interactive);
    assert_eq!(a.agent_switch, None);
}

#[test]
fn session_mode_agent_auto_with_no_persons_record_reads_record() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let a = set(&b, &OUT, "s1", Mode::Auto, Setter::Agent, "agent", at(0))
        .unwrap()
        .answer;
    assert!(!a.interactive);
    assert_eq!(a.because, Because::Record);
    assert_eq!(a.agent_switch, None);
}

#[test]
fn session_mode_refusals_change_nothing() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "shell", at(0)).unwrap();
    let before = std::fs::read(mode_path(&b, "s1")).unwrap();
    for label in ["", "a b", &"x".repeat(65), "é"] {
        let e = set(&b, &OUT, "s1", Mode::Auto, Setter::Person, label, at(1)).unwrap_err();
        assert_eq!(e.code(), "invalid_value", "{label:?}");
    }
    let e = set(&b, &OUT, "s1", Mode::Interactive, Setter::Agent, "a", at(1)).unwrap_err();
    assert_eq!(e.code(), "invalid_value");
    assert_eq!(Mode::parse("manual").unwrap_err().code(), "invalid_value");
    assert_eq!(Setter::parse("robot").unwrap_err().code(), "invalid_value");
    assert_eq!(parse_window("0").unwrap_err().code(), "invalid_value");
    assert_eq!(parse_window("86401").unwrap_err().code(), "invalid_value");
    assert_eq!(parse_window("1.5").unwrap_err().code(), "invalid_value");
    let e = set(&b, &OUT, "nope", Mode::Auto, Setter::Person, "a", at(1)).unwrap_err();
    assert_eq!((e.code(), e.exit_code()), ("no_anchor", 2));
    assert_eq!(std::fs::read(mode_path(&b, "s1")).unwrap(), before);
}

#[test]
fn session_mode_inside_a_session() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    seed(&b, "other", None);
    let me = inside("b");
    let e = set(&b, &me, "other", Mode::Auto, Setter::Agent, "x", at(0)).unwrap_err();
    assert_eq!(e.code(), "other_session");
    let e = set(&b, &me, "b", Mode::Auto, Setter::Person, "x", at(0)).unwrap_err();
    assert_eq!(e.code(), "person_turn_required");
    // An agent may hand its own chain back to auto, older ids included.
    set(&b, &me, "b", Mode::Auto, Setter::Agent, "x", at(0)).unwrap();
    set(&b, &me, "a", Mode::Auto, Setter::Agent, "x", at(0)).unwrap();
    let e = set(
        &b,
        &SessionScope::Conflict,
        "b",
        Mode::Auto,
        Setter::Agent,
        "x",
        at(0),
    )
    .unwrap_err();
    assert_eq!(e.code(), "other_session");
    // Inside a session, an id off its chain is other_session whether or not
    // it exists, and a conflict refuses every set.
    let e = set(&b, &me, "nope", Mode::Auto, Setter::Agent, "x", at(0)).unwrap_err();
    assert_eq!(e.code(), "other_session");
    let e = set(
        &b,
        &SessionScope::Conflict,
        "nope",
        Mode::Auto,
        Setter::Agent,
        "x",
        at(0),
    )
    .unwrap_err();
    assert_eq!(e.code(), "other_session");
    // An own id with no anchor holds no chain.
    let e = set(
        &b,
        &inside("ghost"),
        "b",
        Mode::Auto,
        Setter::Agent,
        "x",
        at(0),
    )
    .unwrap_err();
    assert_eq!(e.code(), "other_session");
    assert!(!mode_path(&b, "other").exists());
}

#[test]
fn session_mode_scope_from_the_environment() {
    use crate::host_env::session_scope_from as scope;
    let id = "4a6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
    assert_eq!(scope(None, None), SessionScope::Outside);
    assert_eq!(scope(Some("not an id"), None), SessionScope::Outside);
    assert_eq!(scope(Some(id), None), inside(id));
    assert_eq!(scope(None, Some("anchor-x-s2")), inside("x"));
    assert_eq!(scope(Some(id), Some(&format!("anchor-{id}"))), inside(id));
    assert_eq!(scope(Some(id), Some("anchor-y")), SessionScope::Conflict);
    assert_eq!(
        scope(None, Some("garbage")),
        SessionScope::Inside { own: None }
    );
}

#[test]
fn session_mode_unreadable_files() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let path = mode_path(&b, "s1");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let big = format!(
        "{{\"v\":1,\"pad\":\"{}\"}}",
        "x".repeat(MAX_MODE_FILE_BYTES as usize)
    );
    for body in ["{\"v\":1", "{\"v\":2}", "[]", big.as_str()] {
        std::fs::write(&path, body).unwrap();
        let e = get(&b, "s1", at(0), None).unwrap_err();
        assert_eq!((e.code(), e.exit_code()), ("store_unreadable", 3));
        let e = set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "a", at(0)).unwrap_err();
        assert_eq!(e.code(), "store_unreadable");
    }
    std::fs::write(&path, "{\"v\":1}").unwrap();
    assert_eq!(read(&b, "s1", at(0)).because, Because::NoRecord);
}

#[test]
fn session_mode_chain_bound() {
    let (_t, b) = store();
    seed(&b, "c0", None);
    for i in 1..=MAX_CHAIN {
        seed(&b, &format!("c{i}"), Some(&format!("c{}", i - 1)));
    }
    // c255 heads a chain of exactly 256 anchors.
    let r = get(&b, &format!("c{}", MAX_CHAIN - 1), at(0), None).unwrap();
    assert_eq!(r.anchors_opened, MAX_CHAIN);
    let e = get(&b, &format!("c{MAX_CHAIN}"), at(0), None).unwrap_err();
    assert_eq!(e.code(), "store_unreadable");
}

#[test]
fn session_mode_walk_opens_only_the_chain() {
    let (_t, b) = store();
    for i in 0..50 {
        seed(&b, &format!("noise{i}"), None);
    }
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    seed(&b, "c", Some("b"));
    assert_eq!(get(&b, "c", at(0), None).unwrap().anchors_opened, 3);
}

#[test]
fn session_mode_read_rule_over_leases_and_activity() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    let write = |id: &str, file: ModeFile| {
        let bytes = serde_json::to_vec(&file).unwrap();
        anchor::write_anchor_key(&b, &anchor::anchor_name(id), MODE_KEY, &bytes).unwrap();
    };
    let ts = |s: u64| iso8601_at(at(s));
    write(
        "a",
        ModeFile {
            v: 1,
            leases: vec![
                Lease {
                    holder: "w2".into(),
                    kind: LeaseKind::Program,
                    expires_at: ts(100),
                },
                Lease {
                    holder: "gone".into(),
                    kind: LeaseKind::Launch,
                    expires_at: ts(5),
                },
            ],
            activity: Some(Activity {
                at: ts(0),
                label: "old".into(),
            }),
            ..ModeFile::default()
        },
    );
    write(
        "b",
        ModeFile {
            v: 1,
            record: Some(Record {
                mode: Mode::Auto,
                origin: Origin::Hand,
                set_by: Setter::Agent,
                label: "agent".into(),
                set_at: ts(0),
            }),
            leases: vec![Lease {
                holder: "w1".into(),
                kind: LeaseKind::Program,
                expires_at: ts(100),
            }],
            ..ModeFile::default()
        },
    );
    let a = read(&b, "b", at(10));
    assert_eq!(a.because, Because::Lease);
    let holders: Vec<_> = a.leases.iter().map(|l| l.holder.as_str()).collect();
    assert_eq!(holders, ["w1", "w2"]);
    let ended = a.ended.unwrap();
    assert_eq!(
        (ended.holder.as_str(), ended.how),
        ("gone", EndHow::Expired)
    );
    // The leases lapse; activity from the older anchor is still recent.
    let a = read(&b, "b", at(200));
    assert_eq!((a.interactive, a.because), (true, Because::Activity));
    assert_eq!(a.activity.unwrap().label, "old");
    // Outside the window, the agent's record decides.
    let a = get(&b, "b", at(200), Some(100)).unwrap().answer;
    assert_eq!((a.interactive, a.because), (false, Because::Record));
}

#[test]
fn session_mode_racing_sets_leave_one_whole_record() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let b = std::sync::Arc::new(b);
    for round in 0..20 {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [("left", Mode::Auto), ("right", Mode::Interactive)]
            .into_iter()
            .map(|(label, mode)| {
                let (b, barrier) = (b.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    set(&*b, &OUT, "s1", mode, Setter::Person, label, at(round)).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let r = read(&b, "s1", at(round)).record.unwrap();
        let expect = if r.label == "left" {
            Mode::Auto
        } else {
            assert_eq!(r.label, "right");
            Mode::Interactive
        };
        assert_eq!(r.mode, expect);
    }
}

#[test]
fn session_mode_waits_for_the_lock_then_gives_up() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let _held = anchor::lock_anchor(&b, &anchor::anchor_name("s1")).unwrap();
    // A shorter wait than a write's, so the test stays quick.
    let lock =
        anchor::lock_anchor_within(&b, &anchor::anchor_name("s1"), Duration::from_millis(100))
            .unwrap();
    assert!(lock.is_none());
}

#[test]
fn session_mode_file_is_left_out_of_an_import() {
    assert!(crate::session::import_links::dropped_on_import(MODE_KEY));
}
