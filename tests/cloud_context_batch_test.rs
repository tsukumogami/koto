//! What a `koto context` call costs on the cloud backend when a `koto next`
//! action makes it (koto#376), and what still holds across hosts.
//!
//! Each call is its own process, and each used to pull the state file and
//! push the content, the manifest, `version.json` and the state file again:
//! about seven sequential bucket requests a call, so an action making
//! eighteen of them ran past the 30-second action cap on round trips alone.
//! The writes a tick's commands make to its own session now wait in a batch
//! the tick flushes once before it returns.
//!
//! Every test drives the koto binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`, with the backend chosen through
//! `KOTO_SESSION_*` variables alone, which the tick hands its commands. Each
//! simulated host is its own `HOME` and workspace.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use fake_s3::FakeS3;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BUCKET: &str = "koto-batch";
const NAME: &str = "batch";
const TEMPLATE_FILE: &str = "batch.md";

/// A system `PATH` for the action's shell, after the directory holding the
/// koto under test.
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The action cap a default action runs under when it names none.
const ACTION_CAP: Duration = Duration::from_secs(30);

/// A workflow whose first state runs `script` as its default action and
/// then waits for evidence.
fn template(script: &str) -> String {
    let body: String = script.lines().map(|l| format!("        {}\n", l)).collect();
    format!(
        r#"---
name: batch
version: "1.0"
initial_state: work
states:
  work:
    default_action:
      command: |
{body}    transitions:
      - target: wait
  wait:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## work

Work.

## wait

Wait.

## done

Done.
"#
    )
}

fn koto_dir() -> PathBuf {
    koto_command::koto_bin().parent().unwrap().to_path_buf()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The remote prefix koto derives for a workspace.
fn prefix_of(dir: &Path) -> String {
    let canonical = std::fs::canonicalize(dir).unwrap();
    sha256_hex(canonical.to_string_lossy().as_bytes())[..16].to_string()
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    fn json(&self) -> serde_json::Value {
        let line = self
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        serde_json::from_str(line).unwrap_or(serde_json::Value::Null)
    }

    fn describe(&self) -> String {
        format!(
            "exit {:?}; stdout: {}; stderr: {}",
            self.code,
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

/// One simulated host: its own `HOME`, template cache and workspace, and
/// the shared bucket.
struct Host {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    endpoint: String,
}

impl Host {
    fn new(s3: &FakeS3) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let mk = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        Host {
            home: mk(root.path().join("home")),
            cache: mk(root.path().join("cache")),
            ws: mk(root.path().join("ws")),
            _root: root,
            endpoint: s3.endpoint(),
        }
    }

    /// A koto with nothing inherited from the test process.
    fn cmd(&self, args: &[&str]) -> Command {
        Command::from_std(self.std_cmd(args))
    }

    /// [`Host::cmd`] as a `std` command, for a test that spawns koto and
    /// stops it part way.
    fn std_cmd(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{}", koto_dir().display(), SYSTEM_PATH))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        cmd
    }

    fn koto(&self, args: &[&str]) -> Out {
        Self::out(self.cmd(args).output().unwrap())
    }

    fn out(o: std::process::Output) -> Out {
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    /// `koto context add` from outside any tick.
    fn add(&self, key: &str, content: &[u8]) -> Out {
        Self::out(
            self.cmd(&["context", "add", NAME, key])
                .write_stdin(content.to_vec())
                .output()
                .unwrap(),
        )
    }

    /// Init the session on a workflow whose action is `script`.
    fn init(&self, script: &str) {
        std::fs::write(self.ws.join(TEMPLATE_FILE), template(script)).unwrap();
        let out = self.koto(&["init", NAME, "--template", TEMPLATE_FILE]);
        assert!(out.ok(), "init: {}", out.describe());
    }

    fn next(&self) -> Out {
        self.koto(&["next", NAME])
    }

    fn prefix(&self) -> String {
        prefix_of(&self.ws)
    }

    /// The bucket key of `rest` under this host's copy of the session.
    fn key(&self, rest: &str) -> String {
        format!("{}/{}/{}", self.prefix(), NAME, rest)
    }

    fn session_dir(&self) -> PathBuf {
        self.home.join(".koto").join("sessions").join(NAME)
    }
}

/// A recorded request as `METHOD key`, or `LIST prefix`.
fn describe(r: &fake_s3::Request) -> String {
    match &r.list_prefix {
        Some(prefix) => format!("LIST {}", prefix),
        None => format!("{} {}", r.method, r.key),
    }
}

/// The requests the bucket answered while `f` ran.
fn requests_during(s3: &FakeS3, f: impl FnOnce()) -> Vec<String> {
    s3.clear_requests();
    f();
    s3.requests().iter().map(describe).collect()
}

/// The bucket's copy of the session reads back whole: its manifest is
/// valid JSON, every key it names has an object whose hash matches, and
/// every `context_added` event in its state file names a key the manifest
/// holds or a later event removed. Returns the manifest's keys.
fn assert_remote_consistent(s3: &FakeS3, h: &Host) -> Vec<String> {
    let manifest: serde_json::Value = s3
        .object(&h.key("ctx/manifest.json"))
        .map(|b| serde_json::from_slice(&b).expect("remote manifest parses"))
        .unwrap_or_else(|| serde_json::json!({"keys": {}}));
    let keys = manifest["keys"].as_object().cloned().unwrap_or_default();
    for (key, meta) in &keys {
        let object = s3
            .object(&h.key(&format!("ctx/{}", key)))
            .unwrap_or_else(|| panic!("the manifest names {key}, which the bucket lacks"));
        assert_eq!(
            meta["hash"].as_str().unwrap(),
            sha256_hex(&object),
            "{key}'s object doesn't match the manifest"
        );
    }
    let state = s3
        .object(&h.key(&format!("koto-{}.state.jsonl", NAME)))
        .expect("the bucket holds the state file");
    let mut live = std::collections::BTreeSet::new();
    for line in String::from_utf8(state).unwrap().lines().skip(1) {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        let key = event["payload"]["key"].as_str().unwrap_or("").to_string();
        match event["type"].as_str() {
            Some("context_added") => {
                live.insert(key);
            }
            Some("context_removed") => {
                live.remove(&key);
            }
            _ => {}
        }
    }
    for key in &live {
        assert!(
            keys.contains_key(key),
            "the state file says {key} was added, but the manifest lacks it"
        );
    }
    keys.keys().cloned().collect()
}

/// The script of an action making `adds` adds and `removes` removes of
/// absent keys.
fn script(adds: usize, removes: usize) -> String {
    let mut lines = vec!["set -e".to_string()];
    for i in 0..removes {
        lines.push(format!("koto context remove {NAME} absent-{i}.md"));
    }
    for i in 0..adds {
        lines.push(format!(
            "printf 'value {i}' | koto context add {NAME} key-{i}.md"
        ));
    }
    if adds == 0 && removes == 0 {
        lines.push("true".to_string());
    }
    lines.join("\n")
}

/// Init a session whose action is `script` on a fresh host, tick it once,
/// and return the requests the tick made.
fn tick_requests(s3: &FakeS3, script: &str) -> Vec<String> {
    let h = Host::new(s3);
    h.init(script);
    let mut out = None;
    let requests = requests_during(s3, || out = Some(h.next()));
    let out = out.unwrap();
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());
    assert_remote_consistent(s3, &h);
    requests
}

/// Whether a file the test made read-only can still be written, which is
/// so for root: a commit the test means to fail would succeed.
fn running_as_root() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = tempfile::TempDir::new().unwrap();
    let ro = probe.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
    let writable = std::fs::write(ro.join("x"), "x").is_ok();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
    writable
}

/// A tick that ends in an error exit still pushes what its action
/// deferred. The action adds a key, which waits in the tick's batch, and
/// then makes the state file read-only, so the tick's own commit fails and
/// `koto next` exits non-zero through its error path. The flush is an exit
/// hook, so it runs on that path as it does on a normal return (the other
/// tests here), and the bucket holds the key.
#[test]
fn a_tick_that_exits_with_an_error_still_pushes_its_batch() {
    use std::os::unix::fs::PermissionsExt;
    if running_as_root() {
        eprintln!("skipped: root can write a read-only state file");
        return;
    }
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    let state = h.session_dir().join(format!("koto-{NAME}.state.jsonl"));
    h.init(&format!(
        "set -e\nprintf one | koto context add {NAME} one.md\nchmod 400 '{}'",
        state.display()
    ));
    assert!(s3.object(&h.key("ctx/one.md")).is_none());

    let out = h.next();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_ne!(
        out.code,
        Some(0),
        "the commit should fail: {}",
        out.describe()
    );
    assert_ne!(
        out.code,
        Some(101),
        "an error exit, not a panic: {}",
        out.describe()
    );
    assert_eq!(
        s3.object(&h.key("ctx/one.md")).as_deref(),
        Some(&b"one"[..]),
        "the error exit skipped the flush: {}",
        out.describe()
    );
    assert_remote_consistent(&s3, &h);
}

/// A context write inside an action costs the bucket a fixed, small number
/// of requests, and the batch is flushed once: one manifest PUT, one
/// `version.json` PUT and one batch-open marker for the whole action,
/// however many keys it wrote.
#[test]
fn context_writes_in_an_action_cost_a_fixed_number_of_requests() {
    let s3 = FakeS3::start(BUCKET);
    let none = tick_requests(&s3, &script(0, 0));
    let one_add = tick_requests(&s3, &script(1, 0));
    let one_remove = tick_requests(&s3, &script(0, 1));
    let ten_adds = tick_requests(&s3, &script(10, 0));
    eprintln!(
        "requests per tick: no context call {}, one add {}, one remove {}, ten adds {}",
        none.len(),
        one_add.len(),
        one_remove.len(),
        ten_adds.len()
    );

    // Each add past the first: its process's migration-marker listing, and
    // its content's PUT in the flush.
    let per_add = (ten_adds.len() - one_add.len()) as f64 / 9.0;
    assert!(
        per_add <= 2.0,
        "each further add cost {per_add} requests; ten adds made {:#?}",
        ten_adds
    );
    // The first write also opens the batch (the version check and the
    // marker) and the flush closes it.
    for (label, requests) in [("one add", &one_add), ("one remove", &one_remove)] {
        let extra = requests.len() - none.len();
        assert!(
            extra <= 10,
            "{label} cost {extra} requests over a tick with no context call: {:#?}",
            requests
        );
    }

    for (label, requests) in [("one add", &one_add), ("ten adds", &ten_adds)] {
        let put = |rest: &str| {
            requests
                .iter()
                .filter(|r| r.starts_with("PUT ") && r.ends_with(rest))
                .count()
        };
        assert_eq!(put("/ctx/manifest.json"), 1, "{label}: {:#?}", requests);
        assert_eq!(put("/version.json"), 1, "{label}: {:#?}", requests);
        assert_eq!(put("/batch-open.json"), 1, "{label}: {:#?}", requests);
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.starts_with("DELETE ") && r.ends_with("/batch-open.json"))
                .count(),
            1,
            "{label}: {:#?}",
            requests
        );
    }
    // The flush writes in an order a stop between any two leaves readable:
    // content, the manifest naming it, the state file naming both, the
    // version, and last the marker that says a batch is open.
    let at = |pred: &dyn Fn(&String) -> bool| {
        one_add
            .iter()
            .position(pred)
            .unwrap_or_else(|| panic!("missing from {:#?}", one_add))
    };
    let content = at(&|r| r.starts_with("PUT ") && r.ends_with("/ctx/key-0.md"));
    let manifest = at(&|r| r.starts_with("PUT ") && r.ends_with("/ctx/manifest.json"));
    let version = at(&|r| r.starts_with("PUT ") && r.ends_with("/version.json"));
    let closed = at(&|r| r.starts_with("DELETE ") && r.ends_with("/batch-open.json"));
    let state = one_add[manifest..version]
        .iter()
        .position(|r| r.starts_with("PUT ") && r.ends_with(".state.jsonl"));
    assert!(
        content < manifest && state.is_some() && version < closed,
        "flush out of order: {:#?}",
        one_add
    );

    // A removal costs its flush at most one DELETE, of an object S3 answers
    // for whether or not it is there.
    assert!(
        one_remove
            .iter()
            .filter(|r| r.starts_with("DELETE ") && r.contains("/ctx/"))
            .count()
            <= 1,
        "{:#?}",
        one_remove
    );
}

