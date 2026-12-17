//! The fleet tree kept whole: workflows reached through their anchor's
//! holds pointers, children pointers whose write failed left owed and
//! written by the next command, the one-time migration of anchors made
//! before the pointers existed, and the deadlines that keep a stalled part
//! of the tree from holding up the rest.
//!
//! Every test runs scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`; see `support/fleet_home.rs`. The deadline tests
//! wait out the real 3 s, 10 s and 20 s deadlines.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::Value;

const STALLED: Duration = Duration::from_secs(60);

fn owed_mark(home: &Home, anchor: &str) -> PathBuf {
    home.home.join(".koto/fleet/owed").join(anchor)
}

/// The migration marker of `home`'s workspace.
fn migrated_marker(home: &Home) -> PathBuf {
    home.home
        .join(".koto/fleet/migrated-v1")
        .join(workspace_prefix(&home.ws))
}

/// A second workspace on `home`'s machine, sharing its `HOME` and cache.
fn second_workspace(home: &Home, s3: &FakeS3) -> Home {
    let other = Home::new(s3, &home.machine);
    Home {
        home: home.home.clone(),
        cache: home.cache.clone(),
        ..other
    }
}

/// A pointer body for a child on `machine`.
fn pointer_body(machine: &str) -> Vec<u8> {
    serde_json::json!({
        "v": 1, "holder_session_id": "sid", "machine": machine,
        "at": "2026-12-01T00:00:00Z",
    })
    .to_string()
    .into_bytes()
}

/// The pointer `child` on `b` owes `top` on `a`.
fn child_pointer(p: &Pair) -> String {
    pointer_key(
        &workspace_prefix(&p.a.ws),
        &p.top,
        &workspace_prefix(&p.b.ws),
        &p.child,
    )
}

/// Every unread entry names its machine, part and reason.
fn assert_unread_complete(read: &Value) {
    for u in unread(read) {
        for field in ["machine", "part", "reason"] {
            let v = u[field].as_str().unwrap_or("");
            assert!(!v.is_empty(), "{field} empty in {u}");
        }
    }
}

fn find_unread<'r>(read: &'r Value, part: &str) -> &'r Value {
    unread(read)
        .iter()
        .find(|u| u["part"] == part)
        .unwrap_or_else(|| panic!("{part} isn't named unread: {read}"))
}

/// A on home A; on home B, B dispatched by A with its children pointer
/// failing to write, so it is owed.
fn owed_pair() -> (Pair, String) {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let child = "anchor-child".to_string();
    let key = pointer_key(
        &workspace_prefix(&a.ws),
        &top,
        &workspace_prefix(&b.ws),
        &child,
    );
    s3.fail("PUT", &key, 503);
    assert_eq!(b.child_of("child", &top, &a, &s3), child);
    let p = Pair {
        s3,
        a,
        b,
        top,
        child,
    };
    (p, key)
}

/// Raise `question` to the owner in `session`, citing the undecided
/// attempt `basis` and carrying a shaped packet.
fn raise_out(home: &Home, session: &str, question: &str, basis: &str) -> fleet_home::Out {
    home.run(&[
        "decisions",
        "record",
        session,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        &format!("question={question}"),
        "--subject",
        &format!("text={question}?"),
        "--subject",
        "recipient=person:owner",
        "--subject",
        &fleet_home::packet_subject(question),
        "--basis",
        basis,
        "--by",
        "session",
    ])
}

// ---- pointers per anchor ----

#[test]
fn starting_a_workflow_writes_no_dispatched_pointer_for_it() {
    let p = pair();
    p.b.held("wf", &p.child);
    let dispatched: Vec<String> =
        p.s3.keys()
            .into_iter()
            .filter(|k| k.contains("/ctx/koto/dispatched/"))
            .collect();
    assert_eq!(dispatched, vec![child_pointer(&p)]);
}

