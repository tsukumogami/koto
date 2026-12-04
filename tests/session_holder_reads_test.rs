//! The succession and reports reads `koto_session_reader::chain` serves,
//! over stores the real binary writes.
//!
//! The `source_` tests read each `ChainSource` method of `LocalDirSource`
//! over sessions `koto init` made (plain, `--continues --supersede`,
//! `--dispatched-by`), and pin what each one costs its `Budget`.
//!
//! Every koto process runs in its own temporary directory, under a scratch
//! `HOME` and `KOTO_HOME`, with every `KOTO_*` variable inherited from the
//! test's environment removed and `CLAUDE_CODE_SESSION_ID` removed. Each
//! test checks that koto resolves its store under that directory before it
//! runs anything else.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;
use std::time::Duration;

use assert_cmd::Command;
use koto_session_reader::chain::{
    Budget, ChainSource, Limits, LinkKind, PointerArea, MAX_POINTERS_PER_HOLDER,
};
use koto_session_reader::source::LocalDirSource;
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

    fn successor(&self, pred: &str, succ: &str, supersede: bool) {
        let mut args = vec![
            "init",
            succ,
            "--template",
            self.template.to_str().unwrap(),
            "--continues",
            pred,
        ];
        if supersede {
            args.push("--supersede");
        }
        self.ok(&args);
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
