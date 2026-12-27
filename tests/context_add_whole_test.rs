//! A `koto context add` that stops half way (killed, or out of room) leaves
//! the key as it was, and nothing incomplete reaches the bucket (koto#375).
//!
//! The write is stopped for real: the command runs under a limit on the size
//! of a file it writes (`RLIMIT_FSIZE`), below the new content's size and
//! above everything else koto writes here. With the limit's signal at its
//! default action the process dies in the middle of the write; with the
//! signal ignored the same write fails with an error, as on a full disk.
//! Both work on Linux and macOS, except for an append, which macOS counts
//! against the limit from 0, not from the file's end: there the file appended
//! to lies on a small disk that is full (`support/full_volume.rs`).
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[cfg(target_os = "macos")]
#[path = "support/full_volume.rs"]
mod full_volume;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use std::path::{Path, PathBuf};
use std::process::Output;

const BUCKET: &str = "koto-context-whole";
const CLEARED: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "KOTO_SESSIONS_BASE",
    "KOTO_HOME",
    "KOTO_ANCHOR",
    "KOTO_WORKFLOWS_DIR",
    "KOTO_WRITE_WINDOW",
    "KOTO_DECIDER",
    "KOTO_TEST_PUSH_FAULT",
];

/// Past this many bytes a file can't grow under [`Stop`].
const ROOM: u64 = 20_000;
/// The size of the content whose write is stopped.
const NEW_LEN: usize = 60_000;
const OLD: &str = "the old value";

const TEMPLATE: &str = r#"---
name: whole-demo
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          choice: go
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#;

/// A workflow whose second state runs `act.sh` of the workspace.
const TICK_TEMPLATE: &str = r#"---
name: whole-tick
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: act
        when:
          choice: go
  act:
    default_action:
      command: bash act.sh
    transitions:
      - target: wait
  wait:
    accepts:
      choice:
        type: enum
        required: true
        values: [end]
    transitions:
      - target: done
        when:
          choice: end
  done:
    terminal: true
---

## start

Start here.

## act

Act.

## wait

Wait.

## done

Done.
"#;

/// The step's action: its add is killed half way (`ulimit -f` counts blocks
/// of 512 or 1,024 bytes, both below the new content's size), and the action
/// goes on, and waits while the file `hold` is there. The add's coverage
/// profile goes nowhere, as in [`limit_file_size`].
const ACT: &str = r#"
(ulimit -c 0; ulimit -f 30; LLVM_PROFILE_FILE=/dev/null exec "$KOTO" context add s k.md --from-file new.txt)
echo $? >add-ended.tmp
mv add-ended.tmp add-ended
i=0
while [ -e hold ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done
exit 0
"#;

/// How the write is stopped.
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// The process is killed in the middle of the write.
    Killed,
    /// The write fails in the middle, as on a full disk.
    NoRoom,
}

struct Host {
    home: PathBuf,
    ws: PathBuf,
}

struct Fixture {
    _root: tempfile::TempDir,
    root: PathBuf,
    s3: Option<FakeS3>,
    host: Host,
}

impl Fixture {
    fn local() -> Self {
        Self::with(None, TEMPLATE)
    }

    fn cloud() -> Self {
        Self::with(Some(FakeS3::start(BUCKET)), TEMPLATE)
    }

    /// A cloud store whose session's second state runs [`ACT`].
    fn cloud_tick() -> Self {
        let f = Self::with(Some(FakeS3::start(BUCKET)), TICK_TEMPLATE);
        let act = format!("KOTO='{}'\n{ACT}", koto_command::koto_bin().display());
        std::fs::write(f.host.ws.join("act.sh"), act).unwrap();
        f
    }

