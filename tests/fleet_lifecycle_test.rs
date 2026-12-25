//! A question's lifecycle on the decision record: `carried`, `moot` and
//! `settled-on-intent`, a raise's `key` and `links_to`, the `written_by`
//! koto stamps on every entry, the writer rules every read applies, the
//! combined read's `kind`, `key` and `links`, the bounded reads behind
//! `answer` and the lifecycle commands, and `decisions open --gate`.
//!
//! The tests run two scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`, so the raiser, its manager and the reader are
//! often on different machines.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use prompt_fixture as fx;
use serde_json::{json, Value};

/// A root anchor that can be closed.
fn root(home: &Home, harness: &str) -> String {
    home.anchor_with(harness, &[], &["--observed-key", "k"])
}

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

/// top on A dispatches mgr on A; mgr dispatches the sibling workers
/// `worker` and `sib` on B.
struct Fleet {
    s3: FakeS3,
    a: Home,
    b: Home,
    top: String,
    mgr: String,
    worker: String,
    sib: String,
}

fn fleet() -> Fleet {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = root(&a, "top");
    let mgr = child(&a, "mgr", &top, &a, &s3);
    let worker = child(&b, "worker", &mgr, &a, &s3);
    let sib = child(&b, "sib", &mgr, &a, &s3);
    Fleet {
        s3,
        a,
        b,
        top,
        mgr,
        worker,
        sib,
    }
}

fn id_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().1
}

/// Raise `question` in `session`, to `recipient` when one is named, with
/// `extra` subject pairs. A raise to a person cites an undecided attempt
/// recorded in `session` first and carries a shaped packet, unless `extra`
/// names one (DESIGN-typed-needs.md, Decision 6).
fn raise_with(
    home: &Home,
    session: &str,
    question: &str,
    recipient: Option<&str>,
    extra: &[&str],
) -> Out {
    let q = format!("question={question}");
    let text = format!("text={question}?");
    let to_person = recipient.is_some_and(|r| r.starts_with("person:"));
    let basis = to_person.then(|| attempt(home, session, question));
    let packet = (to_person && !extra.iter().any(|e| e.starts_with("packet="))).then(|| {
        let labels = ["yes".to_string(), "no".to_string()];
        format!(
            "packet={}",
            fx::packet(&fx::content(&format!("{question}?"), &labels))
        )
    });
    let mut args = vec![
        "decisions",
        "record",
        session,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        q.as_str(),
        "--subject",
        text.as_str(),
        "--by",
        "session",
    ];
    let to = recipient.map(|r| format!("recipient={r}"));
    if let Some(to) = &to {
        args.extend(["--subject", to.as_str()]);
    }
    for e in extra {
        args.extend(["--subject", e]);
    }
    if let Some(packet) = &packet {
        args.extend(["--subject", packet.as_str()]);
    }
    if let Some(basis) = &basis {
        args.extend(["--basis", basis.as_str()]);
    }
    home.run(&args)
}

/// Record an undecided attempt at `question` in `session`; it as
/// `<session>:<id>`.
fn attempt(home: &Home, session: &str, question: &str) -> String {
    let what = format!("what=could not decide {question}");
    let a = home.ok(&[
        "decisions",
        "record",
        session,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        &what,
        "--subject",
        "result=undecided",
        "--by",
        "session",
    ]);
    format!("{session}:{}", a["id"].as_str().unwrap())
}

fn identity_of(out: &Out) -> String {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let q = out.json();
    format!(
        "{}/{}",
        q["decision"]["session"]["id"].as_str().unwrap(),
        q["id"].as_str().unwrap()
    )
}

/// `koto decisions <verb> <raiser> <id> --in <in_session> <extra>`.
fn lifecycle(
    home: &Home,
    verb: &str,
    raiser: &str,
    identity: &str,
    in_session: &str,
    extra: &[&str],
) -> Out {
    let mut args = vec![
        "decisions",
        verb,
        raiser,
        id_of(identity),
        "--in",
        in_session,
        "--by",
        "session",
    ];
    args.extend_from_slice(extra);
    home.run(&args)
}

/// Succeeded with the written entry as one JSON document.
fn written(out: &Out) -> Value {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert!(v["decision"].is_object(), "{v}");
    assert!(v["id"].as_str().is_some(), "{v}");
    v
}

/// Refused: a non-zero exit with a single-line JSON message on stdout.
fn refused(out: &Out) -> Value {
    assert_ne!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.stdout.trim().lines().count(), 1, "{}", out.stdout);
    let v = out.json();
    let msg = v["error"]
        .as_str()
        .unwrap_or_else(|| panic!("no error: {v}"));
    assert!(!msg.contains('\n'), "{msg}");
    v
}

fn history(home: &Home, identity: &str) -> Value {
    home.ok(&["decisions", "history", identity])
}

fn item<'r>(read: &'r Value, identity: &str) -> &'r Value {
    read["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {read}"))
        .iter()
        .find(|i| i["identity"] == identity)
        .unwrap_or_else(|| panic!("{identity} not listed: {read}"))
}

/// Every key in the bucket and every file under both homes' stores: what a
/// refusal must leave as it was.
fn snapshot(f: &Fleet) -> (Vec<String>, Vec<String>) {
    fn files(dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                files(&p, out);
            } else if p.to_string_lossy().contains("/ctx/") {
                out.push(p.display().to_string());
            }
        }
    }
    let mut local = Vec::new();
    for h in [&f.a, &f.b] {
        files(&h.home.join(".koto/sessions"), &mut local);
    }
    local.sort();
    let mut keys = f.s3.keys();
    keys.sort();
    (keys, local)
}