/// The coordinator's reconcile step that found koto#376 made eighteen koto
/// calls in one action. Against a bucket answering each request a quarter
/// of a second later, an action making eighteen context calls now finishes
/// inside the cap.
///
/// The request count is the check that catches a regression: at about seven
/// sequential requests a call, the eighteen calls made some 126, and the
/// batch brings the whole tick to about 40. The times follow from the count
/// (each request waits the quarter second), and a host busy with the rest of
/// the suite adds to them, so they are held only to the cap itself.
#[test]
fn eighteen_context_calls_finish_well_inside_the_action_cap() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    let mut lines = vec!["set -e".to_string()];
    for i in 0..7 {
        lines.push(format!("koto context remove {NAME} stale-{i}.md"));
    }
    for i in 0..9 {
        lines.push(format!(
            "printf 'value {i}' | koto context add {NAME} key-{i}.md"
        ));
    }
    lines.push(format!("koto context get {NAME} key-0.md > /dev/null"));
    lines.push(format!("koto context exists {NAME} key-8.md"));
    h.init(&lines.join("\n"));

    s3.set_latency(Duration::from_millis(250));
    let mut requests = Vec::new();
    let mut out = None;
    let started = Instant::now();
    requests.extend(requests_during(&s3, || out = Some(h.next())));
    let took = started.elapsed();
    s3.set_latency(Duration::ZERO);
    let out = out.unwrap();
    eprintln!(
        "18 context calls: whole tick {:?}, {} requests, state {}",
        took,
        requests.len(),
        out.json()["state"]
    );
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());

    // The action's own run time, as the tick recorded it.
    let state = std::fs::read_to_string(h.session_dir().join(format!("koto-{}.state.jsonl", NAME)))
        .unwrap();
    let action_ms = state
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|e| e["type"] == "default_action_executed")
        .and_then(|e| e["payload"]["duration_ms"].as_u64())
        .expect("the tick recorded the action's duration");
    eprintln!(
        "18 context calls: action {} ms, whole tick {:?}, {} requests",
        action_ms,
        took,
        requests.len()
    );
    // Fewer than three requests a call, for the whole tick. The old cost,
    // about seven sequential requests a call, is more than twice this.
    assert!(
        requests.len() < 3 * 18,
        "18 context calls made {} requests: {:#?}",
        requests.len(),
        requests
    );
    assert!(
        Duration::from_millis(action_ms) < ACTION_CAP,
        "the action took {} ms, past the {:?} cap",
        action_ms,
        ACTION_CAP
    );
    assert!(
        took < ACTION_CAP,
        "the tick took {:?}, flush included, past the {:?} cap",
        took,
        ACTION_CAP
    );
    let keys = assert_remote_consistent(&s3, &h);
    assert_eq!(keys.len(), 9, "{:?}", keys);
}

/// The batch is flushed before `koto next` returns, so another host's
/// import, after the tick, carries every key the action wrote and none it
/// removed.
#[test]
fn an_import_sees_every_key_written_inside_an_action() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&format!(
        "set -e\nprintf one | koto context add {NAME} one.md\nprintf two | koto context add {NAME} \
         two.md\nkoto context remove {NAME} before.md"
    ));
    assert!(a.add("before.md", b"old").ok());
    assert!(a.add("kept.md", b"kept").ok());
    let out = a.next();
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());

    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let out = b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    assert!(out.ok(), "import: {}", out.describe());
    assert_eq!(out.json()["keys"], 3, "{}", out.describe());
    for (key, want) in [("one.md", "one"), ("two.md", "two"), ("kept.md", "kept")] {
        let out = b.koto(&["context", "get", NAME, key]);
        assert!(out.ok(), "get {key}: {}", out.describe());
        assert_eq!(out.stdout, want);
    }
    assert_eq!(
        b.koto(&["context", "exists", NAME, "before.md"]).code,
        Some(1)
    );
}

/// A tick killed in the middle of its action never flushes. The bucket
/// keeps the copy from before the batch, whole; the batch-open marker makes
/// an import refuse rather than carry that copy without the batch's writes;
/// and the next koto command on the source's host pushes the batch, after
/// which the import carries every key.
#[test]
fn a_tick_killed_mid_batch_leaves_the_bucket_consistent_and_an_import_refuses() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&format!(
        "printf one | koto context add {NAME} one.md\nprintf two | koto context add {NAME} \
         two.md\nkoto context remove {NAME} base.md\nkill -9 $PPID"
    ));
    assert!(a.add("base.md", b"base").ok());
    let out = a.next();
    assert_eq!(
        out.code,
        None,
        "the tick should have been killed: {}",
        out.describe()
    );

    // The bucket still reads as it did before the action.
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["base.md".to_string()]);
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());

    // An import from another host refuses, and leaves the source unmarked.
    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let import = || b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    let out = import();
    assert_eq!(out.code, Some(2), "{}", out.describe());
    assert_eq!(
        out.json()["error"]["code"],
        "import_source_unpushed",
        "{}",
        out.describe()
    );
    // It names a command that pushes the writes; a read wouldn't.
    let message = out.json()["error"]["message"].to_string();
    assert!(
        message.contains(&format!("run `koto session flush {NAME}`"))
            && !message.contains("koto status"),
        "{message}"
    );
    assert!(s3.object(&a.key("migrated.json")).is_none());

    // A writing koto command on the source's host pushes the batch; a
    // read such as `koto status` pushes nothing.
    let out = a.koto(&["session", "flush", NAME]);
    assert!(out.ok(), "flush: {}", out.describe());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    assert!(s3.object(&a.key("batch-open.json")).is_none());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["one.md".to_string(), "two.md".to_string()]);

    let out = import();
    assert!(out.ok(), "import: {}", out.describe());
    for (key, want) in [("one.md", "one"), ("two.md", "two")] {
        let out = b.koto(&["context", "get", NAME, key]);
        assert!(out.ok(), "get {key}: {}", out.describe());
        assert_eq!(out.stdout, want);
    }
}

/// A session imported elsewhere while its tick's action runs: the next
/// context call refuses as it always has, and the flush refuses too, so
/// nothing the batch held reaches the source's copy after the marker.
#[test]
fn a_migrated_source_still_refuses_inside_an_action() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&format!(
        "set -e\nprintf one | koto context add {NAME} one.md\nprintf two | koto context add {NAME} \
         two.md"
    ));
    assert!(a.add("base.md", b"base").ok());
    // The marker lands while the batch's first write checks the version.
    s3.put_after(
        "GET",
        &a.key("version.json"),
        &a.key("migrated.json"),
        br#"{"target":{"prefix":"elsewhere","session":"batch","workspace":"/elsewhere"}}"#,
    );
    let out = a.next();
    assert_ne!(out.json()["state"], "wait", "{}", out.describe());
    assert!(
        out.stdout
            .contains("session_migrated: session 'batch' was migrated to 'batch' in /elsewhere"),
        "the second add should have refused: {}",
        out.describe()
    );
    assert!(s3.object(&a.key("ctx/one.md")).is_none());
    assert!(s3.object(&a.key("ctx/two.md")).is_none());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["base.md".to_string()]);
}

/// A version conflict is a hard error whether it is there when the batch
/// opens (the first write refuses) or appears while the batch is open (the
/// flush refuses, leaves the bucket alone, and the next write outside the
/// tick refuses).
#[test]
fn a_version_conflict_is_still_a_hard_error() {
    let other = br#"{"version":9,"last_sync_base":9,"machine_id":"otherhost"}"#;

    // There before the batch: this host has an unpushed change and the
    // remote moved past its base.
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&format!(
        "set -e\nprintf one | koto context add {NAME} one.md"
    ));
    assert!(a.add("base.md", b"base").ok());
    let version_path = a.session_dir().join("version.json");
    let mut local: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&version_path).unwrap()).unwrap();
    local["version"] = serde_json::json!(local["version"].as_u64().unwrap() + 1);
    std::fs::write(&version_path, local.to_string()).unwrap();
    s3.put(&a.key("version.json"), other);
    let out = a.next();
    assert_ne!(out.json()["state"], "wait", "{}", out.describe());
    assert_eq!(out.code, Some(3), "{}", out.describe());
    assert_eq!(out.json()["code"], "session_conflict", "{}", out.describe());
    assert!(s3.object(&a.key("ctx/one.md")).is_none());
    assert!(s3.object(&a.key("batch-open.json")).is_none());

    // Appearing mid-batch: another host pushes after the batch opened.
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&format!(
        "set -e\nprintf one | koto context add {NAME} one.md"
    ));
    assert!(a.add("base.md", b"base").ok());
    s3.put_after("GET", &a.key("version.json"), &a.key("version.json"), other);
    let out = a.next();
    assert_eq!(out.code, Some(3), "{}", out.describe());
    assert_eq!(out.json()["code"], "session_conflict", "{}", out.describe());
    assert!(s3.object(&a.key("ctx/one.md")).is_none());
    assert_eq!(s3.object(&a.key("version.json")).unwrap(), other);
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    let out = a.add("later.md", b"later");
    assert!(!out.ok(), "{}", out.describe());
    assert_eq!(out.json()["code"], "session_conflict", "{}", out.describe());
    assert_eq!(out.json()["applied"], false, "{}", out.describe());
}

/// A session that has never pushed a `version.json` is asked about it with
/// a listing, not a GET: a GET of a missing object is a 404, which rust-s3
/// retries after a one-second sleep.
#[test]
fn a_missing_version_file_costs_no_404() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    assert!(s3.object(&h.key("version.json")).is_none());
    let mut out = None;
    let requests = requests_during(&s3, || out = Some(h.add("first.md", b"first")));
    let out = out.unwrap();
    assert!(out.ok(), "add: {}", out.describe());
    let version = h.key("version.json");
    assert!(
        requests.contains(&format!("LIST {}", version)),
        "{:#?}",
        requests
    );
    assert!(
        !requests.contains(&format!("GET {}", version)),
        "{:#?}",
        requests
    );
    assert!(s3.object(&version).is_some());
}

/// The local backend has no batch: an action's context calls write the
/// store directly and leave no journal behind.
#[test]
fn the_local_backend_keeps_no_batch() {
    let dir = tempfile::TempDir::new().unwrap();
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(
        ws.join(TEMPLATE_FILE),
        template(&format!(
            "set -e\nprintf one | koto context add {NAME} one.md\nkoto context remove {NAME} \
             gone.md"
        )),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let o = koto_command::koto()
            .env_clear()
            .current_dir(&ws)
            .env("PATH", format!("{}:{}", koto_dir().display(), SYSTEM_PATH))
            .env("HOME", &home)
            .args(args)
            .output()
            .unwrap();
        Host::out(o)
    };
    assert!(run(&["init", NAME, "--template", TEMPLATE_FILE]).ok());
    let out = run(&["next", NAME]);
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());
    let session = home.join(".koto").join("sessions").join(NAME);
    assert_eq!(
        std::fs::read(session.join("ctx").join("one.md")).unwrap(),
        b"one"
    );
    assert!(!session.join("cloud-batch.jsonl").exists());
    assert!(!session.join("cloud-batch.lock").exists());
}

