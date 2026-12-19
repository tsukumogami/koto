//! The succession and reports reads `koto_session_reader::chain` serves,
//! over stores the real binary writes.
//!
//! The `source_` tests read each `ChainSource` method of `LocalDirSource`
//! over sessions `koto init` made (plain, `--continues --supersede`,
//! `--dispatched-by`), and pin what each one costs its `Budget`.
//!
//! The fixtures after them read whole stores through `holder_chain` and
//! `reports`, and once through the verb, whose JSON must match. Large
//! stores are cloned from seeds the real binary wrote, with names and ids
//! swapped, so no record shape is written by hand. The cost tests read the
//! same chain and reports with and without 2,000 unrelated sessions and
//! check that the source is asked exactly the same things.
//!
//! Every koto process runs in its own temporary directory, under a scratch
//! `HOME` and `KOTO_HOME`, with every `KOTO_*` variable inherited from the
//! test's environment removed and `CLAUDE_CODE_SESSION_ID` removed. Each
//! test checks that koto resolves its store under that directory before it
//! runs anything else.

#![cfg(unix)]

#[path = "support/continues_fixture.rs"]
mod continues_fixture;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use koto_session_reader::chain::{
    holder_chain, reports, Budget, Chain, ChainOptions, ChainSource, ContinuedBySince,
    DispatchedByLink, FinishedRecord, Forward, HolderState, Limits, LinkKind, LinkRecord,
    NameListing, PeerListing, PointerArea, PointerListing, ReadError, Reports, ReportsOptions,
    SessionLog, Stop, StoreKind, MAX_CHAIN_HOPS, MAX_POINTERS_PER_HOLDER,
};
use koto_session_reader::engine::types::StateFileHeader;
use koto_session_reader::source::LocalDirSource;
use koto_session_reader::template::types::PathTemplate;
use serde_json::Value;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: holder-reads-test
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

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    koto_home: PathBuf,
    cache: PathBuf,
    work: PathBuf,
    template: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let cache = root.join("cache");
        let work = root.join("work");
        for d in [&home, &koto_home, &cache, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("holder-reads-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            cache,
            work,
            template,
        };
        env.assert_scratch_store();
        env
    }

    /// koto resolves its root to this test's `KOTO_HOME`, inside its own
    /// temporary directory, and its backend is the local one, so no command
    /// here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self
            .cmd()
            .args(["session", "dir", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["backend"], "local", "{report}");
        let resolved = PathBuf::from(report["root"].as_str().unwrap());
        assert_eq!(resolved, self.koto_home);
        assert!(resolved.starts_with(&self.root));
    }

    fn cmd(&self) -> Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.work)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("XDG_CACHE_HOME", &self.cache)
            .timeout(Duration::from_secs(60));
        cmd
    }

    /// Run `args` and expect exit 0.
    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn sessions(&self) -> PathBuf {
        self.koto_home.join("sessions")
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    /// `succ` continuing `pred`: through `koto init --continues
    /// --supersede`, or, unfenced, as an older koto's `--continues` alone
    /// wrote it (`support/continues_fixture.rs`).
    fn successor(&self, pred: &str, succ: &str, supersede: bool) {
        if supersede {
            self.ok(&[
                "init",
                succ,
                "--template",
                self.template.to_str().unwrap(),
                "--continues",
                pred,
                "--supersede",
            ]);
        } else {
            self.init(succ);
            continues_fixture::link_unfenced(&self.sessions(), succ, pred);
        }
    }

    fn init_by(&self, name: &str, dispatcher: &str) {
        self.ok(&[
            "init",
            name,
            "--template",
            self.template.to_str().unwrap(),
            "--dispatched-by",
            dispatcher,
        ]);
    }

    fn session_id(&self, name: &str) -> String {
        let log = self
            .sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"));
        let content = std::fs::read_to_string(log).unwrap();
        let header: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    fn source(&self) -> LocalDirSource {
        LocalDirSource::new(self.sessions()).unwrap()
    }

    /// `koto session <verb> <name> --json`, parsed.
    fn verb(&self, verb: &str, name: &str) -> Value {
        let out = self.ok(&["session", verb, name, "--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn chain(&self, names: &[&str]) -> Chain {
        holder_chain(&self.source(), names, ChainOptions::default()).unwrap()
    }

    fn reports(&self, name: &str) -> Reports {
        reports(&self.source(), name, ReportsOptions::default()).unwrap()
    }
}

fn budget() -> Budget {
    Budget::new(&Limits::default())
}

// ---------------------------------------------------------------------
// The source's reads, one method at a time
// ---------------------------------------------------------------------

#[test]
fn source_header_reads_one_object_and_tells_missing_from_unreadable() {
    let env = Env::new();
    env.init("a");
    let src = env.source();

    let b = budget();
    let header = src.header("a", &b).unwrap().unwrap();
    assert_eq!(header.session_id, env.session_id("a"));
    assert_eq!(b.requests_used(), 1);

    let b = budget();
    assert_eq!(src.header("nope", &b).unwrap(), None);
    assert_eq!(b.requests_used(), 1);

    // A directory with no state log is a session that can't be read.
    std::fs::create_dir_all(env.sessions().join("empty")).unwrap();
    let err = src.header("empty", &budget()).unwrap_err();
    assert_eq!(err.exit_code(), 3, "{err}");
}

#[test]
fn source_link_peers_lists_one_kind_and_passes_lock_files_by() {
    let env = Env::new();
    env.init("a");
    env.successor("a", "b", true);
    let src = env.source();

    let b = budget();
    let listing = src.link_peers("b", LinkKind::Continues, &b).unwrap();
    assert_eq!(listing.peers, ["a"]);
    assert_eq!(listing.refused, 0);
    assert_eq!(b.requests_used(), 1);

    let links = env
        .sessions()
        .join("b")
        .join("ctx")
        .join("koto")
        .join("links")
        .join("continues");
    std::fs::write(links.join("a.lock"), b"").unwrap();
    let listing = src.link_peers("b", LinkKind::Continues, &budget()).unwrap();
    assert_eq!(listing.peers, ["a"]);
    assert_eq!(listing.refused, 0);

    let link = src
        .link("b", LinkKind::Continues, "a", &budget())
        .unwrap()
        .unwrap();
    assert_eq!(
        link.peer_session_id.as_deref(),
        Some(env.session_id("a").as_str())
    );

    // A session with no links of a kind lists none, for one object.
    let b = budget();
    let listing = src.link_peers("a", LinkKind::Continues, &b).unwrap();
    assert!(listing.peers.is_empty());
    assert_eq!(b.requests_used(), 1);
}

#[test]
fn source_forward_record_reads_the_marker_then_the_fence() {
    let env = Env::new();
    env.init("a");
    env.successor("a", "b", true);
    let src = env.source();

    let b = budget();
    let forward = src.forward_record("a", &b).unwrap().unwrap();
    assert_eq!(forward.name, "b");
    assert_eq!(forward.session_id, Some(env.session_id("b")));
    assert_eq!(b.requests_used(), 1, "the marker alone");

    std::fs::remove_file(
        env.sessions()
            .join("a")
            .join("ctx")
            .join("koto")
            .join("superseded-by"),
    )
    .unwrap();
    let b = budget();
    let forward = src.forward_record("a", &b).unwrap().unwrap();
    assert_eq!(forward.name, "b");
    assert_eq!(forward.session_id, Some(env.session_id("b")));
    assert_eq!(b.requests_used(), 2, "the marker probe, then the log");

    let b = budget();
    assert_eq!(src.forward_record("b", &b).unwrap(), None);
    assert_eq!(b.requests_used(), 2);
}

#[test]
fn source_dispatched_area_pointers_and_links() {
    let env = Env::new();
    env.init("m");
    env.init_by("w", "m");
    env.init("plain");
    let src = env.source();

    assert!(src.area_exists("m", PointerArea::Dispatched).unwrap());
    let b = budget();
    let listing = src
        .pointers("m", PointerArea::Dispatched, MAX_POINTERS_PER_HOLDER, &b)
        .unwrap();
    assert!(listing.complete);
    assert_eq!(listing.refused, 0);
    assert_eq!(listing.pointers.len(), 1);
    assert_eq!(listing.pointers[0].holder, "w");
    assert_eq!(listing.pointers[0].holder_session_id, env.session_id("w"));
    assert_eq!(b.requests_used(), 2, "the listing and one body");

    let b = budget();
    let peers = src.link_peers("w", LinkKind::DispatchedBy, &b).unwrap();
    assert_eq!(peers.peers, ["m"]);
    let link = src.dispatched_by("w", "m", &b).unwrap().unwrap();
    assert_eq!(link.peer, "m");
    assert_eq!(link.session_id, Some(env.session_id("m")));
    assert_eq!(link.via.as_deref(), Some("init"));
    assert!(link.at.is_some_and(|at| !at.is_empty()));
    assert_eq!(b.requests_used(), 2);

    // A holder whose `dispatched/` is gone has no area; nothing is counted.
    std::fs::remove_dir(
        env.sessions()
            .join("plain")
            .join("ctx")
            .join("koto")
            .join("dispatched"),
    )
    .unwrap();
    assert!(!src.area_exists("plain", PointerArea::Dispatched).unwrap());
}

#[test]
fn source_continued_by_pointers_are_two_segments() {
    let env = Env::new();
    env.init("p");
    env.init("s");
    let src = env.source();
    let area = env
        .sessions()
        .join("p")
        .join("ctx")
        .join("koto")
        .join("continued-by");
    let sp = area.join("0123456789abcdef");
    std::fs::create_dir_all(&sp).unwrap();
    std::fs::write(
        sp.join("s"),
        format!(
            "{{\"v\":1,\"holder_session_id\":\"{}\"}}",
            env.session_id("s")
        ),
    )
    .unwrap();
    // Not a prefix directory, and a bare file beside the prefixes.
    std::fs::create_dir_all(area.join("not-a-prefix")).unwrap();
    std::fs::write(area.join("s"), b"{}").unwrap();

    let b = budget();
    let listing = src
        .pointers("p", PointerArea::ContinuedBy, MAX_POINTERS_PER_HOLDER, &b)
        .unwrap();
    assert_eq!(listing.pointers.len(), 1);
    assert_eq!(listing.pointers[0].holder, "s");
    assert_eq!(listing.pointers[0].holder_session_id, env.session_id("s"));
    assert_eq!(listing.refused, 2);
    assert!(listing.complete);
    assert_eq!(b.requests_used(), 3, "the area, the prefix and one body");
}

#[test]
fn source_names_with_prefix_lists_sessions_and_opens_none() {
    let env = Env::new();
    env.init("seat-1");
    env.init("seat-2");
    env.init("other");
    // A directory with no state log isn't a session.
    std::fs::create_dir_all(env.sessions().join("seat-3")).unwrap();
    let src = env.source();

    let b = budget();
    let listing = src.names_with_prefix("seat-", &b).unwrap();
    let names: Vec<&str> = listing.names.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["seat-1", "seat-2"]);
    assert!(listing.names.iter().all(|n| n.prefix.is_none()));
    assert!(listing.complete);
    assert_eq!(b.requests_used(), 1);

    let listing = koto_session_reader::chain::names_with_prefix(&src, "seat-").unwrap();
    assert_eq!(listing.names.len(), 2);
}

#[test]
fn source_continued_by_since_reads_one_object() {
    let env = Env::new();
    env.init("p");
    let src = env.source();

    let b = budget();
    assert_eq!(src.continued_by_since(&b).unwrap(), None);
    assert_eq!(b.requests_used(), 1);

    env.successor("p", "q", false);
    let b = budget();
    let since = src.continued_by_since(&b).unwrap().unwrap();
    assert_eq!(since.at, created_at(&env, "q"));
    assert_eq!(b.requests_used(), 1);

    std::fs::write(env.sessions().join(".continued-by-since"), b"{}").unwrap();
    let err = src.continued_by_since(&budget()).unwrap_err();
    assert_eq!(err.exit_code(), 3, "{err}");
}

fn created_at(env: &Env, name: &str) -> String {
    let log = env
        .sessions()
        .join(name)
        .join(format!("koto-{name}.state.jsonl"));
    let content = std::fs::read_to_string(log).unwrap();
    let header: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
    header["created_at"].as_str().unwrap().to_string()
}

// ---------------------------------------------------------------------
// Seeds and clones
// ---------------------------------------------------------------------

/// The join a cloned chain is built with.
#[derive(Clone, Copy)]
enum Kind {
    Continues,
    Supersede,
}

/// A session with no predecessor and no successor. Started before any
/// successor is recorded, so it predates the store's stamp.
const LONE: &str = "seed-lone";

/// The oldest, a middle and the newest member of a seed chain of `kind`.
fn trio(kind: Kind) -> [&'static str; 3] {
    match kind {
        Kind::Continues => ["seed-c-old", "seed-c-mid", "seed-c-new"],
        Kind::Supersede => ["seed-s-old", "seed-s-mid", "seed-s-new"],
    }
}

/// Write the seeds through the real binary and return each one's id.
fn seed(env: &Env) -> Vec<(String, String)> {
    env.init(LONE);
    std::thread::sleep(Duration::from_millis(20));
    for (kind, supersede) in [(Kind::Continues, false), (Kind::Supersede, true)] {
        let [old, mid, new] = trio(kind);
        env.init(old);
        env.successor(old, mid, supersede);
        env.successor(mid, new, supersede);
    }
    let mut names = vec![LONE];
    names.extend(trio(Kind::Continues));
    names.extend(trio(Kind::Supersede));
    names
        .into_iter()
        .map(|n| (n.to_string(), env.session_id(n)))
        .collect()
}

/// A uuid-shaped id for a cloned session, from its name.
fn fake_id(name: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!(
        "{:08x}-0000-4000-8000-{:012x}",
        h >> 32,
        h & 0xffff_ffff_ffff
    )
}

/// Copy seed session `seed`'s directory, making every swap `(from, to)` in
/// each path and in the bytes of each file.
fn clone_session(sessions: &Path, seed: &str, swaps: &[(String, String)]) {
    fn swap(text: &str, swaps: &[(String, String)]) -> String {
        swaps.iter().fold(text.to_string(), |t, (from, to)| {
            t.replace(from.as_str(), to)
        })
    }
    fn visit(sessions: &Path, rel: &Path, swaps: &[(String, String)]) {
        for entry in std::fs::read_dir(sessions.join(rel)).unwrap() {
            let entry = entry.unwrap();
            let from = rel.join(entry.file_name());
            let to = sessions.join(swap(&from.to_string_lossy(), swaps));
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                std::fs::create_dir_all(&to).unwrap();
                visit(sessions, &from, swaps);
            } else if kind.is_file() {
                let bytes = std::fs::read(sessions.join(&from)).unwrap();
                let bytes = match String::from_utf8(bytes) {
                    Ok(text) => swap(&text, swaps).into_bytes(),
                    Err(e) => e.into_bytes(),
                };
                std::fs::write(to, bytes).unwrap();
            }
        }
    }
    std::fs::create_dir_all(sessions.join(swap(seed, swaps))).unwrap();
    visit(sessions, Path::new(seed), swaps);
}

/// Clone a chain of `kind` whose members are `names`, oldest first. One
/// name is a lone session.
fn build_chain(env: &Env, ids: &[(String, String)], kind: Kind, names: &[String]) {
    let id_of = |seed: &str| {
        ids.iter()
            .find(|(n, _)| n == seed)
            .map(|(_, id)| id.clone())
            .unwrap()
    };
    let [old, mid, new] = trio(kind);
    let n = names.len();
    for (i, name) in names.iter().enumerate() {
        let (own, pred, succ) = if n == 1 {
            (LONE, None, None)
        } else if i == 0 {
            (old, None, Some(mid))
        } else if i == n - 1 {
            (new, Some(mid), None)
        } else {
            (mid, Some(old), Some(new))
        };
        let mut roles = vec![(own, name.clone())];
        if let Some(pred) = pred {
            roles.push((pred, names[i - 1].clone()));
        }
        if let Some(succ) = succ {
            roles.push((succ, names[i + 1].clone()));
        }
        let mut swaps = Vec::new();
        for (seed, to) in roles {
            swaps.push((id_of(seed), fake_id(&to)));
            swaps.push((seed.to_string(), to));
        }
        clone_session(&env.sessions(), own, &swaps);
    }
}

fn member_names(chain: &Chain, i: usize) -> Vec<String> {
    chain.stretches[i]
        .members
        .iter()
        .map(|m| m.name.clone())
        .collect()
}

// ---------------------------------------------------------------------
// Whole stores
// ---------------------------------------------------------------------

#[test]
fn a_chain_of_1100_stops_at_the_hop_cap_from_any_member() {
    let env = Env::new();
    let ids = seed(&env);
    for (kind, tag) in [(Kind::Continues, "cont"), (Kind::Supersede, "sup")] {
        let names: Vec<String> = (0..1100).map(|i| format!("{tag}-{i:04}")).collect();
        build_chain(&env, &ids, kind, &names);
        for start in [&names[0], &names[550], &names[1099]] {
            let chain = env.chain(&[start.as_str()]);
            assert_eq!(chain.stretches.len(), 1, "{start}");
            let stretch = &chain.stretches[0];
            assert_eq!(stretch.stop, Some(Stop::HopCap), "{start}");
            assert_eq!(stretch.members.len(), MAX_CHAIN_HOPS + 1, "{start}");
            assert!(chain.unread.is_empty(), "{start}");
        }
    }
    // The verb, on the costliest read: forward from the oldest, one
    // pointer hop at a time.
    let json = env.verb("chain", "cont-0000");
    assert_eq!(json["stretches"][0]["stop"], "hop_cap");
    assert_eq!(
        json,
        serde_json::to_value(env.chain(&["cont-0000"])).unwrap()
    );
}

#[test]
fn a_seat_of_107_holders_reads_each_name_in_exactly_one_stretch() {
    let env = Env::new();
    let ids = seed(&env);
    // Five runs, alternately continues and supersede, split by four
    // holders started without --continues, and five lone reopens.
    let mut runs: Vec<Vec<String>> = Vec::new();
    let mut from = 1;
    for (k, to) in [21, 41, 61, 81, 103].into_iter().enumerate() {
        let names: Vec<String> = (from..to).map(|n| format!("seat-{n}")).collect();
        let kind = if k % 2 == 0 {
            Kind::Continues
        } else {
            Kind::Supersede
        };
        build_chain(&env, &ids, kind, &names);
        runs.push(names);
        from = to;
    }
    for n in [3, 30, 50, 70, 90] {
        let names = vec![format!("seat-{n}_r1")];
        build_chain(&env, &ids, Kind::Continues, &names);
        runs.push(names);
    }

    let src = env.source();
    let listing = koto_session_reader::chain::names_with_prefix(&src, "seat-").unwrap();
    assert!(listing.complete);
    let names: Vec<&str> = listing.names.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names.len(), 107);

    let chain = holder_chain(&src, &names, ChainOptions::default()).unwrap();
    assert!(chain.unread.is_empty());
    let mut got: Vec<Vec<String>> = (0..chain.stretches.len())
        .map(|i| member_names(&chain, i))
        .collect();
    let every: Vec<&String> = got.iter().flatten().collect();
    let distinct: BTreeSet<&String> = every.iter().copied().collect();
    assert_eq!(every.len(), 107, "each name in exactly one stretch");
    assert_eq!(distinct.len(), 107);
    got.sort();
    runs.sort();
    assert_eq!(got, runs);
    for stretch in &chain.stretches {
        if stretch.members.len() == 1 {
            // A reopen started before the stamp.
            assert_eq!(stretch.stop, Some(Stop::PointersPredateRecord));
        } else {
            assert!(stretch.complete, "{:?}", stretch.stop);
        }
    }

    assert_eq!(
        env.verb("chain", "seat-50"),
        serde_json::to_value(env.chain(&["seat-50"])).unwrap()
    );
}

