//! `koto init --attach-live` after the host's session backend switches from
//! local to cloud. The cloud backend keeps its local copy in the same
//! sessions directory the local store used, so a session the local store
//! started is still this caller's: attaching uploads it whole and records
//! the cloud origin. Another directory, or a cloud session from another
//! bucket, is still refused with `origin_mismatch`.
//!
//! The backend is switched the way a host does it, through the
//! `KOTO_SESSION_*` environment, against the in-process S3 endpoint.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use std::path::{Path, PathBuf};

/// Every variable that could carry the shell's own session store or
/// credentials; each command removes them all first.
const CLEARED: &[&str] = &[
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_CLOUD_ENDPOINT",
    "KOTO_SESSION_CLOUD_BUCKET",
    "KOTO_SESSION_CLOUD_REGION",
    "KOTO_SESSION_CLOUD_PATH_STYLE",
    "KOTO_SESSION_CLOUD_ACCESS_KEY",
    "KOTO_SESSION_CLOUD_SECRET_KEY",
    "KOTO_SESSION_CLOUD_MARKER_RETAIN_DAYS",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "KOTO_SESSIONS_BASE",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
];

const TEMPLATE: &str = r#"---
name: switch
version: "1.0"
initial_state: work
variables:
  TOPIC:
    required: true
  MERGE:
    values: ["true", "false"]
    default: "false"
    rebind: true
states:
  work:
    accepts:
      status:
        type: enum
        values: [finished]
        required: true
    transitions:
      - target: done
        when:
          status: finished
  done:
    terminal: true
---

## work

Work on {{TOPIC}}.

## done

Done.
"#;

/// One disposable host: `HOME`, cache and a workspace holding the
/// template and the vars file.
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
        std::fs::write(ws.join("switch.md"), TEMPLATE).unwrap();
        std::fs::write(ws.join("vars.json"), r#"[["TOPIC", "t1"]]"#).unwrap();
        std::fs::write(ws.join("notes.md"), "notes\n").unwrap();
        Host {
            _root: root,
            home,
            cache,
            ws,
        }
    }

    fn koto_in(&self, cwd: &Path, args: &[&str], env: &[(&str, String)]) -> Out {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let o = cmd.args(args).output().unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn koto(&self, args: &[&str], env: &[(&str, String)]) -> Out {
        self.koto_in(&self.ws, args, env)
    }

    fn attach_in(&self, cwd: &Path, env: &[(&str, String)]) -> Out {
        let template = self.ws.join("switch.md");
        let vars = self.ws.join("vars.json");
        self.koto_in(
            cwd,
            &[
                "init",
                "s",
                "--template",
                template.to_str().unwrap(),
                "--vars-file",
                vars.to_str().unwrap(),
                "--attach-live",
            ],
            env,
        )
    }

    fn attach(&self, env: &[(&str, String)]) -> Out {
        self.attach_in(&self.ws, env)
    }

    /// A session opened under the local store, with one context key.
    fn local_session(&self) {
        let init = self.koto(
            &[
                "init",
                "s",
                "--template",
                "switch.md",
                "--vars-file",
                "vars.json",
            ],
            &[],
        );
        init.ok("local init");
        self.koto(
            &["context", "add", "s", "notes.md", "--from-file", "notes.md"],
            &[],
        )
        .ok("local context add");
        assert_eq!(self.origin()["store"]["kind"], "local");
    }

    /// The session's state file, wherever the store keeps it under `HOME`.
    fn state_file(&self) -> PathBuf {
        fn find(dir: &Path) -> Option<PathBuf> {
            for entry in std::fs::read_dir(dir).ok()? {
                let path = entry.ok()?.path();
                if path.is_dir() {
                    if let Some(found) = find(&path) {
                        return Some(found);
                    }
                } else if path.file_name().is_some_and(|n| n == "koto-s.state.jsonl") {
                    return Some(path);
                }
            }
            None
        }
        find(&self.home.join(".koto")).expect("no state file for session s")
    }

    fn origin(&self) -> serde_json::Value {
        let text = std::fs::read_to_string(self.state_file()).unwrap();
        let header: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        header["origin"].clone()
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self, what: &str) -> serde_json::Value {
        assert_eq!(
            self.code, 0,
            "{what}: stdout {} stderr {}",
            self.stdout, self.stderr
        );
        serde_json::from_str(self.stdout.trim()).unwrap_or(serde_json::Value::Null)
    }

    fn err(&self, what: &str) -> serde_json::Value {
        assert_ne!(self.code, 0, "{what} succeeded: {}", self.stdout);
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("{what}: not JSON ({e}): {} {}", self.stdout, self.stderr))
    }
}

