//! The fleet tree across koto homes: the children pointer an anchor writes
//! under its dispatcher, and `koto decisions open --person owner --at
//! <position>` reading owner questions down those pointers from another
//! home sharing the bucket.
//!
//! Every test runs two (or three) scratch homes against one in-process
//! endpoint from `support/fake_s3.rs`. Each home has its own `HOME`,
//! template cache, workspace directory (and so its own workspace prefix)
//! and machine name.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/mode_guard.rs"]
mod mode_guard;

use fake_s3::FakeS3;
use fleet_home::*;
use mode_guard::ModeGuard;
use serde_json::Value;

#[test]
fn a_child_anchor_writes_its_pointer_under_the_dispatcher() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    assert_ne!(ap, bp, "the two homes share a prefix");
    let key = pointer_key(&ap, &p.top, &bp, &p.child);
    let body: Value = serde_json::from_slice(
        &p.s3
            .object(&key)
            .unwrap_or_else(|| panic!("no pointer at {key}: {:?}", p.s3.keys())),
    )
    .unwrap();
    assert_eq!(body["v"], 1);
    assert_eq!(body["machine"], "machine-b");
    assert!(body["at"].as_str().is_some_and(|s| !s.is_empty()), "{body}");
    let header = std::fs::read_to_string(
        p.b.home
            .join(".koto/sessions")
            .join(&p.child)
            .join(format!("koto-{}.state.jsonl", p.child)),
    )
    .unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    assert_eq!(body["holder_session_id"], header["session_id"]);
}

#[test]
fn with_no_dispatcher_prefix_the_childs_own_prefix_is_used() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let child = b.anchor("child", &[("KOTO_DISPATCHER_ANCHOR", &top)]);
    let bp = prefix_of(&s3, &b, &child);
    let key = pointer_key(&bp, &top, &bp, &child);
    assert!(
        s3.object(&key).is_some(),
        "no pointer at {key}: {:?}",
        s3.keys()
    );
    let ap = prefix_of(&s3, &a, &top);
    assert!(s3.object(&pointer_key(&ap, &top, &bp, &child)).is_none());
}

#[test]
fn the_dispatched_by_flag_and_prefix_flag_win_over_the_environment() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    let out = b.run_env(
        &[
            ("KOTO_DISPATCHER_ANCHOR", "anchor-elsewhere"),
            ("KOTO_DISPATCHER_PREFIX", "0000000000000000"),
        ],
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=child",
            "--source=startup",
            &format!("--dispatched-by={top}"),
            &format!("--dispatcher-prefix={ap}"),
        ],
    );
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let bp = prefix_of(&s3, &b, "anchor-child");
    assert!(s3
        .object(&pointer_key(&ap, &top, &bp, "anchor-child"))
        .is_some());
}

#[test]
fn a_pointer_already_there_is_never_overwritten() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    // B's prefix, learned from an anchor B opens with no dispatcher.
    let other = b.anchor("other", &[]);
    let bp = prefix_of(&s3, &b, &other);
    let key = pointer_key(&ap, &top, &bp, "anchor-child");
    let planted = br#"{"v":1,"holder_session_id":"planted","machine":"m","at":"x"}"#;
    s3.put(&key, planted);
    let child = b.child_of("child", &top, &a, &s3);
    assert_eq!(child, "anchor-child");
    assert_eq!(s3.object(&key).as_deref(), Some(&planted[..]));
}

#[test]
fn a_second_create_of_the_same_pointer_keeps_the_first() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    let key = pointer_key(&ap, &p.top, &bp, &p.child);
    let first = p.s3.object(&key).unwrap();
    // A third home in B's workspace path is in B's prefix. With the child's
    // own objects gone from the bucket, opening the same harness session
    // there creates the anchor, and so its pointer, a second time.
    for k in p.s3.keys_under(&format!("{bp}/{}/", p.child)) {
        p.s3.remove(&k);
    }
    p.s3.clear_requests();
    let c = Home {
        ws: mk(p.b.ws.clone()),
        machine: "machine-c".to_string(),
        ..Home::new(&p.s3, "machine-c")
    };
    let out = c.run_env(
        &[
            ("KOTO_DISPATCHER_ANCHOR", &p.top),
            ("KOTO_DISPATCHER_PREFIX", &ap),
        ],
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=child",
            "--source=startup",
        ],
    );
    assert!(
        out.stdout.contains("anchor=anchor-child"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        p.s3.requests()
            .iter()
            .any(|r| r.method == "PUT" && r.key == key && r.if_none_match.is_some()),
        "the second create never tried the pointer"
    );
    assert_eq!(p.s3.object(&key), Some(first));
}

