//! `koto session chain NAME [--json]` through the real binary on the local
//! backend: a chain read from any member, the fence read when the marker is
//! gone, broken and forged records, a continues-only pair, a read that
//! changes nothing in the store, the refusals, and (on Linux) a read that
//! never opens anything of a session outside the chain.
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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: chain-test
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
        let template = root.join("chain-test.md");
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
    /// temporary directory, so no command here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self.cmd().args(["session", "dir"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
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

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    /// Run `args` and expect exit 0.
    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.run(args);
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

    fn log(&self, name: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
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

    /// a -> b -> c, each superseded by the next.
    fn supersede_chain(&self) {
        self.init("a");
        self.successor("a", "b", true);
        self.successor("b", "c", true);
    }

    fn session_id(&self, name: &str) -> String {
        let content = std::fs::read_to_string(self.log(name)).unwrap();
        let header: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    /// Append a fence to `name`'s log by hand, naming `by` with
    /// `by_session_id`, as a log carrying a forged or cyclic chain would.
    fn force_fence(&self, name: &str, by: &str, by_session_id: &str) {
        let path = self.log(name);
        let mut content = std::fs::read_to_string(&path).unwrap();
        let seq = content.lines().count();
        let event = serde_json::json!({
            "seq": seq,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "type": "session_superseded",
            "payload": {"by": by, "by_session_id": by_session_id, "actor": {}, "at": "2026-01-01T00:00:00Z"},
        });
        content.push_str(&format!("{event}\n"));
        std::fs::write(&path, content).unwrap();
    }

    /// `koto session chain NAME --json`, expecting exit 0.
    fn chain(&self, name: &str) -> Value {
        let out = self.ok(&["session", "chain", name, "--json"]);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout is not JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

/// The single stretch's member names, oldest first.
fn member_names(chain: &Value) -> Vec<String> {
    chain["stretches"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect()
}

/// The single stretch's `joined_by` values, oldest first.
fn member_joins(chain: &Value) -> Vec<Value> {
    chain["stretches"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["joined_by"].clone())
        .collect()
}

fn assert_stop(chain: &Value, stop: &str) {
    assert_eq!(chain["stretches"].as_array().unwrap().len(), 1, "{chain}");
    assert_eq!(chain["stretches"][0]["complete"], false, "{chain}");
    assert_eq!(chain["stretches"][0]["stop"], stop, "{chain}");
}

/// Every path under `dir` (relative) with its bytes; a directory maps to
/// nothing and a symlink to its target.
/// Every file under `dir` but the old-forms record at its top, which each
/// `koto session chain` appends to and which isn't part of the store.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            if rel == "_old_forms.jsonl" {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                let target = target.display().to_string().into_bytes();
                out.insert(format!("{rel} -> symlink"), target);
            } else if meta.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                visit(root, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(dir, dir, &mut out);
    out
}

#[test]
fn a_supersede_chain_reads_the_same_from_every_member() {
    let env = Env::new();
    env.supersede_chain();
    let from_a = env.chain("a");
    assert_eq!(member_names(&from_a), ["a", "b", "c"]);
    assert_eq!(
        member_joins(&from_a),
        [Value::Null, "supersede".into(), "supersede".into()]
    );
    let newest: Vec<bool> = from_a["stretches"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["newest"].as_bool().unwrap())
        .collect();
    assert_eq!(newest, [false, false, true]);
    assert_eq!(from_a["v"], 1);
    assert_eq!(from_a["store"], "local");
    assert_eq!(from_a["stretches"][0]["complete"], true, "{from_a}");
    assert_eq!(from_a["stretches"][0]["stop"], Value::Null, "{from_a}");
    assert_eq!(
        from_a["stretches"][0]["members"][1]["session_id"],
        env.session_id("b")
    );
    assert_eq!(env.chain("b"), from_a);
    assert_eq!(env.chain("c"), from_a);

    let out = env.ok(&["session", "chain", "b"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let firsts: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("stop:"))
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(firsts, ["a", "b", "c"]);
    assert!(!text.contains("stop:"), "{text}");
}

#[test]
fn the_fence_is_read_when_the_marker_is_gone() {
    let env = Env::new();
    env.supersede_chain();
    let before = env.chain("a");
    let marker = env
        .sessions()
        .join("b")
        .join("ctx")
        .join("koto")
        .join("superseded-by");
    assert!(marker.is_file(), "{}", marker.display());
    std::fs::remove_file(&marker).unwrap();
    let after = env.chain("a");
    assert_eq!(member_names(&after), ["a", "b", "c"]);
    assert_eq!(after, before);
}

#[test]
fn a_missing_successor_is_a_broken_hop() {
    let env = Env::new();
    env.supersede_chain();
    std::fs::remove_dir_all(env.sessions().join("c")).unwrap();
    let chain = env.chain("a");
    assert_eq!(member_names(&chain), ["a", "b"]);
    assert_stop(&chain, "broken_hop");
}

#[test]
fn a_forged_cycle_ends_as_a_broken_hop() {
    let env = Env::new();
    env.supersede_chain();
    env.force_fence("c", "a", &env.session_id("a"));
    let chain = env.chain("a");
    assert_eq!(member_names(&chain), ["a", "b", "c"]);
    assert_stop(&chain, "broken_hop");
}

#[test]
fn a_continues_only_pair_reads_forward_from_the_pointer() {
    let env = Env::new();
    env.init("p");
    env.successor("p", "q", false);
    let from_q = env.chain("q");
    assert_eq!(member_names(&from_q), ["p", "q"]);
    assert_eq!(member_joins(&from_q), [Value::Null, "continues".into()]);
    assert_eq!(from_q["stretches"][0]["complete"], true, "{from_q}");
    assert_eq!(from_q["stretches"][0]["stop"], Value::Null, "{from_q}");
    let from_p = env.chain("p");
    assert_eq!(member_names(&from_p), ["p", "q"]);
    assert_eq!(from_p, from_q);
}

#[test]
fn the_read_changes_nothing_in_the_store() {
    let env = Env::new();
    env.supersede_chain();
    let before = snapshot(&env.koto_home);
    env.ok(&["session", "chain", "a", "--json"]);
    env.ok(&["session", "chain", "c"]);
    assert_eq!(snapshot(&env.koto_home), before);
}

/// Pins that the verb builds no backend. Building one runs the layout
/// migration, which moves the entries of a 16-hex-character directory into
/// the sessions directory (`migrate_if_needed` in `src/session/local.rs`).
/// Before the verb stopped building a backend, `legacy-session` below was
/// renamed to `<sessions>/legacy-session`, so the snapshot differed.
#[test]
fn the_read_leaves_an_old_layout_directory_alone() {
    let env = Env::new();
    env.supersede_chain();
    let old_layout = env.sessions().join("0123456789abcdef");
    let legacy = old_layout.join("legacy-session");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("note.txt"), b"old layout").unwrap();
    let before = snapshot(&env.koto_home);

    let chain = env.chain("b");
    assert_eq!(member_names(&chain), ["a", "b", "c"]);
    let out = env.ok(&["session", "chain", "b"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let firsts: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("stop:"))
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(firsts, ["a", "b", "c"]);
    for line in text.lines() {
        assert_eq!(line, line.trim_end(), "trailing space in {line:?}");
    }

    assert_eq!(snapshot(&env.koto_home), before);
    assert!(legacy.join("note.txt").is_file());
    assert!(!env.sessions().join("legacy-session").exists());
}

/// Under a cloud backend config the verb reads the directory `koto session
/// dir --json` reports, `<root>/sessions`, and not `KOTO_SESSIONS_BASE`,
/// which moves only the local backend's directory. A verb that asked for the
/// local backend's directory would read the empty `KOTO_SESSIONS_BASE` and
/// exit 4. No request is made: the verb never builds the cloud backend.
#[test]
fn a_cloud_config_reads_this_hosts_mirror_under_the_root() {
    let env = Env::new();
    env.supersede_chain();

    // A second host: its default root `<HOME>/.koto` holds the sessions the
    // chain was built with, and its config selects the cloud backend.
    let home = env.root.join("cloud-home");
    let root = home.join(".koto");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::rename(env.sessions(), root.join("sessions")).unwrap();
    std::fs::write(root.join("config.toml"), "[session]\nbackend = \"cloud\"\n").unwrap();
    let elsewhere = env.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let host = || {
        let mut cmd = env.cmd();
        cmd.env_remove("KOTO_HOME")
            .env("HOME", &home)
            .env("KOTO_SESSIONS_BASE", &elsewhere);
        cmd
    };
    let out = host().args(["session", "dir", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["backend"], "cloud", "{report}");
    assert_eq!(
        report["sessions"],
        root.join("sessions").display().to_string(),
        "{report}"
    );

    let out = host()
        .args(["session", "chain", "b", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let chain: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(member_names(&chain), ["a", "b", "c"]);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn an_unknown_name_exits_4_and_a_bad_name_exits_2() {
    let env = Env::new();
    env.init("a");
    let out = env.run(&["session", "chain", "nope", "--json"]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    let last = stderr.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    let body: Value = serde_json::from_str(last).unwrap();
    assert_eq!(body["unknown"], serde_json::json!(["nope"]));
    assert_eq!(body["command"], "session chain");
    for bad in ["../x", "Bad Name"] {
        let out = env.run(&["session", "chain", bad]);
        assert_eq!(out.status.code(), Some(2), "{bad}: {out:?}");
    }
}

#[cfg(target_os = "linux")]
mod no_scan {
    use super::*;

    /// File and directory opens in a set of watched directories, through
    /// inotify.
    struct Opens {
        fd: libc::c_int,
    }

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

        /// Opens seen since the last call, the watched directories' own
        /// included: a listing of one is an open of it.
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
                    // The store's successor stamp, read once at the newest
                    // member, is the one open outside the chain a read makes.
                    let name = &buf[at + HEAD..at + HEAD + ev.len as usize];
                    let name = name.split(|b| *b == 0).next().unwrap_or_default();
                    if ev.mask & libc::IN_OPEN != 0 && name != b".continued-by-since".as_slice() {
                        opened += 1;
                    }
                    at += HEAD + ev.len as usize;
                }
            }
        }
    }

    impl Drop for Opens {
        fn drop(&mut self) {
            // SAFETY: closes the descriptor this struct owns, once.
            unsafe { libc::close(self.fd) };
        }
    }

    #[test]
    fn the_read_never_opens_a_session_outside_the_chain() {
        let env = Env::new();
        env.supersede_chain();
        let before = env.chain("b");

        // Unrelated sessions: a directory and a state file whose header is
        // a copy of a real one, which is all a scan would read.
        let header = std::fs::read_to_string(env.log("a"))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        let mut watched = vec![env.sessions()];
        for i in 0..200 {
            let name = format!("unrelated-{i}");
            let dir = env.sessions().join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            let log = dir.join(format!("koto-{name}.state.jsonl"));
            std::fs::write(log, format!("{header}\n")).unwrap();
            watched.push(dir);
        }

        let opens = Opens::watch(&watched);
        let after = env.chain("b");
        assert_eq!(
            opens.take(),
            0,
            "the read opened something outside the chain"
        );
        assert_eq!(after, before);
    }
}
