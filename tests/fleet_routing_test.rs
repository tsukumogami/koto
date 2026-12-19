//! Routing a raise and a pass-up on the fleet tree: with no recipient a
//! question goes to the live owner of the raiser's anchor (its dispatcher,
//! that dispatcher's live successor, or the next live dispatcher up), and
//! a named session or anchor recipient must be in the raiser's tree.
//!
//! The tests run two scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`, so the owner and the raiser are often on different
//! machines.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::Value;

/// The anchor for `harness` on `home`, dispatched by `dispatcher` on `on`,
/// opened with an observed key so it can be closed.
fn child(home: &Home, harness: &str, dispatcher: &str, on: &Home, s3: &FakeS3) -> String {
    let prefix = prefix_of(s3, on, dispatcher);
    home.anchor_with(
        harness,
        &[
            ("KOTO_DISPATCHER_ANCHOR", dispatcher),
            ("KOTO_DISPATCHER_PREFIX", &prefix),
        ],
        &["--observed-key", "k"],
    )
}

/// A root anchor that can be closed.
fn root(home: &Home, harness: &str) -> String {
    home.anchor_with(harness, &[], &["--observed-key", "k"])
}

fn id_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().1
}

/// The recipient `decisions show` reports stored on the question.
fn stored_recipient(home: &Home, session: &str, identity: &str) -> String {
    let show = home.ok(&["decisions", "show", session, id_of(identity)]);
    show["decision"]["subject"]["recipient"]
        .as_str()
        .unwrap_or_else(|| panic!("no recipient: {show}"))
        .to_string()
}

/// The addressee history `decisions history` reports.
fn addressees(home: &Home, identity: &str) -> Vec<String> {
    let doc = home.ok(&["decisions", "history", identity]);
    doc["addressees"]
        .as_array()
        .unwrap_or_else(|| panic!("no addressees: {doc}"))
        .iter()
        .map(label)
        .collect()
}

/// `kind:name` of a recipient as the JSON prints it, whichever shape.
fn label(a: &Value) -> String {
    if let Some(s) = a.as_str() {
        return s.to_string();
    }
    let kind = a["kind"].as_str().unwrap_or_default();
    let name = a["name"]
        .as_str()
        .or_else(|| a["handle"].as_str())
        .unwrap_or_default();
    format!("{kind}:{name}")
}

fn readdress(home: &Home, raiser: &str, identity: &str, at: &str, to: Option<&str>) -> Out {
    let mut args = vec![
        "decisions",
        "readdress",
        raiser,
        id_of(identity),
        "--in",
        at,
        "--by",
        "session",
    ];
    if let Some(to) = to {
        args.extend(["--to", to]);
    }
    home.run(&args)
}

/// Every file under `dir`, with its bytes.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            out.extend(files(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push((path, bytes));
        }
    }
    out.sort();
    out
}

/// What a refused command must leave as it was: the bucket's keys and the
/// session's local files, each named by path with its bytes.
#[derive(PartialEq)]
struct Written(Vec<String>, Vec<(PathBuf, Vec<u8>)>);

impl std::fmt::Debug for Written {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files: Vec<String> = self
            .1
            .iter()
            .map(|(p, b)| format!("{} ({} bytes)", p.display(), b.len()))
            .collect();
        write!(f, "keys {:?}\nfiles {files:?}", self.0)
    }
}

/// The session's log and context are compared; the sync bookkeeping a read
/// refreshes beside them, and lock files, are not writes.
fn written(s3: &FakeS3, home: &Home, session: &str) -> Written {
    let mut keys = s3.keys();
    keys.sort();
    let kept = files(&home.home.join(".koto/sessions").join(session))
        .into_iter()
        .filter(|(p, _)| {
            let p = p.to_string_lossy();
            !p.ends_with(".lock") && (p.contains("/ctx/") || p.ends_with(".state.jsonl"))
        })
        .collect();
    Written(keys, kept)
}

fn refused(out: &Out, code: &str) -> Value {
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    let text = if out.stdout.trim().is_empty() {
        &out.stderr
    } else {
        &out.stdout
    };
    let v: Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", out.stdout, out.stderr));
    assert_eq!(v["code"], code, "{v}");
    v
}

