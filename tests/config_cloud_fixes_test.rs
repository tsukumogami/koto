//! Three configuration and pull defects of the cloud backend, driven through
//! the binary against the in-process endpoint in `tests/support/fake_s3.rs`:
//!
//! - a trusted project file whose `[session]` table names no `backend` used
//!   to reset the backend an earlier layer chose back to `local` (koto#370);
//! - a cloud backend with no bucket set used to write to a bucket named
//!   `koto-sessions` that nobody chose; it is now refused with
//!   `cloud_bucket_unset`, exit 3, before any request;
//! - a pull onto a host that never held the session used to fail, because
//!   nothing created the session's directory before the pulled log was
//!   written (koto#647).
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed, so the ambient environment
//! never reaches koto; each test sets only what it exercises.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/project_trust.rs"]
mod project_trust;

use fake_s3::FakeS3;
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-config-fixes";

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
    "KOTO_SESSIONS_BASE",
    "KOTO_HOME",
    "KOTO_DECIDER",
    "KOTO_DECIDER_API_KEY",
    "KOTO_DECIDER_ENDPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
];

const TEMPLATE: &str = r#"---
name: fixes-demo
version: "1.0"
initial_state: wait
states:
  wait:
    accepts:
      choice:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          choice: go
  done:
    terminal: true
---

## wait

Wait.

## done

Done.
"#;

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
        let ws = root.path().join("ws");
        Self::with_workspace(root, ws)
    }

    /// A host with its own `HOME` working in `ws`, which another host may
    /// share, so both derive the same bucket prefix.
    fn sharing(ws: &Path) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        Self::with_workspace(root, ws.to_path_buf())
    }

    fn with_workspace(root: tempfile::TempDir, ws: PathBuf) -> Self {
        let canon = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        let home = canon(root.path().join("home"));
        let cache = canon(root.path().join("cache"));
        let ws = canon(ws);
        std::fs::write(ws.join("demo.md"), TEMPLATE).unwrap();
        Host {
            _root: root,
            home,
            cache,
            ws,
        }
    }

    fn user_file(&self, body: &str) {
        let dir = self.home.join(".koto");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
    }

    fn project_file(&self, body: &str) {
        let dir = self.ws.join(".koto");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
        project_trust::trust(&self.home.join(".koto"), &self.ws);
    }

    fn koto(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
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

    fn state_file(&self, name: &str) -> PathBuf {
        self.home
            .join(".koto")
            .join("sessions")
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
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

/// The cloud settings of the fake endpoint, as environment variables, with
/// or without the bucket.
fn cloud_env(s3: &FakeS3, bucket: bool) -> Vec<(&'static str, String)> {
    let mut env = vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        (
            "KOTO_SESSION_CLOUD_ACCESS_KEY",
            "test-access-key".to_string(),
        ),
        (
            "KOTO_SESSION_CLOUD_SECRET_KEY",
            "test-secret-key".to_string(),
        ),
        ("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0".to_string()),
    ];
    if bucket {
        env.push(("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()));
    }
    env
}

fn borrowed<'a>(env: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    env.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

/// The cloud backend chosen in the user file, and a trusted project file
/// whose `[session]` table sets only a cloud region: the project file names
/// no backend, so the user file's `cloud` stands, and a new session is
/// created in the bucket.
#[test]
fn a_project_session_table_without_a_backend_keeps_the_users_backend() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    host.user_file(&format!(
        "[session]\nbackend = \"cloud\"\n\n[session.cloud]\nendpoint = \"{}\"\nbucket = \"{}\"\n\
         region = \"us-east-1\"\npath_style = true\naccess_key = \"test-access-key\"\n\
         secret_key = \"test-secret-key\"\ncheck_window_secs = 0\n",
        s3.endpoint(),
        BUCKET
    ));
    host.project_file("[session.cloud]\nregion = \"us-east-1\"\n");

    let got = host.koto(&["config", "get", "session.backend"], &[]);
    let backend = String::from_utf8_lossy(&got.stdout).trim().to_string();
    assert_eq!(
        backend,
        "cloud",
        "a project `[session]` table with no `backend` key resets an earlier layer's backend: {}",
        describe(&got)
    );

    let init = host.koto(&["init", "proj", "--template", "demo.md"], &[]);
    assert!(init.status.success(), "init: {}", describe(&init));
    let header = std::fs::read_to_string(host.state_file("proj"))
        .unwrap()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    let header: serde_json::Value = serde_json::from_str(&header).unwrap();
    assert_eq!(
        header["origin"]["store"]["bucket"], BUCKET,
        "a project `[session]` table with no `backend` key resets an earlier layer's backend: \
         header {header}"
    );
    assert!(
        s3.keys()
            .iter()
            .any(|k| k.ends_with("/proj/koto-proj.state.jsonl")),
        "the session never reached the bucket: {:?}",
        s3.keys()
    );
}

/// Asserts that `out` is the `cloud_bucket_unset` refusal.
fn assert_bucket_unset(what: &str, out: &std::process::Output) {
    assert_eq!(
        out.status.code(),
        Some(3),
        "{what}: a cloud backend with no bucket must exit 3 with cloud_bucket_unset: {}",
        describe(out)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "{what}: one JSON object: {}", describe(out));
    let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["code"], "cloud_bucket_unset", "{what}: {v}");
    assert_eq!(v["applied"], false, "{what}: {v}");
    assert_eq!(v["setting"], "session.cloud.bucket", "{what}: {v}");
}

/// With the cloud backend selected and no bucket set, `koto init`,
/// `koto next` and `koto status` refuse with `cloud_bucket_unset` before any
/// request reaches the endpoint, including for a session whose header is
/// `local`.
#[test]
fn a_cloud_backend_with_no_bucket_is_refused_before_any_request() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();

    // A session the local backend created, so its header is `local`.
    let local = host.koto(
        &["init", "held", "--template", "demo.md"],
        &[("KOTO_SESSION_BACKEND", "local")],
    );
    assert!(local.status.success(), "local init: {}", describe(&local));

    let env = cloud_env(&s3, false);
    let env = borrowed(&env);
    s3.clear_requests();

    let init = host.koto(&["init", "fresh", "--template", "demo.md"], &env);
    assert_bucket_unset("init", &init);
    let next = host.koto(&["next", "held"], &env);
    assert_bucket_unset("next", &next);
    let status = host.koto(&["status", "held"], &env);
    assert_bucket_unset("status", &status);

    assert!(
        s3.requests().is_empty(),
        "a cloud backend with no bucket reached the endpoint: {:?}",
        s3.requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.key))
            .collect::<Vec<_>>()
    );
}

