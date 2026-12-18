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

// ---------------------------------------------------------------------
// Launch values, the launch lease and a caller's record
// ---------------------------------------------------------------------

fn launch_value(mode: Mode, at_time: SystemTime) -> Launch {
    Launch {
        mode,
        by: Setter::Person,
        at: at_time,
        label: "dispatch".into(),
    }
}

fn caller(mode: Mode, origin: Origin, by: Setter, at_time: SystemTime) -> CallerRecord {
    CallerRecord {
        mode,
        origin,
        by,
        at: at_time,
        label: "watcher".into(),
    }
}

fn file_bytes(b: &LocalBackend, id: &str) -> Option<Vec<u8>> {
    std::fs::read(mode_path(b, id)).ok()
}

#[test]
fn session_mode_launch_interactive_reads_lease_until_it_lapses() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let r = launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let a = r.answer;
    assert!(a.interactive);
    assert_eq!(a.because, Because::Lease);
    assert_eq!(
        a.leases,
        vec![Lease {
            holder: "dispatch".into(),
            kind: LeaseKind::Launch,
            expires_at: "2026-12-17T20:15:00.000Z".into(),
        }]
    );
    let record = a.record.unwrap();
    assert_eq!(
        (record.mode, record.origin),
        (Mode::Interactive, Origin::Launch)
    );

    // Past the expiry, on an injected clock, the read answers record and
    // writes nothing.
    let before = file_bytes(&b, "s1");
    let a = read(&b, "s1", at(900));
    assert!(!a.interactive);
    assert_eq!(a.because, Because::Record);
    assert!(a.leases.is_empty());
    assert_eq!(
        a.ended,
        Some(Ended {
            holder: "dispatch".into(),
            kind: LeaseKind::Launch,
            how: EndHow::Expired,
            ended_at: "2026-12-17T20:15:00.000Z".into(),
        })
    );
    assert_eq!(file_bytes(&b, "s1"), before, "a read writes nothing");
}

#[test]
fn session_mode_launch_lease_starts_no_later_than_kotos_clock() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    // A launch time ahead of koto's clock starts the lease at the clock.
    let a = launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(600)),
        at(0),
    )
    .unwrap()
    .answer;
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:15:00.000Z");
}

#[test]
fn session_mode_launch_already_lapsed_records_it_ended() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let a = launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(1200),
    )
    .unwrap()
    .answer;
    assert!(!a.interactive);
    assert_eq!(a.because, Because::Record);
    assert!(a.leases.is_empty());
    let ended = a.ended.unwrap();
    assert_eq!(
        (ended.how, ended.kind),
        (EndHow::Expired, LeaseKind::Launch)
    );
    assert_eq!(ended.ended_at, "2026-12-17T20:15:00.000Z");
    let stored = read_mode_file(&b.session_dir(&anchor::anchor_name("s1")))
        .unwrap()
        .unwrap();
    assert!(stored.leases.is_empty());
    assert_eq!(stored.ended.unwrap().how, EndHow::Expired);
}

#[test]
fn session_mode_launch_auto_takes_no_lease() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let a = launch(&b, &OUT, "s1", &launch_value(Mode::Auto, at(0)), at(0))
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Record);
    assert!(a.leases.is_empty() && a.ended.is_none());
}

#[test]
fn session_mode_a_second_launch_changes_nothing() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    launch(
        &b,
        &OUT,
        "a",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let before = file_bytes(&b, "a");
    let again = launch(&b, &OUT, "a", &launch_value(Mode::Auto, at(5)), at(5)).unwrap();
    assert_eq!(again.answer.record.unwrap().mode, Mode::Interactive);
    assert_eq!(file_bytes(&b, "a"), before);

    // A record on an older anchor of the chain counts as well.
    launch(&b, &OUT, "b", &launch_value(Mode::Auto, at(6)), at(6)).unwrap();
    assert_eq!(
        file_bytes(&b, "b"),
        None,
        "nothing written on the newer anchor"
    );
    assert_eq!(read(&b, "b", at(7)).because, Because::Lease);

    // A hand-set record blocks a launch value too.
    seed(&b, "c", None);
    set(&b, &OUT, "c", Mode::Auto, Setter::Person, "shell", at(0)).unwrap();
    let before = file_bytes(&b, "c");
    launch(
        &b,
        &OUT,
        "c",
        &launch_value(Mode::Interactive, at(1)),
        at(1),
    )
    .unwrap();
    assert_eq!(file_bytes(&b, "c"), before);
}