    /// A store holding session `s` of `template`.
    fn with(s3: Option<FakeS3>, template: &str) -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("demo.md"), template).unwrap();
        std::fs::write(ws.join("old.txt"), OLD).unwrap();
        std::fs::write(ws.join("new.txt"), "n".repeat(NEW_LEN)).unwrap();
        let f = Fixture {
            _root: tmp,
            host: Self::host_at(&root, "a"),
            root,
            s3,
        };
        f.ok(&["init", "s", "--template", "demo.md"]);
        f
    }

    /// A host with a home of its own, in the fixture's workspace.
    fn host_at(root: &Path, name: &str) -> Host {
        let home = root.join(format!("home-{name}"));
        std::fs::create_dir_all(&home).unwrap();
        Host {
            home,
            ws: root.join("ws"),
        }
    }

    fn command(&self, host: &Host, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED {
            cmd.env_remove(name);
        }
        cmd.current_dir(&host.ws)
            .env("HOME", &host.home)
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .stdin(std::process::Stdio::null())
            .args(args);
        if let Some(s3) = &self.s3 {
            cmd.env("KOTO_SESSION_BACKEND", "cloud")
                .env("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint())
                .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
                .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
                .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
                .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "whole-access-key")
                .env("KOTO_SESSION_CLOUD_SECRET_KEY", "whole-secret-key")
                .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        }
        cmd
    }

    /// The tick that runs [`ACT`].
    fn acting_tick(&self) -> std::process::Command {
        let go = [
            "next",
            "s",
            "--no-cleanup",
            "--with-data",
            r#"{"choice":"go"}"#,
        ];
        self.command(&self.host, &go)
    }

    /// Wait for the action's add to end, killed.
    fn action_add_was_killed(&self) {
        let ended = self.host.ws.join("add-ended");
        until("the action's add ended", || ended.exists());
        let code = std::fs::read_to_string(&ended).unwrap();
        assert_eq!(code.trim(), (128 + libc::SIGXFSZ).to_string());
    }

    fn koto(&self, args: &[&str]) -> Output {
        self.command(&self.host, args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    fn add(&self, key: &str, file: &str) {
        self.ok(&["context", "add", "s", key, "--from-file", file]);
    }

    /// `koto <args>`, stopped by its first write past [`ROOM`] bytes, which
    /// must be what ended it.
    fn stopped(&self, stop: Stop, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = self.command(&self.host, args);
        cmd.envs(env.iter().copied());
        limit_file_size(&mut cmd, stop);
        let out = cmd.output().unwrap();
        use std::os::unix::process::ExitStatusExt;
        match stop {
            Stop::Killed => assert_eq!(
                out.status.signal(),
                Some(libc::SIGXFSZ),
                "{}",
                describe(&out)
            ),
            Stop::NoRoom => assert!(
                out.status.code().is_some_and(|code| code != 0),
                "{}",
                describe(&out)
            ),
        }
        out
    }

    /// `koto context add s <key>` of the new content, stopped half way.
    fn stopped_add(&self, stop: Stop, key: &str) -> Output {
        self.stopped(
            stop,
            &["context", "add", "s", key, "--from-file", "new.txt"],
            &[],
        )
    }

    fn get(&self, key: &str) -> Option<String> {
        let out = self.koto(&["context", "get", "s", key]);
        out.status
            .success()
            .then(|| String::from_utf8(out.stdout).unwrap())
    }

    fn exists(&self, key: &str) -> bool {
        self.koto(&["context", "exists", "s", key]).status.success()
    }

    fn session_dir(&self) -> PathBuf {
        self.host.home.join(".koto/sessions/s")
    }

    fn s3(&self) -> &FakeS3 {
        self.s3.as_ref().unwrap()
    }

    /// The bucket key of context key `key` of `s`.
    fn ctx_key(&self, key: &str) -> String {
        let log = "/s/koto-s.state.jsonl";
        let keys = self.s3().keys();
        let prefix = keys.iter().find_map(|k| k.strip_suffix(log)).unwrap();
        format!("{prefix}/s/ctx/{key}")
    }

    fn bucket_value(&self, key: &str) -> Option<String> {
        let bytes = self.s3().object(&self.ctx_key(key))?;
        Some(String::from_utf8(bytes).unwrap())
    }

    /// The keys the bucket's manifest lists.
    fn bucket_lists(&self) -> Vec<String> {
        let bytes = self.s3().object(&self.ctx_key("manifest.json")).unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        manifest["keys"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    /// The temporary files under the session's folder.
    fn temporary_files(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.path().is_dir() {
                    walk(&entry.path(), out);
                } else if name.contains(".tmp") {
                    out.push(entry.path());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.session_dir(), &mut out);
        out
    }
}

/// Run `cmd` with no file able to grow past [`ROOM`] bytes.
///
/// Under coverage, an instrumented koto writes its profile on exit. The
/// limit would cut that file off too, and one corrupt profile fails the
/// whole report's merge, so `cmd` sends its profile nowhere.
fn limit_file_size(cmd: &mut std::process::Command, stop: Stop) {
    use std::os::unix::process::CommandExt;
    cmd.env("LLVM_PROFILE_FILE", "/dev/null");
    let limit = libc::rlimit {
        rlim_cur: ROOM as libc::rlim_t,
        rlim_max: ROOM as libc::rlim_t,
    };
    let action = match stop {
        Stop::Killed => libc::SIG_DFL,
        Stop::NoRoom => libc::SIG_IGN,
    };
    // SAFETY: `setrlimit` and `signal` are async-signal-safe, and nothing
    // else runs between the fork and the exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                || libc::signal(libc::SIGXFSZ, action) == libc::SIG_ERR
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Wait up to a minute for `there`.
fn until(what: &str, there: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !there() {
        assert!(started.elapsed().as_secs() < 60, "never came: {what}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn describe(o: &Output) -> String {
    format!(
        "{:?}; stdout: {}; stderr: {}",
        o.status,
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// A cut value is told by its size: a failure prints that, not its bytes.
fn shown(value: Option<String>) -> String {
    match value {
        None => "no value".to_string(),
        Some(v) if v.len() < 100 => v,
        Some(v) => format!("{} bytes", v.len()),
    }
}

fn whole_new() -> String {
    format!("{NEW_LEN} bytes")
}

/// The add's own failure is its answer: it names the content file, and
/// nothing says the value is stored or tells the caller to push it.
fn assert_own_error(out: &Output) {
    let text = describe(out);
    assert!(!text.contains("push_owed"), "{text}");
    assert!(!text.contains("session flush"), "{text}");
    assert!(!text.contains("\"applied\":true"), "{text}");
    assert_eq!(out.status.code(), Some(3), "{text}");
    let object: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(object["command"], "context add", "{text}");
    let error = object["error"].as_str().unwrap();
    assert!(error.contains("failed to write content file"), "{text}");
    assert!(error.contains("os error"), "the cause is named: {text}");
}

fn an_existing_key_keeps_its_value(stop: Stop) {
    let f = Fixture::local();
    f.add("k.md", "old.txt");
    let out = f.stopped_add(stop, "k.md");
    assert_eq!(
        shown(f.get("k.md")),
        OLD,
        "the key is left truncated or empty"
    );
    if matches!(stop, Stop::NoRoom) {
        assert_own_error(&out);
    }
    // The next add is an ordinary one.
    f.add("k.md", "new.txt");
    assert_eq!(shown(f.get("k.md")), whole_new());
    assert_eq!(f.temporary_files(), Vec::<PathBuf>::new());
}

fn a_new_key_stays_absent(stop: Stop) {
    let f = Fixture::local();
    let out = f.stopped_add(stop, "deep/k.md");
    assert_eq!(shown(f.get("deep/k.md")), "no value");
    assert!(!f.exists("deep/k.md"));
    if matches!(stop, Stop::NoRoom) {
        assert_own_error(&out);
    }
    let listed = f.ok(&["context", "list", "s"]);
    assert_eq!(String::from_utf8_lossy(&listed.stdout).trim(), "[]");
    f.add("deep/k.md", "new.txt");
    assert_eq!(shown(f.get("deep/k.md")), whole_new());
}

#[test]
fn an_add_killed_half_way_keeps_the_old_value() {
    an_existing_key_keeps_its_value(Stop::Killed);
}

#[test]
fn an_add_without_room_keeps_the_old_value() {
    an_existing_key_keeps_its_value(Stop::NoRoom);
}

#[test]
fn a_new_key_whose_add_is_killed_stays_absent() {
    a_new_key_stays_absent(Stop::Killed);
}

#[test]
fn a_new_key_whose_add_has_no_room_stays_absent() {
    a_new_key_stays_absent(Stop::NoRoom);
}

/// After a stopped add of `key`, holding `value` before it: the next add of
/// another key and a flush put nothing incomplete in the bucket.
fn the_bucket_holds_only_whole_values(stop: Stop, key: &str, value: Option<&str>) {
    let f = Fixture::cloud();
    f.add("first.md", "old.txt");
    if value.is_some() {
        f.add(key, "old.txt");
    }
    f.s3().clear_requests();
    let out = f.stopped_add(stop, key);
    let before = value.unwrap_or("no value");
    if matches!(stop, Stop::NoRoom) {
        assert_own_error(&out);
        let owed = koto::session::owed::owed(&f.session_dir());
        assert!(
            !owed.iter().any(|o| o.key.is_some())
                && !owed
                    .iter()
                    .any(|o| o.object == koto::session::owed::OwedClass::ContextManifest),
            "a failed add owes nothing of its own: {owed:?}"
        );
    }
    assert_eq!(shown(f.get(key)), before);
    assert_eq!(shown(f.bucket_value(key)), before);

    f.add("other.md", "old.txt");
    assert_eq!(shown(f.bucket_value(key)), before, "after the next add");
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value(key)), before, "after the flush");
    assert_eq!(shown(f.get(key)), before);
    let mut listed = vec!["first.md", "other.md"];
    if value.is_some() {
        listed.push(key);
    }
    listed.sort();
    assert_eq!(f.bucket_lists(), listed);
    let stray: Vec<String> = f
        .s3()
        .keys()
        .into_iter()
        .filter(|k| k.contains(".tmp"))
        .collect();
    assert_eq!(stray, Vec::<String>::new());

    f.add(key, "new.txt");
    assert_eq!(shown(f.bucket_value(key)), whole_new());
}

#[test]
fn an_add_killed_half_way_uploads_nothing_incomplete() {
    the_bucket_holds_only_whole_values(Stop::Killed, "k.md", Some(OLD));
}

#[test]
fn an_add_without_room_uploads_nothing_incomplete_and_owes_nothing() {
    the_bucket_holds_only_whole_values(Stop::NoRoom, "k.md", Some(OLD));
}

#[test]
fn a_new_key_whose_add_is_killed_never_reaches_the_bucket() {
    the_bucket_holds_only_whole_values(Stop::Killed, "k.md", None);
}

#[test]
fn a_new_key_whose_add_has_no_room_never_reaches_the_bucket() {
    the_bucket_holds_only_whole_values(Stop::NoRoom, "k.md", None);
}

/// An add that failed keeps the mark an earlier add left: the bucket still
/// lacks that one's value.
#[test]
fn a_failed_add_keeps_what_an_earlier_one_left_owed() {
    let f = Fixture::cloud();
    f.ok(&[
        "--offline",
        "context",
        "add",
        "s",
        "k.md",
        "--from-file",
        "old.txt",
    ]);
    assert_eq!(f.bucket_value("k.md"), None);
    let out = f.stopped(
        Stop::NoRoom,
        &[
            "--offline",
            "context",
            "add",
            "s",
            "k.md",
            "--from-file",
            "new.txt",
        ],
        &[],
    );
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), OLD);
    assert!(f.bucket_lists().contains(&"k.md".to_string()));
    assert_own_error(&out);
}

/// Inside a write window the add is recorded and pushed by the flush.
fn a_window_flushes_only_whole_values(stop: Stop) {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    for key in ["k.md", "new.md"] {
        f.stopped(
            stop,
            &["context", "add", "s", key, "--from-file", "new.txt"],
            &[("KOTO_WRITE_WINDOW", "s")],
        );
    }
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), OLD);
    assert_eq!(shown(f.bucket_value("new.md")), "no value");
    assert_eq!(f.bucket_lists(), ["k.md"]);
}

#[test]
fn a_window_whose_add_was_killed_flushes_only_whole_values() {
    a_window_flushes_only_whole_values(Stop::Killed);
}

#[test]
fn a_window_whose_add_had_no_room_flushes_only_whole_values() {
    a_window_flushes_only_whole_values(Stop::NoRoom);
}

/// A key this host has no copy of, whose add here is killed before it
/// stored anything: the value the bucket holds is another writer's, and the
/// flush leaves it.
fn another_writers_value_stays(window: bool) {
    let f = Fixture::cloud();
    f.add("first.md", "old.txt");
    let theirs = f.ctx_key("k.md");
    f.s3().put(&theirs, b"another writer's value");
    let env: &[(&str, &str)] = match window {
        true => &[("KOTO_WRITE_WINDOW", "s")],
        false => &[],
    };
    f.stopped(
        Stop::Killed,
        &["context", "add", "s", "k.md", "--from-file", "new.txt"],
        env,
    );
    f.ok(&["session", "flush", "s"]);
    assert_eq!(
        shown(f.bucket_value("k.md")),
        "another writer's value",
        "the flush neither replaced nor deleted it"
    );
}

#[test]
fn a_flush_after_a_killed_add_leaves_another_writers_value() {
    another_writers_value_stays(false);
}

#[test]
fn a_windows_flush_after_a_killed_add_leaves_another_writers_value() {
    another_writers_value_stays(true);
}

/// The same where the add is a step's own: it dies, and the `koto next`
/// that ran it goes on and pushes what the step wrote.
#[test]
fn a_tick_whose_add_is_killed_leaves_another_writers_value() {
    let f = Fixture::cloud_tick();
    f.add("first.md", "old.txt");
    f.s3().put(&f.ctx_key("k.md"), b"another writer's value");
    let out = f.acting_tick().output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    f.action_add_was_killed();
    assert_eq!(shown(f.bucket_value("k.md")), "another writer's value");
}

/// The tick dies too, before it pushed anything, and a flush settles what it
/// left.
#[test]
fn a_flush_after_a_killed_tick_leaves_another_writers_value() {
    let f = Fixture::cloud_tick();
    f.add("first.md", "old.txt");
    f.s3().put(&f.ctx_key("k.md"), b"another writer's value");
    let hold = f.host.ws.join("hold");
    std::fs::write(&hold, "").unwrap();
    let mut tick = f.acting_tick().spawn().unwrap();
    f.action_add_was_killed();
    tick.kill().unwrap();
    tick.wait().unwrap();
    std::fs::remove_file(&hold).unwrap();
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), "another writer's value");
}

