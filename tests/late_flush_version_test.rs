//! A write that reaches the bucket late raises the bucket's version
//! (koto#1374), driven through the binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`.
//!
//! A host tells from the number in the bucket's `version.json` alone that
//! another host wrote. So a write that was held back, offline or because the
//! bucket couldn't be reached, has to raise that number when it goes up,
//! whatever the other host wrote in the meantime; otherwise the other host
//! writes over it without a conflict.
//!
//! Two hosts share a workspace path and a bucket. Each has a home and a
//! machine id of its own.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use koto::session::owed::{self, OwedClass, OwedObject};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BUCKET: &str = "koto-late-flush";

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
    "KOTO_TEST_PUSH_FAULT",
    "KOTO_TEST_VERSION_SAVE_FAULT",
    "KOTO_TEST_VERSION_LOCK_WAIT_MS",
    "KOTO_WRITE_WINDOW",
];

/// `start` stays where it is on `stay`.
const TEMPLATE: &str = r#"---
name: late-flush-demo
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: done
        when:
          choice: go
      - target: start
        when:
          choice: stay
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#;

/// A tick that hands in evidence and stays in its state.
const TICK: &[&str] = &["next", "s", "--with-data", r#"{"choice":"stay"}"#];
const FLUSH: &[&str] = &["session", "flush", "s"];

/// An endpoint nothing listens on.
const GONE: &str = "http://127.0.0.1:1";

/// Why a write of host `a` doesn't reach the bucket at once.
#[derive(Debug, Clone, Copy)]
enum Held {
    Offline,
    Unreachable,
}

/// What sends the held write later.
#[derive(Debug, Clone, Copy)]
enum Sent {
    ByFlush,
    ByNextAdd,
}

/// A machine: a home with a machine id.
struct Host {
    home: PathBuf,
    id: String,
}

impl Host {
    fn new(root: &Path, name: &str) -> Self {
        let home = root.join(format!("home-{name}"));
        let id = name.repeat(8);
        std::fs::create_dir_all(home.join(".koto")).unwrap();
        std::fs::write(
            home.join(".koto/config.toml"),
            format!("[machine]\nid = \"{id}\"\n"),
        )
        .unwrap();
        Host { home, id }
    }

    fn session(&self) -> PathBuf {
        self.home.join(".koto/sessions/s")
    }

    /// This host's own version record.
    fn version(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.session().join("version.json")).unwrap())
            .unwrap()
    }

    fn owed(&self) -> Vec<OwedObject> {
        owed::owed(&self.session())
            .into_iter()
            .filter(|o| o.object.required())
            .collect()
    }
}

/// Hosts `a` and `b`, their bucket and their workspace. `a` has started
/// session `s` and added `k.md`; `b` has read it and added `two.md`; `a` has
/// read that. So both hold all there is, and the bucket's version is `b`'s.
struct Hosts {
    _root: tempfile::TempDir,
    ws: PathBuf,
    cache: PathBuf,
    s3: FakeS3,
    a: Host,
    b: Host,
}