#[test]
fn a_question_in_a_workflow_held_on_another_home_is_listed_from_the_dispatcher() {
    let p = pair();
    p.b.held("wf", &p.child);
    let id = p.b.ask("wf", "in-wf", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert!(unread(&read).is_empty(), "{read}");
    let item = &read["items"][0];
    assert_eq!(item["raised_by"], "wf");
    assert_eq!(item["machine"], "machine-b");
}

#[test]
fn a_new_workflow_under_the_same_anchor_leaves_its_pointer_alone() {
    let p = pair();
    p.b.held("wf-1", &p.child);
    let before = p.s3.object(&child_pointer(&p)).unwrap();
    p.b.held("wf-2", &p.child);
    let id = p.b.ask("wf-2", "in-wf-2", "person:owner");
    assert_eq!(p.s3.object(&child_pointer(&p)).unwrap(), before);
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
}

#[test]
fn a_holds_pointer_written_by_a_different_holder_is_ignored() {
    let p = pair();
    p.b.held("wf", &p.child);
    p.b.ask("wf", "in-wf", "person:owner");
    let bp = workspace_prefix(&p.b.ws);
    let holds = format!("{bp}/{}/ctx/koto/holds/{bp}/wf", p.child);
    assert!(p.s3.object(&holds).is_some(), "{:?}", p.s3.keys());
    p.s3.put(
        &holds,
        br#"{"v":1,"holder_session_id":"someone-else","at":"2026-12-01T00:00:00Z"}"#,
    );
    let read = p.a.fleet_read(&p.top);
    assert!(identities(&read).is_empty(), "{read}");
}

#[test]
fn a_pointer_under_an_earlier_dispatcher_is_not_followed() {
    let p = pair();
    p.b.ask(&p.child, "which-way", "person:owner");
    // An earlier dispatcher still holding a pointer to the child, whose
    // record now names `top`.
    let earlier = p.a.anchor("earlier", &[]);
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let body = p.s3.object(&child_pointer(&p)).unwrap();
    p.s3.put(&pointer_key(&ap, &earlier, &bp, &p.child), &body);
    let read = p.a.fleet_read(&earlier);
    assert!(identities(&read).is_empty(), "{read}");
    assert_eq!(identities(&p.a.fleet_read(&p.top)).len(), 1);
}

// ---- owed writes ----

#[test]
fn a_failed_pointer_write_leaves_the_pointer_owed() {
    let (p, key) = owed_pair();
    assert!(p.s3.object(&key).is_none());
    let mark: Value =
        serde_json::from_slice(&std::fs::read(owed_mark(&p.b, &p.child)).unwrap()).unwrap();
    assert_eq!(mark["anchor"], p.child.as_str());
    assert_eq!(mark["key"], key.as_str());
}

#[test]
fn an_owed_pointer_refuses_a_raise_and_a_pass_up_while_the_bucket_answers() {
    let (p, key) = owed_pair();
    let basis = p.b.attempt(&p.child, "which-way", None);
    let out = raise_out(&p.b, &p.child, "which-way", &basis);
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    let all = format!("{}{}", out.stdout, out.stderr);
    assert!(all.contains("pointer_owed"), "{all}");
    assert!(all.contains(&key), "{all}");
    assert!(all.contains("next koto command"), "{all}");

    let pass = p.b.run(&[
        "decisions",
        "readdress",
        &p.child,
        "000000000001",
        "--in",
        &p.child,
        "--to",
        "person:owner",
        "--by",
        "session",
    ]);
    assert_eq!(pass.code, Some(2), "{}\n{}", pass.stdout, pass.stderr);
    let all = format!("{}{}", pass.stdout, pass.stderr);
    assert!(all.contains("pointer_owed"), "{all}");

    // Nothing was written: the first raise that goes ahead takes the id
    // after its attempt's.
    p.s3.clear_faults();
    p.b.run(&["status", &p.child]);
    let out = raise_out(&p.b, &p.child, "which-way", &basis);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let id = out.json()["id"].as_str().unwrap().to_string();
    assert!(id.ends_with("000000000002"), "{id}");
}

#[test]
fn an_owed_pointer_does_not_refuse_a_raise_when_the_bucket_is_unreachable() {
    let (p, key) = owed_pair();
    // The owed pointer's own key doesn't answer: the raise goes ahead.
    p.s3.fail("GET", &key, 503);
    let basis = p.b.attempt(&p.child, "which-way", None);
    let out = raise_out(&p.b, &p.child, "which-way", &basis);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(owed_mark(&p.b, &p.child).exists());

    // Nothing answers: whatever else stops the raise, the owed pointer
    // doesn't.
    let basis = p.b.attempt(&p.child, "which-way-2", None);
    p.s3.fail_all(503);
    let out = raise_out(&p.b, &p.child, "which-way-2", &basis);
    let all = format!("{}{}", out.stdout, out.stderr);
    assert!(!all.contains("pointer_owed"), "{all}");
}

#[test]
fn the_next_command_writes_the_owed_pointer_and_clears_its_mark() {
    let (p, key) = owed_pair();
    p.s3.clear_faults();
    let out = p.b.run(&["status", &p.child]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&key).is_some(),
        "the owed pointer wasn't written"
    );
    assert!(!owed_mark(&p.b, &p.child).exists());
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
}