/// The bucket key of decision `id` in `session`'s own decisions area.
fn decision_key(s3: &FakeS3, session: &str, id: &str) -> String {
    let suffix = format!("/{session}/ctx/koto/decisions/{id}");
    s3.keys()
        .into_iter()
        .find(|k| k.ends_with(&suffix))
        .unwrap_or_else(|| panic!("no {suffix} in {:?}", s3.keys()))
}

// --- Writing the events ---------------------------------------------------

#[test]
fn every_entry_carries_the_writers_own_anchor_never_an_argument() {
    let f = fleet();
    // A run held by the worker records as the worker's anchor.
    f.b.held("w", &f.worker);
    let id = identity_of(&raise_with(&f.b, "w", "which-way", None, &[]));
    let h = history(&f.b, &id);
    let raise = h["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == "raise")
        .unwrap();
    assert_eq!(raise["written_by"], f.worker.as_str(), "{h}");

    // A writer passed as a subject is refused, and one passed as a flag
    // isn't a flag any lifecycle command takes.
    let forged = format!("written_by=anchor:{}", f.top);
    refused(&raise_with(&f.b, "w", "forged", None, &[&forged]));
    let flag = lifecycle(
        &f.b,
        "moot",
        "w",
        &id,
        "w",
        &["--reason", "r", "--written-by", &f.top],
    );
    assert_ne!(flag.code, Some(0), "{}", flag.stdout);

    let moot = written(&lifecycle(&f.b, "moot", "w", &id, "w", &["--reason", "r"]));
    assert_eq!(moot["decision"]["written_by"], f.worker.as_str());
    let h = history(&f.b, &id);
    assert_eq!(h["closed_by"]["written_by"], f.worker.as_str(), "{h}");
}

#[test]
fn a_raise_key_and_links_to_are_stored_shown_and_read_both_ways() {
    let f = fleet();
    let first = identity_of(&raise_with(
        &f.b,
        &f.worker,
        "deploy-order",
        Some("person:owner"),
        &["key=deploy-order"],
    ));
    let link = format!("links_to={first}");
    let second = identity_of(&raise_with(
        &f.b,
        &f.sib,
        "deploy-too",
        Some("person:owner"),
        &[&link],
    ));
    let h = history(&f.b, &first);
    assert_eq!(h["question"]["key"], "deploy-order", "{h}");
    assert_eq!(h["question"]["links_to"], Value::Null);
    let h = history(&f.b, &second);
    assert_eq!(h["question"]["links_to"], first.as_str(), "{h}");
    assert_eq!(h["question"]["key"], Value::Null);

    // The combined read, from the other home.
    let read = f.a.fleet_read(&f.top);
    let one = item(&read, &first);
    assert_eq!(one["kind"], "open");
    assert_eq!(one["key"], "deploy-order");
    assert_eq!(one["links"], json!([second]));
    let two = item(&read, &second);
    assert_eq!(two["kind"], "open");
    assert_eq!(two["key"], Value::Null);
    assert_eq!(two["links"], json!([first]));
}

#[test]
fn a_links_to_naming_no_question_is_refused_naming_it() {
    let f = fleet();
    let real = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let sid = real.split_once('/').unwrap().0;
    let missing = format!("{sid}/000000000999");
    let before = snapshot(&f);
    let link = format!("links_to={missing}");
    let v = refused(&raise_with(&f.b, &f.worker, "q2", None, &[&link]));
    assert!(v["error"].as_str().unwrap().contains(&missing), "{v}");
    assert_eq!(snapshot(&f), before);
}

#[test]
fn a_moot_needs_a_reason_and_is_shown_with_its_supersede() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let next = identity_of(&raise_with(&f.b, &f.worker, "q-next", None, &[]));
    let before = snapshot(&f);
    let v = refused(&lifecycle(&f.b, "moot", &f.worker, &id, &f.worker, &[]));
    assert!(v["error"].as_str().unwrap().contains("--reason"), "{v}");
    assert_eq!(snapshot(&f), before);

    let moot = written(&lifecycle(
        &f.b,
        "moot",
        &f.worker,
        &id,
        &f.worker,
        &["--reason", "the plan changed", "--superseded-by", &next],
    ));
    assert_eq!(moot["counts"], true, "{moot}");
    let h = history(&f.b, &id);
    assert_eq!(h["standing"], "moot", "{h}");
    assert_eq!(h["open"], false);
    assert_eq!(h["answer"], Value::Null);
    assert_eq!(h["closed_by"]["kind"], "moot");
    assert_eq!(h["closed_by"]["reason"], "the plan changed");
    assert_eq!(h["closed_by"]["superseded_by"], next.as_str());
}

#[test]
fn a_carry_needs_to_and_reason_and_stays_in_the_raisers_tree() {
    let f = fleet();
    let other = root(&f.a, "other");
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let to_top = format!("session:{}", f.top);
    let before = snapshot(&f);
    let v = refused(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--reason", "r"],
    ));
    assert!(v["error"].as_str().unwrap().contains("--to"), "{v}");
    let v = refused(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--to", &to_top],
    ));
    assert!(v["error"].as_str().unwrap().contains("--reason"), "{v}");
    let outside = format!("session:{other}");
    let v = refused(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--to", &outside, "--reason", "r"],
    ));
    assert_eq!(v["code"], "recipient_outside_tree", "{v}");
    assert!(v["error"].as_str().unwrap().contains(&other), "{v}");
    assert_eq!(snapshot(&f), before);
}

