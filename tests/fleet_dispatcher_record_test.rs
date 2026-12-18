//! An anchor's dispatcher record after creation: a recorded `continues`
//! moving the successor's anchor under its predecessor's current
//! dispatcher, a launcher's correction (`koto session anchor correct`), and
//! an owner's adoption (`koto session link --adopted-by`). Each change
//! appends a `dispatcher_corrected` event, which `koto session origin` and
//! the fleet walk read as the dispatcher, and writes the anchor's
//! dispatched pointer under its new dispatcher, create-only and owed when
//! it fails.
//!
//! Every test runs scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`; see `support/fleet_home.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::Value;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

/// Every event in `name`'s state file in the bucket, under `prefix`.
fn bucket_events(s3: &FakeS3, prefix: &str, name: &str) -> Vec<Value> {
    let key = format!("{prefix}/{name}/koto-{name}.state.jsonl");
    let bytes = s3
        .object(&key)
        .unwrap_or_else(|| panic!("{key} isn't in the bucket"));
    String::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("type").is_some())
        .collect()
}

/// The `dispatcher_corrected` payloads in `name`'s state file in the
/// bucket.
fn corrections(s3: &FakeS3, prefix: &str, name: &str) -> Vec<Value> {
    bucket_events(s3, prefix, name)
        .into_iter()
        .filter(|e| e["type"] == "dispatcher_corrected")
        .map(|e| e["payload"].clone())
        .collect()
}

/// `koto session origin <name>`'s `origin` on `home`.
fn origin(home: &Home, name: &str) -> Value {
    home.ok(&["session", "origin", name])["origin"].clone()
}

fn dispatcher(home: &Home, name: &str) -> String {
    let o = origin(home, name);
    assert_eq!(o["state"], "dispatched", "{o}");
    o["dispatcher"].as_str().unwrap().to_string()
}

fn owed_mark(home: &Home, anchor: &str) -> PathBuf {
    home.home.join(".koto/fleet/owed").join(anchor)
}

/// `koto session anchor correct` on `home`.
fn correct(home: &Home, anchor: &str, old: &str, new: &str, prefix: Option<&str>) -> Out {
    let mut args = vec![
        "session".to_string(),
        "anchor".to_string(),
        "correct".to_string(),
        format!("--anchor={anchor}"),
        format!("--old={old}"),
        format!("--new={new}"),
    ];
    if let Some(p) = prefix {
        args.push(format!("--new-prefix={p}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    home.run(&args)
}

/// The `key=value` line `key` of `out`.
fn line<'o>(out: &'o Out, key: &str) -> &'o str {
    out.stdout
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}= line: {}\n{}", out.stdout, out.stderr))
}

/// `koto session link <anchor> --adopted-by <adopter>` on `home`; the
/// adopter is an anchor in `home`'s own workspace.
fn adopt(home: &Home, anchor: &str, adopter: &str) -> Out {
    home.run(&["session", "link", anchor, "--adopted-by", adopter])
}

