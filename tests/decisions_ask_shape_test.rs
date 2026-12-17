//! Integration tests for the person boundary (DESIGN-typed-needs.md,
//! Decision 6): koto refuses an ask, check or review raised or passed to a
//! `person:*` recipient unless it cites an undecided attempt of the
//! writer's own run (`attempt_required`, field `basis`), and refuses any
//! question reaching a person whose content misses its context, problem or
//! question paragraph or two reasoned options (`ask_incomplete`, naming the
//! part). Session recipients are exempt from both, and an action need or a
//! shirabe need other than `decision` from the attempt.
//!
//! Every refusal asserts its exit code, its code, the field or part it names
//! and that nothing under the sessions directory changed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;
#[path = "support/question_env.rs"]
mod question_env;

use prompt_fixture as fx;
use question_env::{Env, Out};
use serde_json::{json, Value};

/// A content a person can answer from: three one-paragraph parts and two
/// options with a reason each, the recommendation first.
fn shaped() -> Value {
    json!({
        "context": "The cache sits in front of the build store.",
        "problem": "Two stores fit and neither is clearly better.",
        "question": "Which store backs the cache?",
        "options": [
            {"label": "SQLite", "reason": "One file, no server."},
            {"label": "Postgres", "reason": "Already run for the API."}
        ]
    })
}

/// A typed need file with every part.
fn need(kind: &str, meanings: [&str; 2]) -> Value {
    json!({
        "need_kind": kind,
        "context": "The release is cut from main tonight.",
        "problem": "The new default changes every user's cache path.",
        "options": [
            {"label": "yes", "meaning": meanings[0], "reason": "The migration note covers it."},
            {"label": "no", "meaning": meanings[1], "reason": "Users would lose their caches."}
        ]
    })
}

fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn setup() -> Env {
    let env = Env::new();
    env.init("director", &[]);
    env.init("coord", &["--dispatched-by", "director"]);
    env.init("raiser", &["--dispatched-by", "coord"]);
    env.init("other", &[]);
    env
}

/// Record a judgment in `session` with `result`, citing `basis`; its id.
fn attempt(env: &Env, session: &str, result: &str, basis: &[&str]) -> String {
    let r = format!("result={result}");
    let mut args = vec![
        "decisions",
        "record",
        session,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=pick the cache store",
        "--subject",
        &r,
        "--by",
        "session",
    ];
    for b in basis {
        args.extend_from_slice(&["--basis", b]);
    }
    env.ok(&args).json()["id"].as_str().unwrap().to_string()
}

/// `decisions record --kind escalate` in `session` with `subjects`,
/// `basis` and, when given, a need file.
fn raise(env: &Env, session: &str, subjects: &[&str], basis: &[&str], need: Option<&Value>) -> Out {
    let mut args = vec![
        "decisions",
        "record",
        session,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=Which store backs the cache?",
        "--subject",
        "text=cache store",
    ];
    for s in subjects {
        args.extend_from_slice(&["--subject", s]);
    }
    for b in basis {
        args.extend_from_slice(&["--basis", b]);
    }
    let file = env.root.join(format!("need-{}.json", rand_suffix()));
    if let Some(n) = need {
        std::fs::write(&file, bytes(n)).unwrap();
        args.extend_from_slice(&["--need-file", file.to_str().unwrap()]);
    }
    args.extend_from_slice(&["--by", "session"]);
    env.run(&args)
}

fn rand_suffix() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    N.fetch_add(1, Ordering::SeqCst).to_string()
}

fn packet_of(v: &Value) -> String {
    format!("packet={}", fx::packet(&bytes(v)))
}

/// Run `f`, which must be refused with exit 2, `code` and `field`, and
/// leave every file under the sessions directory as it was.
fn refused(env: &Env, code: &str, field: &str, f: impl FnOnce() -> Out) {
    let before = env.snapshot_all();
    let out = f();
    assert_eq!(out.code, 2, "{}", out.all());
    let e = out.json();
    assert_eq!(e["code"], code, "{e}");
    assert_eq!(e["field"], field, "{e}");
    assert_eq!(env.snapshot_all(), before, "a refusal wrote something");
}