#[test]
fn a_raise_with_no_recipient_waits_on_the_live_dispatcher() {
    let p = pair();
    let id = p.b.raise_to(&p.child, "which-way", None);
    assert_eq!(
        stored_recipient(&p.b, &p.child, &id),
        format!("session:{}", p.top)
    );
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id.clone()]);
    assert_eq!(
        read["items"][0]["waiting_on"],
        format!("session:{}", p.top).as_str()
    );
}

#[test]
fn a_workflow_held_by_an_anchor_raises_to_the_anchors_dispatcher() {
    let p = pair();
    p.b.held("w", &p.child);
    let id = p.b.raise_to("w", "which-way", None);
    assert_eq!(
        stored_recipient(&p.b, "w", &id),
        format!("session:{}", p.top)
    );
}

/// top on A dispatches mid, which holds workflow wm; mid2, dispatched by
/// top, holds wm2, which continues wm (`koto init --continues
/// --supersede`, so in mid's own workspace); then mid closes. mid and mid2
/// are on home A when `on_a` and on home B otherwise, and worker,
/// dispatched by mid, is on the other home, so its raise reads the
/// successor across homes.
fn ended_with_successor(on_a: bool) {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let (on, other) = if on_a { (&a, &b) } else { (&b, &a) };
    let top = root(&a, "top");
    let mid = child(on, "mid", &top, &a, &s3);
    on.held("wm", &mid);
    let worker = child(other, "worker", &mid, on, &s3);
    let mid2 = child(on, "mid2", &top, &a, &s3);
    on.continues(&mid2, "wm2", "wm");
    on.close("mid", "k");

    let id = other.raise_to(&worker, "which-way", None);
    assert_eq!(
        stored_recipient(other, &worker, &id),
        format!("session:{mid2}")
    );
}

#[test]
fn an_ended_dispatcher_hands_the_question_to_its_successor() {
    ended_with_successor(true);
}

#[test]
fn an_ended_dispatcher_hands_the_question_to_a_successor_on_the_other_home() {
    ended_with_successor(false);
}

#[test]
fn an_ended_dispatcher_with_no_successor_climbs_to_the_next_live_one() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let mid = child(&a, "mid", &top, &a, &s3);
    let worker = child(&b, "worker", &mid, &a, &s3);
    a.close("mid", "k");
    let id = b.raise_to(&worker, "which-way", None);
    assert_eq!(stored_recipient(&b, &worker, &id), format!("session:{top}"));
}

#[test]
fn with_nothing_live_above_the_raise_is_refused_naming_the_climb() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let mid = child(&a, "mid", &top, &a, &s3);
    let worker = child(&b, "worker", &mid, &a, &s3);
    a.close("mid", "k");
    a.close("top", "k");
    let before = written(&s3, &b, &worker);
    let out = b.raise_run(&worker, "which-way", None);
    let v = refused(&out, "no_live_owner");
    assert_eq!(v["climbed"], serde_json::json!([mid, top]), "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(error.contains(&mid) && error.contains(&top), "{error}");
    assert_eq!(written(&s3, &b, &worker), before);
}

#[test]
fn a_pass_up_with_no_recipient_goes_to_the_recorders_live_owner() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let mid = child(&b, "mid", &top, &a, &s3);
    let worker = child(&b, "worker", &mid, &b, &s3);
    let id = b.raise_to(&worker, "which-way", None);
    assert_eq!(stored_recipient(&b, &worker, &id), format!("session:{mid}"));

    let out = readdress(&b, &worker, &id, &mid, None);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let printed = out.json();
    assert_eq!(printed["decision"]["subject"]["route"], "tree", "{printed}");
    assert_eq!(
        addressees(&b, &id),
        vec![format!("session:{mid}"), format!("session:{top}")]
    );
}

#[test]
fn a_pass_up_with_nothing_live_above_the_recorder_is_refused() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let mid = child(&b, "mid", &top, &a, &s3);
    let worker = child(&b, "worker", &mid, &b, &s3);
    let id = b.raise_to(&worker, "which-way", None);
    a.close("top", "k");
    let before = written(&s3, &b, &mid);
    let v = refused(&readdress(&b, &worker, &id, &mid, None), "no_live_owner");
    assert_eq!(v["climbed"], serde_json::json!([top]), "{v}");
    assert_eq!(written(&s3, &b, &mid), before);
}