// ---- store migration ----

#[test]
fn the_migration_writes_pointers_for_anchors_made_before_them_once() {
    let p = pair();
    let lone = p.b.anchor("lone", &[]);
    let key = child_pointer(&p);
    // As this home was before the pointers: no pointer, no marker.
    p.s3.remove(&key);
    // An anchor open leaves no marker (it skips the ensure step), so
    // there may be none to remove.
    let _ = std::fs::remove_file(migrated_marker(&p.b));
    let id = p.b.ask(&p.child, "which-way", "person:owner");

    let out = p.b.run(&["status", &p.child]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&key).is_some(),
        "the migration wrote no pointer"
    );
    assert!(migrated_marker(&p.b).exists());
    let lone_pointers: Vec<String> =
        p.s3.keys()
            .into_iter()
            .filter(|k| k.contains("/ctx/koto/dispatched/") && k.ends_with(&format!("/{lone}")))
            .collect();
    assert!(lone_pointers.is_empty(), "{lone_pointers:?}");
    assert_eq!(identities(&p.a.fleet_read(&p.top)), vec![id]);

    // A second run writes nothing new and doesn't fail.
    p.s3.remove(&key);
    p.s3.clear_requests();
    let out = p.b.run(&["status", &p.child]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(p.s3.object(&key).is_none(), "the migration ran twice");
}

/// A migration cut off partway (by a caller's timeout, say) leaves no
/// marker, and the next run writes only the pointers still missing: it
/// lists the dispatcher's pointers once and puts no pointer that is there
/// already (koto#985).
#[test]
fn a_migration_cut_off_partway_resumes_with_only_the_missing_pointers() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let second = p.b.child_of("second", &p.top, &p.a, &p.s3);
    let third = p.b.child_of("third", &p.top, &p.a, &p.s3);
    let first_key = child_pointer(&p);
    let second_key = pointer_key(&ap, &p.top, &bp, &second);
    let third_key = pointer_key(&ap, &p.top, &bp, &third);
    // As a run cut off after writing the first pointer leaves the home:
    // the first pointer there, the other two missing, and no marker.
    p.s3.remove(&second_key);
    p.s3.remove(&third_key);
    // An anchor open leaves no marker (it skips the ensure step), so
    // there may be none to remove.
    let _ = std::fs::remove_file(migrated_marker(&p.b));
    let kept = p.s3.object(&first_key).expect("the first pointer");
    p.s3.clear_requests();

    let out = p.b.run(&["status", &p.child]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let pointer_puts: Vec<String> =
        p.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && r.key.contains("/ctx/koto/dispatched/"))
            .map(|r| r.key)
            .collect();
    let mut expected = vec![second_key.clone(), third_key.clone()];
    expected.sort();
    let mut got = pointer_puts.clone();
    got.sort();
    assert_eq!(got, expected, "the resumed run's pointer writes");
    assert_eq!(
        p.s3.object(&first_key),
        Some(kept),
        "the first pointer changed"
    );
    assert!(p.s3.object(&second_key).is_some());
    assert!(p.s3.object(&third_key).is_some());
    assert!(migrated_marker(&p.b).exists());
}

