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

/// koto's clock now, shifted by `secs`, as RFC 3339.
fn rfc3339_from_now(secs: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let t = (now + secs) as u64;
    let (days, rem) = (t / 86_400, t % 86_400);
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

fn launch_args<'a>(id: &'a str, mode: &'a str, at: &'a str) -> Vec<&'a str> {
    vec![
        "launch", id, "--mode", mode, "--by", "person", "--at", at, "--label", "dispatch",
    ]
}

fn millis_between(a: &str, b: &str) -> i64 {
    // Both are `YYYY-MM-DDTHH:MM:SS.mmmZ` on the same or the next day.
    let secs = |s: &str| -> i64 {
        let h: i64 = s[11..13].parse().unwrap();
        let m: i64 = s[14..16].parse().unwrap();
        let sec: i64 = s[17..19].parse().unwrap();
        let ms: i64 = s[20..23].parse().unwrap();
        ((h * 60 + m) * 60 + sec) * 1000 + ms
    };
    (secs(b) - secs(a)).rem_euclid(86_400_000)
}

#[test]
fn session_mode_launch_interactive_reads_lease_then_lapses() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let out = env.mode(&launch_args(ID_A, "interactive", &now), &[]);
    assert_eq!(out.code, 0, "{}", out.json);

    let a = env.get(ID_A);
    assert_eq!(a["interactive"], true);
    assert_eq!(a["because"], "lease");
    let leases = a["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["holder"], "dispatch");
    assert_eq!(leases[0]["kind"], "launch");
    let expires = leases[0]["expires_at"].as_str().unwrap();
    let start = format!("{}.000Z", now.trim_end_matches('Z'));
    assert_eq!(
        millis_between(&start, expires),
        900_000,
        "{start} {expires}"
    );
    assert_eq!(a["record"]["origin"], "launch");

    // A launch twenty minutes ago has already lapsed.
    env.open(ID_B, "startup");
    let old = rfc3339_from_now(-1200);
    let out = env.mode(&launch_args(ID_B, "interactive", &old), &[]);
    assert_eq!(out.code, 0, "{}", out.json);
    let b = env.get(ID_B);
    assert_eq!(b["interactive"], false);
    assert_eq!(b["because"], "record");
    assert_eq!(b["leases"], serde_json::json!([]));
    assert_eq!(b["ended"]["holder"], "dispatch");
    assert_eq!(b["ended"]["kind"], "launch");
    assert_eq!(b["ended"]["how"], "expired");
    let start = format!("{}.000Z", old.trim_end_matches('Z'));
    let ended_at = b["ended"]["ended_at"].as_str().unwrap();
    assert_eq!(millis_between(&start, ended_at), 900_000);

    // A second launch changes nothing.
    let out = env.mode(&launch_args(ID_A, "auto", &now), &[]);
    assert_eq!(out.code, 0);
    assert_eq!(env.get(ID_A)["record"], a["record"]);
    assert_eq!(env.get(ID_A)["leases"], a["leases"]);

    // The agent's own auto ends the launch lease.
    let out = env.mode(&set_args(ID_A, "auto", "agent", "done"), &[]);
    assert_eq!(out.code, 0);
    assert_eq!(out.json["because"], "record");
    assert_eq!(out.json["ended"]["how"], "agent_auto");
}