#[test]
fn an_owner_question_on_another_home_is_listed_from_the_dispatcher() {
    let p = pair();
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    // A question to the dispatcher is listed there too, waiting on it.
    let to_top = p.b.raise(&p.child, "ask-top", &format!("anchor:{}", p.top));
    let read = p.a.fleet_read(&p.top);
    assert_eq!(read["v"], 1);
    let mut ids = identities(&read);
    ids.sort();
    let mut want = vec![id.clone(), to_top.clone()];
    want.sort();
    assert_eq!(ids, want);
    assert!(unread(&read).is_empty(), "{read}");
    let items = read["items"].as_array().unwrap();
    let asked = items.iter().find(|i| i["identity"] == to_top.as_str());
    assert_eq!(
        asked.unwrap()["waiting_on"],
        format!("anchor:{}", p.top).as_str()
    );
    let item = items.iter().find(|i| i["identity"] == id.as_str()).unwrap();
    assert_eq!(item["question"], "which-way?");
    assert_eq!(item["raised_by"], p.child.as_str());
    assert_eq!(item["machine"], "machine-b");
    assert!(item["age_seconds"].as_u64().is_some(), "{item}");
    assert_eq!(item["waiting_on"], "person:owner");
    assert_eq!(item["raiser_ended"], false);
    for field in ["kind", "key", "links"] {
        assert!(item.get(field).is_some(), "{field} missing: {item}");
    }
}