/// The first command in a new workspace doesn't ask the bucket about
/// another workspace's anchors in the shared local store: their own files
/// say they live elsewhere, so the migration settles them with no request
/// (koto#985).
#[test]
fn a_new_workspace_migration_asks_nothing_about_other_workspaces_anchors() {
    let p = pair();
    let b2 = second_workspace(&p.b, &p.s3);
    let _ = std::fs::remove_file(migrated_marker(&b2));
    p.s3.clear_requests();

    let out = b2.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let about_child: Vec<String> =
        p.s3.requests()
            .into_iter()
            .filter(|r| {
                r.key.contains(&p.child)
                    || r.list_prefix
                        .as_deref()
                        .is_some_and(|l| l.contains(&p.child))
            })
            .map(|r| format!("{} {} {:?}", r.method, r.key, r.list_prefix))
            .collect();
    assert!(about_child.is_empty(), "{about_child:?}");
    assert!(migrated_marker(&b2).exists());
}

/// Rewrite `session`'s header in `home`'s local store without
/// `origin.store.prefix`, as a koto from before it recorded the prefix
/// wrote it.
fn drop_recorded_prefix(home: &Home, session: &str) {
    let path = home
        .home
        .join(".koto/sessions")
        .join(session)
        .join(format!("koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(first).unwrap();
    let store = header["origin"]["store"]
        .as_object_mut()
        .expect("a recorded store");
    assert!(
        store.remove("prefix").is_some(),
        "no prefix recorded: {first}"
    );
    std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
}

/// Every sync stamp of `session` in `home`'s local stores.
fn stamps_of(home: &Home, session: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![home.home.clone(), home.cache.clone()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                dirs.push(path);
            } else if e.file_name() == "cloud-sync.json"
                && path.parent().and_then(|p| p.file_name()) == Some(session.as_ref())
            {
                found.push(path);
            }
        }
    }
    found
}

/// An anchor written by a koto that didn't record its store prefix in
/// the header, whose open was cut off before its first push, recorded with
/// another workspace's directory, has no copy in the bucket and no sync
/// stamp: its home falls back to the workspace running the command, so
/// that workspace's migration still writes its pointer (koto#985 review).
/// An anchor that records its store prefix is placed there by both
/// `home` and the migration's local check, so it isn't this case.
#[test]
fn a_never_pushed_anchor_of_another_directory_is_still_migrated_here() {
    let p = pair();
    let b2 = second_workspace(&p.b, &p.s3);
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    // As the cut-off open of an older koto left it: no store prefix in
    // the header, no copy under its directory's prefix, no pointer, no
    // stamp.
    drop_recorded_prefix(&p.b, &p.child);
    for key in p.s3.keys_under(&format!("{bp}/{}/", p.child)) {
        p.s3.remove(&key);
    }
    p.s3.remove(&child_pointer(&p));
    let stamps = stamps_of(&p.b, &p.child);
    assert!(!stamps.is_empty(), "the child has no sync stamp to remove");
    for stamp in stamps {
        std::fs::remove_file(stamp).unwrap();
    }
    let _ = std::fs::remove_file(migrated_marker(&b2));

    let out = b2.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let here = pointer_key(&ap, &p.top, &workspace_prefix(&b2.ws), &p.child);
    assert!(
        p.s3.object(&here).is_some(),
        "the migration skipped the never-pushed anchor; pointers: {:?}",
        p.s3.keys()
            .into_iter()
            .filter(|k| k.contains("/ctx/koto/dispatched/"))
            .collect::<Vec<_>>()
    );
}

