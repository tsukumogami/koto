//! A session log and a ledger in the form koto 0.63.0 writes, where no
//! record of the classifier has a `stability`, keep working.
//!
//! The files in `tests/fixtures/classifier-log-v0.63.0/` hold one session:
//! the classifier's answer to the question `verdict` may not act and the
//! agent answers it, the criterion `wording` passes, and `reasons` gets no
//! verdict, falls back to the agent and is passed by the agent. The release
//! 0.63.0 wrote them, on a made-up template and with a local stand-in for the
//! classifier, whose answers and token counts are invented. Changed by hand
//! are only the folders and the machine's name. `@ROOT@` stands for the test's
//! own folder.
//!
//! The template's file name and the log's `template_hash` are the SHA-256 of
//! the template's bytes, so it can't be edited or reformatted on its own. In
//! the log, the event with `seq` n stands on line n + 1, after the header.

#![cfg(unix)]

#[path = "support/decider_stub.rs"]
mod decider_stub;
#[path = "support/host_session.rs"]
mod host_session;

#[path = "support/decider_session.rs"]
mod decider_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;

use decider_session::*;
use koto::decider::ledger::{AnsweredRecord, CheckedRecord, ConsultedRecord};
use koto::engine::types::Event;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

/// The compiled template the session ran on.
const COMPILED: &str = "ced22dd1c1dc9b8c11959432fe31d0e7d4a994612140633a5d847d74ef21f15d.json";

fn fixture(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/classifier-log-v0.63.0");
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A harness holding the older session up to and with the event `last`, and
/// the ledger.
fn older_session(last: u64) -> Harness {
    let h = Harness::new("");
    let root = std::fs::canonicalize(&h.dir).unwrap();
    let log: String = fixture("session.jsonl")
        .lines()
        .take(1 + last as usize)
        .map(|l| l.replace("@ROOT@", root.to_str().unwrap()) + "\n")
        .collect();
    write(h.state_path(), &log);
    write(
        h.home().join(".cache/koto").join(COMPILED),
        &fixture(COMPILED),
    );
    write(
        h.home().join(".koto/_decider_ledger.jsonl"),
        &fixture("ledger.jsonl"),
    );
    h
}

fn run(h: &Harness, args: &[&str]) -> Output {
    let mut cmd = h.koto_key();
    // A pass is a gate pass, which needs an established decider.
    cmd.env(
        "CLAUDE_CODE_SESSION_ID",
        "0f0e0d0c-1111-4222-8333-444455556666",
    );
    cmd.env_remove("KOTO_ANCHOR");
    let out = cmd.args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", describe(&out));
    out
}

/// The one record of `kind` in the run journal.
fn exported(h: &Harness, kind: &str) -> Value {
    let text = std::fs::read_to_string(h.dir.join("sessions/_run_journal.jsonl")).unwrap();
    let mut found: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|r: &Value| r["kind"] == kind)
        .collect();
    assert_eq!(found.len(), 1, "{kind}: {text}");
    found.remove(0)
}

fn assert_same_bytes<T: DeserializeOwned + Serialize>(line: &str) {
    let read: T = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
    assert_eq!(serde_json::to_string(&read).unwrap(), line);
}

#[test]
fn the_older_records_are_read_and_written_back_with_the_same_bytes() {
    let mut kinds = Vec::new();
    for line in fixture("session.jsonl").lines().skip(1) {
        let v: Value = serde_json::from_str(line).unwrap();
        let ty = v["type"].as_str().unwrap();
        if ty.starts_with("decider_") {
            assert!(!line.contains("stability"), "{line}");
            assert_same_bytes::<Event>(line);
            kinds.push(ty.to_string());
        }
    }
    assert_eq!(
        kinds,
        [
            "decider_consulted",
            "decider_checked",
            "decider_checked",
            "decider_fallback",
            "decider_check_answered"
        ]
    );

    let ledger = fixture("ledger.jsonl");
    assert!(!ledger.contains("stability"));
    let mut kinds = Vec::new();
    for line in ledger.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        let kind = v["kind"].as_str().unwrap().to_string();
        // The ledger's writer puts `kind` in front of the record.
        let record = line.replacen(&format!("\"kind\":\"{kind}\","), "", 1);
        match kind.as_str() {
            "consulted" => assert_same_bytes::<ConsultedRecord>(&record),
            "answered" => assert_same_bytes::<AnsweredRecord>(&record),
            "checked" => assert_same_bytes::<CheckedRecord>(&record),
            other => panic!("{other}: {line}"),
        }
        kinds.push(kind);
    }
    assert_eq!(kinds, ["consulted", "answered", "checked", "checked"]);
}