#[test]
fn session_mode_caller_values_on_get() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let caller = |id: &'static str| -> Vec<String> {
        [
            "get",
            id,
            "--caller-mode",
            "interactive",
            "--caller-origin",
            "launch",
            "--caller-by",
            "person",
            "--caller-at",
            &now,
            "--caller-label",
            "dispatch",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    };
    let args = caller(ID_A);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = env.mode(&args, &[]);
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["because"], "lease");
    assert_eq!(out.json["anchored"], true);
    assert_eq!(env.get(ID_A)["record"]["origin"], "launch");

    // No anchor: answered from the caller's values alone, nothing written.
    let args = caller(ID_OTHER);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = env.mode(&args, &[]);
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["anchored"], false);
    assert_eq!(out.json["source"], "caller");
    assert_eq!(out.json["because"], "lease");
    assert_eq!(out.json["leases"][0]["kind"], "launch");
    assert!(!env
        .home
        .join(".koto/sessions")
        .join(format!("anchor-{ID_OTHER}"))
        .exists());
    let out = env.mode(&["get", ID_OTHER], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "no_anchor"));

    // The caller flags come together or not at all.
    let out = env.mode(&["get", ID_A, "--caller-mode", "auto"], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
    let out = env.mode(
        &[
            "get",
            ID_A,
            "--caller-mode",
            "auto",
            "--caller-origin",
            "hand",
            "--caller-by",
            "person",
            "--caller-at",
            "yesterday",
            "--caller-label",
            "x",
        ],
        &[],
    );
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
}

#[test]
fn session_mode_launch_and_caller_values_refused_inside_a_session() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let inside = [("CLAUDE_CODE_SESSION_ID", ID_A)];
    let out = env.mode(&launch_args(ID_A, "interactive", &now), &inside);
    assert_eq!((out.code, error_code(&out)), (2, "other_session"));
    for args in [
        vec!["get", ID_A, "--caller-mode", "auto"],
        vec![
            "get",
            ID_A,
            "--caller-mode",
            "interactive",
            "--caller-origin",
            "launch",
            "--caller-by",
            "person",
            "--caller-at",
            now.as_str(),
            "--caller-label",
            "dispatch",
        ],
    ] {
        let out = env.mode(&args, &inside);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "other_session"),
            "{args:?}"
        );
    }
    assert_eq!(env.get(ID_A)["because"], "no-record");
    // A plain read inside a session is still answered.
    let out = env.mode(&["get", ID_A], &inside);
    assert_eq!(out.code, 0);
}

#[test]
fn session_mode_program_lease_from_a_shell() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let out = env.mode(&["lease", ID_A, "--holder", "window:main"], &[]);
    assert_eq!(out.code, 0, "{}", out.json);
    let a = env.get(ID_A);
    assert_eq!(a["interactive"], true);
    assert_eq!(a["because"], "lease");
    let leases = a["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["holder"], "window:main");
    assert_eq!(leases[0]["kind"], "program");
    let expiry = millis_between(
        a["read_at"].as_str().unwrap(),
        leases[0]["expires_at"].as_str().unwrap(),
    );
    assert!((115_000..=120_000).contains(&expiry), "{expiry}");

    // A renewal keeps one lease.
    let out = env.mode(
        &["lease", ID_A, "--holder", "window:main", "--for", "900"],
        &[],
    );
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["leases"].as_array().unwrap().len(), 1);
    for ok in ["15", "900"] {
        let out = env.mode(&["lease", ID_A, "--holder", "w", "--for", ok], &[]);
        assert_eq!(out.code, 0, "--for {ok}");
    }
    for bad in ["14", "901", "1.5", "x"] {
        let out = env.mode(&["lease", ID_A, "--holder", "w", "--for", bad], &[]);
        assert_eq!((out.code, error_code(&out)), (2, "invalid_value"), "{bad}");
    }

    // Release: gone at once, nothing ended; again, still exit 0.
    for _ in 0..2 {
        let out = env.mode(
            &["lease", ID_A, "--holder", "window:main", "--release"],
            &[],
        );
        assert_eq!(out.code, 0, "{}", out.json);
        assert_eq!(out.json["leases"].as_array().unwrap().len(), 1);
        assert_eq!(out.json["ended"], Value::Null);
    }
    let out = env.mode(
        &["lease", ID_A, "--holder", "w", "--release", "--for", "30"],
        &[],
    );
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
    let out = env.mode(&["lease", ID_OTHER, "--holder", "w"], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "no_anchor"));
}