#[test]
fn session_mode_agent_auto_ends_the_launch_lease() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let a = set(&b, &OUT, "s1", Mode::Auto, Setter::Agent, "done", at(60))
        .unwrap()
        .answer;
    assert!(!a.interactive);
    assert_eq!(a.because, Because::Record);
    assert!(a.leases.is_empty());
    assert_eq!(
        a.ended,
        Some(Ended {
            holder: "dispatch".into(),
            kind: LeaseKind::Launch,
            how: EndHow::AgentAuto,
            ended_at: "2026-12-17T20:01:00.000Z".into(),
        })
    );
    // Long after, the agent's end is still the ended lease.
    assert_eq!(
        read(&b, "s1", at(5000)).ended.unwrap().how,
        EndHow::AgentAuto
    );
}

#[test]
fn session_mode_agent_auto_ends_a_launch_lease_on_an_older_anchor() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    launch(
        &b,
        &OUT,
        "a",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    assert_eq!(read(&b, "b", at(1)).because, Because::Lease);

    let a = set(&b, &OUT, "b", Mode::Auto, Setter::Agent, "done", at(60))
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Record);
    assert!(a.leases.is_empty());
    assert_eq!(a.ended.unwrap().how, EndHow::AgentAuto);
    let older = read_mode_file(&b.session_dir(&anchor::anchor_name("a")))
        .unwrap()
        .unwrap();
    assert!(
        older.leases.is_empty(),
        "the lease left the older anchor's file"
    );
    assert_eq!(older.ended.unwrap().how, EndHow::AgentAuto);
    assert_eq!(
        older.record.unwrap().origin,
        Origin::Launch,
        "its record stays"
    );
}

#[test]
fn session_mode_ending_an_older_lease_waits_for_that_anchors_lock() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    launch(
        &b,
        &OUT,
        "a",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();

    let held = anchor::lock_anchor(&b, &anchor::anchor_name("a")).unwrap();
    let hold = Duration::from_millis(400);
    let release = std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(held);
    });
    let started = std::time::Instant::now();
    set(&b, &OUT, "b", Mode::Auto, Setter::Agent, "done", at(60)).unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "the set went ahead without the older anchor's lock"
    );
    release.join().unwrap();
    assert!(read(&b, "b", at(61)).leases.is_empty());
}