fn write_content(env: &Env, session: &str, id: &str, content: &[u8]) -> Out {
    let file = env.root.join(format!("content-{}", rand_suffix()));
    std::fs::write(&file, content).unwrap();
    env.run(&[
        "decisions",
        "content",
        "write",
        session,
        id,
        "--file",
        file.to_str().unwrap(),
    ])
}

fn readdress(env: &Env, session: &str, id: &str, by: &str, to: &str, basis: &[&str]) -> Out {
    let mut args = vec![
        "decisions",
        "readdress",
        session,
        id,
        "--in",
        by,
        "--to",
        to,
        "--by",
        "session",
    ];
    for b in basis {
        args.extend_from_slice(&["--basis", b]);
    }
    env.run(&args)
}

/// Rewrite the stored time of `session`'s decision `id` a year ahead, as a
/// later session reusing the name would have recorded it.
fn move_later(env: &Env, session: &str, id: &str) {
    let path = env
        .sessions()
        .join(session)
        .join("ctx/koto/decisions")
        .join(id);
    let mut body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let time = body["time"].as_str().unwrap().to_string();
    body["time"] = json!(question_env::shift(&time, 1));
    std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
}

#[test]
fn an_ask_to_a_person_without_a_tied_undecided_attempt_is_refused() {
    let env = setup();
    let packet = packet_of(&shaped());
    let subjects = ["recipient=person:owner", packet.as_str()];

    refused(&env, "attempt_required", "basis", || {
        raise(&env, "raiser", &subjects, &[], None)
    });

    let theirs = attempt(&env, "other", "undecided", &[]);
    let b = format!("other:{theirs}");
    refused(&env, "attempt_required", "basis", || {
        raise(&env, "raiser", &subjects, &[&b], None)
    });

    let decided = attempt(&env, "raiser", "decided", &[]);
    let b = format!("raiser:{decided}");
    refused(&env, "attempt_required", "basis", || {
        raise(&env, "raiser", &subjects, &[&b], None)
    });

    let reversed = attempt(&env, "raiser", "undecided", &[]);
    env.ok(&[
        "decisions",
        "reverse",
        "raiser",
        &reversed,
        "--in",
        "raiser",
        "--by",
        "session",
        "--reason",
        "the attempt read the wrong store",
    ]);
    let b = format!("raiser:{reversed}");
    refused(&env, "attempt_required", "basis", || {
        raise(&env, "raiser", &subjects, &[&b], None)
    });

    let later = attempt(&env, "raiser", "undecided", &[]);
    move_later(&env, "raiser", &later);
    let b = format!("raiser:{later}");
    refused(&env, "attempt_required", "basis", || {
        raise(&env, "raiser", &subjects, &[&b], None)
    });

    // A typed ask, check and review need the attempt as an untyped one does.
    for (kind, meanings) in [
        ("ask", ["confirmed", "declined"]),
        ("check", ["confirmed", "overturned"]),
        ("review", ["confirmed", "overturned"]),
    ] {
        refused(&env, "attempt_required", "basis", || {
            raise(
                &env,
                "raiser",
                &["recipient=person:owner"],
                &[],
                Some(&need(kind, meanings)),
            )
        });
    }
}