/// A key this host has: the old value stays whole, here and in the bucket.
#[test]
fn a_tick_whose_add_is_killed_keeps_the_old_value() {
    let f = Fixture::cloud_tick();
    f.add("k.md", "old.txt");
    let out = f.acting_tick().output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    f.action_add_was_killed();
    assert_eq!(shown(f.get("k.md")), OLD);
    assert_eq!(shown(f.bucket_value("k.md")), OLD);
    assert_eq!(f.bucket_lists(), ["k.md"]);
}

/// A window whose only add stopped has nothing to send, so the bucket's
/// manifest keeps what another host listed there meanwhile.
#[test]
fn a_window_whose_only_add_was_killed_leaves_the_buckets_manifest() {
    let f = Fixture::cloud();
    f.add("first.md", "old.txt");
    f.stopped(
        Stop::Killed,
        &["context", "add", "s", "k.md", "--from-file", "new.txt"],
        &[("KOTO_WRITE_WINDOW", "s")],
    );
    let at = f.ctx_key("manifest.json");
    let mut theirs: serde_json::Value =
        serde_json::from_slice(&f.s3().object(&at).unwrap()).unwrap();
    theirs["keys"]["k.md"] = theirs["keys"]["first.md"].clone();
    f.s3().put(&at, theirs.to_string().as_bytes());
    f.ok(&["session", "flush", "s"]);
    assert_eq!(f.bucket_lists(), ["first.md", "k.md"]);
}

