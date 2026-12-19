//! A reproducible large local store, and the timings of `koto session
//! needed` against it, on the path index and on the exact fallback. Ignored
//! by default: it's a measurement, not a check, and building the store runs
//! `koto` about fifteen thousand times, which takes minutes.
//!
//! The store is built under a scratch directory through `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` from a fixed seed (`PROBE_SEED`, default 20260101),
//! so the same seed plans the same store: `plan` is the whole of it, and the
//! probe prints a digest of the plan to compare two runs. It holds
//! `PROBE_SESSIONS` sessions (default 9,500, the size the design measures),
//! anchored under `PROBE_INSTANCES` instance directories (default 300), a
//! quarter of them in one of three subdirectories of an instance. About 70%
//! are terminal, 15% cancelled and 15% running, and about 3% continue an
//! earlier session anchored elsewhere, so the lineage walks have links to
//! follow. `PROBE_JOBS` (default 8) sets how many `koto` calls the build runs
//! at once.
//!
//! `probe_needed` then rebuilds the index (`koto session path-index
//! rebuild`), waits out the two-second margin a witness needs, and runs
//! `koto session needed` over 24 paths: 18 instance directories spread
//! through the store, 4 subdirectories and 2 directories no session is
//! anchored under. Each path is answered once with the index and once with
//! the index file removed, and each call's wall time, exit code, answer line
//! and the load average at that moment are printed. It asserts that the two
//! routes give the same exit code and line for every path, that no
//! index-route call prints a notice (so none fell back, which also
//! catches a filesystem the index doesn't trust), that every fallback call
//! prints exactly one, and that every index-route call answers within
//! `INDEX_BOUND`. The fallback's times are printed, not bounded: they are
//! the figure the removal gate's timeout is stated against.
//!
//! The cloud half of the measurement, the concurrent bucket walks, is
//! `session_needed_cloud_test.rs`'s `probe_cloud_walks`, run the same way:
//!
//! ```sh
//! cargo test --release --test needed_store_probe -- --ignored --nocapture
//! cargo test --release --test session_needed_cloud_test -- --ignored --nocapture
//! ```
//!
//! No figure from the host that ran it is written into the tests. The bound
//! is the requirement, not a measurement, and a host too loaded to meet it
//! fails the probe, which is the answer the probe exists to give.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// What the design requires of every call on the index route.
const INDEX_BOUND: Duration = Duration::from_secs(2);

/// A witness is written only for a log whose ctime is this old (plus slack).
const WITNESS_MARGIN: Duration = Duration::from_millis(2500);

const TEMPLATE: &str = r#"---
name: needed-probe
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## done

Done.
"#;

const DEFAULT_SEED: u64 = 20_260_101;
const DEFAULT_SESSIONS: usize = 9_500;
const DEFAULT_INSTANCES: usize = 300;
const SUBDIRS: u64 = 3;

fn env_num<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A small, fixed generator (splitmix64), so the store depends on the seed
/// and on nothing in the host or the dependency set.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Terminal,
    Cancelled,
    Running,
}

/// One planned session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    name: String,
    /// Where it is anchored, relative to the workspace directory.
    anchor: String,
    fate: Fate,
    /// The index of the earlier session it continues, when it does.
    continues: Option<usize>,
}

/// The store, as a function of the seed and the two sizes.
fn plan(seed: u64, sessions: usize, instances: usize) -> Vec<Planned> {
    let mut rng = Rng(seed);
    let mut out: Vec<Planned> = Vec::with_capacity(sessions);
    for i in 0..sessions {
        let instance = rng.below(instances as u64);
        let anchor = if rng.below(4) == 0 {
            format!("inst-{instance:03}/sub-{}", rng.below(SUBDIRS))
        } else {
            format!("inst-{instance:03}")
        };
        let fate = match rng.below(100) {
            0..=69 => Fate::Terminal,
            70..=84 => Fate::Cancelled,
            _ => Fate::Running,
        };
        // A link names a session that doesn't itself continue another, so
        // every predecessor exists before the first successor is made.
        let pick = rng.below(sessions as u64) as usize;
        let links = rng.below(100) < 3;
        let continues = (i > 0 && links)
            .then(|| pick % i)
            .filter(|p| out[*p].continues.is_none());
        out.push(Planned {
            name: format!("s{i:05}"),
            anchor,
            fate,
            continues,
        });
    }
    out
}