/// An open killed after it created a dispatched anchor but before it
/// wrote the anchor's children pointer leaves the pointer owed, so the
/// next ordinary command writes it even where the migration already ran
/// (koto#985 review).
#[test]
fn an_open_killed_before_its_pointer_write_leaves_the_pointer_owed() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let name = "anchor-killed";
    let key = pointer_key(&ap, &p.top, &bp, name);
    // The migration has run here, so only the owed mark can repair it.
    let marker = migrated_marker(&p.b);
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"1\n").unwrap();
    // Hold the creation's template write: the anchor is created, and the
    // open never reaches its pointer write.
    let held = format!("{bp}/{name}/template.json");
    p.s3.hold("PUT", &held, STALLED);
    let mut open =
        p.b.command_env(
            &[
                ("KOTO_DISPATCHER_ANCHOR", &p.top),
                ("KOTO_DISPATCHER_PREFIX", &ap),
            ],
            &[
                "session",
                "anchor",
                "open",
                "--harness-session=killed",
                "--source=startup",
            ],
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !p
        .s3
        .requests()
        .iter()
        .any(|r| r.method == "PUT" && r.key == held)
    {
        assert!(
            Instant::now() < deadline,
            "the open never reached the held write"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    open.kill().unwrap();
    let _ = open.wait();
    assert!(
        p.s3.object(&key).is_none(),
        "the killed open wrote its pointer"
    );
    assert!(
        owed_mark(&p.b, name).exists(),
        "the killed open left its pointer unowed"
    );

    let out = p.b.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&key).is_some(),
        "the next command wrote no pointer"
    );
    assert!(!owed_mark(&p.b, name).exists());
}

/// Another command's ensure step, run after an open wrote its owed mark but
/// before it created the anchor, leaves the fresh mark alone, so an open
/// then killed before its pointer write still leaves the pointer owed and
/// the next command writes it (koto#1000).
#[test]
fn an_ensure_between_the_mark_and_the_create_leaves_the_pointer_owed() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let name = "anchor-raced";
    let key = pointer_key(&ap, &p.top, &bp, name);
    let marker = migrated_marker(&p.b);
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"1\n").unwrap();
    let hold = p.b.home.join("owed-mark-hold");
    let held = format!("{bp}/{name}/template.json");
    p.s3.hold("PUT", &held, STALLED);
    let hold_env = hold.to_str().unwrap();
    let mut open =
        p.b.command_env(
            &[
                ("KOTO_DISPATCHER_ANCHOR", &p.top),
                ("KOTO_DISPATCHER_PREFIX", &ap),
                ("KOTO_TEST_ANCHOR_OWED_MARK_HOLD", hold_env),
            ],
            &[
                "session",
                "anchor",
                "open",
                "--harness-session=raced",
                "--source=startup",
            ],
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !hold.exists() {
        assert!(Instant::now() < deadline, "the open never reached its mark");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(owed_mark(&p.b, name).exists(), "the open wrote no mark");

    // Another command runs its ensure step while the anchor isn't there.
    let out = p.b.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        owed_mark(&p.b, name).exists(),
        "the ensure step cleared a fresh mark whose anchor was being created"
    );

    // The open goes on to create the anchor and is killed before its
    // pointer write.
    std::fs::remove_file(&hold).unwrap();
    while !p
        .s3
        .requests()
        .iter()
        .any(|r| r.method == "PUT" && r.key == held)
    {
        assert!(
            Instant::now() < deadline,
            "the open never reached the held write"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    open.kill().unwrap();
    let _ = open.wait();
    assert!(
        p.s3.object(&key).is_none(),
        "the killed open wrote its pointer"
    );
    assert!(
        owed_mark(&p.b, name).exists(),
        "the killed open left its pointer unowed"
    );

    let out = p.b.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&key).is_some(),
        "the next command wrote no pointer"
    );
    assert!(!owed_mark(&p.b, name).exists());
}

