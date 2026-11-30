//! What a read costs on the cloud backend (koto#428).
//!
//! A read used to list the session's migration marker, fetch its whole state
//! file and its manifest, and push the whole state file back to log the
//! read: four sequential requests whatever had changed, so an action making
//! dozens of reads ran past its time limit on round trips alone. Now:
//!
//! - one listing of the session's prefix answers the marker and the ETags of
//!   the state file and the manifest, and nothing is fetched when they match
//!   what this host last pulled or pushed;
//! - inside a tick, a session the tick already checked costs no request;
//! - a read of a session by anything but its own tick is spooled beside it
//!   on this host, never pushed.
//!
//! Every test drives the koto binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`. Each simulated host is its own `HOME` and
//! workspace; another host's push is made straight into the bucket.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use fake_s3::FakeS3;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BUCKET: &str = "koto-reads";
const WORKER: &str = "worker";
const HUB: &str = "hub";
const TEMPLATE_FILE: &str = "flow.md";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// A workflow whose first state runs `script` as its default action and
/// then waits for evidence.
fn template(script: &str) -> String {
    let body: String = script.lines().map(|l| format!("        {}\n", l)).collect();
    format!(
        r#"---
name: flow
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

/// The remote prefix koto derives for a workspace.
fn prefix_of(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = std::fs::canonicalize(dir).unwrap();
    hex::encode(Sha256::digest(canonical.to_string_lossy().as_bytes()))[..16].to_string()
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

    fn describe(&self) -> String {
        format!(
            "exit {:?}; stdout: {}; stderr: {}",
            self.code,
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

/// One simulated host: its own `HOME` and template cache, a workspace, and
/// the backend it runs koto with.
struct Host {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    endpoint: String,
    cloud: bool,
}

impl Host {
    fn new(s3: &FakeS3, cloud: bool) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let ws = root.path().join("ws");
        Self::at(s3, cloud, root, ws)
    }

    fn at(s3: &FakeS3, cloud: bool, root: tempfile::TempDir, ws: PathBuf) -> Self {
        let mk = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        Host {
            home: mk(root.path().join("home")),
            cache: mk(root.path().join("cache")),
            ws: mk(ws),
            _root: root,
            endpoint: s3.endpoint(),
            cloud,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = koto_command::koto();
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{}", koto_dir().display(), SYSTEM_PATH))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .args(args);
        if self.cloud {
            cmd.env("KOTO_SESSION_BACKEND", "cloud")
                .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
                .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
                .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
                .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
                .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
                .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
                // Each process checks for itself, so a test's requests
                // are its own; the tests of the window set it themselves.
                .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        } else {
            cmd.env("KOTO_SESSION_BACKEND", "local");
        }
        cmd
    }

    fn koto(&self, args: &[&str]) -> Out {
        let o = self.cmd(args).output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.koto(args);
        assert!(out.ok(), "koto {:?}: {}", args, out.describe());
        out
    }

    /// Init `name` on a workflow whose action is `script`.
    fn init(&self, name: &str, script: &str) {
        let file = format!("{name}-{TEMPLATE_FILE}");
        std::fs::write(self.ws.join(&file), template(script)).unwrap();
        self.ok(&["init", name, "--template", &file]);
    }

    fn add(&self, name: &str, key: &str, content: &[u8]) {
        let out = self
            .cmd(&["context", "add", name, key])
            .write_stdin(content.to_vec())
            .output()
            .unwrap();
        assert!(out.status.success(), "context add: {:?}", out);
    }

    fn prefix(&self) -> String {
        prefix_of(&self.ws)
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.home.join(".koto").join("sessions").join(name)
    }
}

/// A recorded request as `METHOD key`, or `LIST prefix`, with the host's
/// prefix cut off.
fn describe(r: &fake_s3::Request, prefix: &str) -> String {
    let cut = |s: &str| {
        s.strip_prefix(&format!("{prefix}/"))
            .unwrap_or(s)
            .to_string()
    };
    match &r.list_prefix {
        Some(p) => format!("LIST {}", cut(p)),
        None => format!("{} {}", r.method, cut(&r.key)),
    }
}

/// The requests the bucket answered while `f` ran.
fn requests_during(s3: &FakeS3, prefix: &str, f: impl FnOnce()) -> Vec<String> {
    s3.clear_requests();
    f();
    s3.requests().iter().map(|r| describe(r, prefix)).collect()
}

/// A worker session holding `k.md`, read once so this host has stamped it.
fn worker_with_a_key(h: &Host) {
    h.init(WORKER, "true");
    h.add(WORKER, "k.md", b"the value");
    h.ok(&["context", "get", WORKER, "k.md"]);
}

/// A read whose local copy matches the bucket lists the session's prefix and
/// fetches nothing, and logs nothing into the session or the bucket.
#[test]
fn a_current_read_costs_one_listing() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let state = h
        .session_dir(WORKER)
        .join(format!("koto-{WORKER}.state.jsonl"));
    let before = std::fs::read(&state).unwrap();

    for args in [
        vec!["context", "get", WORKER, "k.md"],
        vec!["context", "exists", WORKER, "k.md"],
        vec!["context", "list", WORKER],
        vec!["status", WORKER],
    ] {
        let reqs = requests_during(&s3, &h.prefix(), || {
            h.ok(&args);
        });
        let worker_reqs: Vec<&String> = reqs.iter().filter(|r| r.contains(WORKER)).collect();
        assert_eq!(
            worker_reqs,
            vec![&format!("LIST {WORKER}/")],
            "koto {:?} made {:?}",
            args,
            reqs
        );
        assert!(
            !reqs.iter().any(|r| r.starts_with("PUT")),
            "koto {:?} wrote: {:?}",
            args,
            reqs
        );
    }
    assert_eq!(
        std::fs::read(&state).unwrap(),
        before,
        "a read wrote nothing into the session's log"
    );
}

/// Another host's write of `k.md` in `session`, made straight into the
/// bucket: the key's object and its manifest entry, as a push leaves them.
fn change_key_elsewhere(s3: &FakeS3, h: &Host, session: &str, value: &[u8]) {
    use sha2::{Digest, Sha256};
    let key = |rest: &str| format!("{}/{session}/{rest}", h.prefix());
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&s3.object(&key("ctx/manifest.json")).unwrap()).unwrap();
    manifest["keys"]["k.md"]["hash"] = hex::encode(Sha256::digest(value)).into();
    s3.put(&key("ctx/k.md"), value);
    s3.put(
        &key("ctx/manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );
}

/// A read after another host changed a key fetches the new manifest and the
/// key, and sees the new value.
#[test]
fn a_read_after_another_host_wrote_fetches_what_changed() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, true);
    worker_with_a_key(&a);
    change_key_elsewhere(&s3, &a, WORKER, b"changed elsewhere");

    let mut out = None;
    let reqs = requests_during(&s3, &a.prefix(), || {
        out = Some(a.ok(&["context", "get", WORKER, "k.md"]));
    });
    assert_eq!(out.unwrap().stdout, "changed elsewhere");
    for expected in [
        format!("LIST {WORKER}/"),
        format!("GET {WORKER}/ctx/manifest.json"),
        format!("GET {WORKER}/ctx/k.md"),
    ] {
        assert!(reqs.contains(&expected), "missing {expected}: {reqs:?}");
    }
    // The pull wrote this host's local store only. It is spooled beside the
    // read, as a `context_added` by `sync`, and neither logged into the
    // worker's state file nor pushed: a reader writes nothing under a
    // session it only read (koto#431).
    assert!(
        !reqs.iter().any(|r| r.starts_with("PUT")),
        "a read wrote to the bucket: {reqs:?}"
    );
    let state = std::fs::read_to_string(
        a.session_dir(WORKER)
            .join(format!("koto-{WORKER}.state.jsonl")),
    )
    .unwrap();
    assert!(
        !state
            .lines()
            .any(|l| l.contains("\"context_added\"") && l.contains("\"writer\":\"sync\"")),
        "the pull is not in the worker's log: {state}"
    );
    let spool = std::fs::read_to_string(a.session_dir(WORKER).join("context-reads.jsonl")).unwrap();
    assert!(
        spool.lines().any(|l| l.contains("\"context_added\"")
            && l.contains("\"k.md\"")
            && l.contains("\"sync\"")),
        "the pull is in the spool: {spool}"
    );

    // This host's copy is in step with the bucket afterwards: the next read
    // lists the session and downloads nothing.
    let mut out = None;
    let again = requests_during(&s3, &a.prefix(), || {
        out = Some(a.ok(&["context", "get", WORKER, "k.md"]));
    });
    assert_eq!(out.unwrap().stdout, "changed elsewhere");
    let worker_reqs: Vec<&String> = again.iter().filter(|r| r.contains(WORKER)).collect();
    assert_eq!(worker_reqs, vec![&format!("LIST {WORKER}/")], "{again:?}");
}

/// A session's own tick that reads a key another host changed still logs the
/// pull in the session's log, and the tick pushes it with the rest of what
/// it wrote: the session is the tick's to write.
#[test]
fn a_pull_by_the_sessions_own_tick_is_logged_and_pushed() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    h.init(
        WORKER,
        &format!("koto context get {WORKER} k.md > /dev/null"),
    );
    h.add(WORKER, "k.md", b"the value");
    change_key_elsewhere(&s3, &h, WORKER, b"changed elsewhere");

    h.ok(&["next", WORKER]);

    let remote = String::from_utf8(
        s3.object(&format!(
            "{}/{WORKER}/koto-{WORKER}.state.jsonl",
            h.prefix()
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(
        remote.lines().any(|l| l.contains("\"context_added\"")
            && l.contains("\"k.md\"")
            && l.contains("\"writer\":\"sync\"")),
        "the tick pushed its pull: {remote}"
    );
    let spool = std::fs::read_to_string(h.session_dir(WORKER).join("context-reads.jsonl"))
        .unwrap_or_default();
    assert!(
        !spool.contains("\"context_added\""),
        "the own tick's pull is not spooled: {spool}"
    );
}

/// A tick that pulls its session's state file, rather than finding it
/// current, still reads a manifest another host moved: the stamp the pull
/// writes carries the tick, and the tick's reads trust its manifest ETag
/// without asking the bucket, so an ETag the listing no longer shows must
/// not survive the pull.
#[test]
fn a_tick_that_pulls_its_state_reads_a_manifest_another_host_moved() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    h.init(
        WORKER,
        &format!("koto context get {WORKER} k.md > /dev/null"),
    );
    h.add(WORKER, "k.md", b"the value");
    change_key_elsewhere(&s3, &h, WORKER, b"changed elsewhere");
    // The stamp no longer names the bucket's state file, so the tick's check
    // fetches it instead of finding the local copy current.
    let stamp_path = h.session_dir(WORKER).join("cloud-sync.json");
    let mut stamp: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&stamp_path).unwrap()).unwrap();
    assert!(
        !stamp["manifest_etag"].is_null(),
        "the add recorded the manifest's ETag: {stamp}"
    );
    stamp["state_etag"] = "not-the-buckets".into();
    std::fs::write(&stamp_path, serde_json::to_vec(&stamp).unwrap()).unwrap();

    h.ok(&["next", WORKER]);

    let remote = String::from_utf8(
        s3.object(&format!(
            "{}/{WORKER}/koto-{WORKER}.state.jsonl",
            h.prefix()
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(
        remote.lines().any(|l| l.contains("\"context_added\"")
            && l.contains("\"k.md\"")
            && l.contains("\"writer\":\"sync\"")),
        "the tick read the moved manifest and pulled the key: {remote}"
    );
}

/// A read of a session by anything but its own tick is spooled beside it
/// on this host: never in its log, never in the bucket.
#[test]
fn a_read_of_another_session_is_spooled_and_never_pushed() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let remote_state = format!("{}/{WORKER}/koto-{WORKER}.state.jsonl", h.prefix());
    let before = s3.object(&remote_state).unwrap();

    h.ok(&["context", "get", WORKER, "k.md"]);

    let spool = std::fs::read_to_string(h.session_dir(WORKER).join("context-reads.jsonl")).unwrap();
    assert!(
        spool
            .lines()
            .any(|l| l.contains("\"context_read\"") && l.contains("\"k.md\"")),
        "the read is in the spool: {spool}"
    );
    assert_eq!(s3.object(&remote_state).unwrap(), before);
    assert!(s3
        .keys()
        .iter()
        .all(|k| !k.ends_with("context-reads.jsonl")));
}

/// The script of an action reading `k.md` from the worker `n` times.
fn reads_script(n: usize) -> String {
    let mut lines = vec!["set -e".to_string()];
    for _ in 0..n {
        lines.push(format!("koto context get {WORKER} k.md > /dev/null"));
    }
    lines.join("\n")
}

/// Inside a tick, reads of another session after the first make no request:
/// the tick checked it once.
#[test]
fn reads_of_another_session_in_a_tick_check_it_once() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    h.init(HUB, &reads_script(10));

    let reqs = requests_during(&s3, &h.prefix(), || {
        h.ok(&["next", HUB]);
    });
    let worker_reqs: Vec<&String> = reqs
        .iter()
        .filter(|r| r.contains(&format!("{WORKER}/")))
        .collect();
    assert_eq!(
        worker_reqs,
        vec![&format!("LIST {WORKER}/")],
        "ten reads in one tick: {reqs:?}"
    );
}

/// [`reads_script`], with the time written to `action-start` before the
/// reads and to `action-end` after them, in the directory the action runs in.
fn timed_reads_script(n: usize) -> String {
    let stamp = |file: &str| format!("perl -MTime::HiRes=time -e 'printf \"%.6f\", time' > {file}");
    let mut lines = vec!["set -e".to_string(), stamp("action-start")];
    lines.extend(reads_script(n).lines().skip(1).map(str::to_string));
    lines.push(stamp("action-end"));
    lines.join("\n")
}

/// The action's own time, from the stamps [`timed_reads_script`] wrote.
fn action_time(h: &Host) -> Duration {
    let read = |file: &str| -> f64 {
        std::fs::read_to_string(h.ws.join(file))
            .unwrap_or_else(|e| panic!("{file}: {e}"))
            .trim()
            .parse()
            .unwrap()
    };
    Duration::from_secs_f64(read("action-end") - read("action-start"))
}

/// An action that reads another session 40 times costs at most twice the
/// same action on the local backend plus one round trip, against a bucket
/// that takes `LATENCY` to answer each request. The one round trip is the
/// tick's single check of the session, which every later read in the tick
/// reuses: on a fast host 40 local reads take less than one request, so
/// twice local alone couldn't hold whatever the reads cost, while a request
/// per read would still add seconds. The action is timed from inside it:
/// the tick around it also pulls and pushes its own session, a fixed cost
/// the criterion isn't about. The ticks' times are printed beside the
/// actions'.
#[test]
fn a_forty_read_action_on_the_cloud_backend_is_within_twice_local() {
    const LATENCY: Duration = Duration::from_millis(150);
    const READS: usize = 40;

    let s3 = FakeS3::start(BUCKET);
    let cloud = Host::new(&s3, true);
    let local = Host::new(&s3, false);
    for h in [&cloud, &local] {
        worker_with_a_key(h);
        h.init(HUB, &timed_reads_script(READS));
    }
    s3.set_latency(LATENCY);

    let time = |h: &Host| {
        let start = Instant::now();
        h.ok(&["next", HUB]);
        (start.elapsed(), action_time(h))
    };
    let (local_tick, local_action) = time(&local);
    let (cloud_tick, cloud_action) = time(&cloud);
    s3.set_latency(Duration::ZERO);
    eprintln!(
        "{READS} reads at {:?} a request: action local {:?}, cloud {:?}; whole tick local {:?}, cloud {:?}",
        LATENCY, local_action, cloud_action, local_tick, cloud_tick
    );
    assert!(
        cloud_action <= local_action * 2 + LATENCY,
        "a {READS}-read action took {:?} on the cloud backend, over twice the local {:?} plus one round trip",
        cloud_action,
        local_action
    );
}

/// The requests the bucket answered during one `next HUB` on a cloud host
/// whose hub action runs `script`. Each of `workers` is a session holding
/// `k.md` that this host has read once, and the hub holds `mine.md`.
fn hub_tick_requests(script: &str, workers: &[&str]) -> Vec<String> {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    for w in workers {
        h.init(w, "true");
        h.add(w, "k.md", b"the value");
        h.ok(&["context", "get", w, "k.md"]);
    }
    h.init(HUB, &format!("set -e\n{script}"));
    h.add(HUB, "mine.md", b"the hub's own key");
    requests_during(&s3, &h.prefix(), || {
        h.ok(&["next", HUB]);
    })
}

/// A hub tick whose action writes its own session and then reads it 40
/// times, from 40 koto processes, the way a coordinator's record reads go.
/// The tick checked its own session when it started, and its own writes are
/// what changed the local copy, so the reads ask the bucket nothing
/// (koto#439): the tick makes exactly the requests the same tick makes with
/// the write alone.
///
/// This counts requests where it once compared elapsed times. A request the
/// reads shouldn't make is what the timing stood in for, and a count can't
/// be pushed over its bound by a busy runner.
#[test]
fn a_hub_reading_its_own_session_after_writing_it_asks_the_bucket_nothing() {
    const READS: usize = 40;
    let write = format!("printf 'written in the tick' | koto context add {HUB} mine.md");
    let mut script = vec![write.clone()];
    for _ in 0..READS {
        script.push(format!("koto context get {HUB} mine.md > /dev/null"));
    }
    let write_only = hub_tick_requests(&write, &[]);
    let with_reads = hub_tick_requests(&script.join("\n"), &[]);
    assert!(!write_only.is_empty(), "the write's own tick asked nothing");
    assert_eq!(
        with_reads, write_only,
        "the hub's {READS} reads of its own session added requests to the tick"
    );
}

/// The shape of a coordinator hub's wait-target select: it records what it
/// is about to do, then reads each worker's state and its own record over
/// and over while it picks. Past the action's write, each worker costs the
/// tick one check, a listing, however often it is read, and the hub's own
/// session costs none.
///
/// Like the test above, this counts requests where it once compared elapsed
/// times.
#[test]
fn a_hub_select_over_its_workers_checks_each_session_once() {
    const WORKERS: [&str; 4] = ["worker-a", "worker-b", "worker-c", "worker-d"];
    let write = format!("printf 'selecting' | koto context add {HUB} mine.md");
    let mut script = vec![write.clone()];
    for _ in 0..3 {
        for w in WORKERS {
            script.push(format!("koto context get {w} k.md > /dev/null"));
            script.push(format!("koto context get {HUB} mine.md > /dev/null"));
            script.push(format!("koto context exists {HUB} mine.md"));
        }
    }
    let about_a_worker = |r: &String| WORKERS.iter().any(|w| r.contains(&format!("{w}/")));
    let write_only = hub_tick_requests(&write, &WORKERS);
    let select = hub_tick_requests(&script.join("\n"), &WORKERS);

    // The write alone never touches a worker.
    assert!(
        !write_only.iter().any(about_a_worker),
        "the write alone asked about a worker: {write_only:?}"
    );
    // Each worker is checked once: one listing, and nothing else, for
    // three reads of it.
    let mut workers: Vec<&String> = select.iter().filter(|r| about_a_worker(r)).collect();
    workers.sort();
    let expected: Vec<String> = WORKERS.iter().map(|w| format!("LIST {w}/")).collect();
    assert_eq!(
        workers,
        expected.iter().collect::<Vec<_>>(),
        "three reads of each of {} workers: {select:?}",
        WORKERS.len()
    );
    // The hub's own reads cost nothing: apart from the workers' checks the
    // tick makes exactly the requests the write alone makes.
    let rest: Vec<&String> = select.iter().filter(|r| !about_a_worker(r)).collect();
    assert_eq!(
        rest,
        write_only.iter().collect::<Vec<_>>(),
        "the hub's reads of its own session added requests to the tick"
    );
}

/// Outside any tick, separate koto processes reading a session share one
/// check of it while the check window lasts, and a window of 0 turns the
/// sharing off.
#[test]
fn reads_from_separate_processes_share_one_check_inside_the_window() {
    const READS: usize = 10;
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let listings = |window: Option<&str>| {
        // Start each run with no check on file, so the setup's own read
        // doesn't stand in for the first listing.
        let _ = std::fs::remove_file(h.session_dir(WORKER).join("cloud-check.json"));
        let reqs = requests_during(&s3, &h.prefix(), || {
            for _ in 0..READS {
                let mut cmd = h.cmd(&["context", "get", WORKER, "k.md"]);
                match window {
                    Some(w) => cmd.env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", w),
                    None => cmd.env_remove("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS"),
                };
                let out = cmd.output().unwrap();
                assert!(out.status.success(), "context get: {out:?}");
            }
        });
        reqs.iter()
            .filter(|r| *r == &format!("LIST {WORKER}/"))
            .count()
    };
    // With nothing set, the first read lists and the other nine reuse its
    // check: the default window outlasts ten reads.
    assert_eq!(listings(None), 1, "{READS} reads in the default window");
    assert_eq!(
        listings(Some("0")),
        READS,
        "{READS} reads with the window off"
    );
}

/// The window's cost: inside it, a read from this host doesn't see another
/// host's write; once it passes, the next read lists and does.
#[test]
fn another_hosts_write_is_seen_once_the_window_passes() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let read = || {
        let out = h
            .cmd(&["context", "get", WORKER, "k.md"])
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "context get: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(read(), "the value");
    // Another host's push of `k.md`, made straight into the bucket.
    {
        use sha2::{Digest, Sha256};
        let value = b"changed elsewhere";
        let key = |rest: &str| format!("{}/{WORKER}/{rest}", h.prefix());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&s3.object(&key("ctx/manifest.json")).unwrap()).unwrap();
        manifest["keys"]["k.md"]["hash"] = hex::encode(Sha256::digest(value)).into();
        s3.put(&key("ctx/k.md"), value);
        s3.put(
            &key("ctx/manifest.json"),
            &serde_json::to_vec(&manifest).unwrap(),
        );
    }
    assert_eq!(read(), "the value", "inside the window the check is reused");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(
        read(),
        "changed elsewhere",
        "after the window the read lists"
    );
}

/// The window is for reads. A write checks the bucket itself, so a session
/// imported elsewhere a moment after this host read it refuses the write
/// even while a read would still reuse the earlier check.
#[test]
fn a_write_inside_the_window_still_sees_a_new_migration_marker() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let with_window = |args: &[&str]| {
        let mut cmd = h.cmd(args);
        cmd.env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "60");
        cmd
    };
    assert!(with_window(&["context", "get", WORKER, "k.md"])
        .output()
        .unwrap()
        .status
        .success());
    s3.put(
        &format!("{}/{WORKER}/migrated.json", h.prefix()),
        br#"{"target":{"prefix":"elsewhere","session":"worker","workspace":"/elsewhere"}}"#,
    );
    let read = with_window(&["context", "get", WORKER, "k.md"])
        .output()
        .unwrap();
    assert!(read.status.success(), "the read reuses the check: {read:?}");
    let write = with_window(&["context", "add", WORKER, "k.md"])
        .write_stdin(b"after the import".to_vec())
        .output()
        .unwrap();
    assert!(!write.status.success(), "the write must refuse: {write:?}");
    assert!(
        String::from_utf8_lossy(&write.stdout).contains("session_migrated")
            || String::from_utf8_lossy(&write.stderr).contains("session_migrated"),
        "{write:?}"
    );
    assert_eq!(
        s3.object(&format!("{}/{WORKER}/ctx/k.md", h.prefix()))
            .unwrap(),
        b"the value"
    );
}