/// Poll `ready` until it holds, for at most `limit`.
fn wait_for(limit: Duration, what: &str, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kill `pid`, a process this test's own action started, and wait until it
/// is gone.
fn kill_and_reap(pid: libc::pid_t) {
    // SAFETY: plain syscalls on one pid, read from the action's pid file.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    wait_for(Duration::from_secs(10), "the killed write to exit", || {
        // A zombie still answers; the action's shell reaps it.
        unsafe { libc::kill(pid, 0) != 0 }
    });
}

/// An action whose one context write runs in the background, with its PID
/// in `pid_file`, so the test can stop it part way.
fn background_write(pid_file: &Path) -> String {
    format!(
        "printf one > one.txt\nkoto context add {NAME} one.md < one.txt &\necho $! > {}\nwait",
        pid_file.display()
    )
}

/// A `koto context` call killed after the batch-open marker reached the
/// bucket and before its journal was opened used to leave the marker with
/// nothing on its host that would push or close it, and every import
/// refused until some later batch came along (koto#381). The call now
/// writes an opening file before the marker, and the next koto command on
/// that host clears both, so the import goes through, without the write
/// that never happened.
#[test]
fn a_write_killed_between_marker_and_journal_is_cleared_by_the_next_command() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    let pid_file = a.ws.join("write.pid");
    a.init(&background_write(&pid_file));
    assert!(a.add("base.md", b"base").ok());

    // The write stops with the marker stored and its reply held back.
    let marker = a.key("batch-open.json");
    s3.hold("PUT", &marker, Duration::from_secs(120));
    let mut tick = a
        .std_cmd(&["next", NAME])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(Duration::from_secs(60), "the marker PUT", || {
        s3.object(&marker).is_some()
            && std::fs::read_to_string(&pid_file).is_ok_and(|p| p.ends_with('\n'))
    });
    let write: libc::pid_t = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The tick first, so its exit flush can't run; then the write.
    tick.kill().unwrap();
    tick.wait().unwrap();
    kill_and_reap(write);

    assert!(s3.object(&marker).is_some());
    assert!(a.session_dir().join("cloud-batch.opening").exists());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let import = || b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    let out = import();
    assert_eq!(
        out.json()["error"]["code"],
        "import_source_unpushed",
        "{}",
        out.describe()
    );

    let out = a.koto(&["session", "flush", NAME]);
    assert!(out.ok(), "flush: {}", out.describe());
    assert!(s3.object(&marker).is_none());
    assert!(!a.session_dir().join("cloud-batch.opening").exists());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["base.md".to_string()]);

    let out = import();
    assert!(out.ok(), "import: {}", out.describe());
    let out = b.koto(&["context", "get", NAME, "base.md"]);
    assert_eq!(out.stdout, "base", "{}", out.describe());
    assert_eq!(b.koto(&["context", "exists", NAME, "one.md"]).code, Some(1));
}

/// The clearing waits on the batch lock, which a live process opening the
/// batch holds: a command run while the write still waits on its marker
/// PUT leaves the marker to it, and the batch it opens is flushed whole,
/// its content before the marker's DELETE.
#[test]
fn a_batch_a_live_write_is_opening_is_left_to_it() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    let pid_file = a.ws.join("write.pid");
    a.init(&background_write(&pid_file));
    assert!(a.add("base.md", b"base").ok());

    let marker = a.key("batch-open.json");
    // Long enough for `koto session flush` to start and reach the lock while the
    // write still waits; the test waits it out either way.
    s3.hold("PUT", &marker, Duration::from_secs(5));
    let tick = a
        .std_cmd(&["next", NAME])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(Duration::from_secs(60), "the marker PUT", || {
        s3.object(&marker).is_some()
    });
    s3.clear_requests();
    let out = a.koto(&["session", "flush", NAME]);
    assert!(out.ok(), "flush: {}", out.describe());
    // The flush waited on the lock for the write and then flushed (or
    // waited for the tick's flush): a flush that cleared the marker without
    // waiting would return while the write was still held.
    assert!(
        s3.object(&a.key("ctx/one.md")).is_some(),
        "the flush returned before the write it should have waited for"
    );
    let out = Host::out(tick.wait_with_output().unwrap());
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());

    let requests: Vec<String> = s3.requests().iter().map(describe).collect();
    let content = requests
        .iter()
        .position(|r| r.starts_with("PUT ") && r.ends_with("/ctx/one.md"))
        .unwrap_or_else(|| panic!("the write was never pushed: {:#?}", requests));
    let first_delete = requests
        .iter()
        .position(|r| r == &format!("DELETE {}", marker))
        .unwrap_or_else(|| panic!("the marker was never deleted: {:#?}", requests));
    assert!(
        content < first_delete,
        "the marker went before the write it marks: {:#?}",
        requests
    );
    assert!(s3.object(&marker).is_none());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["base.md".to_string(), "one.md".to_string()]);
}

/// A batch whose first write couldn't save its version increment still
/// counts as a change on this host: when another host pushes while the
/// batch is open, the flush refuses with the conflict and leaves the bucket
/// alone, instead of reading the remote as newer and writing over it
/// (koto#381).
#[test]
fn a_failed_first_version_save_still_flushes_into_a_conflict() {
    let other = br#"{"version":9,"last_sync_base":9,"machine_id":"otherhost"}"#;
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    let version_path = a.session_dir().join("version.json");
    // The version record is replaced by rename, so a read-only file no
    // longer fails its save: the debug build's fault seam does.
    a.init(&format!(
        "set -e\nprintf one | KOTO_TEST_VERSION_SAVE_FAULT=1 koto context add {NAME} one.md"
    ));
    assert!(a.add("base.md", b"base").ok());
    let before = std::fs::read(&version_path).unwrap();

    // Another host pushes right after the batch's first write checked.
    s3.put_after("GET", &a.key("version.json"), &a.key("version.json"), other);
    let out = a.next();
    assert_eq!(out.code, Some(3), "{}", out.describe());
    assert_eq!(out.json()["code"], "session_conflict", "{}", out.describe());
    // The first write's save did fail: the local version never moved.
    assert_eq!(std::fs::read(&version_path).unwrap(), before);
    assert!(s3.object(&a.key("ctx/one.md")).is_none());
    assert_eq!(s3.object(&a.key("version.json")).unwrap(), other);
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());
}

// ---------------------------------------------------------------------------
// Write windows (koto#443): the same batch, opened by a caller outside a tick
// ---------------------------------------------------------------------------

/// The variable that opens a write window on the session it names.
const WINDOW_ENV: &str = "KOTO_WRITE_WINDOW";

impl Host {
    /// `koto` with `args`, run inside a write window on the session.
    fn in_window(&self, args: &[&str]) -> Out {
        let mut cmd = self.std_cmd(args);
        cmd.env(WINDOW_ENV, NAME);
        Self::out(cmd.output().unwrap())
    }

    /// `koto context add` inside a write window on the session.
    fn add_in_window(&self, key: &str, content: &[u8]) -> Out {
        let mut cmd = self.std_cmd(&["context", "add", NAME, key]);
        cmd.env(WINDOW_ENV, NAME);
        Self::out(
            Command::from_std(cmd)
                .write_stdin(content.to_vec())
                .output()
                .unwrap(),
        )
    }

    /// `koto session flush`, closing the window. Run with the variable
    /// still set, as a caller closing its own window would.
    fn flush(&self) -> Out {
        self.in_window(&["session", "flush", NAME])
    }

    /// A shell running `script` inside a write window, with this host's
    /// koto settings and nothing else inherited.
    fn shell_in_window(&self, script: &str) -> Out {
        let koto = self.std_cmd(&[]);
        let mut sh = std::process::Command::new("sh");
        sh.env_clear().current_dir(&self.ws);
        for (name, value) in koto.get_envs() {
            if let Some(value) = value {
                sh.env(name, value);
            }
        }
        sh.env(WINDOW_ENV, NAME).arg("-c").arg(script);
        Self::out(sh.output().unwrap())
    }
}

/// How many of `requests` are a PUT of an object whose key ends in `rest`.
fn puts(requests: &[String], rest: &str) -> usize {
    requests
        .iter()
        .filter(|r| r.starts_with("PUT ") && r.ends_with(rest))
        .count()
}

/// N key writes outside a tick push the state file N times. The same N
/// writes in one write window, each its own process, push nothing but the
/// batch-open marker while the window is open, and closing it pushes the
/// state file once, with one manifest and one `version.json`.
#[test]
fn n_writes_in_a_window_push_the_state_file_once_against_n_times_without_it() {
    const N: usize = 6;
    let s3 = FakeS3::start(BUCKET);

    let plain = Host::new(&s3);
    plain.init(&script(0, 0));
    let without = requests_during(&s3, || {
        for i in 0..N {
            let out = plain.add(&format!("key-{i}.md"), format!("value {i}").as_bytes());
            assert!(out.ok(), "add: {}", out.describe());
        }
    });
    assert_eq!(puts(&without, ".state.jsonl"), N, "{:#?}", without);

    let windowed = Host::new(&s3);
    windowed.init(&script(0, 0));
    let writes = requests_during(&s3, || {
        for i in 0..N {
            let out =
                windowed.add_in_window(&format!("key-{i}.md"), format!("value {i}").as_bytes());
            assert!(out.ok(), "add in window: {}", out.describe());
        }
    });
    for rest in [".state.jsonl", "/ctx/manifest.json", "/version.json", ".md"] {
        assert_eq!(puts(&writes, rest), 0, "{rest}: {:#?}", writes);
    }
    assert_eq!(puts(&writes, "/batch-open.json"), 1, "{:#?}", writes);

    let mut out = None;
    let close = requests_during(&s3, || out = Some(windowed.flush()));
    let out = out.unwrap();
    assert!(out.ok(), "flush: {}", out.describe());
    assert_eq!(out.json()["flushed"], true, "{}", out.describe());
    assert_eq!(puts(&close, ".state.jsonl"), 1, "{:#?}", close);
    assert_eq!(puts(&close, "/ctx/manifest.json"), 1, "{:#?}", close);
    assert_eq!(puts(&close, "/version.json"), 1, "{:#?}", close);
    assert_eq!(
        close
            .iter()
            .filter(|r| r.starts_with("DELETE ") && r.ends_with("/batch-open.json"))
            .count(),
        1,
        "{:#?}",
        close
    );
    assert_eq!(assert_remote_consistent(&s3, &windowed).len(), N);
    assert_eq!(assert_remote_consistent(&s3, &plain).len(), N);
}