#[test]
fn a_settle_on_intent_needs_the_owners_words_and_their_source() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let before = snapshot(&f);
    let v = refused(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.worker,
        &id,
        &f.top,
        &["--source-link", "https://example.invalid/m/1"],
    ));
    assert!(v["error"].as_str().unwrap().contains("--words"), "{v}");
    let v = refused(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.worker,
        &id,
        &f.top,
        &["--words", "ship it"],
    ));
    assert!(
        v["error"].as_str().unwrap().contains("--source-link"),
        "{v}"
    );
    assert_eq!(snapshot(&f), before);
}

// --- Writer rules on read --------------------------------------------------

#[test]
fn a_carry_from_the_raiser_or_its_chain_moves_the_question() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let read = f.a.fleet_read(&f.top);
    assert_eq!(item(&read, &id)["waiting_on"], format!("session:{}", f.mgr));

    // From the raiser, on its own home.
    let to_top = format!("session:{}", f.top);
    let c = written(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--to", &to_top, "--reason", "mgr is busy"],
    ));
    assert_eq!(c["counts"], true, "{c}");
    assert_eq!(
        c["decision"]["subject"]["from"],
        format!("session:{}", f.mgr)
    );
    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["waiting_on"], to_top.as_str(), "{read}");
    assert_eq!(it["raised_by"], f.worker.as_str());
    assert_eq!(it["kind"], "carried");

    // From the manager on the raiser's chain, on the other home.
    let back = format!("anchor:{}", f.mgr);
    written(&lifecycle(
        &f.a,
        "carry",
        &f.worker,
        &id,
        &f.mgr,
        &["--to", &back, "--reason", "mgr is back"],
    ));
    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["waiting_on"], back.as_str(), "{read}");
    assert_eq!(it["raised_by"], f.worker.as_str());
}

#[test]
fn a_moot_from_the_raisers_chain_closes_the_question() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    assert!(identities(&f.a.fleet_read(&f.top)).contains(&id));
    let m = written(&lifecycle(
        &f.a,
        "moot",
        &f.worker,
        &id,
        &f.mgr,
        &["--reason", "no longer needed"],
    ));
    assert_eq!(m["counts"], true, "{m}");
    let read = f.a.fleet_read(&f.top);
    assert!(!identities(&read).contains(&id), "{read}");
    let h = history(&f.b, &id);
    assert_eq!(h["standing"], "moot", "{h}");
    assert_eq!(h["closed_by"]["reason"], "no longer needed");
    assert_eq!(h["closed_by"]["written_by"], f.mgr.as_str());
}

#[test]
fn a_settle_on_intent_from_the_root_closes_by_its_own_kind() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let s = written(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.worker,
        &id,
        &f.top,
        &[
            "--words",
            "go with the smaller change",
            "--source-link",
            "https://example.invalid/m/1",
        ],
    ));
    assert_eq!(s["counts"], true, "{s}");
    assert_eq!(s["decision"]["subject"]["relayed_by"], f.top.as_str());
    assert!(s["decision"]["subject"]["at"].as_str().is_some(), "{s}");

    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["kind"], "settled-on-intent", "{read}");
    let h = history(&f.b, &id);
    assert_eq!(h["standing"], "settled-on-intent", "{h}");
    assert_eq!(h["open"], false);
    assert_eq!(h["answer"], Value::Null, "never shown as an answer: {h}");
    assert_eq!(h["closed_by"]["kind"], "settled-on-intent");
    assert_eq!(h["closed_by"]["words"], "go with the smaller change");
    assert_eq!(h["closed_by"]["source_link"], "https://example.invalid/m/1");
    assert_eq!(h["closed_by"]["relayed_by"], f.top.as_str());
}

#[test]
fn a_verified_answer_after_a_settle_on_intent_replaces_it() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = root(&a, "top");
    let worker = child(&a, "worker", &top, &a, &s3);
    a.held("ans", &top);

    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let content = fx::content(&question, &labels);
    let packet = format!("packet={}", fx::packet(&content));
    let id = identity_of(&raise_with(
        &a,
        &worker,
        "which-way",
        Some("person:owner"),
        &[&packet],
    ));
    let file = a.ws.join("content.json");
    std::fs::write(&file, &content).unwrap();
    let wrote = a.ok(&[
        "decisions",
        "content",
        "write",
        &worker,
        id_of(&id),
        "--file",
        file.to_str().unwrap(),
    ]);
    let header = wrote["prompt_header"].as_str().unwrap();

    let soi = written(&lifecycle(
        &a,
        "settle-on-intent",
        &worker,
        &id,
        &top,
        &[
            "--words",
            "the left one",
            "--source-link",
            "https://example.invalid/m/2",
        ],
    ));
    assert_eq!(history(&a, &id)["standing"], "settled-on-intent");

    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[header]),
    );
    let pointer = format!("{}/{}/1", fx::harness(), fx::CALL);
    let out = a.run_env(
        &[("CLAUDE_CODE_SESSION_ID", fx::harness().as_str())],
        &[
            "decisions",
            "answer",
            &worker,
            id_of(&id),
            "--in",
            "ans",
            "--by",
            "person:owner",
            "--prompt",
            &pointer,
        ],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let answer = out.json();
    let h = history(&a, &id);
    assert_eq!(h["standing"], "answered", "{h}");
    assert_eq!(h["answer"]["id"], answer["id"], "{h}");
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    assert_eq!(h["answer"]["session"], "ans", "{h}");
    assert_eq!(h["closed_by"], Value::Null, "{h}");
    assert_eq!(soi["session"], top.as_str());
}

