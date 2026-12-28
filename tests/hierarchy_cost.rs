//! The cost of `koto session hierarchy <session> --json` doesn't grow with
//! the sessions in the store that have nothing to do with the one asked
//! about (koto#843). A small hierarchy is asked about once on its own and
//! once beside many unrelated sessions, each holding decisions of its own.
//! The second answer is the first, and on Linux the command opens none of
//! the unrelated sessions' decision bodies: an inotify watch on a sample of
//! their `ctx/koto/decisions/` directories sees each file opened there. A
//! light scan of an unrelated session lists that directory and reads
//! nothing in it.
//!
//! A release build adds 10,000 unrelated sessions and holds the query to
//! its stated bound (DESIGN-session-retention.md, Decision 3): a multiple of
//! what a plain read of the same store takes in the same run, so a slow
//! machine slows both. A debug build adds 300 and checks only the answer and
//! the bodies opened, so the default suite stays fast, as
//! `tests/retention_cost.rs` does.

#![cfg(unix)]

#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use koto::session::context::ContextStore;
use koto::session::local::LocalBackend;
use serde_json::{json, Value};

const TEMPLATE: &str = r#"---
name: scope
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: done
        when:
          status: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

const RELEASE: bool = !cfg!(debug_assertions);

/// Unrelated sessions added beside the hierarchy.
const UNRELATED: usize = if RELEASE { 10_000 } else { 300 };

/// Unrelated sessions whose decision directories are watched (Linux only).
#[cfg(target_os = "linux")]
const WATCHED: usize = 200;

/// How many times the query and the calibration read are each timed, in
/// turn. The fastest of each is compared, so one run the machine slowed
/// decides nothing (koto#1179).
const ROUNDS: usize = 3;

/// The most the query may take at 10,000 unrelated sessions, as a multiple
/// of [`calibrate`] on the same store. Measured on one machine with four
/// cores, it takes 2.6 to 2.8 times that when quiet and up to 3.0 with
/// twelve busy loops beside it, where its own time triples. The bound is one
/// and a half times that 3.0, room for a machine where the two kinds of work
/// compare differently; every run prints its ratio.
///
/// What it catches there: two more scans of the whole store in every query
/// (6.1 to 6.3) always failed. One more reads 4.3 to 4.6 and may pass or
/// fail. 225 ms added to every query failed only just (4.5 to 4.6), 200 ms
/// passed. The first query reads a store nothing has read yet and is the
/// slowest, so a slowdown of that run alone passes.
const MOST_TIMES_CALIBRATION: f64 = 4.5;

/// Each unrelated session's decision bodies carry this much rationale,
/// just under the 4,096 bytes a recorded reason may hold.
const RATIONALE_BYTES: usize = 4_000;

/// Decision bodies in each unrelated session.
const BODIES: usize = 6;

fn iso(t: SystemTime) -> String {
    koto::engine::types::iso8601_at(t)
}

fn event(seq: usize, t: SystemTime, kind: &str, payload: Value) -> String {
    json!({"seq": seq, "timestamp": iso(t), "type": kind, "payload": payload}).to_string()
}

/// Write one session's log: header, then the events.
fn write_log(
    base: &Path,
    name: &str,
    hash: &str,
    created: SystemTime,
    extra: Value,
    events: &[String],
) {
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let mut header = json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": hash,
        "created_at": iso(created),
        "session_id": format!("id-{name}"),
    });
    for (k, v) in extra.as_object().unwrap() {
        header[k] = v.clone();
    }
    let mut text = header.to_string();
    text.push('\n');
    for e in events {
        text.push_str(e);
        text.push('\n');
    }
    std::fs::write(dir.join(format!("koto-{name}.state.jsonl")), text).unwrap();
}

struct Store {
    tmp: tempfile::TempDir,
    base: PathBuf,
    template: String,
    hash: String,
    long_ago: SystemTime,
}