/// An add in a window that finds no room leaves the window with nothing to
/// send for its key: a value another host put there stays, also for a key
/// this host has an older copy of.
#[test]
fn a_windows_failed_add_never_sends_the_older_copy_here() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    let at = f.ctx_key("k.md");
    f.s3().put(&at, b"another host's value");
    f.stopped(
        Stop::NoRoom,
        &["context", "add", "s", "k.md", "--from-file", "new.txt"],
        &[("KOTO_WRITE_WINDOW", "s")],
    );
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), "another host's value");
}

/// An add in a window that has no room for its line in the window's journal
/// stops there, and answers as one that has none for its content.
#[test]
fn a_windows_add_without_room_for_its_journal_gives_its_own_error() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    let journal = f.session_dir().join(koto::session::batch::JOURNAL_FILE);
    let line = "{\"op\":\"add\",\"key\":\"k.md\"}\n";
    std::fs::write(&journal, line.repeat(ROOM as usize / line.len() + 1)).unwrap();
    std::fs::write(f.host.ws.join("small.txt"), "small and new").unwrap();
    #[cfg(target_os = "macos")]
    let out = full_volume::with_room(&journal, 0, || {
        let args = ["context", "add", "s", "k.md", "--from-file", "small.txt"];
        let mut add = f.command(&f.host, &args);
        add.env("KOTO_WRITE_WINDOW", "s").output().unwrap()
    });
    #[cfg(not(target_os = "macos"))]
    let out = f.stopped(
        Stop::NoRoom,
        &["context", "add", "s", "k.md", "--from-file", "small.txt"],
        &[("KOTO_WRITE_WINDOW", "s")],
    );
    assert_own_error(&out);
    assert_eq!(shown(f.get("k.md")), OLD);
}