fn assert_code(out: &Out, code: i32) {
    assert_eq!(
        out.code,
        Some(code),
        "stdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );
}

/// A lane across two homes. On home A: manager M. On home B: worker W1
/// dispatched by M holding workflow `wf1`, and successor W2, launched
/// from W1's shell (so its creation event names W1), holding workflow
/// `wf2`. A continues relation is recorded in one workspace, so the
/// predecessor and successor share home B; M, the dispatcher a continues
/// moves W2 under, is in home A's workspace.
struct Lane {
    s3: FakeS3,
    a: Home,
    b: Home,
    m: String,
    w1: String,
    w2: String,
    ap: String,
    bp: String,
}

fn lane() -> Lane {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let m = a.anchor("m", &[]);
    let w1 = b.child_of("w1", &m, &a, &s3);
    b.held("wf1", &w1);
    let w2 = b.child_of("w2", &w1, &b, &s3);
    b.held("wf2", &w2);
    let ap = workspace_prefix(&a.ws);
    let bp = workspace_prefix(&b.ws);
    Lane {
        s3,
        a,
        b,
        m,
        w1,
        w2,
        ap,
        bp,
    }
}

// ---------------------------------------------------------------------
// Correction on continues
// ---------------------------------------------------------------------

#[test]
fn continues_moves_the_successor_under_its_predecessors_dispatcher() {
    let l = lane();
    assert_eq!(dispatcher(&l.b, &l.w2), l.w1);
    l.b.continues(&l.w2, "wf2b", "wf1");

    let o = origin(&l.b, &l.w2);
    assert_eq!(o["dispatcher"], l.m.as_str(), "{o}");
    assert_eq!(o["dispatcher_kind"], "anchor", "{o}");
    assert_eq!(o["dispatcher_prefix"], l.ap.as_str(), "{o}");
    assert_eq!(o["changed_by"], "continues", "{o}");
}

#[test]
fn init_continues_under_koto_anchor_moves_that_anchor_too() {
    let l = lane();
    let w4 = l.b.child_of("w4", &l.w1, &l.b, &l.s3);
    let template = l.b.ws.join("work.md");
    let out = l.b.run_env(
        &[("KOTO_ANCHOR", w4.as_str())],
        &[
            "init",
            "wf4",
            "--template",
            template.to_str().unwrap(),
            "--continues",
            "wf1",
            "--supersede",
        ],
    );
    assert_code(&out, 0);
    assert_eq!(dispatcher(&l.b, &w4), l.m);
    assert_eq!(corrections(&l.s3, &l.bp, &w4)[0]["cause"], "continues");
}

#[test]
fn continues_appends_a_correction_readable_from_the_other_home() {
    let l = lane();
    l.b.continues(&l.w2, "wf2b", "wf1");
    // The event is in W2's state file in the bucket, which home A reads.
    let c = corrections(&l.s3, &l.bp, &l.w2);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["old"], l.w1.as_str());
    assert_eq!(c[0]["new"], l.m.as_str());
    assert_eq!(c[0]["new_prefix"], l.ap.as_str());
    assert_eq!(c[0]["cause"], "continues");
    // And a walk from home A takes it as W2's record: see the next test.
}

#[test]
fn after_continues_the_read_at_the_new_dispatcher_lists_the_question_and_the_old_one_doesnt() {
    let l = lane();
    let id = l.b.ask(&l.w2, "which-way", "person:owner");
    assert_eq!(identities(&l.b.fleet_read(&l.w1)), vec![id.clone()]);
    assert!(identities(&l.a.fleet_read(&l.m)).contains(&id));

    l.b.continues(&l.w2, "wf2b", "wf1");
    let new_key = pointer_key(&l.ap, &l.m, &l.bp, &l.w2);
    let old_key = pointer_key(&l.bp, &l.w1, &l.bp, &l.w2);
    assert!(l.s3.object(&new_key).is_some(), "{:?}", l.s3.keys());

    let at_m = l.a.fleet_read(&l.m);
    assert!(identities(&at_m).contains(&id), "{at_m}");
    let at_w1 = l.b.fleet_read(&l.w1);
    assert!(!identities(&at_w1).contains(&id), "{at_w1}");
    // The pointer under W1 is ignored, not deleted.
    assert!(l.s3.object(&old_key).is_some());
}

#[test]
fn the_successor_takes_the_predecessors_corrected_dispatcher() {
    // W1 and W2 on home B, M and M2 on home A; W1's record is corrected
    // from M to M2 before W2 records continues.
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let ap = workspace_prefix(&a.ws);
    let m = a.anchor("m", &[]);
    let m2 = a.anchor("m2", &[]);
    let w1 = b.child_of("w1", &m, &a, &s3);
    b.held("wf1", &w1);
    let w2 = b.child_of("w2", &w1, &b, &s3);
    b.held("wf2", &w2);
    assert_code(&correct(&b, &w1, &m, &m2, Some(&ap)), 0);
    assert_eq!(dispatcher(&b, &w1), m2);

    b.continues(&w2, "wf2b", "wf1");
    assert_eq!(dispatcher(&b, &w2), m2);
    let c = corrections(&s3, &workspace_prefix(&b.ws), &w2);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["new"], m2.as_str());
    assert_eq!(c[0]["new_prefix"], ap.as_str());
}