/// While a window is open the bucket keeps the copy from before it, whole,
/// beside `batch-open.json`, so an import from another host refuses. A read
/// inside the window answers from the window's writes and pushes nothing.
/// Closing it pushes every write, after which the import carries them.
#[test]
fn an_open_window_marks_the_bucket_and_an_import_refuses_until_it_closes() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&script(0, 0));
    assert!(a.add("base.md", b"base").ok());
    let out = a.add_in_window("one.md", b"one");
    assert!(out.ok(), "add in window: {}", out.describe());
    let out = a.in_window(&["context", "remove", NAME, "base.md"]);
    assert!(out.ok(), "remove in window: {}", out.describe());
    let out = a.add_in_window("two.md", b"two");
    assert!(out.ok(), "add in window: {}", out.describe());

    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["base.md".to_string()]);
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());

    let out = a.in_window(&["context", "get", NAME, "one.md"]);
    assert!(out.ok(), "get in window: {}", out.describe());
    assert_eq!(out.stdout, "one");
    assert!(s3.object(&a.key("batch-open.json")).is_some());

    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let import = || b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    let out = import();
    assert_eq!(out.code, Some(2), "{}", out.describe());
    assert_eq!(
        out.json()["error"]["code"],
        "import_source_unpushed",
        "{}",
        out.describe()
    );

    let out = a.flush();
    assert!(out.ok(), "flush: {}", out.describe());
    assert_eq!(out.json()["flushed"], true, "{}", out.describe());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    assert!(s3.object(&a.key("batch-open.json")).is_none());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["one.md".to_string(), "two.md".to_string()]);
    let out = a.flush();
    assert_eq!(out.json()["flushed"], false, "{}", out.describe());

    let out = import();
    assert!(out.ok(), "import: {}", out.describe());
    for (key, want) in [("one.md", "one"), ("two.md", "two")] {
        let out = b.koto(&["context", "get", NAME, key]);
        assert!(out.ok(), "get {key}: {}", out.describe());
        assert_eq!(out.stdout, want);
    }
}

/// A caller killed with its window open never closes it. The variable dies
/// with the caller, so the next koto command on the session on its host,
/// run without it, pushes what the window held, as it does a killed tick's
/// batch.
#[test]
fn a_window_its_killed_caller_left_open_is_flushed_by_the_next_command() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init(&script(0, 0));
    let out = a.shell_in_window(&format!(
        "printf one | koto context add {NAME} one.md\nprintf two | koto context add {NAME} \
         two.md\nkill -9 $$\nkoto session flush {NAME}"
    ));
    assert_eq!(
        out.code,
        None,
        "the caller should have been killed: {}",
        out.describe()
    );
    assert!(assert_remote_consistent(&s3, &a).is_empty());
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());

    let out = a.koto(&["session", "flush", NAME]);
    assert!(out.ok(), "flush: {}", out.describe());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    assert!(s3.object(&a.key("batch-open.json")).is_none());
    let keys = assert_remote_consistent(&s3, &a);
    assert_eq!(keys, vec!["one.md".to_string(), "two.md".to_string()]);
}

// ---------------------------------------------------------------------------
// The tick's own writes (koto#548): the tick's event appends, header rewrites
// and context assignments join the same batch, and it pushes once.
// ---------------------------------------------------------------------------

/// A workflow that runs `actions` in order, one state each as its default
/// action, and then waits for evidence.
fn chain_template(actions: &[&str]) -> String {
    let mut states = String::new();
    let mut sections = String::new();
    for (i, action) in actions.iter().enumerate() {
        let next = if i + 1 < actions.len() {
            format!("s{}", i + 1)
        } else {
            "wait".to_string()
        };
        let body: String = action.lines().map(|l| format!("        {}\n", l)).collect();
        states.push_str(&format!(
            "  s{i}:\n    default_action:\n      command: |\n{body}    transitions:\n      - \
             target: {next}\n"
        ));
        sections.push_str(&format!("## s{i}\n\nStep {i}.\n\n"));
    }
    format!(
        r#"---
name: chain
version: "1.0"
initial_state: s0
states:
{states}  wait:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

{sections}## wait

Wait.

## done

Done.
"#
    )
}

/// A workflow whose `ask` state copies three evidence fields into context
/// on its way to `wait`.
const ASSIGN_TEMPLATE: &str = r#"---
name: assign
version: "1.0"
initial_state: ask
states:
  ask:
    accepts:
      decision:
        type: enum
        values: [ok]
        required: true
      detail:
        type: string
        required: true
    transitions:
      - target: wait
        when:
          decision: ok
        context_assignments:
          topic: "topic ${evidence.detail}"
          source: "source ${evidence.detail}"
          report: "report ${evidence.detail}"
  wait:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## ask

Ask.

## wait

Wait.

## done

Done.
"#;

impl Host {
    /// Init the session on the workflow `text`.
    fn init_template(&self, text: &str) {
        std::fs::write(self.ws.join(TEMPLATE_FILE), text).unwrap();
        let out = self.koto(&["init", NAME, "--template", TEMPLATE_FILE]);
        assert!(out.ok(), "init: {}", out.describe());
    }

    fn state_path(&self) -> PathBuf {
        self.session_dir()
            .join(format!("koto-{}.state.jsonl", NAME))
    }

    fn state_key(&self) -> String {
        self.key(&format!("koto-{}.state.jsonl", NAME))
    }

    /// The number of events in this host's copy of the session's log.
    fn local_events(&self) -> usize {
        std::fs::read_to_string(self.state_path())
            .unwrap()
            .lines()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .count()
    }
}

/// How many of `requests` are a DELETE of an object whose key ends in `rest`.
fn deletes(requests: &[String], rest: &str) -> usize {
    requests
        .iter()
        .filter(|r| r.starts_with("DELETE ") && r.ends_with(rest))
        .count()
}

/// A tick that runs through N states with actions appends several events
/// per state. Each append used to push the whole state file, so the tick
/// pushed it once per event; now the appends wait in the tick's batch and
/// the tick pushes the state file once, in one flush, before it returns.
#[test]
fn a_tick_through_n_states_pushes_the_state_file_once_against_once_per_event_without_it() {
    const N: usize = 5;
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init_template(&chain_template(&["true"; N]));
    let before = h.local_events();

    let mut out = None;
    let requests = requests_during(&s3, || out = Some(h.next()));
    let out = out.unwrap();
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());

    let appended = h.local_events() - before;
    assert!(
        appended >= N,
        "the tick appended {appended} events through {N} states"
    );
    assert_eq!(puts(&requests, ".state.jsonl"), 1, "{:#?}", requests);
    assert_eq!(puts(&requests, "/version.json"), 1, "{:#?}", requests);
    assert_eq!(puts(&requests, "/batch-open.json"), 1, "{:#?}", requests);
    assert_eq!(deletes(&requests, "/batch-open.json"), 1, "{:#?}", requests);
    assert_eq!(
        s3.object(&h.state_key()).unwrap(),
        std::fs::read(h.state_path()).unwrap(),
        "the bucket holds every event the tick appended"
    );
    assert!(!h.session_dir().join("cloud-batch.jsonl").exists());
}

/// Evidence a tick copies into context costs no request when it is written:
/// each key goes up once, in the tick's flush, beside one manifest, one
/// state file and one `version.json`. Each one used to cost its own version
/// check and its own key, manifest and version PUTs.
#[test]
fn evidence_a_tick_copies_into_context_waits_for_the_flush() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init_template(ASSIGN_TEMPLATE);

    let mut out = None;
    let requests = requests_during(&s3, || {
        out = Some(h.koto(&[
            "next",
            NAME,
            "--with-data",
            r#"{"decision":"ok","detail":"d"}"#,
        ]))
    });
    let out = out.unwrap();
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());

    for key in ["topic", "source", "report"] {
        assert_eq!(
            puts(&requests, &format!("/ctx/{key}")),
            1,
            "{:#?}",
            requests
        );
    }
    assert_eq!(puts(&requests, "/ctx/manifest.json"), 1, "{:#?}", requests);
    assert_eq!(puts(&requests, ".state.jsonl"), 1, "{:#?}", requests);
    assert_eq!(puts(&requests, "/version.json"), 1, "{:#?}", requests);

    // Until the flush, the only object written is the batch-open marker; the
    // flush then writes the keys, the manifest naming them, the state file
    // and the version, in that order.
    let first_key = requests
        .iter()
        .position(|r| r.starts_with("PUT ") && r.contains("/ctx/"))
        .unwrap_or_else(|| panic!("no key PUT in {:#?}", requests));
    for r in &requests[..first_key] {
        assert!(
            !r.starts_with("PUT ") || r.ends_with("/batch-open.json"),
            "{r} went up before the flush: {:#?}",
            requests
        );
    }
    let at = |rest: &str| {
        requests
            .iter()
            .position(|r| r.starts_with("PUT ") && r.ends_with(rest))
            .unwrap()
    };
    let last_key = ["topic", "source", "report"]
        .iter()
        .map(|k| at(&format!("/ctx/{k}")))
        .max()
        .unwrap();
    assert!(
        last_key < at("/ctx/manifest.json")
            && at("/ctx/manifest.json") < at(".state.jsonl")
            && at(".state.jsonl") < at("/version.json"),
        "flush out of order: {:#?}",
        requests
    );
    let mut keys = assert_remote_consistent(&s3, &h);
    keys.sort();
    assert_eq!(keys, vec!["report", "source", "topic"]);
    let got = h.koto(&["context", "get", NAME, "topic"]);
    assert_eq!(got.stdout, "topic d", "{}", got.describe());
}

/// A tick killed after it appended its own events, before its flush, leaves
/// them in its batch: the bucket keeps the copy from before the tick beside
/// `batch-open.json`, an import from another host refuses, and the next
/// koto command on the session on the tick's host pushes the tick's events.
#[test]
fn a_tick_killed_after_its_own_appends_leaves_them_for_the_next_command() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init_template(&chain_template(&["true", "kill -9 $PPID"]));
    let bucket_before = s3.object(&a.state_key()).unwrap();

    let out = a.next();
    assert_eq!(
        out.code,
        None,
        "the tick should have been killed: {}",
        out.describe()
    );
    let local = std::fs::read_to_string(a.state_path()).unwrap();
    assert!(
        local.contains("\"to\":\"s1\""),
        "the tick appended its move to s1 before it was killed: {local}"
    );
    assert_eq!(
        s3.object(&a.state_key()).unwrap(),
        bucket_before,
        "the tick's appends waited in its batch"
    );
    assert!(s3.object(&a.key("batch-open.json")).is_some());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());

    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let import = || b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    let out = import();
    assert_eq!(out.code, Some(2), "{}", out.describe());
    assert_eq!(
        out.json()["error"]["code"],
        "import_source_unpushed",
        "{}",
        out.describe()
    );

    // A read pushes nothing; the flush pushes the killed tick's appends.
    let out = a.koto(&["status", NAME]);
    assert!(out.ok(), "status: {}", out.describe());
    assert_eq!(out.json()["current_state"], "s1", "{}", out.describe());
    assert!(a.session_dir().join("cloud-batch.jsonl").exists());
    let out = a.koto(&["session", "flush", NAME]);
    assert!(out.ok(), "flush: {}", out.describe());
    assert!(!a.session_dir().join("cloud-batch.jsonl").exists());
    assert!(s3.object(&a.key("batch-open.json")).is_none());
    assert_eq!(
        s3.object(&a.state_key()).unwrap(),
        std::fs::read(a.state_path()).unwrap(),
        "the next command pushed the tick's appends"
    );
    assert_remote_consistent(&s3, &a);

    let out = import();
    assert!(out.ok(), "import: {}", out.describe());
}

