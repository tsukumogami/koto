//! Integration tests for the observed stamp on a request leg's result.
//!
//! Every result koto writes onto a leg carries the writing process's
//! identity as koto read it there: the harness session id from
//! `CLAUDE_CODE_SESSION_ID` and that session's anchor from `KOTO_ANCHOR`,
//! labelled `observed`. `koto request get` shows it as the leg's
//! `promoted_by`. These tests run the real binary with `HOME` and
//! `KOTO_SESSIONS_BASE` pointed into a temporary directory and give each
//! process the variables it should see.

#![cfg(unix)]

#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::Path;

use assert_cmd::Command;
use assert_fs::TempDir;

const SCOPE_TEMPLATE: &str = r#"---
name: scope
version: "1.0"
initial_state: work
variables:
  TOPIC:
    required: true
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Scope {{TOPIC}}.

## done

Done.
"#;

/// A harness session as a process sees it: the id variable and the
/// anchor variable, each set, set empty, or unset.
#[derive(Clone, Copy)]
struct Harness<'a> {
    id: Option<&'a str>,
    anchor: Option<&'a str>,
}

const NO_HARNESS: Harness<'static> = Harness {
    id: None,
    anchor: None,
};

fn koto_cmd(dir: &Path, harness: Harness) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.env_remove("KOTO_ANCHOR");
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    if let Some(id) = harness.id {
        cmd.env("CLAUDE_CODE_SESSION_ID", id);
    }
    if let Some(anchor) = harness.anchor {
        cmd.env("KOTO_ANCHOR", anchor);
    }
    cmd
}

fn run_ok(dir: &Path, harness: Harness, args: &[&str]) -> String {
    let output = koto_cmd(dir, harness).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "expected success from {args:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

fn run_json(dir: &Path, harness: Harness, args: &[&str]) -> serde_json::Value {
    let stdout = run_ok(dir, harness, args);
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{stdout}"))
}

/// Open harness session `id`'s anchor, `anchor-<id>`, in the store.
fn open_anchor(dir: &Path, id: &str) -> String {
    run_ok(
        dir,
        NO_HARNESS,
        &[
            "session",
            "anchor",
            "open",
            "--harness-session",
            id,
            "--source",
            "startup",
            "--observed-key",
            &format!("key-{id}"),
        ],
    );
    format!("anchor-{id}")
}

/// A one-leg request whose `scope` leg names `scope.md`, and a live
/// `scope-t1` session built from it.
fn request_and_session(dir: &Path, owner: Harness) -> String {
    let template = dir.join("scope.md");
    std::fs::write(&template, SCOPE_TEMPLATE).unwrap();
    run_ok(
        dir,
        owner,
        &[
            "init",
            "scope-t1",
            "--template",
            template.to_str().unwrap(),
            "--var",
            "TOPIC=t1",
        ],
    );
    let created = run_json(
        dir,
        owner,
        &[
            "request",
            "create",
            "--with-data",
            r#"{"legs":[{"name":"scope","role":"scope","template":"scope.md","inputs":{"TOPIC":"t1"}}]}"#,
            "--requested-by",
            "deliver-a",
            "--coordinator-of-record",
            "deliver-a",
        ],
    );
    created["request_id"].as_str().unwrap().to_string()
}

fn leg(dir: &Path, id: &str) -> serde_json::Value {
    run_json(dir, NO_HARNESS, &["request", "get", id])["legs"]["scope"].clone()
}

fn stamp(harness_id: &str, anchor: &str) -> serde_json::Value {
    serde_json::json!({"harness_id": harness_id, "anchor": anchor, "label": "observed"})
}

/// Session A attaches the leg; session B runs the terminal tick.
#[test]
fn the_promoting_session_is_stamped_not_the_attaching_one() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let anchor_a = open_anchor(dir, "sess-a");
    let anchor_b = open_anchor(dir, "sess-b");
    let a = Harness {
        id: Some("sess-a"),
        anchor: Some(&anchor_a),
    };
    let b = Harness {
        id: Some("sess-b"),
        anchor: Some(&anchor_b),
    };
    let id = request_and_session(dir, a);
    run_ok(
        dir,
        a,
        &["request", "attach", &id, "scope", "--session", "scope-t1"],
    );
    run_ok(dir, b, &["next", "scope-t1", "--no-cleanup"]);

    let leg = leg(dir, &id);
    assert_eq!(leg["result_source"], "promoted", "{leg}");
    assert_eq!(
        leg["promoted_by"],
        stamp("sess-b", "anchor-sess-b"),
        "{leg}"
    );
}

