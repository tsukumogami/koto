//! A tick's own overrides of its commands' environment (koto#848):
//! `koto next --tick-env NAME=VALUE` for a named set of build settings, and
//! `koto next --tick-path DIR` for a directory under a host-configured root,
//! each applied to the commands that tick starts and recorded as an event.
//! A tick without them runs its commands exactly as before, and says in
//! the response's `command_env_notice` when its caller had a `PATH` or build
//! setting the commands won't get.
//!
//! Every `koto` here runs with a cleared environment plus what the test
//! sets, so a `CARGO_*` the test runner itself has never reaches it. A fake
//! toolchain directory under the test's temporary directory stands in for a
//! real one: its `cargo` prints `pinned`, and the `cargo` on the session's
//! recorded `PATH` prints `other`.

#![cfg(unix)]

#[path = "support/host_session.rs"]
mod host_session;

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/run_locks.rs"]
mod run_locks;

use assert_cmd::Command;
use assert_fs::TempDir;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// harness
// ---------------------------------------------------------------------------

/// A system `PATH` that finds the coreutils these templates use.
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

struct Env {
    _tmp: TempDir,
    /// The temporary directory's canonical path. koto resolves the
    /// toolchain path it records, so on a host whose temporary directory
    /// sits behind a symlink (macOS: `/var` -> `/private/var`) a
    /// non-canonical root would never compare equal to it.
    root: PathBuf,
    cwd: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let cwd = root.join("work");
        for dir in ["work", "sessions", "out", "koto-root"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Env {
            _tmp: tmp,
            root,
            cwd,
        }
    }

    /// Every background run's runner, as `(pid, start token)` from its
    /// `run.json`.
    fn runners(&self) -> Vec<(u32, u64)> {
        let mut found = Vec::new();
        let Ok(sessions) = std::fs::read_dir(self.home().join("sessions")) else {
            return found;
        };
        for session in sessions.flatten() {
            let Ok(runs) = std::fs::read_dir(session.path().join("runs")) else {
                continue;
            };
            for run in runs.flatten() {
                let Ok(text) = std::fs::read_to_string(run.path().join("run.json")) else {
                    continue;
                };
                let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if let (Some(pid), Some(start)) = (
                    record["runner_pid"].as_u64(),
                    record["runner_start"].as_u64(),
                ) {
                    found.push((pid as u32, start));
                }
            }
        }
        found
    }

    fn home(&self) -> &Path {
        &self.root
    }

    fn out(&self) -> PathBuf {
        self.home().join("out")
    }

    fn read_out(&self, file: &str) -> String {
        std::fs::read_to_string(self.out().join(file)).unwrap_or_default()
    }

    /// The host config, `<koto root>/config.toml`.
    fn host_config(&self, text: &str) {
        std::fs::write(self.home().join("koto-root").join("config.toml"), text).unwrap();
    }