/// A read of the session during a tick sees the tick's own appends. While
/// the tick runs, its appends wait in its batch and the bucket's copy lacks
/// them. A command of the tick reads this host's copy, which holds them. A
/// flush on the same host outside the tick pushes the batch (a read alone
/// pushes nothing), so the bucket holds them from then on. The tick then goes on
/// from where it was and pushes the rest once, before it returns.
#[test]
fn a_read_during_a_tick_sees_the_ticks_own_appends() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    let dir = h.ws.join("mid-tick");
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| dir.join(name).display().to_string();
    let wait_file = |name: &str| {
        format!(
            "i=0\nwhile [ ! -f {f} ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done",
            f = file(name)
        )
    };
    let reads = format!(
        "set -e\nkoto status {NAME} > {inside}\ntouch {before}\n{go1}\nKOTO_TICK_SESSION= koto \
         session flush {NAME} > /dev/null\nKOTO_TICK_SESSION= koto status {NAME} > {outside}\ntouch {after}\n{go2}",
        inside = file("inside.json"),
        before = file("before"),
        go1 = wait_file("go1"),
        outside = file("outside.json"),
        after = file("after"),
        go2 = wait_file("go2"),
    );
    h.init_template(&chain_template(&["true", &reads]));
    let has_s1 = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains("\"to\":\"s1\"");

    s3.clear_requests();
    let tick = h
        .std_cmd(&["next", NAME])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Duration::from_secs(30);

    // The tick has moved to s1 and its command is running: the bucket's copy
    // still lacks the move, and the command read it from this host's copy.
    wait_for(limit, "the action's first read", || {
        dir.join("before").exists()
    });
    assert!(
        has_s1(&std::fs::read(h.state_path()).unwrap()),
        "the local copy holds the tick's move to s1"
    );
    assert!(
        !has_s1(&s3.object(&h.state_key()).unwrap()),
        "the tick's appends wait in its batch until something reads the bucket"
    );
    let inside: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("inside.json")).unwrap()).unwrap();
    assert_eq!(inside["current_state"], "s1", "{inside}");

    // A flush outside the tick on the same host pushes the batch: the read
    // after it sees the move, and so does the bucket.
    std::fs::write(dir.join("go1"), "").unwrap();
    wait_for(limit, "the read outside the tick", || {
        dir.join("after").exists()
    });
    let outside: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("outside.json")).unwrap()).unwrap();
    assert_eq!(outside["current_state"], "s1", "{outside}");
    assert!(
        has_s1(&s3.object(&h.state_key()).unwrap()),
        "the flush outside the tick pushed the tick's appends first"
    );
    assert!(!h.session_dir().join("cloud-batch.jsonl").exists());

    std::fs::write(dir.join("go2"), "").unwrap();
    let out = Host::out(tick.wait_with_output().unwrap());
    assert!(out.ok(), "next: {}", out.describe());
    assert_eq!(out.json()["state"], "wait", "{}", out.describe());
    let requests: Vec<String> = s3.requests().iter().map(describe).collect();
    // One push of the state file by the flush, one by the tick's own.
    assert_eq!(puts(&requests, ".state.jsonl"), 2, "{:#?}", requests);
    assert_eq!(
        s3.object(&h.state_key()).unwrap(),
        std::fs::read(h.state_path()).unwrap(),
        "the tick pushed the rest of its appends"
    );
    assert!(!h.session_dir().join("cloud-batch.jsonl").exists());
    assert!(s3.object(&h.key("batch-open.json")).is_none());
}

// ---------------------------------------------------------------------------
// A failed context upload (koto#646): a context write whose object upload
// fails doesn't leave the key in the bucket manifest.
// ---------------------------------------------------------------------------

/// A `koto context add` whose object PUT fails on every attempt used to warn
/// and exit 0, leaving the key in the local manifest, so the next push of
/// any other key uploaded a bucket manifest naming an object the bucket
/// never stored. The add now fails naming the key, and no bucket manifest
/// names a key whose object the bucket lacks.
#[test]
fn a_failed_context_upload_stays_out_of_the_bucket_manifest() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    // Every PUT of a.md's object fails, so no retry can land it.
    s3.fail("PUT", &h.key("ctx/a.md"), 500);
    let failed = h.add("a.md", b"alpha");
    s3.clear_faults();

    let out = h.add("b.md", b"beta");
    assert!(out.ok(), "add b.md: {}", out.describe());

    // Checked first: on a build with the orphan, b.md's push uploads a
    // manifest naming a.md, whose object never went up.
    let manifest: serde_json::Value = s3
        .object(&h.key("ctx/manifest.json"))
        .map(|b| serde_json::from_slice(&b).expect("the bucket manifest parses"))
        .unwrap_or_else(|| serde_json::json!({"keys": {}}));
    let named = manifest["keys"].as_object().cloned().unwrap_or_default();
    for key in named.keys() {
        assert!(
            s3.object(&h.key(&format!("ctx/{key}"))).is_some(),
            "the bucket manifest names {key}, which the bucket lacks"
        );
    }
    assert!(
        named.contains_key("b.md"),
        "the bucket manifest lacks b.md: {manifest}"
    );

    // The failed add said so, naming the key.
    assert!(
        !failed.ok(),
        "the add whose upload failed exited 0: {}",
        failed.describe()
    );
    assert!(
        failed.stderr.contains("a.md") || failed.stdout.contains("a.md"),
        "the failed add doesn't name a.md: {}",
        failed.describe()
    );
    assert_remote_consistent(&s3, &h);
}

/// The bucket manifest's keys, after checking that each has its object in
/// the bucket: no manifest koto uploads names an object the bucket lacks.
fn assert_bucket_manifest_names_only_present_objects(s3: &FakeS3, h: &Host) -> Vec<String> {
    let manifest: serde_json::Value = s3
        .object(&h.key("ctx/manifest.json"))
        .map(|b| serde_json::from_slice(&b).expect("the bucket manifest parses"))
        .unwrap_or_else(|| serde_json::json!({"keys": {}}));
    let named: Vec<String> = manifest["keys"]
        .as_object()
        .map(|keys| keys.keys().cloned().collect())
        .unwrap_or_default();
    for key in &named {
        assert!(
            s3.object(&h.key(&format!("ctx/{key}"))).is_some(),
            "the bucket manifest names {key}, but the bucket lacks its object (get-object \
             would answer NoSuchKey)"
        );
    }
    named
}

/// The keys this host's owed record lists for the session.
fn owed_keys(h: &Host) -> Vec<String> {
    match std::fs::read(h.session_dir().join("cloud-ctx-owed.json")) {
        Ok(bytes) => {
            let owed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            owed["keys"]
                .as_object()
                .map(|keys| keys.keys().cloned().collect())
                .unwrap_or_default()
        }
        Err(_) => Vec::new(),
    }
}

/// Whether a `push_owed` object's `owed` list names context key `key`.
fn owes_key(json: &serde_json::Value, key: &str) -> bool {
    json["owed"].as_array().is_some_and(|owed| {
        owed.iter()
            .any(|o| o["object"] == "context" && o["key"] == key)
    })
}

/// The failed add exits 3 with `push_owed` naming the key, a later add
/// pushes the owed key first and changes nothing while it still can't go
/// up, and once it can the owed object goes up before the manifest names it.
#[test]
fn a_failed_context_upload_fails_the_add_and_goes_up_with_the_next_push() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    s3.fail("PUT", &h.key("ctx/a.md"), 500);
    let failed = h.add("a.md", b"alpha");
    assert_eq!(failed.code, Some(3), "{}", failed.describe());
    assert_eq!(failed.json()["code"], "push_owed", "{}", failed.describe());
    assert_eq!(failed.json()["applied"], true, "{}", failed.describe());
    assert!(owes_key(&failed.json(), "a.md"), "{}", failed.describe());
    assert_eq!(owed_keys(&h), ["a.md"]);

    // A's object still can't go up: B's add settles A first, fails, and
    // writes nothing.
    let out = h.add("b.md", b"beta");
    assert_eq!(out.code, Some(3), "add b.md: {}", out.describe());
    assert_eq!(out.json()["applied"], false, "{}", out.describe());
    assert!(owes_key(&out.json(), "a.md"), "{}", out.describe());
    assert!(s3.object(&h.key("ctx/b.md")).is_none());
    assert_eq!(owed_keys(&h), ["a.md"]);

    s3.clear_faults();
    let out = h.add("c.md", b"gamma");
    assert!(out.ok(), "add c.md: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md", "c.md"]);
    assert_eq!(
        s3.object(&h.key("ctx/a.md")).as_deref(),
        Some(&b"alpha"[..])
    );
    assert!(owed_keys(&h).is_empty());
    assert!(!h.session_dir().join("cloud-ctx-owed.json").exists());
}

/// An upload that fails on koto's first ask lands on its retry: the add
/// exits 0 and owes nothing.
#[test]
fn a_context_upload_that_fails_once_lands_on_the_retry() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    // One koto ask is two requests: rust-s3 retries a failed one once.
    s3.fail_times("PUT", &h.key("ctx/a.md"), 500, 2);
    let out = h.add("a.md", b"alpha");
    assert!(out.ok(), "add a.md: {}", out.describe());
    assert_eq!(
        s3.object(&h.key("ctx/a.md")).as_deref(),
        Some(&b"alpha"[..])
    );
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md"]);
    assert!(owed_keys(&h).is_empty());
}

/// An upload the bucket stored but answered with a failure is confirmed by
/// reading the object back: the add exits 0 and the manifest names it.
#[test]
fn a_context_upload_whose_reply_was_lost_is_confirmed_by_reading_it_back() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    let object = h.key("ctx/a.md");
    s3.fail_after_storing(&object, 500);
    let mut out = None;
    let requests = requests_during(&s3, || out = Some(h.add("a.md", b"alpha")));
    let out = out.unwrap();
    s3.clear_faults();
    assert!(out.ok(), "add a.md: {}", out.describe());

    let last_put = requests
        .iter()
        .rposition(|r| *r == format!("PUT {object}"))
        .expect("the add PUT a.md's object");
    let after: Vec<&String> = requests[last_put..].iter().collect();
    assert!(
        after.contains(&&format!("LIST {object}")) && after.contains(&&format!("GET {object}")),
        "the add reads a.md back after its PUTs: {requests:?}"
    );
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md"]);
    assert!(owed_keys(&h).is_empty());
}

/// A window's flush leaves a key owed from an earlier failed add out of the
/// manifest it uploads while that key's object still can't go up, and the
/// next push uploads it.
#[test]
fn a_window_flush_leaves_an_owed_key_out_of_the_bucket_manifest() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    s3.fail("PUT", &h.key("ctx/a.md"), 500);
    let failed = h.add("a.md", b"alpha");
    assert!(!failed.ok(), "{}", failed.describe());

    let out = h.add_in_window("b.md", b"beta");
    assert!(out.ok(), "add b.md in window: {}", out.describe());
    // The flush pushes the window, then fails while A is still owed.
    let out = h.flush();
    assert_eq!(out.code, Some(3), "flush: {}", out.describe());
    assert_eq!(out.json()["code"], "push_owed", "{}", out.describe());
    assert!(owes_key(&out.json(), "a.md"), "{}", out.describe());
    assert_eq!(
        assert_bucket_manifest_names_only_present_objects(&s3, &h),
        ["b.md"]
    );
    assert_remote_consistent(&s3, &h);
    assert_eq!(owed_keys(&h), ["a.md"]);

    s3.clear_faults();
    let out = h.add("c.md", b"gamma");
    assert!(out.ok(), "add c.md: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md", "b.md", "c.md"]);
    assert!(owed_keys(&h).is_empty());
}