#[test]
fn entries_from_writers_outside_the_rules_are_anomalies_and_leave_it_open() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let to_mgr = format!("session:{}", f.mgr);
    let carry = written(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.sib,
        &["--to", &to_mgr, "--reason", "sibling says so"],
    ));
    assert_eq!(carry["counts"], false, "{carry}");
    assert_eq!(carry["anomaly"]["writer"], f.sib.as_str());
    let moot = written(&lifecycle(
        &f.b,
        "moot",
        &f.worker,
        &id,
        &f.sib,
        &["--reason", "sibling says so"],
    ));
    assert_eq!(moot["counts"], false, "{moot}");
    let soi = written(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.worker,
        &id,
        &f.mgr,
        &[
            "--words",
            "w",
            "--source-link",
            "https://example.invalid/m/3",
        ],
    ));
    assert_eq!(soi["counts"], false, "{soi}");
    assert_eq!(soi["anomaly"]["writer"], f.mgr.as_str());

    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["kind"], "open", "{read}");
    assert_eq!(it["waiting_on"], "person:owner");
    let mut seen: Vec<(String, String)> = it["anomalies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["kind"].as_str().unwrap().to_string(),
                a["writer"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("carried".to_string(), f.sib.clone()),
            ("moot".to_string(), f.sib.clone()),
            ("settled-on-intent".to_string(), f.mgr.clone()),
        ],
        "{it}"
    );
    let h = history(&f.b, &id);
    assert_eq!(h["open"], true, "{h}");
    assert_eq!(h["anomalies"].as_array().unwrap().len(), 3, "{h}");
}

/// Plant, in the bucket beside `raiser`'s question `id`, a record aimed at
/// it of a kind this koto doesn't know; its bucket key.
fn plant_unknown_kind(f: &Fleet, raiser: &str, identity: &str) -> String {
    let (sid, id) = identity.split_once('/').unwrap();
    let qkey = decision_key(&f.s3, raiser, id);
    let mut body: Value = serde_json::from_slice(&f.s3.object(&qkey).unwrap()).unwrap();
    body["id"] = json!("000000000777");
    body["kind"] = json!("frobbed");
    body["outcome"] = json!("frobbed");
    body["subject"] = json!({"session": raiser, "id": id});
    body["target"] = json!({"name": raiser, "id": sid, "decision": id});
    let key = qkey.replace(
        &format!("/ctx/koto/decisions/{id}"),
        &format!("/ctx/koto/aimed/{sid}/000000000777"),
    );
    f.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    key
}

#[test]
fn an_entry_of_an_unknown_kind_leaves_it_open_and_is_named_unread() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    plant_unknown_kind(&f, &f.worker, &id);
    let read = f.a.fleet_read(&f.top);
    assert_eq!(item(&read, &id)["kind"], "open", "{read}");
    let unread = unread(&read);
    let named = unread
        .iter()
        .find(|u| {
            u["part"]
                .as_str()
                .is_some_and(|p| p.contains("000000000777"))
        })
        .unwrap_or_else(|| panic!("not named: {read}"));
    assert_eq!(named["machine"], "machine-b", "{named}");
    assert!(named["part"].as_str().unwrap().contains(&id), "{named}");
    assert!(
        named["reason"].as_str().unwrap().contains("kind"),
        "{named}"
    );
}

#[test]
fn a_withdrawal_without_a_reason_is_still_refused() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let out = f.b.run(&[
        "decisions",
        "answer",
        &f.worker,
        id_of(&id),
        "--in",
        &f.worker,
        "--outcome",
        "withdrawn",
        "--by",
        "session",
    ]);
    let v = refused(&out);
    assert_eq!(v["error"], "a withdrawal needs --reason saying why", "{v}");
}

#[test]
fn an_answer_carrying_an_added_attestation_field_still_reads() {
    let f = fleet();
    let to_sib = format!("session:{}", f.sib);
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some(&to_sib), &[]));
    let out = f.b.run(&[
        "decisions",
        "answer",
        &f.worker,
        id_of(&id),
        "--in",
        &f.sib,
        "--text",
        "yes",
        "--by",
        "session",
    ]);
    let answer = written(&out);
    assert!(
        answer["decision"]["written_by"].as_str().is_some(),
        "{answer}"
    );
    let (sid, _) = id.split_once('/').unwrap();
    let path =
        f.b.home
            .join(".koto/sessions")
            .join(&f.sib)
            .join("ctx/koto/aimed")
            .join(sid)
            .join(answer["id"].as_str().unwrap());
    let mut body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    body["attestation"] = json!({"by": "person:owner", "signature": "x"});
    let mut bytes = serde_json::to_vec(&body).unwrap();
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();
    let h = history(&f.b, &id);
    assert_eq!(h["standing"], "answered", "{h}");
    assert_eq!(h["answer"]["id"], answer["id"]);
}

// --- The combined read -----------------------------------------------------

#[test]
fn a_question_carried_from_a_retired_worker_lists_under_its_manager() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let to_mgr = format!("session:{}", f.mgr);
    written(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--to", &to_mgr, "--reason", "retiring"],
    ));
    f.b.close("worker", "k");
    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["waiting_on"], to_mgr.as_str(), "{read}");
    assert_eq!(it["raised_by"], f.worker.as_str());
    assert_eq!(it["raiser_ended"], true, "{it}");
    assert_eq!(it["kind"], "carried");
    assert_eq!(it["machine"], "machine-b");
}