#[test]
fn session_mode_ending_leases_in_one_family_takes_its_lock_once() {
    let (_t, b) = store();
    // `anchor-a` and its successor `anchor-a-s2` share one family lock.
    seed(&b, "a", None);
    launch(
        &b,
        &OUT,
        "a",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let base_dir = base(&b);
    let successor = anchor::successor_name(&anchor::anchor_name("a"), 2);
    std::fs::create_dir_all(base_dir.join(&successor)).unwrap();
    let header = serde_json::json!({
        "schema_version": 1, "workflow": successor, "template_hash": "seed",
        "created_at": "2026-01-01T00:00:00Z", "kind": "anchor",
    });
    let event = serde_json::json!({
        "seq": 1, "timestamp": "2026-01-01T00:00:00.000Z", "type": "anchor_started",
        "payload": {"source": "resume", "harness_session": "a", "opened": "successor",
                    "predecessor": anchor::anchor_name("a"), "reason": "resume"},
    });
    std::fs::write(
        base_dir
            .join(&successor)
            .join(crate::session::state_file_name(&successor)),
        format!("{header}\n{event}\n"),
    )
    .unwrap();
    let link = crate::session::links::link_key(
        crate::session::links::LinkKind::DispatchedBy,
        &anchor::anchor_name("a"),
    );
    let link_path = base_dir.join(&successor).join("ctx").join(link);
    std::fs::create_dir_all(link_path.parent().unwrap()).unwrap();
    std::fs::write(link_path, b"{}").unwrap();
    assert_eq!(anchor_chain::anchor_of(&b, "a").unwrap(), successor);
    assert_eq!(read(&b, "a", at(1)).because, Because::Lease);
    let started = std::time::Instant::now();
    let a = set(&b, &OUT, "a", Mode::Auto, Setter::Agent, "done", at(60))
        .unwrap()
        .answer;
    assert!(
        started.elapsed() < LOCK_WAIT,
        "the family lock was taken twice"
    );
    assert!(a.leases.is_empty());
    assert_eq!(a.ended.unwrap().how, EndHow::AgentAuto);
}

#[test]
fn session_mode_persons_hand_outlasts_the_launch_lease() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    set(
        &b,
        &OUT,
        "s1",
        Mode::Interactive,
        Setter::Person,
        "desk",
        at(1),
    )
    .unwrap();
    let a = read(&b, "s1", at(2000));
    assert!(a.interactive);
    assert_eq!(a.because, Because::Hand);
    // A person's auto during the lease reads auto: the lease never
    // overrides a person's hand-set mode.
    seed(&b, "s2", None);
    launch(
        &b,
        &OUT,
        "s2",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    set(&b, &OUT, "s2", Mode::Auto, Setter::Person, "desk", at(1)).unwrap();
    let a = read(&b, "s2", at(2));
    assert!(!a.interactive);
    assert_eq!(a.because, Because::Hand);
    assert_eq!(a.leases.len(), 1);
}

#[test]
fn session_mode_caller_launch_answers_as_launch_would() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    seed(&b, "s2", None);
    let c = caller(Mode::Interactive, Origin::Launch, Setter::Person, at(0));
    let via_get = get_with_caller(&b, &OUT, "s1", &c, at(0), None)
        .unwrap()
        .answer;
    let mut via_launch = launch(
        &b,
        &OUT,
        "s2",
        &Launch {
            label: "watcher".into(),
            ..launch_value(Mode::Interactive, at(0))
        },
        at(0),
    )
    .unwrap()
    .answer;
    via_launch.runner_id = "s1".into();
    assert_eq!(via_get, via_launch);
    assert_eq!(via_get.because, Because::Lease);
    // The value was recorded: a plain read still sees it.
    assert_eq!(read(&b, "s1", at(1)).because, Because::Lease);
}

#[test]
fn session_mode_caller_values_with_no_anchor_answer_alone() {
    let (t, b) = store();
    let c = caller(Mode::Interactive, Origin::Launch, Setter::Person, at(0));
    let a = get_with_caller(&b, &OUT, "ghost", &c, at(60), None)
        .unwrap()
        .answer;
    assert!(!a.anchored);
    assert_eq!(a.source, "caller");
    assert!(a.interactive);
    assert_eq!(a.because, Because::Lease);
    assert_eq!(a.leases.len(), 1);
    assert_eq!(a.leases[0].kind, LeaseKind::Launch);
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:15:00.000Z");
    assert!(!base(&b).join(anchor::anchor_name("ghost")).exists());
    let written: Vec<_> = walk_files(t.path());
    assert!(written.is_empty(), "wrote {written:?}");

    // Lapsed: answered from the caller's values, ended by expiry.
    let a = get_with_caller(&b, &OUT, "ghost", &c, at(1000), None)
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Record);
    assert_eq!(a.ended.unwrap().how, EndHow::Expired);

    // Without caller values the read still refuses an id with no anchor.
    assert!(matches!(
        get(&b, "ghost", at(0), None),
        Err(ModeError::NoAnchor(_))
    ));
}

fn walk_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk_files(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn session_mode_caller_hand_replaces_only_when_strictly_later_and_not_too_far_ahead() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "shell", at(100)).unwrap();
    let interactive = |t| caller(Mode::Interactive, Origin::Hand, Setter::Person, t);

    for (label, t) in [("same time", at(100)), ("earlier", at(50))] {
        let a = get_with_caller(&b, &OUT, "s1", &interactive(t), at(200), None)
            .unwrap()
            .answer;
        assert_eq!(a.record.unwrap().label, "shell", "{label}");
    }
    // More than 60 seconds ahead of koto's clock: ignored.
    let a = get_with_caller(&b, &OUT, "s1", &interactive(at(261)), at(200), None)
        .unwrap()
        .answer;
    assert_eq!(a.record.unwrap().label, "shell");
    // Later and at most 60 seconds ahead: replaces, keeping its time.
    let a = get_with_caller(&b, &OUT, "s1", &interactive(at(260)), at(200), None)
        .unwrap()
        .answer;
    let record = a.record.unwrap();
    assert_eq!(record.label, "watcher");
    assert_eq!(record.set_at, "2026-12-17T20:04:20.000Z");
    assert!(a.interactive);
    assert_eq!(a.because, Because::Hand);

    // With no record on the chain, a caller's hand record is recorded.
    seed(&b, "s2", None);
    let a = get_with_caller(&b, &OUT, "s2", &interactive(at(10)), at(20), None)
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Hand);
}