/// The bucket's log never names a key whose object can't go up yet, also
/// when the key was added offline and a window's flush is the first push
/// after it: with a key of its own in the window, and with only events.
#[test]
fn a_window_flush_holds_the_log_back_while_an_older_key_is_still_owed() {
    for with_a_key in [true, false] {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3);
        h.init("true");
        std::fs::write(h.ws.join("a.txt"), "alpha").unwrap();
        let add = ["--offline", "context", "add", NAME, "a.md", "--from-file"];
        let out = h.koto(&[&add[..], &["a.txt"]].concat());
        assert!(out.ok(), "add a.md offline: {}", out.describe());

        s3.fail("PUT", &h.key("ctx/a.md"), 500);
        let out = if with_a_key {
            h.add_in_window("b.md", b"beta")
        } else {
            h.in_window(&["next", NAME])
        };
        assert!(out.ok(), "write in the window: {}", out.describe());
        let log = h.key(&format!("koto-{NAME}.state.jsonl"));
        let before = s3.object(&log);
        let out = h.flush();
        assert_eq!(out.code, Some(3), "flush: {}", out.describe());
        assert_eq!(out.json()["code"], "push_owed", "{}", out.describe());
        assert!(owes_key(&out.json(), "a.md"), "{}", out.describe());
        assert_remote_consistent(&s3, &h);
        assert_eq!(s3.object(&log), before, "the log waits for a.md");

        s3.clear_faults();
        let out = h.flush();
        assert!(out.ok(), "flush again: {}", out.describe());
        let keys = assert_remote_consistent(&s3, &h);
        assert!(keys.contains(&"a.md".to_string()), "{keys:?}");
        assert_eq!(keys.contains(&"b.md".to_string()), with_a_key, "{keys:?}");
        let sent = s3.object(&log).unwrap();
        let kept = h.session_dir().join(format!("koto-{NAME}.state.jsonl"));
        assert_eq!(sent, std::fs::read(kept).unwrap());
    }
}

/// A key the bucket refuses for good doesn't hold a session up for ever:
/// removing it here, or adding content the bucket takes, lets the next flush
/// finish, and the later events reach the bucket. Until then the flush names
/// the key. A writing command outside a window settles what is owed first
/// and stops there, so either way goes through `--offline` or a window.
#[test]
fn a_key_the_bucket_refuses_for_good_can_be_removed_or_replaced() {
    for remove in [true, false] {
        for offline in [true, false] {
            let case = format!("remove {remove}, offline {offline}");
            let s3 = FakeS3::start(BUCKET);
            let h = Host::new(&s3);
            h.init("true");
            s3.fail("PUT", &h.key("ctx/a.md"), 413);
            let out = h.add("a.md", b"alpha");
            assert_eq!(out.code, Some(3), "{case}: {}", out.describe());
            let out = h.add_in_window("b.md", b"beta");
            assert!(out.ok(), "{case}: {}", out.describe());
            let out = h.flush();
            assert_eq!(out.code, Some(3), "{case}: {}", out.describe());
            assert!(out.stderr.contains("'a.md'"), "{case}: {}", out.describe());
            assert!(owes_key(&out.json(), "a.md"), "{case}: {}", out.describe());

            for args in [
                &["context", "remove", NAME, "a.md"][..],
                &["context", "add", NAME, "a.md", "--from-file", "a.txt"],
            ] {
                std::fs::write(h.ws.join("a.txt"), "small").unwrap();
                let out = h.koto(args);
                assert_eq!(out.code, Some(3), "{case}: {}", out.describe());
                assert_eq!(out.json()["applied"], false, "{case}: {}", out.describe());
                assert!(out.stderr.contains("'a.md'"), "{case}: {}", out.describe());
            }

            std::fs::write(h.ws.join("a.txt"), "small").unwrap();
            let mut args = if remove {
                vec!["context", "remove", NAME, "a.md"]
            } else {
                vec!["context", "add", NAME, "a.md", "--from-file", "a.txt"]
            };
            let out = if offline {
                args.insert(0, "--offline");
                h.koto(&args)
            } else {
                h.in_window(&args)
            };
            assert!(out.ok(), "{case}: {}", out.describe());
            // The bucket takes the new content; the old is never sent again.
            if !remove {
                s3.clear_faults();
            }
            let out = h.flush();
            assert!(out.ok(), "{case}: {}", out.describe());
            assert!(owed_keys(&h).is_empty(), "{case}");
            let keys = assert_remote_consistent(&s3, &h);
            let want: &[&str] = if remove { &["b.md"] } else { &["a.md", "b.md"] };
            assert_eq!(keys, want, "{case}");
            let state = format!("koto-{NAME}.state.jsonl");
            assert_eq!(
                s3.object(&h.key(&state)),
                std::fs::read(h.session_dir().join(&state)).ok(),
                "{case}: the bucket has the whole log"
            );
        }
    }
}

/// The way out for a key whose content the bucket never takes, without
/// `--offline`: a remove, or an add with other content, in a write window,
/// and the window's flush. It works for a key that never reached the bucket
/// and for one the bucket has with older content, while the bucket goes on
/// refusing the content that got stuck.
#[test]
fn a_window_gets_a_key_the_bucket_never_takes_out_of_the_way() {
    for older in [false, true] {
        for remove in [true, false] {
            let case = format!("older content {older}, remove {remove}");
            let s3 = FakeS3::start(BUCKET);
            let h = Host::new(&s3);
            h.init("true");
            assert!(h.add("b.md", b"beta").ok(), "{case}");
            if older {
                assert!(h.add("a.md", b"older").ok(), "{case}");
            }
            let object = h.key("ctx/a.md");
            s3.refuse_content(&object, b"stuck", 413);
            let out = h.add("a.md", b"stuck");
            assert_eq!(out.code, Some(3), "{case}: {}", out.describe());
            let out = h.flush();
            assert_eq!(out.code, Some(3), "{case}: {}", out.describe());

            // This host has the only copy of the content; it can be saved
            // first.
            let out = h.koto(&["context", "get", NAME, "a.md", "--to-file", "saved.txt"]);
            assert!(out.ok(), "{case}: {}", out.describe());
            let saved = std::fs::read(h.ws.join("saved.txt")).unwrap();
            assert_eq!(saved, b"stuck", "{case}");

            let out = if remove {
                h.in_window(&["context", "remove", NAME, "a.md"])
            } else {
                h.add_in_window("a.md", b"small")
            };
            assert!(out.ok(), "{case}: {}", out.describe());
            let out = h.flush();
            assert!(out.ok(), "{case}: {}", out.describe());

            let (want, content): (&[&str], _) = if remove {
                (&["b.md"], None)
            } else {
                (&["a.md", "b.md"], Some(b"small".to_vec()))
            };
            assert_eq!(assert_remote_consistent(&s3, &h), want, "{case}");
            assert_eq!(s3.object(&object), content, "{case}");
            let (sent, kept) = logs_of(&s3, &h, NAME);
            assert_eq!(sent, kept, "{case}: the bucket has the whole log");
            assert_eq!(owed_classes(&h), "", "{case}: nothing is owed");
            assert!(owed_keys(&h).is_empty(), "{case}");
            assert!(s3.object(&h.key("batch-open.json")).is_none(), "{case}");
            // The session takes plain writes again, with nothing cleared in
            // the bucket.
            let out = h.add("c.md", b"gamma");
            assert!(out.ok(), "{case}: {}", out.describe());
        }
    }
}

/// A window key whose own upload fails fails the flush, and the bucket's
/// manifest doesn't name it; the next flush pushes it.
#[test]
fn a_window_key_whose_upload_fails_fails_the_flush_and_stays_out_of_the_manifest() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    let out = h.add_in_window("d.md", b"delta");
    assert!(out.ok(), "add d.md in window: {}", out.describe());
    s3.fail("PUT", &h.key("ctx/d.md"), 500);
    let out = h.flush();
    assert!(!out.ok(), "the flush must fail: {}", out.describe());
    assert!(
        !assert_bucket_manifest_names_only_present_objects(&s3, &h).contains(&"d.md".to_string())
    );

    s3.clear_faults();
    let out = h.flush();
    assert!(out.ok(), "flush: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["d.md"]);
}

/// `koto session resolve --keep local` fails naming a key whose object it
/// couldn't put back, and the manifest it uploads leaves that key out; run
/// again once the bucket answers, it puts the key back.
#[test]
fn resolve_keep_local_reports_a_key_that_does_not_go_up() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");

    let out = h.add("a.md", b"alpha");
    assert!(out.ok(), "add a.md: {}", out.describe());
    let out = h.add("b.md", b"beta");
    assert!(out.ok(), "add b.md: {}", out.describe());
    s3.remove(&h.key("ctx/a.md"));
    s3.fail("PUT", &h.key("ctx/a.md"), 500);

    let out = h.koto(&["session", "resolve", NAME, "--keep", "local"]);
    assert!(!out.ok(), "resolve must fail: {}", out.describe());
    assert!(
        out.stdout.contains("a.md") || out.stderr.contains("a.md"),
        "the failure names a.md: {}",
        out.describe()
    );
    assert_eq!(
        assert_bucket_manifest_names_only_present_objects(&s3, &h),
        ["b.md"]
    );
    assert_eq!(owed_keys(&h), ["a.md"]);

    s3.clear_faults();
    let out = h.koto(&["session", "resolve", NAME, "--keep", "local"]);
    assert!(out.ok(), "resolve: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md", "b.md"]);
    assert_eq!(
        s3.object(&h.key("ctx/a.md")).as_deref(),
        Some(&b"alpha"[..])
    );
    assert!(owed_keys(&h).is_empty());
}

/// The keys `cloud-ctx-synced.json` records as synced for the session.
fn synced_keys(h: &Host) -> Vec<String> {
    let Ok(bytes) = std::fs::read(h.session_dir().join("cloud-ctx-synced.json")) else {
        return Vec::new();
    };
    let synced: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    synced["keys"]
        .as_object()
        .map(|keys| keys.keys().cloned().collect())
        .unwrap_or_default()
}

/// The keys the bucket's manifest of the session lists.
fn bucket_manifest_keys(s3: &FakeS3, h: &Host) -> Vec<String> {
    s3.object(&h.key("ctx/manifest.json"))
        .map(|b| serde_json::from_slice::<serde_json::Value>(&b).unwrap())
        .and_then(|m| m["keys"].as_object().map(|k| k.keys().cloned().collect()))
        .unwrap_or_default()
}

/// koto#838, the lost write. A context add uploads its key and a manifest
/// naming it, and records the key as synced once its own manifest PUT
/// returns. Another writer's manifest, built before the key existed, lands
/// after that PUT: the bucket's manifest no longer names the key, yet
/// `cloud-ctx-synced.json` lists it, and no later state sync puts it back.
/// The sequence is the one the issue's timestamps show: a manifest without
/// the key, the key written, then the synced record naming it.
///
/// Red until the add records a key as synced only once the bucket's
/// manifest lists it, and a later sync puts back a key the manifest lacks.
#[test]
fn a_manifest_overwritten_after_an_add_does_not_leave_the_key_recorded_as_synced() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    let out = h.add("base.md", b"base");
    assert!(out.ok(), "add base.md: {}", out.describe());
    let manifest_key = h.key("ctx/manifest.json");
    let stale = s3
        .object(&manifest_key)
        .expect("the first add put a manifest in the bucket");

    // The racing writer's manifest, which lacks late.md, lands right after
    // the add's own manifest PUT.
    s3.put_after("PUT", &manifest_key, &manifest_key, &stale);
    let out = h.add("late.md", b"late");
    assert!(out.ok(), "add late.md: {}", out.describe());
    assert!(s3.object(&h.key("ctx/late.md")).is_some());

    let synced = synced_keys(&h);
    let listed = bucket_manifest_keys(&s3, &h);
    assert!(
        !synced.contains(&"late.md".to_string()) || listed.contains(&"late.md".to_string()),
        "cloud-ctx-synced.json lists late.md, which the bucket's manifest lacks: synced \
         {synced:?}, manifest {listed:?}"
    );

    // The next state sync puts the key back in the manifest, and leaves the
    // synced record and the manifest naming the same keys.
    let out = h.next();
    assert!(out.ok(), "next: {}", out.describe());
    let listed = bucket_manifest_keys(&s3, &h);
    assert!(
        listed.contains(&"late.md".to_string()),
        "a later sync left late.md out of the bucket's manifest: {listed:?}"
    );
    let mut synced = synced_keys(&h);
    synced.sort();
    let mut listed = listed;
    listed.sort();
    assert_eq!(synced, listed, "the synced record and the manifest differ");
    assert_remote_consistent(&s3, &h);
}