#[test]
fn a_manager_lists_its_three_workers_and_leaves_a_forged_pointer_alone() {
    let env = Env::new();
    env.init("m");
    for w in ["w1", "w2", "w3"] {
        env.init_by(w, "m");
    }
    // A real session, under a pointer whose id isn't its own.
    env.init("x");
    let forged = env
        .sessions()
        .join("m")
        .join("ctx")
        .join("koto")
        .join("dispatched")
        .join("x");
    let body = br#"{"v":1,"holder_session_id":"forged"}"#;
    std::fs::write(&forged, body).unwrap();

    let read = env.reports("m");
    let names: Vec<&str> = read.reports.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["w1", "w2", "w3"]);
    assert_eq!(read.unverified, 1);
    assert!(!read.complete);
    assert_eq!(read.state, HolderState::Recorded);
    assert_eq!(std::fs::read(&forged).unwrap(), body);
    assert_eq!(
        env.verb("reports", "m"),
        serde_json::to_value(&read).unwrap()
    );
}

#[test]
fn a_worker_with_no_reports_reads_recorded_and_complete() {
    let env = Env::new();
    env.init("m");
    env.init_by("w", "m");
    let read = env.reports("w");
    assert_eq!(read.state, HolderState::Recorded);
    assert!(read.reports.is_empty());
    assert!(read.complete);
    assert_eq!(read.unverified, 0);
    assert_eq!(
        env.verb("reports", "w"),
        serde_json::to_value(&read).unwrap()
    );
}