#[test]
fn a_typed_ask_missing_a_part_is_refused_naming_it() {
    let env = setup();
    let a = attempt(&env, "raiser", "undecided", &[]);
    let b = format!("raiser:{a}");
    let full = need("ask", ["confirmed", "declined"]);
    let mut cases: Vec<(Value, &str)> = Vec::new();
    for part in ["context", "problem"] {
        let mut n = full.clone();
        n.as_object_mut().unwrap().remove(part);
        cases.push((n, part));
        let mut n = full.clone();
        n[part] = json!(" ");
        cases.push((n, part));
        let mut n = full.clone();
        n[part] = json!("first paragraph\n\nsecond paragraph");
        cases.push((n, part));
    }
    let mut n = full.clone();
    n["options"].as_array_mut().unwrap().pop();
    cases.push((n, "options"));
    let mut n = full.clone();
    n["options"][1].as_object_mut().unwrap().remove("reason");
    cases.push((n, "options[1].reason"));
    let mut n = full.clone();
    n["options"][0]["reason"] = json!("");
    cases.push((n, "options[0].reason"));
    for (n, part) in cases {
        refused(&env, "ask_incomplete", part, || {
            raise(&env, "raiser", &["recipient=person:owner"], &[&b], Some(&n))
        });
    }
    // The question is the escalate's own `question` subject.
    let before = env.snapshot_all();
    let file = env.root.join("need-multi.json");
    std::fs::write(&file, bytes(&full)).unwrap();
    let out = env.run(&[
        "decisions",
        "record",
        "raiser",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=Ship it?\n\nOr hold it?",
        "--subject",
        "text=ship",
        "--subject",
        "recipient=person:owner",
        "--basis",
        &b,
        "--need-file",
        file.to_str().unwrap(),
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(out.json()["code"], "ask_incomplete");
    assert_eq!(out.json()["field"], "question");
    assert_eq!(env.snapshot_all(), before);
}

#[test]
fn an_untyped_ask_needs_a_packet_and_its_content_is_checked_where_it_arrives() {
    let env = setup();
    let a = attempt(&env, "raiser", "undecided", &[]);
    let b = format!("raiser:{a}");
    refused(&env, "ask_incomplete", "subject.packet", || {
        raise(&env, "raiser", &["recipient=person:owner"], &[&b], None)
    });

    // shirabe's order: the escalate first, before its content exists, then
    // the content write. Bad content is refused at the write and stores
    // nothing; the escalate stays raised, waiting for its content.
    let mut bad = shaped();
    bad["options"][1].as_object_mut().unwrap().remove("reason");
    let p = packet_of(&bad);
    let out = raise(&env, "raiser", &["recipient=person:owner", &p], &[&b], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    refused(&env, "ask_incomplete", "options[1].reason", || {
        write_content(&env, "raiser", &id, &bytes(&bad))
    });
    let read = env.run(&[
        "decisions",
        "content",
        "read",
        &format!(
            "{}/{id}",
            out.json()["decision"]["session"]["id"].as_str().unwrap()
        ),
    ]);
    assert_ne!(read.code, 0, "no content was stored: {}", read.all());

    // The well-shaped write that follows a raise is accepted.
    let p = packet_of(&shaped());
    let out = raise(&env, "raiser", &["recipient=person:owner", &p], &[&b], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    let w = write_content(&env, "raiser", &id, &bytes(&shaped()));
    assert_eq!(w.code, 0, "{}", w.all());

    // shirabe's stored form keeps the question proper in `ask` and the
    // three paragraphs joined in `question`; that is accepted too.
    let mut stored = shaped();
    stored["ask"] = stored["question"].clone();
    stored["question"] = json!(format!(
        "{}\n\n{}\n\n{}",
        stored["context"].as_str().unwrap(),
        stored["problem"].as_str().unwrap(),
        stored["ask"].as_str().unwrap()
    ));
    let p = packet_of(&stored);
    let out = raise(
        &env,
        "raiser",
        &["recipient=person:owner", &p, "need=decision"],
        &[&b],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    let w = write_content(&env, "raiser", &id, &bytes(&stored));
    assert_eq!(w.code, 0, "{}", w.all());
}

#[test]
fn a_raise_carrying_both_parts_succeeds_and_its_packet_carries_them() {
    let env = setup();
    let a = attempt(&env, "raiser", "undecided", &[]);
    let b = format!("raiser:{a}");
    let n = need("ask", ["confirmed", "declined"]);
    let out = raise(&env, "raiser", &["recipient=person:owner"], &[&b], Some(&n));
    assert_eq!(out.code, 0, "{}", out.all());
    let v = out.json();
    let identity = format!(
        "{}/{}",
        v["decision"]["session"]["id"].as_str().unwrap(),
        v["id"].as_str().unwrap()
    );
    let read = env.ok(&["decisions", "content", "read", &identity]);
    let content: Value = serde_json::from_str(&read.stdout).unwrap();
    assert_eq!(content["context"], n["context"]);
    assert_eq!(content["problem"], n["problem"]);
    assert_eq!(content["question"], "Which store backs the cache?");
    let options = content["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    // The recommendation first, each option with its reason.
    assert_eq!(options[0]["label"], "yes");
    assert_eq!(options[0]["reason"], n["options"][0]["reason"]);
    assert_eq!(options[1]["label"], "no");
    assert_eq!(options[1]["reason"], n["options"][1]["reason"]);
    // The stored packet is the hash of that content.
    assert_eq!(
        v["decision"]["subject"]["packet"].as_str().unwrap(),
        fx::packet(read.stdout.as_bytes())
    );

    // An untyped ask with a tied attempt and a stored, shaped content too.
    let p = packet_of(&shaped());
    let out = raise(&env, "raiser", &["recipient=person:owner", &p], &[&b], None);
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn a_pass_up_to_a_person_needs_the_passing_sessions_own_tied_attempt() {
    let env = setup();
    // The worker's question to its coordinator is a session ask: exempt.
    let out = raise(&env, "raiser", &["recipient=session:coord"], &[], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let bare = out.json()["id"].as_str().unwrap().to_string();
    // A shaped one, with its content stored.
    let p = packet_of(&shaped());
    let raiser_attempt = attempt(&env, "raiser", "undecided", &[]);
    let rb = format!("raiser:{raiser_attempt}");
    let out = raise(
        &env,
        "raiser",
        &["recipient=session:coord", &p],
        &[&rb],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    let w = write_content(&env, "raiser", &id, &bytes(&shaped()));
    assert_eq!(w.code, 0, "{}", w.all());
    let q = format!("raiser:{id}");

    // No basis; the raiser's attempt; the coordinator's attempt tied to
    // another question; a decided one.
    refused(&env, "attempt_required", "basis", || {
        readdress(&env, "raiser", &id, "coord", "person:owner", &[])
    });
    refused(&env, "attempt_required", "basis", || {
        readdress(&env, "raiser", &id, "coord", "person:owner", &[&rb])
    });
    let elsewhere = attempt(&env, "coord", "undecided", &[&format!("raiser:{bare}")]);
    refused(&env, "attempt_required", "basis", || {
        readdress(
            &env,
            "raiser",
            &id,
            "coord",
            "person:owner",
            &[&format!("coord:{elsewhere}")],
        )
    });
    let decided = attempt(&env, "coord", "decided", &[&q]);
    refused(&env, "attempt_required", "basis", || {
        readdress(
            &env,
            "raiser",
            &id,
            "coord",
            "person:owner",
            &[&format!("coord:{decided}")],
        )
    });

    // The bare question has no packet: the shape check refuses it once
    // the coordinator has its attempt.
    let tied_bare = attempt(&env, "coord", "undecided", &[&format!("raiser:{bare}")]);
    refused(&env, "ask_incomplete", "subject.packet", || {
        readdress(
            &env,
            "raiser",
            &bare,
            "coord",
            "person:owner",
            &[&format!("coord:{tied_bare}")],
        )
    });

    // The coordinator's own undecided attempt tied to the question passes.
    let own = attempt(&env, "coord", "undecided", &[&q]);
    let out = readdress(
        &env,
        "raiser",
        &id,
        "coord",
        "person:owner",
        &[&format!("coord:{own}")],
    );
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn a_pass_up_to_a_person_reads_a_stored_content_for_its_shape() {
    let env = setup();
    let mut bad = shaped();
    bad["context"] = json!("one\n\ntwo");
    let p = packet_of(&bad);
    // To a session, any content is accepted, and its write isn't checked.
    let out = raise(&env, "raiser", &["recipient=session:coord", &p], &[], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    let w = write_content(&env, "raiser", &id, &bytes(&bad));
    assert_eq!(w.code, 0, "{}", w.all());
    let own = attempt(&env, "coord", "undecided", &[&format!("raiser:{id}")]);
    refused(&env, "ask_incomplete", "context", || {
        readdress(
            &env,
            "raiser",
            &id,
            "coord",
            "person:owner",
            &[&format!("coord:{own}")],
        )
    });
}

#[test]
fn a_pass_up_before_the_content_is_stored_leaves_the_check_to_the_write() {
    let env = setup();
    let mut bad = shaped();
    bad["problem"] = json!("");
    let p = packet_of(&bad);
    let out = raise(&env, "raiser", &["recipient=session:coord", &p], &[], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    let own = attempt(&env, "coord", "undecided", &[&format!("raiser:{id}")]);
    let out = readdress(
        &env,
        "raiser",
        &id,
        "coord",
        "person:owner",
        &[&format!("coord:{own}")],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    // Now waiting on a person, its content meets the shape where it arrives.
    refused(&env, "ask_incomplete", "problem", || {
        write_content(&env, "raiser", &id, &bytes(&bad))
    });
}

#[test]
fn session_recipients_need_neither_part() {
    let env = setup();
    // A raise to a session with no basis and no packet.
    let out = raise(&env, "raiser", &["recipient=session:coord"], &[], None);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    // A pass-up from session to session with neither.
    let out = readdress(&env, "raiser", &id, "coord", "session:director", &[]);
    assert_eq!(out.code, 0, "{}", out.all());
    // A typed need still goes only to a person.
    let out = raise(
        &env,
        "raiser",
        &["recipient=session:coord"],
        &[],
        Some(&need("ask", ["confirmed", "declined"])),
    );
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(out.json()["field"], "subject.recipient");
}

#[test]
fn an_action_need_and_a_non_decision_shirabe_need_need_the_shape_but_no_attempt() {
    let env = setup();
    // An action need: no attempt, but every part.
    let action = need("action", ["done", "declined"]);
    let out = raise(
        &env,
        "raiser",
        &["recipient=person:owner"],
        &[],
        Some(&action),
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let mut half = action.clone();
    half.as_object_mut().unwrap().remove("context");
    refused(&env, "ask_incomplete", "context", || {
        raise(
            &env,
            "raiser",
            &["recipient=person:owner"],
            &[],
            Some(&half),
        )
    });

    // An untyped escalate whose shirabe need is a credential: no attempt,
    // a packet, and content checked at its write.
    let p = packet_of(&shaped());
    let out = raise(
        &env,
        "raiser",
        &["recipient=person:owner", &p, "need=credential"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    refused(&env, "ask_incomplete", "subject.packet", || {
        raise(
            &env,
            "raiser",
            &["recipient=person:owner", "need=credential"],
            &[],
            None,
        )
    });
    let mut bad = shaped();
    bad["options"] = json!([{"label": "Done", "reason": "supplied"}]);
    let p = packet_of(&bad);
    let out = raise(
        &env,
        "raiser",
        &["recipient=person:owner", &p, "need=reserved-step"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    refused(&env, "ask_incomplete", "options", || {
        write_content(&env, "raiser", &id, &bytes(&bad))
    });

    // need=decision needs both.
    let p = packet_of(&shaped());
    refused(&env, "attempt_required", "basis", || {
        raise(
            &env,
            "raiser",
            &["recipient=person:owner", &p, "need=decision"],
            &[],
            None,
        )
    });
    let a = attempt(&env, "raiser", "undecided", &[]);
    refused(&env, "ask_incomplete", "subject.packet", || {
        raise(
            &env,
            "raiser",
            &["recipient=person:owner", "need=decision"],
            &[&format!("raiser:{a}")],
            None,
        )
    });
}
