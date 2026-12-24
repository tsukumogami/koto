//! `koto session origin`'s `ties` through the CLI: which sessions stand
//! above an anchor, what kind of tie each one is, and since when.
//!
//! The names are the ones the design uses: `lead` starts `manager`,
//! `manager` starts `worker`, and `manager-1`, `manager-2` and `manager-3`
//! are the manager's anchors, each opened by a `/clear` after the one
//! before. Every test runs in a scratch home.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::Path;

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::Value;

// ===== Harness =====

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    for var in [
        "CLAUDE_CODE_SESSION_ID",
        "KOTO_SESSION_BACKEND",
        "KOTO_ANCHOR",
        "KOTO_DISPATCHER_ANCHOR",
        "KOTO_DISPATCHER_PREFIX",
        "KOTO_RETENTION_IDLE_PERIOD",
        "KOTO_WORKFLOWS_DIR",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    cmd
}

/// Run koto in `dir`, which must exit 0, and return what it printed.
fn koto(dir: &Path, args: &[&str]) -> String {
    let out = koto_cmd(dir).args(args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The token of an agent process with id `pid`, started 30 seconds ago.
fn token(pid: u32) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!("host:{pid}:{}", now - 30)
}

/// Open the anchor of conversation `name`, as the start hook does.
fn open(dir: &Path, name: &str, source: &str, process: &str, by: Option<&str>) -> String {
    let harness = format!("--harness-session={name}");
    let source = format!("--source={source}");
    let process = format!("--process={process}");
    let by = by.map(|b| format!("--dispatched-by={b}"));
    let mut args = vec![
        "session",
        "anchor",
        "open",
        harness.as_str(),
        source.as_str(),
        process.as_str(),
    ];
    args.extend(by.as_deref());
    koto(dir, &args)
}

fn correct(dir: &Path, anchor: &str, old: &str, new: &str) {
    koto(
        dir,
        &[
            "session",
            "anchor",
            "correct",
            &format!("--anchor={anchor}"),
            &format!("--old={old}"),
            &format!("--new={new}"),
        ],
    );
}

/// The predecessor the event that created `anchor` records.
fn recorded_predecessor(dir: &Path, anchor: &str) -> Option<String> {
    let log = dir
        .join("sessions")
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"));
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["type"] == "anchor_started")
        .and_then(|v| v["payload"]["predecessor"].as_str().map(str::to_string))
}

/// `lead`, `other` and `manager-1`, then a `/clear` to `manager-2`. Returns
/// the manager's process token.
fn cleared_once(dir: &Path) -> String {
    let manager = token(200);
    open(dir, "lead", "startup", &token(100), None);
    open(dir, "other", "startup", &token(101), None);
    open(dir, "manager-1", "startup", &manager, Some("anchor-lead"));
    open(dir, "manager-2", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-2").as_deref(),
        Some("anchor-manager-1")
    );
    manager
}

// ===== The anchor a `/clear` continues from =====

/// Resuming the first conversation writes to its anchor's log after the
/// second was opened. The next `/clear` still follows the second.
#[test]
fn a_clear_after_a_resume_of_the_first_conversation_follows_the_anchor_opened_last() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    open(dir, "manager-1", "resume", &manager, Some("anchor-lead"));
    open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-3").as_deref(),
        Some("anchor-manager-2")
    );
}

/// The same with a correction of the first anchor's dispatcher.
#[test]
fn a_clear_after_a_correction_of_the_first_anchor_follows_the_anchor_opened_last() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    correct(dir, "anchor-manager-1", "anchor-lead", "anchor-other");
    open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-3").as_deref(),
        Some("anchor-manager-2")
    );
}