impl Hosts {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("demo.md"), TEMPLATE).unwrap();
        for value in ["first", "from a", "from a again", "from b"] {
            std::fs::write(ws.join(value), value).unwrap();
        }
        let hosts = Hosts {
            ws,
            cache: root.join("cache"),
            s3: FakeS3::start(BUCKET),
            a: Host::new(&root, "a"),
            b: Host::new(&root, "b"),
            _root: tmp,
        };
        hosts.ok(&hosts.a, &["init", "s", "--template", "demo.md"]);
        hosts.add(&hosts.a, "k.md", "first");
        hosts.read(&hosts.b, "k.md");
        hosts.add(&hosts.b, "two.md", "first");
        hosts.read(&hosts.a, "two.md");
        assert_eq!(hosts.bucket_version()["machine_id"], hosts.b.id.as_str());
        hosts
    }

    /// A host that has never seen the session.
    fn new_host(&self, name: &str) -> Host {
        Host::new(self.ws.parent().unwrap(), name)
    }

    fn command(&self, host: &Host, args: &[&str]) -> Command {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED {
            cmd.env_remove(name);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &host.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "late-flush-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "late-flush-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
            .stdin(Stdio::null())
            .args(args);
        cmd
    }

    fn run(&self, host: &Host, args: &[&str]) -> Output {
        self.command(host, args).output().unwrap()
    }

    fn ok(&self, host: &Host, args: &[&str]) -> Output {
        let out = self.run(host, args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    fn try_add(&self, host: &Host, key: &str, value: &str) -> Output {
        self.run(host, &["context", "add", "s", key, "--from-file", value])
    }

    fn add(&self, host: &Host, key: &str, value: &str) {
        let out = self.try_add(host, key, value);
        assert!(out.status.success(), "adding {key}: {}", describe(&out));
    }

    /// An add inside a write window: it stays here until the next flush.
    fn add_in_window(&self, host: &Host, key: &str, value: &str) {
        let args = ["context", "add", "s", key, "--from-file", value];
        let mut cmd = self.command(host, &args);
        let out = cmd.env("KOTO_WRITE_WINDOW", "s").output().unwrap();
        assert!(out.status.success(), "adding {key}: {}", describe(&out));
    }

    /// Start a command, for a test that stops it part way.
    fn start(&self, host: &Host, args: &[&str]) -> Child {
        let mut cmd = self.command(host, args);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().unwrap()
    }

    fn read(&self, host: &Host, key: &str) {
        self.ok(host, &["context", "get", "s", key]);
    }

    fn tick(&self, host: &Host) -> Output {
        self.run(host, TICK)
    }

    /// `a` writes `k.md`, and nothing of it reaches the bucket.
    fn a_writes_unsent(&self, held: Held) {
        let args = ["context", "add", "s", "k.md", "--from-file", "from a"];
        let before = (self.bucket_version(), self.object("k.md"));
        match held {
            Held::Offline => {
                let args: Vec<&str> = std::iter::once("--offline").chain(args).collect();
                self.ok(&self.a, &args);
            }
            Held::Unreachable => {
                let mut cmd = self.command(&self.a, &args);
                let out = cmd.env("KOTO_SESSION_CLOUD_ENDPOINT", GONE).output();
                refused_with(&out.unwrap(), "push_owed");
            }
        }
        assert_eq!((self.bucket_version(), self.object("k.md")), before);
    }

    /// `a` has settled the conflict with `b`'s write, so the bucket's record
    /// is `a`'s and `a` may write at once.
    fn a_wrote_last(&self) {
        self.a_resolves();
        assert_eq!(self.a.version(), self.bucket_version());
    }

    fn a_resolves(&self) {
        self.ok(&self.a, &["session", "resolve", "s", "--keep", "local"]);
        assert_eq!(self.a.owed(), []);
    }

    /// `a` flushes, its version record goes up, and the answer to that is
    /// lost. Returns the record.
    fn a_flushes_without_an_answer(&self) -> Value {
        self.s3.fail_after_storing(&self.at("version.json"), 500);
        let out = self.run(&self.a, FLUSH);
        refused_with(&out, "push_owed");
        self.s3.clear_faults();
        let stored = self.bucket_version();
        assert_eq!(stored["machine_id"], self.a.id.as_str());
        stored
    }

    /// What `a` held back goes up. An add sends that first and is then
    /// refused itself, since `b` wrote last.
    fn a_sends(&self, sent: Sent) {
        match sent {
            Sent::ByFlush => {
                self.ok(&self.a, FLUSH);
            }
            Sent::ByNextAdd => {
                let out = self.try_add(&self.a, "other.md", "first");
                refused_with(&out, "session_conflict");
            }
        }
        assert_eq!(self.a.owed(), []);
    }

    /// `a`'s next command after one that was cut short. A write in a window
    /// checks the version without sending what is owed first.
    fn a_goes_on(&self, next: &str) {
        match next {
            "flush" => self.a_sends(Sent::ByFlush),
            "add" => self.add(&self.a, "other.md", "first"),
            "window" => {
                self.add_in_window(&self.a, "other.md", "first");
                self.a_sends(Sent::ByFlush);
            }
            _ => panic!("no next command '{next}'"),
        }
        assert_eq!(self.a.owed(), []);
    }

    /// The bucket key of `rest` in session `s`.
    fn at(&self, rest: &str) -> String {
        let keys = self.s3.keys();
        let home = keys
            .iter()
            .find_map(|k| k.strip_suffix("/s/koto-s.state.jsonl"))
            .expect("the session's log is in the bucket");
        format!("{home}/s/{rest}")
    }

    fn object(&self, key: &str) -> String {
        let bytes = self.s3.object(&self.at(&format!("ctx/{key}"))).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    fn bucket_version(&self) -> Value {
        serde_json::from_slice(&self.s3.object(&self.at("version.json")).unwrap()).unwrap()
    }

    /// The bucket's record as `b` leaves it after `writes` more writes.
    fn after_writes_of_b(&self, writes: u64) -> Vec<u8> {
        let version = number(&self.bucket_version()) + writes;
        let record = json!({
            "version": version,
            "last_sync_base": version,
            "machine_id": self.b.id,
        });
        serde_json::to_vec(&record).unwrap()
    }

    /// The bucket's record is `a`'s own, at a higher number than `before`,
    /// and `a` has nothing left to read.
    fn a_raised(&self, before: &Value) {
        assert_eq!(self.a.version(), self.raised_by(&self.a, before));
    }

    /// The same, over a write that `a` hasn't read, as only `a`'s own record
    /// says.
    fn a_raised_over_news(&self, before: &Value) {
        self.has_news(&self.a, &self.raised_by(&self.a, before));
    }

    fn raised_by(&self, host: &Host, before: &Value) -> Value {
        let now = self.bucket_version();
        assert!(number(&now) > number(before), "{before} before, {now} now");
        assert_eq!(now["machine_id"], host.id.as_str());
        assert_eq!(now["last_sync_base"], now["version"]);
        now
    }

    fn has_news(&self, host: &Host, sent: &Value) {
        let here = host.version();
        assert_eq!(here["version"], sent["version"], "{here}");
        assert!(here["last_sync_base"].as_u64() < Some(number(sent)));
        assert_eq!(here["unread"], true, "{here}");
        assert_eq!(sent.get("unread"), None, "{sent}");
    }

    /// `b`, which hasn't read what `a` sent, may not write over it.
    fn b_is_refused(&self) {
        let out = self.try_add(&self.b, "k.md", "from b");
        assert!(
            !out.status.success(),
            "Exit 0, no conflict: b wrote without having read a's write: {}",
            describe(&out)
        );
        refused_with(&out, "session_conflict");
    }

    /// The requests for the bucket's version record since the last clear, a
    /// listing of its key as `LIST`.
    fn version_requests(&self) -> Vec<String> {
        let key = self.at("version.json");
        self.s3
            .requests()
            .iter()
            .filter_map(|r| match &r.list_prefix {
                Some(prefix) => (*prefix == key).then(|| "LIST".to_string()),
                None => (r.key == key).then(|| r.method.clone()),
            })
            .collect()
    }
}

/// Wait for what a command started before brings about.
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn number(record: &Value) -> u64 {
    record["version"].as_u64().unwrap()
}

fn describe(out: &Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

/// The command ended with exit 3 and the code `code`.
fn refused_with(out: &Output, code: &str) -> Value {
    assert_eq!(out.status.code(), Some(3), "{}", describe(out));
    let object: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", describe(out)));
    assert_eq!(object["code"], code, "{}", describe(out));
    object
}

#[test]
fn another_host_that_hasnt_read_a_late_write_gets_a_conflict() {
    for held in [Held::Offline, Held::Unreachable] {
        for sent in [Sent::ByFlush, Sent::ByNextAdd] {
            println!("{held:?}, {sent:?}");
            let hosts = Hosts::new();
            let before = hosts.bucket_version();
            hosts.a_writes_unsent(held);
            hosts.a_sends(sent);
            assert_eq!(hosts.object("k.md"), "from a");
            let after = hosts.bucket_version();

            hosts.b_is_refused();
            assert_eq!(hosts.object("k.md"), "from a");
            assert_eq!(hosts.bucket_version(), after, "a refused write");
            hosts.a_raised_over_news(&before);
        }
    }
}

/// `b` wrote more often than `a`, so `a`'s own count is below the bucket's.
#[test]
fn a_late_write_never_turns_the_version_back() {
    for held in [Held::Offline, Held::Unreachable] {
        println!("{held:?}");
        let hosts = Hosts::new();
        for key in ["three.md", "four.md", "five.md"] {
            hosts.add(&hosts.b, key, "first");
        }
        hosts.read(&hosts.a, "five.md");
        let before = hosts.bucket_version();
        hosts.a_writes_unsent(held);
        assert!(number(&hosts.a.version()) < number(&before));
        hosts.a_sends(Sent::ByFlush);
        hosts.a_raised_over_news(&before);
        hosts.b_is_refused();
    }
}

/// `b`'s record goes up between `a`'s look at the bucket's and `a`'s upload.
#[test]
fn a_record_written_in_between_is_counted_too() {
    let hosts = Hosts::new();
    hosts.a_writes_unsent(Held::Offline);
    let record = hosts.after_writes_of_b(1);
    let key = hosts.at("version.json");
    hosts.s3.put_after("GET", &key, &key, &record);
    hosts.a_sends(Sent::ByFlush);
    hosts.a_raised_over_news(&serde_json::from_slice(&record).unwrap());
}

/// The same for a write that is sent at once: the check before the write saw
/// the older record.
#[test]
fn a_record_written_during_an_online_write_is_counted_too() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let record = hosts.after_writes_of_b(1);
    let list = hosts.at("ctx/manifest.json");
    let key = hosts.at("version.json");
    hosts.s3.put_after("PUT", &list, &key, &record);
    hosts.add(&hosts.a, "other.md", "first");
    hosts.a_raised_over_news(&serde_json::from_slice(&record).unwrap());
}

/// Both hosts owe their record only, and both have read all there is.
#[test]
fn two_flushes_at_the_same_moment_write_two_numbers() {
    let hosts = Hosts::new();
    let key = hosts.at("version.json");
    let before = hosts.bucket_version();
    // `a`'s write is up but for the record, and `b` has the same number to
    // send once it has read that write and added one.
    hosts.a_writes_unsent(Held::Offline);
    hosts.s3.fail("PUT", &key, 500);
    let out = hosts.run(&hosts.a, FLUSH);
    refused_with(&out, "push_owed");
    hosts.read(&hosts.b, "k.md");
    let out = hosts.try_add(&hosts.b, "six.md", "first");
    refused_with(&out, "push_owed");
    let record = [OwedObject::class(OwedClass::VersionRecord)];
    assert_eq!(hosts.a.owed(), record);
    assert_eq!(hosts.b.owed(), record);
    assert_eq!(hosts.bucket_version(), before);
    hosts.s3.clear_faults();

    let flushes = [&hosts.a, &hosts.b].map(|host| {
        hosts
            .command(host, FLUSH)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for flush in flushes {
        let out = flush.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", describe(&out));
    }
    let numbers = [number(&hosts.a.version()), number(&hosts.b.version())];
    assert_ne!(numbers[0], numbers[1], "both wrote the same number");
    assert!(numbers.iter().all(|n| *n > number(&before)), "{numbers:?}");
    assert_eq!(
        number(&hosts.bucket_version()),
        numbers[0].max(numbers[1]),
        "the bucket has the higher one"
    );
}

/// `b` writes the record before every upload of `a`'s. The command says that
/// it is still owed, and the next one that pushes puts it right.
#[test]
fn a_record_that_keeps_changing_stays_owed_and_the_command_says_so() {
    let record = [OwedObject::class(OwedClass::VersionRecord)];
    for next in ["flush", "add", "tick"] {
        println!("{next}");
        let hosts = Hosts::new();
        hosts.a_writes_unsent(Held::Offline);
        let copies: Vec<_> = (1..=4).map(|n| Some(hosts.after_writes_of_b(n))).collect();
        let key = hosts.at("version.json");
        hosts.s3.put_in_turn("GET", &key, &copies);

        let out = hosts.run(&hosts.a, FLUSH);
        refused_with(&out, "push_owed");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("kept changing"), "{}", describe(&out));
        assert_eq!(hosts.a.owed(), record);
        assert_eq!(hosts.object("k.md"), "from a", "the write itself is up");
        let theirs = hosts.bucket_version();
        assert_eq!(theirs["machine_id"], hosts.b.id.as_str());

        match next {
            "flush" => hosts.a_sends(Sent::ByFlush),
            "add" => hosts.a_sends(Sent::ByNextAdd),
            _ => {
                let out = hosts.tick(&hosts.a);
                refused_with(&out, "session_conflict");
            }
        }
        hosts.a_raised_over_news(&theirs);
        assert_eq!(hosts.a.owed(), []);
    }
}

/// A tick pushes its writes as one batch. When only the record couldn't be
/// placed, the batch is closed: pushed again, it would meet the other host's
/// number as a conflict.
#[test]
fn a_tick_whose_record_keeps_changing_leaves_only_the_record_owed() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let key = hosts.at("version.json");
    // The first look is the check before the write, and finds and leaves the
    // record as it is; the second is the flush's.
    let mut copies = vec![hosts.s3.object(&key)];
    copies.extend((1..=4).map(|n| Some(hosts.after_writes_of_b(n))));
    hosts.s3.put_in_turn("GET", &key, &copies);

    let out = hosts.tick(&hosts.a);
    let object = refused_with(&out, "push_owed");
    assert_eq!(object["applied"], true, "{object}");
    assert_eq!(
        hosts.a.owed(),
        [OwedObject::class(OwedClass::VersionRecord)]
    );
    let theirs = hosts.bucket_version();
    assert_eq!(theirs["machine_id"], hosts.b.id.as_str());

    let out = hosts.tick(&hosts.a);
    refused_with(&out, "session_conflict");
    hosts.a_raised_over_news(&theirs);
    assert_eq!(hosts.a.owed(), []);
}

/// The record went up at a raised number and only its answer was lost. The
/// next command knows the number as this host's own, meets no conflict, and
/// raises again.
#[test]
fn a_record_whose_answer_was_lost_is_raised_again() {
    for next in ["flush", "add", "window"] {
        println!("{next}");
        let hosts = Hosts::new();
        hosts.a_wrote_last();
        hosts.a_writes_unsent(Held::Offline);
        let stored = hosts.a_flushes_without_an_answer();
        hosts.a_goes_on(next);
        hosts.a_raised(&stored);
    }
}

/// The flush of a batch, which stays open then, would send the batch's keys
/// again. So its own record in the bucket is a conflict to the next flush,
/// and a resolve settles it.
#[test]
fn a_batch_whose_record_went_up_without_an_answer_needs_a_resolve() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let before = hosts.bucket_version();
    hosts.add_in_window(&hosts.a, "other.md", "first");
    let stored = hosts.a_flushes_without_an_answer();
    assert!(number(&stored) > number(&before), "{before}, then {stored}");
    a_resolves_its_own_conflict(&hosts);
    hosts.a_raised(&stored);
    assert_eq!(hosts.object("other.md"), "first");
}

/// A batch counts its first write only. So a write added after the batch's
/// record went up without its answer has the number that is in the bucket
/// already, and a host that took that number as its base would miss it. The
/// resolve that sends it raises the number.
#[test]
fn two_writes_with_the_same_number_are_told_apart() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let c = hosts.new_host("c");
    hosts.read(&c, "k.md");
    hosts.add_in_window(&hosts.a, "other.md", "first");
    let stored = hosts.a_flushes_without_an_answer();
    hosts.add_in_window(&c, "k.md", "from b");
    assert_eq!(c.version()["last_sync_base"], stored["version"]);

    hosts.add_in_window(&hosts.a, "k.md", "from a again");
    assert_eq!(number(&hosts.a.version()), number(&stored), "one number");
    a_resolves_its_own_conflict(&hosts);
    hosts.a_raised(&stored);

    let out = hosts.run(&c, FLUSH);
    refused_with(&out, "session_conflict");
    assert_eq!(hosts.object("k.md"), "from a again");
}

/// `a`'s batch is open and the bucket's record is `a`'s own: the flush ends
/// in a conflict that names the way out, and that way works.
fn a_resolves_its_own_conflict(hosts: &Hosts) {
    let out = hosts.run(&hosts.a, FLUSH);
    let object = refused_with(&out, "session_conflict");
    assert_eq!(
        object["resolve_command"],
        "koto session resolve s --keep <local|remote>"
    );
    hosts.a_resolves();
}

/// `a` is stopped in `command` after its record is in the bucket and before
/// that is noted here. Returns the record.
fn a_is_stopped_after_its_record(hosts: &Hosts, command: &[&str]) -> Value {
    let before = hosts.bucket_version();
    let key = hosts.at("version.json");
    hosts.s3.hold("PUT", &key, Duration::from_secs(30));
    let mut command = hosts.start(&hosts.a, command);
    wait_until("the record is up", || hosts.bucket_version() != before);
    command.kill().unwrap();
    command.wait().unwrap();
    let stored = hosts.bucket_version();
    assert_eq!(stored["machine_id"], hosts.a.id.as_str());
    stored
}

#[test]
fn a_flush_stopped_after_its_record_went_up_meets_no_conflict() {
    for next in ["flush", "add", "window"] {
        println!("{next}");
        let hosts = Hosts::new();
        hosts.a_wrote_last();
        hosts.a_writes_unsent(Held::Offline);
        let stored = a_is_stopped_after_its_record(&hosts, FLUSH);
        hosts.a_goes_on(next);
        hosts.a_raised(&stored);
    }
}

/// A tick pushes as a batch does, so it is like the flush of one.
#[test]
fn a_tick_stopped_after_its_record_went_up_needs_a_resolve() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let stored = a_is_stopped_after_its_record(&hosts, TICK);
    let out = hosts.try_add(&hosts.a, "other.md", "first");
    refused_with(&out, "session_conflict");
    a_resolves_its_own_conflict(&hosts);
    hosts.a_raised(&stored);
}