#[test]
fn a_holder_created_before_the_stamp_predates_the_record() {
    let env = Env::new();
    env.init("old");
    std::thread::sleep(Duration::from_millis(20));
    env.init("p");
    env.successor("p", "q", false);

    let old = env.chain(&["old"]);
    assert_eq!(member_names(&old, 0), ["old"]);
    assert_eq!(old.stretches[0].stop, Some(Stop::PointersPredateRecord));
    assert!(!old.stretches[0].complete);
    let q = env.chain(&["q"]);
    assert_eq!(member_names(&q, 0), ["p", "q"]);
    assert!(q.stretches[0].complete);
    for (name, read) in [("old", &old), ("q", &q)] {
        assert_eq!(env.verb("chain", name), serde_json::to_value(read).unwrap());
    }
}

#[test]
fn a_holder_with_no_dispatched_area_predates_the_record() {
    let env = Env::new();
    env.init("h");
    std::fs::remove_dir(
        env.sessions()
            .join("h")
            .join("ctx")
            .join("koto")
            .join("dispatched"),
    )
    .unwrap();
    let read = env.reports("h");
    assert_eq!(read.state, HolderState::PredatesRecord);
    assert!(!read.complete);
    assert!(read.reports.is_empty());
    assert_eq!(
        env.verb("reports", "h"),
        serde_json::to_value(&read).unwrap()
    );
}

