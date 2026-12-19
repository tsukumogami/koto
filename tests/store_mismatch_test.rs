//! The store guard (DESIGN-koto-cloud-write-integrity, Decision 1), driven
//! through the binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`.
//!
//! A cloud session is created against the fake bucket; a process whose
//! store differs (the cloud settings removed, a second bucket, a project file
//! naming the local backend, `KOTO_HOME` forcing the local root) is refused
//! with `store_mismatch`, exit 3, before it writes a byte or sends a request.
//! Reads keep working and say the copy is this host's alone. Sessions whose
//! header is `local`, and processes on the session's own store, behave as
//! before.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/project_trust.rs"]
mod project_trust;

use fake_s3::FakeS3;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-store-guard";
const OTHER_BUCKET: &str = "koto-store-guard-other";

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
    "KOTO_ANCHOR",
    "KOTO_DECIDER",
    "KOTO_DECIDER_API_KEY",
    "KOTO_DECIDER_ENDPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
];

const TEMPLATE: &str = r#"---
name: guard-demo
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

const ACCESS_KEY: &str = "guard-access-key";
const SECRET_KEY: &str = "guard-secret-key";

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
        std::fs::write(ws.join("note.txt"), "note").unwrap();
        Host {
            _root: root,
            home,
            cache,
            ws,
        }
    }

    fn project_file(&self, body: &str) {
        let dir = self.ws.join(".koto");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
        project_trust::trust(&self.home.join(".koto"), &self.ws);
    }

    fn koto(&self, args: &[&str], env: &[(&str, String)]) -> std::process::Output {
        self.koto_in(&self.ws, args, env)
    }

    fn koto_in(&self, dir: &Path, args: &[&str], env: &[(&str, String)]) -> std::process::Output {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(dir)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args).output().unwrap()
    }

    fn sessions(&self) -> PathBuf {
        self.home.join(".koto").join("sessions")
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.sessions().join(name)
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

/// The cloud settings of `s3`, as environment variables.
fn cloud_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        ("KOTO_SESSION_CLOUD_ACCESS_KEY", ACCESS_KEY.to_string()),
        ("KOTO_SESSION_CLOUD_SECRET_KEY", SECRET_KEY.to_string()),
        ("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0".to_string()),
    ]
}

/// Every file under `dir`, by relative path, with its bytes.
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

/// Asserts two snapshots hold the same files with the same bytes, naming
/// the files that differ.
fn assert_same(
    what: &str,
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) {
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k))
        .collect();
    assert!(changed.is_empty(), "{what}: the store changed: {changed:?}");
}

/// A host with cloud session `s` created against `s3`, waiting at `wait`.
fn cloud_host(s3: &FakeS3) -> Host {
    let host = Host::new();
    let env = cloud_env(s3);
    let init = host.koto(&["init", "s", "--template", "demo.md"], &env);
    assert!(init.status.success(), "init: {}", describe(&init));
    host
}

/// Asserts `out` is the `store_mismatch` refusal for session `session`
/// recorded on `BUCKET`, with `resolved` as the process's store.
fn assert_refused(
    what: &str,
    out: &std::process::Output,
    session: &str,
    resolved: serde_json::Value,
) {
    assert_eq!(out.status.code(), Some(3), "{what}: {}", describe(out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "{what}: one JSON object: {}", describe(out));
    let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["code"], "store_mismatch", "{what}: {v}");
    assert_eq!(v["applied"], false, "{what}: {v}");
    assert_eq!(v["session"], session, "{what}: {v}");
    assert_eq!(
        v["recorded"],
        serde_json::json!({"kind": "cloud", "bucket": BUCKET}),
        "{what}: {v}"
    );
    assert_eq!(v["resolved"], resolved, "{what}: {v}");
    // No credential, no query string, no flag offered as a way through.
    let text = lines[0];
    for secret in [ACCESS_KEY, SECRET_KEY, "?", "--"] {
        assert!(
            !text.contains(secret),
            "{what}: the refusal carries {secret:?}: {text}"
        );
    }
}

fn local() -> serde_json::Value {
    serde_json::json!({"kind": "local"})
}