#[test]
fn session_mode_caller_agent_auto_ends_the_launch_lease() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let c = caller(Mode::Auto, Origin::Hand, Setter::Agent, at(30));
    let a = get_with_caller(&b, &OUT, "s1", &c, at(40), None)
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Record);
    assert_eq!(a.ended.unwrap().how, EndHow::AgentAuto);
    let c = caller(Mode::Interactive, Origin::Hand, Setter::Agent, at(30));
    assert!(matches!(
        get_with_caller(&b, &OUT, "s1", &c, at(40), None),
        Err(ModeError::InvalidValue(_))
    ));
}

#[test]
fn session_mode_launch_and_caller_values_refused_inside_a_session() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let c = caller(Mode::Interactive, Origin::Launch, Setter::Person, at(0));
    for scope in [
        inside("s1"),
        SessionScope::Inside { own: None },
        SessionScope::Conflict,
    ] {
        let l = launch(
            &b,
            &scope,
            "s1",
            &launch_value(Mode::Interactive, at(0)),
            at(0),
        );
        assert!(matches!(l, Err(ModeError::OtherSession(_))), "{scope:?}");
        let g = get_with_caller(&b, &scope, "s1", &c, at(0), None);
        assert!(matches!(g, Err(ModeError::OtherSession(_))), "{scope:?}");
        let g = get_with_caller(&b, &scope, "ghost", &c, at(0), None);
        assert!(matches!(g, Err(ModeError::OtherSession(_))), "{scope:?}");
    }
    assert!(file_bytes(&b, "s1").is_none());
    let agent = Launch {
        by: Setter::Agent,
        ..launch_value(Mode::Interactive, at(0))
    };
    assert!(matches!(
        launch(&b, &OUT, "s1", &agent, at(0)),
        Err(ModeError::InvalidValue(_))
    ));
    assert!(matches!(
        launch(&b, &OUT, "nope", &launch_value(Mode::Auto, at(0)), at(0)),
        Err(ModeError::NoAnchor(_))
    ));
}

#[test]
fn session_mode_parse_time_reads_rfc3339() {
    let t = |s: &str| parse_time("--at", s).map(iso8601_at);
    assert_eq!(
        t("2026-12-17T20:00:00Z").unwrap(),
        "2026-12-17T20:00:00.000Z"
    );
    assert_eq!(
        t("2026-12-17T20:00:00.123456Z").unwrap(),
        "2026-12-17T20:00:00.123Z"
    );
    assert_eq!(
        t("2026-12-17T22:30:00+02:30").unwrap(),
        "2026-12-17T20:00:00.000Z"
    );
    assert_eq!(
        t("2026-12-17T15:00:00.5-05:00").unwrap(),
        "2026-12-17T20:00:00.500Z"
    );
    for bad in [
        "",
        "2026-12-17",
        "2026-12-17 20:00:00Z",
        "2026-12-17T20:00:00",
        "2026-12-17T20:00:00.Z",
        "2026-13-17T20:00:00Z",
        "2026-12-17T20:00:00+24:00",
        "1970-01-01T00:00:00+01:00",
        "yesterday-at-noonZZZZ",
    ] {
        assert!(
            matches!(t(bad), Err(ModeError::InvalidValue(_))),
            "{bad} parsed"
        );
    }
}

// ---------------------------------------------------------------------
// Program leases and reported activity
// ---------------------------------------------------------------------

fn take(b: &LocalBackend, id: &str, holder: &str, period: u64, now: SystemTime) -> Answer {
    lease(b, &OUT, id, holder, period, now).unwrap().answer
}

fn report(at_time: SystemTime, label: &str) -> ActivityReport {
    ActivityReport {
        at: at_time,
        label: label.into(),
    }
}