/// A mark whose anchor never appears is still taken as stale and cleared
/// once it is older than the grace the ensure step gives an open between
/// its mark and its create, and so is one dated further ahead of the clock
/// than that grace.
#[test]
fn an_orphaned_mark_past_the_grace_is_cleared() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let marker = migrated_marker(&p.b);
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"1\n").unwrap();
    let write_mark = |name: &str| {
        let path = owed_mark(&p.b, name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = serde_json::json!({
            "v": 1, "anchor": name, "key": pointer_key(&ap, &p.top, &bp, name),
        });
        std::fs::write(&path, body.to_string()).unwrap();
        path
    };
    let fresh = write_mark("anchor-fresh-orphan");
    let old = write_mark("anchor-old-orphan");
    let future = write_mark("anchor-future-orphan");
    let set_mtime = |path: &PathBuf, at: std::time::SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    let now = std::time::SystemTime::now();
    set_mtime(&old, now - Duration::from_secs(10 * 60));
    set_mtime(&future, now + Duration::from_secs(10 * 60));

    let out = p.b.run(&["workflows"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(!old.exists(), "a mark orphaned past the grace was kept");
    assert!(
        !future.exists(),
        "a mark dated further ahead than the grace was kept"
    );
    assert!(fresh.exists(), "a mark inside the grace was cleared");
}

#[test]
fn each_workspace_on_a_home_is_migrated_the_first_time_a_command_runs_there() {
    let p = pair();
    let b2 = second_workspace(&p.b, &p.s3);
    let other = b2.child_of("other", &p.top, &p.a, &p.s3);
    let key = child_pointer(&p);
    let other_key = pointer_key(
        &workspace_prefix(&p.a.ws),
        &p.top,
        &workspace_prefix(&b2.ws),
        &other,
    );
    assert_ne!(migrated_marker(&p.b), migrated_marker(&b2));
    // As this home was before the pointers, in both workspaces.
    p.s3.remove(&key);
    p.s3.remove(&other_key);
    let _ = std::fs::remove_dir_all(p.b.home.join(".koto/fleet/migrated-v1"));

    let out = p.b.run(&["status", &p.child]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&key).is_some(),
        "the first workspace wasn't migrated"
    );
    assert!(migrated_marker(&p.b).exists());
    assert!(p.s3.object(&other_key).is_none());
    assert!(!migrated_marker(&b2).exists());

    let out = b2.run(&["status", &other]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&other_key).is_some(),
        "the second workspace wasn't migrated"
    );
    assert!(migrated_marker(&b2).exists());
}

// ---- walk bounds ----

#[test]
fn an_oversize_pointer_is_named_unread_with_its_reason() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let bp = workspace_prefix(&p.b.ws);
    let mut big = pointer_body("machine-b");
    big.resize(8 * 1024, b' ');
    let key = pointer_key(&ap, &p.top, &bp, "anchor-big");
    p.s3.put(&key, &big);
    let read = p.a.fleet_read(&p.top);
    let u = find_unread(&read, &format!("{bp}/anchor-big"));
    assert_eq!(u["machine"], "machine not known");
    assert!(u["reason"].as_str().unwrap().contains("size cap"), "{u}");
    assert_unread_complete(&read);
}

#[test]
fn pointers_past_the_fan_out_cap_are_named_with_the_cap() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    for i in 0..256 {
        // Keys that fail validation cost no read.
        p.s3.put(
            &format!("{ap}/{}/ctx/koto/dispatched/NOTHEX/anchor-{i:04}", p.top),
            b"{}",
        );
    }
    let read = p.a.fleet_read(&p.top);
    assert!(
        unread(&read)
            .iter()
            .any(|u| u["reason"].as_str().unwrap().contains("fan-out cap")),
        "{read}"
    );
    assert_unread_complete(&read);
}