fn cloud_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        (
            "KOTO_SESSION_CLOUD_ACCESS_KEY",
            "koto-access-key-id".to_string(),
        ),
        (
            "KOTO_SESSION_CLOUD_SECRET_KEY",
            "koto-secret-key-value".to_string(),
        ),
    ]
}

#[test]
fn a_local_session_reattaches_after_the_backend_switches_to_cloud() {
    let host = Host::new();
    host.local_session();

    let s3 = FakeS3::start("koto-switch");
    let cloud = cloud_env(&s3);
    // Ticking keeps working across the switch; it pushes the state file.
    host.koto(&["next", "s"], &cloud).ok("cloud next");

    let attached = host.attach(&cloud).ok("cloud attach");
    assert_eq!(attached["outcome"], "attached", "{attached}");

    // The bucket now holds the whole session, not only its state file.
    let keys = s3.keys();
    assert!(
        keys.iter().any(|k| k.ends_with("/s/koto-s.state.jsonl")),
        "{keys:?}"
    );
    assert!(
        keys.iter().any(|k| k.ends_with("/s/ctx/notes.md")),
        "{keys:?}"
    );
    let origin = host.origin();
    assert_eq!(origin["store"]["kind"], "cloud", "{origin}");
    assert_eq!(origin["store"]["bucket"], "koto-switch", "{origin}");

    // Adopted once: the next attach is cloud to cloud.
    host.attach(&cloud).ok("second cloud attach");
}

#[test]
fn a_local_session_from_another_directory_is_still_refused_under_cloud() {
    let host = Host::new();
    host.local_session();
    let s3 = FakeS3::start("koto-switch");
    let other = host.ws.join("other-worktree");
    std::fs::create_dir(&other).unwrap();

    let err = host
        .attach_in(&other, &cloud_env(&s3))
        .err("attach elsewhere");
    assert_eq!(err["code"], "origin_mismatch", "{err}");
    assert_eq!(host.origin()["store"]["kind"], "local");
    assert!(
        !s3.keys().iter().any(|k| k.ends_with("/s/ctx/notes.md")),
        "a refused attach uploaded the session"
    );
}

#[test]
fn a_cloud_session_is_refused_from_another_bucket() {
    let host = Host::new();
    host.local_session();
    let first = FakeS3::start("koto-first");
    host.attach(&cloud_env(&first)).ok("adopting attach");
    let before = std::fs::read(host.state_file()).unwrap();

    let second = FakeS3::start("koto-second");
    let err = host
        .attach(&cloud_env(&second))
        .err("attach from another bucket");
    assert_eq!(err["code"], "origin_mismatch", "{err}");
    let msg = err["error"].as_str().unwrap();
    assert!(msg.contains("bucket koto-first"), "{msg}");
    assert!(msg.contains("bucket koto-second"), "{msg}");
    assert_eq!(std::fs::read(host.state_file()).unwrap(), before);
}

#[test]
fn a_failed_upload_refuses_the_attach_and_keeps_the_local_origin() {
    let host = Host::new();
    host.local_session();
    let s3 = FakeS3::start("koto-switch");
    let cloud = cloud_env(&s3);
    // A key written under cloud shows the session's prefix in the bucket.
    host.koto(
        &["context", "add", "s", "more.md", "--from-file", "notes.md"],
        &cloud,
    )
    .ok("cloud context add");
    let key = s3
        .keys()
        .into_iter()
        .find(|k| k.ends_with("/s/ctx/more.md"))
        .expect("the context write pushed nothing");
    let version_key = key.replace("/ctx/more.md", "/version.json");
    s3.fail("PUT", &version_key, 500);

    let err = host.attach(&cloud).err("attach with a failing bucket");
    assert_eq!(err["code"], "persistence_error", "{err}");
    assert_eq!(host.origin()["store"]["kind"], "local");

    s3.clear_faults();
    host.attach(&cloud).ok("attach once the bucket answers");
    assert_eq!(host.origin()["store"]["kind"], "cloud");
}