// ---------------------------------------------------------------------
// No scan: the same reads with and without unrelated sessions
// ---------------------------------------------------------------------

/// A source that records every question it is asked, with the session it
/// names, before passing it on.
struct Counting<'a> {
    inner: &'a LocalDirSource,
    asked: RefCell<Vec<String>>,
}

impl Counting<'_> {
    fn ask(&self, what: &str, name: &str) {
        self.asked.borrow_mut().push(format!("{what} {name}"));
    }
}

impl ChainSource for Counting<'_> {
    fn store(&self) -> StoreKind {
        self.inner.store()
    }
    fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError> {
        self.ask("log", name);
        self.inner.log(name, budget)
    }
    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<LinkRecord>, ReadError> {
        self.ask("link", name);
        self.inner.link(name, kind, peer, budget)
    }
    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
        budget: &Budget,
    ) -> Result<PointerListing, ReadError> {
        self.ask("pointers", name);
        self.inner.pointers(name, area, max, budget)
    }
    fn template(&self, name: &str, path: &str, budget: &Budget) -> Result<PathTemplate, ReadError> {
        self.ask("template", name);
        self.inner.template(name, path, budget)
    }
    fn finished(&self, name: &str, budget: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
        self.ask("finished", name);
        self.inner.finished(name, budget)
    }
    fn header(&self, name: &str, budget: &Budget) -> Result<Option<StateFileHeader>, ReadError> {
        self.ask("header", name);
        self.inner.header(name, budget)
    }
    fn link_peers(
        &self,
        name: &str,
        kind: LinkKind,
        budget: &Budget,
    ) -> Result<PeerListing, ReadError> {
        self.ask("link_peers", name);
        self.inner.link_peers(name, kind, budget)
    }
    fn dispatched_by(
        &self,
        name: &str,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<DispatchedByLink>, ReadError> {
        self.ask("dispatched_by", name);
        self.inner.dispatched_by(name, peer, budget)
    }
    fn forward_record(&self, name: &str, budget: &Budget) -> Result<Option<Forward>, ReadError> {
        self.ask("forward_record", name);
        self.inner.forward_record(name, budget)
    }
    fn area_exists(&self, name: &str, area: PointerArea) -> Result<bool, ReadError> {
        self.ask("area_exists", name);
        self.inner.area_exists(name, area)
    }
    fn names_with_prefix(&self, prefix: &str, budget: &Budget) -> Result<NameListing, ReadError> {
        self.ask("names_with_prefix", prefix);
        self.inner.names_with_prefix(prefix, budget)
    }
    fn continued_by_since(&self, budget: &Budget) -> Result<Option<ContinuedBySince>, ReadError> {
        self.ask("continued_by_since", "");
        self.inner.continued_by_since(budget)
    }
}