#[test]
fn a_run_held_by_the_position_on_this_host_is_listed_too() {
    let p = pair();
    let template = p.a.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let out = p.a.run_env(
        &[("KOTO_ANCHOR", &p.top)],
        &["init", "held", "--template", template.to_str().unwrap()],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let held = p.a.ask("held", "held-q", "person:owner");
    let far = p.b.ask(&p.child, "far-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    let ids = identities(&read);
    assert!(ids.contains(&held) && ids.contains(&far), "{read}");
    let item = read["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["identity"] == held.as_str())
        .unwrap();
    assert_eq!(item["machine"], "machine-a");
    assert_eq!(item["raised_by"], "held");
}

#[test]
fn an_anchor_a_held_run_dispatched_is_read_with_the_sessions_it_holds() {
    let p = pair();
    p.a.held("boss", &p.top);
    let mid = p.b.child_of("mid", "boss", &p.a, &p.s3);
    p.b.held("lane", &mid);
    let own = p.b.ask(&mid, "mid-q", "person:owner");
    let held = p.b.ask("lane", "lane-q", "person:owner");
    p.s3.clear_requests();
    let read = p.a.fleet_read(&p.top);
    let ids = identities(&read);
    assert!(
        ids.contains(&held),
        "The read at the anchor above the held run lists the question of a session that the \
         dispatched anchor holds. This one doesn't: {read}"
    );
    assert!(ids.contains(&own), "{read}");
    assert!(unread(&read).is_empty(), "{read}");
    // What a held run costs: for a run whose copy is here, the one listing
    // that checks the copy names the children under it too. For any other,
    // one listing of its children beside those of its decisions.
    let of = |home: &Home, run: &str| {
        let root = format!("{}/{run}/", prefix_of(&p.s3, home, run));
        let asked = p.s3.requests().into_iter().filter_map(|r| r.list_prefix);
        let mut parts: Vec<String> = asked
            .filter_map(|l| Some(l.strip_prefix(&root)?.to_string()))
            .collect();
        parts.sort();
        parts
    };
    assert_eq!(of(&p.a, "boss"), [""]);
    assert_eq!(
        of(&p.b, "lane"),
        [
            "ctx/koto/aimed/",
            "ctx/koto/copies/",
            "ctx/koto/decisions/",
            "ctx/koto/dispatched/",
            "ctx/koto/packs/"
        ]
    );
}

#[test]
fn below_a_held_run_in_one_home_each_question_is_listed_once() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    a.held("boss", &top);
    let mid = a.child_of("mid", "boss", &a, &s3);
    a.held("lane", &mid);
    let mut asked = vec![
        a.ask("boss", "boss-q", "person:owner"),
        a.ask(&mid, "mid-q", "person:owner"),
        a.ask("lane", "lane-q", "person:owner"),
    ];
    let read = a.fleet_read(&top);
    let mut listed = identities(&read);
    asked.sort();
    listed.sort();
    assert_eq!(listed, asked, "{read}");
    assert!(unread(&read).is_empty(), "{read}");
}

#[test]
fn a_sibling_root_does_not_list_the_childs_question() {
    let p = pair();
    p.b.ask(&p.child, "which-way", "person:owner");
    let sibling = p.a.anchor("sibling", &[]);
    let read = p.a.fleet_read(&sibling);
    assert!(identities(&read).is_empty(), "{read}");
}

#[test]
fn a_session_with_no_pointer_is_not_in_the_tree() {
    let p = pair();
    let loose = p.b.anchor("loose", &[]);
    let id = p.b.ask(&loose, "loose-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert!(!identities(&read).contains(&id), "{read}");
    let local = p.b.ok(&["decisions", "open", "--person", "owner"]);
    let listed: Vec<&str> = local["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["identity"].as_str().unwrap())
        .collect();
    assert!(listed.contains(&id.as_str()), "{local}");
}

#[test]
fn a_pointer_the_childs_record_doesnt_back_is_ignored() {
    let p = pair();
    // An anchor on B whose record names no dispatcher, with a pointer
    // planted under A naming it.
    let stray = p.b.anchor("stray", &[]);
    let id = p.b.ask(&stray, "stray-q", "person:owner");
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &stray);
    let header = std::fs::read_to_string(
        p.b.home
            .join(".koto/sessions")
            .join(&stray)
            .join(format!("koto-{stray}.state.jsonl")),
    )
    .unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    let body = serde_json::json!({
        "v": 1, "holder_session_id": header["session_id"], "machine": "machine-b", "at": "x",
    });
    p.s3.put(
        &pointer_key(&ap, &p.top, &bp, &stray),
        body.to_string().as_bytes(),
    );
    // And one whose record names another dispatcher.
    let other_top = p.a.anchor("other-top", &[]);
    let elsewhere = p.b.child_of("elsewhere", &other_top, &p.a, &p.s3);
    let id2 = p.b.ask(&elsewhere, "elsewhere-q", "person:owner");
    let elsewhere_body =
        p.s3.object(&pointer_key(&ap, &other_top, &bp, &elsewhere))
            .unwrap();
    p.s3.put(&pointer_key(&ap, &p.top, &bp, &elsewhere), &elsewhere_body);

    let read = p.a.fleet_read(&p.top);
    let ids = identities(&read);
    assert!(!ids.contains(&id), "{read}");
    assert!(!ids.contains(&id2), "{read}");
    assert!(unread(&read).is_empty(), "{read}");
    // From its real dispatcher it is listed.
    assert_eq!(identities(&p.a.fleet_read(&other_top)), vec![id2]);
}

#[test]
fn a_pointer_that_fails_validation_is_named_unread() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let root = format!("{ap}/{}/ctx/koto/dispatched/", p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    p.s3.put(&format!("{root}NOT-A-PREFIX/anchor-x"), b"{}");
    p.s3.put(&format!("{root}{bp}/-bad-name"), b"{}");
    p.s3.put(&format!("{root}{bp}/anchor-ctl\u{7}x"), b"{}");
    p.s3.put(&format!("{root}{bp}/anchor-big"), &vec![b' '; 8192]);
    p.s3.put(&format!("{root}{bp}/anchor-json"), b"not json");
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    let unread = unread(&read);
    assert_eq!(unread.len(), 5, "{read}");
    for u in unread {
        for field in ["machine", "part", "reason"] {
            assert!(
                u[field].as_str().is_some_and(|s| !s.is_empty()),
                "{field}: {u}"
            );
        }
        assert_eq!(u["machine"], "machine not known");
    }
    let reasons: Vec<&str> = unread
        .iter()
        .map(|u| u["reason"].as_str().unwrap())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("size cap")),
        "{reasons:?}"
    );
    assert!(reasons.iter().any(|r| r.contains("JSON")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("control")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("hex")), "{reasons:?}");
    assert!(
        reasons.iter().any(|r| r.contains("session-name")),
        "{reasons:?}"
    );
}

#[test]
fn the_walk_follows_pointers_level_by_level_across_homes() {
    let p = pair();
    // The child on B dispatches a grandchild back on A.
    let grandchild = p.a.child_of("grand", &p.child, &p.b, &p.s3);
    let id = p.a.ask(&grandchild, "deep-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert_eq!(read["items"][0]["machine"], "machine-a");
    assert!(unread(&read).is_empty(), "{read}");
}

#[test]
fn a_pointer_cycle_does_not_loop() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    // A pointer under the child naming the top: the top's record names no
    // dispatcher, so it is ignored, and the walk ends.
    let body =
        p.s3.object(&pointer_key(&ap, &p.top, &bp, &p.child))
            .unwrap();
    p.s3.put(&pointer_key(&bp, &p.child, &ap, &p.top), &body);
    // Two anchors on B, each dispatched by the other's name: a real cycle
    // of records below the child.
    let x = p.b.child_of("x", &p.child, &p.b, &p.s3);
    let y = p.b.child_of("y", &x, &p.b, &p.s3);
    let bx = p.s3.object(&pointer_key(&bp, &p.child, &bp, &x)).unwrap();
    p.s3.put(&pointer_key(&bp, &y, &bp, &x), &bx);
    let id = p.b.ask(&y, "cycle-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
}

#[test]
fn the_single_forms_keep_their_shapes_and_neither_refuses() {
    let p = pair();
    let person = p.a.ok(&["decisions", "open", "--person", "owner"]);
    assert_eq!(person["person"], "owner");
    assert!(person["questions"].is_array());
    assert!(person.get("items").is_none());
    let at = p.a.ok(&["decisions", "open", "--at", &p.top]);
    assert_eq!(at["at"], p.top.as_str());
    assert!(at["questions"].is_array());
    assert!(at.get("items").is_none());
    let neither = p.a.run(&["decisions", "open"]);
    assert_eq!(neither.code, Some(2), "{}", neither.stderr);
}

#[test]
fn without_v1_an_unknown_position_refuses_with_the_existing_message() {
    let p = pair();
    let out = p.a.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        "anchor-nowhere",
    ]);
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    assert!(
        out.stdout
            .contains("no session or anchor named 'anchor-nowhere' in the local store"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
}

/// The v1 refusal: one object with `v` and `error`, exit `code`.
fn assert_v1_refusal(out: &Out, code: &str, exit: i32) {
    assert_eq!(out.code, Some(exit), "{}\n{}", out.stdout, out.stderr);
    let body: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(body["v"], 1, "{body}");
    assert_eq!(body["error"]["code"], code, "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
    assert_eq!(body.as_object().unwrap().len(), 2, "{body}");
}

fn open_v1(home: &Home, at: &str) -> Out {
    home.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        at,
        "--format",
        "v1",
    ])
}

#[test]
fn with_v1_a_missing_anchor_refuses_as_no_anchor() {
    let p = pair();
    assert_v1_refusal(&open_v1(&p.a, "anchor-nowhere"), "no_anchor", 1);
}

#[test]
fn with_v1_an_unknown_session_refuses_as_unknown_session() {
    let p = pair();
    assert_v1_refusal(&open_v1(&p.a, "nowhere"), "unknown_session", 1);
}

/// The directory under `root` named `name`, found by walking it.
fn find_dir(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        if entry.file_name() == name {
            return Some(path);
        }
        if let Some(found) = find_dir(&path, name) {
            return Some(found);
        }
    }
    None
}