#[test]
fn session_mode_program_lease_reads_lease_for_its_period() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let a = take(&b, "s1", "window:main", PROGRAM_LEASE_SECS, at(0));
    assert_eq!((a.interactive, a.because), (true, Because::Lease));
    assert_eq!(
        a.leases,
        vec![Lease {
            holder: "window:main".into(),
            kind: LeaseKind::Program,
            expires_at: "2026-12-17T20:02:00.000Z".into(),
        }]
    );
    assert_eq!(read(&b, "s1", at(119)).because, Because::Lease);

    // Lapsed with nothing running: the read reports it and writes nothing.
    let before = file_bytes(&b, "s1");
    let a = read(&b, "s1", at(120));
    assert_eq!(a.because, Because::NoRecord);
    assert!(a.leases.is_empty());
    assert_eq!(
        a.ended,
        Some(Ended {
            holder: "window:main".into(),
            kind: LeaseKind::Program,
            how: EndHow::Expired,
            ended_at: "2026-12-17T20:02:00.000Z".into(),
        })
    );
    assert_eq!(file_bytes(&b, "s1"), before);
    set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "shell", at(130)).unwrap();
    take(&b, "s1", "window:main", 15, at(140));
    // A person's hand record outranks a live lease.
    assert_eq!(read(&b, "s1", at(141)).because, Because::Hand);
    seed(&b, "s2", None);
    set(&b, &OUT, "s2", Mode::Auto, Setter::Agent, "done", at(0)).unwrap();
    take(&b, "s2", "window:main", 15, at(0));
    let a = read(&b, "s2", at(15));
    assert_eq!(a.because, Because::Record);
    assert_eq!(a.ended.unwrap().kind, LeaseKind::Program);
}

#[test]
fn session_mode_lease_period_bounds() {
    for ok in ["15", "120", "900"] {
        assert!(parse_lease_period(ok).is_ok(), "{ok}");
    }
    for bad in ["14", "901", "1.5", "", "-20", "ten"] {
        assert!(
            matches!(parse_lease_period(bad), Err(ModeError::InvalidValue(_))),
            "{bad}"
        );
    }
    let (_t, b) = store();
    seed(&b, "s1", None);
    for period in [14, 901] {
        assert!(matches!(
            lease(&b, &OUT, "s1", "w", period, at(0)),
            Err(ModeError::InvalidValue(_))
        ));
    }
    assert!(matches!(
        lease(&b, &OUT, "s1", "bad holder", 120, at(0)),
        Err(ModeError::InvalidValue(_))
    ));
    assert!(matches!(
        lease(&b, &OUT, "nope", "w", 120, at(0)),
        Err(ModeError::NoAnchor(_))
    ));
    assert!(file_bytes(&b, "s1").is_none());
    let a = take(&b, "s1", "w", 900, at(0));
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:15:00.000Z");
}

#[test]
fn session_mode_lease_renewal_and_release() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    take(&b, "s1", "w", 60, at(0));
    // Renewed while live: one lease, the new expiry.
    let a = take(&b, "s1", "w", 60, at(30));
    assert_eq!(a.leases.len(), 1);
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:01:30.000Z");
    // Renewed after it expired: one lease again.
    let a = take(&b, "s1", "w", 60, at(500));
    assert_eq!(a.leases.len(), 1);
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:09:20.000Z");
    let ended_before = a.ended.clone();

    // A release ends it at once and isn't recorded as ended.
    let a = release(&b, &OUT, "s1", "w", at(510)).unwrap().answer;
    assert!(a.leases.is_empty());
    assert_eq!(a.ended, ended_before);
    assert_eq!(a.because, Because::NoRecord);
    // Releasing a holder with no live lease changes nothing.
    let before = file_bytes(&b, "s1");
    let a = release(&b, &OUT, "s1", "w", at(520)).unwrap().answer;
    assert!(a.leases.is_empty());
    assert_eq!(file_bytes(&b, "s1"), before);
    release(&b, &OUT, "s1", "never", at(520)).unwrap();
    assert_eq!(file_bytes(&b, "s1"), before);
}

#[test]
fn session_mode_program_and_launch_leases_of_one_name_are_separate() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    launch(
        &b,
        &OUT,
        "s1",
        &launch_value(Mode::Interactive, at(0)),
        at(0),
    )
    .unwrap();
    let a = take(&b, "s1", "dispatch", 60, at(10));
    let kinds: Vec<_> = a
        .leases
        .iter()
        .map(|l| (l.kind, l.holder.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (LeaseKind::Program, "dispatch"),
            (LeaseKind::Launch, "dispatch")
        ]
    );
    let a = release(&b, &OUT, "s1", "dispatch", at(20)).unwrap().answer;
    assert_eq!(a.leases.len(), 1);
    assert_eq!(a.leases[0].kind, LeaseKind::Launch);
    assert_eq!(a.leases[0].expires_at, "2026-12-17T20:15:00.000Z");
    assert_eq!(a.because, Because::Lease);
}

