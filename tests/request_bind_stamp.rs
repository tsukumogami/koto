//! Integration tests for the observed stamp on a leg's bind, and the
//! `different_driver` mark it makes possible.
//!
//! Every bind koto writes onto a leg, a self-attach and a coordinator's
//! bind alike, carries the binding process's identity as koto read it
//! there: the harness session id from `CLAUDE_CODE_SESSION_ID` and that
//! session's anchor from `KOTO_ANCHOR`, labelled `observed`. `koto request
//! get` shows it as the leg's `bound_by`. On a self-attached leg with a
//! result, the view compares it with the result's `promoted_by` and shows
//! `different_driver`. These tests run the real binary with `HOME` and
//! `KOTO_SESSIONS_BASE` pointed into a temporary directory and give each
//! process the variables it should see.

#![cfg(unix)]

#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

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
/// anchor variable, each set or unset.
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

fn state_path(dir: &Path, name: &str) -> PathBuf {
    dir.join("sessions")
        .join(name)
        .join(format!("koto-{name}.state.jsonl"))
}

/// Open harness session `id`'s anchor, `anchor-<id>`, in the store, and
/// return the harness as a process of that session sees it.
fn harness<'a>(dir: &Path, id: &'a str, anchor: &'a mut String) -> Harness<'a> {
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
    *anchor = format!("anchor-{id}");
    Harness {
        id: Some(id),
        anchor: Some(anchor.as_str()),
    }
}

/// A one-leg request whose `scope` leg names `scope.md`.
fn request(dir: &Path) -> String {
    let created = run_json(
        dir,
        NO_HARNESS,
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

/// A live root session `name` built from `scope.md`.
fn root_session(dir: &Path, name: &str) {
    let template = dir.join("scope.md");
    std::fs::write(&template, SCOPE_TEMPLATE).unwrap();
    run_ok(
        dir,
        NO_HARNESS,
        &[
            "init",
            name,
            "--template",
            template.to_str().unwrap(),
            "--var",
            "TOPIC=t1",
        ],
    );
}

/// A request with a root session attached to its leg by harness `binder`.
fn attached(dir: &Path, binder: Harness, extra: &[&str]) -> String {
    root_session(dir, "scope-t1");
    let id = request(dir);
    let mut args = vec!["request", "attach", &id, "scope", "--session", "scope-t1"];
    args.extend_from_slice(extra);
    run_ok(dir, binder, &args);
    id
}

fn leg(dir: &Path, id: &str) -> serde_json::Value {
    run_json(dir, NO_HARNESS, &["request", "get", id])["legs"]["scope"].clone()
}

fn stamp(harness_id: &str, anchor: &str) -> serde_json::Value {
    serde_json::json!({"harness_id": harness_id, "anchor": anchor, "label": "observed"})
}

/// The check from the issue: A attaches, B promotes.
#[test]
fn a_promotion_by_another_session_is_marked_on_a_self_attached_leg() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let (mut anchor_a, mut anchor_b) = (String::new(), String::new());
    let a = harness(dir, "sess-a", &mut anchor_a);
    let b = harness(dir, "sess-b", &mut anchor_b);
    let id = attached(dir, a, &[]);

    let bound = leg(dir, &id);
    assert_eq!(bound["attach"], "self", "{bound}");
    assert_eq!(
        bound["bound_by"],
        stamp("sess-a", "anchor-sess-a"),
        "{bound}"
    );
    assert!(
        bound.get("different_driver").is_none(),
        "no result yet, so nothing to compare: {bound}"
    );

    run_ok(dir, b, &["next", "scope-t1", "--no-cleanup"]);
    let leg = leg(dir, &id);
    assert_eq!(leg["bound_by"], stamp("sess-a", "anchor-sess-a"), "{leg}");
    assert_eq!(
        leg["promoted_by"],
        stamp("sess-b", "anchor-sess-b"),
        "{leg}"
    );
    assert_eq!(leg["different_driver"], true, "{leg}");
}

/// The session that attached promotes its own result: no mark.
#[test]
fn a_promotion_by_the_binding_session_is_not_marked() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let mut anchor_a = String::new();
    let a = harness(dir, "sess-a", &mut anchor_a);
    let id = attached(dir, a, &[]);
    run_ok(dir, a, &["next", "scope-t1", "--no-cleanup"]);

    let leg = leg(dir, &id);
    assert_eq!(leg["bound_by"], stamp("sess-a", "anchor-sess-a"), "{leg}");
    assert_eq!(
        leg["promoted_by"],
        stamp("sess-a", "anchor-sess-a"),
        "{leg}"
    );
    assert_eq!(leg["different_driver"], false, "{leg}");
}