/// The `manifest_etag` the session's stamp (`cloud-sync.json`) records.
fn stamp_manifest_etag(h: &Host) -> Option<String> {
    let bytes = std::fs::read(h.session_dir().join("cloud-sync.json")).ok()?;
    let stamp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    stamp["manifest_etag"].as_str().map(str::to_string)
}

/// koto#838: once a manifest exists, the stamp's `manifest_etag` holds the
/// ETag of the manifest last written and read back, never `null`.
#[test]
fn a_context_add_records_the_bucket_manifests_etag() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    let manifest_key = h.key("ctx/manifest.json");
    for key in ["first.md", "second.md"] {
        let out = h.add(key, key.as_bytes());
        assert!(out.ok(), "add {key}: {}", out.describe());
        assert_eq!(
            stamp_manifest_etag(&h),
            s3.etag_of(&manifest_key),
            "after adding {key}, the stamp's manifest_etag is the bucket manifest's"
        );
    }
    let out = h.next();
    assert!(out.ok(), "next: {}", out.describe());
    assert!(s3.etag_of(&manifest_key).is_some());
    assert_eq!(
        stamp_manifest_etag(&h),
        s3.etag_of(&manifest_key),
        "after the next sync, the stamp's manifest_etag is the bucket manifest's"
    );
}

/// koto#838, the read side. An import reads the source from the bucket
/// alone. When the bucket's manifest lacks a key the bucket's state log
/// records as added, a copy made from it would come up without the key and
/// say nothing, so the import fails naming the key instead.
#[test]
fn an_import_whose_source_manifest_lacks_a_key_the_log_adds_fails_naming_it() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    a.init("true");
    let out = a.add("base.md", b"base");
    assert!(out.ok(), "add base.md: {}", out.describe());
    let manifest_key = a.key("ctx/manifest.json");
    let stale = s3
        .object(&manifest_key)
        .expect("the first add put a manifest in the bucket");
    let out = a.add("late.md", b"late");
    assert!(out.ok(), "add late.md: {}", out.describe());
    let out = a.koto(&["status", NAME]);
    assert!(out.ok(), "status: {}", out.describe());
    let log = String::from_utf8(s3.object(&a.state_key()).unwrap()).unwrap();
    assert!(
        log.contains("\"late.md\""),
        "the bucket's state log records late.md as added: {log}"
    );

    // Another writer's manifest, built before late.md existed, replaces the
    // bucket's.
    s3.put(&manifest_key, &stale);

    let b = Host::new(&s3);
    let ws = a.ws.to_string_lossy().into_owned();
    let out = b.koto(&["session", "import", NAME, "--from", &ws, "--trust-template"]);
    assert_eq!(out.code, Some(1), "{}", out.describe());
    let error = &out.json()["error"];
    assert_eq!(
        error["code"],
        "import_source_unreadable",
        "{}",
        out.describe()
    );
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("late.md"),
        "the refusal names the missing key: {}",
        out.describe()
    );
    assert!(
        !message.contains("base.md"),
        "the refusal names only the missing key: {}",
        out.describe()
    );
}

/// Fail the PUT of `object` of `session`, make `add`, and check that the add
/// is stored here and owed.
fn refused_add(s3: &FakeS3, h: &Host, session: &str, object: &str, key: &str) {
    let refused = format!("{}/{}/{}", h.prefix(), session, object);
    s3.fail("PUT", &refused, 500);
    let out = Host::out(
        h.cmd(&["context", "add", session, key])
            .write_stdin("stuck")
            .output()
            .unwrap(),
    );
    assert_eq!(out.code, Some(3), "add {key}: {}", out.describe());
    assert_eq!(out.json()["applied"], true, "{}", out.describe());
}

/// The log of `session` in the bucket, and on this host.
fn logs_of(s3: &FakeS3, h: &Host, session: &str) -> (String, String) {
    let file = format!("koto-{session}.state.jsonl");
    let sent = s3
        .object(&format!("{}/{}/{}", h.prefix(), session, file))
        .unwrap();
    let kept = h.home.join(".koto/sessions").join(session).join(file);
    (
        String::from_utf8(sent).unwrap(),
        std::fs::read_to_string(kept).unwrap(),
    )
}

/// The add's object is up and the manifest that lists it was refused. A
/// window with only events doesn't send the log past that manifest either,
/// and stays open until its flush can.
#[test]
fn a_window_flush_holds_the_log_back_while_the_manifest_is_refused() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    refused_add(&s3, &h, NAME, "ctx/manifest.json", "a.md");
    let out = h.in_window(&["next", NAME]);
    assert!(out.ok(), "next in the window: {}", out.describe());

    let out = h.flush();
    assert_eq!(out.code, Some(3), "flush: {}", out.describe());
    assert_eq!(out.json()["code"], "push_owed", "{}", out.describe());
    let (sent, _) = logs_of(&s3, &h, NAME);
    assert!(!sent.contains("a.md"), "the log went first: {sent}");
    assert!(
        s3.object(&h.key("batch-open.json")).is_some(),
        "the batch stays open"
    );

    s3.clear_faults();
    let out = h.flush();
    assert!(out.ok(), "flush again: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["a.md"]);
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert_eq!(sent, kept);
    assert!(s3.object(&h.key("batch-open.json")).is_none());
}

/// A read of one session is recorded in the reader's own anchor. A key that
/// is stuck there neither keeps the value from the reader nor lets the
/// anchor's log go up without it.
#[test]
fn a_read_recorded_in_an_anchor_with_a_stuck_key_prints_and_sends_no_log() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    for harness in ["H", "R"] {
        let out = h.koto(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            harness,
            "--source",
            "startup",
        ]);
        assert!(out.ok(), "open {harness}: {}", out.describe());
    }
    std::fs::write(h.ws.join(TEMPLATE_FILE), template("true")).unwrap();
    let mut init = h.std_cmd(&["init", NAME, "--template", TEMPLATE_FILE]);
    init.env("KOTO_ANCHOR", "anchor-H");
    let out = Host::out(init.output().unwrap());
    assert!(out.ok(), "init: {}", out.describe());
    let out = h.add("note", b"the value");
    assert!(out.ok(), "add note: {}", out.describe());

    refused_add(&s3, &h, "anchor-R", "ctx/k.md", "k.md");
    let mut get = h.std_cmd(&["context", "get", NAME, "note"]);
    get.env("KOTO_ANCHOR", "anchor-R");
    let out = Host::out(get.output().unwrap());
    assert!(out.ok(), "get: {}", out.describe());
    assert_eq!(out.stdout, "the value", "{}", out.describe());
    assert!(
        out.stderr.contains("k.md") && out.stderr.contains("koto session flush anchor-R"),
        "the warning names the key and the flush: {}",
        out.describe()
    );
    let (sent, kept) = logs_of(&s3, &h, "anchor-R");
    assert!(
        kept.contains("context_read"),
        "the read is recorded: {kept}"
    );
    assert!(!sent.contains("k.md"), "the log went first: {sent}");

    s3.clear_faults();
    let out = h.koto(&["session", "flush", "anchor-R"]);
    assert!(out.ok(), "flush: {}", out.describe());
    let (sent, kept) = logs_of(&s3, &h, "anchor-R");
    assert_eq!(sent, kept);
    assert!(sent.contains("k.md") && sent.contains("context_read"));
}

/// A child whose parent has a stuck key is made whole, here and in the
/// bucket. The parent's log, which records the child, doesn't go up ahead of
/// that key: `init` warns, and the parent's flush sends it once the key can
/// go up.
#[test]
fn a_child_of_a_parent_with_a_stuck_key_sends_no_parent_log() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    refused_add(&s3, &h, NAME, "ctx/k.md", "k.md");
    let out = h.koto(&["init", "kid", "--parent", NAME, "--template", TEMPLATE_FILE]);
    assert!(out.ok(), "init kid: {}", out.describe());
    assert!(
        out.stderr.contains("k.md") && out.stderr.contains(&format!("koto session flush {NAME}")),
        "the warning names the parent's key and flush: {}",
        out.describe()
    );
    let (sent, kept) = logs_of(&s3, &h, "kid");
    assert_eq!(sent, kept, "the child's own log is up");
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert!(kept.contains("\"kid\""), "the parent records it: {kept}");
    assert!(!sent.contains("k.md"), "the log went first: {sent}");

    s3.clear_faults();
    let out = h.flush();
    assert!(out.ok(), "flush: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["k.md"]);
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert_eq!(sent, kept);
    let out = h.koto(&["next", "kid"]);
    assert!(out.ok(), "next kid: {}", out.describe());
}

/// A key an open window still holds isn't stuck: a second command that
/// writes to the session sends the window whole, its own write too.
#[test]
fn a_second_writer_sends_an_open_window_s_key_with_its_own() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    let out = h.add_in_window("held.md", b"held");
    assert!(out.ok(), "add in the window: {}", out.describe());
    let out = h.add("other.md", b"other");
    assert!(out.ok(), "the second writer: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["held.md", "other.md"]);
    let out = h.add_in_window("later.md", b"later");
    assert!(out.ok(), "add in the window: {}", out.describe());
    let out = h.next();
    assert!(out.ok(), "next beside the window: {}", out.describe());
    let keys = assert_remote_consistent(&s3, &h);
    assert_eq!(keys, ["held.md", "later.md", "other.md"]);
    let out = h.flush();
    assert!(out.ok(), "flush: {}", out.describe());
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert_eq!(sent, kept);
}

/// A record of owed keys that doesn't parse while a window with only events
/// is open: the next command, a flush or a plain write, writes the record
/// anew before it flushes, and sends everything.
#[test]
fn a_damaged_owed_record_beside_an_open_window_is_repaired_by_the_next_command() {
    for with_flush in [true, false] {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3);
        h.init("true");
        let out = h.add("a.md", b"alpha");
        assert!(out.ok(), "add a.md: {}", out.describe());
        let record = h.session_dir().join("cloud-ctx-owed.json");
        std::fs::write(&record, "{\"keys\":").unwrap();
        // Whether this tick can send its own events isn't the question here.
        let tick = h.in_window(&["next", NAME]);

        let out = if with_flush { h.flush() } else { h.next() };
        let text = format!("after {}: {}", tick.describe(), out.describe());
        assert!(out.ok(), "{text}");
        assert!(!record.exists(), "nothing is owed any more: {text}");
        assert_eq!(assert_remote_consistent(&s3, &h), ["a.md"], "{text}");
        let (sent, kept) = logs_of(&s3, &h, NAME);
        assert_eq!(sent, kept, "{text}");
        assert!(s3.object(&h.key("batch-open.json")).is_none(), "{text}");
    }
}

/// What this host records as owed, by class name.
fn owed_classes(h: &Host) -> String {
    std::fs::read_to_string(h.session_dir().join("cloud-owed.json")).unwrap_or_default()
}

