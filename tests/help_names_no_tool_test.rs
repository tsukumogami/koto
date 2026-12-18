//! koto names no other tool in what it prints.
//!
//! koto is called by launchers, watchers and workspace commands it doesn't
//! know by name (DESIGN-session-mode.md, Decision 6): a caller is described
//! by what it does, never by what it is called. Two checks hold that line
//! for the one tool most likely to leak in, `niwa`, matched without regard
//! to case:
//!
//! - every command's short and long help, walked from
//!   `koto::cli::App::command()` so a new command is covered the day it is
//!   added;
//! - every `koto session mode` verb's stdout and stderr, through its success
//!   answer and each error code it can exit with, run through the real
//!   binary in a scratch HOME.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use clap::CommandFactory;
use serde_json::Value;
use tempfile::TempDir;

/// The name koto never prints.
const TOOL: &str = "niwa";

fn names_tool(text: &str) -> bool {
    text.to_ascii_lowercase().contains(TOOL)
}

/// Render the short and long help of `cmd` and of every command under it,
/// collecting the path of each one whose help names the tool.
fn scan_help(cmd: &clap::Command, path: &str, seen: &mut usize, hits: &mut Vec<String>) {
    let mut own = cmd.clone();
    let short = own.render_help().to_string();
    let long = own.render_long_help().to_string();
    *seen += 1;
    for (kind, text) in [("short", &short), ("long", &long)] {
        if names_tool(text) {
            let line = text
                .lines()
                .find(|l| names_tool(l))
                .unwrap_or_default()
                .trim();
            hits.push(format!("{path} ({kind} help): {line}"));
        }
    }
    for sub in cmd.get_subcommands() {
        scan_help(sub, &format!("{path} {}", sub.get_name()), seen, hits);
    }
}

#[test]
fn no_help_names_another_tool() {
    let mut root = koto::cli::App::command();
    root.build();
    let mut seen = 0;
    let mut hits = Vec::new();
    scan_help(&root, "koto", &mut seen, &mut hits);
    // The walk reached the nested verbs, not just the root.
    assert!(seen > 50, "only {seen} commands walked");
    assert!(
        hits.is_empty(),
        "help names `{TOOL}`; describe the caller by what it does instead:\n{}",
        hits.join("\n")
    );
}

// ---------------------------------------------------------------------
// `koto session mode` output
// ---------------------------------------------------------------------

const ID_A: &str = "0a6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const ID_OTHER: &str = "2c6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const ID_BROKEN: &str = "3d6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const ID_NONE: &str = "4e6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const PAST: &str = "2026-01-01T00:00:00Z";

struct Env {
    tmp: TempDir,
    home: PathBuf,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn error_code(&self) -> String {
        serde_json::from_str::<Value>(self.stdout.trim())
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_string))
            .unwrap_or_default()
    }
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Env { tmp, home }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut cmd = koto_command::koto_std();
        cmd.current_dir(&self.home)
            .env("HOME", &self.home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_ANCHOR")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.args(args).output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn open(&self, id: &str) {
        let out = self.run(
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                id,
                "--source",
                "startup",
                "--process",
                "host:4242:0",
            ],
            &[],
        );
        assert_eq!(out.code, 0, "anchor open {id}: {}", out.stderr);
    }

    /// Leave `id`'s mode file unparseable, so every verb on it fails to
    /// read the store.
    fn break_mode_file(&self, id: &str) {
        let path = self
            .home
            .join(".koto/sessions")
            .join(format!("anchor-{id}"))
            .join("ctx/koto/anchor/mode");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{\"v\":1,\"record\":").unwrap();
    }

    /// An account home with no transcripts, so a person's set from inside
    /// a session finds no person's turn.
    fn empty_account(&self) -> String {
        let account = self.tmp.path().join("account");
        std::fs::create_dir_all(&account).unwrap();
        account.to_str().unwrap().to_string()
    }
}

fn set(id: &str, mode: &str, by: &str) -> Vec<String> {
    words(&["set", id, "--mode", mode, "--by", by, "--label", "shell"])
}

fn launch(id: &str, mode: &str) -> Vec<String> {
    words(&[
        "launch", id, "--mode", mode, "--by", "person", "--at", PAST, "--label", "dispatch",
    ])
}

fn activity(id: &str, at: &str) -> Vec<String> {
    words(&["activity", id, "--at", at, "--label", "tty"])
}

fn caller_get(id: &str) -> Vec<String> {
    words(&[
        "get",
        id,
        "--caller-mode",
        "interactive",
        "--caller-origin",
        "launch",
        "--caller-by",
        "person",
        "--caller-at",
        PAST,
        "--caller-label",
        "dispatch",
    ])
}

fn words(w: &[&str]) -> Vec<String> {
    w.iter().map(|s| s.to_string()).collect()
}