#[test]
fn an_owner_question_on_a_second_home_is_still_listed_with_its_place() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let read = f.a.fleet_read(&f.top);
    let it = item(&read, &id);
    assert_eq!(it["machine"], "machine-b");
    assert!(it["age_seconds"].as_u64().is_some(), "{it}");
    assert_eq!(it["waiting_on"], "person:owner");
    assert_eq!(it["raised_by"], f.worker.as_str());
    assert_eq!(it["kind"], "open");
    assert_eq!(it["key"], Value::Null);
    assert_eq!(it["links"], json!([]));
}

#[test]
fn a_question_passed_up_past_the_tree_stays_listed_along_its_raise_chain() {
    let f = fleet();
    // worker on B raises to its manager on A; the manager carries it up to
    // top, its own dispatcher, outside the worker's and the manager's trees.
    let id = identity_of(&raise_with(&f.b, &f.worker, "which-way", None, &[]));
    let mgr = format!("session:{}", f.mgr);
    assert_eq!(
        item(&f.b.fleet_read(&f.worker), &id)["waiting_on"],
        mgr.as_str()
    );
    let top = format!("session:{}", f.top);
    written(&lifecycle(
        &f.a,
        "carry",
        &f.worker,
        &id,
        &f.mgr,
        &["--to", &top, "--reason", "over my head"],
    ));

    // Listed at the raiser, the manager and the coordinator, each waiting on
    // top: the carry is read wherever it was recorded.
    for (home, at) in [(&f.b, &f.worker), (&f.a, &f.mgr), (&f.a, &f.top)] {
        let read = home.fleet_read(at);
        let it = item(&read, &id);
        assert_eq!(it["waiting_on"], top.as_str(), "at {at}: {read}");
        assert_eq!(it["raised_by"], f.worker.as_str());
        assert_eq!(it["kind"], "carried");
    }

    // A tree the question never passed through doesn't see it.
    let other = root(&f.a, "other");
    let read = f.a.fleet_read(&other);
    assert!(!identities(&read).contains(&id), "{read}");

    // The owner gate counts as it did before the widening: nothing open at
    // the worker or the manager, the question at top, which it waits on.
    for (home, at) in [(&f.b, &f.worker), (&f.a, &f.mgr)] {
        let (code, v, _) = gate(home, at);
        assert_eq!(code, Some(0), "at {at}: {v}");
        assert_eq!(v["pass"], true);
        assert_eq!(v["open"], json!([]), "at {at}: {v}");
        assert_eq!(v["closed"], json!([]));
    }
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["open"].as_array().map(Vec::len), Some(1), "{v}");
    assert_eq!(v["open"][0]["identity"], id.as_str());
}

#[test]
fn links_to_resolves_a_question_raised_on_the_other_home_in_the_tree() {
    let f = fleet();
    // An open question raised on A, by mgr; B's store doesn't hold mgr.
    let first = identity_of(&raise_with(&f.a, &f.mgr, "on-a", None, &[]));

    // A raise on B linking to it is accepted, and the tree lookup lists no
    // more of the bucket than each session's own keys.
    f.s3.clear_requests();
    let link = format!("links_to={first}");
    let second = identity_of(&raise_with(&f.b, &f.worker, "on-b", None, &[&link]));
    for r in f.s3.requests() {
        if let Some(prefix) = &r.list_prefix {
            let depth = prefix.split('/').filter(|p| !p.is_empty()).count();
            assert!(depth >= 2, "a listing wider than one session: {prefix:?}");
        } else {
            assert!(!r.key.is_empty(), "a listing of the whole bucket: {r:?}");
        }
    }
    let read = f.a.fleet_read(&f.top);
    assert_eq!(item(&read, &second)["links"], json!([first]), "{read}");
    assert_eq!(item(&read, &first)["links"], json!([second]), "{read}");

    // A question raised in another tree is refused, naming it.
    let other = root(&f.a, "other");
    let elsewhere = identity_of(&raise_with(
        &f.a,
        &other,
        "elsewhere",
        Some("person:owner"),
        &[],
    ));
    let before = snapshot(&f);
    let link = format!("links_to={elsewhere}");
    let v = refused(&raise_with(&f.b, &f.worker, "q2", None, &[&link]));
    assert_eq!(v["code"], "decision_not_found", "{v}");
    assert!(v["error"].as_str().unwrap().contains(&elsewhere), "{v}");
    assert_eq!(snapshot(&f), before);

    // An identity no question resolves to, on a session of the tree on the
    // other home, is refused naming it.
    let sid = first.split_once('/').unwrap().0;
    let missing = format!("{sid}/000000000999");
    let link = format!("links_to={missing}");
    let v = refused(&raise_with(&f.b, &f.worker, "q3", None, &[&link]));
    assert!(v["error"].as_str().unwrap().contains(&missing), "{v}");
    assert_eq!(snapshot(&f), before);
}

// --- Bounded writes --------------------------------------------------------