// ===== A session whose directory was changed =====

impl Host {
    /// A canonical directory beside the workspace.
    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.ws.parent().unwrap().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn move_to(&self, dir: &Path, env: &[(&str, String)]) {
        self.koto(
            &[
                "session",
                "update",
                "s",
                "--execution-dir",
                dir.to_str().unwrap(),
            ],
            env,
        )
        .ok("session update");
    }

    /// An attach from `cwd` is refused, sends the caller to `belongs`, and
    /// leaves the session's file as it was.
    fn refused_towards(&self, cwd: &Path, belongs: &Path, env: &[(&str, String)]) {
        let before = std::fs::read(self.state_file()).unwrap();
        let err = self.attach_in(cwd, env).err("attach elsewhere");
        assert_eq!(err["code"], "origin_mismatch", "{err}");
        let msg = err["error"].as_str().unwrap();
        assert!(
            msg.contains(&format!(
                "run the command from {}, where the session belongs",
                belongs.display()
            )),
            "{msg}"
        );
        assert_eq!(std::fs::read(self.state_file()).unwrap(), before);
    }
}

impl Host {
    /// Drop every koto file this host keeps, leaving the bucket, then fetch
    /// the session by name from `dir`: a second host with the same paths.
    fn fetch_on_second_host(&self, dir: &Path, env: &[(&str, String)]) {
        std::fs::remove_dir_all(self.home.join(".koto")).unwrap();
        std::fs::remove_dir_all(&self.cache).unwrap();
        std::fs::create_dir(&self.cache).unwrap();
        self.koto_in(dir, &["context", "list", "s"], env)
            .ok("context list on the second host");
    }
}

/// The bucket prefixes that hold a state file for the session.
fn state_prefixes(s3: &FakeS3) -> Vec<String> {
    s3.keys()
        .iter()
        .filter_map(|k| k.strip_suffix("/s/koto-s.state.jsonl"))
        .map(str::to_string)
        .collect()
}

/// koto#1186 under the cloud backend, on the host that moved the session and
/// on a second one that fetches it from the bucket. The second host has the
/// same paths and none of the first one's files: the origin record names the
/// sessions directory by path, and no machine.
#[test]
fn a_moved_cloud_session_attaches_from_its_new_directory_on_either_host() {
    let host = Host::new();
    let s3 = FakeS3::start("koto-moved");
    let cloud = cloud_env(&s3);
    host.koto(
        &[
            "init",
            "s",
            "--template",
            "switch.md",
            "--vars-file",
            "vars.json",
        ],
        &cloud,
    )
    .ok("cloud init");
    let (b, c) = (host.dir("b"), host.dir("c"));
    host.move_to(&b, &cloud);

    let attached = host.attach_in(&b, &cloud).ok("attach from b");
    assert_eq!(attached["outcome"], "attached", "{attached}");
    host.refused_towards(&c, &b, &cloud);
    host.refused_towards(&host.ws, &b, &cloud);

    host.fetch_on_second_host(&b, &cloud);
    let attached = host.attach_in(&b, &cloud).ok("attach from b, second host");
    assert_eq!(attached["outcome"], "attached", "{attached}");
    host.refused_towards(&c, &b, &cloud);
    host.refused_towards(&host.ws, &b, &cloud);
    host.koto_in(&b, &["next", "s"], &cloud)
        .ok("next from b, second host");
}

/// Moved by the local store, then attached once the host runs on the cloud
/// backend: adopted from its new directory, with the directory it was
/// started in still on record.
#[test]
fn a_session_moved_locally_is_adopted_from_its_new_directory() {
    let host = Host::new();
    host.local_session();
    let b = host.dir("b");
    host.move_to(&b, &[]);
    let moved = host.origin();
    assert!(moved["store"].get("prefix").is_none(), "{moved}");

    let s3 = FakeS3::start("koto-moved");
    let cloud = cloud_env(&s3);
    host.refused_towards(&host.ws, &b, &cloud);
    host.attach_in(&b, &cloud).ok("adopting attach");
    let origin = host.origin();
    assert_eq!(origin["anchor"], host.ws.to_str().unwrap(), "{origin}");
    assert_eq!(origin["store"]["kind"], "cloud", "{origin}");
    assert_eq!(origin["store"]["bucket"], "koto-moved", "{origin}");
    assert_eq!(
        state_prefixes(&s3),
        [origin["store"]["prefix"].as_str().unwrap()]
    );

    host.attach_in(&b, &cloud).ok("second cloud attach");
    host.koto_in(&b, &["next", "s"], &cloud).ok("next from b");
    host.refused_towards(&host.ws, &b, &cloud);
}