#[test]
fn a_named_recipient_in_the_tree_is_taken_on_either_home() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let sibling = child(&a, "sibling", &top, &a, &s3);
    let mid = child(&b, "mid", &top, &a, &s3);
    let worker = child(&b, "worker", &mid, &b, &s3);

    // A raise straight to an anchor on the other home.
    let to = format!("anchor:{sibling}");
    let raised = b.raise_to(&worker, "ask-sibling", Some(&to));
    assert_eq!(stored_recipient(&b, &worker, &raised), to);

    // A pass-up to a session on the other home, which a later read applies.
    let id = b.raise_to(&worker, "which-way", None);
    let to = format!("session:{sibling}");
    let out = readdress(&b, &worker, &id, &mid, Some(&to));
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        addressees(&b, &id),
        vec![format!("session:{mid}"), to.clone()]
    );
    let read = a.fleet_read(&top);
    let item = read["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["identity"] == id.as_str())
        .unwrap_or_else(|| panic!("{id} not listed: {read}"));
    assert_eq!(item["waiting_on"], to.as_str());
}

#[test]
fn person_owner_is_taken_whatever_the_tree() {
    let p = pair();
    let id = p.b.ask_to(&p.child, "which-way", Some("person:owner"));
    assert_eq!(stored_recipient(&p.b, &p.child, &id), "person:owner");
    // A pass-up to the person.
    let worker = child(&p.b, "worker", &p.child, &p.b, &p.s3);
    // The question carries its packet, and the dispatcher passing it up
    // cites its own undecided attempt at it.
    let packet = fleet_home::packet_subject("again");
    let raised = p.b.run(&[
        "decisions",
        "record",
        &worker,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=again",
        "--subject",
        "text=again?",
        "--subject",
        &packet,
        "--by",
        "session",
    ]);
    assert_eq!(raised.code, Some(0), "{}\n{}", raised.stdout, raised.stderr);
    let raised = raised.json();
    let id = format!(
        "{}/{}",
        raised["decision"]["session"]["id"].as_str().unwrap(),
        raised["id"].as_str().unwrap()
    );
    let on = format!("{worker}:{}", id_of(&id));
    let basis = p.b.attempt(&p.child, "again", Some(&on));
    let out = p.b.run(&[
        "decisions",
        "readdress",
        &worker,
        id_of(&id),
        "--in",
        &p.child,
        "--by",
        "session",
        "--to",
        "person:owner",
        "--basis",
        &basis,
    ]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        addressees(&p.b, &id),
        vec![format!("session:{}", p.child), "person:owner".to_string()]
    );
}

#[test]
fn a_recipient_in_another_tree_is_refused_by_name() {
    let p = pair();
    let other = p.a.anchor("other", &[]);
    let to = format!("session:{other}");
    let before = written(&p.s3, &p.b, &p.child);
    let v = refused(
        &p.b.raise_run(&p.child, "which-way", Some(&to)),
        "recipient_outside_tree",
    );
    assert_eq!(v["recipient"], to.as_str());
    assert_eq!(v["field"], "subject.recipient");
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains(&other) && error.contains("outside the tree"),
        "{error}"
    );
    assert_eq!(written(&p.s3, &p.b, &p.child), before);

    // The same for a pass-up.
    let worker = child(&p.b, "worker", &p.child, &p.b, &p.s3);
    let id = p.b.raise_to(&worker, "q", None);
    let before = written(&p.s3, &p.b, &p.child);
    let to = format!("anchor:{other}");
    let v = refused(
        &readdress(&p.b, &worker, &id, &p.child, Some(&to)),
        "recipient_outside_tree",
    );
    assert_eq!(v["field"], "to");
    assert_eq!(v["recipient"], to.as_str());
    assert_eq!(written(&p.s3, &p.b, &p.child), before);
}

#[test]
fn a_recipient_with_no_session_is_refused_by_name() {
    let p = pair();
    let before = written(&p.s3, &p.b, &p.child);
    let v = refused(
        &p.b.raise_run(&p.child, "which-way", Some("session:nowhere")),
        "recipient_unknown",
    );
    assert_eq!(v["recipient"], "session:nowhere");
    assert!(v["error"].as_str().unwrap().contains("nowhere"), "{v}");
    assert_eq!(written(&p.s3, &p.b, &p.child), before);
}

