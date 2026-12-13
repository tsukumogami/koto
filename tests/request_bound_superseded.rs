//! Integration tests for `bound_superseded` on the request view: a leg whose
//! bound session was replaced through `koto init --supersede` reads `true`,
//! a live or finished one `false`, and an unbound leg carries no flag.
//!
//! Every test runs the real binary with `HOME` and `KOTO_SESSIONS_BASE`
//! pointed into its own temporary directory.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::Path;

use assert_cmd::Command;
use assert_fs::TempDir;

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    cmd
}

fn run_ok(dir: &Path, args: &[&str]) -> serde_json::Value {
    let output = koto_cmd(dir).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "expected success from {args:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{stdout}"))
}

fn run_quiet_ok(dir: &Path, args: &[&str]) {
    let output = koto_cmd(dir).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "expected success from {args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const TEMPLATE: &str = r#"---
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

/// A request with one `scope` leg naming `scope.md`, and a live `scope-a`
/// session from that template attached to it. Returns the request id.
fn attached(dir: &Path) -> String {
    let template = dir.join("scope.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    init(dir, "scope-a", &[]);
    let envelope = run_ok(
        dir,
        &[
            "request",
            "create",
            "--with-data",
            r#"{"legs":[{"name":"scope","role":"scope","template":"scope.md"}]}"#,
            "--requested-by",
            "deliver-a",
            "--coordinator-of-record",
            "deliver-a",
        ],
    );
    let id = envelope["request_id"].as_str().unwrap().to_string();
    run_ok(
        dir,
        &["request", "attach", &id, "scope", "--session", "scope-a"],
    );
    id
}

fn init(dir: &Path, name: &str, extra: &[&str]) {
    let template = dir.join("scope.md");
    let mut args = vec![
        "init",
        name,
        "--template",
        template.to_str().unwrap(),
        "--var",
        "TOPIC=t1",
    ];
    args.extend_from_slice(extra);
    run_quiet_ok(dir, &args);
}

fn leg(dir: &Path, id: &str) -> serde_json::Value {
    run_ok(dir, &["request", "get", id])["legs"]["scope"].clone()
}

#[test]
fn a_bound_session_replaced_through_supersede_reads_true() {
    let tmp = TempDir::new().unwrap();
    let id = attached(tmp.path());
    assert_eq!(leg(tmp.path(), &id)["bound_superseded"], false);

    init(
        tmp.path(),
        "scope-b",
        &["--continues", "scope-a", "--supersede"],
    );

    let leg = leg(tmp.path(), &id);
    assert_eq!(leg["bound_child"], "scope-a");
    assert_eq!(leg["bound_superseded"], true, "{leg}");
}

#[test]
fn a_live_bound_session_reads_false() {
    let tmp = TempDir::new().unwrap();
    let id = attached(tmp.path());
    // A second session that continues A without superseding it changes
    // nothing for A's leg.
    init(tmp.path(), "scope-b", &[]);

    let leg = leg(tmp.path(), &id);
    assert_eq!(leg["bound_child"], "scope-a");
    assert_eq!(leg["bound_superseded"], false, "{leg}");
}

#[test]
fn a_bound_session_that_finished_reads_false() {
    let tmp = TempDir::new().unwrap();
    let id = attached(tmp.path());
    run_quiet_ok(tmp.path(), &["next", "scope-a"]);

    let leg = leg(tmp.path(), &id);
    assert_eq!(leg["disposition"], "resolved", "{leg}");
    assert_eq!(leg["bound_superseded"], false, "{leg}");
}

#[test]
fn an_unbound_leg_carries_no_flag() {
    let tmp = TempDir::new().unwrap();
    let envelope = run_ok(
        tmp.path(),
        &[
            "request",
            "create",
            "--with-data",
            r#"{"legs":[{"name":"scope","role":"scope","template":"scope.md"}]}"#,
            "--requested-by",
            "deliver-a",
            "--coordinator-of-record",
            "deliver-a",
        ],
    );
    let id = envelope["request_id"].as_str().unwrap();
    let leg = leg(tmp.path(), id);
    assert!(leg["bound_child"].is_null(), "{leg}");
    assert!(leg.get("bound_superseded").is_none(), "{leg}");
}