#[test]
fn with_v1_a_store_that_cant_be_read_refuses_as_store_unreadable() {
    let p = pair();
    let session = find_dir(&p.a.home, &p.top).expect("the top session's directory");
    let sessions = session.parent().unwrap().to_path_buf();
    let hidden = ModeGuard::set(&sessions, 0o000);
    // A user who reads past permissions (root) can't see the store fail.
    let still_readable = std::fs::read_dir(&sessions).is_ok();
    let out = open_v1(&p.a, &p.top);
    drop(hidden);
    if still_readable {
        return;
    }
    assert_v1_refusal(&out, "store_unreadable", 3);
}

#[test]
fn with_the_bucket_unreachable_the_read_names_what_it_didnt_read() {
    let p = pair();
    p.b.ask(&p.child, "which-way", "person:owner");
    p.s3.fail_all(503);
    let read = p.a.fleet_read(&p.top);
    assert!(identities(&read).is_empty(), "{read}");
    let unread = unread(&read);
    assert!(!unread.is_empty(), "an empty read: {read}");
    assert!(
        unread
            .iter()
            .any(|u| u["part"].as_str().unwrap().contains(&p.top)),
        "{read}"
    );
    for u in unread {
        for field in ["machine", "part", "reason"] {
            assert!(
                u[field].as_str().is_some_and(|s| !s.is_empty()),
                "{field}: {u}"
            );
        }
    }
}

#[test]
fn a_typed_need_on_another_home_lists_its_need_recipient_kind_and_options() {
    let p = pair();
    let options = serde_json::json!([
        {"label": "done", "meaning": "done"},
        {"label": "skip", "meaning": "declined"},
    ]);
    // The need file gives each option the reason a person reads; the
    // listing shows the options without it.
    let mut given = options.clone();
    for o in given.as_array_mut().unwrap() {
        o["reason"] = serde_json::json!("r");
    }
    let file = p.b.home.join("need.json");
    std::fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({
            "need_kind": "action",
            "context": "c",
            "problem": "p",
            "options": given,
        }))
        .unwrap(),
    )
    .unwrap();
    let out = p.b.run(&[
        "decisions",
        "record",
        &p.child,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=rotate-key",
        "--subject",
        "text=rotate the key?",
        "--subject",
        "recipient=person:owner",
        "--need-file",
        file.to_str().unwrap(),
        "--by",
        "session",
    ]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let untyped = p.b.ask(&p.child, "which-way", "person:owner");

    let read = p.a.fleet_read(&p.top);
    assert!(unread(&read).is_empty(), "{read}");
    assert_eq!(read["limits"], serde_json::json!([]), "{read}");
    let items = read["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{read}");
    let owner = serde_json::json!({"typed": true, "kind": "person", "handle": "owner"});
    let typed = items
        .iter()
        .find(|i| i["identity"] != untyped.as_str())
        .unwrap();
    assert_eq!(typed["need"], "decision", "{typed}");
    assert_eq!(typed["recipient"], owner, "{typed}");
    assert_eq!(typed["need_kind"], "action", "{typed}");
    assert_eq!(typed["options"], options, "{typed}");
    assert_eq!(typed["machine"], "machine-b");
    let plain = items
        .iter()
        .find(|i| i["identity"] == untyped.as_str())
        .unwrap();
    assert_eq!(plain["need"], "decision", "{plain}");
    assert_eq!(plain["recipient"], owner, "{plain}");
    assert_eq!(plain["need_kind"], "ask", "{plain}");
    assert!(plain.get("options").is_none(), "{plain}");
}