#[test]
fn session_mode_program_lease_leaves_the_launch_lease_alone() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    assert_eq!(
        env.mode(&launch_args(ID_A, "interactive", &now), &[]).code,
        0
    );
    let out = env.mode(&["lease", ID_A, "--holder", "dispatch"], &[]);
    assert_eq!(out.json["leases"].as_array().unwrap().len(), 2);
    let out = env.mode(&["lease", ID_A, "--holder", "dispatch", "--release"], &[]);
    let leases = out.json["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["kind"], "launch");
    assert_eq!(out.json["because"], "lease");
}

#[test]
fn session_mode_activity_from_a_shell() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let out = env.mode(&set_args(ID_A, "auto", "agent", "done"), &[]);
    assert_eq!(out.json["because"], "record");
    let now = rfc3339_from_now(0);
    let out = env.mode(&["activity", ID_A, "--at", &now, "--label", "tty"], &[]);
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["because"], "activity");
    assert_eq!(out.json["activity"]["label"], "tty");

    // Older, or more than 60 seconds ahead: ignored, exit 0.
    for t in [rfc3339_from_now(-30), rfc3339_from_now(120)] {
        let out = env.mode(&["activity", ID_A, "--at", &t, "--label", "other"], &[]);
        assert_eq!(out.code, 0);
        assert_eq!(out.json["activity"]["label"], "tty", "{t}");
    }
    // Outside the window the record decides; a wider window takes it in.
    let old = rfc3339_from_now(-1000);
    let env2 = Env::new();
    env2.open(ID_B, "startup");
    env2.mode(&set_args(ID_B, "auto", "agent", "done"), &[]);
    let out = env2.mode(&["activity", ID_B, "--at", &old, "--label", "tty"], &[]);
    assert_eq!(out.json["because"], "record");
    let out = env2.mode(&["get", ID_B, "--window", "2000"], &[]);
    assert_eq!(out.json["because"], "activity");

    let out = env.mode(&["activity", ID_A, "--at", "now", "--label", "tty"], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
}

#[test]
fn session_mode_caller_activity_on_get() {
    let env = Env::new();
    env.open(ID_A, "startup");
    env.mode(&set_args(ID_A, "auto", "agent", "done"), &[]);
    let now = rfc3339_from_now(0);
    let out = env.mode(
        &[
            "get",
            ID_A,
            "--caller-active-at",
            &now,
            "--caller-active-label",
            "watcher",
        ],
        &[],
    );
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["because"], "activity");
    assert_eq!(env.get(ID_A)["activity"]["label"], "watcher");

    // Beside the five record flags.
    let out = env.mode(
        &[
            "get",
            ID_B,
            "--caller-mode",
            "auto",
            "--caller-origin",
            "hand",
            "--caller-by",
            "agent",
            "--caller-at",
            &now,
            "--caller-label",
            "w",
            "--caller-active-at",
            &now,
            "--caller-active-label",
            "watcher",
        ],
        &[],
    );
    // ID_B has no anchor: answered from the caller's values alone.
    assert_eq!(out.code, 0, "{}", out.json);
    assert_eq!(out.json["anchored"], false);
    assert_eq!(out.json["because"], "activity");
    assert_eq!(out.json["record"]["set_by"], "agent");

    // The two come together or not at all.
    for args in [
        vec!["get", ID_A, "--caller-active-at", now.as_str()],
        vec!["get", ID_A, "--caller-active-label", "watcher"],
    ] {
        let out = env.mode(&args, &[]);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "invalid_value"),
            "{args:?}"
        );
    }
}