impl Store {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        std::fs::create_dir_all(&base).unwrap();
        // koto takes a recorded template only from a cache, so it goes in the
        // one of the scratch home's koto root.
        let tdir = tmp.path().join(".koto").join("cache");
        std::fs::create_dir_all(&tdir).unwrap();
        std::fs::write(tdir.join("scope.md"), TEMPLATE).unwrap();
        let (template, hash) =
            koto::cache::compile_cached_into(&tdir.join("scope.md"), &tdir, true).unwrap();
        Store {
            base,
            template: template.to_string_lossy().into_owned(),
            hash,
            long_ago: SystemTime::now() - Duration::from_secs(30 * 86_400),
            tmp,
        }
    }

    fn session(&self, base: &Path, name: &str, parent: Option<&str>, running: bool) {
        let mut events = vec![
            event(
                1,
                self.long_ago,
                "workflow_initialized",
                json!({"template_path": self.template, "variables": {}}),
            ),
            event(
                2,
                self.long_ago,
                "transitioned",
                json!({"from": null, "to": "work", "condition_type": "auto"}),
            ),
        ];
        if !running {
            events.push(event(
                3,
                self.long_ago,
                "transitioned",
                json!({"from": "work", "to": "done", "condition_type": "auto"}),
            ));
        }
        let extra = match parent {
            Some(p) => json!({"parent_workflow": p}),
            None => json!({}),
        };
        write_log(base, name, &self.hash, self.long_ago, extra, &events);
    }

    fn link(&self, base: &Path, holder: &str, kind: &str, peer: &str) {
        let body = json!({"v": 1, "session": peer, "session_id": format!("id-{peer}"),
                          "workspace": null, "at": iso(self.long_ago)});
        LocalBackend::with_base_dir(base.to_path_buf())
            .add_with_writer(
                holder,
                &format!("koto/links/{kind}/{peer}"),
                body.to_string().as_bytes(),
                "koto",
            )
            .unwrap();
    }

    fn koto(&self, base: &Path) -> Command {
        let mut cmd = koto_command::koto_std();
        cmd.env_remove("KOTO_SESSION_BACKEND")
            .env_remove("KOTO_RETENTION_KEEP")
            .env_remove("KOTO_RETENTION_IDLE_PERIOD")
            .env_remove("KOTO_RETENTION_STALE_AFTER")
            .env("HOME", self.tmp.path())
            .env("KOTO_SESSIONS_BASE", base)
            .current_dir(self.tmp.path());
        cmd
    }

    fn record(&self, base: &Path, name: &str, rationale: &str) {
        let data = json!({"choice": "keep", "rationale": rationale}).to_string();
        let file = self.tmp.path().join("decision.json");
        std::fs::write(&file, data).unwrap();
        let out = self
            .koto(base)
            .args(["decisions", "record", name, "--with-data"])
            .arg(format!("@{}", file.display()))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Run `koto` on `base` with `args`, which must succeed; returns its
    /// output as JSON.
    fn ok(&self, base: &Path, args: &[&str]) -> Value {
        let out = self.koto(base).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Raise an open question in `name`, addressed to a person: an
    /// undecided attempt first, then the question citing it and carrying
    /// the packet of shaped content, which is then stored.
    fn escalate(&self, base: &Path, name: &str) {
        let attempt = self.ok(
            base,
            &[
                "decisions",
                "record",
                name,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                "what=q1",
                "--subject",
                "result=undecided",
                "--by",
                "session",
            ],
        );
        let basis = format!("{name}:{}", attempt["id"].as_str().unwrap());
        let content =
            prompt_fixture::content("what about q1?", &["yes".to_string(), "no".to_string()]);
        let packet = format!("packet={}", prompt_fixture::packet(&content));
        let raised = self.ok(
            base,
            &[
                "decisions",
                "record",
                name,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--by",
                "session",
                "--subject",
                "question=q1",
                "--subject",
                "text=what about q1?",
                "--subject",
                "recipient=person:owner",
                "--subject",
                &packet,
                "--basis",
                &basis,
            ],
        );
        let file = self.tmp.path().join("content.json");
        std::fs::write(&file, &content).unwrap();
        self.ok(
            base,
            &[
                "decisions",
                "content",
                "write",
                name,
                raised["id"].as_str().unwrap(),
                "--file",
                file.to_str().unwrap(),
            ],
        );
    }

    /// The hierarchy asked about: a running root holding a decision and an
    /// open question, three children it dispatched, and a grandchild under
    /// the first by koto lineage. The question is what makes the read look
    /// at decisions at all.
    fn hierarchy(&self) {
        let base = &self.base;
        self.session(base, "h-root", None, true);
        self.record(base, "h-root", "the hierarchy's own decision");
        self.escalate(base, "h-root");
        for c in 1..=3 {
            let child = format!("h-{c}");
            self.session(base, &child, None, false);
            self.link(base, &child, "dispatched-by", "h-root");
        }
        self.session(base, "h-4", Some("h-1"), false);
    }

    /// `count` finished sessions joined to nothing, each holding
    /// [`BODIES`] decisions. One body is recorded through the binary, in a
    /// seed store, and copied into each session under its own name and id
    /// and the body's own decision ids.
    fn unrelated(&self, count: usize) {
        let seed_base = self.tmp.path().join("seed");
        std::fs::create_dir_all(&seed_base).unwrap();
        self.session(&seed_base, "seed", None, true);
        self.record(&seed_base, "seed", &"r".repeat(RATIONALE_BYTES));
        // Decision bodies are files under `ctx/koto/decisions/`, outside the
        // context manifest, named by their ids.
        let area = |base: &Path, name: &str| base.join(name).join("ctx/koto/decisions");
        let seed: Vec<Value> = std::fs::read_dir(area(&seed_base, "seed"))
            .expect("the seed's decision was written as a body")
            .map(|e| serde_json::from_slice(&std::fs::read(e.unwrap().path()).unwrap()).unwrap())
            .collect();
        assert_eq!(seed.len(), 1, "the seed holds one decision");
        let seed = &seed[0];
        assert!(
            seed.to_string().len() > RATIONALE_BYTES,
            "the seed's body carries its rationale: {seed}"
        );
        for i in 0..count {
            let name = format!("u-{i}");
            self.session(&self.base, &name, None, false);
            let dir = area(&self.base, &name);
            std::fs::create_dir_all(&dir).unwrap();
            for n in 1..=BODIES {
                let id = format!("{n:012}");
                let mut body = seed.clone();
                body["id"] = json!(id);
                body["session"]["name"] = json!(name);
                body["session"]["id"] = json!(format!("id-{name}"));
                std::fs::write(dir.join(&id), body.to_string()).unwrap();
            }
        }
    }
}

/// Files opened in a set of watched directories, through inotify. Opening
/// a directory to list it is not counted.
#[cfg(target_os = "linux")]
struct Opens {
    fd: libc::c_int,
}

#[cfg(target_os = "linux")]
impl Opens {
    fn watch(dirs: &[PathBuf]) -> Self {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: plain syscalls on a descriptor this struct owns; each
        // path is a NUL-terminated copy that outlives its call.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(
            fd >= 0,
            "inotify_init1: {}",
            std::io::Error::last_os_error()
        );
        for dir in dirs {
            let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
            let wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) };
            assert!(
                wd >= 0,
                "inotify_add_watch {}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            );
        }
        Opens { fd }
    }

    /// File opens seen since the last call.
    fn take(&self) -> usize {
        const HEAD: usize = std::mem::size_of::<libc::inotify_event>();
        let mut opened = 0;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // SAFETY: reads into a buffer of the length given.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                let err = std::io::Error::last_os_error();
                assert!(
                    n == 0 || err.kind() == std::io::ErrorKind::WouldBlock,
                    "inotify read: {err}"
                );
                return opened;
            }
            let mut at = 0;
            while at + HEAD <= n as usize {
                // SAFETY: the kernel wrote a whole event at `at`.
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(buf[at..].as_ptr().cast()) };
                assert_eq!(ev.mask & libc::IN_Q_OVERFLOW, 0, "inotify queue overflowed");
                if ev.mask & libc::IN_OPEN != 0 && ev.mask & libc::IN_ISDIR == 0 {
                    opened += 1;
                }
                at += HEAD + ev.len as usize;
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Opens {
    fn drop(&mut self) {
        // SAFETY: closes the descriptor this struct owns, once.
        unsafe { libc::close(self.fd) };
    }
}

