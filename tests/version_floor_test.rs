//! The bucket's version floor (koto#669), driven through the binary against
//! the in-process endpoint in `tests/support/fake_s3.rs`.
//!
//! A floor key `koto-floor.v1.<X.Y.Z>` at the bucket's root refuses every
//! write from a build below X.Y.Z with `version_floor_unmet`, exit 3,
//! before the command writes anything here or in the bucket. The floor
//! answer is read once per process and kept in the host memo
//! `cloud-floor.json` for five minutes, so a warm host's tick sends no
//! request for it. `koto session floor show|raise|lower` read and set it.
//!
//! The floors used here are `0.1.0`, which every build meets, and
//! `999.0.0`, which none does. Every command starts from a disposable
//! `HOME` and workspace with every `KOTO_SESSION_*` and `AWS_*` variable
//! removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-floor-test";
const LOW: &str = "koto-floor.v1.0.1.0";
const HIGH: &str = "koto-floor.v1.999.0.0";

const CLEARED: &[&str] = &[
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_CLOUD_ENDPOINT",
    "KOTO_SESSION_CLOUD_BUCKET",
    "KOTO_SESSION_CLOUD_REGION",
    "KOTO_SESSION_CLOUD_PATH_STYLE",
    "KOTO_SESSION_CLOUD_ACCESS_KEY",
    "KOTO_SESSION_CLOUD_SECRET_KEY",
    "KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS",
    "KOTO_SESSION_CLOUD_MARKER_RETAIN_DAYS",
    "KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "KOTO_SESSIONS_BASE",
    "KOTO_HOME",
    "KOTO_ANCHOR",
    "KOTO_DECIDER",
    "KOTO_DECIDER_API_KEY",
    "KOTO_DECIDER_ENDPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
];

const TEMPLATE: &str = r#"---
name: floor-demo
version: "1.0"
initial_state: wait
states:
  wait:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: done
        when:
          choice: go
      - target: wait
        when:
          choice: stay
  done:
    terminal: true
---

## wait

Wait.

## done

Done.
"#;

struct Host {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
}

impl Host {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let canon = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        let home = canon(root.path().join("home"));
        let cache = canon(root.path().join("cache"));
        let ws = canon(root.path().join("ws"));
        std::fs::write(ws.join("demo.md"), TEMPLATE).unwrap();
        Host {
            _root: root,
            home,
            cache,
            ws,
        }
    }

    fn koto(&self, args: &[&str], env: &[(&str, String)]) -> std::process::Output {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .write_stdin("");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args).output().unwrap()
    }

    fn sessions(&self) -> PathBuf {
        self.home.join(".koto").join("sessions")
    }

    fn memo(&self) -> PathBuf {
        self.home.join(".koto").join("cloud-floor.json")
    }
}

fn describe(o: &std::process::Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

fn cloud_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        ("KOTO_SESSION_CLOUD_ACCESS_KEY", "floor-access".to_string()),
        ("KOTO_SESSION_CLOUD_SECRET_KEY", "floor-secret".to_string()),
        ("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0".to_string()),
    ]
}

/// [`cloud_env`] with the floor's window at zero, so each process lists
/// the floor again instead of reading the memo.
fn cold_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    let mut env = cloud_env(s3);
    env.push(("KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS", "0".to_string()));
    env
}

fn init(host: &Host, s3: &FakeS3) {
    let out = host.koto(&["init", "s", "--template", "demo.md"], &cloud_env(s3));
    assert!(out.status.success(), "init: {}", describe(&out));
}

