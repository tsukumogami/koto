//! `koto session needed <PATH>` through the real binary on the local
//! backend: which sessions anchored under a path keep it needed, how the
//! continues relation releases a path a run was taken away from, path
//! matching, the unreadable cases, and that the verb writes nothing.
//!
//! Every test builds its sessions in its own temporary directory, under a
//! scratch `HOME` and `KOTO_HOME`, with every `KOTO_SESSION_*` name,
//! `KOTO_SESSIONS_BASE` and `CLAUDE_CODE_SESSION_ID` removed, and checks
//! that koto resolves its store under that directory before running
//! anything else.

#![cfg(unix)]

#[path = "support/continues_fixture.rs"]
mod continues_fixture;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: needed-test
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
    template: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let cache = root.join("cache");
        for d in [&home, &koto_home, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("needed-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            cache,
            template,
        };
        env.assert_scratch_store();
        env
    }

    /// koto resolves its root to this test's `KOTO_HOME`, inside its own
    /// temporary directory, so no command here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self
            .cmd(&self.root)
            .args(["session", "dir"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(resolved, self.koto_home);
        assert!(resolved.starts_with(&self.root));
    }

    fn cmd(&self, cwd: &Path) -> Command {
        let mut cmd = koto_command::koto();
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_WORKFLOWS_DIR")
            .env_remove("KOTO_ANCHOR")
            .env_remove("KOTO_AUTHORITY")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        cmd
    }

    /// Record that `succ` continues `pred` without fencing `pred`, as an
    /// older koto's `--continues` alone did.
    fn link(&self, succ: &str, pred: &str) {
        continues_fixture::link_unfenced(&self.sessions(), succ, pred);
    }

    fn sessions(&self) -> PathBuf {
        self.koto_home.join("sessions")
    }

    /// A directory under the test's root, created.
    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.root.join(rel);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ok(&self, cwd: &Path, args: &[&str]) {
        let out = self.cmd(cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Create session `name` anchored at `at`, with `extra` init flags.
    fn init(&self, name: &str, at: &Path, extra: &[&str]) {
        let mut args = vec!["init", name, "--template", self.template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(at, &args);
    }

    /// Move session `name`, anchored at `at`, to its terminal state, keeping
    /// it in the store.
    fn finish(&self, name: &str, at: &Path) {
        self.ok(
            at,
            &[
                "next",
                name,
                "--with-data",
                r#"{"go": "yes"}"#,
                "--no-cleanup",
            ],
        );
    }

    fn cancel(&self, name: &str) {
        self.ok(&self.root, &["cancel", name]);
    }

    /// Run the verb on `path` and return its exit code and output line.
    fn needed(&self, path: &Path) -> (i32, String) {
        self.needed_with(path, &[])
    }

    /// Run the verb on `path` with `--owner-ended`.
    fn needed_owner_ended(&self, path: &Path) -> (i32, String) {
        self.needed_with(path, &["--owner-ended"])
    }

    fn needed_with(&self, path: &Path, flags: &[&str]) -> (i32, String) {
        let mut args = vec!["session", "needed"];
        args.extend_from_slice(flags);
        args.push(path.to_str().unwrap());
        let out = self.cmd(&self.root).args(&args).output().unwrap();
        let code = out.status.code().expect("exit code");
        let text = if code == 2 { out.stderr } else { out.stdout };
        let text = String::from_utf8(text).unwrap();
        // With no path index the call also prints a notice on stderr, ahead
        // of the answer, which is the last line.
        let text = text.trim_end_matches('\n');
        let line = if code == 2 {
            text.lines().last().unwrap_or("")
        } else {
            text
        };
        assert!(!line.contains('\n'), "more than one line: {text:?}");
        assert!(line.len() <= 200, "line longer than 200 bytes: {line:?}");
        (code, line.to_string())
    }

    fn state_file(&self, name: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    /// Rewrite session `name`'s header without its execution anchor.
    fn drop_anchor(&self, name: &str) {
        let path = self.state_file(name);
        let text = std::fs::read_to_string(&path).unwrap();
        let (header, rest) = text.split_once('\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_str(header).unwrap();
        header.as_object_mut().unwrap().remove("execution_dir");
        std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
    }

    /// Make session `name`'s log unparseable past its header. The garbage
    /// goes right after the header, ahead of the events: the log reader
    /// recovers a bad final line as a torn append, so garbage appended at
    /// the end would still read as running.
    fn corrupt_log(&self, name: &str) {
        let path = self.state_file(name);
        let text = std::fs::read_to_string(&path).unwrap();
        let (header, events) = text.split_once('\n').unwrap();
        assert!(!events.is_empty(), "session {name} has no events to follow");
        std::fs::write(&path, format!("{header}\nthis is not an event\n{events}")).unwrap();
    }

    /// Make the compiled template session `name` runs unreadable, by
    /// removing it from the cache its log points at.
    fn drop_template(&self, name: &str) {
        let text = std::fs::read_to_string(self.state_file(name)).unwrap();
        let event: serde_json::Value =
            serde_json::from_str(text.lines().nth(1).expect("an init event")).unwrap();
        let template = event["payload"]["template_path"].as_str().unwrap();
        assert!(
            Path::new(template).starts_with(&self.koto_home),
            "{template}"
        );
        std::fs::remove_file(template).unwrap();
    }

    /// Make the continues link `holder` keeps about `pred` unparseable.
    fn garble_link(&self, holder: &str, pred: &str) {
        let link = self
            .sessions()
            .join(holder)
            .join("ctx/koto/links/continues")
            .join(pred);
        assert!(link.is_file(), "{link:?}");
        std::fs::write(&link, "not a link").unwrap();
    }

    /// SHA-256 of every file under the koto root, with its mode, plus every
    /// directory, so an added, removed or changed entry shows.
    fn store_hash(&self) -> BTreeMap<PathBuf, String> {
        let mut out = BTreeMap::new();
        let mut stack = vec![self.koto_home.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                let meta = std::fs::symlink_metadata(&p).unwrap();
                let rel = p.strip_prefix(&self.koto_home).unwrap().to_path_buf();
                if meta.is_dir() {
                    out.insert(rel, format!("dir {:o}", meta.permissions().mode()));
                    stack.push(p);
                } else {
                    let digest = Sha256::digest(std::fs::read(&p).unwrap());
                    out.insert(
                        rel,
                        format!("{:o} {}", meta.permissions().mode(), hex::encode(digest)),
                    );
                }
            }
        }
        out
    }
}

#[test]
fn a_running_session_needs_its_path_until_continued_elsewhere() {
    let env = Env::new();
    let repo = env.dir("a/repo");
    let other = env.dir("b/other");
    env.init("v1", &repo, &[]);

    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert!(line.contains("v1"), "{line}");
    assert!(line.contains("unfinished"), "{line}");

    env.init("v2", &other, &[]);

    env.link("v2", "v1");
    assert_eq!(env.needed(&repo).0, 0);
}

#[test]
fn a_terminal_or_cancelled_session_needs_nothing() {
    let env = Env::new();
    let done = env.dir("done");
    let gone = env.dir("gone");
    env.init("finished", &done, &[]);
    env.init("cancelled", &gone, &[]);
    assert_eq!(env.needed(&done).0, 1);
    assert_eq!(env.needed(&gone).0, 1);

    env.finish("finished", &done);
    env.cancel("cancelled");
    assert_eq!(env.needed(&done), (0, "not needed".to_string()));
    assert_eq!(env.needed(&gone).0, 0);
}

#[test]
fn a_later_member_outside_the_path_releases_the_whole_lineage_under_it() {
    let env = Env::new();
    let repo = env.dir("repo");
    let sub = env.dir("repo/sub");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &sub, &[]);
    env.link("v2", "v1");
    env.init("v3", &elsewhere, &[]);
    env.link("v3", "v2");
    assert_eq!(env.needed(&repo).0, 0);
}

#[test]
fn a_running_last_member_under_the_path_keeps_it() {
    let env = Env::new();
    let repo = env.dir("repo");
    let sub = env.dir("repo/sub");
    env.init("v1", &repo, &[]);
    env.init("v2", &repo, &[]);
    env.link("v2", "v1");
    env.init("v3", &sub, &[]);
    env.link("v3", "v2");
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    // The session whose name sorts first is named, with the count of others.
    assert!(line.contains("v1"), "{line}");
    assert!(
        line.starts_with("needed (3 sessions): session v1 "),
        "{line}"
    );
}

#[test]
fn a_successor_with_no_recorded_anchor_releases_nothing() {
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");
    assert_eq!(env.needed(&repo).0, 0);

    env.drop_anchor("v2");
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert!(line.contains("v1"), "{line}");
}

#[test]
fn a_terminal_successor_outside_the_path_still_releases_it() {
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");
    env.finish("v2", &elsewhere);
    assert_eq!(env.needed(&repo).0, 0);
}

#[test]
fn paths_compare_by_whole_components_after_resolving_symlinks() {
    let env = Env::new();
    let repo = env.dir("a/repo");
    let repo2 = env.dir("a/repo-2");
    env.init("next-door", &repo2, &[]);
    assert_eq!(env.needed(&repo).0, 0);
    assert_eq!(env.needed(&repo2).0, 1);

    let link = env.root.join("link-to-repo-2");
    std::os::unix::fs::symlink(&repo2, &link).unwrap();
    assert_eq!(env.needed(&link), env.needed(&repo2));
}

#[test]
fn a_session_anchored_above_the_path_does_not_count() {
    let env = Env::new();
    let top = env.dir("workspace");
    let instance = env.dir("workspace/instance");
    env.init("at-top", &top, &[]);
    assert_eq!(env.needed(&instance).0, 0);
    assert_eq!(env.needed(&top).0, 1);
}

#[test]
fn a_path_that_cannot_be_resolved_is_undecided() {
    let env = Env::new();
    let (code, line) = env.needed(&env.root.join("no/such/dir"));
    assert_eq!(code, 2, "{line}");
}

#[test]
fn an_unreadable_session_under_the_path_keeps_it_and_is_named() {
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("a-broken", &repo, &[]);
    env.init("b-finished", &repo, &[]);
    env.finish("b-finished", &repo);
    env.init("c-running-elsewhere", &env.dir("elsewhere"), &[]);
    env.corrupt_log("a-broken");

    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert!(line.contains("a-broken"), "{line}");
    assert!(line.contains("unreadable"), "{line}");
}

#[test]
fn a_session_whose_header_cannot_be_read_leaves_the_answer_undecided() {
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("garbled", &repo, &[]);
    std::fs::write(env.state_file("garbled"), "not a header\n").unwrap();

    // Where it is anchored is unknown, so no path is ever answered 0.
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 2, "{line}");
    assert!(line.contains("garbled"), "{line}");
    assert_eq!(env.needed(&env.dir("elsewhere")).0, 2);

    // A session that does need the path still answers 1.
    env.init("running", &repo, &[]);
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert!(
        line.contains("session running has an unfinished run"),
        "{line}"
    );
}

/// Whether permissions bind this process: root reads everything, so it can't
/// exercise a file it may not read.
fn permissions_bind() -> bool {
    // SAFETY: geteuid takes no arguments and can't fail.
    unsafe { libc::geteuid() != 0 }
}

/// Run `f` with `path` at `mode`, then put its mode back.
fn with_mode<T>(path: &Path, mode: u32, f: impl FnOnce() -> T) -> T {
    let before = std::fs::metadata(path).unwrap().permissions();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let out = f();
    std::fs::set_permissions(path, before).unwrap();
    out
}

/// The store has no path index, so every answer here is the full scan's.
#[test]
fn a_session_that_permissions_hide_leaves_the_answer_undecided_on_the_full_scan() {
    if !permissions_bind() {
        return;
    }
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("held", &repo, &[]);
    assert_eq!(env.needed(&repo).0, 1);
    assert_eq!(env.needed(&elsewhere).0, 0);

    let log = env.state_file("held");
    let dir = log.parent().unwrap().to_path_buf();
    // The directory with no permission at all, one that can be listed but
    // not searched, the state file alone, and the sessions directory listed
    // but not searched, which hides every session in it.
    for (path, mode, unread) in [
        (&dir, 0o000, "directory"),
        (&dir, 0o600, "directory"),
        (&log, 0o000, "header"),
        (&env.sessions(), 0o600, "directory"),
    ] {
        let what = format!("{} at {mode:o}", path.display());
        // Where the session is anchored is unknown, so any path is undecided.
        for asked in [&repo, &elsewhere] {
            let (plain, flagged) = with_mode(path, mode, || {
                (env.needed(asked), env.needed_owner_ended(asked))
            });
            assert_eq!(plain.0, 2, "{what}: {}", plain.1);
            assert_eq!(
                plain.1,
                format!(
                    "can't decide: session held's {unread} can't be read, so where it is anchored \
                     is unknown"
                ),
                "{what}"
            );
            assert_eq!(flagged, plain, "{what}");
        }
    }
    assert_eq!(env.needed(&repo).0, 1);
    assert_eq!(env.needed(&elsewhere).0, 0);

    // A session that does need the path still answers 1.
    env.init("running", &repo, &[]);
    let (code, line) = with_mode(&dir, 0o000, || env.needed(&repo));
    assert_eq!(code, 1, "{line}");
    assert!(line.contains("session running"), "{line}");
}

#[test]
fn an_entry_with_no_state_file_is_no_session() {
    let env = Env::new();
    let repo = env.dir("repo");
    std::fs::create_dir_all(env.sessions().join("empty")).unwrap();
    std::fs::write(env.sessions().join("a-file"), "").unwrap();
    assert_eq!(env.needed(&repo), (0, "not needed".to_string()));
    assert_eq!(env.needed_owner_ended(&repo).0, 0);
}

#[test]
fn a_store_that_cannot_be_listed_is_undecided() {
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("v1", &repo, &[]);
    let sessions = env.sessions();
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A process that can still list it (root) can't exercise this.
    let listable = std::fs::read_dir(&sessions).is_ok();
    let got = env.needed(&repo);
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    if listable {
        return;
    }
    assert_eq!(got.0, 2, "{}", got.1);
}

#[test]
fn the_verb_writes_nothing_even_over_an_unreadable_session() {
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");
    env.init("broken", &repo, &[]);
    env.init("done", &repo, &[]);
    env.finish("done", &repo);
    env.corrupt_log("broken");

    let before = env.store_hash();
    for path in [&repo, &elsewhere, &env.root] {
        env.needed(path);
    }
    env.needed(&env.root.join("no/such/dir"));
    assert_eq!(env.store_hash(), before);
}

#[test]
fn an_unfinished_run_is_named_as_one_and_the_owner_ended_flag_releases_it() {
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("v1", &repo, &[]);

    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert_eq!(
        line,
        "needed: session v1 has an unfinished run; release it with koto cancel v1"
    );
    assert!(!line.contains("is running"), "{line}");

    assert_eq!(env.needed_owner_ended(&repo), (0, "not needed".to_string()));

    // The run is left as it was: still listed, still running.
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
}

#[test]
fn an_unreadable_continues_relation_keeps_its_unreadable_half_and_drops_is_running() {
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");
    assert_eq!(env.needed(&repo).0, 0);

    env.garble_link("v2", "v1");
    let (code, line) = env.needed(&repo);
    assert_eq!(code, 1, "{line}");
    assert_eq!(
        line,
        "needed: session v1 has an unfinished run, and its continues relation from v2 is unreadable"
    );
    assert!(!line.contains("is running"), "{line}");
}

/// Every case that can't be judged gives the same exit code and the same
/// line with `--owner-ended` as without it.
#[test]
fn every_unreadable_case_answers_the_same_under_owner_ended() {
    let same = |env: &Env, path: &Path, want: i32| {
        let plain = env.needed(path);
        assert_eq!(plain.0, want, "{}", plain.1);
        assert_eq!(env.needed_owner_ended(path), plain);
    };

    // A run log that can't be read.
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("broken", &repo, &[]);
    env.corrupt_log("broken");
    same(&env, &repo, 1);
    assert!(env.needed(&repo).1.contains("is unreadable"));

    // A template that can't be read.
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("templateless", &repo, &[]);
    env.drop_template("templateless");
    same(&env, &repo, 1);
    assert!(env.needed(&repo).1.contains("is unreadable"));

    // A header that can't be read: where it is anchored is unknown.
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("garbled", &repo, &[]);
    std::fs::write(env.state_file("garbled"), "not a header\n").unwrap();
    same(&env, &repo, 2);
    same(&env, &env.dir("elsewhere"), 2);

    // A continues relation that can't be read.
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("v1", &repo, &[]);
    env.init("v2", &env.dir("elsewhere"), &[]);
    env.link("v2", "v1");
    env.garble_link("v2", "v1");
    same(&env, &repo, 1);
    assert!(env.needed(&repo).1.contains("is unreadable"));

    // A path that can't be resolved.
    let env = Env::new();
    same(&env, &env.root.join("no/such/dir"), 2);

    // A store that can't be listed.
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("v1", &repo, &[]);
    let sessions = env.sessions();
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A process that can still list it (root) can't exercise this.
    let listable = std::fs::read_dir(&sessions).is_ok();
    let plain = env.needed(&repo);
    let flagged = env.needed_owner_ended(&repo);
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !listable {
        assert_eq!(plain.0, 2, "{}", plain.1);
        assert_eq!(flagged, plain);
    }
}

#[test]
fn an_unreadable_session_beside_an_unfinished_run_still_keeps_the_path_under_owner_ended() {
    let env = Env::new();
    let repo = env.dir("repo");
    env.init("a-running", &repo, &[]);
    env.init("b-broken", &repo, &[]);
    env.corrupt_log("b-broken");

    let (code, line) = env.needed_owner_ended(&repo);
    assert_eq!(code, 1, "{line}");
    assert_eq!(line, "needed: session b-broken is unreadable");
}

#[test]
fn terminal_and_continued_elsewhere_runs_answer_the_same_under_owner_ended() {
    let env = Env::new();
    let done = env.dir("done");
    let gone = env.dir("gone");
    let moved = env.dir("moved");
    let elsewhere = env.dir("elsewhere");
    env.init("finished", &done, &[]);
    env.finish("finished", &done);
    env.init("cancelled", &gone, &[]);
    env.cancel("cancelled");
    env.init("v1", &moved, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");

    for path in [&done, &gone, &moved] {
        let plain = env.needed(path);
        assert_eq!(plain, (0, "not needed".to_string()));
        assert_eq!(env.needed_owner_ended(path), plain);
    }
}

#[test]
fn the_owner_ended_flag_writes_nothing() {
    let env = Env::new();
    let repo = env.dir("repo");
    let elsewhere = env.dir("elsewhere");
    env.init("v1", &repo, &[]);
    env.init("v2", &elsewhere, &[]);
    env.link("v2", "v1");
    env.init("running", &repo, &[]);
    env.init("broken", &repo, &[]);
    env.init("done", &repo, &[]);
    env.finish("done", &repo);
    env.corrupt_log("broken");
    let solo = env.dir("solo");
    env.init("solo-run", &solo, &[]);

    let before = env.store_hash();
    for path in [&repo, &elsewhere, &solo, &env.root] {
        env.needed_owner_ended(path);
    }
    assert_eq!(env.needed_owner_ended(&solo).0, 0);
    env.needed_owner_ended(&env.root.join("no/such/dir"));
    assert_eq!(env.store_hash(), before);
}

#[test]
fn the_help_describes_the_owner_ended_flag() {
    let env = Env::new();
    let out = env
        .cmd(&env.root)
        .args(["session", "needed", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("--owner-ended"), "{help}");
    assert!(help.contains("unfinished run"), "{help}");
}