#[test]
fn the_successor_takes_the_predecessors_adopter() {
    let l = lane();
    let o = l.b.anchor("owner", &[]);
    assert_code(&adopt(&l.b, &l.w1, &o), 0);
    l.b.continues(&l.w2, "wf2b", "wf1");
    assert_eq!(dispatcher(&l.b, &l.w2), o);
    let c = corrections(&l.s3, &l.bp, &l.w2);
    assert_eq!(c[0]["new"], o.as_str(), "{c:?}");
}

#[test]
fn a_predecessor_with_no_dispatcher_leaves_the_successor_as_it_was() {
    let s3 = FakeS3::start(BUCKET);
    let b = Home::new(&s3, "machine-b");
    let w1 = b.anchor("w1", &[]);
    b.held("wf1", &w1);
    let w2 = b.child_of("w2", &w1, &b, &s3);
    b.held("wf2", &w2);
    b.continues(&w2, "wf2b", "wf1");
    assert_eq!(dispatcher(&b, &w2), w1);
    assert!(origin(&b, &w2).get("changed_by").is_none());
    assert!(corrections(&s3, &workspace_prefix(&b.ws), &w2).is_empty());
}

#[test]
fn a_successor_already_under_the_dispatcher_writes_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let ap = workspace_prefix(&a.ws);
    let bp = workspace_prefix(&b.ws);
    let m = a.anchor("m", &[]);
    let w1 = b.child_of("w1", &m, &a, &s3);
    b.held("wf1", &w1);
    let w2 = b.child_of("w2", &m, &a, &s3);
    b.held("wf2", &w2);
    let root = format!("{ap}/{m}/ctx/koto/dispatched/");
    let before = s3.keys_under(&root);
    let body = s3.object(&pointer_key(&ap, &m, &bp, &w2)).unwrap();
    s3.clear_requests();

    b.continues(&w2, "wf2b", "wf1");
    assert!(corrections(&s3, &bp, &w2).is_empty());
    assert_eq!(s3.keys_under(&root), before);
    assert_eq!(s3.object(&pointer_key(&ap, &m, &bp, &w2)).unwrap(), body);
    let puts: Vec<_> = s3
        .requests()
        .into_iter()
        .filter(|r| r.method == "PUT" && r.key.contains("/ctx/koto/dispatched/"))
        .collect();
    assert!(puts.is_empty(), "{puts:?}");
}

#[test]
fn refused_continues_still_exit_2_and_correct_nothing() {
    let l = lane();
    // A close record on home B.
    l.b.anchor_with("gone", &[], &["--observed-key=k"]);
    l.b.close("gone", "k");

    for pred in [
        "a~1",
        "wf2b",
        "no-such-session",
        l.w1.as_str(),
        "anchor-gone-closed",
    ] {
        let out = l.b.continues_run(&l.w2, "wf2b", pred);
        assert_code(&out, 2);
        assert!(corrections(&l.s3, &l.bp, &l.w2).is_empty(), "{pred}");
        assert_eq!(dispatcher(&l.b, &l.w2), l.w1, "{pred}");
    }
    let continues =
        l.s3.keys_under(&format!("{}/wf2b/ctx/koto/links/continues/", l.bp));
    assert!(continues.is_empty(), "{continues:?}");
}

// ---------------------------------------------------------------------
// The correction command
// ---------------------------------------------------------------------

#[test]
fn a_matching_correction_is_recorded_and_origin_reports_the_new_dispatcher() {
    let l = lane();
    let out = correct(&l.b, &l.w2, &l.w1, &l.m, Some(&l.ap));
    assert_code(&out, 0);
    assert_eq!(line(&out, "anchor"), l.w2);
    assert_eq!(line(&out, "dispatcher"), l.m);
    assert_eq!(line(&out, "corrected"), "yes");
    let o = origin(&l.b, &l.w2);
    assert_eq!(o["dispatcher"], l.m.as_str(), "{o}");
    assert_eq!(o["changed_by"], "correction", "{o}");
    let c = corrections(&l.s3, &l.bp, &l.w2);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0]["old"], l.w1.as_str());
    assert_eq!(c[0]["new"], l.m.as_str());
    assert_eq!(c[0]["cause"], "correction");
}