#[test]
fn a_stalled_child_is_named_unread_while_the_reachable_needs_still_list() {
    let p = pair();
    let slow = p.b.child_of("slow", &p.top, &p.a, &p.s3);
    let options = serde_json::json!([
        {"label": "approve", "meaning": "confirmed"},
        {"label": "reject", "meaning": "declined"},
    ]);
    // The need file gives each option the reason a person reads; the
    // listing shows the options without it.
    let mut given = options.clone();
    for o in given.as_array_mut().unwrap() {
        o["reason"] = serde_json::json!("r");
    }
    let file = p.b.home.join("need.json");
    std::fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({
            "need_kind": "review",
            "context": "c",
            "problem": "p",
            "options": given,
        }))
        .unwrap(),
    )
    .unwrap();
    // A review reaching a person cites the raiser's undecided attempt.
    let typed_raise = |session: &str, question: &str| {
        let basis = p.b.attempt(session, question, None);
        let q = format!("question={question}");
        let t = format!("text={question}?");
        let out = p.b.run(&[
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &q,
            "--subject",
            &t,
            "--subject",
            "recipient=person:owner",
            "--need-file",
            file.to_str().unwrap(),
            "--basis",
            &basis,
            "--by",
            "session",
        ]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        let v = out.json();
        format!(
            "{}/{}",
            v["decision"]["session"]["id"].as_str().unwrap(),
            v["id"].as_str().unwrap()
        )
    };
    let typed = typed_raise(&p.child, "review-draft");
    let untyped = p.b.ask(&p.child, "which-way", "person:owner");
    typed_raise(&slow, "slow-review");
    p.b.ask(&slow, "slow-q", "person:owner");

    // Every read of the slow child's state file answers after a minute: past
    // the 3 s request deadline, so the walk gives up on it.
    let bp = workspace_prefix(&p.b.ws);
    p.s3.stall(
        "GET",
        &format!("{bp}/{slow}/koto-{slow}.state.jsonl"),
        std::time::Duration::from_secs(60),
    );
    let started = std::time::Instant::now();
    let read = p.a.fleet_read(&p.top);
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(9), "took {took:?}");

    let mut ids = identities(&read);
    ids.sort();
    let mut want = vec![typed.clone(), untyped.clone()];
    want.sort();
    assert_eq!(ids, want, "{read}");
    let items = read["items"].as_array().unwrap();
    let item = items
        .iter()
        .find(|i| i["identity"] == typed.as_str())
        .unwrap();
    assert_eq!(item["need_kind"], "review", "{item}");
    assert_eq!(item["options"], options, "{item}");
    let item = items
        .iter()
        .find(|i| i["identity"] == untyped.as_str())
        .unwrap();
    assert_eq!(item["need_kind"], "ask", "{item}");
    assert_eq!(read["limits"], serde_json::json!([]), "{read}");

    let part = format!("{bp}/{slow}");
    let u = unread(&read)
        .iter()
        .find(|u| u["part"] == part.as_str())
        .unwrap_or_else(|| panic!("{part} isn't named unread: {read}"));
    assert_eq!(u["machine"], "machine-b", "{u}");
    assert!(u["reason"].as_str().unwrap().contains("3 s"), "{u}");
}

/// Each question's raiser is checked for a close, which is nearly always
/// absent. The S3 client answers a 404 by waiting a second and asking
/// again, so a check that GETs what isn't there costs seconds a question,
/// more when the questions are checked one after another (koto#1166).
#[test]
fn the_raisers_are_checked_for_a_close_together_and_nothing_is_asked_twice() {
    let p = pair();
    let mut raisers = vec![p.child.clone()];
    for harness in ["second", "third"] {
        raisers.push(p.b.child_of(harness, &p.top, &p.a, &p.s3));
    }
    for r in &raisers {
        p.b.ask(r, "first-q", "person:owner");
        p.b.ask(r, "second-q", "person:owner");
    }
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    let markers: Vec<String> = raisers
        .iter()
        .map(|r| format!("{bp}/{r}/ctx/koto/closed"))
        .collect();
    // No marker's listing is answered until all three have been asked for.
    p.s3.gather("LIST", &markers);
    p.s3.clear_requests();
    let started = std::time::Instant::now();
    let read = p.a.fleet_read(&p.top);
    let took = started.elapsed();

    assert_eq!(identities(&read).len(), 6, "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
    let mut asked = std::collections::BTreeMap::new();
    for r in p.s3.requests() {
        *asked.entry((r.method, r.key, r.list_prefix)).or_insert(0) += 1;
    }
    asked.retain(|_, times| *times > 1);
    assert!(
        asked.is_empty(),
        "a read at the top of a session tree took {took:?} and asked again for {asked:#?}"
    );
    assert_eq!(p.s3.not_gathered(), vec![Vec::<String>::new()]);
}

#[test]
fn a_close_check_the_bucket_doesnt_answer_is_named_unread_and_leaves_the_gate_alone() {
    let p = pair();
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    p.s3.fail("LIST", &format!("{bp}/{}/ctx/koto/closed", p.child), 500);

    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert_eq!(read["items"][0]["raiser_ended"], false, "{read}");
    let parts = unread(&read);
    assert_eq!(parts.len(), 1, "{read}");
    assert_eq!(parts[0]["part"], format!("close of {bp}/{}", p.child));
    assert_eq!(parts[0]["machine"], "machine-b");
    assert!(
        parts[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("whether the anchor closed couldn't be read"),
        "{read}"
    );

    // The gate doesn't read whether a raiser ended.
    let gate = p.a.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        &p.top,
        "--gate",
    ]);
    assert_eq!(
        gate.json()["unknown"],
        serde_json::json!([]),
        "{}",
        gate.stdout
    );
}