/// Stopped after the bucket refused the record, because `b`'s got there
/// first: the number saved here is then one that `b` has.
#[test]
fn a_command_stopped_between_two_tries_still_raises_the_version() {
    for next in [Sent::ByFlush, Sent::ByNextAdd] {
        println!("{next:?}");
        let hosts = Hosts::new();
        hosts.a_writes_unsent(Held::Offline);
        let theirs = hosts.after_writes_of_b(1);
        let key = hosts.at("version.json");
        hosts.s3.put_after("GET", &key, &key, &theirs);
        hosts.s3.hold("PUT", &key, Duration::from_secs(30));
        hosts.s3.clear_requests();
        let mut command = hosts.start(&hosts.a, FLUSH);
        wait_until("an upload of the record", || {
            hosts.version_requests().iter().any(|r| r == "PUT")
        });
        command.kill().unwrap();
        command.wait().unwrap();
        let theirs: Value = serde_json::from_slice(&theirs).unwrap();
        assert_eq!(hosts.bucket_version(), theirs, "the upload was refused");

        hosts.a_sends(next);
        hosts.a_raised_over_news(&theirs);
        hosts.b_is_refused();
    }
}

/// A raised number that never got to the bucket is no number this host has
/// seen there: another host that takes it has written something new.
#[test]
fn a_raised_number_that_never_arrived_hides_no_write_of_another_host() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.a_writes_unsent(Held::Offline);
    let stored = hosts.a_flushes_without_an_answer();
    let key = hosts.at("version.json");
    hosts.s3.fail("PUT", &key, 500);
    let out = hosts.run(&hosts.a, FLUSH);
    refused_with(&out, "push_owed");
    hosts.s3.clear_faults();
    assert!(number(&hosts.a.version()) > number(&stored), "raised here");
    assert_eq!(hosts.bucket_version(), stored, "and not there");

    let c = hosts.new_host("c");
    hosts.read(&c, "k.md");
    hosts.add(&c, "k.md", "from b");
    assert_eq!(
        hosts.bucket_version()["version"],
        hosts.a.version()["version"]
    );
    a_learns_of_c(&hosts);
}