#[test]
fn a_mismatched_old_exits_2_naming_the_recorded_dispatcher() {
    let l = lane();
    let out = correct(&l.b, &l.w2, &l.m, &l.m, Some(&l.ap));
    assert_code(&out, 2);
    let err = out.json();
    assert_eq!(err["recorded"], l.w1.as_str(), "{err}");
    assert!(
        err["error"]
            .as_str()
            .unwrap()
            .contains(&format!("the recorded dispatcher is '{}'", l.w1)),
        "{err}"
    );
    assert!(corrections(&l.s3, &l.bp, &l.w2).is_empty());
    assert_eq!(dispatcher(&l.b, &l.w2), l.w1);
}

#[test]
fn a_correction_to_the_current_dispatcher_writes_nothing() {
    let l = lane();
    let out = correct(&l.b, &l.w2, &l.w1, &l.w1, None);
    assert_code(&out, 0);
    assert_eq!(line(&out, "corrected"), "no");
    assert!(corrections(&l.s3, &l.bp, &l.w2).is_empty());
}

#[test]
fn a_bad_new_dispatcher_exits_2_and_writes_nothing() {
    let l = lane();
    for (new, prefix) in [
        ("a~1", Some(l.ap.as_str())),
        (l.w2.as_str(), None),
        ("anchor-nowhere", Some(l.ap.as_str())),
        // M lives in home A's workspace: without its prefix it names no
        // anchor in W2's own.
        (l.m.as_str(), None),
        // The workflow `wf1` is a session but not an anchor.
        ("wf1", Some(l.ap.as_str())),
        (l.m.as_str(), Some("not-a-prefix")),
    ] {
        let out = correct(&l.b, &l.w2, &l.w1, new, prefix);
        assert_code(&out, 2);
        assert!(corrections(&l.s3, &l.bp, &l.w2).is_empty(), "{new}");
    }
    assert_eq!(dispatcher(&l.b, &l.w2), l.w1);
}

#[test]
fn a_dispatcher_in_another_workspace_is_recorded_and_pointed_to_under_its_prefix() {
    let l = lane();
    assert_ne!(l.ap, l.bp);
    assert_code(&correct(&l.b, &l.w2, &l.w1, &l.m, Some(&l.ap)), 0);
    let key = pointer_key(&l.ap, &l.m, &l.bp, &l.w2);
    let body: Value = serde_json::from_slice(&l.s3.object(&key).unwrap()).unwrap();
    assert_eq!(body["machine"], "machine-b");
    assert_eq!(
        corrections(&l.s3, &l.bp, &l.w2)[0]["new_prefix"],
        l.ap.as_str()
    );
    let id = l.b.ask(&l.w2, "which-way", "person:owner");
    assert!(identities(&l.a.fleet_read(&l.m)).contains(&id));
}

// ---------------------------------------------------------------------
// Adoption
// ---------------------------------------------------------------------

#[test]
fn an_adopted_by_link_makes_the_adopter_the_dispatcher_ahead_of_a_correction() {
    let l = lane();
    let o = l.b.anchor("owner", &[]);
    assert_code(&correct(&l.b, &l.w2, &l.w1, &l.m, Some(&l.ap)), 0);
    let out = adopt(&l.b, &l.w2, &o);
    assert_code(&out, 0);
    let printed = out.json();
    assert_eq!(printed["kind"], "adopted-by");
    assert_eq!(printed["written"], true);
    assert_eq!(printed["dispatcher_changed"], true);
    let got = origin(&l.b, &l.w2);
    assert_eq!(got["dispatcher"], o.as_str(), "{got}");
    assert_eq!(got["changed_by"], "adopted", "{got}");
    let link = format!("{}/{}/ctx/koto/links/adopted-by/{o}", l.bp, l.w2);
    assert!(l.s3.object(&link).is_some(), "{:?}", l.s3.keys());
}