/// Opens `harness`'s anchor on `home`, observes it under `key` and closes
/// it, so the next open of `harness` starts the family's next successor.
fn close_anchor(home: &Home, anchor: &str, harness: &str, key: &str) {
    let key_arg = format!("--key={key}");
    let harness_arg = format!("--harness-session={harness}");
    for args in [
        vec!["session", "anchor", "observe", "--anchor", anchor, &key_arg],
        vec!["session", "anchor", "close", &key_arg, &harness_arg],
    ] {
        let out = home.run(&args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }
}

#[test]
fn a_read_at_any_anchor_of_a_family_covers_the_whole_family() {
    let p = pair();
    let base = p.a.anchor("fam", &[]);
    p.a.held("before-clear", &base);
    let old = p.a.ask("before-clear", "old-q", "person:owner");
    close_anchor(&p.a, &base, "fam", "k1");
    let next = p.a.anchor("fam", &[]);
    assert_eq!(next, format!("{base}-s2"));
    p.a.held("after-clear", &next);
    let new = p.a.ask("after-clear", "new-q", "person:owner");

    for at in [&base, &next] {
        let read = p.a.fleet_read(at);
        let mut ids = identities(&read);
        ids.sort();
        let mut want = vec![old.clone(), new.clone()];
        want.sort();
        assert_eq!(ids, want, "read at {at}: {read}");
        assert_eq!(read["covered"], serde_json::json!([base, next]), "{read}");
    }
}

#[test]
fn a_read_at_a_plain_session_covers_only_that_session() {
    let p = pair();
    p.a.held("plain", &p.top);
    let read = p.a.fleet_read("plain");
    assert_eq!(read["covered"], serde_json::json!(["plain"]), "{read}");
}

/// Every file under `root` with its contents, by path.
fn snapshot(root: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.insert(path, bytes);
            }
        }
    }
    out
}

#[test]
fn a_child_dispatched_from_a_successor_is_read_from_the_first_anchor() {
    let p = pair();
    let base = p.a.anchor("fam", &[]);
    close_anchor(&p.a, &base, "fam", "k1");
    let next = p.a.anchor("fam", &[]);
    let child = p.b.child_of("from-next", &next, &p.a, &p.s3);
    let id = p.b.ask(&child, "child-q", "person:owner");
    let read = p.a.fleet_read(&base);
    assert_eq!(identities(&read), vec![id], "{read}");
}

#[test]
fn an_anchor_that_only_shares_the_prefix_is_not_in_the_family() {
    let p = pair();
    let base = p.a.anchor("fam", &[]);
    let lookalike = p.a.anchor("famx", &[]);
    p.a.held("lookalike-run", &lookalike);
    p.a.ask("lookalike-run", "not-mine", "person:owner");
    let read = p.a.fleet_read(&base);
    assert!(identities(&read).is_empty(), "{read}");
    assert_eq!(read["covered"], serde_json::json!([base]), "{read}");
}

#[test]
fn the_family_read_leaves_the_store_byte_identical() {
    let p = pair();
    let base = p.a.anchor("fam", &[]);
    p.a.held("before-clear", &base);
    p.a.ask("before-clear", "old-q", "person:owner");
    close_anchor(&p.a, &base, "fam", "k1");
    let next = p.a.anchor("fam", &[]);
    let before = snapshot(&p.a.home);
    p.a.fleet_read(&next);
    p.a.fleet_read(&base);
    assert!(before == snapshot(&p.a.home), "the read changed the store");
}