/// A key a window added and a later command removed, while the window's
/// writes couldn't be pushed, is gone from the bucket after the flush.
#[test]
fn a_removal_beside_an_open_window_reaches_the_bucket() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    let args = ["context", "add", "s", "k.md", "--from-file", "old.txt"];
    let mut add = f.command(&f.host, &args);
    let added = add.env("KOTO_WRITE_WINDOW", "s").output().unwrap();
    assert!(added.status.success(), "{}", describe(&added));
    f.ok(&["--offline", "context", "remove", "s", "k.md"]);
    assert!(f.bucket_value("k.md").is_some(), "nothing was pushed yet");
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), "no value");
    assert_eq!(f.bucket_lists(), Vec::<String>::new());
}

/// Host b, whose window's add of `k.md` was killed before it stored
/// anything, and which then removed the key with nothing reaching the
/// bucket. The bucket holds host a's value of a key b never had.
fn a_key_removed_after_a_killed_add() -> Fixture {
    let mut f = Fixture::cloud();
    f.add("first.md", "old.txt");
    f.add("k.md", "old.txt");
    f.host = Fixture::host_at(&f.root, "b");
    assert_eq!(shown(f.get("first.md")), OLD);
    f.stopped(
        Stop::Killed,
        &["context", "add", "s", "k.md", "--from-file", "new.txt"],
        &[("KOTO_WRITE_WINDOW", "s")],
    );
    f.ok(&["--offline", "context", "remove", "s", "k.md"]);
    assert_eq!(shown(f.bucket_value("k.md")), OLD, "nothing was pushed yet");
    f
}