/// `a` counted several writes, so its number is above `b`'s already and
/// isn't raised. That it goes over `b`'s write is still saved before the
/// upload, or a lost answer would hide it.
#[test]
fn a_number_that_needs_no_raise_hides_no_write_of_another_host() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    for _ in 0..3 {
        let args = ["context", "add", "s", "k.md", "--from-file", "from a"];
        let args: Vec<&str> = std::iter::once("--offline").chain(args).collect();
        hosts.ok(&hosts.a, &args);
    }
    let theirs = hosts.after_writes_of_b(1);
    hosts.s3.put(&hosts.at("version.json"), &theirs);
    let counted = hosts.a.version();
    assert!(number(&counted) > number(&hosts.bucket_version()));

    let stored = hosts.a_flushes_without_an_answer();
    assert_eq!(stored["version"], counted["version"], "not raised");
    let out = hosts.try_add(&hosts.a, "k.md", "from a again");
    refused_with(&out, "session_conflict");
}

/// Stopped while a raised number is on its way in a command that owed
/// nothing before: the next flush still sends it.
#[test]
fn a_resolve_stopped_between_two_tries_owes_its_record() {
    let hosts = Hosts::new();
    hosts.a_writes_unsent(Held::Offline);
    hosts.a_sends(Sent::ByFlush);
    let version = number(&hosts.bucket_version()) + 3;
    let record = json!({
        "version": version,
        "last_sync_base": version,
        "machine_id": hosts.a.id,
    });
    let key = hosts.at("version.json");
    let theirs = serde_json::to_vec(&record).unwrap();
    hosts.s3.put_after("GET", &key, &key, &theirs);
    hosts.s3.stall("PUT", &key, Duration::from_secs(2));
    hosts.s3.clear_requests();
    let resolve = ["session", "resolve", "s", "--keep", "local"];
    let mut command = hosts.start(&hosts.b, &resolve);
    wait_until("an upload after the refused one", || {
        let asked = hosts.version_requests();
        let looks = asked.iter().filter(|r| *r == "GET").count();
        looks == 2 && asked.last().is_some_and(|r| r == "PUT")
    });
    command.kill().unwrap();
    command.wait().unwrap();
    assert!(number(&hosts.b.version()) > version, "raised here");
    let owed = hosts.b.owed();
    assert!(
        owed.contains(&OwedObject::class(OwedClass::VersionRecord)),
        "{owed:?}"
    );

    hosts.ok(&hosts.b, FLUSH);
    assert_eq!(hosts.b.owed(), []);
    let theirs = serde_json::from_slice(&theirs).unwrap();
    hosts.has_news(&hosts.b, &hosts.raised_by(&hosts.b, &theirs));
}

/// `a` flushes a window, and between its log and its record host `c` reads
/// that log and writes the same key. Returns `a`'s command, which waits for
/// the answer to its log, and `c`.
fn c_writes_during_a_flush_of_a(hosts: &Hosts) -> (Child, Host) {
    hosts.a_wrote_last();
    hosts.add_in_window(&hosts.a, "k.md", "from a again");
    let before = hosts.bucket_version();
    let log = hosts.at("koto-s.state.jsonl");
    let unwritten = hosts.s3.object(&log);
    hosts.s3.hold("PUT", &log, Duration::from_secs(10));
    let command = hosts.start(&hosts.a, FLUSH);
    wait_until("a's log is up", || hosts.s3.object(&log) != unwritten);
    let c = hosts.new_host("c");
    c_writes(hosts, &c);
    assert_eq!(number(&hosts.bucket_version()), number(&before) + 1);
    (command, c)
}

/// `c` reads `k.md` and writes it.
fn c_writes(hosts: &Hosts, c: &Host) {
    hosts.read(c, "k.md");
    hosts.add(c, "k.md", "from b");
    assert_eq!(hosts.bucket_version()["machine_id"], c.id.as_str());
}

/// `c` writes during a flush of `a`. `a`'s record then goes up above `c`'s
/// and `a` is stopped, with its window still open.
fn a_is_stopped_after_c_wrote(hosts: &Hosts) {
    let (mut command, _) = c_writes_during_a_flush_of_a(hosts);
    let key = hosts.at("version.json");
    hosts.s3.stall("PUT", &key, Duration::from_secs(3));
    wait_until("a's record is up", || {
        hosts.bucket_version()["machine_id"] == hosts.a.id.as_str()
    });
    command.kill().unwrap();
    command.wait().unwrap();
    assert_eq!(hosts.object("k.md"), "from b");
}

/// `a` wrote last, and of its next write only the record isn't up.
fn a_owes_its_record_only(hosts: &Hosts) {
    hosts.a_wrote_last();
    hosts.a_writes_unsent(Held::Offline);
    hosts.s3.fail("PUT", &hosts.at("version.json"), 500);
    let out = hosts.run(&hosts.a, FLUSH);
    refused_with(&out, "push_owed");
    hosts.s3.clear_faults();
    let record = [OwedObject::class(OwedClass::VersionRecord)];
    assert_eq!(hosts.a.owed(), record);
}