fn tick(host: &Host, env: &[(&str, String)]) -> std::process::Output {
    host.koto(&["next", "s", "--with-data", r#"{"choice":"stay"}"#], env)
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn writes(s3: &FakeS3) -> Vec<String> {
    s3.requests()
        .iter()
        .filter(|r| r.method == "PUT" || r.method == "DELETE")
        .map(|r| format!("{} {}", r.method, r.key))
        .collect()
}

/// The one JSON object on stdout.
fn only_object(out: &std::process::Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one JSON object: {}", describe(out));
    serde_json::from_str(lines[0]).unwrap()
}

fn assert_unmet(what: &str, out: &std::process::Output, applied: bool) {
    assert_eq!(out.status.code(), Some(3), "{what}: {}", describe(out));
    let v = only_object(out);
    assert_eq!(v["code"], "version_floor_unmet", "{what}: {v}");
    assert_eq!(v["applied"], applied, "{what}: {v}");
    assert_eq!(v["floor"], "999.0.0", "{what}: {v}");
    assert_eq!(v["bucket"], BUCKET, "{what}: {v}");
    assert!(v["running"].is_string(), "{what}: {v}");
    assert!(
        v["upgrade"].as_str().unwrap().contains("install.sh"),
        "{what}: {v}"
    );
    let error = v["error"].as_str().unwrap();
    assert!(
        error.starts_with("version_floor_unmet: this koto is "),
        "{what}: {error}"
    );
    assert!(error.contains("koto session floor show"), "{what}: {error}");
}

/// A tick from a build below a floor raised since the host last looked is
/// refused before it writes a byte here or sends a write to the bucket.
#[test]
fn a_tick_below_the_floor_is_refused_before_any_write() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.put(HIGH, b"{}");
    let before = snapshot(&host.sessions());
    s3.clear_requests();
    let out = tick(&host, &cold_env(&s3));
    assert_unmet("tick", &out, false);
    assert_eq!(writes(&s3), Vec::<String>::new(), "no write sent");
    assert_eq!(
        s3.requests().len(),
        1,
        "only the floor listing: {:?}",
        s3.requests()
    );
    assert_eq!(snapshot(&host.sessions()), before, "nothing written here");
}

/// A new session from a build below the floor isn't created anywhere.
#[test]
fn init_below_the_floor_creates_nothing() {
    let s3 = FakeS3::start(BUCKET);
    s3.put(HIGH, b"{}");
    let host = Host::new();
    let out = host.koto(&["init", "s", "--template", "demo.md"], &cloud_env(&s3));
    assert_unmet("init", &out, false);
    assert!(!host.sessions().join("s").exists(), "no session dir");
    assert_eq!(writes(&s3), Vec::<String>::new());
    assert_eq!(s3.keys(), vec![HIGH.to_string()]);
}

/// A floor the build meets changes nothing it writes, and a warm host's
/// tick sends no request for the floor at all.
#[test]
fn a_build_that_meets_the_floor_writes_as_before_and_a_warm_host_lists_nothing() {
    let s3 = FakeS3::start(BUCKET);
    s3.put(LOW, b"{}");
    let host = Host::new();
    init(&host, &s3);
    assert!(host.memo().exists(), "init recorded the floor");
    s3.clear_requests();
    let out = tick(&host, &cloud_env(&s3));
    assert!(out.status.success(), "{}", describe(&out));
    let floor_listings = s3
        .requests()
        .iter()
        .filter(|r| r.list_prefix.as_deref() == Some("koto-floor."))
        .count();
    assert_eq!(floor_listings, 0, "the memo answered");
    assert!(
        writes(&s3)
            .iter()
            .any(|w| w.ends_with("koto-s.state.jsonl")),
        "the tick pushed: {:?}",
        writes(&s3)
    );
}

/// Reads keep working below the floor.
#[test]
fn a_read_below_the_floor_still_works() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.put(HIGH, b"{}");
    let out = host.koto(&["session", "list"], &cold_env(&s3));
    assert!(out.status.success(), "{}", describe(&out));
    let show = host.koto(&["session", "floor", "show", "--json"], &cold_env(&s3));
    assert!(show.status.success(), "{}", describe(&show));
    let v = only_object(&show);
    assert_eq!(v["floor"], "999.0.0");
    assert_eq!(v["meets"], false);
    assert_eq!(v["key"], HIGH);
}

/// A floor listing that gets no answer refuses nothing: the command runs
/// on this host, every bucket write is held back, and it ends `push_owed`.
#[test]
fn an_unanswered_floor_listing_holds_back_every_write() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.fail("LIST", "koto-floor.", 503);
    s3.clear_requests();
    let out = tick(&host, &cold_env(&s3));
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let v = only_object(&out);
    assert_eq!(v["code"], "push_owed", "{v}");
    assert_eq!(writes(&s3), Vec::<String>::new(), "no write sent");
}

/// Credentials the bucket refuses the floor listing get a named refusal,
/// never a silently withheld push.
#[test]
fn a_denied_floor_listing_is_a_named_refusal() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.fail("LIST", "koto-floor.", 403);
    s3.clear_requests();
    let out = tick(&host, &cold_env(&s3));
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let v = only_object(&out);
    assert_eq!(v["code"], "version_floor_denied", "{v}");
    assert!(v["error"].as_str().unwrap().contains("ListBucket"), "{v}");
    assert_eq!(writes(&s3), Vec::<String>::new());
}

/// A floor key this build can't read fails closed.
#[test]
fn an_unreadable_floor_key_refuses_writes() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.put("koto-floor.v2.1", b"{}");
    let out = tick(&host, &cold_env(&s3));
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let v = only_object(&out);
    assert_eq!(v["code"], "version_floor_unreadable", "{v}");
    assert_eq!(v["key"], "koto-floor.v2.1", "{v}");
}

/// Under `--offline` the memo alone decides: a memo that says the build is
/// below the floor refuses, with no request.
#[test]
fn offline_below_a_remembered_floor_is_refused_with_no_request() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    s3.put(HIGH, b"{}");
    // A read records the floor in the memo.
    let show = host.koto(&["session", "floor", "show"], &cold_env(&s3));
    assert!(show.status.success(), "{}", describe(&show));
    s3.clear_requests();
    let out = host.koto(
        &[
            "--offline",
            "next",
            "s",
            "--with-data",
            r#"{"choice":"stay"}"#,
        ],
        &cloud_env(&s3),
    );
    assert_unmet("offline tick", &out, false);
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}