/// An id koto couldn't read on either side can't show the drivers are
/// the same, so the leg is marked.
#[test]
fn an_unknown_id_on_either_side_is_marked() {
    // The binder's id unreadable, the promoter's known.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let mut anchor_b = String::new();
    let b = harness(dir, "sess-b", &mut anchor_b);
    let id = attached(dir, NO_HARNESS, &[]);
    run_ok(dir, b, &["next", "scope-t1", "--no-cleanup"]);
    let leg_1 = leg(dir, &id);
    assert_eq!(leg_1["bound_by"], stamp("unknown", "unknown"), "{leg_1}");
    assert_eq!(leg_1["different_driver"], true, "{leg_1}");

    // The binder's id known, the promoter's unreadable.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let mut anchor_a = String::new();
    let a = harness(dir, "sess-a", &mut anchor_a);
    let id = attached(dir, a, &[]);
    run_ok(
        dir,
        Harness {
            id: Some("a b;c"),
            anchor: None,
        },
        &["next", "scope-t1", "--no-cleanup"],
    );
    let leg_2 = leg(dir, &id);
    assert_eq!(leg_2["promoted_by"], stamp("unknown", "unknown"), "{leg_2}");
    assert_eq!(leg_2["different_driver"], true, "{leg_2}");
}

/// Both ids unreadable: the two stamps carry the same `unknown` id, so
/// comparing ids alone would call them one driver. Two ids koto couldn't
/// read show nothing about whether one session made both writes, so the
/// leg is still marked.
#[test]
fn an_unknown_id_on_both_sides_is_marked() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let id = attached(dir, NO_HARNESS, &[]);
    run_ok(dir, NO_HARNESS, &["next", "scope-t1", "--no-cleanup"]);

    let leg = leg(dir, &id);
    assert_eq!(leg["bound_by"], stamp("unknown", "unknown"), "{leg}");
    assert_eq!(leg["promoted_by"], stamp("unknown", "unknown"), "{leg}");
    assert_eq!(leg["different_driver"], true, "{leg}");
}

/// `--issued-by` naming another session neither turns a self-attach into
/// an on-behalf bind nor changes who the bind is stamped with.
#[test]
fn issued_by_cannot_turn_a_self_attach_into_an_unmarked_bind() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let (mut anchor_a, mut anchor_c) = (String::new(), String::new());
    let a = harness(dir, "sess-a", &mut anchor_a);
    let c = harness(dir, "sess-c", &mut anchor_c);
    let id = attached(dir, a, &["--issued-by", "sess-b"]);
    run_ok(dir, c, &["next", "scope-t1", "--no-cleanup"]);

    let leg = leg(dir, &id);
    assert_eq!(leg["attach"], "self", "{leg}");
    assert_eq!(leg["bound_by"], stamp("sess-a", "anchor-sess-a"), "{leg}");
    assert_eq!(
        leg["promoted_by"],
        stamp("sess-c", "anchor-sess-c"),
        "{leg}"
    );
    assert_eq!(leg["different_driver"], true, "{leg}");
}

/// A coordinator binds a dispatched child, which a different process then
/// drives: the bind is stamped, and the leg is never marked.
#[test]
fn an_on_behalf_bind_is_stamped_and_never_marked() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let (mut anchor_c, mut anchor_w) = (String::new(), String::new());
    let coordinator = harness(dir, "sess-coord", &mut anchor_c);
    let worker = harness(dir, "sess-worker", &mut anchor_w);

    root_session(dir, "coord-a");
    let template = dir.join("scope.md");
    run_ok(
        dir,
        coordinator,
        &[
            "init",
            "child-1",
            "--template",
            template.to_str().unwrap(),
            "--var",
            "TOPIC=t1",
            "--parent",
            "coord-a",
        ],
    );
    koto::engine::claim::rewrite_header_atomically(&state_path(dir, "child-1"), |mut h| {
        h.needs_agent = Some(true);
        h.role = Some("scrutineer".into());
        h.coordinator_of_record = Some("coord-a".into());
        h
    })
    .unwrap();
    let id = request(dir);
    run_ok(
        dir,
        coordinator,
        &["request", "bind", &id, "scope", "--child", "child-1"],
    );
    let bound = leg(dir, &id);
    assert!(bound.get("attach").is_none(), "{bound}");
    assert_eq!(
        bound["bound_by"],
        stamp("sess-coord", "anchor-sess-coord"),
        "{bound}"
    );

    run_ok(
        dir,
        worker,
        &["next", "child-1", "--dispatch-epoch", "0", "--no-cleanup"],
    );
    let leg = leg(dir, &id);
    assert_eq!(leg["disposition"], "resolved", "{leg}");
    assert_eq!(
        leg["promoted_by"],
        stamp("sess-worker", "anchor-sess-worker"),
        "{leg}"
    );
    assert!(
        leg.get("different_driver").is_none(),
        "an on-behalf bind is never marked: {leg}"
    );
}