/// The tick that would move the session, from a process whose store isn't the
/// session's, for each cause: refused before a byte is written or a request
/// sent to either bucket.
#[test]
fn a_tick_from_another_store_is_refused_for_each_cause() {
    let s3 = FakeS3::start(BUCKET);
    let other = FakeS3::start(OTHER_BUCKET);

    type Setup = fn(&Host, &FakeS3) -> Vec<(&'static str, String)>;
    let causes: Vec<(&str, Setup, serde_json::Value)> = vec![
        ("the cloud settings removed", |_, _| Vec::new(), local()),
        (
            "a second bucket",
            |_, other| cloud_env(other),
            serde_json::json!({"kind": "cloud", "bucket": OTHER_BUCKET}),
        ),
        (
            "a project file naming the local backend",
            |host, s3| {
                host.project_file("[session]\nbackend = \"local\"\n");
                // The user's environment still has every cloud setting but
                // the backend, which the project file names.
                cloud_env(s3)
                    .into_iter()
                    .filter(|(k, _)| *k != "KOTO_SESSION_BACKEND")
                    .collect()
            },
            local(),
        ),
        (
            "KOTO_HOME forcing a local root",
            |host, s3| {
                let mut env = cloud_env(s3);
                env.push(("KOTO_HOME", host.home.join(".koto").display().to_string()));
                env
            },
            local(),
        ),
    ];

    for (cause, setup, resolved) in causes {
        let host = cloud_host(&s3);
        let env = setup(&host, &other);
        let before = snapshot(&host.session_dir("s"));
        s3.clear_requests();
        other.clear_requests();
        let next = host.koto(&["next", "s", "--with-data", r#"{"choice":"go"}"#], &env);
        assert_refused(cause, &next, "s", resolved);
        assert_same(cause, &before, &snapshot(&host.session_dir("s")));
        assert!(
            s3.requests().is_empty(),
            "{cause}: the session's bucket was asked"
        );
        assert!(
            other.requests().is_empty(),
            "{cause}: the second bucket was asked"
        );
    }
}

/// Each writing verb, in the process with the cloud settings removed, is
/// refused the same way and leaves the session and both buckets untouched.
#[test]
fn every_writing_verb_is_refused_from_a_local_process() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    let env = cloud_env(&s3);
    // An anchor, a finished session for prune to judge (its retention
    // passed), and a context key.
    let koto_dir = host.home.join(".koto");
    std::fs::create_dir_all(&koto_dir).unwrap();
    std::fs::write(koto_dir.join("config.toml"), "[retention]\nkeep = \"1s\"\n").unwrap();
    let open = host.koto(
        &[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "h1",
            "--source",
            "startup",
        ],
        &env,
    );
    assert!(open.status.success(), "anchor open: {}", describe(&open));
    let init = host.koto(&["init", "t", "--template", "demo.md"], &env);
    assert!(init.status.success(), "init t: {}", describe(&init));
    let done = host.koto(
        &[
            "next",
            "t",
            "--no-cleanup",
            "--with-data",
            r#"{"choice":"go"}"#,
        ],
        &env,
    );
    assert!(done.status.success(), "next t: {}", describe(&done));
    let add = host.koto(
        &["context", "add", "s", "k", "--from-file", "note.txt"],
        &env,
    );
    assert!(add.status.success(), "context add: {}", describe(&add));
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let verbs: Vec<(&str, Vec<&str>, &str)> = vec![
        (
            "next",
            vec!["next", "s", "--with-data", r#"{"choice":"go"}"#],
            "s",
        ),
        (
            "context add",
            vec!["context", "add", "s", "k2", "--from-file", "note.txt"],
            "s",
        ),
        ("context remove", vec!["context", "remove", "s", "k"], "s"),
        ("rewind", vec!["rewind", "s"], "s"),
        ("cancel", vec!["cancel", "s"], "s"),
        (
            "session update",
            vec!["session", "update", "s", "--intent", "x"],
            "s",
        ),
        ("session cleanup", vec!["session", "cleanup", "s"], "s"),
        ("session prune", vec!["session", "prune", "--all"], "t"),
        // ensure checks every session under the path itself, in name order.
        (
            "session ensure",
            vec!["session", "ensure", "."],
            "anchor-h1",
        ),
        (
            "request bind",
            vec!["request", "bind", "r1", "leg", "--child", "s"],
            "s",
        ),
        (
            "session anchor observe",
            vec![
                "session",
                "anchor",
                "observe",
                "--anchor",
                "anchor-h1",
                "--key",
                "k1",
            ],
            "anchor-h1",
        ),
        (
            "session pin",
            vec!["session", "pin", "s", "--reason", "keep"],
            "s",
        ),
        (
            "session link",
            vec!["session", "link", "s", "--dispatched-by", "t"],
            "s",
        ),
        // The anchor recorded the cloud store when it was opened, so its
        // close from a local process is refused like any other write.
        (
            "session anchor close",
            vec![
                "session",
                "anchor",
                "close",
                "--key",
                "k1",
                "--harness-session",
                "h1",
            ],
            "anchor-h1",
        ),
    ];
    for (verb, args, session) in verbs {
        let before = snapshot(&host.sessions());
        s3.clear_requests();
        let out = host.koto(&args, &[]);
        assert_refused(verb, &out, session, local());
        assert_same(verb, &before, &snapshot(&host.sessions()));
        assert!(s3.requests().is_empty(), "{verb}: the bucket was asked");
    }
}

/// Runs koto in `dir` with `env` added, and returns what it printed once it
/// succeeds.
fn ok_in(host: &Host, dir: &Path, args: &[&str], env: &[(&str, String)]) -> String {
    let out = host.koto_in(dir, args, env);
    assert!(out.status.success(), "{args:?}: {}", describe(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A parent `<child>-up` outside the workspace and a finished `child`
/// anchored in it, whose one question the parent dismissed. The sessions are
/// kept in `s3`, or in the local store without one. Returns the anchor.
fn settled(host: &Host, child: &str, harness: &str, s3: Option<&FakeS3>) -> String {
    let env = &s3.map(cloud_env).unwrap_or_default()[..];
    let parent = format!("{child}-up");
    let template = host.ws.join("demo.md").display().to_string();
    ok_in(
        host,
        &host.home,
        &["init", &parent, "--template", &template],
        env,
    );
    let by = format!("--dispatched-by={parent}");
    let mut open = vec!["session", "anchor", "open", "--harness-session", harness];
    open.extend(["--source", "startup", &by]);
    // The parent's directory differs, so in a bucket its prefix does too.
    let prefix = s3.map(|s3| {
        let log = format!("/{parent}/koto-{parent}.state.jsonl");
        let requests = s3.requests();
        let prefix = requests.iter().find_map(|r| r.key.strip_suffix(&log));
        format!("--dispatcher-prefix={}", prefix.unwrap())
    });
    open.extend(prefix.as_deref());
    let opened = ok_in(host, &host.ws, &open, env);
    let anchor = opened
        .lines()
        .find_map(|l| l.strip_prefix("anchor="))
        .unwrap()
        .to_string();
    let mut anchored = env.to_vec();
    anchored.push(("KOTO_ANCHOR", anchor.clone()));
    ok_in(
        host,
        &host.ws,
        &["init", child, "--template", &template],
        &anchored,
    );
    let recipient = format!("recipient=session:{parent}");
    let raised = ok_in(
        host,
        &host.ws,
        &[
            "decisions",
            "record",
            child,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=q1",
            "--subject",
            "text=what about q1?",
            "--subject",
            &recipient,
            "--by",
            "session",
        ],
        env,
    );
    let raised: serde_json::Value = serde_json::from_str(raised.trim()).unwrap();
    let id = raised["id"].as_str().unwrap();
    let identity = format!(
        "{}/{id}",
        raised["decision"]["session"]["id"].as_str().unwrap()
    );
    ok_in(
        host,
        &host.ws,
        &["next", child, "--with-data", r#"{"choice":"go"}"#],
        env,
    );
    ok_in(
        host,
        &host.ws,
        &[
            "decisions",
            "dismiss",
            &identity,
            "--in",
            &parent,
            "--by",
            "session",
            "--disposition",
            "obsolete",
            "--reason",
            "gone stale",
        ],
        env,
    );
    anchor
}

/// A path holding a session of another store refuses `ensure` (exit 3), but
/// this store's session there has a settled decision with no copy, which the
/// run never checked, so it is marked and `needed` keeps the path for it.
/// The other store's session holds a settled decision too and is left as it
/// was. Nothing is put, and no bucket is asked.
#[test]
fn a_refused_ensure_keeps_the_path_for_this_stores_settled_decision() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    settled(&host, "w", "3f1e2a9c-0b7d-4e55-a1b2-000000000001", None);
    let area = host.session_dir("w-up").join("ctx/koto/children");
    let copies = snapshot(&area);
    assert!(!copies.is_empty(), "no copy to lose");
    for copy in copies.keys() {
        std::fs::remove_file(area.join(copy)).unwrap();
    }
    let harness = "3f1e2a9c-0b7d-4e55-a1b2-000000000002";
    let anchor = settled(&host, "o", harness, Some(&s3));
    let other = snapshot(&host.session_dir("o"));
    let parent = snapshot(&host.session_dir("w-up"));
    s3.clear_requests();

    for _ in 0..2 {
        let out = host.koto(&["session", "ensure", ".", "--owner-ended"], &[]);
        assert_refused("ensure", &out, &anchor, local());
        assert!(host.session_dir("w").join(".copies-unchecked").exists());
        assert_same(
            "the other store's session",
            &other,
            &snapshot(&host.session_dir("o")),
        );
        assert_same("the parent", &parent, &snapshot(&host.session_dir("w-up")));
        let needed = host.koto(&["session", "needed", "--owner-ended", "."], &[]);
        assert_eq!(needed.status.code(), Some(1), "{}", describe(&needed));
        assert_eq!(
            String::from_utf8_lossy(&needed.stdout).trim(),
            "needed: session w has undecided owed copy .copies-unchecked for w-up"
        );
    }
    assert!(s3.requests().is_empty(), "the bucket was asked");
}

/// Reads keep working from the mismatched process and write nothing;
/// `koto status` says the copy it read is this host's alone.
#[test]
fn reads_work_and_status_says_the_copy_is_local_only() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    let env = cloud_env(&s3);
    let add = host.koto(
        &["context", "add", "s", "k", "--from-file", "note.txt"],
        &env,
    );
    assert!(add.status.success(), "context add: {}", describe(&add));

    // On the session's own store the object is absent.
    let matching = host.koto(&["status", "s"], &env);
    assert!(matching.status.success(), "{}", describe(&matching));
    let v: serde_json::Value = serde_json::from_slice(&matching.stdout).unwrap();
    assert!(v.get("store").is_none(), "matching store: {v}");

    let before = snapshot(&host.session_dir("s"));
    let status = host.koto(&["status", "s"], &[]);
    assert!(status.status.success(), "{}", describe(&status));
    let v: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        v["store"],
        serde_json::json!({
            "local_only": true,
            "recorded": {"kind": "cloud", "bucket": BUCKET},
            "resolved": {"kind": "local"},
        }),
        "{v}"
    );
    let get = host.koto(&["context", "get", "s", "k"], &[]);
    assert!(get.status.success(), "{}", describe(&get));
    assert_eq!(String::from_utf8_lossy(&get.stdout), "note");
    let list = host.koto(&["context", "list", "s"], &[]);
    assert!(list.status.success(), "{}", describe(&list));
    let keys: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(keys, serde_json::json!(["k"]));
    assert_same("the reads", &before, &snapshot(&host.session_dir("s")));
}

/// A session whose header is `local` is never refused: under a process with
/// the cloud settings complete and under one with them absent, init, a tick,
/// a context write, status and cleanup succeed, and status carries no
/// `store` object.
#[test]
fn a_local_header_is_never_refused() {
    let s3 = FakeS3::start(BUCKET);
    for (what, env) in [
        ("cloud settings", cloud_env(&s3)),
        ("no settings", Vec::new()),
    ] {
        let host = Host::new();
        let init = host.koto(&["init", "l", "--template", "demo.md"], &[]);
        assert!(init.status.success(), "{what}: init: {}", describe(&init));
        let header =
            std::fs::read_to_string(host.session_dir("l").join("koto-l.state.jsonl")).unwrap();
        assert!(header.lines().next().unwrap().contains(r#""kind":"local""#));

        let second = host.koto(&["init", "l2", "--template", "demo.md"], &env);
        assert!(
            second.status.success(),
            "{what}: init l2: {}",
            describe(&second)
        );
        let next = host.koto(&["next", "l", "--with-data", r#"{"choice":"stay"}"#], &env);
        assert!(next.status.success(), "{what}: next: {}", describe(&next));
        let add = host.koto(
            &["context", "add", "l", "k", "--from-file", "note.txt"],
            &env,
        );
        assert!(
            add.status.success(),
            "{what}: context add: {}",
            describe(&add)
        );
        let status = host.koto(&["status", "l"], &env);
        assert!(
            status.status.success(),
            "{what}: status: {}",
            describe(&status)
        );
        let v: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert!(v.get("store").is_none(), "{what}: {v}");
        let cleanup = host.koto(&["session", "cleanup", "l"], &env);
        assert!(
            cleanup.status.success(),
            "{what}: cleanup: {}",
            describe(&cleanup)
        );
    }
}

/// A header with no store recorded (written before koto recorded one) is
/// never refused.
#[test]
fn a_header_with_no_origin_is_never_refused() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let init = host.koto(&["init", "o", "--template", "demo.md"], &[]);
    assert!(init.status.success(), "init: {}", describe(&init));
    let path = host.session_dir("o").join("koto-o.state.jsonl");
    let content = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut header: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    header.as_object_mut().unwrap().remove("origin");
    lines[0] = serde_json::to_string(&header).unwrap();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    let next = host.koto(
        &["next", "o", "--with-data", r#"{"choice":"stay"}"#],
        &cloud_env(&s3),
    );
    assert_ne!(next.status.code(), Some(3), "{}", describe(&next));
    assert!(
        !String::from_utf8_lossy(&next.stdout).contains("store_mismatch"),
        "{}",
        describe(&next)
    );
}

/// `koto init` attaching to a cloud session from a local process keeps its
/// own `origin_mismatch` refusal rather than the store guard's.
#[test]
fn init_attach_keeps_its_origin_mismatch_refusal() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    let out = host.koto(
        &["init", "s", "--template", "demo.md", "--attach-live"],
        &[],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("origin_mismatch"), "{}", describe(&out));
    assert!(!text.contains("store_mismatch"), "{}", describe(&out));
}

/// The requests a successful `koto next` with evidence makes on a matching
/// store, by method and key (the key's per-workspace prefix replaced by
/// `<p>`), as on the release before the guard: the guard reads only the
/// local header, so it adds none. Later changes may lower the count, never
/// raise it.
const TICK_REQUESTS: &[&str] = &[
    "GET ",
    "GET ",
    "PUT <p>/s/batch-open.json",
    "GET ",
    "GET ",
    "PUT <p>/s/koto-s.state.jsonl",
    "PUT <p>/s/summary.json",
    "PUT <p>/s/version.json",
    "DELETE <p>/s/batch-open.json",
];

#[test]
fn a_tick_on_a_matching_store_makes_the_same_requests() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    s3.clear_requests();
    let next = host.koto(
        &["next", "s", "--with-data", r#"{"choice":"stay"}"#],
        &cloud_env(&s3),
    );
    assert!(next.status.success(), "{}", describe(&next));
    let got: Vec<String> = s3
        .requests()
        .iter()
        .map(|r| {
            let key = match r.key.split_once('/') {
                Some((_, rest)) if !r.key.starts_with("koto-") => format!("<p>/{rest}"),
                _ => r.key.clone(),
            };
            format!("{} {key}", r.method)
        })
        .collect();
    assert_eq!(got, TICK_REQUESTS, "the tick's requests changed");
}

/// With every request failing, the same tick makes no more than twice the
/// requests a successful one does: the push is tried once per object
/// before the tick fails with `push_owed`, with no retry loop on top.
#[test]
fn a_tick_against_a_failing_bucket_stays_within_twice_the_requests() {
    let s3 = FakeS3::start(BUCKET);
    let host = cloud_host(&s3);
    s3.fail_all(500);
    s3.clear_requests();
    let next = host.koto(
        &["next", "s", "--with-data", r#"{"choice":"stay"}"#],
        &cloud_env(&s3),
    );
    assert_eq!(next.status.code(), Some(3), "{}", describe(&next));
    let made = s3.requests().len();
    assert!(
        made <= 2 * TICK_REQUESTS.len(),
        "{made} requests against a bound of {}: {:#?}",
        2 * TICK_REQUESTS.len(),
        s3.requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.key))
            .collect::<Vec<_>>()
    );
}

/// `koto session prune --allow-store-mismatch` from a local process judges
/// a finished cloud session by the retention rule like any other: one whose
/// retention passed is removed from this host, the exception is listed in
/// the output, and no request reaches the bucket. Without the flag the
/// whole run is refused.
#[test]
fn prune_with_allow_store_mismatch_judges_another_stores_session_by_retention() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new();
    let env = cloud_env(&s3);
    let koto_dir = host.home.join(".koto");
    std::fs::create_dir_all(&koto_dir).unwrap();
    std::fs::write(koto_dir.join("config.toml"), "[retention]\nkeep = \"1s\"\n").unwrap();
    for name in ["t", "u"] {
        let init = host.koto(&["init", name, "--template", "demo.md"], &env);
        assert!(init.status.success(), "init {name}: {}", describe(&init));
    }
    let done = host.koto(
        &[
            "next",
            "t",
            "--no-cleanup",
            "--with-data",
            r#"{"choice":"go"}"#,
        ],
        &env,
    );
    assert!(done.status.success(), "next t: {}", describe(&done));
    std::thread::sleep(std::time::Duration::from_millis(2100));

    // Without the flag: refused, nothing removed.
    let before = snapshot(&host.sessions());
    let out = host.koto(&["session", "prune", "--apply", "--all"], &[]);
    assert_refused("prune", &out, "t", local());
    assert_same("prune", &before, &snapshot(&host.sessions()));

    // `--offline` is a usage error on prune.
    let out = host.koto(&["--offline", "session", "prune", "--apply", "--all"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    assert_same("prune --offline", &before, &snapshot(&host.sessions()));

    // The preview lists `t` for removal, keeps `u` (it runs), and names
    // the exception.
    s3.clear_requests();
    let preview = host.koto(
        &["--allow-store-mismatch", "session", "prune", "--all"],
        &[],
    );
    assert!(preview.status.success(), "{}", describe(&preview));
    let v: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    let removes: Vec<&str> = v["remove"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert_eq!(removes, vec!["t"], "{v}");
    assert!(
        v["kept"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["name"] == "u"),
        "{v}"
    );
    assert_eq!(
        v["store_exceptions"],
        serde_json::json!([{
            "session": "t",
            "recorded": {"kind": "cloud", "bucket": BUCKET},
            "resolved": {"kind": "local"},
        }]),
        "{v}"
    );

    let out = host.koto(
        &[
            "--allow-store-mismatch",
            "session",
            "prune",
            "--apply",
            "--all",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", describe(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["store_exceptions"][0]["session"], "t", "{v}");
    assert!(!host.session_dir("t").exists(), "t is removed here");
    assert!(host.session_dir("u").exists(), "u is kept");
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}

/// The same prune from a process on another bucket: the session's store
/// isn't that bucket, so the prune sends it no request for the session (no
/// listing, read or delete under its name) and none to the session's own
/// bucket either. Only this host's copy is removed.
#[test]
fn prune_with_allow_store_mismatch_from_another_bucket_sends_nothing_for_the_session() {
    let s3 = FakeS3::start(BUCKET);
    let other = FakeS3::start(OTHER_BUCKET);
    let host = Host::new();
    let env = cloud_env(&s3);
    let koto_dir = host.home.join(".koto");
    std::fs::create_dir_all(&koto_dir).unwrap();
    std::fs::write(koto_dir.join("config.toml"), "[retention]\nkeep = \"1s\"\n").unwrap();
    let init = host.koto(&["init", "t", "--template", "demo.md"], &env);
    assert!(init.status.success(), "init: {}", describe(&init));
    let done = host.koto(
        &[
            "next",
            "t",
            "--no-cleanup",
            "--with-data",
            r#"{"choice":"go"}"#,
        ],
        &env,
    );
    assert!(done.status.success(), "next t: {}", describe(&done));
    std::thread::sleep(std::time::Duration::from_millis(2100));

    s3.clear_requests();
    let out = host.koto(
        &[
            "--allow-store-mismatch",
            "session",
            "prune",
            "--apply",
            "--all",
            "--confirm-short-retention",
        ],
        &cloud_env(&other),
    );
    assert!(out.status.success(), "{}", describe(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["store_exceptions"][0]["session"], "t", "{v}");
    assert!(!host.session_dir("t").exists(), "t is removed here");
    let about_t: Vec<String> = other
        .requests()
        .iter()
        .filter(|r| {
            r.key.contains("/t/")
                || r.list_prefix
                    .as_deref()
                    .is_some_and(|p| p.contains("/t/") || p.ends_with("/t"))
        })
        .map(|r| format!("{} {} {:?}", r.method, r.key, r.list_prefix))
        .collect();
    assert!(about_t.is_empty(), "{about_t:#?}");
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}