/// Unheld workflows keep the dispatched-by rules: the pass-up stores the
/// dispatcher it was judged against, and no tree route.
#[test]
fn a_pass_up_judged_against_its_stored_dispatcher_still_applies() {
    let s3 = FakeS3::start(BUCKET);
    let b = Home::new(&s3, "machine-b");
    let template = b.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let t = template.to_str().unwrap();
    b.ok_init(&["init", "director", "--template", t]);
    b.ok_init(&[
        "init",
        "boss",
        "--template",
        t,
        "--dispatched-by",
        "director",
    ]);
    b.ok_init(&["init", "w", "--template", t, "--dispatched-by", "boss"]);
    let id = b.raise("w", "which-way", "session:boss");
    let out = readdress(&b, "w", &id, "boss", Some("session:director"));
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let subject = &out.json()["decision"]["subject"];
    assert_eq!(subject["dispatcher"], "director", "{subject}");
    assert!(subject.get("route").is_none(), "{subject}");
    assert_eq!(
        addressees(&b, &id),
        vec!["session:boss".to_string(), "session:director".to_string()]
    );
}

#[test]
fn the_limit_of_twenty_to_the_owner_still_holds() {
    let p = pair();
    for i in 0..20 {
        p.b.ask_to(&p.child, &format!("q{i}"), Some("person:owner"));
    }
    let out = p.b.ask_run(&p.child, "one-more", Some("person:owner"));
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    assert!(
        format!("{}{}", out.stdout, out.stderr).contains("twenty"),
        "{}",
        out.stdout
    );
    // A raise routed to the dispatcher isn't one of the twenty.
    p.b.raise_to(&p.child, "to-the-dispatcher", None);
}

/// top and l1 on A, l2 and l3 on B, with siblings at every level holding
/// workflows; routing from l3 lists nothing beside a sibling.
#[test]
fn routing_reads_only_the_named_chains() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let l1 = child(&a, "l1", &top, &a, &s3);
    let l2 = child(&b, "l2", &l1, &a, &s3);
    let l3 = child(&b, "l3", &l2, &b, &s3);
    let mut siblings = Vec::new();
    for (home, harness, above, on) in [
        (&a, "s1", &top, &a),
        (&b, "s2", &l1, &a),
        (&b, "s3", &l2, &b),
        (&a, "s4", &top, &a),
    ] {
        let s = child(home, harness, above, on, &s3);
        home.held(&format!("w-{harness}"), &s);
        siblings.push(s);
    }
    b.held("w3", &l3);

    s3.clear_requests();
    b.raise_to(&l3, "to-owner", None);
    b.raise_to(&l3, "to-top", Some(&format!("session:{top}")));
    let lists: Vec<String> = s3
        .requests()
        .into_iter()
        .filter_map(|r| r.list_prefix)
        .collect();
    for s in &siblings {
        assert!(
            !lists.iter().any(|l| l.contains(&format!("/{s}/"))),
            "a list beside {s}: {lists:?}"
        );
    }
}

/// The close session stays on the closing host, so a close is published
/// beside the anchor for other machines to read.
#[test]
fn a_close_is_published_beside_the_anchor() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let worker = child(&b, "worker", &top, &a, &s3);
    let id = b.ask_to(&worker, "which-way", Some("person:owner"));
    b.close("worker", "k");
    let key = format!("{}/{worker}/ctx/koto/closed", prefix_of(&s3, &b, &worker));
    let body: Value = serde_json::from_slice(
        &s3.object(&key)
            .unwrap_or_else(|| panic!("no marker at {key}: {:?}", s3.keys())),
    )
    .unwrap();
    assert_eq!(body["v"], 1);
    assert_eq!(body["machine"], "machine-b");
    let header = std::fs::read_to_string(
        b.home
            .join(".koto/sessions")
            .join(&worker)
            .join(format!("koto-{worker}.state.jsonl")),
    )
    .unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    assert_eq!(body["anchor_session_id"], header["session_id"]);

    let read = a.fleet_read(&top);
    assert_eq!(identities(&read), vec![id]);
    assert_eq!(read["items"][0]["raiser_ended"], true, "{read}");
}

impl Home {
    fn ok_init(&self, args: &[&str]) {
        let out = self.run(args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }
}