/// The removed key is gone for the host that removed it, though it reads
/// before its flush, and for another host after that.
#[test]
fn a_key_removed_after_a_killed_add_stays_removed_when_read() {
    let mut f = a_key_removed_after_a_killed_add();
    assert_eq!(shown(f.get("k.md")), "no value");
    assert!(!f.exists("k.md"));
    f.ok(&["session", "flush", "s"]);
    f.host = Fixture::host_at(&f.root, "c");
    assert_eq!(shown(f.get("k.md")), "no value");
    assert!(!f.exists("k.md"));
}

#[test]
fn a_key_removed_after_a_killed_add_is_deleted_by_the_flush() {
    let f = a_key_removed_after_a_killed_add();
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("k.md")), "no value");
    assert_eq!(f.bucket_lists(), ["first.md"]);
}

/// Part of a line in a window's journal, as an older koto that was killed
/// left it, at the end or in front of its next line: the flush gets past it
/// and sends every write that was made.
#[test]
fn a_window_flushes_past_half_a_line_in_its_journal() {
    use std::io::Write;
    let f = Fixture::cloud();
    let journal = f.session_dir().join(koto::session::batch::JOURNAL_FILE);
    let half = || {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        file.write_all(br#"{"op":"add","key":"lo"#).unwrap();
    };
    let add = |key: &str| {
        let args = ["context", "add", "s", key, "--from-file", "old.txt"];
        let mut cmd = f.command(&f.host, &args);
        let out = cmd.env("KOTO_WRITE_WINDOW", "s").output().unwrap();
        assert!(out.status.success(), "{}", describe(&out));
    };
    add("a.md");
    half();
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("a.md")), OLD);

    add("b.md");
    half();
    let mut merged = std::fs::read(&journal).unwrap();
    merged.extend_from_slice(b"{\"op\":\"add\",\"key\":\"a.md\"}\n");
    std::fs::write(&journal, merged).unwrap();
    f.ok(&["session", "flush", "s"]);
    assert_eq!(shown(f.bucket_value("b.md")), OLD);
    assert_eq!(f.bucket_lists(), ["a.md", "b.md"]);
}