/// Drop the manifest from what this host records as owed, as a manifest does
/// that went up without the key and was confirmed.
fn manifest_confirmed_without_the_key(h: &Host) {
    let path = h.session_dir().join("cloud-owed.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let owed = record["owed"].as_object_mut().unwrap();
    assert!(owed.remove("context_manifest").is_some());
    std::fs::write(&path, record.to_string()).unwrap();
}

/// Lift the fault, flush, and check that the bucket holds every key, lists
/// it, and has the whole log.
fn flushed_whole(s3: &FakeS3, h: &Host, want: &[&str]) {
    s3.clear_faults();
    let out = h.flush();
    assert!(out.ok(), "flush: {}", out.describe());
    assert_eq!(assert_remote_consistent(s3, h), want, "{}", out.describe());
    let (sent, kept) = logs_of(s3, h, NAME);
    assert_eq!(sent, kept);
    assert_eq!(owed_classes(h), "", "nothing is owed any more");
}

/// `k.md` is in the bucket, and the same content added again is refused: the
/// bucket's log and manifest name the key, which this host owes.
fn a_refused_repeat(s3: &FakeS3) -> Host {
    let h = Host::new(s3);
    h.init("true");
    let out = h.add("k.md", b"stuck");
    assert!(out.ok(), "add: {}", out.describe());
    s3.fail("PUT", &h.key("ctx/k.md"), 403);
    let out = h.add("k.md", b"stuck");
    assert_eq!(out.code, Some(3), "{}", out.describe());
    h
}

/// A damaged record of owed keys makes every key owed. When one of them is
/// refused then, the flush that repaired the record doesn't settle on a
/// manifest without it, whether or not its window wrote a key, and whether
/// the record broke before the window or in it.
#[test]
fn a_repaired_owed_record_with_a_refused_key_gets_every_key_listed_again() {
    for (with_a_key, broken_first) in [(false, true), (false, false), (true, false)] {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3);
        h.init("true");
        for key in ["a.md", "b.md"] {
            let out = h.add(key, b"value");
            assert!(out.ok(), "add {key}: {}", out.describe());
        }
        let break_it = || {
            std::fs::write(h.session_dir().join("cloud-ctx-owed.json"), "{\"keys\":").unwrap();
            s3.fail("PUT", &h.key("ctx/a.md"), 403);
        };
        if broken_first {
            break_it();
        }
        let out = if with_a_key {
            h.add_in_window("c.md", b"value")
        } else {
            h.in_window(&["next", NAME])
        };
        if !broken_first {
            assert!(out.ok(), "in the window: {}", out.describe());
            break_it();
        }

        let out = h.flush();
        assert_eq!(out.code, Some(3), "flush: {}", out.describe());
        assert!(
            out.stdout.contains("context_manifest"),
            "the manifest is owed: {}",
            out.describe()
        );
        if with_a_key {
            flushed_whole(&s3, &h, &["a.md", "b.md", "c.md"]);
        } else {
            assert_eq!(assert_remote_consistent(&s3, &h), ["a.md", "b.md"]);
            assert!(owed_classes(&h).contains("context_manifest"));
            flushed_whole(&s3, &h, &["a.md", "b.md"]);
        }
    }
}

/// A child registered with a parent whose key is stuck sends neither the
/// parent's log nor a manifest without the key, which the bucket's log
/// already names. Both stay owed for the flush.
#[test]
fn a_child_of_a_parent_with_a_refused_repeat_leaves_the_key_listed() {
    let s3 = FakeS3::start(BUCKET);
    let h = a_refused_repeat(&s3);
    manifest_confirmed_without_the_key(&h);
    let out = h.koto(&["init", "kid", "--parent", NAME, "--template", TEMPLATE_FILE]);
    assert!(out.ok(), "init kid: {}", out.describe());
    assert_eq!(assert_remote_consistent(&s3, &h), ["k.md"]);
    let owed = owed_classes(&h);
    assert!(
        owed.contains("context_manifest") && owed.contains("state_log"),
        "both are owed after the stop: {owed}"
    );
    flushed_whole(&s3, &h, &["k.md"]);
}

/// A window with a key of its own sends a manifest without the stuck key.
/// That one doesn't settle the manifest: it's still owed, and the next flush
/// puts the key back in.
#[test]
fn a_window_s_manifest_without_a_refused_repeat_is_still_owed() {
    let s3 = FakeS3::start(BUCKET);
    let h = a_refused_repeat(&s3);
    let out = h.add_in_window("other.md", b"other");
    assert!(out.ok(), "add in the window: {}", out.describe());
    let out = h.flush();
    assert_eq!(out.code, Some(3), "flush: {}", out.describe());
    assert_eq!(bucket_manifest_keys(&s3, &h), ["other.md"]);
    assert!(
        out.stdout.contains("context_manifest"),
        "the manifest is owed: {}",
        out.describe()
    );
    flushed_whole(&s3, &h, &["k.md", "other.md"]);
}

/// A key that goes up after a manifest without it was confirmed is listed
/// again by the flush that sends it, although this host once recorded it
/// synced at the same hash.
#[test]
fn a_key_sent_after_a_confirmed_manifest_without_it_is_listed_again() {
    let s3 = FakeS3::start(BUCKET);
    let h = a_refused_repeat(&s3);
    s3.clear_faults();
    s3.put(&h.key("ctx/manifest.json"), b"{\"keys\":{}}");
    manifest_confirmed_without_the_key(&h);
    flushed_whole(&s3, &h, &["k.md"]);
}

/// Get `k.md`, which the bucket refuses, out of the way: the bucket takes it
/// after all, or it never does and the key is removed with `--offline`. The
/// flush then leaves nothing owed. `others` are the session's other keys.
fn unstick(s3: &FakeS3, h: &Host, for_good: bool, others: &[&str]) {
    if for_good {
        let out = h.flush();
        assert_eq!(out.code, Some(3), "flush: {}", out.describe());
        let out = h.koto(&["--offline", "context", "remove", NAME, "k.md"]);
        assert!(out.ok(), "remove: {}", out.describe());
        let out = h.flush();
        assert!(out.ok(), "flush: {}", out.describe());
        assert_eq!(assert_remote_consistent(s3, h), others);
        let (sent, kept) = logs_of(s3, h, NAME);
        assert_eq!(sent, kept);
    } else {
        flushed_whole(s3, h, &[others, &["k.md"]].concat());
    }
}

/// A finished session with a stuck key isn't moved aside: the log couldn't
/// go up under the new name. The refusal leaves the session, its key and the
/// bucket's log under the old name, and names the key, the session and its
/// flush. Once the key is up, or removed, the replace works.
#[test]
fn a_finished_session_with_a_stuck_key_is_replaced_after_its_flush() {
    for for_good in [false, true] {
        replace_after_a_stuck_key(for_good);
    }
}

fn replace_after_a_stuck_key(for_good: bool) {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    h.init("true");
    let out = h.next();
    assert!(out.ok(), "next: {}", out.describe());
    let go = r#"{"go":"go"}"#;
    let out = h.koto(&["next", NAME, "--no-cleanup", "--with-data", go]);
    assert_eq!(out.json()["state"], "done", "{}", out.describe());
    s3.fail("PUT", &h.key("ctx/k.md"), 403);
    let out = h.add("k.md", b"stuck");
    assert_eq!(out.code, Some(3), "{}", out.describe());

    let mut replace = vec!["init", NAME, "--template", TEMPLATE_FILE];
    replace.push("--replace-terminal");
    let out = h.koto(&replace);
    assert_eq!(out.code, Some(1), "{}", out.describe());
    assert_eq!(out.json()["code"], "replace_failed", "{}", out.describe());
    let named = format!("context key 'k.md' of session '{NAME}' is still owed");
    let flush = format!("run `koto session flush {NAME}`");
    assert!(
        out.stderr
            .lines()
            .any(|l| l.contains(&named) && l.contains(&flush)),
        "the key, its session and the flush are named: {}",
        out.describe()
    );
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert!(kept.contains("k.md") && !sent.contains("k.md"));
    assert_eq!(
        std::fs::read(h.session_dir().join("ctx/k.md")).unwrap(),
        b"stuck"
    );

    unstick(&s3, &h, for_good, &[]);
    let out = h.koto(&replace);
    assert!(out.ok(), "replace after the flush: {}", out.describe());
    assert_eq!(out.json()["outcome"], "replaced", "{}", out.describe());
}

const RETRY_CHILD: &str = r#"---
name: retry-child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      marker:
        type: enum
        required: true
        values: [done, fail]
    transitions:
      - target: done
        when:
          marker: done
      - target: failed
        when:
          marker: fail
  done:
    terminal: true
  failed:
    terminal: true
    failure: true
---

## work

Work.

## done

Done.

## failed

Failed.
"#;

const RETRY_PARENT: &str = r#"---
name: retry-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      finalize:
        type: enum
        required: false
        values: [yes]
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          finalize: yes
  summarize:
    terminal: true
---

## plan

Plan.

## summarize

Summarize.
"#;

/// In a write window, a child isn't retried while a key of its parent is
/// stuck. The answer names the key, the parent and the parent's flush. Each
/// try leaves two events in the parent's log; once the key is up, or
/// removed, one retry reruns the child, and the parent counts it once.
#[test]
fn a_child_s_retry_waits_for_its_parent_s_stuck_key() {
    for for_good in [false, true] {
        retry_after_a_stuck_key(for_good);
    }
}

fn retry_after_a_stuck_key(for_good: bool) {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3);
    std::fs::write(h.ws.join("child.md"), RETRY_CHILD).unwrap();
    std::fs::write(h.ws.join("parent.md"), RETRY_PARENT).unwrap();
    let kid = format!("{NAME}.A");
    let tick = |session: &str, evidence: &str| {
        let out = h.koto(&["next", session, "--no-cleanup", "--with-data", evidence]);
        assert!(out.ok(), "next {session}: {}", out.describe());
        out.json()
    };
    let out = h.koto(&["init", NAME, "--template", "parent.md"]);
    assert!(out.ok(), "init: {}", out.describe());
    tick(NAME, r#"{"tasks":[{"name":"A","waits_on":[],"vars":{}}]}"#);
    tick(&kid, r#"{"marker":"fail"}"#);
    let out = h.koto(&["next", NAME, "--no-cleanup"]);
    assert!(out.ok(), "next: {}", out.describe());
    s3.fail("PUT", &h.key("ctx/k.md"), 403);
    let out = h.add("k.md", b"stuck");
    assert_eq!(out.code, Some(3), "{}", out.describe());

    let retry = r#"{"retry_failed":{"children":["A"]}}"#;
    let child_log = || logs_of(&s3, &h, &kid).1;
    let before = (h.local_events(), child_log());
    for tries in 1..=2 {
        let out = h.in_window(&["next", NAME, "--no-cleanup", "--with-data", retry]);
        assert_eq!(out.code, Some(1), "{}", out.describe());
        let message = out.json()["batch"]["message"].to_string();
        assert!(
            message.contains(&format!(
                "session '{NAME}' still owes the bucket context key 'k.md': \
                 run `koto session flush {NAME}`"
            )),
            "the key, the parent and its flush are named: {}",
            out.describe()
        );
        assert_eq!(h.local_events(), before.0 + 2 * tries);
        assert_eq!(child_log(), before.1, "the child is left alone");
    }

    // koto's own key, written once every child has ended.
    unstick(&s3, &h, for_good, &["batch_final_view"]);
    let answer = tick(NAME, retry);
    assert_eq!(answer["retry_dispatched"].as_array().unwrap().len(), 1);
    assert_eq!(child_log().matches("\"type\":\"rewound\"").count(), 1);
    let gate = &answer["blocking_conditions"][0]["output"];
    assert_eq!((&gate["total"], &gate["pending"]), (&1.into(), &1.into()));

    tick(&kid, r#"{"marker":"done"}"#);
    let out = h.koto(&["next", NAME, "--no-cleanup"]);
    assert!(out.ok(), "next: {}", out.describe());
    let children = out.json()["scheduler"]["materialized_children"].clone();
    assert_eq!(children.as_array().unwrap().len(), 1, "{}", out.describe());
    assert_eq!(children[0]["outcome"], "success", "{}", out.describe());
    let (sent, kept) = logs_of(&s3, &h, NAME);
    assert_eq!(sent, kept);
}