/// `a` is told of `c`'s write instead of writing over it.
fn a_learns_of_c(hosts: &Hosts) {
    let out = hosts.try_add(&hosts.a, "k.md", "from a again");
    assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
    refused_with(&out, "session_conflict");
}

/// The number in the bucket is `a`'s own, but not all that is in the bucket
/// is known to `a`.
#[test]
fn a_window_flushed_again_never_sends_a_key_over_another_hosts_value() {
    let hosts = Hosts::new();
    a_is_stopped_after_c_wrote(&hosts);
    let out = hosts.run(&hosts.a, FLUSH);
    assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
    refused_with(&out, "session_conflict");
}

/// The same after commands of `a` that read: with its window open they keep
/// `a`'s own log and fetch none.
#[test]
fn a_read_with_a_window_open_brings_no_other_log() {
    let hosts = Hosts::new();
    a_is_stopped_after_c_wrote(&hosts);
    let log = || std::fs::read(hosts.a.session().join("koto-s.state.jsonl")).unwrap();
    let own = log();
    hosts.run(&hosts.a, &["context", "get", "s", "two.md"]);
    hosts.run(&hosts.a, &["status", "s"]);
    assert!(log() == own, "a has its own log");
    let out = hosts.run(&hosts.a, FLUSH);
    assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
    refused_with(&out, "session_conflict");
}

/// `c` reads `k.md` and writes it, and its log doesn't reach the bucket. Its
/// key does, since every command sends its keys before its log.
fn c_writes_without_its_log(hosts: &Hosts, c: &Host, in_window: bool) {
    hosts.read(c, "k.md");
    let log = hosts.at("koto-s.state.jsonl");
    let unwritten = hosts.s3.object(&log);
    if in_window {
        hosts.add_in_window(c, "k.md", "from b");
    }
    hosts.s3.fail("PUT", &log, 500);
    let out = if in_window {
        hosts.run(c, FLUSH)
    } else {
        hosts.try_add(c, "k.md", "from b")
    };
    refused_with(&out, "push_owed");
    hosts.s3.clear_faults();
    assert_eq!(hosts.object("k.md"), "from b");
    assert!(hosts.s3.object(&log) == unwritten, "c's log isn't there");
}

/// The bucket's record and its log are both `a`'s own, and `c`'s value is
/// there all the same. So neither tells `a` that its keys may go up again.
#[test]
fn a_window_flushed_again_leaves_a_value_whose_log_never_came() {
    for (during_the_flush, writes_more) in [(true, false), (false, false), (false, true)] {
        println!("c writes during a's flush: {during_the_flush}; a writes more: {writes_more}");
        let hosts = Hosts::new();
        hosts.a_wrote_last();
        hosts.add_in_window(&hosts.a, "k.md", "from a again");
        let c = hosts.new_host("c");
        if during_the_flush {
            let log = hosts.at("koto-s.state.jsonl");
            let unwritten = hosts.s3.object(&log);
            hosts.s3.hold("PUT", &log, Duration::from_secs(10));
            let mut command = hosts.start(&hosts.a, FLUSH);
            wait_until("a's log is up", || hosts.s3.object(&log) != unwritten);
            c_writes_without_its_log(&hosts, &c, false);
            assert_eq!(hosts.bucket_version()["machine_id"], c.id.as_str());
            let key = hosts.at("version.json");
            hosts.s3.stall("PUT", &key, Duration::from_secs(3));
            wait_until("a's record is up", || {
                hosts.bucket_version()["machine_id"] == hosts.a.id.as_str()
            });
            command.kill().unwrap();
            command.wait().unwrap();
        } else {
            hosts.a_flushes_without_an_answer();
            c_writes_without_its_log(&hosts, &c, true);
        }
        if writes_more {
            hosts.add_in_window(&hosts.a, "other.md", "first");
        }
        let out = hosts.run(&hosts.a, FLUSH);
        assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
        refused_with(&out, "session_conflict");
    }
}

/// `a`'s flush stores its record, is told that it failed, and can't upload
/// another. Then `c` writes the same key, and only the key arrives. `a`'s
/// next flush may not send its own value again.
#[test]
fn a_flush_after_a_refused_repeat_leaves_another_hosts_value() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.add_in_window(&hosts.a, "k.md", "from a again");
    let key = hosts.at("version.json");
    hosts.s3.lose_answer(&key, 500);
    hosts.s3.fail_later("PUT", &key, 500, 2);
    hosts.run(&hosts.a, FLUSH);
    hosts.s3.clear_faults();
    let c = hosts.new_host("c");
    c_writes_without_its_log(&hosts, &c, true);
    let out = hosts.run(&hosts.a, FLUSH);
    assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
}

/// The record of `a`'s flush is stored, its answer is a failure, and the S3
/// client's own repeat of the PUT is refused, since the bucket's record has
/// changed: it is `a`'s now. That is no reason to send anything again. Nor
/// may the batch stay open with a base it can be flushed from, since `c`'s
/// value is there by then and neither the record nor the log shows it.
#[test]
fn a_record_that_arrived_and_was_refused_on_the_repeat_is_sent() {
    for then in ["goes well", "the next upload fails", "the next look fails"] {
        println!("{then}");
        let hosts = Hosts::new();
        hosts.a_wrote_last();
        let before = hosts.bucket_version();
        hosts.add_in_window(&hosts.a, "k.md", "from a again");
        let key = hosts.at("version.json");
        hosts.s3.lose_answer(&key, 500);
        match then {
            "the next upload fails" => hosts.s3.fail_later("PUT", &key, 500, 2),
            "the next look fails" => hosts.s3.fail_later("GET", &key, 500, 1),
            _ => {}
        }
        hosts.s3.clear_requests();
        let out = hosts.run(&hosts.a, FLUSH);
        hosts.s3.clear_faults();
        assert_eq!(number(&hosts.bucket_version()), number(&before) + 1);
        let looked = then != "the next look fails";
        if looked {
            assert!(out.status.success(), "{}", describe(&out));
            let asked = ["LIST", "GET", "PUT", "PUT", "LIST", "GET"];
            assert_eq!(hosts.version_requests(), asked);
            hosts.a_raised(&before);
            assert_eq!(hosts.a.owed(), []);
        } else {
            refused_with(&out, "push_owed");
        }

        let c = hosts.new_host("c");
        c_writes_without_its_log(&hosts, &c, true);
        let out = hosts.run(&hosts.a, FLUSH);
        assert_eq!(hosts.object("k.md"), "from b", "{}", describe(&out));
        if looked {
            assert!(out.status.success(), "{}", describe(&out));
        } else {
            refused_with(&out, "session_conflict");
        }
    }
}