#[test]
fn answer_and_lifecycle_writes_read_no_whole_store_across_fifty_anchors() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = root(&a, "top");
    let first = a.child_of("c0", &top, &a, &s3);
    for i in 1..50 {
        a.child_of(&format!("c{i}"), &top, &a, &s3);
    }
    let worker = a.child_of("worker", &top, &a, &s3);
    let raise = |q: &str| identity_of(&raise_with(&a, &worker, q, None, &[]));
    let (q1, q2, q3, q4) = (raise("q1"), raise("q2"), raise("q3"), raise("q4"));
    a.ok(&["decisions", "backfill-aimed-index"]);

    let probe = [("KOTO_TEST_STORE_SCAN_PROBE", "1")];
    let to_first = format!("session:{first}");
    let runs: Vec<Vec<&str>> = vec![
        vec![
            "decisions",
            "answer",
            &worker,
            id_of(&q1),
            "--in",
            &top,
            "--text",
            "yes",
            "--by",
            "session",
        ],
        vec![
            "decisions",
            "answer",
            &worker,
            id_of(&q2),
            "--in",
            &worker,
            "--outcome",
            "withdrawn",
            "--reason",
            "gone",
            "--by",
            "session",
        ],
        vec![
            "decisions",
            "moot",
            &worker,
            id_of(&q3),
            "--in",
            &worker,
            "--reason",
            "gone",
            "--by",
            "session",
        ],
        vec![
            "decisions",
            "carry",
            &worker,
            id_of(&q4),
            "--in",
            &worker,
            "--to",
            &to_first,
            "--reason",
            "over",
            "--by",
            "session",
        ],
        vec![
            "decisions",
            "settle-on-intent",
            &worker,
            id_of(&q4),
            "--in",
            &top,
            "--words",
            "w",
            "--source-link",
            "https://example.invalid/m/4",
            "--by",
            "session",
        ],
    ];
    for args in runs {
        let start = std::time::Instant::now();
        let out = a.run_env(&probe, &args);
        let took = start.elapsed();
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        assert!(
            !out.stderr.contains("every session enumerated"),
            "{args:?} enumerated the store:\n{}",
            out.stderr
        );
        assert!(
            took < std::time::Duration::from_secs(10),
            "{args:?} took {took:?}"
        );
    }
    // The probe does fire for a read that does enumerate the store.
    let all = a.run_env(&probe, &["decisions", "open", "--person", "owner"]);
    assert!(
        all.stderr.contains("every session enumerated"),
        "the probe never fired:\n{}",
        all.stderr
    );
}

// --- Gates -----------------------------------------------------------------

fn gate(home: &Home, at: &str) -> (Option<i32>, Value, String) {
    let out = home.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        at,
        "--gate",
    ]);
    let v = out.json();
    (out.code, v, out.stderr)
}

#[test]
fn the_gate_reports_an_unread_branch_as_unknown_and_a_settled_one_closed() {
    let f = fleet();
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["pass"], true);

    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["pass"], false);
    assert_eq!(v["open"][0]["identity"], id.as_str());

    written(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.worker,
        &id,
        &f.top,
        &[
            "--words",
            "w",
            "--source-link",
            "https://example.invalid/m/5",
        ],
    ));
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["pass"], true);
    assert_eq!(v["open"], json!([]));
    assert_eq!(
        v["closed"],
        json!([{"identity": id, "kind": "settled-on-intent"}])
    );

    // A second question with a record this koto can't read: unknown for
    // its machine, not counted as nothing open.
    let other = identity_of(&raise_with(&f.b, &f.sib, "q2", Some("person:owner"), &[]));
    written(&lifecycle(
        &f.a,
        "settle-on-intent",
        &f.sib,
        &other,
        &f.top,
        &[
            "--words",
            "w",
            "--source-link",
            "https://example.invalid/m/6",
        ],
    ));
    plant_unknown_kind(&f, &f.sib, &other);
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["pass"], false);
    let unknown = v["unknown"].as_array().unwrap();
    assert!(unknown.iter().any(|u| u["machine"] == "machine-b"), "{v}");
}

#[test]
fn the_gate_refuses_records_an_older_koto_wrote_naming_the_version() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let key = decision_key(&f.s3, &f.worker, id_of(&id));
    let mut body: Value = serde_json::from_slice(&f.s3.object(&key).unwrap()).unwrap();
    body.as_object_mut().unwrap().remove("written_by");
    let mut bytes = serde_json::to_vec(&body).unwrap();
    bytes.push(b'\n');
    f.s3.put(&key, &bytes);

    let (code, v, stderr) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["pass"], false);
    assert_eq!(v["refused"]["reason"], "older_records", "{v}");
    assert_eq!(v["needs"], "0.48.0");
    let message = v["refused"]["message"].as_str().unwrap();
    assert!(
        message.contains("0.48.0") && message.contains(&id),
        "{message}"
    );
    assert!(stderr.contains("0.48.0"), "{stderr}");
}

#[test]
fn a_raiser_whose_lookup_fails_is_named_and_never_passes_the_gate() {
    // The worker asks top, outside the manager's tree, then carries the
    // question to its manager. Read at the manager, the carry counts only
    // once the worker's place is found; until then the question reads as
    // waiting on top, which the manager's gate doesn't count.
    let f = fleet();
    let to_top = format!("session:{}", f.top);
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some(&to_top), &[]));
    let to_mgr = format!("session:{}", f.mgr);
    written(&lifecycle(
        &f.b,
        "carry",
        &f.worker,
        &id,
        &f.worker,
        &["--to", &to_mgr, "--reason", "top is busy"],
    ));
    let (code, v, _) = gate(&f.a, &f.mgr);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");

    // The bucket answers for the worker in 4 s: soon enough for a walk
    // given 300 s, too late for the 3 s a lookup's request gets.
    let wp = prefix_of(&f.s3, &f.b, &f.worker);
    let state = format!("{wp}/{0}/koto-{0}.state.jsonl", f.worker);
    f.s3.stall("GET", &state, std::time::Duration::from_secs(4));
    let place = format!("place of {wp}/{}", f.worker);
    let named = |parts: &Value| {
        parts
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["part"] == place.as_str() && u["machine"] == "machine-b")
    };
    let long = |extra: &[&str]| {
        let mut args = vec!["decisions", "open", "--person", "owner", "--at", &f.mgr];
        args.extend(["--deadline-secs", "300"]);
        args.extend(extra);
        f.a.run(&args)
    };
    let gated = long(&["--gate"]);
    let v = gated.json();
    assert_eq!(gated.code, Some(1), "the gate passed: {v}");
    assert_eq!(v["pass"], false, "{v}");
    assert!(named(&v["unknown"]), "{v}");
    let read = long(&["--format", "v1"]).json();
    assert!(named(&read["unread"]), "{read}");
}