    /// A `cargo` that prints `answer`, alone in `dir` under the home.
    fn cargo_dir(&self, dir: &str, answer: &str) -> PathBuf {
        let d = self.home().join(dir);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("cargo");
        std::fs::write(&p, format!("#!/bin/sh\necho {answer}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        d
    }

    /// The fake toolchain's `bin`, under the root a host would list.
    fn toolchain(&self) -> PathBuf {
        self.cargo_dir("rustup/toolchains/1.95.0-test/bin", "pinned")
    }

    fn toolchains_root(&self) -> PathBuf {
        self.home().join("rustup").join("toolchains")
    }

    /// The `PATH` sessions are created with: a non-rustup `cargo` first.
    fn recorded_path(&self) -> String {
        let other = self.cargo_dir("usrlocal/bin", "other");
        format!("{}:{SYSTEM_PATH}", other.display())
    }

    /// A `koto` with nothing inherited from the test process.
    fn koto(&self, extra: &[(&str, &str)]) -> Command {
        let mut cmd = koto_command::koto();
        cmd.env_clear();
        cmd.current_dir(&self.cwd);
        cmd.env("PATH", self.recorded_path());
        cmd.env("HOME", self.home());
        cmd.env("KOTO_HOME", self.home().join("koto-root"));
        cmd.env("KOTO_SESSIONS_BASE", self.home().join("sessions"));
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, extra: &[(&str, &str)], args: &[&str]) -> Run {
        Run::from(self.koto(extra).args(args).output().unwrap())
    }

    fn template(&self, name: &str, body: &str) -> String {
        let path = self.home().join(name);
        std::fs::write(&path, body.replace("OUT", self.out().to_str().unwrap())).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn init(&self, name: &str, tpl: &str) {
        let r = self.run(&[], &["init", name, "--template", tpl]);
        assert!(r.success, "init {name}: {}", r.stderr);
    }

    /// `koto next` with `flags` after the session name.
    fn next(&self, extra: &[(&str, &str)], name: &str, flags: &[&str]) -> Run {
        let mut args = vec!["next", name, "--no-cleanup"];
        args.extend_from_slice(flags);
        self.run(extra, &args)
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.home().join("sessions").join(name)
    }

    fn events(&self, name: &str) -> Vec<serde_json::Value> {
        let log = self
            .session_dir(name)
            .join(format!("koto-{}.state.jsonl", name));
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .skip(1)
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn of_type(&self, name: &str, ty: &str) -> Vec<serde_json::Value> {
        self.events(name)
            .into_iter()
            .filter(|e| e["type"] == ty)
            .collect()
    }

    fn runs(&self, name: &str) -> Vec<PathBuf> {
        let mut runs: Vec<PathBuf> = std::fs::read_dir(self.session_dir(name).join("runs"))
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        runs.sort();
        runs
    }
}

/// Nothing a test started outlives it, passed or panicked: each background
/// runner still alive is killed with its process group (the runner calls
/// `setsid`, so the group id is its pid), and the drop waits until it is
/// gone before the temporary directory goes. A pid is signalled only while
/// it still has the start time `run.json` recorded, so a reused pid is left
/// alone.
impl Drop for Env {
    fn drop(&mut self) {
        let alive = |pid: u32, start: u64| {
            koto::engine::background::process_start_token(pid) == Some(start)
        };
        let runners = self.runners();
        for &(pid, start) in &runners {
            if pid > 1 && pid <= i32::MAX as u32 && alive(pid, start) {
                // SAFETY: SIGKILL to a process group whose leader was just
                // checked to be the runner this test started.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
        let started = Instant::now();
        while runners.iter().any(|&(pid, start)| alive(pid, start))
            && started.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Run {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl From<std::process::Output> for Run {
    fn from(output: std::process::Output) -> Self {
        Run {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        }
    }
}

fn wait_for(path: &Path, limit: Duration) {
    let started = Instant::now();
    while !path.exists() {
        assert!(
            started.elapsed() < limit,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What a command saw: the two build settings and which `cargo` answers.
const OBSERVE: &str =
    r#"printf "%s %s %s\n" "${CARGO_BUILD_JOBS-unset}" "${CARGO_INCREMENTAL-unset}" "$(cargo)""#;

/// A one-shot action that appends what it saw, then a gate that holds the
/// state, so every tick runs the action's state again.
fn observe_template() -> String {
    holding_template(OBSERVE)
}

/// What a command saw of the two Go settings.
const OBSERVE_GO: &str = r#"printf "%s %s\n" "${GOMAXPROCS-unset}" "${GOTOOLCHAIN-unset}""#;

/// [`observe_template`]'s shape around any `observe` command.
fn holding_template(observe: &str) -> String {
    format!(
        r#"---
name: observe
version: "1.0"
initial_state: build
states:
  build:
    default_action:
      command: '{observe} >> OUT/action.txt'
    gates:
      held:
        type: command
        command: '{observe} >> OUT/gate.txt; false'
        overridable: false
    transitions:
      - target: done
  done:
    terminal: true
---

## build

Build.

## done

Done.
"#
    )
}

/// A background action that appends what it saw and fails, so the tick
/// after its failure is read starts a new run.
fn background_template() -> String {
    format!(
        r#"---
name: relaunch
version: "1.0"
initial_state: suite
states:
  suite:
    default_action:
      command: '{OBSERVE} >> OUT/suite.txt; exit 3'
      background: true
      timeout_secs: 30
    transitions:
      - target: done
  done:
    terminal: true
---

## suite

Run the suite.

## done

Done.
"#
    )
}

fn roots_config(root: &Path) -> String {
    format!(
        "[command_env]\ntick_path_roots = [{:?}]\n",
        root.display().to_string()
    )
}

// ---------------------------------------------------------------------------
// the case in the issue
// ---------------------------------------------------------------------------

/// The issue's case: the recorded `PATH` has a non-rustup `cargo` first, and
/// the caller wants a pinned toolchain and a job cap for one tick. With the
/// flags, the tick's action and gate get both; the tick records what it
/// applied.
#[test]
fn a_flagged_tick_gives_its_commands_the_toolchain_and_the_job_cap() {
    let env = Env::new();
    let toolchain = env.toolchain();
    env.host_config(&roots_config(&env.toolchains_root()));
    env.init("wf", &env.template("observe.md", &observe_template()));

    let r = env.next(
        &[],
        "wf",
        &[
            "--tick-path",
            toolchain.to_str().unwrap(),
            "--tick-env",
            "CARGO_BUILD_JOBS=8",
            "--tick-env",
            "CARGO_INCREMENTAL=0",
        ],
    );
    assert!(r.success, "stdout={} stderr={}", r.stdout, r.stderr);
    assert_eq!(env.read_out("action.txt"), "8 0 pinned\n");
    assert_eq!(env.read_out("gate.txt"), "8 0 pinned\n");

    let overrides = env.of_type("wf", "command_env_override");
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    let payload = &overrides[0]["payload"];
    assert_eq!(payload["state"], "build");
    assert_eq!(payload["path_prepend"], toolchain.to_str().unwrap());
    assert_eq!(payload["vars"]["CARGO_BUILD_JOBS"], "8");
    assert_eq!(payload["vars"]["CARGO_INCREMENTAL"], "0");
    let applied = notice(&r.stdout).expect("an applied override is named");
    assert!(applied.contains("CARGO_BUILD_JOBS=8"), "{applied}");
    assert!(!r.stderr.contains("CARGO_BUILD_JOBS"), "{}", r.stderr);
}

/// The response's `command_env_notice`, when it carries one. Stdout must be
/// one JSON document: a caller that merges stderr into it still parses.
fn notice(stdout: &str) -> Option<String> {
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    v.get("command_env_notice")
        .map(|n| n.as_str().expect("a string").to_string())
}

/// Before this change the prefix in the issue was dropped without a word.
/// Without the flags the commands still get the recorded environment, and
/// the response says which of the caller's values didn't reach them.
#[test]
fn an_unflagged_tick_names_what_it_did_not_apply() {
    let env = Env::new();
    let toolchain = env.toolchain();
    env.init("wf", &env.template("observe.md", &observe_template()));

    let prefixed = format!("{}:{}", toolchain.display(), env.recorded_path());
    let r = env.next(
        &[
            ("PATH", prefixed.as_str()),
            ("CARGO_BUILD_JOBS", "8"),
            ("CARGO_INCREMENTAL", "0"),
        ],
        "wf",
        &[],
    );
    assert!(r.success, "stdout={} stderr={}", r.stdout, r.stderr);
    assert_eq!(env.read_out("action.txt"), "unset unset other\n");
    let named = notice(&r.stdout).expect("a notice");
    for name in ["PATH", "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL"] {
        assert!(named.contains(name), "{name} not named: {named}");
    }
    assert!(named.contains("--tick-env"), "{named}");
    assert!(
        !named.contains("pinned") && !named.contains("=8"),
        "{named}"
    );
    assert!(!r.stderr.contains("CARGO_BUILD_JOBS"), "{}", r.stderr);
    assert!(env.of_type("wf", "command_env_override").is_empty());
}

/// The notice is the response's one added field: a tick whose caller has a
/// differing `PATH` and build settings prints the same response plus
/// `command_env_notice`, and exits the same, as the same tick from a caller
/// without them, whose response has no such field.
#[test]
fn the_notice_adds_one_field_and_leaves_the_exit_code_unchanged() {
    let env = Env::new();
    let toolchain = env.toolchain();
    let tpl = env.template("observe.md", &observe_template());
    env.init("plain", &tpl);
    env.init("noisy", &tpl);

    // Two sessions at the same point; their names are the only difference
    // in what a tick prints.
    let plain = env.next(&[], "plain", &["--full"]);
    let prefixed = format!("{}:{}", toolchain.display(), env.recorded_path());
    let noisy = env.next(
        &[("PATH", prefixed.as_str()), ("CARGO_BUILD_JOBS", "8")],
        "noisy",
        &["--full"],
    );
    assert_eq!(plain.code, noisy.code);
    assert_eq!(notice(&plain.stdout), None);
    assert!(notice(&noisy.stdout).is_some_and(|n| n.contains("CARGO_BUILD_JOBS")));
    let mut without: serde_json::Value = serde_json::from_str(noisy.stdout.trim()).unwrap();
    without
        .as_object_mut()
        .unwrap()
        .remove("command_env_notice");
    let plain_value: serde_json::Value =
        serde_json::from_str(&plain.stdout.replace("plain", "noisy")).unwrap();
    assert_eq!(plain_value, without);
    assert!(
        !noisy.stderr.contains("CARGO_BUILD_JOBS"),
        "{}",
        noisy.stderr
    );
}

// ---------------------------------------------------------------------------
// an override is the tick's own
// ---------------------------------------------------------------------------

/// A background run started by a flagged tick gets the override; the run a
/// later, unflagged tick starts in its place gets the recorded environment.
/// Each `background_started` event says which.
#[test]
fn a_relaunch_on_an_unflagged_tick_gets_the_recorded_environment() {
    let env = Env::new();
    let toolchain = env.toolchain();
    env.host_config(&roots_config(&env.toolchains_root()));
    env.init("wf", &env.template("suite.md", &background_template()));

    let first = env.next(
        &[],
        "wf",
        &[
            "--tick-path",
            toolchain.to_str().unwrap(),
            "--tick-env",
            "CARGO_BUILD_JOBS=8",
        ],
    );
    assert!(first.success, "{}", first.stderr);
    let run_dir = env.runs("wf")[0].clone();
    wait_for(&run_dir.join("result.json"), Duration::from_secs(20));
    run_locks::wait_for_runner_exit(&run_dir);

    // The failure is read, then the next tick starts a new run.
    let failed = env.next(&[], "wf", &[]);
    assert!(failed.success, "{}", failed.stderr);
    let again = env.next(&[], "wf", &[]);
    assert!(again.success, "{}", again.stderr);
    let runs = env.runs("wf");
    assert_eq!(runs.len(), 2, "{runs:?}");
    // Run directories are named by random id, so the sorted list doesn't
    // say which run is the new one: wait for both.
    for run in &runs {
        wait_for(&run.join("result.json"), Duration::from_secs(20));
    }

    assert_eq!(
        env.read_out("suite.txt"),
        "8 unset pinned\nunset unset other\n"
    );
    let started = env.of_type("wf", "background_started");
    assert_eq!(started.len(), 2, "{started:?}");
    assert_eq!(started[0]["payload"]["tick_override"], true);
    assert!(
        started[1]["payload"].get("tick_override").is_none(),
        "{}",
        started[1]
    );
    assert_eq!(env.of_type("wf", "command_env_override").len(), 1);
}

/// A Go suite's job limit and toolchain reach the action and the gate of the
/// tick that carries them, and a later tick without the flags gets neither.
#[test]
fn a_flagged_tick_gives_its_commands_the_go_settings_and_the_next_does_not() {
    let env = Env::new();
    env.init(
        "wf",
        &env.template("observe.md", &holding_template(OBSERVE_GO)),
    );

    let flagged = env.next(
        &[],
        "wf",
        &[
            "--tick-env",
            "GOMAXPROCS=8",
            "--tick-env",
            "GOTOOLCHAIN=go1.24.1+auto",
        ],
    );
    assert!(flagged.success, "{} {}", flagged.stdout, flagged.stderr);
    assert_eq!(env.read_out("action.txt"), "8 go1.24.1+auto\n");
    assert_eq!(env.read_out("gate.txt"), "8 go1.24.1+auto\n");
    let overrides = env.of_type("wf", "command_env_override");
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    let vars = &overrides[0]["payload"]["vars"];
    assert_eq!(vars["GOMAXPROCS"], "8");
    assert_eq!(vars["GOTOOLCHAIN"], "go1.24.1+auto");

    // The caller sets both, so only the missing flags keep them out.
    let caller = [("GOMAXPROCS", "3"), ("GOTOOLCHAIN", "local")];
    let later = env.next(&caller, "wf", &[]);
    assert!(later.success, "{} {}", later.stdout, later.stderr);
    for file in ["action.txt", "gate.txt"] {
        let seen = env.read_out(file);
        assert_eq!(seen.lines().last(), Some("unset unset"), "{file}: {seen}");
    }
    let named = notice(&later.stdout).expect("a notice");
    assert!(
        named.contains("caller's GOMAXPROCS, GOTOOLCHAIN does not"),
        "{named}"
    );
    assert_eq!(env.of_type("wf", "command_env_override").len(), 1);
}

/// What a command saw of the two build directories.
const OBSERVE_DIRS: &str = r#"printf "%s %s\n" "${CARGO_TARGET_DIR-unset}" "${GOTMPDIR-unset}""#;

/// The build directories a flagged tick names reach its action and its gate,
/// and a later tick without the flags gets neither.
#[test]
fn a_flagged_tick_gives_its_commands_the_build_directories_and_the_next_does_not() {
    let env = Env::new();
    env.init(
        "wf",
        &env.template("observe.md", &holding_template(OBSERVE_DIRS)),
    );
    let target = env.home().join("cargo-target");
    let gotmp = env.home().join("go-tmp");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(&gotmp).unwrap();

    let flagged = env.next(
        &[],
        "wf",
        &[
            "--tick-env",
            &format!("CARGO_TARGET_DIR={}", target.display()),
            "--tick-env",
            &format!("GOTMPDIR={}", gotmp.display()),
        ],
    );
    assert!(flagged.success, "{} {}", flagged.stdout, flagged.stderr);
    let both = format!("{} {}\n", target.display(), gotmp.display());
    assert_eq!(env.read_out("action.txt"), both);
    assert_eq!(env.read_out("gate.txt"), both);
    let overrides = env.of_type("wf", "command_env_override");
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    let vars = &overrides[0]["payload"]["vars"];
    assert_eq!(vars["CARGO_TARGET_DIR"], target.to_str().unwrap());
    assert_eq!(vars["GOTMPDIR"], gotmp.to_str().unwrap());

    // The caller sets both, so only the missing flags keep them out.
    let caller = [
        ("CARGO_TARGET_DIR", target.to_str().unwrap()),
        ("GOTMPDIR", gotmp.to_str().unwrap()),
    ];
    let later = env.next(&caller, "wf", &[]);
    assert!(later.success, "{} {}", later.stdout, later.stderr);
    for file in ["action.txt", "gate.txt"] {
        let seen = env.read_out(file);
        assert_eq!(seen.lines().last(), Some("unset unset"), "{file}: {seen}");
    }
    let named = notice(&later.stdout).expect("a notice");
    assert!(
        named.contains("caller's CARGO_TARGET_DIR, GOTMPDIR does not"),
        "{named}"
    );
    assert_eq!(env.of_type("wf", "command_env_override").len(), 1);
}

// ---------------------------------------------------------------------------
// what the flags refuse
// ---------------------------------------------------------------------------

/// A name outside the set is an error listing the set, and nothing runs.
#[test]
fn an_unknown_tick_env_name_is_refused_with_the_allowed_set() {
    let env = Env::new();
    env.init("wf", &env.template("observe.md", &observe_template()));

    for arg in [
        "GH_TOKEN=x",
        "RUSTC_WRAPPER=/tmp/w",
        "GOFLAGS=-p=8",
        "CARGO_BUILD_JOBS",
    ] {
        let r = env.next(&[], "wf", &["--tick-env", arg]);
        assert!(!r.success, "{arg} accepted: {}", r.stdout);
        let text = format!("{}{}", r.stdout, r.stderr);
        for allowed in koto_command::TICK_ENV_NAMES {
            assert!(
                text.contains(allowed),
                "{arg}: {allowed} not listed: {text}"
            );
        }
    }
    assert_eq!(env.read_out("action.txt"), "");
    assert!(env.of_type("wf", "command_env_override").is_empty());
}

/// rustup reads a `RUSTUP_TOOLCHAIN` holding `/` as a toolchain directory,
/// which would let a tick pick any `cargo`; only a toolchain name is taken.
#[test]
fn a_toolchain_path_in_rustup_toolchain_is_refused() {
    let env = Env::new();
    env.init("wf", &env.template("observe.md", &observe_template()));

    let r = env.next(&[], "wf", &["--tick-env", "RUSTUP_TOOLCHAIN=/tmp/evil"]);
    assert!(!r.success, "{}", r.stdout);
    assert_eq!(env.read_out("action.txt"), "");

    let r = env.next(&[], "wf", &["--tick-env", "RUSTUP_TOOLCHAIN=1.95.0"]);
    assert!(r.success, "{}", r.stderr);
}

/// A Go setting outside what its name takes is refused before anything runs,
/// and the refusal says what the name takes without echoing the value.
#[test]
fn a_go_setting_outside_what_its_name_takes_is_refused() {
    let env = Env::new();
    env.init(
        "wf",
        &env.template("observe.md", &holding_template(OBSERVE_GO)),
    );

    for (arg, value, takes) in [
        ("GOMAXPROCS=0", None, "positive whole number"),
        ("GOMAXPROCS=-41973", Some("41973"), "positive whole number"),
        ("GOMAXPROCS=", None, "positive whole number"),
        ("GOMAXPROCS=s3cret", Some("s3cret"), "positive whole number"),
        ("GOTOOLCHAIN=/tmp/s3cret", Some("s3cret"), "toolchain name"),
    ] {
        let r = env.next(&[], "wf", &["--tick-env", arg]);
        assert_eq!(r.code, Some(2), "{arg}: {} {}", r.stdout, r.stderr);
        let text = format!("{}{}", r.stdout, r.stderr);
        assert!(text.contains(takes), "{arg}: {text}");
        if let Some(value) = value {
            assert!(!text.contains(value), "{arg}: {text}");
        }
    }
    assert_eq!(env.read_out("action.txt"), "");
    assert_eq!(env.read_out("gate.txt"), "");
    assert!(env.of_type("wf", "command_env_override").is_empty());
}

/// A build directory that is relative, missing or not a directory is refused
/// before anything runs. The refusal says why, without echoing the value.
#[test]
fn a_build_directory_that_is_not_a_usable_directory_is_refused() {
    let env = Env::new();
    env.init(
        "wf",
        &env.template("observe.md", &holding_template(OBSERVE_DIRS)),
    );
    // The relative path names a directory that exists where koto runs, so
    // only its being relative refuses it.
    std::fs::create_dir(env.cwd.join("s3cret-relative")).unwrap();
    let missing = env.home().join("s3cret-missing");
    let file = env.home().join("s3cret-file");
    std::fs::write(&file, "").unwrap();

    for name in ["CARGO_TARGET_DIR", "GOTMPDIR"] {
        for (value, why) in [
            ("s3cret-relative", "is not an absolute path"),
            (missing.to_str().unwrap(), "does not exist"),
            (file.to_str().unwrap(), "is not a directory"),
        ] {
            let r = env.next(&[], "wf", &["--tick-env", &format!("{name}={value}")]);
            assert_eq!(r.code, Some(2), "{name}={value}: {} {}", r.stdout, r.stderr);
            let text = format!("{}{}", r.stdout, r.stderr);
            assert!(
                text.contains(name) && text.contains(why),
                "{name}={value}: {text}"
            );
            assert!(!text.contains("s3cret"), "{name}={value}: {text}");
        }
    }
    assert_eq!(env.read_out("action.txt"), "");
    assert_eq!(env.read_out("gate.txt"), "");
    assert!(env.of_type("wf", "command_env_override").is_empty());
}

/// koto refuses, before anything runs, a build directory it recognizes as one
/// of its own folders (the `sessions` folder, a session's folder or its
/// template cache) or as a process path. A directory beside them is taken.
#[test]
fn a_build_directory_koto_keeps_its_own_data_in_is_refused() {
    let env = Env::new();
    env.init(
        "wf",
        &env.template("observe.md", &holding_template(OBSERVE_DIRS)),
    );
    let link = |at: PathBuf, to: &Path| {
        std::os::unix::fs::symlink(to, &at).unwrap();
        at
    };
    let outside = env.home().join("s3cret-outside");
    std::fs::create_dir(&outside).unwrap();
    let session = env.session_dir("wf");
    let in_session = session.join("s3cret-inside");
    std::fs::create_dir(&in_session).unwrap();
    let koto_root = env.home().join("koto-root");
    let sessions = koto_root.join("sessions");
    let in_sessions = sessions.join("s3cret-later");
    let cache = koto_root.join("cache");
    let in_cache = cache.join("s3cret-inside");
    for dir in [&in_sessions, &in_cache] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let kept = "is at or inside a folder koto recognizes as its sessions folder, a session's folder or its template cache";
    let process = "goes through a process path";
    let refused = [
        (link(env.home().join("s3cret-to-session"), &session), kept),
        (link(env.home().join("s3cret-to-inside"), &in_session), kept),
        (link(env.home().join("s3cret-to-cache"), &in_cache), kept),
        // Leads out of the session's folder, but the link itself is in it.
        (link(session.join("s3cret-out"), &outside), kept),
        (session, kept),
        (in_session, kept),
        (sessions, kept),
        (in_sessions, kept),
        (cache, kept),
        (in_cache, kept),
        // On Linux `/dev/fd` is itself a link, into `/proc/self`.
        (PathBuf::from("/dev/fd"), process),
        (
            link(env.home().join("s3cret-to-fd"), Path::new("/dev/fd")),
            process,
        ),
    ];
    for name in ["CARGO_TARGET_DIR", "GOTMPDIR"] {
        for (dir, why) in &refused {
            let value = dir.to_str().unwrap();
            let r = env.next(&[], "wf", &["--tick-env", &format!("{name}={value}")]);
            assert_eq!(r.code, Some(2), "{name}={value}: {} {}", r.stdout, r.stderr);
            let text = format!("{}{}", r.stdout, r.stderr);
            assert!(
                text.contains(name) && text.contains(why),
                "{name}={value}: {text}"
            );
            assert!(!text.contains("s3cret"), "{name}={value}: {text}");
            if *why == kept {
                assert!(!text.contains(value), "{name}={value}: {text}");
            }
        }
    }
    assert_eq!(env.read_out("action.txt"), "");
    assert_eq!(env.read_out("gate.txt"), "");
    assert!(env.of_type("wf", "command_env_override").is_empty());

    let arg = format!("CARGO_TARGET_DIR={}", outside.display());
    let r = env.next(&[], "wf", &["--tick-env", &arg]);
    assert!(r.success, "{}", r.stderr);
    assert!(
        env.read_out("action.txt")
            .contains(outside.to_str().unwrap()),
        "{}",
        env.read_out("action.txt")
    );
}

/// No root is configured by default, so `--tick-path` is refused, naming the
/// config key; a directory outside every configured root is refused too.
#[test]
fn tick_path_needs_a_configured_root() {
    let env = Env::new();
    let toolchain = env.toolchain();
    env.init("wf", &env.template("observe.md", &observe_template()));

    let r = env.next(&[], "wf", &["--tick-path", toolchain.to_str().unwrap()]);
    assert!(!r.success, "{}", r.stdout);
    let text = format!("{}{}", r.stdout, r.stderr);
    assert!(text.contains("command_env.tick_path_roots"), "{text}");
    assert_eq!(env.read_out("action.txt"), "");

    env.host_config(&roots_config(&env.toolchains_root()));
    let elsewhere = env.cargo_dir("elsewhere/bin", "elsewhere");
    let r = env.next(&[], "wf", &["--tick-path", elsewhere.to_str().unwrap()]);
    assert!(!r.success, "{}", r.stdout);
    assert_eq!(env.read_out("action.txt"), "");

    // A path that climbs out of the root after naming it is outside it.
    let climbing = env
        .toolchains_root()
        .join("..")
        .join("..")
        .join("elsewhere")
        .join("bin");
    let r = env.next(&[], "wf", &["--tick-path", climbing.to_str().unwrap()]);
    assert!(!r.success, "{}", r.stdout);
    assert_eq!(env.read_out("action.txt"), "");
}