#[test]
fn session_mode_sixteen_live_holders_at_most() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    for i in 0..15 {
        take(&b, "s1", &format!("w{i}"), 900, at(0));
    }
    // One that will lapse: it counts while live, not after.
    take(&b, "s1", "short", 15, at(0));
    let before = file_bytes(&b, "s1");
    assert!(matches!(
        lease(&b, &OUT, "s1", "extra", 120, at(10)),
        Err(ModeError::InvalidValue(_))
    ));
    assert_eq!(file_bytes(&b, "s1"), before);
    // A renewal by a holder already counted is still taken.
    assert_eq!(take(&b, "s1", "w0", 900, at(10)).leases.len(), 16);
    // Once one has expired, a new holder fits.
    assert_eq!(take(&b, "s1", "extra", 120, at(20)).leases.len(), 16);
    assert!(matches!(
        lease(&b, &OUT, "s1", "more", 120, at(20)),
        Err(ModeError::InvalidValue(_))
    ));
}

#[test]
fn session_mode_agent_auto_leaves_program_leases_and_activity() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    take(&b, "s1", "window:main", 120, at(0));
    let a = set(&b, &OUT, "s1", Mode::Auto, Setter::Agent, "done", at(10))
        .unwrap()
        .answer;
    assert_eq!((a.interactive, a.because), (true, Because::Lease));
    assert_eq!(a.leases[0].kind, LeaseKind::Program);
    assert!(a.ended.is_none());

    seed(&b, "s2", None);
    report_activity(&b, &OUT, "s2", &report(at(0), "tty"), at(0)).unwrap();
    let a = set(&b, &OUT, "s2", Mode::Auto, Setter::Agent, "done", at(10))
        .unwrap()
        .answer;
    assert_eq!((a.interactive, a.because), (true, Because::Activity));
}

#[test]
fn session_mode_activity_keeps_the_latest_report() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let act = |t, label, now| {
        report_activity(&b, &OUT, "s1", &report(t, label), now)
            .unwrap()
            .answer
    };
    let a = act(at(100), "first", at(100));
    assert_eq!((a.interactive, a.because), (true, Because::Activity));
    assert_eq!(
        a.activity,
        Some(Activity {
            at: "2026-12-17T20:01:40.000Z".into(),
            label: "first".into(),
        })
    );
    // Older, the same time, and more than 60 seconds ahead: ignored.
    let before = file_bytes(&b, "s1");
    for (t, label) in [(at(50), "older"), (at(100), "same"), (at(261), "ahead")] {
        let a = act(t, label, at(200));
        assert_eq!(a.activity.unwrap().label, "first", "{label}");
    }
    assert_eq!(file_bytes(&b, "s1"), before);
    // Later and at most 60 seconds ahead: kept.
    let a = act(at(260), "later", at(200));
    assert_eq!(a.activity.unwrap().at, "2026-12-17T20:04:20.000Z");

    // The window: 900 seconds, or the reader's.
    set(&b, &OUT, "s1", Mode::Auto, Setter::Agent, "done", at(300)).unwrap();
    assert_eq!(read(&b, "s1", at(1159)).because, Because::Activity);
    assert_eq!(read(&b, "s1", at(1160)).because, Because::Record);
    let a = get(&b, "s1", at(400), Some(100)).unwrap().answer;
    assert_eq!(a.because, Because::Record);

    // A person's hand record and a live lease outrank it.
    take(&b, "s1", "w", 120, at(400));
    assert_eq!(read(&b, "s1", at(401)).because, Because::Lease);
    set(&b, &OUT, "s1", Mode::Auto, Setter::Person, "shell", at(402)).unwrap();
    let a = read(&b, "s1", at(403));
    assert_eq!((a.interactive, a.because), (false, Because::Hand));
}