#[test]
fn session_mode_presence_writes_refused_inside_a_session() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let inside = [("CLAUDE_CODE_SESSION_ID", ID_A)];
    for args in [
        vec!["lease", ID_A, "--holder", "w"],
        vec!["lease", ID_A, "--holder", "w", "--release"],
        vec!["activity", ID_A, "--at", now.as_str(), "--label", "tty"],
        vec!["get", ID_A, "--caller-active-at", now.as_str()],
        vec!["get", ID_A, "--caller-active-label", "tty"],
        vec![
            "get",
            ID_A,
            "--caller-active-at",
            now.as_str(),
            "--caller-active-label",
            "tty",
        ],
    ] {
        let out = env.mode(&args, &inside);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "other_session"),
            "{args:?}"
        );
    }
    let a = env.get(ID_A);
    assert_eq!(a["because"], "no-record");
    assert_eq!(a["leases"], serde_json::json!([]));
    assert_eq!(a["activity"], Value::Null);
}

#[test]
fn session_mode_presence_refusal_inside_comes_before_the_values() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let inside = [("CLAUDE_CODE_SESSION_ID", ID_A)];
    for args in [
        vec!["lease", ID_A, "--holder", "w", "--for", "1.5"],
        vec!["lease", ID_A, "--holder", "w", "--release", "--for", "30"],
        vec!["activity", ID_A, "--at", "now", "--label", "tty"],
        vec!["get", ID_A, "--caller-active-at", "now"],
    ] {
        let out = env.mode(&args, &inside);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "other_session"),
            "{args:?}"
        );
    }
}

#[test]
fn session_mode_seventeenth_holder_from_a_shell() {
    let env = Env::new();
    env.open(ID_A, "startup");
    for i in 0..16 {
        let holder = format!("w{i}");
        let out = env.mode(&["lease", ID_A, "--holder", &holder], &[]);
        assert_eq!(out.code, 0, "{holder}: {}", out.json);
    }
    let out = env.mode(&["lease", ID_A, "--holder", "w16"], &[]);
    assert_eq!((out.code, error_code(&out)), (2, "invalid_value"));
    assert_eq!(env.get(ID_A)["leases"].as_array().unwrap().len(), 16);
}

/// Text a transcript carries that koto must never print or write.
const SENTINEL: &str = "SENTINEL-4d1c-never-printed";

/// A person's fresh typed input in session `id`.
fn typed_input(id: &str, at: &str) -> Value {
    serde_json::json!({
        "type": "user", "isSidechain": false, "sessionId": id, "timestamp": at,
        "turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed",
        "message": {"role": "user", "content": format!("make it interactive {SENTINEL}")},
    })
}

/// A task notification entering session `id`.
fn notification_input(id: &str, at: &str) -> Value {
    serde_json::json!({
        "type": "user", "isSidechain": false, "sessionId": id, "timestamp": at,
        "turnOrigin": "task_notification", "origin": {"kind": "task-notification"},
        "promptSource": "system", "rowSource": "recorded",
        "message": {"role": "user", "content": SENTINEL},
    })
}

impl Env {
    /// An account home of this test's own whose transcript for `id` holds
    /// `entries`, one per line.
    fn transcript(&self, id: &str, entries: &[Value]) -> PathBuf {
        let account = self.home.parent().unwrap().join("account");
        let dir = account.join(".claude/projects/-home-project");
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = entries.iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(dir.join(format!("{id}.jsonl")), body).unwrap();
        account
    }

    fn mode_file(&self, id: &str) -> Option<Vec<u8>> {
        std::fs::read(
            self.home
                .join(".koto/sessions")
                .join(format!("anchor-{id}"))
                .join("ctx/koto/anchor/mode"),
        )
        .ok()
    }
}