#[test]
fn adoption_refuses_a_non_anchor_and_a_bad_adopter() {
    let l = lane();
    let o = l.b.anchor("owner", &[]);
    for (session, adopter) in [
        ("wf2", o.as_str()),
        (l.w2.as_str(), "a~1"),
        (l.w2.as_str(), l.w2.as_str()),
        (l.w2.as_str(), "anchor-nowhere"),
    ] {
        let out = adopt(&l.b, session, adopter);
        assert_code(&out, 2);
    }
    assert!(corrections(&l.s3, &l.bp, &l.w2).is_empty());
    assert!(l
        .s3
        .keys_under(&format!("{}/{}/ctx/koto/links/adopted-by/", l.bp, l.w2))
        .is_empty());
}

#[test]
fn after_adoption_the_adopter_lists_the_subtree_and_the_old_dispatcher_doesnt() {
    let l = lane();
    let o = l.b.anchor("owner", &[]);
    let w3 = l.b.child_of("w3", &l.w2, &l.b, &l.s3);
    let q2 = l.b.ask(&l.w2, "at-w2", "person:owner");
    let q3 = l.b.ask(&w3, "at-w3", "person:owner");
    let mut both = vec![q2, q3];
    both.sort();
    let mut before = identities(&l.b.fleet_read(&l.w1));
    before.sort();
    assert_eq!(before, both);

    assert_code(&adopt(&l.b, &l.w2, &o), 0);
    let mut at_o = identities(&l.b.fleet_read(&o));
    at_o.sort();
    assert_eq!(at_o, both);
    assert!(identities(&l.b.fleet_read(&l.w1)).is_empty());
}

#[test]
fn after_adoption_a_correction_and_continues_apply_against_the_adopter() {
    let l = lane();
    let o = l.b.anchor("owner", &[]);
    assert_code(&adopt(&l.b, &l.w2, &o), 0);

    // A correction naming the creation's dispatcher as old no longer
    // matches: the adopter is what is recorded.
    let out = correct(&l.b, &l.w2, &l.w1, &l.m, Some(&l.ap));
    assert_code(&out, 2);
    assert_eq!(out.json()["recorded"], o.as_str());

    // continues moves it on from the adopter.
    l.b.continues(&l.w2, "wf2b", "wf1");
    assert_eq!(dispatcher(&l.b, &l.w2), l.m);
    let c = corrections(&l.s3, &l.bp, &l.w2);
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[1]["old"], o.as_str());
    assert_eq!(c[1]["new"], l.m.as_str());

    // And a correction against the latest entry applies.
    assert_code(&correct(&l.b, &l.w2, &l.m, &o, Some(&l.bp)), 0);
    assert_eq!(dispatcher(&l.b, &l.w2), o);
}

// ---------------------------------------------------------------------
// Pointers and durability
// ---------------------------------------------------------------------

/// The dispatcher `how` moves W2 of `l` under, with its workspace prefix:
/// M in home A's workspace for a continues or a correction, and for an
/// adoption a new anchor in W2's own workspace, the one an adopter is
/// looked up in.
fn target<'l>(l: &'l Lane, how: &str) -> (String, String, &'l Home) {
    match how {
        "adopted" => (l.b.anchor("owner", &[]), l.bp.clone(), &l.b),
        _ => (l.m.clone(), l.ap.clone(), &l.a),
    }
}

/// Apply one of the three changes, moving W2 of `l` under `to`.
fn change(l: &Lane, how: &str, to: &str) -> Out {
    match how {
        "continues" => l.b.continues_run(&l.w2, "wf2b", "wf1"),
        "correction" => correct(&l.b, &l.w2, &l.w1, to, Some(&l.ap)),
        "adopted" => adopt(&l.b, &l.w2, to),
        _ => unreachable!(),
    }
}