/// The same, once an earlier try of the flush had met a write of `b`: the
/// record is up, and what `a` hasn't read stays noted.
#[test]
fn a_record_that_arrived_and_was_refused_keeps_the_note() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.add_in_window(&hosts.a, "k.md", "from a again");
    let key = hosts.at("version.json");
    let theirs = hosts.after_writes_of_b(1);
    hosts.s3.put_after("GET", &key, &key, &theirs);
    // The first try and its repeat are refused. The second is stored.
    hosts.s3.lose_answer_later(&key, 500, 2);
    hosts.s3.fail_later("PUT", &key, 500, 4);
    let theirs: Value = serde_json::from_slice(&theirs).unwrap();

    hosts.ok(&hosts.a, FLUSH);
    hosts.s3.clear_faults();
    assert_eq!(hosts.a.owed(), []);
    assert_eq!(number(&hosts.bucket_version()), number(&theirs) + 1);
    hosts.a_raised_over_news(&theirs);
    let out = hosts.try_add(&hosts.a, "k.md", "from a");
    refused_with(&out, "session_conflict");
    assert_eq!(hosts.object("k.md"), "from a again");
}

/// The same in a resolve, which otherwise clears the note: the write that
/// turned up in its first try came after what it settled.
#[test]
fn a_resolve_whose_record_arrived_and_was_refused_keeps_the_note() {
    for keep in ["local", "remote"] {
        println!("{keep}");
        let hosts = Hosts::new();
        hosts.a_writes_unsent(Held::Offline);
        hosts.a_sends(Sent::ByFlush);
        let version = number(&hosts.bucket_version()) + 1;
        let record = json!({
            "version": version,
            "last_sync_base": version,
            "machine_id": hosts.a.id,
        });
        let key = hosts.at("version.json");
        let theirs = serde_json::to_vec(&record).unwrap();
        hosts.s3.put_after("GET", &key, &key, &theirs);
        // The first try and its repeat are refused. The second is stored.
        hosts.s3.lose_answer_later(&key, 500, 2);
        hosts.s3.fail_later("PUT", &key, 500, 4);

        hosts.ok(&hosts.b, &["session", "resolve", "s", "--keep", keep]);
        hosts.s3.clear_faults();
        assert_eq!(number(&hosts.bucket_version()), version + 1);
        hosts.has_news(&hosts.b, &hosts.bucket_version());
        let out = hosts.try_add(&hosts.b, "k.md", "from b");
        refused_with(&out, "session_conflict");
    }
}

/// Refused by a record of its own that isn't the one it sent, `a` takes no
/// new base from it: the upload after that fails, and the batch may not be
/// flushed from there.
#[test]
fn a_refused_record_that_isnt_the_one_sent_gives_no_base() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.add_in_window(&hosts.a, "k.md", "from a again");
    let key = hosts.at("version.json");
    let mut like_it = hosts.a.version();
    let base = like_it["last_sync_base"].clone();
    like_it["last_sync_base"] = json!(0);
    let like_it = serde_json::to_vec(&like_it).unwrap();
    hosts.s3.put_after("GET", &key, &key, &like_it);
    hosts.s3.fail_later("PUT", &key, 500, 2);
    let out = hosts.run(&hosts.a, FLUSH);
    hosts.s3.clear_faults();
    refused_with(&out, "push_owed");
    assert_eq!(hosts.a.version()["last_sync_base"], base);

    let c = hosts.new_host("c");
    c_writes_without_its_log(&hosts, &c, true);
    let out = hosts.run(&hosts.a, FLUSH);
    refused_with(&out, "session_conflict");
    assert_eq!(hosts.object("k.md"), "from b");
}

/// `c` writes between `a`'s log and `a`'s record, and nobody is stopped. All
/// of `a`'s flush is up, so it succeeds; `a`'s next write meets `c`'s.
#[test]
fn a_write_during_a_flush_is_news_to_the_host_that_flushed() {
    let hosts = Hosts::new();
    let (mut command, _) = c_writes_during_a_flush_of_a(&hosts);
    let theirs = hosts.bucket_version();
    assert!(command.wait().unwrap().success());
    assert_eq!(hosts.a.owed(), []);
    let now = hosts.bucket_version();
    assert!(number(&now) > number(&theirs), "{theirs} before, {now} now");
    a_learns_of_c(&hosts);
}

/// What another host writes while `a` owes only its record is news to `a`,
/// whatever number that record then gets.
#[test]
fn a_record_sent_late_hides_no_write_from_its_own_host() {
    let hosts = Hosts::new();
    a_owes_its_record_only(&hosts);
    c_writes(&hosts, &hosts.new_host("c"));
    a_learns_of_c(&hosts);
}

/// `c`'s key and record are there and its log isn't, and `a`'s record goes
/// up over `c`'s. So nothing in the bucket tells of `c`'s write any more, and
/// only `a`'s own note does.
#[test]
fn a_record_sent_over_a_write_without_a_log_hides_nothing() {
    // In the last, `a` counted more writes than `c`, so its number needs no
    // raising.
    for what in [
        "",
        "offline add",
        "other process",
        "stop before",
        "stop after",
        "stop after, ahead",
    ] {
        println!("{what}");
        let hosts = Hosts::new();
        a_owes_its_record_only(&hosts);
        c_writes_without_its_log(&hosts, &hosts.new_host("c"), false);
        let mut theirs = hosts.bucket_version();
        let key = hosts.at("version.json");
        if what == "stop before" {
            // `c` writes the record once more, so `a`'s upload is refused,
            // and `a` waits for that answer when it is stopped.
            theirs["version"] = json!(number(&theirs) + 1);
            let record = serde_json::to_vec(&theirs).unwrap();
            hosts.s3.put_after("GET", &key, &key, &record);
        }
        let write = "--offline context add s other.md --from-file first";
        let write: Vec<&str> = write.split(' ').collect();
        match what {
            "other process" => hosts.s3.hold("PUT", &key, Duration::from_secs(2)),
            "stop before" | "stop after" | "stop after, ahead" => {
                hosts.s3.hold("PUT", &key, Duration::from_secs(30));
            }
            _ => {}
        }
        if what.ends_with("ahead") {
            for _ in 0..3 {
                hosts.ok(&hosts.a, &write);
            }
            assert!(number(&hosts.a.version()) > number(&theirs));
        }
        hosts.s3.clear_requests();
        let mut command = hosts.start(&hosts.a, FLUSH);
        match what {
            "stop before" => wait_until("an upload of the record", || {
                hosts.version_requests().iter().any(|r| r == "PUT")
            }),
            "stop after" | "stop after, ahead" | "other process" => {
                wait_until("a's record is up", || hosts.bucket_version() != theirs);
            }
            _ => {}
        }
        if what.starts_with("stop") {
            command.kill().unwrap();
            command.wait().unwrap();
            assert_eq!(hosts.bucket_version() == theirs, what == "stop before");
            hosts.s3.clear_faults();
        } else {
            if what == "other process" {
                hosts.ok(&hosts.a, &write);
            }
            assert!(command.wait().unwrap().success());
        }
        if what == "offline add" {
            hosts.ok(&hosts.a, &write);
        }
        hosts.a_sends(Sent::ByFlush);
        hosts.a_raised_over_news(&theirs);
        a_learns_of_c(&hosts);

        hosts.a_resolves();
        assert_eq!(hosts.a.version(), hosts.bucket_version(), "settled");
        hosts.add(&hosts.a, "k.md", "from a again");
    }
}