/// The manifest of `s`, grown past [`ROOM`] by many keys, so that a command
/// without room stops at the manifest and at nothing before it.
fn grow_the_manifest(f: &Fixture) -> PathBuf {
    let ctx = f.session_dir().join("ctx");
    let path = ctx.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = manifest["keys"]["k.md"].clone();
    for n in 0..300 {
        let key = format!("one-of-many-{n}.md");
        std::fs::copy(ctx.join("k.md"), ctx.join(&key)).unwrap();
        manifest["keys"][key] = entry.clone();
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > ROOM);
    path
}

/// An add whose content fits and whose manifest doesn't changes neither.
#[test]
fn an_add_without_room_for_the_manifest_changes_nothing() {
    let f = Fixture::local();
    f.add("k.md", "old.txt");
    let manifest = grow_the_manifest(&f);
    let before = std::fs::read(&manifest).unwrap();
    std::fs::write(f.host.ws.join("small.txt"), "small and new").unwrap();
    let out = f.stopped(
        Stop::NoRoom,
        &["context", "add", "s", "k.md", "--from-file", "small.txt"],
        &[],
    );
    assert_eq!(shown(f.get("k.md")), OLD);
    assert!(std::fs::read(&manifest).unwrap() == before, "the manifest");
    assert_own_error(&out);
    assert_eq!(f.temporary_files(), Vec::<PathBuf>::new());
}

/// A failed add counts no write: the version record, which the next command
/// compares with the bucket's, is as it was.
#[test]
fn a_failed_add_counts_no_write() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    let record = f.session_dir().join("version.json");
    let before = std::fs::read_to_string(&record).unwrap();
    f.stopped_add(Stop::NoRoom, "k.md");
    assert_eq!(std::fs::read_to_string(&record).unwrap(), before);
}

/// An add while `koto session resolve --keep remote` reads the bucket: the
/// resolve finds the key it didn't fetch and writes nothing over it.
#[test]
fn a_pull_never_loses_an_add_made_while_it_reads_the_bucket() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    let at = f.ctx_key("k.md");
    f.s3().put(&at, b"the bucket's value");
    f.s3().clear_requests();
    f.s3()
        .hold("GET", &at, std::time::Duration::from_millis(1500));
    let resolve = ["session", "resolve", "s", "--keep", "remote"];
    let pull = f
        .command(&f.host, &resolve)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    until("the pull reads the key", || {
        f.s3()
            .requests()
            .iter()
            .any(|r| r.method == "GET" && r.key == at)
    });
    let args = ["context", "add", "s", "new.md", "--from-file", "old.txt"];
    let mut add = f.command(&f.host, &args);
    let added = add.env("KOTO_WRITE_WINDOW", "s").output().unwrap();
    let pulled = pull.wait_with_output().unwrap();
    assert!(added.status.success(), "{}", describe(&added));
    assert_eq!(shown(f.get("new.md")), OLD, "{}", describe(&pulled));
    let listed = f.ok(&["context", "list", "s"]);
    let listed: Vec<String> = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(listed.contains(&"new.md".to_string()), "{listed:?}");
    // On a slow machine the pull can be over before the add starts.
    if !pulled.status.success() {
        let text = describe(&pulled);
        assert!(text.contains("nothing was written"), "{text}");
        assert_eq!(shown(f.get("k.md")), OLD);
    }
}