#[test]
fn session_mode_output_names_no_other_tool() {
    let env = Env::new();
    env.open(ID_A);
    env.open(ID_OTHER);
    env.open(ID_BROKEN);
    env.break_mode_file(ID_BROKEN);
    let account = env.empty_account();
    let inside: Vec<(&str, &str)> = vec![
        ("CLAUDE_CODE_SESSION_ID", ID_A),
        ("KOTO_TEST_ACCOUNT_HOME", account.as_str()),
    ];

    // (verb, args, inside a session, the error code expected; "" for success)
    let cases: Vec<(&str, Vec<String>, bool, &str)> = vec![
        // set
        ("set", set(ID_A, "auto", "person"), false, ""),
        ("set", set(ID_A, "manual", "person"), false, "invalid_value"),
        ("set", set(ID_NONE, "auto", "person"), false, "no_anchor"),
        ("set", set(ID_OTHER, "auto", "agent"), true, "other_session"),
        (
            "set",
            set(ID_A, "auto", "person"),
            true,
            "person_turn_required",
        ),
        (
            "set",
            set(ID_BROKEN, "auto", "person"),
            false,
            "store_unreadable",
        ),
        // launch
        ("launch", launch(ID_OTHER, "interactive"), false, ""),
        ("launch", launch(ID_A, "manual"), false, "invalid_value"),
        ("launch", launch(ID_NONE, "auto"), false, "no_anchor"),
        ("launch", launch(ID_A, "auto"), true, "other_session"),
        (
            "launch",
            launch(ID_BROKEN, "auto"),
            false,
            "store_unreadable",
        ),
        // lease, taken and released
        (
            "lease",
            words(&["lease", ID_A, "--holder", "window:main"]),
            false,
            "",
        ),
        (
            "lease",
            words(&["lease", ID_A, "--holder", "window:main", "--release"]),
            false,
            "",
        ),
        (
            "lease",
            words(&["lease", ID_A, "--holder", "w", "--for", "5"]),
            false,
            "invalid_value",
        ),
        (
            "lease",
            words(&["lease", ID_NONE, "--holder", "w"]),
            false,
            "no_anchor",
        ),
        (
            "lease",
            words(&["lease", ID_A, "--holder", "w"]),
            true,
            "other_session",
        ),
        (
            "lease",
            words(&["lease", ID_BROKEN, "--holder", "w"]),
            false,
            "store_unreadable",
        ),
        // activity
        ("activity", activity(ID_A, PAST), false, ""),
        (
            "activity",
            activity(ID_A, "yesterday"),
            false,
            "invalid_value",
        ),
        ("activity", activity(ID_NONE, PAST), false, "no_anchor"),
        ("activity", activity(ID_A, PAST), true, "other_session"),
        (
            "activity",
            activity(ID_BROKEN, PAST),
            false,
            "store_unreadable",
        ),
        // get
        ("get", words(&["get", ID_A]), false, ""),
        ("get", words(&["get", ID_A, "--window", "60"]), false, ""),
        ("get", caller_get(ID_NONE), false, ""),
        (
            "get",
            words(&["get", ID_A, "--window", "0"]),
            false,
            "invalid_value",
        ),
        ("get", words(&["get", ID_NONE]), false, "no_anchor"),
        ("get", caller_get(ID_A), true, "other_session"),
        ("get", words(&["get", ID_BROKEN]), false, "store_unreadable"),
    ];

    let mut hits = Vec::new();
    for (verb, args, in_session, want) in &cases {
        let mut full = vec!["session", "mode"];
        full.extend(args.iter().map(String::as_str));
        let out = env.run(&full, if *in_session { &inside } else { &[] });
        let what = format!("{verb} {args:?} (inside: {in_session})");
        if want.is_empty() {
            assert_eq!(out.code, 0, "{what}: {}", out.stdout);
            assert!(out.stdout.contains("\"because\""), "{what}: {}", out.stdout);
        } else {
            let exit = if *want == "store_unreadable" { 3 } else { 2 };
            assert_eq!(
                (out.code, out.error_code().as_str()),
                (exit, *want),
                "{what}: {}",
                out.stdout
            );
        }
        for (stream, text) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            if names_tool(text) {
                hits.push(format!("{what} {stream}: {}", text.trim()));
            }
        }
    }
    // Every verb went through each code it can exit with.
    for verb in ["set", "launch", "lease", "activity", "get"] {
        let codes: Vec<&str> = cases.iter().filter(|c| c.0 == verb).map(|c| c.3).collect();
        for code in [
            "",
            "invalid_value",
            "no_anchor",
            "other_session",
            "store_unreadable",
        ] {
            assert!(codes.contains(&code), "{verb} misses '{code}'");
        }
    }
    assert!(
        hits.is_empty(),
        "koto session mode output names `{TOOL}`:\n{}",
        hits.join("\n")
    );
}