#[test]
fn session_mode_activity_is_compared_along_the_chain() {
    let (_t, b) = store();
    seed(&b, "a", None);
    report_activity(&b, &OUT, "a", &report(at(100), "old-anchor"), at(100)).unwrap();
    seed(&b, "b", Some("a"));
    // Older than the chain's: ignored, so the nearer anchor doesn't hide it.
    let a = report_activity(&b, &OUT, "b", &report(at(50), "stale"), at(110))
        .unwrap()
        .answer;
    assert_eq!(a.activity.unwrap().label, "old-anchor");
    let a = report_activity(&b, &OUT, "b", &report(at(120), "new"), at(120))
        .unwrap()
        .answer;
    assert_eq!(a.activity.unwrap().label, "new");
}

#[test]
fn session_mode_caller_activity_on_a_read() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    set(&b, &OUT, "s1", Mode::Auto, Setter::Agent, "done", at(0)).unwrap();
    let alone = CallerValues {
        record: None,
        activity: Some(report(at(10), "watcher")),
    };
    let a = get_with_caller(&b, &OUT, "s1", alone.clone(), at(20), None)
        .unwrap()
        .answer;
    assert_eq!((a.interactive, a.because), (true, Because::Activity));
    // Recorded: a plain read sees it.
    assert_eq!(read(&b, "s1", at(30)).activity.unwrap().label, "watcher");
    // Applied as activity would: an older one is ignored.
    let older = CallerValues {
        record: None,
        activity: Some(report(at(5), "older")),
    };
    let a = get_with_caller(&b, &OUT, "s1", older, at(40), None)
        .unwrap()
        .answer;
    assert_eq!(a.activity.unwrap().label, "watcher");

    // Beside a record.
    seed(&b, "s2", None);
    let both = CallerValues {
        record: Some(caller(Mode::Auto, Origin::Hand, Setter::Agent, at(0))),
        activity: Some(report(at(10), "watcher")),
    };
    let a = get_with_caller(&b, &OUT, "s2", both.clone(), at(20), None)
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Activity);
    assert_eq!(a.record.unwrap().set_by, Setter::Agent);

    // No anchor: the caller-only answer carries the activity, nothing written.
    let a = get_with_caller(&b, &OUT, "ghost", alone, at(20), None)
        .unwrap()
        .answer;
    assert!(!a.anchored);
    assert_eq!(a.because, Because::Activity);
    let a = get_with_caller(&b, &OUT, "ghost", both, at(2000), None)
        .unwrap()
        .answer;
    assert_eq!(a.because, Because::Record);
    assert!(a.activity.is_some());
    assert!(!base(&b).join(anchor::anchor_name("ghost")).exists());

    let bad = CallerValues {
        record: None,
        activity: Some(report(at(10), "bad label")),
    };
    assert!(matches!(
        get_with_caller(&b, &OUT, "s1", bad, at(20), None),
        Err(ModeError::InvalidValue(_))
    ));
}

#[test]
fn session_mode_presence_writes_refused_inside_a_session() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let values = CallerValues {
        record: None,
        activity: Some(report(at(0), "watcher")),
    };
    for scope in [
        inside("s1"),
        SessionScope::Inside { own: None },
        SessionScope::Conflict,
    ] {
        assert!(
            matches!(
                lease(&b, &scope, "s1", "w", 120, at(0)),
                Err(ModeError::OtherSession(_))
            ),
            "{scope:?}"
        );
        assert!(matches!(
            release(&b, &scope, "s1", "w", at(0)),
            Err(ModeError::OtherSession(_))
        ));
        assert!(matches!(
            report_activity(&b, &scope, "s1", &report(at(0), "tty"), at(0)),
            Err(ModeError::OtherSession(_))
        ));
        assert!(matches!(
            get_with_caller(&b, &scope, "s1", values.clone(), at(0), None),
            Err(ModeError::OtherSession(_))
        ));
    }
    assert!(file_bytes(&b, "s1").is_none());
}

/// A projects root holding a transcript for session `id` whose last line is
/// `last`, set as this thread's transcript root while the guard lives.
struct Transcript {
    _tmp: tempfile::TempDir,
}

impl Transcript {
    fn new(id: &str, last: serde_json::Value) -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("-project");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), format!("{last}\n")).unwrap();
        crate::session::person_turn::set_transcripts_root_for_test(Some(tmp.path()));
        Transcript { _tmp: tmp }
    }
}

impl Drop for Transcript {
    fn drop(&mut self) {
        crate::session::person_turn::set_transcripts_root_for_test(None);
    }
}