/// The read's speed bound: 1,000 sessions in the store, 200 of them with
/// an open need to the owner, read at the first anchor of a two-anchor
/// family within 0.5 seconds under the local backend, the read a desktop
/// client makes against this host's store. The bound is for a release
/// build, and building the store takes a while, so the test is ignored by
/// default: run it with `cargo test --release --test fleet_tree_read_test
/// -- --ignored`. The time is the best of three reads.
#[test]
#[ignore]
fn the_family_read_of_a_thousand_sessions_takes_under_half_a_second() {
    let p = pair();
    let base = p.a.anchor("fam", &[]);
    close_anchor(&p.a, &base, "fam", "k1");
    let next = p.a.anchor("fam", &[]);
    for n in 0..1000 {
        let name = format!("run-{n}");
        p.a.held(&name, if n % 2 == 0 { &base } else { &next });
        if n % 5 == 0 {
            p.a.ask(&name, &format!("q-{n}"), "person:owner");
        }
    }
    let args = [
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        &base,
        "--format",
        "v1",
    ];
    let mut best = std::time::Duration::MAX;
    for _ in 0..3 {
        let start = std::time::Instant::now();
        let out = p.a.run_env(&[("KOTO_SESSION_BACKEND", "local")], &args);
        let took = start.elapsed();
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        let read = out.json();
        assert_eq!(identities(&read).len(), 200, "{read}");
        assert_eq!(read["covered"], serde_json::json!([base, next]), "{read}");
        best = best.min(took);
    }
    eprintln!("family read of 1,000 sessions took {best:?}");
    assert!(
        best < std::time::Duration::from_millis(500),
        "took {best:?}"
    );
}

/// The unread parts of `read` by reason, for a failure's message.
fn unread_reasons(parts: &[Value]) -> std::collections::BTreeMap<String, usize> {
    let mut by = std::collections::BTreeMap::new();
    for u in parts {
        *by.entry(u["reason"].as_str().unwrap_or_default().to_string())
            .or_default() += 1;
    }
    by
}

#[test]
fn a_large_deadline_reads_every_child_of_a_wide_tree() {
    let p = pair();
    p.b.ask(&p.child, "which-region", "person:owner");
    widen(&p, 150);
    p.s3.set_latency(std::time::Duration::from_millis(300));
    let read = p.a.ok(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        &p.top,
        "--format",
        "v1",
        "--deadline-secs",
        "300",
    ]);
    let unread = unread(&read);
    assert!(
        unread.is_empty(),
        "{} of 150 children listed, {} parts unread: {:#?}",
        identities(&read).len(),
        unread.len(),
        unread_reasons(unread)
    );
    let listed: std::collections::BTreeSet<String> = identities(&read).into_iter().collect();
    assert_eq!(listed.len(), 150);
}

/// `koto decisions open --person owner --at <at>` with `extra` after it.
fn owner_read<'a>(at: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["decisions", "open", "--person", "owner", "--at", at];
    args.extend(extra);
    args
}

#[test]
fn a_child_that_never_answers_doesnt_hold_a_long_read() {
    let p = pair();
    p.b.ask(&p.child, "which-region", "person:owner");
    widen(&p, 150);
    let hung = format!("{}-077", p.child);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    p.s3.stall(
        "GET",
        &format!("{bp}/{hung}/koto-{hung}.state.jsonl"),
        std::time::Duration::from_secs(600),
    );
    let started = std::time::Instant::now();
    let read = p.a.ok(&owner_read(
        &p.top,
        &["--format", "v1", "--deadline-secs", "65"],
    ));
    let took = started.elapsed();
    let unread = unread(&read);
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert_eq!(unread[0]["part"], format!("{bp}/{hung}"));
    assert_eq!(identities(&read).len(), 149, "{read}");
    // The listing would end at 51 s; the hung request ends at 7.7.
    assert!(took.as_secs() < 40, "took {took:?}");
}

#[test]
fn the_gate_passes_only_once_every_child_is_read() {
    // Nothing waits on the owner anywhere, so only what went unread can
    // keep the gate from passing.
    let p = pair();
    widen(&p, 150);
    p.s3.set_latency(std::time::Duration::from_millis(600));
    let cut = p.a.run(&owner_read(&p.top, &["--gate"]));
    assert_eq!(cut.code, Some(1), "{}{}", cut.stdout, cut.stderr);
    let verdict = cut.json();
    assert_eq!(verdict["pass"], false);
    assert_eq!(verdict["open"], serde_json::json!([]));
    let unknown = verdict["unknown"].as_array().unwrap();
    assert!(!unknown.is_empty(), "the default deadlines read it all");
    for u in unknown {
        assert!(
            u["part"].as_str().is_some_and(|s| s.contains(&p.child)),
            "{u}"
        );
        // Queued reads are cut by the listing's deadline, never by a
        // subtree's that ran while they waited.
        assert_eq!(
            u["reason"], "the listing passed its 20 s deadline before this was read",
            "{u}"
        );
    }

    let whole =
        p.a.run(&owner_read(&p.top, &["--gate", "--deadline-secs", "300"]));
    let verdict = whole.json();
    assert_eq!(verdict["unknown"], serde_json::json!([]));
    assert_eq!(verdict["pass"], true, "{verdict}");
    assert_eq!(whole.code, Some(0));
}