struct Answer {
    stdout: Vec<u8>,
    took: Duration,
}

fn ask(store: &Store) -> Answer {
    let mut cmd = store.koto(&store.base);
    cmd.args(["session", "hierarchy", "h-4", "--json"]);
    let started = Instant::now();
    let out = cmd.output().unwrap();
    let took = started.elapsed();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Answer {
        stdout: out.stdout,
        took,
    }
}

/// The calibration read: the least a light scan of the store under `base`
/// can do. It calls none of koto's code, so a change to koto can't change its
/// cost. For each session it reads and parses the log's first line and lists
/// everything under `ctx/koto/`. It opens no file there: the watch on the
/// decision bodies covers this read too, and would blame the query for it.
/// Dot entries under `base` aren't sessions, as in koto's own listing.
/// Returns how long it took and how many sessions it read.
fn calibrate(base: &Path) -> (Duration, usize) {
    fn list(dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                list(&entry.path());
            }
        }
    }
    let started = Instant::now();
    let mut sessions = 0;
    for entry in std::fs::read_dir(base).unwrap() {
        let dir = entry.unwrap().path();
        let name = dir.file_name().unwrap().to_str().unwrap();
        // The store's change file lies beside the sessions.
        if name.starts_with('.') || !dir.is_dir() {
            continue;
        }
        let path = dir.join(format!("koto-{name}.state.jsonl"));
        let log = std::fs::File::open(&path)
            .unwrap_or_else(|e| panic!("the calibration read of {}: {e}", path.display()));
        let mut header = String::new();
        BufReader::new(log).read_line(&mut header).unwrap();
        let header: Value = serde_json::from_str(&header).unwrap();
        assert_eq!(header["workflow"], *name);
        list(&dir.join("ctx/koto"));
        sessions += 1;
    }
    (started.elapsed(), sessions)
}