/// `resolve --keep local` on a 4 MB session reads the bucket's manifest once
/// and uploads only the keys the bucket lacks, then the manifest, the state
/// file and the version, and reports how long it took.
#[test]
fn resolve_keep_local_uploads_a_four_megabyte_session_in_one_pass() {
    const KEYS: usize = 40;
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    h.init(WORKER, "true");
    for i in 0..KEYS {
        h.add(
            WORKER,
            &format!("k{i}.md"),
            &vec![b'a' + (i % 26) as u8; 100 * 1024],
        );
    }
    let key = |rest: &str| format!("{}/{WORKER}/{rest}", h.prefix());
    // Three keys the bucket lacks, objects and manifest entries both: the
    // ones the pass has to send.
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&s3.object(&key("ctx/manifest.json")).unwrap()).unwrap();
    for i in 0..3 {
        s3.remove(&key(&format!("ctx/k{i}.md")));
        manifest["keys"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("k{i}.md"));
    }
    s3.put(
        &key("ctx/manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );

    let mut out = None;
    let reqs = requests_during(&s3, &h.prefix(), || {
        out = Some(h.ok(&["session", "resolve", WORKER, "--keep", "local"]));
    });
    let response: serde_json::Value = serde_json::from_str(out.unwrap().stdout.trim()).unwrap();
    assert!(response["elapsed_ms"].is_u64(), "{response}");

    let key_puts: Vec<&String> = reqs
        .iter()
        .filter(|r| r.starts_with("PUT") && r.contains("/ctx/k"))
        .collect();
    assert_eq!(key_puts.len(), 3, "only the lost keys go up: {key_puts:?}");
    assert_eq!(
        reqs.iter()
            .filter(|r| *r == &format!("GET {WORKER}/ctx/manifest.json"))
            .count(),
        1,
        "{reqs:?}"
    );
    for i in 0..3 {
        assert!(s3.object(&key(&format!("ctx/k{i}.md"))).is_some());
    }
    for rest in [
        "ctx/manifest.json",
        &format!("koto-{WORKER}.state.jsonl"),
        "version.json",
    ] {
        assert!(
            reqs.contains(&format!("PUT {WORKER}/{rest}")),
            "missing PUT {rest}: {reqs:?}"
        );
    }
}

/// A key this host removes from another session inside a tick is gone for
/// the tick's later reads: the push forgets the manifest cached beside the
/// session, so the tick's freshness never answers from the manifest before
/// the removal.
#[test]
fn a_removal_inside_a_tick_is_seen_by_the_ticks_later_reads() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, true);
    worker_with_a_key(&h);
    let script = format!(
        "set -e\n\
         koto context get {WORKER} k.md > /dev/null\n\
         koto context remove {WORKER} k.md\n\
         if koto context exists {WORKER} k.md; then echo stale > stale.txt; fi"
    );
    h.init(HUB, &script);
    h.ok(&["next", HUB]);
    assert!(
        !h.ws.join("stale.txt").exists(),
        "a read after the removal in the same tick still found the key"
    );
}