/// A 64-bit FNV-1a digest of the plan, printed so two runs can be compared.
fn digest(plan: &[Planned]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in plan {
        let text = format!("{}|{}|{:?}|{:?}\n", p.name, p.anchor, p.fate, p.continues);
        for b in text.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// The same seed plans the same store, and another seed another one.
#[test]
fn the_same_seed_plans_the_same_store() {
    let a = plan(DEFAULT_SEED, DEFAULT_SESSIONS, DEFAULT_INSTANCES);
    let b = plan(DEFAULT_SEED, DEFAULT_SESSIONS, DEFAULT_INSTANCES);
    assert_eq!(a, b);
    assert_eq!(digest(&a), digest(&b));
    assert_eq!(a.len(), DEFAULT_SESSIONS);
    let c = plan(DEFAULT_SEED + 1, DEFAULT_SESSIONS, DEFAULT_INSTANCES);
    assert_ne!(digest(&a), digest(&c));
    for fate in [Fate::Terminal, Fate::Cancelled, Fate::Running] {
        assert!(a.iter().any(|p| p.fate == fate), "no {fate:?} session");
    }
    assert!(a.iter().any(|p| p.continues.is_some()), "no lineage link");
    assert!(
        a.iter().any(|p| p.anchor.contains("/sub-")),
        "no subdirectory"
    );
}

struct Store {
    _tmp: TempDir,
    root: PathBuf,
    ws: PathBuf,
    home: PathBuf,
    koto_home: PathBuf,
    sessions: PathBuf,
    cache: PathBuf,
    template: PathBuf,
}

/// One run of `koto`.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    wall: Duration,
}

impl Run {
    /// The answer line: stdout for 0 and 1, the last stderr line for 2.
    fn line(&self) -> String {
        let text = if self.code == 2 {
            &self.stderr
        } else {
            &self.stdout
        };
        text.trim_end_matches('\n')
            .lines()
            .last()
            .unwrap_or("")
            .to_string()
    }

    /// The lines on stderr that aren't the answer.
    fn notices(&self) -> usize {
        let lines = self.stderr.lines().count();
        if self.code == 2 {
            lines.saturating_sub(1)
        } else {
            lines
        }
    }
}

impl Store {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let sessions = root.join("sessions");
        let cache = root.join("cache");
        for d in [&ws, &home, &koto_home, &sessions, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("needed-probe.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        Store {
            _tmp: tmp,
            root,
            ws,
            home,
            koto_home,
            sessions,
            cache,
            template,
        }
    }

    fn cmd(&self, cwd: &Path) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("KOTO_SESSIONS_BASE", &self.sessions)
            .env("XDG_CACHE_HOME", &self.cache)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_WORKFLOWS_DIR")
            .env_remove("KOTO_ANCHOR")
            .env_remove("KOTO_AUTHORITY")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        cmd
    }

    fn run(&self, cwd: &Path, args: &[&str]) -> Run {
        let started = Instant::now();
        let out = self.cmd(cwd).args(args).output().unwrap();
        Run {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
            wall: started.elapsed(),
        }
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> Run {
        let run = self.run(cwd, args);
        assert_eq!(
            run.code, 0,
            "koto {args:?} failed: {}\n{}",
            run.stdout, run.stderr
        );
        run
    }

    fn index(&self) -> PathBuf {
        self.sessions.join(".path-index.jsonl")
    }
}

/// Run `work(i)` for every `i` in `0..count` on `jobs` threads.
fn parallel(count: usize, jobs: usize, work: impl Fn(usize) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= count {
                    break;
                }
                work(i);
            });
        }
    });
}

/// Create the planned sessions: first those that continue nothing, then the
/// successors, each taken to its fate right after its init.
fn build(store: &Store, plan: &[Planned], jobs: usize) {
    let template = store.template.to_str().unwrap().to_string();
    let anchors: std::collections::BTreeSet<&str> =
        plan.iter().map(|p| p.anchor.as_str()).collect();
    for rel in anchors {
        std::fs::create_dir_all(store.ws.join(rel)).unwrap();
    }
    let elsewhere = store.ws.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    for successors in [false, true] {
        let todo: Vec<&Planned> = plan
            .iter()
            .filter(|p| p.continues.is_some() == successors)
            .collect();
        parallel(todo.len(), jobs, |i| {
            let p = todo[i];
            let mut args = vec!["init", p.name.as_str(), "--template", template.as_str()];
            let pred;
            let at = if let Some(from) = p.continues {
                pred = plan[from].name.clone();
                args.extend(["--continues", pred.as_str(), "--supersede"]);
                // A successor lives outside the predecessor's anchor, so the
                // lineage walks have a link that releases a path.
                elsewhere.clone()
            } else {
                store.ws.join(&p.anchor)
            };
            store.ok(&at, &args);
            match p.fate {
                Fate::Terminal => {
                    store.ok(
                        &at,
                        &[
                            "next",
                            &p.name,
                            "--with-data",
                            r#"{"go": "yes"}"#,
                            "--no-cleanup",
                        ],
                    );
                }
                Fate::Cancelled => {
                    store.ok(&at, &["cancel", &p.name]);
                }
                Fate::Running => {}
            }
        });
    }
}