/// A claimed `--issued-by` never reaches the stamp.
#[test]
fn issued_by_leaves_the_stamp_naming_the_observed_session() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let anchor_b = open_anchor(dir, "sess-b");
    let b = Harness {
        id: Some("sess-b"),
        anchor: Some(&anchor_b),
    };
    let id = request_and_session(dir, NO_HARNESS);
    run_ok(
        dir,
        b,
        &[
            "request",
            "attach",
            &id,
            "scope",
            "--session",
            "scope-t1",
            "--issued-by",
            "someone-else",
        ],
    );
    run_ok(dir, b, &["next", "scope-t1", "--no-cleanup"]);
    let promoted = leg(dir, &id);
    assert_eq!(promoted["promoted_by"], stamp("sess-b", "anchor-sess-b"));

    // The explicit path, which takes --issued-by itself, is stamped the
    // same way.
    let other = run_json(
        dir,
        NO_HARNESS,
        &[
            "request",
            "create",
            "--with-data",
            r#"{"legs":[{"name":"scope","role":"scope","template":"scope.md","inputs":{}}]}"#,
            "--requested-by",
            "deliver-a",
            "--coordinator-of-record",
            "deliver-a",
        ],
    )["request_id"]
        .as_str()
        .unwrap()
        .to_string();
    run_ok(
        dir,
        b,
        &[
            "request",
            "resolve",
            &other,
            "scope",
            "--with-data",
            r#"{"status":"success","summary":"done"}"#,
            "--issued-by",
            "someone-else",
        ],
    );
    let explicit = leg(dir, &other);
    assert_eq!(explicit["result_source"], "explicit", "{explicit}");
    assert_eq!(explicit["promoted_by"], stamp("sess-b", "anchor-sess-b"));
}

/// An id koto can't read still records the result, stamped `unknown`.
#[test]
fn an_unreadable_harness_id_is_stamped_unknown_and_the_result_still_lands() {
    for (label, id_var) in [
        ("unset", None),
        ("empty", Some("")),
        ("refused characters", Some("a b;c")),
    ] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        // An anchor that exists, so only the id decides the outcome.
        let anchor = open_anchor(dir, "sess-x");
        let promoter = Harness {
            id: id_var,
            anchor: Some(&anchor),
        };
        let id = request_and_session(dir, NO_HARNESS);
        run_ok(
            dir,
            NO_HARNESS,
            &["request", "attach", &id, "scope", "--session", "scope-t1"],
        );
        run_ok(dir, promoter, &["next", "scope-t1", "--no-cleanup"]);

        let leg = leg(dir, &id);
        assert_eq!(leg["disposition"], "resolved", "{label}: {leg}");
        assert_eq!(
            leg["promoted_by"],
            stamp("unknown", "unknown"),
            "{label}: an unreadable id is unknown, never missing: {leg}"
        );
    }
}

/// The stamp lives on the request, so removing the promoting session
/// and closing its anchor leaves it in place.
#[test]
fn the_stamp_outlives_the_promoting_session() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let anchor_b = open_anchor(dir, "sess-b");
    let b = Harness {
        id: Some("sess-b"),
        anchor: Some(&anchor_b),
    };
    let id = request_and_session(dir, b);
    run_ok(
        dir,
        b,
        &["request", "attach", &id, "scope", "--session", "scope-t1"],
    );
    run_ok(dir, b, &["next", "scope-t1", "--no-cleanup"]);
    let before = leg(dir, &id)["promoted_by"].clone();
    assert_eq!(before, stamp("sess-b", "anchor-sess-b"));

    run_ok(dir, NO_HARNESS, &["session", "cleanup", "scope-t1"]);
    run_ok(
        dir,
        NO_HARNESS,
        &[
            "session",
            "anchor",
            "close",
            "--key",
            "key-sess-b",
            "--harness-session",
            "sess-b",
        ],
    );
    assert!(!dir.join("sessions").join("scope-t1").exists());
    assert_eq!(leg(dir, &id)["promoted_by"], before);
}
