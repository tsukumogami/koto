//! `koto session anchor close` when the configured store can't be opened
//! (koto#985).
//!
//! A reap that runs the close often has the cloud backend's bucket and
//! endpoint but not its key pair, so the cloud backend can't be built. A
//! close then used to exit 1 with the credential library's message, even
//! for a harness session that never got an anchor, and the reap failed on
//! every retry. Now a close whose harness session has no anchor on this
//! host prints `closed=0` and exits 0 without the store, since there's
//! nothing to close; one whose anchor is on this host still fails, with
//! exit 3 and the usual `{"error", "command"}` object, because closing it
//! needs the store.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed, so the ambient environment
//! never reaches koto.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use std::path::PathBuf;

const BUCKET: &str = "koto-anchor-close-no-store";

/// Every variable a test might set; each command removes them all first.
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
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "KOTO_SESSIONS_BASE",
    "KOTO_HOME",
    "KOTO_ANCHOR",
    "KOTO_DISPATCHER_ANCHOR",
    "KOTO_DISPATCHER_PREFIX",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
];

/// One disposable host: `HOME`, cache and a workspace.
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
        Host {
            home: canon(root.path().join("home")),
            cache: canon(root.path().join("cache")),
            ws: canon(root.path().join("ws")),
            _root: root,
        }
    }

    fn koto(&self, args: &[&str], env: &[(&str, String)]) -> std::process::Output {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args).output().unwrap()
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

/// The cloud settings a reap passes: backend, bucket, endpoint, region and
/// addressing, and no key pair.
fn store_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        ("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0".to_string()),
    ]
}

/// [`store_env`] with the key pair, as an agent session's own shells have it.
fn full_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    let mut env = store_env(s3);
    env.push((
        "KOTO_SESSION_CLOUD_ACCESS_KEY",
        "test-access-key".to_string(),
    ));
    env.push((
        "KOTO_SESSION_CLOUD_SECRET_KEY",
        "test-secret-key".to_string(),
    ));
    env
}

fn close(host: &Host, env: &[(&str, String)], key: &str, harness: &str) -> std::process::Output {
    host.koto(
        &[
            "session",
            "anchor",
            "close",
            &format!("--key={key}"),
            &format!("--harness-session={harness}"),
        ],
        env,
    )
}

/// A close for a harness session that never got an anchor succeeds with
/// `closed=0` when the store can't be opened.
#[test]
fn close_without_credentials_and_no_anchor_closes_nothing_and_succeeds() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let out = close(&host, &store_env(&s3), "reap-key-1", "never-anchored");
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "closed=0",
        "{}",
        describe(&out)
    );
    assert!(
        s3.requests().is_empty(),
        "a close with nothing to close makes no request: {:?}",
        s3.requests()
    );
}

/// The same close with the key pair also closes nothing and succeeds: the
/// answer doesn't depend on whether the store could be opened.
#[test]
fn close_with_credentials_and_no_anchor_closes_nothing_and_succeeds() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let out = close(&host, &full_env(&s3), "reap-key-1", "never-anchored");
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "closed=0");
}

/// An anchor on this host still needs the store: without the key pair the
/// close fails with exit 3 and a JSON error naming the command, prints no
/// `closed=` line and leaves the anchor open, so a close with the key pair
/// afterwards records it.
#[test]
fn close_without_credentials_of_an_existing_anchor_fails_with_exit_3() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let full = full_env(&s3);
    let open = host.koto(
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=h-985",
            "--source=startup",
            "--observed-key=reap-key-1",
        ],
        &full,
    );
    assert_eq!(open.status.code(), Some(0), "{}", describe(&open));

    let out = close(&host, &store_env(&s3), "reap-key-1", "h-985");
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("closed="),
        "{}",
        describe(&out)
    );
    let err: serde_json::Value = serde_json::from_slice(out.stdout.trim_ascii())
        .unwrap_or_else(|e| panic!("stdout isn't one JSON object ({e}): {}", describe(&out)));
    assert_eq!(err["command"], "session anchor close", "{err}");
    let msg = err["error"].as_str().unwrap_or_default();
    assert!(msg.contains("anchor-h-985"), "{msg}");

    let again = close(&host, &full, "reap-key-1", "h-985");
    assert_eq!(again.status.code(), Some(0), "{}", describe(&again));
    assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), "closed=1");
}

/// A malformed key is still refused with exit 2 when the store can't be
/// opened, as it is when it can.
#[test]
fn close_without_credentials_still_refuses_a_malformed_key() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let out = close(&host, &store_env(&s3), "bad key!", "never-anchored");
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("closed="));
}

/// The workspace migration markers koto has left under this host's root.
fn migration_markers(host: &Host) -> Vec<String> {
    match std::fs::read_dir(host.home.join(".koto/fleet/migrated-v1")) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The anchor verbs skip the fleet ensure step, whose once-per-workspace
/// migration took over 20 seconds on a loaded cloud store and cut off the
/// start hook's open (koto#985); the workspace's next ordinary command
/// runs it.
#[test]
fn anchor_verbs_leave_the_workspace_migration_to_the_next_command() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let full = full_env(&s3);
    let open = host.koto(
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=h-mig",
            "--source=startup",
            "--observed-key=reap-key-1",
        ],
        &full,
    );
    assert_eq!(open.status.code(), Some(0), "{}", describe(&open));
    let observe = host.koto(
        &[
            "session",
            "anchor",
            "observe",
            "--anchor=anchor-h-mig",
            "--key=reap-key-1",
        ],
        &full,
    );
    assert_eq!(observe.status.code(), Some(0), "{}", describe(&observe));
    assert!(
        migration_markers(&host).is_empty(),
        "an anchor verb ran the migration: {:?}",
        migration_markers(&host)
    );

    // A write the skip doesn't cover; whether it finds anything to remove
    // doesn't matter here, the ensure step runs before it.
    let cleanup = host.koto(&["session", "cleanup", "anchor-not-here"], &full);
    assert_eq!(
        migration_markers(&host).len(),
        1,
        "the next ordinary command runs the migration once: {}",
        describe(&cleanup)
    );
}