/// The paths the probe asks about: instance directories spread through the
/// store, subdirectories, and two directories nothing is anchored under.
fn queried(store: &Store, plan: &[Planned], instances: usize) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for i in 0..18 {
        paths.push(store.ws.join(format!("inst-{:03}", i * instances / 18)));
    }
    let mut subs = plan
        .iter()
        .filter(|p| p.anchor.contains("/sub-"))
        .map(|p| p.anchor.clone())
        .collect::<Vec<_>>();
    subs.sort();
    subs.dedup();
    for i in 0..4 {
        paths.push(store.ws.join(&subs[i * subs.len() / 4]));
    }
    for name in ["empty-a", "empty-b"] {
        let dir = store.ws.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        paths.push(dir);
    }
    paths
}

fn load_average() -> f64 {
    let mut load = [0f64; 3];
    // SAFETY: `load` has room for the three samples asked for.
    let got = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };
    if got >= 1 {
        load[0]
    } else {
        f64::NAN
    }
}

fn needed(store: &Store, path: &Path) -> Run {
    store.run(&store.root, &["session", "needed", path.to_str().unwrap()])
}

#[test]
#[ignore = "a measurement: builds a store of thousands of sessions"]
fn probe_needed() {
    let seed = env_num("PROBE_SEED", DEFAULT_SEED);
    let sessions = env_num("PROBE_SESSIONS", DEFAULT_SESSIONS);
    let instances = env_num("PROBE_INSTANCES", DEFAULT_INSTANCES);
    let jobs = env_num("PROBE_JOBS", 8usize);
    let plan = plan(seed, sessions, instances);
    println!(
        "plan: seed {seed}, {} sessions, {instances} instances, digest {:016x}",
        plan.len(),
        digest(&plan)
    );

    let store = Store::new();
    let started = Instant::now();
    build(&store, &plan, jobs);
    println!(
        "built in {:.1} s on {jobs} jobs, load {:.2}",
        started.elapsed().as_secs_f64(),
        load_average()
    );
    let built = std::fs::read_dir(&store.sessions)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(built, plan.len(), "sessions on disk");

    std::thread::sleep(WITNESS_MARGIN);
    let rebuilt = store.ok(&store.root, &["session", "path-index", "rebuild"]);
    println!(
        "path-index rebuild: {:.2} s, {}",
        rebuilt.wall.as_secs_f64(),
        rebuilt.stdout.trim()
    );

    let paths = queried(&store, &plan, instances);
    assert!(paths.len() >= 20, "{} paths", paths.len());

    let mut indexed = Vec::new();
    for path in &paths {
        let load = load_average();
        let run = needed(&store, path);
        println!(
            "index    {:>7.3} s  exit {}  load {load:.2}  {}  {}",
            run.wall.as_secs_f64(),
            run.code,
            path.strip_prefix(&store.ws).unwrap().display(),
            run.line()
        );
        indexed.push(run);
    }

    std::fs::remove_file(store.index()).unwrap();
    let mut fallback = Vec::new();
    for path in &paths {
        let load = load_average();
        let run = needed(&store, path);
        println!(
            "fallback {:>7.3} s  exit {}  load {load:.2}  {}  {}",
            run.wall.as_secs_f64(),
            run.code,
            path.strip_prefix(&store.ws).unwrap().display(),
            run.line()
        );
        fallback.push(run);
    }

    let worst = |runs: &[Run]| runs.iter().map(|r| r.wall).max().unwrap();
    println!(
        "worst: index {:.3} s, fallback {:.3} s, load {:.2}",
        worst(&indexed).as_secs_f64(),
        worst(&fallback).as_secs_f64(),
        load_average()
    );

    for ((path, with), without) in paths.iter().zip(&indexed).zip(&fallback) {
        assert!(matches!(with.code, 0 | 1), "{path:?}: {}", with.stderr);
        assert_eq!(with.code, without.code, "{path:?}");
        assert_eq!(with.line(), without.line(), "{path:?}");
        assert_eq!(with.notices(), 0, "{path:?} fell back: {}", with.stderr);
        assert_eq!(without.notices(), 1, "{path:?}: {}", without.stderr);
        assert!(
            with.wall < INDEX_BOUND,
            "{path:?} took {:?} on the index route",
            with.wall
        );
    }
    assert!(indexed.iter().any(|r| r.code == 1), "no path was needed");
    assert!(indexed.iter().any(|r| r.code == 0), "every path was needed");
}