/// Moved after the switch to the cloud backend and before any attach: the
/// move recorded the prefix the session lives under, and adopting it from
/// its new directory keeps that prefix rather than taking the caller's.
#[test]
fn adopting_a_session_moved_under_cloud_keeps_its_bucket_prefix() {
    let host = Host::new();
    host.local_session();
    let s3 = FakeS3::start("koto-moved");
    let cloud = cloud_env(&s3);
    host.koto(&["next", "s"], &cloud).ok("cloud next");
    let b = host.dir("b");
    host.move_to(&b, &cloud);
    let moved = host.origin();
    assert_eq!(moved["store"]["kind"], "local", "{moved}");
    assert!(moved["store"]["prefix"].is_string(), "{moved}");
    assert!(moved["pointers"].is_array(), "{moved}");

    host.attach_in(&b, &cloud).ok("adopting attach");
    let origin = host.origin();
    assert_eq!(origin["store"]["kind"], "cloud", "{origin}");
    assert_eq!(origin["store"]["prefix"], moved["store"]["prefix"]);
    assert_eq!(origin["pointers"], moved["pointers"]);
    assert_eq!(origin["anchor"], moved["anchor"]);

    host.koto_in(&b, &["next", "s"], &cloud).ok("next from b");
    host.attach_in(&b, &cloud).ok("second cloud attach");
    assert_eq!(
        state_prefixes(&s3),
        [origin["store"]["prefix"].as_str().unwrap()]
    );

    host.fetch_on_second_host(&b, &cloud);
    host.attach_in(&b, &cloud).ok("attach from b, second host");
    assert_eq!(host.origin(), origin);
    assert_eq!(
        state_prefixes(&s3),
        [origin["store"]["prefix"].as_str().unwrap()]
    );
}

/// A session that was never moved records no prefix under the local store,
/// and takes the caller's when it is adopted.
#[test]
fn adopting_an_unmoved_session_records_the_callers_origin() {
    let host = Host::new();
    host.local_session();
    let started = host.origin();
    let s3 = FakeS3::start("koto-moved");
    let cloud = cloud_env(&s3);
    host.attach(&cloud).ok("adopting attach");
    let origin = host.origin();
    assert_eq!(origin["anchor"], started["anchor"]);
    assert_eq!(
        origin["store"],
        serde_json::json!({
            "kind": "cloud",
            "base": started["store"]["base"],
            "bucket": "koto-moved",
            "prefix": state_prefixes(&s3).concat(),
        })
    );
    assert!(origin.get("pointers").is_none(), "{origin}");
}

/// Adopted by an attach that names the session's directory with
/// `--execution-dir` and runs from another one: the record names the prefix
/// the session was uploaded under.
#[test]
fn adopting_from_another_shell_directory_records_where_the_session_went() {
    for moved in [false, true] {
        let host = Host::new();
        host.local_session();
        let (b, c) = (host.dir("b"), host.dir("c"));
        let mut runs_in = host.ws.clone();
        if moved {
            host.move_to(&b, &[]);
            runs_in = b;
        }
        let s3 = FakeS3::start("koto-moved");
        let cloud = cloud_env(&s3);
        let vars = host.ws.join("vars.json");
        let template = host.ws.join("switch.md");
        let attach = [
            "init",
            "s",
            "--template",
            template.to_str().unwrap(),
            "--vars-file",
            vars.to_str().unwrap(),
            "--attach-live",
            "--execution-dir",
            runs_in.to_str().unwrap(),
        ];
        host.koto_in(&c, &attach, &cloud).ok("adopting attach");
        let origin = host.origin();
        assert_eq!(
            state_prefixes(&s3),
            [origin["store"]["prefix"].as_str().unwrap()],
            "moved: {moved}"
        );
        host.koto_in(&runs_in, &["next", "s"], &cloud).ok("next");
        host.attach_in(&runs_in, &cloud)
            .ok("attach from its directory");
    }
}