#[test]
fn status_and_the_report_read_the_older_files() {
    let h = older_session(13);
    let before = h.raw_log();
    let status = json_out(&run(&h, &["status", WF]));
    assert_eq!(status["current_state"], "work", "{status}");
    assert_eq!(status["is_terminal"], false, "{status}");

    let report = json_out(&run(&h, &["decider", "report", "--json"]));
    let questions = report["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 1, "{report}");
    let q = &questions[0];
    assert_eq!(q["consultations"], 1, "{q}");
    assert_eq!(q["outcomes"]["not_applied"], 1, "{q}");
    assert_eq!(q["paired"], 1, "{q}");
    assert_eq!(q["disagreements"][0]["agent"], "proceed", "{q}");
    assert_eq!(q["disagreements"][0]["decider"], "stop", "{q}");
    let checks: Vec<(&Value, &Value, &Value)> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (&c["rule_id"], &c["pass"], &c["unanswered"]))
        .collect();
    assert_eq!(json!(checks), json!([["reasons", 0, 1], ["wording", 1, 0]]));
    for (count, lines) in [("lines", 4), ("skipped_malformed", 0), ("unknown_kind", 0)] {
        assert_eq!(report["header"][count], lines, "{count}: {report}");
    }
    assert_eq!(h.raw_log(), before, "reading changed the log");
}

#[test]
fn an_agents_answer_to_an_older_consultation_is_exported_as_experimental() {
    // Up to the delivery of `review`, before the agent answered.
    let h = older_session(5);
    let data = r#"{"verdict": "proceed"}"#;
    let out = run(&h, &["next", WF, "--no-cleanup", "--with-data", data]);
    assert_ne!(state(&json_out(&out)), "review");
    let r = exported(&h, "decider_answered");
    assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
    assert_eq!(r["koto.decider.answer"], "stop", "{r}");
    assert_eq!(r["koto.decider.agent_answer"], "proceed", "{r}");
    assert_eq!(r["koto.decider.consulted_seq"], 4, "{r}");
}

#[test]
fn an_agents_answer_to_an_older_fallback_is_exported_as_experimental() {
    // Up to the delivery of `work`, before the agent answered the criterion.
    let h = older_session(12);
    let mut args = vec!["decider", "answer", WF, "--gate", "comments"];
    args.extend(["--criterion", "reasons", "--answer", "pass"]);
    run(&h, &args);
    let r = exported(&h, "decider_check_answered");
    assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
    assert_eq!(r["koto.decider.answer"], "pass", "{r}");
    assert_eq!(r["koto.decider.reason"], "provider_error", "{r}");
    assert_eq!(r["koto.decider.fallback_seq"], 10, "{r}");
}

#[test]
fn the_published_feed_form_takes_a_log_with_and_without_the_level() {
    let h = older_session(13);
    let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/reference/session-feed.md");
    let validate = |log: &Path| {
        let mut cmd = h.koto();
        cmd.args(["template", "validate-feed"]).arg(log);
        cmd.env("KOTO_FEED_SPEC", &spec).output().unwrap()
    };
    let out = validate(&h.state_path());
    assert!(out.status.success(), "without: {}", describe(&out));

    for (level, accepted) in [
        (json!("stable"), true),
        (json!("experimental"), true),
        (json!(1), false),
    ] {
        let mut levelled = 0;
        let log: String = h
            .raw_log()
            .lines()
            .map(|line| {
                let mut v: Value = serde_json::from_str(line).unwrap();
                if v["type"] == "decider_checked" || v["type"] == "decider_fallback" {
                    v["payload"]["stability"] = level.clone();
                    levelled += 1;
                }
                format!("{v}\n")
            })
            .collect();
        assert_eq!(levelled, 3);
        let path = h.dir.join("levelled.jsonl");
        std::fs::write(&path, log).unwrap();
        let out = validate(&path);
        assert_eq!(
            out.status.success(),
            accepted,
            "{level}: {}",
            describe(&out)
        );
    }
}