/// A person's typed input in session `id` at `when`.
fn typed_input(id: &str, when: SystemTime) -> serde_json::Value {
    serde_json::json!({
        "type": "user", "isSidechain": false, "sessionId": id,
        "timestamp": iso8601_at(when), "turnOrigin": "human",
        "origin": {"kind": "human"}, "promptSource": "typed",
        "message": {"role": "user", "content": "set my session interactive"},
    })
}

#[test]
fn session_mode_person_set_inside_needs_the_persons_turn() {
    let (_t, b) = store();
    seed(&b, "a", None);
    seed(&b, "b", Some("a"));
    let me = inside("b");

    // The latest input is the person's, fresh: accepted, read as hand.
    let _t1 = Transcript::new("b", typed_input("b", at(0)));
    let r = set(
        &b,
        &me,
        "b",
        Mode::Interactive,
        Setter::Person,
        "tty",
        at(30),
    )
    .unwrap();
    assert!(r.answer.interactive);
    assert_eq!(r.answer.because, Because::Hand);
    assert_eq!(r.answer.record.as_ref().unwrap().set_by, Setter::Person);
    // An older id on the session's own chain too.
    set(&b, &me, "a", Mode::Auto, Setter::Person, "tty", at(30)).unwrap();
    drop(_t1);

    // Refused: the mode file is left byte for byte.
    let before = std::fs::read(mode_path(&b, "b")).unwrap();
    let notification = serde_json::json!({
        "type": "user", "isSidechain": false, "sessionId": "b",
        "timestamp": iso8601_at(at(100)), "turnOrigin": "task_notification",
        "origin": {"kind": "task-notification"}, "promptSource": "system",
        "message": {"role": "user", "content": "done"},
    });
    for (last, now) in [
        (notification, at(110)),
        (typed_input("b", at(0)), at(601)),
        (typed_input("a", at(100)), at(110)),
    ] {
        let _t2 = Transcript::new("b", last);
        let e = set(&b, &me, "b", Mode::Interactive, Setter::Person, "tty", now).unwrap_err();
        assert_eq!(e.code(), "person_turn_required");
        assert_eq!(std::fs::read(mode_path(&b, "b")).unwrap(), before);
        // An agent's auto on its own chain is never refused.
        set(&b, &me, "b", Mode::Auto, Setter::Agent, "x", now).unwrap();
        std::fs::write(mode_path(&b, "b"), &before).unwrap();
    }
    // No transcript at all.
    let e = set(
        &b,
        &me,
        "b",
        Mode::Interactive,
        Setter::Person,
        "tty",
        at(0),
    )
    .unwrap_err();
    assert_eq!(e.code(), "person_turn_required");
}

#[test]
fn session_mode_person_set_off_chain_is_judged_before_the_transcript() {
    let (_t, b) = store();
    seed(&b, "b", None);
    seed(&b, "other", None);
    let _t1 = Transcript::new("b", typed_input("b", at(0)));
    let e = set(
        &b,
        &inside("b"),
        "other",
        Mode::Interactive,
        Setter::Person,
        "tty",
        at(10),
    )
    .unwrap_err();
    assert_eq!(e.code(), "other_session");
    assert!(!mode_path(&b, "other").exists());
}

#[test]
fn session_mode_presence_writes_ignore_the_persons_turn() {
    let (_t, b) = store();
    seed(&b, "s1", None);
    let _t1 = Transcript::new("s1", typed_input("s1", at(0)));
    let me = inside("s1");
    assert!(matches!(
        lease(&b, &me, "s1", "w", 120, at(1)),
        Err(ModeError::OtherSession(_))
    ));
    assert!(matches!(
        release(&b, &me, "s1", "w", at(1)),
        Err(ModeError::OtherSession(_))
    ));
    assert!(matches!(
        report_activity(&b, &me, "s1", &report(at(0), "tty"), at(1)),
        Err(ModeError::OtherSession(_))
    ));
    let launch_value = Launch {
        mode: Mode::Interactive,
        by: Setter::Person,
        at: at(0),
        label: "dispatch".into(),
    };
    assert!(matches!(
        launch(&b, &me, "s1", &launch_value, at(1)),
        Err(ModeError::OtherSession(_))
    ));
    assert!(file_bytes(&b, "s1").is_none());
}