#[test]
fn session_mode_person_set_inside_with_the_persons_turn() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let said = serde_json::json!({
        "type": "assistant", "isSidechain": false, "sessionId": ID_A, "timestamp": now,
        "message": {"role": "assistant", "content": [{"type": "text", "text": SENTINEL}]},
    });
    let account = env.transcript(ID_A, &[said, typed_input(ID_A, &now)]);
    let account = account.to_str().unwrap();
    let anchor_a = format!("anchor-{ID_A}");
    for inside in [
        vec![("CLAUDE_CODE_SESSION_ID", ID_A)],
        vec![("KOTO_ANCHOR", anchor_a.as_str())],
    ] {
        let mut vars = inside.clone();
        vars.push(("KOTO_TEST_ACCOUNT_HOME", account));
        let out = env.mode(&set_args(ID_A, "interactive", "person", "tty"), &vars);
        assert_eq!(out.code, 0, "{inside:?}: {}", out.json);
        assert_eq!(out.json["because"], "hand");
        assert_eq!(out.json["record"]["set_by"], "person");
        assert!(!out.json.to_string().contains(SENTINEL));
    }
    assert_eq!(env.get(ID_A)["because"], "hand");
    let file = env.mode_file(ID_A).unwrap();
    assert!(!String::from_utf8_lossy(&file).contains(SENTINEL));
}

#[test]
fn session_mode_person_set_inside_refused_without_the_persons_turn() {
    let env = Env::new();
    env.open(ID_A, "startup");
    env.open(ID_OTHER, "startup");
    env.mode(&set_args(ID_A, "auto", "person", "shell"), &[]);
    let before = env.mode_file(ID_A).unwrap();
    let now = rfc3339_from_now(0);
    let old = rfc3339_from_now(-601);
    let cases: Vec<(&str, Vec<Value>)> = vec![
        (
            "task notification",
            vec![typed_input(ID_A, &now), notification_input(ID_A, &now)],
        ),
        ("stale", vec![typed_input(ID_A, &old)]),
        ("other session", vec![typed_input(ID_OTHER, &now)]),
    ];
    for (what, entries) in cases {
        let account = env.transcript(ID_A, &entries);
        let vars = [
            ("CLAUDE_CODE_SESSION_ID", ID_A),
            ("KOTO_TEST_ACCOUNT_HOME", account.to_str().unwrap()),
        ];
        let out = env.mode(&set_args(ID_A, "interactive", "person", "tty"), &vars);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "person_turn_required"),
            "{what}"
        );
        assert!(!out.json.to_string().contains(SENTINEL), "{what}");
        assert_eq!(env.mode_file(ID_A).unwrap(), before, "{what}");
        // A person's set aimed off the session's own chain is other_session.
        let out = env.mode(&set_args(ID_OTHER, "interactive", "person", "tty"), &vars);
        assert_eq!((out.code, error_code(&out)), (2, "other_session"), "{what}");
    }
    // An agent's auto on its own chain is still accepted.
    let account = env.transcript(ID_A, &[notification_input(ID_A, &now)]);
    let vars = [
        ("CLAUDE_CODE_SESSION_ID", ID_A),
        ("KOTO_TEST_ACCOUNT_HOME", account.to_str().unwrap()),
    ];
    let out = env.mode(&set_args(ID_A, "auto", "agent", "x"), &vars);
    assert_eq!(out.code, 0, "{}", out.json);
}

#[test]
fn session_mode_presence_writes_refused_inside_whatever_the_transcript_says() {
    let env = Env::new();
    env.open(ID_A, "startup");
    let now = rfc3339_from_now(0);
    let account = env.transcript(ID_A, &[typed_input(ID_A, &now)]);
    let vars = [
        ("CLAUDE_CODE_SESSION_ID", ID_A),
        ("KOTO_TEST_ACCOUNT_HOME", account.to_str().unwrap()),
    ];
    let launch = launch_args(ID_A, "interactive", &now);
    for args in [
        vec!["lease", ID_A, "--holder", "window:main"],
        vec!["lease", ID_A, "--holder", "window:main", "--release"],
        vec!["activity", ID_A, "--at", now.as_str(), "--label", "tty"],
        launch,
        vec![
            "get",
            ID_A,
            "--caller-active-at",
            now.as_str(),
            "--caller-active-label",
            "tty",
        ],
    ] {
        let out = env.mode(&args, &vars);
        assert_eq!(
            (out.code, error_code(&out)),
            (2, "other_session"),
            "{args:?}"
        );
    }
    assert!(env.mode_file(ID_A).is_none());
}