/// `read` through a [`Counting`] source over `env`'s store: its JSON, and
/// every question it asked.
fn counted(env: &Env, read: impl Fn(&dyn ChainSource) -> Value) -> (Value, Vec<String>) {
    let source = env.source();
    let counting = Counting {
        inner: &source,
        asked: RefCell::new(Vec::new()),
    };
    let json = read(&counting);
    (json, counting.asked.into_inner())
}

/// 2,000 sessions nothing names, each a directory with a readable log: all
/// a scan would read.
fn crowd(env: &Env, like: &str) {
    let log = env
        .sessions()
        .join(like)
        .join(format!("koto-{like}.state.jsonl"));
    let head = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    for i in 0..2000 {
        let name = format!("unrelated-{i}");
        let dir = env.sessions().join(&name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(format!("koto-{name}.state.jsonl")),
            format!("{head}\n"),
        )
        .unwrap();
    }
}

#[test]
fn chain_read_costs_the_same_with_unrelated_sessions() {
    let env = Env::new();
    env.init("a");
    env.successor("a", "b", true);
    env.successor("b", "c", false);
    let read = |src: &dyn ChainSource| {
        serde_json::to_value(holder_chain(src, &["b"], ChainOptions::default()).unwrap()).unwrap()
    };
    let (alone, asked_alone) = counted(&env, read);
    assert_eq!(alone["stretches"][0]["complete"], true, "{alone}");
    assert!(asked_alone
        .iter()
        .all(|a| !a.starts_with("names_with_prefix")));

    crowd(&env, "a");
    let (crowded, asked_crowded) = counted(&env, read);
    assert_eq!(asked_crowded, asked_alone);
    assert_eq!(crowded, alone);
    assert_eq!(env.verb("chain", "b"), alone);
}

#[test]
fn reports_read_costs_the_same_with_unrelated_sessions() {
    let env = Env::new();
    env.init("m");
    env.init_by("w1", "m");
    env.init_by("w2", "m");
    let read = |src: &dyn ChainSource| {
        serde_json::to_value(reports(src, "m", ReportsOptions::default()).unwrap()).unwrap()
    };
    let (alone, asked_alone) = counted(&env, read);
    assert_eq!(alone["complete"], true, "{alone}");
    assert!(asked_alone
        .iter()
        .all(|a| !a.starts_with("names_with_prefix")));

    crowd(&env, "m");
    let (crowded, asked_crowded) = counted(&env, read);
    assert_eq!(asked_crowded, asked_alone);
    assert_eq!(crowded, alone);
    assert_eq!(env.verb("reports", "m"), alone);
}