/// What killed adds leave behind doesn't pile up, is no key, and is gone
/// after the next add.
#[test]
fn what_killed_adds_leave_behind_does_not_pile_up() {
    let f = Fixture::local();
    f.add("k.md", "old.txt");
    for key in ["k.md", "a/b.md", "c.md"] {
        f.stopped_add(Stop::Killed, key);
    }
    let held = ["k.md", "a/b.md", "c.md"].map(|key| shown(f.get(key)));
    assert_eq!(held, [OLD, "no value", "no value"]);
    let left = f.temporary_files();
    assert!(left.len() <= 1, "one file at most is left: {left:?}");
    for file in &left {
        assert!(!file.starts_with(f.session_dir().join("ctx")), "{file:?}");
    }
    let listed = f.ok(&["context", "list", "s"]);
    let listed: Vec<String> = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed, ["k.md"]);
    f.add("d.md", "old.txt");
    assert_eq!(f.temporary_files(), Vec::<PathBuf>::new());
}

/// `koto session resolve --keep remote` replaces this host's keys with the
/// bucket's; one stopped half way leaves each key whole.
#[test]
fn a_pull_stopped_half_way_leaves_each_key_whole() {
    let f = Fixture::cloud();
    f.add("k.md", "old.txt");
    f.s3()
        .put(&f.ctx_key("k.md"), "n".repeat(NEW_LEN).as_bytes());
    let resolve = ["session", "resolve", "s", "--keep", "remote"];
    f.stopped(Stop::Killed, &resolve, &[]);
    let held = std::fs::read_to_string(f.session_dir().join("ctx/k.md")).unwrap();
    assert_eq!(shown(Some(held)), OLD);
    f.ok(&resolve);
    let held = std::fs::read_to_string(f.session_dir().join("ctx/k.md")).unwrap();
    assert_eq!(shown(Some(held)), whole_new());
}

/// `koto config set` stopped half way leaves the file as it was, and a
/// config file that is a link stays one.
#[test]
fn a_config_write_without_room_keeps_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::local();
    let koto = f.host.home.join(".koto");
    let real = f.root.join("dotfiles-config.toml");
    std::fs::write(&real, "[session.cloud]\nregion = \"eu-west-1\"\n").unwrap();
    std::os::unix::fs::symlink(&real, koto.join("config.toml")).unwrap();
    let region = || {
        let out = f.koto(&["config", "get", "session.cloud.region"]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(region(), "eu-west-1");

    let long = "x".repeat(NEW_LEN);
    let set = |value: &str| -> Vec<String> {
        ["config", "set", "--user", "session.cloud.region", value]
            .map(String::from)
            .to_vec()
    };
    let args = set(&long);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    f.stopped(Stop::NoRoom, &args, &[]);
    assert_eq!(region(), "eu-west-1", "the old file stands");

    f.ok(&[
        "config",
        "set",
        "--user",
        "session.cloud.region",
        "us-east-1",
    ]);
    assert_eq!(region(), "us-east-1");
    let link = std::fs::symlink_metadata(koto.join("config.toml")).unwrap();
    assert!(link.file_type().is_symlink(), "the link stays a link");
    let mode = std::fs::metadata(&real).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(std::fs::read_to_string(&real)
        .unwrap()
        .contains("us-east-1"));
}

/// The same for the project's config file, which `koto config set` replaces
/// in place of the one it was trusted at.
#[test]
fn a_project_config_write_without_room_keeps_the_file() {
    let f = Fixture::local();
    let set = |value: &str| ["config", "set", "session.cloud.region", value].map(String::from);
    let first = set("eu-west-1");
    f.ok(&first.each_ref().map(String::as_str));
    let path = f.host.ws.join(".koto/config.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(before.contains("eu-west-1"));
    let long = set(&"x".repeat(NEW_LEN));
    f.stopped(Stop::NoRoom, &long.each_ref().map(String::as_str), &[]);
    assert_eq!(shown(std::fs::read_to_string(&path).ok()), before);
    let next = set("us-east-1");
    f.ok(&next.each_ref().map(String::as_str));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("us-east-1"));
}