#[test]
fn a_stalled_request_times_out_and_its_siblings_are_returned() {
    let p = pair();
    let slow = p.b.child_of("slow", &p.top, &p.a, &p.s3);
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    p.b.ask(&slow, "slow-q", "person:owner");
    let bp = workspace_prefix(&p.b.ws);
    p.s3.stall(
        "GET",
        &format!("{bp}/{slow}/koto-{slow}.state.jsonl"),
        STALLED,
    );
    let started = Instant::now();
    let read = p.a.fleet_read(&p.top);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(9), "took {took:?}");
    assert_eq!(identities(&read), vec![id], "{read}");
    let u = find_unread(&read, &format!("{bp}/{slow}"));
    assert_eq!(u["machine"], "machine-b");
    assert!(u["reason"].as_str().unwrap().contains("3 s"), "{u}");
    assert_unread_complete(&read);
}

#[test]
fn a_stalled_subtree_stops_at_its_deadline_and_is_named() {
    let p = pair();
    let slow = p.b.child_of("slow", &p.top, &p.a, &p.s3);
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    p.b.ask(&slow, "slow-q", "person:owner");
    let bp = workspace_prefix(&p.b.ws);
    let ap = workspace_prefix(&p.a.ws);
    // Each read answers inside the request deadline; together they run
    // past the subtree's. A subtree's areas and its objects are each read
    // at once, so the reads that follow one another are four: the pointer,
    // the state file, the area listings and the objects.
    // 2.6 s keeps each read well under the 3 s request deadline and the
    // four together over the subtree's 10 s.
    let step = Duration::from_millis(2600);
    p.s3.stall("GET", &pointer_key(&ap, &p.top, &bp, &slow), step);
    p.s3.stall("GET", &format!("{bp}/{slow}/koto-{slow}.state.jsonl"), step);
    for area in ["decisions", "aimed", "packs"] {
        p.s3.stall("LIST", &format!("{bp}/{slow}/ctx/koto/{area}/"), step);
    }
    for key in p.s3.keys_under(&format!("{bp}/{slow}/ctx/koto/decisions/")) {
        p.s3.stall("GET", &key, step);
    }
    let started = Instant::now();
    let read = p.a.fleet_read(&p.top);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(16), "took {took:?}");
    assert_eq!(identities(&read), vec![id], "{read}");
    let u = find_unread(&read, &format!("{bp}/{slow}"));
    assert_eq!(u["machine"], "machine-b");
    assert!(u["reason"].as_str().unwrap().contains("10 s"), "{u}");
    assert_unread_complete(&read);
}

#[test]
fn enough_stalls_end_the_listing_at_its_deadline_naming_everything_unread() {
    let p = pair();
    let ap = workspace_prefix(&p.a.ws);
    let far = "0123456789abcdef";
    let n = 160;
    for i in 0..n {
        let key = pointer_key(&ap, &p.top, far, &format!("anchor-s{i:03}"));
        p.s3.put(&key, &pointer_body("machine-far"));
        p.s3.stall("GET", &key, STALLED);
    }
    let started = Instant::now();
    let out = p.a.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        &p.top,
        "--format",
        "v1",
    ]);
    let took = started.elapsed();
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(took < Duration::from_secs(25), "took {took:?}");
    let read = out.json();
    for i in 0..n {
        let u = find_unread(&read, &format!("{far}/anchor-s{i:03}"));
        assert_eq!(u["machine"], "machine not known");
    }
    assert!(
        unread(&read)
            .iter()
            .any(|u| u["reason"].as_str().unwrap().contains("20 s")),
        "{read}"
    );
    assert_unread_complete(&read);
}