/// The record goes up all the same, so `c` learns of `a`'s write too, and
/// nothing is owed any more. A read of `a` in between changes nothing.
#[test]
fn a_record_sent_late_tells_both_hosts() {
    for reads in [false, true] {
        println!("a reads in between: {reads}");
        let hosts = Hosts::new();
        a_owes_its_record_only(&hosts);
        let c = hosts.new_host("c");
        c_writes(&hosts, &c);
        let theirs = hosts.bucket_version();
        if reads {
            hosts.read(&hosts.a, "two.md");
            let log = |host: &Host| std::fs::read(host.session().join("koto-s.state.jsonl"));
            assert_eq!(log(&hosts.a).unwrap(), log(&c).unwrap(), "a has c's log");
        }
        hosts.ok(&hosts.a, FLUSH);
        assert_eq!(hosts.a.owed(), []);
        let now = hosts.bucket_version();
        assert!(number(&now) > number(&theirs), "{theirs} before, {now} now");
        hosts.s3.clear_requests();
        hosts.ok(&hosts.a, FLUSH);
        assert_eq!(hosts.version_requests(), [""; 0], "nothing is owed");
        assert_eq!(hosts.a.version()["version"], now["version"]);
        let out = hosts.try_add(&hosts.a, "k.md", "from a");
        let told = String::from_utf8_lossy(&out.stderr);
        assert!(
            told.contains("don't say which side is newer"),
            "the record in the bucket is a's own, at a's number: {}",
            describe(&out)
        );
        a_learns_of_c(&hosts);
        refused_with(&hosts.try_add(&c, "k.md", "from b"), "session_conflict");
    }
}

/// The way out the guide names. `a` reads every key and keeps its own copy:
/// that has what both wrote. Of the key both wrote it is the later value.
#[test]
fn reading_the_keys_before_keeping_this_side_keeps_both_hosts_writes() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    let c = hosts.new_host("c");
    hosts.read(&c, "k.md");
    hosts.add(&c, "k.md", "from b");
    hosts.add(&c, "two.md", "from b");
    hosts.add(&c, "c.md", "from b");
    // One read brings the log, so the logs don't part. The other keys as `c`
    // wrote them aren't here yet.
    hosts.read(&hosts.a, "c.md");
    for key in ["k.md", "a.md"] {
        let add = [
            "--offline",
            "context",
            "add",
            "s",
            key,
            "--from-file",
            "from a again",
        ];
        hosts.ok(&hosts.a, &add);
    }
    hosts.ok(&hosts.a, FLUSH);
    let out = hosts.try_add(&hosts.a, "other.md", "first");
    refused_with(&out, "session_conflict");

    let listed = hosts.ok(&hosts.a, &["context", "list", "s"]);
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    for key in ["k.md", "two.md", "a.md", "c.md"] {
        assert!(listed.contains(key), "{key} is missing: {listed}");
        hosts.read(&hosts.a, key);
    }
    hosts.a_resolves();
    let fresh = hosts.new_host("d");
    for (key, value) in [
        ("k.md", "from a again"),
        ("a.md", "from a again"),
        ("two.md", "from b"),
        ("c.md", "from b"),
    ] {
        assert_eq!(hosts.object(key), value, "{key}");
        let read = hosts.ok(&fresh, &["context", "get", "s", key]);
        assert_eq!(String::from_utf8_lossy(&read.stdout).trim(), value, "{key}");
    }
    hosts.add(&hosts.a, "other.md", "first");
}

/// The other conflict, which main has in the same way: `a` writes late without
/// having read anything `b` wrote, so each log has an event the other lacks.
/// The flush is refused, but `a`'s key and its list are in the bucket by then:
/// `b`'s value of that key is gone there, and `b`'s other key is off the list.
/// Neither side of the resolve undoes that. `--keep local` also drops `b`'s
/// events, its tick among them.
#[test]
fn a_late_write_beside_an_unread_one_is_the_conflict_of_the_two_logs() {
    for keep in ["local", "remote"] {
        for held in [Held::Offline, Held::Unreachable] {
            println!("{keep}, {held:?}");
            let hosts = Hosts::new();
            hosts.ok(&hosts.b, &["session", "resolve", "s", "--keep", "local"]);
            hosts.add(&hosts.b, "k.md", "from b");
            hosts.add(&hosts.b, "b.md", "from b");
            let ticked = hosts.tick(&hosts.b);
            assert!(ticked.status.success(), "{}", describe(&ticked));
            let theirs = hosts.bucket_version();
            hosts.a_writes_unsent(held);

            let out = hosts.run(&hosts.a, FLUSH);
            refused_with(&out, "session_conflict");
            let told = String::from_utf8_lossy(&out.stderr);
            assert!(told.contains("has diverged between this host's log"));
            assert!(!told.contains("which side is newer"), "{told}");
            assert_eq!(hosts.bucket_version(), theirs, "no record went up");
            assert_eq!(hosts.object("k.md"), "from a", "the key did");

            hosts.ok(&hosts.a, &["session", "resolve", "s", "--keep", keep]);
            assert_eq!(hosts.a.owed(), []);
            let log = hosts.s3.object(&hosts.at("koto-s.state.jsonl")).unwrap();
            let log = String::from_utf8(log).unwrap();
            assert_eq!(
                log.contains("evidence_submitted"),
                keep == "remote",
                "{log}"
            );
            let fresh = hosts.new_host("d");
            hosts.read(&fresh, "k.md");
            let copy = std::fs::read_to_string(fresh.session().join("ctx/k.md"));
            assert_eq!(copy.unwrap(), "from a");
            let listed = |host: &Host| {
                let out = hosts.ok(host, &["context", "list", "s"]);
                String::from_utf8_lossy(&out.stdout).into_owned()
            };
            assert!(!listed(&fresh).contains("b.md"), "{}", listed(&fresh));
            assert_eq!(hosts.object("b.md"), "from b", "only the list lacks it");
            // The host that wrote it still reads it.
            let read = hosts.ok(&hosts.b, &["context", "get", "s", "b.md"]);
            assert_eq!(String::from_utf8_lossy(&read.stdout).trim(), "from b");

            // What's missing or wrong is added again.
            hosts.add(&hosts.a, "b.md", "from b");
            hosts.add(&hosts.a, "k.md", "from b");
            let fresh = hosts.new_host("f");
            for key in ["k.md", "b.md"] {
                let read = hosts.ok(&fresh, &["context", "get", "s", key]);
                assert_eq!(String::from_utf8_lossy(&read.stdout).trim(), "from b");
            }
        }
    }
}

/// A flush leaves a record it can't read alone and names the way out, which
/// works for either side.
#[test]
fn a_record_that_doesnt_parse_is_left_alone_and_a_resolve_replaces_it() {
    for keep in ["local", "remote"] {
        println!("{keep}");
        let hosts = Hosts::new();
        hosts.a_writes_unsent(Held::Offline);
        let key = hosts.at("version.json");
        hosts.s3.put(&key, b"not a record");
        let out = hosts.run(&hosts.a, FLUSH);
        let object = refused_with(&out, "push_owed");
        assert_eq!(object["push_command"], "koto session flush s");
        let told = String::from_utf8_lossy(&out.stderr);
        assert!(told.contains("koto session resolve"), "{}", describe(&out));
        assert_eq!(hosts.s3.object(&key).unwrap(), b"not a record");

        hosts.ok(&hosts.a, &["session", "resolve", "s", "--keep", keep]);
        assert_eq!(hosts.bucket_version()["machine_id"], hosts.a.id.as_str());
        assert_eq!(hosts.object("k.md"), "from a");
        assert_eq!(hosts.a.owed(), []);
        hosts.add(&hosts.a, "other.md", "first");
    }
}