/// The gate is the backstop: a floor raised after the pre-check passed
/// still refuses the push, and the refusal says this host kept its write.
#[test]
fn a_floor_raised_mid_command_refuses_the_push() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    // The floor appears right after the pre-check's listing is answered.
    s3.put_after("LIST", "koto-floor.", HIGH, b"{}");
    s3.clear_requests();
    let out = tick(&host, &cold_env(&s3));
    assert_unmet("mid-command", &out, true);
    assert_eq!(writes(&s3), Vec::<String>::new(), "no write sent");
}

/// The same refusal for a tick that wrote nothing: what it pushes on its way
/// out is another writer's open batch, so the refusal says this command kept
/// no write.
#[test]
fn a_floor_refusal_without_an_own_write_says_not_applied() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    init(&host, &s3);
    std::fs::write(host.ws.join("note.txt"), "note").unwrap();
    // Another writer of the session: its write waits in an open window, and
    // it still runs.
    let mut window = cloud_env(&s3);
    window.push(("KOTO_WRITE_WINDOW", "s".to_string()));
    let add = ["context", "add", "s", "other.md", "--from-file", "note.txt"];
    let out = host.koto(&add, &window);
    assert!(out.status.success(), "window: {}", describe(&out));
    let dir = host.sessions().join("s");
    let (other, _alone) = koto::session::owed::hold_writer(&dir).expect("the writers lock");
    other.share();

    s3.put_after("LIST", "koto-floor.", HIGH, b"{}");
    s3.clear_requests();
    let out = host.koto(
        &["next", "s", "--with-data", r#"{"choice":"neither"}"#],
        &cold_env(&s3),
    );
    assert_unmet("nothing written", &out, false);
    assert_eq!(writes(&s3), Vec::<String>::new(), "no write sent");
    // The flush that line names would be refused too.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("still owes its bucket"), "{stderr}");
}

#[test]
fn raise_refuses_a_floor_above_this_build() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let out = host.koto(
        &["session", "floor", "raise", "999.0.0", "--yes"],
        &cloud_env(&s3),
    );
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let v = only_object(&out);
    assert_eq!(v["code"], "floor_above_build", "{v}");
    assert!(s3.keys().is_empty());
    s3.clear_requests();
    let bad = host.koto(
        &["session", "floor", "raise", "1.02.0", "--yes"],
        &cloud_env(&s3),
    );
    assert_eq!(bad.status.code(), Some(2), "{}", describe(&bad));
    assert!(
        s3.requests().is_empty(),
        "a malformed version sends nothing"
    );
}

#[test]
fn raise_writes_one_create_only_key_and_is_idempotent() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let out = host.koto(
        &["session", "floor", "raise", "0.1.0", "--yes"],
        &cloud_env(&s3),
    );
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(s3.keys(), vec![LOW.to_string()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("the floor is now 0.1.0"), "{stdout}");
    assert!(stdout.contains("in effect at"), "{stdout}");

    s3.clear_requests();
    let again = host.koto(
        &["session", "floor", "raise", "0.1.0", "--yes"],
        &cloud_env(&s3),
    );
    assert!(again.status.success(), "{}", describe(&again));
    assert_eq!(writes(&s3), Vec::<String>::new(), "nothing written twice");

    // Without --yes, end of input declines.
    let declined = host.koto(&["session", "floor", "raise", "0.2.0"], &cloud_env(&s3));
    assert_eq!(declined.status.code(), Some(2), "{}", describe(&declined));
    assert_eq!(s3.keys(), vec![LOW.to_string()]);
}

/// `lower` works from a host the floor locks out, writes the new floor
/// before it deletes the higher one, and leaves other formats alone.
#[test]
fn lower_works_from_a_locked_out_host_put_before_delete() {
    let s3 = FakeS3::start(BUCKET);
    s3.put(HIGH, b"{}");
    s3.put("koto-floor.v1.bogus", b"{}");
    let host = Host::new();
    let out = host.koto(
        &["session", "floor", "lower", "0.1.0", "--yes"],
        &cold_env(&s3),
    );
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(s3.keys(), vec![LOW.to_string()]);
    let w = writes(&s3);
    assert_eq!(w[0], format!("PUT {LOW}"), "{w:?}");
    assert_eq!(w.len(), 3, "{w:?}");

    s3.put("koto-floor.v2.9", b"{}");
    let refused = host.koto(
        &["session", "floor", "lower", "0.1.0", "--yes"],
        &cold_env(&s3),
    );
    assert_eq!(refused.status.code(), Some(2), "{}", describe(&refused));
    assert!(s3.object("koto-floor.v2.9").is_some());
}

#[test]
fn the_floor_verbs_refuse_the_local_backend() {
    let host = Host::new();
    for verb in [
        vec!["session", "floor", "show"],
        vec!["session", "floor", "raise", "0.1.0", "--yes"],
        vec!["session", "floor", "lower", "0.1.0", "--yes"],
    ] {
        let out = host.koto(&verb, &[]);
        assert_eq!(out.status.code(), Some(2), "{verb:?}: {}", describe(&out));
    }
}