#[test]
fn a_question_whose_record_the_bucket_wont_give_never_passes_the_gate() {
    // Everything else in the tree answers, so no deadline cuts the read:
    // only the one record that holds the question fails.
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some("person:owner"), &[]));
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");

    f.s3.fail("GET", &decision_key(&f.s3, &f.worker, id_of(&id)), 503);
    let (code, v, _) = gate(&f.a, &f.top);
    assert_eq!(code, Some(1), "the gate passed: {v}");
    let wp = prefix_of(&f.s3, &f.b, &f.worker);
    let part = format!("decision {} of {wp}/{}", id_of(&id), f.worker);
    let unknown = v["unknown"].as_array().unwrap();
    assert!(
        unknown
            .iter()
            .any(|u| u["part"] == part.as_str() && u["machine"] == "machine-b"),
        "{v}"
    );
    assert_eq!(v["pass"], false, "{v}");
}

#[test]
fn a_position_whose_own_decisions_cant_be_listed_never_passes_the_gate() {
    let f = fleet();
    let id = identity_of(&raise_with(&f.a, &f.mgr, "q", Some("person:owner"), &[]));
    let (code, v, _) = gate(&f.a, &f.mgr);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");

    let mp = prefix_of(&f.s3, &f.a, &f.mgr);
    let area = format!("{mp}/{}/ctx/koto/decisions/", f.mgr);
    f.s3.fail("LIST", &area, 503);
    let (code, v, _) = gate(&f.a, &f.mgr);
    assert_eq!(code, Some(1), "the gate passed: {v}");
    let part = format!("{mp}/{}", f.mgr);
    let unknown = v["unknown"].as_array().unwrap();
    assert!(unknown.iter().any(|u| u["part"] == part.as_str()), "{v}");
    assert_eq!(v["pass"], false, "{v}");
}

#[test]
fn a_carry_by_a_replaced_workflow_still_counts_on_the_other_machine() {
    // A replace under the same name moves the workflow's live session to a
    // prefix of its own, where no anchor is: only the place its anchor's
    // pointer names leads up to the manager.
    let f = fleet();
    f.b.held("wf", &f.worker);
    // A replace needs a version floor in effect; a day old is.
    let floor = "koto-floor.v1.0.1.0";
    f.s3.put(floor, b"");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    f.s3.set_last_modified(floor, std::time::SystemTime::now() - day);
    let out = f.b.run_env(
        &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")],
        &["session", "replace", "wf"],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let to_top = format!("session:{}", f.top);
    let id = identity_of(&raise_with(&f.b, "wf", "q", Some(&to_top), &[]));
    let to_mgr = format!("session:{}", f.mgr);
    written(&lifecycle(
        &f.b,
        "carry",
        "wf",
        &id,
        "wf",
        &["--to", &to_mgr, "--reason", "top is busy"],
    ));
    for extra in [&[][..], &["--deadline-secs", "300"]] {
        let mut args = vec!["decisions", "open", "--person", "owner", "--at", &f.mgr];
        args.push("--gate");
        args.extend(extra);
        let v = f.a.run(&args).json();
        assert_eq!(v["open"][0]["identity"], id.as_str(), "{extra:?}: {v}");
        assert_eq!(v["unknown"], serde_json::json!([]), "{extra:?}: {v}");
    }
}

#[test]
fn a_carry_counts_though_a_dead_pointer_has_its_recipients_name() {
    // The worker once dispatched a session of the recipient's name, which is
    // gone while its pointer stays. The live one sits under the manager's
    // prefix, so the search must look there before it follows a pointer.
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = Home::new(&s3, "machine-c");
    let top = root(&a, "top");
    let mgr = child(&b, "mgr", &top, &a, &s3);
    let worker = child(&c, "worker", &mgr, &b, &s3);
    let live = child(&b, "live", &mgr, &b, &s3);
    let other = Some("person:someone-else");
    let id = identity_of(&raise_with(&c, &worker, "q", other, &[]));
    let to_live = format!("session:{live}");
    let args = ["--to", &to_live, "--reason", "not mine"];
    written(&lifecycle(&c, "carry", &worker, &id, &worker, &args));

    let mp = prefix_of(&s3, &b, &mgr);
    let wp = prefix_of(&s3, &c, &worker);
    let pointer = s3.object(&pointer_key(&mp, &mgr, &mp, &live)).unwrap();
    let gone = "0123456789abcdef";
    s3.put(&pointer_key(&wp, &worker, gone, &live), &pointer);

    let mut args = vec!["decisions", "open", "--person", "owner", "--at", &top];
    args.extend(["--gate", "--deadline-secs", "300"]);
    let out = a.run(&args);
    let v = out.json();
    assert_eq!(v["unknown"], json!([]), "{v}");
    assert_eq!(out.code, Some(1), "the gate passed: {v}");
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");
}

/// Move question `id` to `to` with `verb`, recorded by the worker, and give
/// the record's key in the bucket.
fn moved(f: &Fleet, verb: &str, id: &str, to: &str) -> String {
    let args = ["--to", to, "--reason", "not mine"];
    let v = written(&lifecycle(&f.b, verb, &f.worker, id, &f.worker, &args));
    let end = format!("/{}", v["id"].as_str().unwrap());
    f.s3.keys()
        .into_iter()
        .find(|k| k.contains("/koto/aimed/") && k.ends_with(&end))
        .expect("the record in the bucket")
}

/// While the bucket won't give the record at `key`, the manager's gate fails
/// with and without a deadline, and both it and the list name the record
/// with its reason.
fn fails_naming(f: &Fleet, key: &str) {
    let record = format!("record {} of", key.rsplit('/').next().unwrap());
    let at = ["decisions", "open", "--person", "owner", "--at", &f.mgr];
    let named = |parts: &Value| {
        let parts = parts.as_array().unwrap();
        assert!(
            parts.iter().any(|u| {
                u["part"].as_str().unwrap().starts_with(&record)
                    && u["reason"].as_str().unwrap().contains("503")
            }),
            "{record} isn't named: {parts:?}"
        );
    };
    f.s3.fail("GET", key, 503);
    for flags in [&["--gate"][..], &["--gate", "--deadline-secs", "300"]] {
        let gate = f.a.run(&[&at[..], flags].concat());
        let v = gate.json();
        assert_eq!(gate.code, Some(1), "the gate passed: {v}");
        assert_eq!(v["pass"], false, "{v}");
        named(&v["unknown"]);
    }
    named(&f.a.fleet_read(&f.mgr)["unread"]);
    f.s3.clear_faults();
}

#[test]
fn a_carry_the_bucket_wont_give_fails_the_gate_until_it_reads() {
    // Without the first carry the question reads as waiting on top, outside
    // the manager's tree, which the manager's gate doesn't count. The second
    // carry takes it back there, so once both read the gate passes.
    let f = fleet();
    let to_top = format!("session:{}", f.top);
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", Some(&to_top), &[]));
    let key = moved(&f, "carry", &id, &format!("session:{}", f.mgr));
    moved(&f, "carry", &id, &to_top);
    fails_naming(&f, &key);
    let (code, v, _) = gate(&f.a, &f.mgr);
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["pass"], true, "{v}");
    assert_eq!(v["unknown"], json!([]), "{v}");
}