#[test]
fn a_small_deadline_still_ends_a_tree_read_on_time() {
    let p = pair();
    widen(&p, 150);
    p.s3.set_latency(std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    let out = p.a.run(&owner_read(
        &p.top,
        &["--format", "v1", "--deadline-secs", "5"],
    ));
    let took = started.elapsed();
    assert_eq!(out.code, Some(4), "{}{}", out.stdout, out.stderr);
    assert_eq!(out.json()["code"], "read_deadline");
    assert!(took.as_secs() < 10, "took {took:?}");
}

/// The session id of the child and of each of its copies, as the bucket
/// holds them.
fn session_ids(p: &Pair) -> Vec<String> {
    p.s3.keys()
        .into_iter()
        .filter(|k| k.contains(&p.child) && k.ends_with(".state.jsonl"))
        .map(|k| {
            let log = String::from_utf8(p.s3.object(&k).unwrap()).unwrap();
            let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
            header["session_id"].as_str().unwrap().to_string()
        })
        .collect()
}

#[test]
fn a_widened_tree_gives_every_child_a_session_id_of_its_own() {
    // The read lists a session id and decision id once, so two children
    // with one id would leave a question out of its count.
    let widened: [fn(&Pair, usize); 2] = [widen, widen_apart];
    for widened in widened {
        for end in ["0001", "ffff"] {
            let p = pair();
            let id = session_ids(&p).remove(0);
            let ending = format!("{}{end}", &id[..id.len() - 4]);
            for key in p.s3.keys() {
                let body = String::from_utf8(p.s3.object(&key).unwrap()).unwrap();
                if body.contains(&id) {
                    p.s3.put(&key, body.replace(&id, &ending).as_bytes());
                }
            }
            widened(&p, 4);
            let ids = session_ids(&p);
            assert_eq!(ids.len(), 4, "{ids:?}");
            assert!(ids.contains(&ending), "{ids:?}");
            let different: std::collections::BTreeSet<&String> = ids.iter().collect();
            assert_eq!(different.len(), 4, "{ids:?}");
        }
    }
}

#[test]
fn a_copy_never_takes_the_ending_it_was_made_from() {
    for own in ["ab0000", "ab0001", "ab0027", "abffff"] {
        let mut all: std::collections::BTreeSet<String> =
            (1..150).map(|i| nth_after(own, i)).collect();
        assert_eq!(all.len(), 149, "{own}: two copies share an ending");
        assert!(all.insert(own.to_string()), "{own}: a copy has it too");
    }
}

#[test]
fn raisers_looked_up_past_a_passed_deadline_are_named_not_waited_for() {
    // An entry about a question sends the read looking for where its
    // raiser stands, one raiser after another, once the walk is over. With
    // enough of them on another machine that outlasts the command's
    // deadline, which used to end the read with nothing.
    let p = pair();
    let identity = p.b.ask(&p.child, "which-region", "person:owner");
    let id = identity.split_once('/').unwrap().1;
    p.b.ok(&[
        "decisions",
        "settle-on-intent",
        &p.child,
        id,
        "--in",
        &p.child,
        "--by",
        "session",
        "--words",
        "go with the nearest",
        "--source-link",
        "https://example.invalid/m/1",
    ]);
    widen(&p, 40);
    // A session read under way when they stop is waited for. At 200 ms a
    // request one takes about 2 s, with a second's retry of what isn't there,
    // and 40 s leaves 4 s for it.
    p.s3.set_latency(std::time::Duration::from_millis(200));
    let read = p.a.ok(&owner_read(
        &p.top,
        &["--format", "v1", "--deadline-secs", "40"],
    ));
    assert_eq!(identities(&read).len(), 40, "{read}");
    let late: Vec<&Value> = unread(&read)
        .iter()
        .filter(|u| u["part"].as_str().unwrap().starts_with("place of "))
        .collect();
    assert!(!late.is_empty(), "every raiser was looked up in time");
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    for u in late {
        let part = u["part"].as_str().unwrap();
        assert!(
            part.starts_with(&format!("place of {bp}/{}", p.child)),
            "{u}"
        );
        assert_eq!(u["machine"], "machine-b", "{u}");
    }
}

#[test]
fn a_raiser_is_looked_up_where_the_walk_found_it_however_many_prefixes_there_are() {
    // Children dispatched into a clone each have a prefix each. Trying one
    // prefix after another for a raiser costs over a second for every
    // child before it, so a single lookup could outlast the deadline and
    // end the read with nothing.
    let p = pair();
    let identity = p.b.ask(&p.child, "which-region", "person:owner");
    let id = identity.split_once('/').unwrap().1;
    widen_apart(&p, 60);
    let settled = format!("{}-059", p.child);
    p.a.ok(&[
        "decisions",
        "settle-on-intent",
        &settled,
        id,
        "--in",
        &p.top,
        "--by",
        "session",
        "--words",
        "go with the nearest",
        "--source-link",
        "https://example.invalid/m/1",
    ]);
    p.s3.set_latency(std::time::Duration::from_millis(100));
    let read = p.a.ok(&owner_read(
        &p.top,
        &["--format", "v1", "--deadline-secs", "60"],
    ));
    assert_eq!(unread(&read), &Vec::<Value>::new());
    assert_eq!(identities(&read).len(), 60, "{read}");
    let items = read["items"].as_array().unwrap();
    let item = items.iter().find(|i| i["raised_by"] == settled.as_str());
    assert_eq!(item.unwrap()["kind"], "settled-on-intent", "{item:?}");
}