/// A session one host created is pulled onto a host that has never held
/// it: the first command that pulls it exits 0 and leaves a local log
/// byte-identical to the bucket's (koto#647).
#[test]
fn a_pull_onto_a_fresh_host_creates_the_session_directory() {
    let s3 = FakeS3::start(BUCKET);
    let first = Host::new();
    let env = cloud_env(&s3, true);
    let env = borrowed(&env);

    let init = first.koto(&["init", "roam", "--template", "demo.md"], &env);
    assert!(init.status.success(), "init: {}", describe(&init));

    let second = Host::sharing(&first.ws);
    assert!(!second.state_file("roam").exists());
    let status = second.koto(&["status", "roam"], &env);
    assert!(
        status.status.success(),
        "a pull onto a host that never held the session failed: {}",
        describe(&status)
    );

    let key = s3
        .keys()
        .into_iter()
        .find(|k| k.ends_with("/roam/koto-roam.state.jsonl"))
        .expect("the session's state object in the bucket");
    let remote = s3.object(&key).unwrap();
    let local = std::fs::read(second.state_file("roam")).unwrap();
    assert_eq!(local, remote, "the pulled log differs from the bucket's");
}

/// The `--continues` help no longer says the cloud backend refuses it: a
/// cloud session continues another as a local one does (koto#681).
#[test]
fn the_continues_help_no_longer_excludes_the_cloud_backend() {
    let host = Host::new();
    for args in [["init", "--help"], ["session", "link"]] {
        let mut full: Vec<&str> = args.to_vec();
        if args[0] == "session" {
            full.push("--help");
        }
        let out = host.koto(&full, &[]);
        assert!(out.status.success(), "{full:?}: {}", describe(&out));
        let text = String::from_utf8_lossy(&out.stdout).replace('\n', " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            !text.contains("in this release, the cloud backend"),
            "{full:?} still says the cloud backend can't continue a session: {text}"
        );
    }
}