#[test]
fn a_pass_up_the_bucket_wont_give_never_passes_the_gate() {
    // Without the pass-up the question waits on another person, so the read
    // for the owner doesn't list it at all.
    let f = fleet();
    let id = identity_of(&raise_with(
        &f.b,
        &f.worker,
        "q",
        Some("person:someone-else"),
        &[],
    ));
    let key = moved(&f, "readdress", &id, &format!("session:{}", f.mgr));
    fails_naming(&f, &key);
    let (_, v, _) = gate(&f.a, &f.mgr);
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");
    assert_eq!(v["unknown"], json!([]), "{v}");
}

#[test]
fn a_position_replaced_under_another_name_still_passes_its_gate() {
    let f = fleet();
    f.a.held("wf", &f.mgr);
    let floor = "koto-floor.v1.0.1.0";
    f.s3.put(floor, b"");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    f.s3.set_last_modified(floor, std::time::SystemTime::now() - day);
    let out = f.a.run_env(
        &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")],
        &["session", "replace", "wf", "--as", "wf-next"],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let (code, v, _) = gate(&f.a, "wf");
    assert_eq!(v["unknown"], serde_json::json!([]), "{v}");
    assert_eq!(code, Some(0), "{v}");
}

#[test]
fn an_entry_held_outside_the_tree_that_the_bucket_wont_give_fails_the_gate() {
    // The worker asks its manager, which carries the question up to top. At
    // the worker both are outside the tree, so the manager's carry is found
    // through the bucket's index alone, for a question the gate leaves out.
    let f = fleet();
    let id = identity_of(&raise_with(&f.b, &f.worker, "q", None, &[]));
    let to_top = format!("session:{}", f.top);
    let args = ["--to", &to_top, "--reason", "over my head"];
    let carried = written(&lifecycle(&f.a, "carry", &f.worker, &id, &f.mgr, &args));
    let (code, v, _) = gate(&f.b, &f.worker);
    assert_eq!(code, Some(0), "{v}");

    let raiser = id.split('/').next().unwrap();
    let record = carried["id"].as_str().unwrap();
    let mp = prefix_of(&f.s3, &f.a, &f.mgr);
    let key = format!("{mp}/{}/ctx/koto/aimed/{raiser}/{record}", f.mgr);
    assert!(f.s3.object(&key).is_some(), "{key}");
    let of_record = format!("record {record} of {mp}/{} aimed at", f.mgr);
    let of_index = format!("records aimed at questions of {raiser}");
    for (method, key, part) in [
        ("GET", key, of_record),
        ("LIST", format!("koto-aimed/{raiser}/"), of_index),
    ] {
        f.s3.fail(method, &key, 503);
        let (code, v, _) = gate(&f.b, &f.worker);
        assert_eq!(code, Some(1), "the gate passed without {part}: {v}");
        let unknown = v["unknown"].as_array().unwrap();
        let named = |u: &Value| u["part"].as_str().unwrap().starts_with(&part);
        assert!(unknown.iter().any(named), "{v}");
        f.s3.clear_faults();
    }
}