#[test]
fn the_hierarchy_read_does_not_grow_with_unrelated_sessions() {
    let store = Store::new();
    store.hierarchy();
    // A first run of a freshly built binary can pay for the OS checking it,
    // which isn't the query's cost.
    store.koto(&store.base).arg("version").output().unwrap();
    let alone = ask(&store);
    let v: Value = serde_json::from_slice(&alone.stdout).unwrap();
    assert_eq!(v["members"].as_array().unwrap().len(), 5, "{v}");

    store.unrelated(UNRELATED);
    #[cfg(target_os = "linux")]
    let (opens, watched) = {
        let dirs: Vec<PathBuf> = (0..UNRELATED)
            .step_by(UNRELATED.div_ceil(WATCHED))
            .map(|i| store.base.join(format!("u-{i}")).join("ctx/koto/decisions"))
            .collect();
        (Opens::watch(&dirs), dirs.len())
    };
    let mut beside = Vec::new();
    let mut calibration = Vec::new();
    for _ in 0..ROUNDS {
        beside.push(ask(&store));
        let (took, sessions) = calibrate(&store.base);
        assert_eq!(
            sessions,
            5 + UNRELATED,
            "the calibration read every session"
        );
        calibration.push(took);
    }

    #[cfg(target_os = "linux")]
    {
        let opened = opens.take();
        assert_eq!(
            opened, 0,
            "the hierarchy read's work grows with the number of unrelated sessions in the store: \
             it opened {opened} decision bodies in {watched} watched unrelated sessions of \
             {UNRELATED}, where a light scan opens none"
        );
    }
    // Every field but the clock reading is the same answer.
    let answer = |m: &Answer| {
        let mut v: Value = serde_json::from_slice(&m.stdout).unwrap();
        v.as_object_mut().unwrap().remove("now");
        v
    };
    for m in &beside {
        assert_eq!(
            answer(m),
            answer(&alone),
            "unrelated sessions changed the hierarchy's answer"
        );
    }

    let took: Vec<Duration> = beside.iter().map(|m| m.took).collect();
    let query = *took.iter().min().unwrap();
    let least = *calibration.iter().min().unwrap();
    let times = query.as_secs_f64() / least.as_secs_f64();
    eprintln!(
        "hierarchy cost: {UNRELATED} unrelated sessions; alone {:?}; beside them {took:?}; \
         calibration {calibration:?}; fastest over fastest {times:.2}",
        alone.took
    );
    if RELEASE {
        assert!(
            times < MOST_TIMES_CALIBRATION,
            "the query's fastest run took {query:?} beside {UNRELATED} unrelated sessions, \
             {times:.2} times the {least:?} of the fastest calibration read of the same store, \
             over its bound of {MOST_TIMES_CALIBRATION} (queries {took:?}; calibration {calibration:?}). \
             Look for work the query now does for each unrelated session, and check that \
             `calibrate` still reads the store as koto lays it out"
        );
    }
}

/// The work behind the answer, counted where the read is made: every
/// session is scanned light, and only the hierarchy's members have their
/// logs and decisions read, however many unrelated sessions hold decisions
/// beside them. A judge that isn't scoped (`prune`'s) still reads every
/// session's decisions.
#[test]
fn the_hierarchy_read_reads_its_members_in_full_and_the_rest_light() {
    use koto::session::hierarchy::{Graph, Judge, RetentionSettings, Scope, Work};

    const BESIDE: usize = 50;
    let store = Store::new();
    store.hierarchy();
    store.unrelated(BESIDE);
    let graph = Graph::scan(&store.base).unwrap();
    let settings = RetentionSettings::from_durations(
        Duration::from_secs(7 * 86_400),
        Duration::from_secs(7 * 86_400),
        Duration::from_secs(30 * 86_400),
    );
    let now = SystemTime::now();

    let mut judge = Judge::new(&graph, settings.clone(), now).scoped();
    let judgment = judge.judge("h-4", &Scope::Whole).unwrap();
    assert!(judgment.verdict.is_kept());
    assert_eq!(
        judge.work(),
        Work {
            scanned_light: 5 + BESIDE,
            // h-root, h-1 to h-4.
            inspected: 5,
            // h-root, the one member holding decisions.
            decisions_read: 1,
            decisions_all: false,
        }
    );

    let mut whole = Judge::new(&graph, settings.clone(), now);
    let unscoped = whole.judge("h-4", &Scope::Whole).unwrap();
    assert_eq!(
        koto::session::hierarchy::query_json(&unscoped, &settings, None, None),
        koto::session::hierarchy::query_json(&judgment, &settings, None, None),
        "the scoped read changed the answer"
    );
    assert!(whole.work().decisions_all, "{:?}", whole.work());
}