#[test]
fn each_change_writes_the_new_pointer_as_a_conditional_create() {
    for how in ["continues", "correction", "adopted"] {
        let l = lane();
        let (to, tp, _) = target(&l, how);
        let key = pointer_key(&tp, &to, &l.bp, &l.w2);
        l.s3.clear_requests();
        assert_code(&change(&l, how, &to), 0);
        assert!(l.s3.object(&key).is_some(), "{how}");
        let puts: Vec<_> =
            l.s3.requests()
                .into_iter()
                .filter(|r| r.method == "PUT" && r.key == key)
                .collect();
        assert!(!puts.is_empty(), "{how}");
        assert!(
            puts.iter().all(|r| r.if_none_match.as_deref() == Some("*")),
            "{how}: {puts:?}"
        );
    }
}

#[test]
fn a_failed_pointer_write_is_owed_refuses_a_raise_and_is_repaired_by_the_next_command() {
    for how in ["continues", "correction", "adopted"] {
        let l = lane();
        let (to, tp, reader) = target(&l, how);
        let key = pointer_key(&tp, &to, &l.bp, &l.w2);
        l.s3.fail("PUT", &key, 503);
        let out = change(&l, how, &to);
        assert_code(&out, 0);
        assert!(out.stderr.contains(&key), "{how}: {}", out.stderr);
        // The record changed; the pointer is owed.
        assert_eq!(dispatcher(&l.b, &l.w2), to, "{how}");
        let mark: Value =
            serde_json::from_slice(&std::fs::read(owed_mark(&l.b, &l.w2)).unwrap()).unwrap();
        assert_eq!(mark["key"], key.as_str(), "{how}");

        let raised = l.b.ask_run(&l.w2, "which-way", Some("person:owner"));
        assert_code(&raised, 2);
        assert!(
            format!("{}{}", raised.stdout, raised.stderr).contains("pointer_owed"),
            "{how}"
        );

        l.s3.clear_faults();
        assert_code(&l.b.run(&["status", &l.w2]), 0);
        assert!(l.s3.object(&key).is_some(), "{how}");
        assert!(!owed_mark(&l.b, &l.w2).exists(), "{how}");
        let id = l.b.ask(&l.w2, "which-way", "person:owner");
        assert!(identities(&reader.fleet_read(&to)).contains(&id), "{how}");
    }
}

#[test]
fn an_existing_pointer_under_the_new_dispatcher_is_never_overwritten() {
    for how in ["continues", "correction", "adopted"] {
        let l = lane();
        let (to, tp, _) = target(&l, how);
        let key = pointer_key(&tp, &to, &l.bp, &l.w2);
        let planted = br#"{"v":1,"holder_session_id":"planted","machine":"elsewhere","at":"2026-12-01T00:00:00Z"}"#;
        l.s3.put(&key, planted);
        assert_code(&change(&l, how, &to), 0);
        assert_eq!(l.s3.object(&key).unwrap(), planted.to_vec(), "{how}");
        assert!(!owed_mark(&l.b, &l.w2).exists(), "{how}");
    }
}

#[test]
fn a_later_dispatched_by_link_changes_neither_origin_nor_the_walk() {
    let l = lane();
    let o = l.a.anchor("owner", &[]);
    assert_code(&correct(&l.b, &l.w2, &l.w1, &l.m, Some(&l.ap)), 0);
    let id = l.b.ask(&l.w2, "which-way", "person:owner");
    let out = l.b.run(&["session", "link", &l.w2, "--dispatched-by", &o]);
    assert_code(&out, 0);
    assert_eq!(dispatcher(&l.b, &l.w2), l.m);
    assert!(identities(&l.a.fleet_read(&o)).is_empty());
    assert!(identities(&l.a.fleet_read(&l.m)).contains(&id));

    // On an anchor whose creating event still stands, too.
    let fresh = lane();
    let o = fresh.a.anchor("owner", &[]);
    let out = fresh
        .b
        .run(&["session", "link", &fresh.w2, "--dispatched-by", &o]);
    assert_code(&out, 0);
    assert_eq!(dispatcher(&fresh.b, &fresh.w2), fresh.w1);
}