/// The record went up without its answer, and the next flush couldn't send
/// the number after it. The bucket's number is still `a`'s own.
#[test]
fn a_lost_answer_and_a_failed_upload_leave_no_conflict_with_oneself() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.a_writes_unsent(Held::Offline);
    let stored = hosts.a_flushes_without_an_answer();
    hosts.s3.fail("PUT", &hosts.at("version.json"), 500);
    let out = hosts.run(&hosts.a, FLUSH);
    refused_with(&out, "push_owed");
    hosts.s3.clear_faults();
    assert!(number(&hosts.a.version()) > number(&stored));

    hosts.a_goes_on("window");
    hosts.a_raised(&stored);
}

#[test]
fn a_flush_that_owes_nothing_raises_nothing() {
    let hosts = Hosts::new();
    let bucket = hosts.bucket_version();
    for host in [&hosts.a, &hosts.b] {
        let here = host.version();
        hosts.ok(host, FLUSH);
        assert_eq!(host.version(), here);
    }
    assert_eq!(hosts.bucket_version(), bucket);
    // `b` holds that number, so it may still write.
    hosts.add(&hosts.b, "six.md", "first");
}

/// A store that refuses conditions gets the record without one, and the
/// command says that nothing was checked.
#[test]
fn a_store_without_conditional_writes_gets_the_raised_record() {
    let hosts = Hosts::new();
    let before = hosts.bucket_version();
    hosts.a_writes_unsent(Held::Offline);
    // rust-s3 sends a refused request once more by itself.
    hosts
        .s3
        .fail_times("PUT", &hosts.at("version.json"), 501, 2);
    let out = hosts.ok(&hosts.a, FLUSH);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("doesn't support conditional writes")
            && stderr.contains("the version record"),
        "{}",
        describe(&out)
    );
    hosts.a_raised_over_news(&before);
}

/// The bucket lists the record and answers 404 for it. It is sent without a
/// condition, as it always was, and the command says so.
#[test]
fn a_record_that_is_listed_and_cant_be_read_is_replaced_with_a_warning() {
    let hosts = Hosts::new();
    hosts.a_writes_unsent(Held::Offline);
    hosts.s3.fail("GET", &hosts.at("version.json"), 404);
    let out = hosts.ok(&hosts.a, FLUSH);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("answers 404") && stderr.contains("the version record"),
        "{}",
        describe(&out)
    );
    assert_eq!(hosts.bucket_version(), hosts.a.version());
    assert_eq!(hosts.a.owed(), []);
}

/// `b` meets the conflict and settles it while `a` writes again: the number
/// the resolve chose is `a`'s or below it by the time it goes up, or still
/// above it when `b` had counted writes of its own. `b` can't know what `a`
/// wrote, so its next write is refused, until a resolve that nobody disturbs.
#[test]
fn a_resolve_during_another_hosts_write_doesnt_turn_the_version_back() {
    for (keep, writes, unsent) in [
        ("local", 1, 0),
        ("local", 3, 0),
        ("local", 1, 4),
        ("remote", 1, 0),
        ("remote", 3, 0),
        ("remote", 1, 4),
    ] {
        println!("{keep}, {writes}, {unsent}");
        let hosts = Hosts::new();
        for _ in 0..unsent {
            let add = ["context", "add", "s", "other.md", "--from-file", "first"];
            let args: Vec<&str> = std::iter::once("--offline").chain(add).collect();
            hosts.ok(&hosts.b, &args);
        }
        hosts.a_writes_unsent(Held::Offline);
        hosts.a_sends(Sent::ByFlush);
        let version = number(&hosts.bucket_version()) + writes;
        let record = json!({
            "version": version,
            "last_sync_base": version,
            "machine_id": hosts.a.id,
        });
        let key = hosts.at("version.json");
        hosts
            .s3
            .put_after("GET", &key, &key, &serde_json::to_vec(&record).unwrap());
        hosts.ok(&hosts.b, &["session", "resolve", "s", "--keep", keep]);
        let now = hosts.bucket_version();
        assert!(number(&now) > version, "{version} before, {now} now");
        hosts.has_news(&hosts.b, &now);
        // The bucket's side leaves what this host still owed marked as owed.
        if keep == "local" || unsent == 0 {
            assert_eq!(hosts.b.owed(), []);
        }
        let out = hosts.try_add(&hosts.b, "k.md", "from b");
        refused_with(&out, "session_conflict");
        hosts.ok(&hosts.b, &["session", "resolve", "s", "--keep", keep]);
        hosts.add(&hosts.b, "k.md", "from b");
    }
}

/// Another host takes the very number a resolve of `b` was about to send, and
/// the upload over it fails. With the note gone, as after an older koto that
/// sent nothing, this koto still finds the other host's write in the numbers.
/// An older koto itself isn't stopped by them, and isn't run here.
#[test]
fn a_failed_resolve_shows_another_hosts_write_without_the_note() {
    let hosts = Hosts::new();
    hosts.a_writes_unsent(Held::Offline);
    hosts.a_sends(Sent::ByFlush);
    let version = number(&hosts.bucket_version()) + 1;
    let record = json!({
        "version": version,
        "last_sync_base": version,
        "machine_id": hosts.a.id,
    });
    let key = hosts.at("version.json");
    let record = serde_json::to_vec(&record).unwrap();
    hosts.s3.put_after("GET", &key, &key, &record);
    // The first try and its repeat are refused, the second try fails.
    hosts.s3.fail_later("PUT", &key, 500, 2);
    let resolve = ["session", "resolve", "s", "--keep", "local"];
    let out = hosts.run(&hosts.b, &resolve);
    hosts.s3.clear_faults();
    assert!(!out.status.success(), "{}", describe(&out));
    assert_eq!(number(&hosts.bucket_version()), version);

    let path = hosts.b.session().join("version.json");
    let mut here = hosts.b.version();
    assert_eq!(here["unread"], json!(true));
    here.as_object_mut().unwrap().remove("unread");
    std::fs::write(&path, here.to_string()).unwrap();
    let out = hosts.try_add(&hosts.b, "k.md", "from b");
    refused_with(&out, "session_conflict");
}

/// A write that is sent at once takes the record the check before it read:
/// no request more than before. A late one reads the record for itself.
#[test]
fn an_online_write_reads_the_bucket_s_record_once() {
    let hosts = Hosts::new();
    hosts.a_wrote_last();
    hosts.a_writes_unsent(Held::Offline);
    hosts.s3.clear_requests();
    hosts.a_sends(Sent::ByFlush);
    assert_eq!(hosts.version_requests(), ["LIST", "GET", "PUT"]);

    hosts.s3.clear_requests();
    hosts.add(&hosts.a, "other.md", "first");
    assert_eq!(hosts.version_requests(), ["LIST", "GET", "PUT"]);

    hosts.s3.clear_requests();
    let out = hosts.tick(&hosts.a);
    assert!(out.status.success(), "{}", describe(&out));
    let puts = |r: &&String| *r == "PUT";
    let requests = hosts.version_requests();
    assert_eq!(requests.iter().filter(puts).count(), 1, "{requests:?}");
    assert_eq!(requests.last().map(String::as_str), Some("PUT"));
}
