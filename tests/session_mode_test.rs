//! `koto session mode set|get` through the real binary, on the local
//! backend in a scratch HOME: the answer object, the error objects and
//! their exit codes, the chain a cleared context links, and the refusals
//! inside an agent session (DESIGN-session-mode.md).

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use serde_json::Value;
use tempfile::TempDir;

/// An id-shaped runner id, as Claude Code hands one.
const ID_A: &str = "0a6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const ID_B: &str = "1b6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const ID_OTHER: &str = "2c6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";

/// A process token whose start is the epoch, so a clear finds any anchor
/// carrying it.
const PROCESS: &str = "host:4242:0";

struct Env {
    _tmp: TempDir,
    home: PathBuf,
}

struct Out {
    code: i32,
    json: Value,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Env { _tmp: tmp, home }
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
        let stdout = String::from_utf8_lossy(&out.stdout);
        Out {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
        }
    }

    fn open(&self, id: &str, source: &str) {
        let out = self.run(
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                id,
                "--source",
                source,
                "--process",
                PROCESS,
            ],
            &[],
        );
        assert_eq!(out.code, 0, "anchor open {id}");
    }

    fn mode(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut full = vec!["session", "mode"];
        full.extend_from_slice(args);
        self.run(&full, env)
    }

    fn get(&self, id: &str) -> Value {
        let out = self.mode(&["get", id], &[]);
        assert_eq!(out.code, 0, "get {id}: {}", out.json);
        out.json
    }
}

fn set_args<'a>(id: &'a str, mode: &'a str, by: &'a str, label: &'a str) -> Vec<&'a str> {
    vec!["set", id, "--mode", mode, "--by", by, "--label", label]
}

fn error_code(out: &Out) -> &str {
    out.json["error"]["code"].as_str().unwrap_or("")
}

#[test]
fn session_mode_set_then_get_from_a_shell() {
    let env = Env::new();
    env.open(ID_A, "startup");

    let a = env.get(ID_A);
    assert_eq!(a["v"], 1);
    assert_eq!(a["runner_id"], ID_A);
    assert_eq!(a["anchored"], true);
    assert_eq!(a["source"], "koto");
    assert_eq!(a["interactive"], true);
    assert_eq!(a["because"], "no-record");
    assert_eq!(a["record"], Value::Null);
    assert_eq!(a["leases"], serde_json::json!([]));
    for key in ["ended", "agent_switch", "activity"] {
        assert_eq!(a[key], Value::Null, "{key}");
    }

    let out = env.mode(&set_args(ID_A, "auto", "person", "shell"), &[]);
    assert_eq!(out.code, 0);
    assert_eq!(out.json["because"], "hand");

    let a = env.get(ID_A);
    assert_eq!(a["interactive"], false);
    assert_eq!(a["because"], "hand");
    let record = &a["record"];
    assert_eq!(record["mode"], "auto");
    assert_eq!(record["origin"], "hand");
    assert_eq!(record["set_by"], "person");
    assert_eq!(record["label"], "shell");
    let set_at = record["set_at"].as_str().unwrap();
    assert_eq!(set_at.len(), "2026-12-17T20:00:00.000Z".len(), "{set_at}");
    assert!(set_at.ends_with('Z') && set_at.as_bytes()[19] == b'.');
}

#[test]
fn session_mode_follows_a_cleared_context() {
    let env = Env::new();
    env.open(ID_A, "startup");
    env.open(ID_B, "clear");
    env.mode(&set_args(ID_A, "auto", "person", "shell"), &[]);
    let b = env.get(ID_B);
    assert_eq!(b["because"], "hand");
    assert_eq!(b["record"]["label"], "shell");

    env.mode(&set_args(ID_B, "interactive", "person", "desk"), &[]);
    assert_eq!(env.get(ID_B)["record"]["label"], "desk");
    assert_eq!(env.get(ID_A)["record"]["label"], "shell");
}

#[test]
fn session_mode_errors_are_objects_with_their_codes() {
    let env = Env::new();
    env.open(ID_A, "startup");
    env.mode(&set_args(ID_A, "auto", "person", "shell"), &[]);
    let before = env.get(ID_A)["record"].clone();

    for args in [
        set_args(ID_A, "manual", "person", "x"),
        set_args(ID_A, "auto", "robot", "x"),
        set_args(ID_A, "interactive", "agent", "x"),
        set_args(ID_A, "auto", "person", "has space"),
        set_args(ID_A, "auto", "person", ""),
    ] {
        let out = env.mode(&args, &[]);
        assert_eq!(out.code, 2, "{args:?}");
        assert_eq!(error_code(&out), "invalid_value", "{args:?}");
        assert!(out.json["error"]["message"].is_string());
    }
    let out = env.mode(&["get", ID_A, "--window", "0"], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
    let out = env.mode(&set_args(ID_OTHER, "auto", "person", "x"), &[]);
    assert_eq!((out.code, error_code(&out)), (2, "no_anchor"));
    assert_eq!(env.get(ID_A)["record"], before);
}

#[test]
fn session_mode_refusals_inside_an_agent_session() {
    let env = Env::new();
    env.open(ID_A, "startup");
    env.open(ID_OTHER, "startup");
    let inside = [("CLAUDE_CODE_SESSION_ID", ID_A)];

    let out = env.mode(&set_args(ID_OTHER, "auto", "agent", "x"), &inside);
    assert_eq!((out.code, error_code(&out)), (2, "other_session"));
    let out = env.mode(&set_args(ID_A, "auto", "person", "x"), &inside);
    assert_eq!((out.code, error_code(&out)), (2, "person_turn_required"));
    let out = env.mode(&set_args(ID_A, "auto", "agent", "x"), &inside);
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["because"], "record");

    let anchor_other = format!("anchor-{ID_OTHER}");
    let conflict = [
        ("CLAUDE_CODE_SESSION_ID", ID_A),
        ("KOTO_ANCHOR", anchor_other.as_str()),
    ];
    let out = env.mode(&set_args(ID_A, "auto", "agent", "x"), &conflict);
    assert_eq!((out.code, error_code(&out)), (2, "other_session"));

    // Reading is never refused.
    assert_eq!(env.get(ID_OTHER)["because"], "no-record");
}

#[test]
fn session_mode_unreadable_file_exits_3() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let path = env
        .home
        .join(".koto/sessions")
        .join(format!("anchor-{ID_A}"))
        .join("ctx/koto/anchor/mode");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{\"v\":1,\"record\":").unwrap();
    let out = env.mode(&["get", ID_A], &[]);
    assert_eq!((out.code, error_code(&out)), (3, "store_unreadable"));
    assert!(out.json.get("because").is_none());
}
