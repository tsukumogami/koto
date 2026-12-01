//! `koto init NEW --template T --replaces OLD` on the local backend: a
//! restart that creates NEW and closes OLD, the run it replaces, with a
//! cancel naming NEW and a fence marked `replaced`, in one write to OLD's
//! log.
//!
//! The close waits for a tick of OLD in flight (`--wait`, default 10
//! seconds, `0` refuses at once with `session_busy`, exit 1) unless
//! `--abandon-tick` closes OLD without the lock, and a call from inside
//! OLD's own tick or background action is refused up front
//! (`nested_invocation`). Every refusal before the lock writes nothing, and
//! a replace stopped after any write finishes when run again.
//!
//! `koto session replace OLD --by NEW` makes the same close for a NEW that
//! already exists, writing NEW's `koto/replaces` key when NEW lacks it, and
//! refuses in the nested envelope `koto session rebind` uses.
//!
//! `KOTO_TEST_REPLACE_FAULT` names a debug-build point at which the command
//! stops as a killed process would (exit 86). Its `rebind-check-serialize`
//! point doesn't stop the command: it fails the serialization of OLD's
//! header for the rebind check. `KOTO_TEST_REPLACE_HOLD` names a file the
//! command creates at a debug-build hold point, just before OLD's tick.lock
//! unless `KOTO_TEST_REPLACE_HOLD_AT` names a fault point, and waits on
//! until the file is gone.
//!
//! Every command runs with an environment built from scratch and under a
//! timeout, as tests/rebind_whole_test.rs does, whose helpers these are.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const NAME: &str = "wf";
const NEW: &str = "wf-r2";
const TEMPLATE_FILE: &str = "wf.md";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const GO: &str = r#"{"choice":"go"}"#;
const OK: &str = r#"{"verdict":"ok"}"#;
const FAULT_ENV: &str = "KOTO_TEST_REPLACE_FAULT";
/// The replace's hold seam: it creates this file once every check has
/// passed, just before it asks for OLD's tick.lock, and waits until the
/// file is gone. `HOLD_AT_ENV` moves the wait to a fault point.
const HOLD_ENV: &str = "KOTO_TEST_REPLACE_HOLD";
const HOLD_AT_ENV: &str = "KOTO_TEST_REPLACE_HOLD_AT";
const REBIND_FAULT_ENV: &str = "KOTO_TEST_REBIND_FAULT";
const REBIND_HOLD_ENV: &str = "KOTO_TEST_REBIND_HOLD";
const REBIND_HOLD_AT_ENV: &str = "KOTO_TEST_REBIND_HOLD_AT";
const REPLACES_KEY: &str = "koto/replaces";

/// The points at which `KOTO_TEST_REPLACE_FAULT` stops a replace, in the
/// order the command reaches them.
const FAULT_POINTS: &[&str] = &[
    "after-lock",
    "after-create",
    "after-key",
    "torn-close",
    "after-close",
];

/// Long enough for a loaded host, far short of a hung suite.
const BOUND: Duration = Duration::from_secs(60);

/// How long a tick may take to reach the point a test waits for.
const START_BOUND: Duration = Duration::from_secs(20);

/// Two states that take evidence, so a tick with `GO` advances and stops
/// short of the terminal state.
const TEMPLATE: &str = r#"---
name: plain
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
      - target: more
        when:
          choice: go
  more:
    accepts:
      verdict:
        type: enum
        required: true
        values: [ok]
    transitions:
      - target: done
        when:
          verdict: ok
  done:
    terminal: true
---

## start

Decide.

## more

Decide again.

## done

Done.
"#;

/// A template whose first state's gate notes that it started, in a file of
/// its own under `gate_dir`, then waits for `gate_dir/release`.
/// The wait ends by itself once koto, the shell's parent, is gone, or after
/// about a minute: koto runs the gate in a process group of its own, so a
/// test that dies before it writes the release file would otherwise leave
/// the shell spinning.
fn gated_template(gate_dir: &Path) -> String {
    let dir = gate_dir.display();
    gate_template(&format!(
        "touch {dir}/started.$$; i=0; while [ ! -f {dir}/release ] && kill -0 $PPID 2>/dev/null && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done; [ -f {dir}/release ]"
    ))
}

/// A template whose first state's gate runs `command` (no single quotes)
/// and passes when it exits 0, then waits for `GO`.
fn gate_template(command: &str) -> String {
    format!(
        r#"---
name: gated
version: "1.0"
initial_state: hold
states:
  hold:
    gates:
      run:
        type: command
        command: '{command}'
        timeout: 60
    transitions:
      - target: work
        when:
          gates.run.exit_code: 0
  work:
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

## hold

Run the gate.

## work

Decide.

## done

Done.
"#
    )
}

fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

/// The directory holding the koto binary under test, first on every
/// command's `PATH`, so a gate's `koto` is this build.
fn koto_dir() -> PathBuf {
    koto_command::koto_bin().parent().unwrap().to_path_buf()
}

fn path_env() -> String {
    format!("{}:{}", koto_dir().display(), SYSTEM_PATH)
}

/// One scratch host: a koto home of its own, a `HOME`, and a workspace
/// holding the template. Every path is canonical.
struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
}

impl Host {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = mk(tmp.path().to_path_buf());
        mk(root.join("home"));
        mk(root.join("koto"));
        let ws = mk(root.join("ws"));
        std::fs::write(ws.join(TEMPLATE_FILE), TEMPLATE).unwrap();
        Host {
            _tmp: tmp,
            root,
            ws,
        }
    }

    fn write_template(&self, template: &str) {
        std::fs::write(self.ws.join(TEMPLATE_FILE), template).unwrap();
    }

    fn template(&self) -> String {
        self.ws.join(TEMPLATE_FILE).to_str().unwrap().to_string()
    }

    /// A directory under the host's root, created.
    fn dir(&self, rel: &str) -> PathBuf {
        mk(self.root.join(rel))
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.root.join("koto").join("sessions").join(name)
    }

    fn log(&self, name: &str) -> PathBuf {
        self.session_dir(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    /// koto on the local backend, run in `cwd`, with nothing inherited.
    fn koto_at(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(cwd)
            .env("PATH", path_env())
            .env("HOME", self.root.join("home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("KOTO_HOME", self.root.join("koto"))
            .args(args);
        cmd
    }

    fn koto(&self, args: &[&str]) -> Command {
        self.koto_at(&self.ws, args)
    }

    /// Create session `name` from `cwd`, which becomes its anchor.
    fn init_at(&self, cwd: &Path, name: &str) {
        let template = self.template();
        expect_ok(
            self.koto_at(cwd, &["init", name, "--template", &template]),
            &format!("init {name}"),
        );
    }

    /// `koto init NEW --template T --replaces old`, plus `extra`, from the
    /// workspace.
    fn replace(&self, old: &str, extra: &[&str]) -> Command {
        let template = self.template();
        let mut args = vec!["init", NEW, "--template", &template, "--replaces", old];
        args.extend_from_slice(extra);
        self.koto(&args)
    }

    /// `koto session replace old --by NEW`, plus `extra`, from the
    /// workspace.
    fn session_replace(&self, old: &str, extra: &[&str]) -> Command {
        let mut args = vec!["session", "replace", old, "--by", NEW];
        args.extend_from_slice(extra);
        self.koto(&args)
    }

    /// The sessions directory, every session's files under it.
    fn sessions(&self) -> PathBuf {
        self.root.join("koto").join("sessions")
    }

    /// The value NEW's `koto/replaces` key holds, from its context file.
    fn replaces_key(&self) -> Option<Value> {
        let path = self.session_dir(NEW).join("ctx").join(REPLACES_KEY);
        let bytes = std::fs::read(path).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    /// stdout as JSON: the whole of it, else its last non-empty line.
    fn json(&self) -> Value {
        if let Ok(v) = serde_json::from_str(self.stdout.trim()) {
            return v;
        }
        let line = self
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        serde_json::from_str(line).unwrap_or(Value::Null)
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

/// Run `cmd` to completion, killed after [`BOUND`].
fn run(cmd: Command) -> Out {
    finish(spawn(cmd), Instant::now())
}

/// [`run`], asserting exit 0.
fn expect_ok(cmd: Command, what: &str) -> Out {
    let out = run(cmd);
    assert_eq!(out.code, Some(0), "{what}: {}", out.describe());
    out
}

fn spawn(mut cmd: Command) -> Child {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Wait for `child`, killed once [`BOUND`] has passed since `started`.
fn finish(mut child: Child, started: Instant) -> Out {
    loop {
        if child.try_wait().unwrap().is_some() {
            let o = child.wait_with_output().unwrap();
            return Out {
                code: o.status.code(),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            };
        }
        if started.elapsed() > BOUND {
            let _ = child.kill();
            let _ = child.wait();
            return Out {
                code: None,
                stdout: String::new(),
                stderr: format!("did not finish within {BOUND:?}"),
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Ticks of session [`NAME`] paused in the gate of [`gated_template`].
/// Dropping it releases the gate and kills any tick still running.
struct Paused {
    gate_dir: PathBuf,
    ticks: Vec<(Child, Instant)>,
}

impl Paused {
    /// Start one tick from the workspace and wait until it is inside the
    /// gate.
    fn start(host: &Host, gate_dir: &Path) -> Self {
        let mut paused = Paused {
            gate_dir: gate_dir.to_path_buf(),
            ticks: Vec::new(),
        };
        let child = spawn(host.koto(&["next", NAME]));
        paused.ticks.push((child, Instant::now()));
        let started = Instant::now();
        while paused.started() < 1 {
            if let Some(i) = paused
                .ticks
                .iter_mut()
                .position(|(c, _)| c.try_wait().unwrap().is_some())
            {
                let (child, at) = paused.ticks.remove(i);
                let out = finish(child, at);
                panic!("a tick exited before its gate held it: {}", out.describe());
            }
            assert!(
                started.elapsed() < START_BOUND,
                "the tick didn't reach the gate within {START_BOUND:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        paused
    }

    fn started(&self) -> usize {
        std::fs::read_dir(&self.gate_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("started."))
            .count()
    }

    /// Let the gate pass and wait for every tick.
    fn release(mut self) -> Vec<Out> {
        std::fs::write(self.gate_dir.join("release"), b"").unwrap();
        std::mem::take(&mut self.ticks)
            .into_iter()
            .map(|(child, at)| finish(child, at))
            .collect()
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = std::fs::write(self.gate_dir.join("release"), b"");
        for (child, _) in &mut self.ticks {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Every file under `dir` but its lock files, by relative path.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if !path.to_string_lossy().ends_with(".lock") {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn header(log: &Path) -> Value {
    let text = std::fs::read_to_string(log).unwrap();
    serde_json::from_str(text.lines().next().unwrap()).unwrap()
}

/// The events after the header of the log at `log`, oldest first. Every
/// line must parse.
fn events(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("a state log line isn't JSON"))
        .collect()
}

/// The payloads of the events of type `ty` in the log at `log`.
fn payloads(log: &Path, ty: &str) -> Vec<Value> {
    events(log)
        .into_iter()
        .filter(|e| e["type"] == ty)
        .map(|e| e["payload"].clone())
        .collect()
}

/// The index, among the log's events, of the first event of type `ty`.
fn first_of(log: &Path, ty: &str) -> Option<usize> {
    events(log).iter().position(|e| e["type"] == ty)
}

/// The index, among the log's events, of the last event of type `ty`.
fn last_of(log: &Path, ty: &str) -> Option<usize> {
    events(log).iter().rposition(|e| e["type"] == ty)
}

/// Assert that `out` is an init refusal in the flat envelope, with `code`
/// and exit `exit`.
fn assert_refused(out: &Out, exit: i32, code: &str) {
    assert_eq!(out.code, Some(exit), "{}", out.describe());
    let json = out.json();
    assert_eq!(json["code"], code, "{}", out.describe());
    assert!(
        json["error"].as_str().is_some_and(|m| !m.is_empty()),
        "the refusal has no message: {}",
        out.describe()
    );
    assert_eq!(json["command"], "init", "{}", out.describe());
}

/// Assert that `out` is a `koto session replace` refusal in the nested
/// envelope, `{"error": {"code", "message"}, "command"}`, with `code` and
/// exit `exit`.
fn assert_refused_nested(out: &Out, exit: i32, code: &str) {
    assert_eq!(out.code, Some(exit), "{}", out.describe());
    let json = out.json();
    assert_eq!(json["error"]["code"], code, "{}", out.describe());
    assert!(
        json["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "the refusal has no message: {}",
        out.describe()
    );
    assert_eq!(json["command"], "session replace", "{}", out.describe());
    assert!(
        json.get("code").is_none(),
        "the refusal is in the flat envelope: {}",
        out.describe()
    );
}

/// Assert that `old` is closed for [`NEW`]: its last standing event is a
/// cancel naming NEW (unless `cancelled` is false, for a finished run),
/// its log ends with one fence marked `replaced` naming NEW, and NEW holds
/// `koto/replaces` naming `old`.
fn assert_closed(host: &Host, old: &str, cancelled: bool, what: &str) {
    let log = host.log(old);
    let new_id = header(&host.log(NEW))["session_id"].clone();
    let fences = payloads(&log, "session_superseded");
    assert_eq!(fences.len(), 1, "{what}: {fences:?}");
    assert_eq!(fences[0]["by"], NEW, "{what}");
    assert_eq!(fences[0]["by_session_id"], new_id, "{what}");
    assert_eq!(fences[0]["replaced"], true, "{what}");
    let all = events(&log);
    assert_eq!(
        all.last().unwrap()["type"],
        "session_superseded",
        "{what}: the fence isn't the log's last event"
    );
    let replace_cancels: Vec<Value> = payloads(&log, "workflow_cancelled")
        .into_iter()
        .filter(|p| p.get("replaced_by").is_some())
        .collect();
    if cancelled {
        assert_eq!(replace_cancels.len(), 1, "{what}: {replace_cancels:?}");
        let cancel = &replace_cancels[0];
        assert_eq!(cancel["replaced_by"], NEW, "{what}");
        assert_eq!(cancel["replaced_by_session_id"], new_id, "{what}");
        assert_eq!(cancel["reason"], format!("replaced by {NEW}"), "{what}");
        let standing = all
            .iter()
            .rev()
            .find(|e| {
                [
                    "workflow_cancelled",
                    "transitioned",
                    "directed_transition",
                    "rewound",
                ]
                .contains(&e["type"].as_str().unwrap_or(""))
            })
            .unwrap();
        assert_eq!(standing["type"], "workflow_cancelled", "{what}");
        assert!(
            last_of(&log, "workflow_cancelled") < last_of(&log, "session_superseded"),
            "{what}: the fence came before the cancel"
        );
    } else {
        assert!(replace_cancels.is_empty(), "{what}: {replace_cancels:?}");
    }
    assert_eq!(
        host.replaces_key(),
        Some(json!({"v": 1, "session": old, "session_id": header(&log)["session_id"]})),
        "{what}"
    );
}

#[test]
fn init_replaces_creates_the_new_run_and_closes_the_old_one_in_one_write() {
    let host = Host::new();
    let old = host.dir("old");
    host.init_at(&old, NAME);

    let out = expect_ok(host.replace(NAME, &[]), "init --replaces");

    let json = out.json();
    assert_eq!(json["name"], NEW, "{}", out.describe());
    assert_eq!(json["state"], "start", "{}", out.describe());
    assert_eq!(json["replaces"], NAME, "{}", out.describe());
    assert_eq!(json["outcome"], "replaced", "{}", out.describe());
    assert_eq!(json["waited"], false, "{}", out.describe());
    assert_eq!(json["tick_in_flight"], false, "{}", out.describe());
    assert_eq!(json["children"], json!([]), "{}", out.describe());
    assert_eq!(json["deferred_cleanup"], false, "{}", out.describe());

    assert_closed(&host, NAME, true, "init --replaces");
    let log = host.log(NAME);
    let all = events(&log);
    let n = all.len();
    assert_eq!(all[n - 2]["type"], "workflow_cancelled");
    assert_eq!(all[n - 2]["payload"]["state"], "start");
    assert_eq!(
        all[n - 1]["seq"].as_u64().unwrap(),
        all[n - 2]["seq"].as_u64().unwrap() + 1,
        "the cancel and the fence don't have consecutive seqs"
    );

    // NEW records what it replaces, and neither continues OLD nor holds it.
    let added: Vec<Value> = payloads(&host.log(NEW), "context_added")
        .into_iter()
        .filter(|p| p["key"] == REPLACES_KEY)
        .collect();
    assert_eq!(added.len(), 1, "{added:?}");
    let links = host.session_dir(NEW).join("ctx").join("koto").join("links");
    assert!(
        !links.join("continues").exists(),
        "the new run records a continues relation"
    );
    assert_eq!(
        header(&host.log(NEW))["execution_dir"],
        host.ws.to_str().unwrap()
    );
}

#[test]
fn a_replace_run_again_after_it_finished_changes_nothing() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.replace(NAME, &[]), "init --replaces");
    let old_before = files(&host.session_dir(NAME));
    let new_before = files(&host.session_dir(NEW));

    let out = expect_ok(host.replace(NAME, &[]), "init --replaces again");

    assert_eq!(out.json()["outcome"], "unchanged", "{}", out.describe());
    assert_eq!(files(&host.session_dir(NAME)), old_before, "OLD changed");
    assert_eq!(files(&host.session_dir(NEW)), new_before, "NEW changed");
    assert_closed(&host, NAME, true, "after the second run");
}

#[test]
fn replace_refuses_session_busy_while_a_tick_holds_the_old_run_and_writes_nothing() {
    let host = Host::new();
    let gate = host.dir("gate");
    host.write_template(&gated_template(&gate));
    host.init_at(&host.ws, NAME);
    let dir = host.session_dir(NAME);

    let paused = Paused::start(&host, &gate);
    let before = files(&dir);

    let started = Instant::now();
    let out = run(host.replace(NAME, &["--wait", "0"]));
    let took = started.elapsed();
    assert_refused(&out, 1, "session_busy");
    assert!(
        took < Duration::from_secs(5),
        "--wait 0 waited {took:?} before refusing"
    );
    assert!(
        out.json()["details"]["waited_for_ms"].is_u64(),
        "{}",
        out.describe()
    );

    let started = Instant::now();
    let out = run(host.replace(NAME, &["--wait", "1"]));
    assert_refused(&out, 1, "session_busy");
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "--wait 1 refused before a second had passed"
    );

    assert_eq!(files(&dir), before, "the refused replace wrote to OLD");
    assert!(
        !host.session_dir(NEW).exists(),
        "the refused replace created NEW"
    );

    for tick in paused.release() {
        assert_eq!(tick.code, Some(0), "the tick: {}", tick.describe());
        assert_eq!(tick.json()["state"], "work", "{}", tick.describe());
    }
}

#[test]
fn abandon_tick_closes_without_the_lock_and_reports_tick_in_flight() {
    let host = Host::new();
    let gate = host.dir("gate");
    host.write_template(&gated_template(&gate));
    host.init_at(&host.ws, NAME);
    let log = host.log(NAME);

    let paused = Paused::start(&host, &gate);
    let out = expect_ok(
        host.replace(NAME, &["--abandon-tick"]),
        "init --replaces --abandon-tick",
    );
    let json = out.json();
    assert_eq!(json["tick_in_flight"], true, "{}", out.describe());
    assert_eq!(json["waited"], false, "{}", out.describe());
    assert_eq!(json["outcome"], "replaced", "{}", out.describe());
    assert_closed(&host, NAME, true, "--abandon-tick");

    // The tick in flight meets the fence: it records no transition.
    let ticks = paused.release();
    assert!(ticks.iter().all(|t| t.code.is_some()), "a tick hung");
    assert!(
        last_of(&log, "transitioned") < first_of(&log, "session_superseded"),
        "the abandoned tick transitioned past the fence"
    );
    assert_closed(&host, NAME, true, "after the tick returned");
}

#[test]
fn abandon_tick_with_a_free_lock_takes_it_and_reports_no_tick_in_flight() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);

    let out = run(host.replace(NAME, &["--abandon-tick", "--wait", "1"]));
    assert_eq!(out.code, Some(2), "{}", out.describe());
    assert!(!host.session_dir(NEW).exists(), "{}", out.describe());

    let out = expect_ok(
        host.replace(NAME, &["--abandon-tick"]),
        "init --replaces --abandon-tick",
    );
    let json = out.json();
    assert_eq!(json["tick_in_flight"], false, "{}", out.describe());
    assert_eq!(json["waited"], false, "{}", out.describe());
    assert_closed(&host, NAME, true, "--abandon-tick on a free lock");
}

#[test]
fn a_replace_with_a_template_that_wont_compile_touches_neither_run() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    let dir = host.session_dir(NAME);
    let before = files(&dir);
    let bad = host.ws.join("bad.md");
    std::fs::write(&bad, "---\nname: [unclosed\n---\n").unwrap();

    let out = run(host.koto(&[
        "init",
        NEW,
        "--template",
        bad.to_str().unwrap(),
        "--replaces",
        NAME,
    ]));
    assert_eq!(out.code, Some(1), "{}", out.describe());
    assert_eq!(out.json()["command"], "init", "{}", out.describe());
    assert!(out.json()["code"].is_string(), "{}", out.describe());

    // A variable the template doesn't declare is refused the same way.
    let out = run(host.replace(NAME, &["--var", "NOPE=x"]));
    assert_eq!(out.code, Some(2), "{}", out.describe());
    assert_eq!(out.json()["command"], "init", "{}", out.describe());

    assert_eq!(files(&dir), before, "the refused replace wrote to OLD");
    assert!(
        !host.session_dir(NEW).exists(),
        "the refused replace created NEW"
    );
}

#[test]
fn a_replace_from_inside_the_old_runs_tick_is_refused_up_front() {
    let host = Host::new();
    let gate = host.dir("gate");
    let g = gate.display();
    let template = host.template();
    host.write_template(&gate_template(&format!(
        "koto init {NEW} --template {template} --replaces {NAME} --wait 0 \
         > {g}/out 2> {g}/err; echo $? > {g}/code"
    )));
    host.init_at(&host.ws, NAME);
    let log = host.log(NAME);

    let out = expect_ok(host.koto(&["next", NAME]), "the tick");
    assert_eq!(out.json()["state"], "work", "{}", out.describe());
    let code = std::fs::read_to_string(gate.join("code")).unwrap();
    let inner = Out {
        code: code.trim().parse().ok(),
        stdout: std::fs::read_to_string(gate.join("out")).unwrap_or_default(),
        stderr: std::fs::read_to_string(gate.join("err")).unwrap_or_default(),
    };
    assert_refused(&inner, 2, "nested_invocation");
    assert!(inner.json()["error"]
        .as_str()
        .unwrap()
        .contains("KOTO_TICK_SESSION"));
    assert!(payloads(&log, "session_superseded").is_empty());
    assert!(!host.session_dir(NEW).exists());

    // From inside one of OLD's background actions.
    let before = files(&host.session_dir(NAME));
    let mut cmd = host.replace(NAME, &[]);
    cmd.env("KOTO_BACKGROUND_OF", NAME);
    let out = run(cmd);
    assert_refused(&out, 2, "nested_invocation");
    assert!(out.json()["error"]
        .as_str()
        .unwrap()
        .contains("KOTO_BACKGROUND_OF"));
    assert_eq!(files(&host.session_dir(NAME)), before);
    assert!(!host.session_dir(NEW).exists());
}

#[test]
fn replace_refusals_before_the_lock_write_nothing() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, "other");
    let template = host.template();
    let snapshot = || files(&host.root.join("koto").join("sessions"));
    let before = snapshot();

    let out = run(host.koto(&["init", NAME, "--template", &template, "--replaces", NAME]));
    assert_refused(&out, 2, "self");
    let out = run(host.replace("missing", &[]));
    assert_refused(&out, 2, "session_not_found");
    let out = run(host.koto(&["init", "other", "--template", &template, "--replaces", NAME]));
    assert_refused(&out, 2, "session_exists");
    let out = run(host.replace(NAME, &["--continues", "other"]));
    assert_refused(&out, 2, "invalid_usage");
    assert_eq!(snapshot(), before, "a refused replace wrote something");

    // OLD superseded by another session.
    expect_ok(
        host.koto(&[
            "init",
            "succ",
            "--template",
            &template,
            "--continues",
            NAME,
            "--supersede",
        ]),
        "setup: supersede",
    );
    let before = snapshot();
    let out = run(host.replace(NAME, &[]));
    assert_refused(&out, 2, "superseded_by");
    assert_eq!(out.json()["superseded_by"], "succ", "{}", out.describe());
    assert_eq!(snapshot(), before, "a refused replace wrote something");
}

#[test]
fn a_replace_stopped_after_any_write_finishes_when_run_again() {
    for point in FAULT_POINTS {
        let host = Host::new();
        let old = host.dir("old");
        host.init_at(&old, NAME);
        let mut cmd = host.replace(NAME, &[]);
        cmd.env(FAULT_ENV, point);
        let out = run(cmd);
        assert_eq!(out.code, Some(86), "{point}: {}", out.describe());

        if *point == "after-create" {
            // NEW exists without its key, which no re-run takes for its
            // own: OLD stays open until NEW is removed.
            let out = run(host.replace(NAME, &[]));
            assert_refused(&out, 2, "session_exists");
            assert!(
                payloads(&host.log(NAME), "session_superseded").is_empty(),
                "{point}"
            );
            assert!(
                payloads(&host.log(NAME), "workflow_cancelled").is_empty(),
                "{point}"
            );
            expect_ok(
                host.koto(&["cancel", NEW, "--cleanup"]),
                "cancel the new run",
            );
        }

        let out = run(host.replace(NAME, &[]));
        assert_eq!(out.code, Some(0), "{point}: run again: {}", out.describe());
        let expected = if *point == "after-close" {
            "unchanged"
        } else {
            "replaced"
        };
        assert_eq!(
            out.json()["outcome"],
            expected,
            "{point}: {}",
            out.describe()
        );
        assert_closed(&host, NAME, true, point);
    }
}

#[test]
fn a_torn_close_is_trimmed_with_a_backup_and_finished() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    let log = host.log(NAME);
    let mut cmd = host.replace(NAME, &[]);
    cmd.env(FAULT_ENV, "torn-close");
    let out = run(cmd);
    assert_eq!(out.code, Some(86), "{}", out.describe());
    let torn = std::fs::read(&log).unwrap();
    assert_ne!(
        torn.last(),
        Some(&b'\n'),
        "the stopped close left no torn line"
    );

    let out = expect_ok(host.replace(NAME, &[]), "run again");
    assert_eq!(out.json()["outcome"], "replaced", "{}", out.describe());

    let backups: Vec<String> = std::fs::read_dir(host.session_dir(NAME))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".bak"))
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let prefix = format!("koto-{NAME}.state.jsonl.seq");
    assert!(
        backups[0].starts_with(&prefix) && backups[0].ends_with("-torn.bak"),
        "{backups:?}"
    );
    assert_eq!(
        std::fs::read(host.session_dir(NAME).join(&backups[0])).unwrap(),
        torn,
        "the backup isn't the log as the stopped close left it"
    );
    assert_eq!(std::fs::read(&log).unwrap().last(), Some(&b'\n'));
    assert_closed(&host, NAME, true, "after the trim");
}

#[test]
fn a_terminal_old_run_gets_the_fence_only() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.koto(&["next", NAME, "--with-data", GO]), "next go");
    let out = expect_ok(
        host.koto(&["next", NAME, "--with-data", OK, "--no-cleanup"]),
        "next ok",
    );
    assert_eq!(out.json()["state"], "done", "{}", out.describe());

    expect_ok(host.replace(NAME, &[]), "init --replaces");

    assert!(payloads(&host.log(NAME), "workflow_cancelled").is_empty());
    assert_closed(&host, NAME, false, "a finished run");
}

#[test]
fn a_cancelled_then_rewound_old_run_gets_a_fresh_cancel_and_the_fence() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.koto(&["next", NAME, "--with-data", GO]), "next go");
    expect_ok(host.koto(&["cancel", NAME]), "cancel");
    expect_ok(host.koto(&["rewind", NAME]), "rewind");
    let log = host.log(NAME);
    assert_eq!(payloads(&log, "workflow_cancelled").len(), 1);

    expect_ok(host.replace(NAME, &[]), "init --replaces");

    let cancels = payloads(&log, "workflow_cancelled");
    assert_eq!(cancels.len(), 2, "{cancels:?}");
    assert!(cancels[0].get("replaced_by").is_none(), "{cancels:?}");
    assert!(
        last_of(&log, "rewound") < last_of(&log, "workflow_cancelled"),
        "the fresh cancel didn't follow the rewind"
    );
    assert_closed(&host, NAME, true, "a cancelled then rewound run");
}

#[test]
fn replace_reports_the_old_runs_children_and_neither_cancels_nor_refuses_them() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    let template = host.template();
    expect_ok(
        host.koto(&["init", "child", "--template", &template, "--parent", NAME]),
        "setup: init child",
    );

    let out = expect_ok(host.replace(NAME, &[]), "init --replaces");
    let json = out.json();
    assert_eq!(
        json["children"],
        json!([{"name": "child", "state": "start"}]),
        "{}",
        out.describe()
    );
    assert_eq!(json["deferred_cleanup"], true, "{}", out.describe());
    assert_closed(&host, NAME, true, "a run with a child");

    let child = host.log("child");
    assert!(payloads(&child, "workflow_cancelled").is_empty());
    assert!(payloads(&child, "session_superseded").is_empty());
    let out = expect_ok(
        host.koto(&["next", "child", "--with-data", GO]),
        "the child's tick",
    );
    assert_eq!(out.json()["state"], "more", "{}", out.describe());
}

#[test]
fn a_plain_supersede_fence_naming_new_is_refused_not_reported_unchanged() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    let template = host.template();
    expect_ok(
        host.koto(&[
            "init",
            NEW,
            "--template",
            &template,
            "--continues",
            NAME,
            "--supersede",
        ]),
        "setup: supersede",
    );
    let old_before = files(&host.session_dir(NAME));
    let new_before = files(&host.session_dir(NEW));

    let out = run(host.replace(NAME, &[]));

    assert_refused(&out, 2, "session_replaced");
    assert_ne!(out.json()["outcome"], "unchanged", "{}", out.describe());
    assert_eq!(files(&host.session_dir(NAME)), old_before);
    assert_eq!(files(&host.session_dir(NEW)), new_before);
    assert!(host.replaces_key().is_none());
}

#[test]
fn a_replace_works_on_a_child_old_run_and_when_its_directories_are_gone() {
    let host = Host::new();
    let anchor = host.dir("parent-dir");
    host.init_at(&anchor, "parent");
    let template = host.template();
    expect_ok(
        host.koto_at(
            &anchor,
            &["init", NAME, "--template", &template, "--parent", "parent"],
        ),
        "setup: init child",
    );
    std::fs::remove_dir_all(&anchor).unwrap();

    let out = expect_ok(host.replace(NAME, &[]), "init --replaces");

    assert_eq!(out.json()["outcome"], "replaced", "{}", out.describe());
    assert_closed(&host, NAME, true, "a child whose anchor is gone");
    assert!(payloads(&host.log("parent"), "workflow_cancelled").is_empty());
}

#[test]
fn needed_on_the_old_directory_stops_holding_it_after_a_replace() {
    let host = Host::new();
    let old = host.dir("old");
    host.init_at(&old, NAME);
    let needed = || run(host.koto(&["session", "needed", old.to_str().unwrap()]));
    let out = needed();
    assert_eq!(out.code, Some(1), "{}", out.describe());

    expect_ok(host.replace(NAME, &[]), "init --replaces");

    let out = needed();
    assert_eq!(out.code, Some(0), "{}", out.describe());
}

#[test]
fn session_replace_closes_the_old_run_for_an_existing_new_run() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, NEW);
    let new_id = header(&host.log(NEW))["session_id"].clone();

    let out = expect_ok(host.session_replace(NAME, &[]), "session replace");

    let json = out.json();
    assert_eq!(json["name"], NEW, "{}", out.describe());
    assert_eq!(json["state"], "start", "{}", out.describe());
    assert_eq!(json["replaces"], NAME, "{}", out.describe());
    assert_eq!(json["outcome"], "replaced", "{}", out.describe());
    assert_eq!(json["waited"], false, "{}", out.describe());
    assert_eq!(json["tick_in_flight"], false, "{}", out.describe());
    assert_eq!(json["children"], json!([]), "{}", out.describe());
    assert_eq!(json["deferred_cleanup"], false, "{}", out.describe());

    // The fence and the cancel name NEW by its own session id, and NEW
    // holds `koto/replaces` naming OLD.
    assert_closed(&host, NAME, true, "session replace");
    let log = host.log(NAME);
    assert_eq!(
        payloads(&log, "session_superseded")[0]["by_session_id"],
        new_id
    );
    let cancels = payloads(&log, "workflow_cancelled");
    assert_eq!(cancels.len(), 1, "{cancels:?}");
    assert_eq!(cancels[0]["replaced_by"], NEW, "{cancels:?}");
    assert_eq!(cancels[0]["replaced_by_session_id"], new_id, "{cancels:?}");

    // NEW is the session that existed, not a new one.
    assert_eq!(header(&host.log(NEW))["session_id"], new_id);
    let added: Vec<Value> = payloads(&host.log(NEW), "context_added")
        .into_iter()
        .filter(|p| p["key"] == REPLACES_KEY)
        .collect();
    assert_eq!(added.len(), 1, "{added:?}");
}

#[test]
fn session_replace_repairs_a_new_run_left_without_its_replaces_key() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    let mut cmd = host.replace(NAME, &[]);
    cmd.env(FAULT_ENV, "after-create");
    let out = run(cmd);
    assert_eq!(out.code, Some(86), "{}", out.describe());
    assert!(
        host.session_dir(NEW).exists(),
        "the stopped replace left no NEW"
    );
    assert!(
        host.replaces_key().is_none(),
        "the stopped replace wrote NEW's key"
    );
    assert!(payloads(&host.log(NAME), "session_superseded").is_empty());
    assert!(payloads(&host.log(NAME), "workflow_cancelled").is_empty());

    let out = expect_ok(host.session_replace(NAME, &[]), "session replace");
    let json = out.json();
    assert_eq!(json["name"], NEW, "{}", out.describe());
    assert_eq!(json["outcome"], "replaced", "{}", out.describe());
    assert_closed(&host, NAME, true, "after the repair");

    // Run again, it reports the close done and appends nothing.
    let old_before = files(&host.session_dir(NAME));
    let new_before = files(&host.session_dir(NEW));
    let out = expect_ok(host.session_replace(NAME, &[]), "session replace again");
    assert_eq!(out.json()["outcome"], "unchanged", "{}", out.describe());
    assert_eq!(files(&host.session_dir(NAME)), old_before, "OLD changed");
    assert_eq!(files(&host.session_dir(NEW)), new_before, "NEW changed");
    assert_closed(&host, NAME, true, "after the second run");
}

#[test]
fn session_replace_refuses_session_busy_with_the_nested_envelope() {
    let host = Host::new();
    let gate = host.dir("gate");
    host.write_template(&gated_template(&gate));
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, NEW);

    let paused = Paused::start(&host, &gate);
    let before = files(&host.sessions());

    let started = Instant::now();
    let out = run(host.session_replace(NAME, &["--wait", "0"]));
    let took = started.elapsed();
    assert_refused_nested(&out, 1, "session_busy");
    assert!(
        took < Duration::from_secs(5),
        "--wait 0 waited {took:?} before refusing"
    );

    assert_eq!(
        files(&host.sessions()),
        before,
        "the refused replace wrote something"
    );
    assert!(host.replaces_key().is_none());

    for tick in paused.release() {
        assert_eq!(tick.code, Some(0), "the tick: {}", tick.describe());
        assert_eq!(tick.json()["state"], "work", "{}", tick.describe());
    }
}

#[test]
fn session_replace_refuses_a_new_run_whose_key_names_another_run() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, "other");
    expect_ok(host.replace("other", &[]), "setup: init --replaces other");
    assert_eq!(
        host.replaces_key().unwrap()["session"],
        "other",
        "setup: NEW's key doesn't name the other run"
    );
    let before = files(&host.sessions());

    let out = run(host.session_replace(NAME, &[]));

    assert_refused_nested(&out, 2, "session_exists");
    assert_eq!(
        files(&host.sessions()),
        before,
        "the refused replace wrote something"
    );
    assert!(payloads(&host.log(NAME), "session_superseded").is_empty());
    assert!(payloads(&host.log(NAME), "workflow_cancelled").is_empty());
}

/// `koto status name`'s JSON, asserting exit 0.
fn status(host: &Host, name: &str) -> Value {
    let out = expect_ok(host.koto(&["status", name]), &format!("status {name}"));
    out.json()
}

/// The member `name` of `of`'s hierarchy, from `koto session hierarchy
/// --json`.
fn hierarchy_member(host: &Host, of: &str, name: &str) -> Value {
    let out = expect_ok(
        host.koto(&["session", "hierarchy", of, "--json"]),
        &format!("session hierarchy {of}"),
    );
    let json = out.json();
    json["members"]
        .as_array()
        .unwrap_or_else(|| panic!("no members: {}", out.describe()))
        .iter()
        .find(|m| m["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} isn't a member: {}", out.describe()))
}

#[test]
fn init_replaces_closes_the_old_run_and_status_and_hierarchy_read_it_cancelled() {
    let host = Host::new();
    let old = host.dir("old");
    host.init_at(&old, NAME);
    let before = status(&host, NAME);
    assert_eq!(before["is_terminal"], false, "{before}");
    assert!(before.get("status").is_none(), "{before}");
    assert!(before.get("replaced_by").is_none(), "{before}");

    expect_ok(host.replace(NAME, &[]), "init --replaces");
    assert_closed(&host, NAME, true, "init --replaces");

    // OLD reads finished and cancelled, and names the run that replaced it.
    let json = status(&host, NAME);
    assert_eq!(json["name"], NAME, "{json}");
    assert_eq!(json["current_state"], "start", "{json}");
    assert_eq!(json["is_terminal"], true, "{json}");
    assert_eq!(json["status"], "cancelled", "{json}");
    assert_eq!(json["replaced_by"], NEW, "{json}");
    let member = hierarchy_member(&host, NAME, NAME);
    assert_eq!(member["alive"], false, "{member}");
    assert_eq!(member["close_kind"], "cancelled", "{member}");

    // NEW is a fresh run that replaced nothing it reads as.
    let json = status(&host, NEW);
    assert_eq!(json["is_terminal"], false, "{json}");
    assert!(json.get("status").is_none(), "{json}");
    assert!(json.get("replaced_by").is_none(), "{json}");
    let member = hierarchy_member(&host, NEW, NEW);
    assert_eq!(member["alive"], true, "{member}");

    // A run cancelled and kept, which nothing replaced, reads as it did.
    host.init_at(&host.ws, "kept");
    expect_ok(host.koto(&["cancel", "kept"]), "cancel kept");
    let json = status(&host, "kept");
    assert_eq!(json["is_terminal"], false, "{json}");
    assert!(json.get("status").is_none(), "{json}");
    assert!(json.get("replaced_by").is_none(), "{json}");

    // A finished run that was replaced keeps its finished shape and names
    // the run that replaced it.
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.koto(&["next", NAME, "--with-data", GO]), "next go");
    expect_ok(
        host.koto(&["next", NAME, "--with-data", OK, "--no-cleanup"]),
        "next ok",
    );
    let finished = status(&host, NAME);
    expect_ok(host.replace(NAME, &[]), "init --replaces a finished run");
    assert_closed(&host, NAME, false, "a finished run");
    let json = status(&host, NAME);
    assert_eq!(json["current_state"], "done", "{json}");
    assert_eq!(json["is_terminal"], true, "{json}");
    assert_eq!(json["result"], finished["result"], "{json}");
    assert!(json.get("status").is_none(), "{json}");
    assert_eq!(json["replaced_by"], NEW, "{json}");
    let member = hierarchy_member(&host, NAME, NAME);
    assert_eq!(member["alive"], false, "{member}");
    assert_eq!(member["close_kind"], "terminal", "{member}");
}

#[test]
fn a_replaced_run_refuses_rewind_cancel_next_and_supersede() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.koto(&["next", NAME, "--with-data", GO]), "next go");
    expect_ok(host.replace(NAME, &[]), "init --replaces");
    let log = host.log(NAME);
    let old_log = std::fs::read(&log).unwrap();
    let new_before = files(&host.session_dir(NEW));
    let template = host.template();
    let unchanged = |what: &str| {
        assert_eq!(
            std::fs::read(&log).unwrap(),
            old_log,
            "{what} wrote to the old run"
        );
        assert_eq!(
            files(&host.session_dir(NEW)),
            new_before,
            "{what} changed NEW"
        );
    };
    // The refusal says the run was replaced, not superseded, and where to
    // go on.
    let says_replaced = |message: &str, what: &str| {
        assert!(
            message.contains(&format!("session '{NAME}' was replaced by '{NEW}'")),
            "{what}: {message}"
        );
        assert!(
            message.contains(&format!("continue in '{NEW}'")),
            "{what}: {message}"
        );
    };

    for verb in ["rewind", "cancel"] {
        let out = run(host.koto(&[verb, NAME]));
        assert_eq!(out.code, Some(2), "{verb}: {}", out.describe());
        let json = out.json();
        assert_eq!(json["code"], "session_superseded", "{verb}: {json}");
        assert_eq!(json["command"], verb, "{verb}: {json}");
        assert_eq!(json["superseded_by"], NEW, "{verb}: {json}");
        assert_eq!(json["newest"], NEW, "{verb}: {json}");
        says_replaced(json["error"].as_str().unwrap_or_default(), verb);
        unchanged(verb);
    }

    let out = run(host.koto(&["next", NAME, "--with-data", OK]));
    assert_eq!(out.code, Some(2), "next: {}", out.describe());
    let json = out.json();
    assert_eq!(json["error"]["code"], "session_superseded", "next: {json}");
    assert_eq!(json["newest"], NEW, "next: {json}");
    let message = json["error"]["message"].as_str().unwrap_or_default();
    says_replaced(message, "next");
    unchanged("next");

    // A supersede of OLD by another session is refused as replaced.
    let out = run(host.koto(&[
        "init",
        "succ",
        "--template",
        &template,
        "--continues",
        NAME,
        "--supersede",
    ]));
    assert_refused(&out, 2, "session_replaced");
    assert_eq!(out.json()["replaced_by"], NEW, "{}", out.describe());
    assert_eq!(out.json()["newest"], NEW, "{}", out.describe());
    assert!(
        !host.session_dir("succ").exists(),
        "the refused supersede created its successor"
    );
    unchanged("a supersede by another session");

    // So is a stale supersede naming NEW: the replace's fence is no earlier
    // run of it, so it can't be finished into a confirmed supersede.
    let out = run(host.koto(&[
        "init",
        NEW,
        "--template",
        &template,
        "--continues",
        NAME,
        "--supersede",
    ]));
    assert_refused(&out, 2, "session_replaced");
    assert_eq!(out.json()["replaced_by"], NEW, "{}", out.describe());
    unchanged("a supersede naming NEW");
    let marker = host.session_dir(NAME).join("ctx/koto/superseded-by");
    assert!(
        !marker.exists(),
        "the refused supersede wrote OLD's supersede marker"
    );
    assert_closed(&host, NAME, true, "after the refusals");
}

/// `koto init NAME --template T --replace-terminal`, from the workspace.
fn replace_terminal(host: &Host) -> Command {
    let t = host.template();
    host.koto(&["init", NAME, "--template", &t, "--replace-terminal"])
}

#[test]
fn replace_terminal_refuses_a_name_whose_log_holds_a_replaced_fence() {
    // A run the replace cancelled.
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.replace(NAME, &[]), "init --replaces");
    let before = files(&host.sessions());

    let out = run(replace_terminal(&host));

    assert_refused(&out, 2, "session_replaced");
    assert_eq!(out.json()["replaced_by"], NEW, "{}", out.describe());
    assert_eq!(out.json()["newest"], NEW, "{}", out.describe());
    assert_eq!(
        files(&host.sessions()),
        before,
        "the refused --replace-terminal wrote something"
    );
    assert_closed(&host, NAME, true, "after the refusal");

    // A run that had finished before the replace.
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    expect_ok(host.koto(&["next", NAME, "--with-data", GO]), "next go");
    expect_ok(
        host.koto(&["next", NAME, "--with-data", OK, "--no-cleanup"]),
        "next ok",
    );
    expect_ok(host.replace(NAME, &[]), "init --replaces a finished run");
    let before = files(&host.sessions());

    let out = run(replace_terminal(&host));

    assert_refused(&out, 2, "session_replaced");
    assert_eq!(out.json()["replaced_by"], NEW, "{}", out.describe());
    assert_eq!(
        files(&host.sessions()),
        before,
        "the refused --replace-terminal wrote something"
    );
    assert_closed(&host, NAME, false, "a finished run, after the refusal");
}

#[test]
fn a_replaced_child_its_parent_removed_still_reads_replaced_by_from_its_record() {
    let host = Host::new();
    host.init_at(&host.ws, "parent");
    let t = host.template();
    expect_ok(
        host.koto(&["init", NAME, "--template", &t, "--parent", "parent"]),
        "setup: init child",
    );
    expect_ok(host.replace(NAME, &[]), "init --replaces the child");
    assert_closed(&host, NAME, true, "a child");

    // The parent finishes and is kept; once the retention passes, a
    // --replace-terminal of it releases the old run and removes its kept
    // children with it, the replaced one among them.
    expect_ok(host.koto(&["next", "parent", "--with-data", GO]), "next go");
    expect_ok(
        host.koto(&["next", "parent", "--with-data", OK, "--no-cleanup"]),
        "next ok",
    );
    std::thread::sleep(Duration::from_millis(1300));
    let mut cmd = host.koto(&["init", "parent", "--template", &t, "--replace-terminal"]);
    cmd.env("KOTO_RETENTION_KEEP", "1s");
    let out = expect_ok(cmd, "init parent --replace-terminal");
    assert!(out.json().get("moved_to").is_none(), "{}", out.describe());
    assert!(
        !host.session_dir(NAME).exists(),
        "the parent's sweep kept the replaced child"
    );
    assert!(host.session_dir(NEW).exists(), "the sweep removed NEW");

    // Its status comes from the record the sweep wrote, and still names
    // the run that replaced it, which is the newest run of the work.
    let json = status(&host, NAME);
    assert_eq!(json["removed"], true, "{json}");
    assert_eq!(json["is_terminal"], true, "{json}");
    assert_eq!(json["status"], "cancelled", "{json}");
    assert_eq!(json["current_state"], "start", "{json}");
    assert_eq!(json["replaced_by"], NEW, "{json}");
    let path = host.sessions().join(format!(".finished/{NAME}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(record["removed_by"], "parent", "{record}");
    assert_eq!(record["replaced_by"], NEW, "{record}");

    let json = status(&host, NEW);
    assert!(json.get("replaced_by").is_none(), "{json}");
}

/// A template whose one state's background action writes its shell's pid
/// to `pid_file` and then sleeps, so the run's runner stays live.
fn background_template(pid_file: &Path) -> String {
    format!(
        r#"---
name: background
version: "1.0"
initial_state: run
states:
  run:
    default_action:
      command: 'echo $$ > {pid}; exec sleep 120'
      background: true
      timeout_secs: 300
    transitions:
      - target: done
  done:
    terminal: true
---

## run

Run it.

## done

Done.
"#,
        pid = pid_file.display()
    )
}

impl Host {
    /// Open the anchor for harness session `harness` and return its name.
    fn open_anchor(&self, harness: &str) -> String {
        let out = expect_ok(
            self.koto(&[
                "session",
                "anchor",
                "open",
                "--harness-session",
                harness,
                "--source",
                "startup",
            ]),
            "anchor open",
        );
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .expect("anchor open printed no anchor line")
            .to_string()
    }

    /// `koto session rebind <name> --whole` from `cwd`, as the holder of
    /// `anchor`.
    fn whole_at(&self, cwd: &Path, name: &str, anchor: &str) -> Command {
        let mut cmd = self.koto_at(cwd, &["session", "rebind", name, "--whole"]);
        cmd.env("KOTO_ANCHOR", anchor);
        cmd
    }
}

/// Whether `pid` is a live process (not a zombie).
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    let exists = unsafe { libc::kill(pid, 0) } == 0;
    // On Linux a zombie still answers signal 0, so read its state too.
    #[cfg(target_os = "linux")]
    if exists {
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) {
                return rest.split_whitespace().next() != Some("Z");
            }
        }
    }
    exists
}

/// Session [`NAME`], created in `old` and moved whole into `a`, so `old` is
/// a retired anchor outside the current one, with a background runner of
/// it live, started by a tick from `a` after the move. Dropping it kills the
/// runner and its command.
struct Retired {
    host: Host,
    old: PathBuf,
    runner: i32,
    group: i32,
}

impl Retired {
    fn start() -> Self {
        let host = Host::new();
        let old = host.dir("old");
        let a = host.dir("a");
        let pid_file = host.root.join("action.pid");
        host.write_template(&background_template(&pid_file));
        host.init_at(&old, NAME);
        let anchor = host.open_anchor("new");
        expect_ok(host.whole_at(&a, NAME, &anchor), "rebind --whole");
        let h = header(&host.log(NAME));
        assert_eq!(h["origin"]["whole_epoch"], 1, "{h}");
        assert_eq!(h["execution_dir"], a.to_str().unwrap(), "{h}");

        let tick = expect_ok(host.koto_at(&a, &["next", NAME]), "the tick from a");
        let runs = host.session_dir(NAME).join("runs");
        let started = Instant::now();
        let (runner, group) = loop {
            let runner = std::fs::read_dir(&runs).ok().and_then(|dir| {
                dir.flatten().find_map(|run| {
                    let text = std::fs::read_to_string(run.path().join("run.json")).ok()?;
                    let record: Value = serde_json::from_str(&text).ok()?;
                    i32::try_from(record["runner_pid"].as_i64()?).ok()
                })
            });
            let group = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|t| t.trim().parse::<i32>().ok());
            if let (Some(runner), Some(group)) = (runner, group) {
                break (runner, group);
            }
            assert!(
                started.elapsed() < START_BOUND,
                "the runner didn't start within {START_BOUND:?}: {}",
                tick.describe()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(alive(runner), "the runner isn't live: {}", tick.describe());
        Retired {
            host,
            old,
            runner,
            group,
        }
    }
}

impl Drop for Retired {
    fn drop(&mut self) {
        // SAFETY: SIGKILL to the command's group and to its runner, both
        // started by this test through koto, and only while they're live.
        unsafe {
            if alive(self.group) {
                libc::kill(-self.group, libc::SIGKILL);
            }
            if alive(self.runner) {
                libc::kill(self.runner, libc::SIGKILL);
            }
        }
    }
}

#[test]
fn session_replace_from_a_retired_anchor_is_refused_before_it_stops_the_runner() {
    let retired = Retired::start();
    let host = &retired.host;
    host.init_at(&host.ws, NEW);
    let old_log = std::fs::read(host.log(NAME)).unwrap();
    let new_files = files(&host.session_dir(NEW));

    let out = run(host.koto_at(&retired.old, &["session", "replace", NAME, "--by", NEW]));

    assert_refused_nested(&out, 2, "session_rebound");
    assert!(
        alive(retired.runner),
        "the refused replace stopped {NAME}'s runner: {}",
        out.describe()
    );
    assert_eq!(
        files(&host.session_dir(NEW)),
        new_files,
        "the refused replace wrote into {NEW}: {}",
        out.describe()
    );
    assert_eq!(
        std::fs::read(host.log(NAME)).unwrap(),
        old_log,
        "the refused replace wrote to {NAME}'s log"
    );
}

#[test]
fn init_replaces_from_a_retired_anchor_is_refused_before_it_creates_the_new_run() {
    let retired = Retired::start();
    let host = &retired.host;
    let old_log = std::fs::read(host.log(NAME)).unwrap();
    let template = host.template();

    let out = run(host.koto_at(
        &retired.old,
        &["init", NEW, "--template", &template, "--replaces", NAME],
    ));

    assert_refused(&out, 2, "session_rebound");
    assert!(
        alive(retired.runner),
        "the refused replace stopped {NAME}'s runner: {}",
        out.describe()
    );
    assert!(
        !host.session_dir(NEW).exists(),
        "the refused replace created {NEW}: {}",
        out.describe()
    );
    assert_eq!(
        std::fs::read(host.log(NAME)).unwrap(),
        old_log,
        "the refused replace wrote to {NAME}'s log"
    );
}

/// Spawn `cmd` with its hold file at `hold` under `env`, and wait until the
/// process has created it.
fn spawn_until_held(mut cmd: Command, env: &str, hold: &Path, what: &str) -> (Child, Instant) {
    cmd.env(env, hold);
    let started = Instant::now();
    let mut child = spawn(cmd);
    while !hold.exists() {
        if child.try_wait().unwrap().is_some() {
            let out = finish(child, started);
            panic!("{what} exited before its hold point: {}", out.describe());
        }
        assert!(
            started.elapsed() < START_BOUND,
            "{what} didn't reach its hold point within {START_BOUND:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (child, started)
}

/// Run [`NAME`] created in `old`, with an anchor open for a move of it
/// into `a`.
fn movable(host: &Host) -> (PathBuf, PathBuf, String) {
    let old = host.dir("old");
    let a = host.dir("a");
    host.init_at(&old, NAME);
    let anchor = host.open_anchor("new");
    (old, a, anchor)
}

#[test]
fn init_replaces_refuses_a_whole_move_made_while_it_waited_for_the_lock() {
    let host = Host::new();
    let (_old, a, anchor) = movable(&host);
    let hold = host.root.join("hold");
    let template = host.template();

    // The replace reads OLD and passes every check, then waits.
    let (replace, started) = spawn_until_held(
        host.koto_at(
            &a,
            &["init", NEW, "--template", &template, "--replaces", NAME],
        ),
        HOLD_ENV,
        &hold,
        "the replace",
    );
    // The move lands between the checks and the lock.
    expect_ok(host.whole_at(&a, NAME, &anchor), "rebind --whole");
    assert_eq!(header(&host.log(NAME))["origin"]["whole_epoch"], 1);
    let old_log = std::fs::read(host.log(NAME)).unwrap();
    std::fs::remove_file(&hold).unwrap();
    let out = finish(replace, started);

    assert_refused(&out, 2, "session_rebound");
    assert!(
        !host.session_dir(NEW).exists(),
        "the replace created {NEW} for a run moved while it waited: {}",
        out.describe()
    );
    assert_eq!(
        std::fs::read(host.log(NAME)).unwrap(),
        old_log,
        "the refused replace wrote to {NAME}'s log"
    );
}

#[test]
fn session_replace_refuses_a_whole_move_made_while_it_waited_for_the_lock() {
    let host = Host::new();
    let (_old, a, anchor) = movable(&host);
    host.init_at(&a, NEW);
    let new_files = files(&host.session_dir(NEW));
    let hold = host.root.join("hold");

    let (replace, started) = spawn_until_held(
        host.koto_at(&a, &["session", "replace", NAME, "--by", NEW]),
        HOLD_ENV,
        &hold,
        "the replace",
    );
    expect_ok(host.whole_at(&a, NAME, &anchor), "rebind --whole");
    let old_log = std::fs::read(host.log(NAME)).unwrap();
    std::fs::remove_file(&hold).unwrap();
    let out = finish(replace, started);

    assert_refused_nested(&out, 2, "session_rebound");
    assert_eq!(host.replaces_key(), None, "{}", out.describe());
    assert_eq!(
        files(&host.session_dir(NEW)),
        new_files,
        "the refused replace wrote into {NEW}: {}",
        out.describe()
    );
    assert_eq!(std::fs::read(host.log(NAME)).unwrap(), old_log);
}

/// A whole-binding move stopped right after its commit leaves tick.lock free
/// and owes its held-by link. Every replace front refuses
/// `rebind_incomplete`, exit 2, before writing anything, with or without
/// `--abandon-tick`. Once the move is run again and finishes, the same
/// replace closes the run.
#[test]
fn a_replace_refuses_rebind_incomplete_after_a_whole_move_stopped_past_its_commit() {
    for (session_front, abandon) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("session_front={session_front} abandon_tick={abandon}");
        let host = Host::new();
        let old = host.dir("old");
        let a = host.dir("a");
        host.init_at(&old, NAME);
        if session_front {
            host.init_at(&host.ws, NEW);
        }
        let anchor = host.open_anchor("new");

        let mut mover = host.whole_at(&a, NAME, &anchor);
        mover.env(REBIND_FAULT_ENV, "after-commit");
        let out = run(mover);
        assert_eq!(out.code, Some(86), "{what}: {}", out.describe());
        let log = host.log(NAME);
        let h = header(&log);
        assert_eq!(
            h["origin"]["whole_epoch"], 1,
            "{what}: the move didn't commit: {h}"
        );
        assert!(
            payloads(&log, "held_by_rebound").is_empty(),
            "{what}: the held-by part ran"
        );

        let old_before = files(&host.session_dir(NAME));
        let new_before = files(&host.session_dir(NEW)); // empty on the init front
        let extra: &[&str] = if abandon { &["--abandon-tick"] } else { &[] };
        let out = if session_front {
            let out = run(host.session_replace(NAME, extra));
            assert_refused_nested(&out, 2, "rebind_incomplete");
            out
        } else {
            let out = run(host.replace(NAME, extra));
            assert_refused(&out, 2, "rebind_incomplete");
            out
        };
        assert!(
            out.stdout.contains("koto session rebind wf --whole"),
            "{what}: {}",
            out.describe()
        );
        assert_eq!(
            files(&host.session_dir(NAME)),
            old_before,
            "{what}: the refusal wrote to OLD"
        );
        assert_eq!(
            files(&host.session_dir(NEW)),
            new_before,
            "{what}: the refusal touched NEW"
        );
        assert!(payloads(&log, "session_superseded").is_empty(), "{what}");

        // Finish the move, then the replace goes through.
        expect_ok(host.whole_at(&a, NAME, &anchor), "the move run again");
        let held = payloads(&log, "held_by_rebound");
        assert_eq!(held.len(), 1, "{what}: {held:?}");
        assert_eq!(held[0]["epoch"], 1, "{what}");
        assert!(
            header(&log)["origin"].get("whole_parts_owed").is_none(),
            "{what}: the mark stayed"
        );
        if session_front {
            expect_ok(
                host.session_replace(NAME, extra),
                "session replace after the move",
            );
        } else {
            expect_ok(host.replace(NAME, extra), "init --replaces after the move");
        }
        assert_closed(&host, NAME, true, &what);
    }
}

/// `--abandon-tick` skips past the lock holder. When the holder is a
/// whole-binding move between its commit and its later parts, the replace
/// refuses `rebind_incomplete` and leaves OLD as it was. The move then
/// finishes, and the replace closes the run.
#[test]
fn abandon_tick_refuses_rebind_incomplete_while_a_whole_move_holds_after_its_commit() {
    for session_front in [false, true] {
        let what = format!("session_front={session_front}");
        let host = Host::new();
        let old = host.dir("old");
        let a = host.dir("a");
        host.init_at(&old, NAME);
        if session_front {
            host.init_at(&host.ws, NEW);
        }
        let anchor = host.open_anchor("new");
        let hold = host.root.join("hold");

        let mut cmd = host.whole_at(&a, NAME, &anchor);
        cmd.env(REBIND_HOLD_AT_ENV, "after-commit");
        let (mover, started) = spawn_until_held(cmd, REBIND_HOLD_ENV, &hold, "the move");
        let log = host.log(NAME);
        assert_eq!(header(&log)["origin"]["whole_epoch"], 1, "{what}");
        let before = files(&host.session_dir(NAME));

        if session_front {
            let out = run(host.session_replace(NAME, &["--abandon-tick"]));
            assert_refused_nested(&out, 2, "rebind_incomplete");
        } else {
            let out = run(host.replace(NAME, &["--abandon-tick"]));
            assert_refused(&out, 2, "rebind_incomplete");
            assert!(!host.session_dir(NEW).exists(), "{what}: NEW was created");
        }
        assert_eq!(
            files(&host.session_dir(NAME)),
            before,
            "{what}: OLD changed"
        );

        std::fs::remove_file(&hold).unwrap();
        let moved = finish(mover, started);
        assert_eq!(
            moved.code,
            Some(0),
            "{what}: the move: {}",
            moved.describe()
        );
        assert_eq!(payloads(&log, "held_by_rebound").len(), 1, "{what}");

        let extra = ["--abandon-tick"];
        if session_front {
            expect_ok(
                host.session_replace(NAME, &extra),
                "session replace after the move",
            );
        } else {
            expect_ok(host.replace(NAME, &extra), "init --replaces after the move");
        }
        assert_closed(&host, NAME, true, &what);
    }
}

#[test]
fn session_replace_refuses_a_new_run_that_is_itself_replaced() {
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, NEW);
    expect_ok(
        host.session_replace(NAME, &[]),
        "setup: session replace wf --by wf-r2",
    );
    assert_closed(&host, NAME, true, "setup");
    let before = files(&host.sessions());

    // Twice: without the refusal the first try leaves a stray key in
    // NAME's context, and the second then closes NEW too, leaving no live
    // run under either name.
    for attempt in ["first", "second"] {
        let out = run(host.koto(&["session", "replace", NEW, "--by", NAME]));
        assert_refused_nested(&out, 2, "session_replaced");
        assert_eq!(
            out.json()["error"]["replaced_by"],
            NEW,
            "{attempt}: {}",
            out.describe()
        );
        assert_eq!(
            out.json()["error"]["newest"],
            NEW,
            "{attempt}: {}",
            out.describe()
        );
        assert_eq!(
            files(&host.sessions()),
            before,
            "{attempt}: the refused replace wrote something"
        );
        assert!(
            payloads(&host.log(NEW), "session_superseded").is_empty(),
            "{attempt}: the run that replaced {NAME} was closed"
        );
    }
}

#[test]
fn a_replace_chain_runs_its_first_step_again_unchanged() {
    const THIRD: &str = "wf-r3";
    let host = Host::new();
    host.init_at(&host.ws, NAME);
    host.init_at(&host.ws, NEW);
    host.init_at(&host.ws, THIRD);
    expect_ok(
        host.session_replace(NAME, &[]),
        "setup: replace wf --by wf-r2",
    );
    expect_ok(
        host.koto(&["session", "replace", NEW, "--by", THIRD]),
        "setup: replace wf-r2 --by wf-r3",
    );
    let before = files(&host.sessions());

    // NEW is replaced now, but NAME's close into it already landed.
    let out = expect_ok(
        host.session_replace(NAME, &[]),
        "replace wf --by wf-r2 again",
    );
    assert_eq!(out.json()["outcome"], "unchanged", "{}", out.describe());
    assert_eq!(
        files(&host.sessions()),
        before,
        "the re-run wrote something"
    );
}

/// Under `--abandon-tick` a whole-binding move held before its commit lets
/// the replace past the lock and every check; the move then commits and
/// finishes before the close, and the close itself refuses it.
#[test]
fn abandon_tick_refuses_at_the_close_a_whole_move_committed_after_the_checks() {
    let host = Host::new();
    let (_old, a, anchor) = movable(&host);
    let template = host.template();
    let move_hold = host.root.join("move-hold");
    let replace_hold = host.root.join("replace-hold");

    // The move takes tick.lock and waits before its commit.
    let (mover, move_started) = spawn_until_held(
        host.whole_at(&a, NAME, &anchor),
        REBIND_HOLD_ENV,
        &move_hold,
        "the move",
    );
    // The replace finds the lock held and goes on without it, passes every
    // check, creates NEW, writes its key and waits before the close.
    let mut cmd = host.koto_at(
        &a,
        &[
            "init",
            NEW,
            "--template",
            &template,
            "--replaces",
            NAME,
            "--abandon-tick",
        ],
    );
    cmd.env(HOLD_AT_ENV, "after-key");
    let (replace, replace_started) = spawn_until_held(cmd, HOLD_ENV, &replace_hold, "the replace");

    std::fs::remove_file(&move_hold).unwrap();
    let moved = finish(mover, move_started);
    assert_eq!(moved.code, Some(0), "the move: {}", moved.describe());
    assert_eq!(header(&host.log(NAME))["origin"]["whole_epoch"], 1);
    let old_log = std::fs::read(host.log(NAME)).unwrap();

    std::fs::remove_file(&replace_hold).unwrap();
    let out = finish(replace, replace_started);

    assert_refused(&out, 2, "session_rebound");
    assert!(
        out.json()["error"]
            .as_str()
            .unwrap()
            .contains(&format!("'{NAME}' wasn't closed, and '{NEW}' exists")),
        "not the close's refusal: {}",
        out.describe()
    );
    assert!(
        payloads(&host.log(NAME), "session_superseded").is_empty(),
        "{}",
        out.describe()
    );
    assert_eq!(
        std::fs::read(host.log(NAME)).unwrap(),
        old_log,
        "the refused close wrote to {NAME}'s log"
    );
}

/// OLD is moved whole, so the rebind check before the lock runs on its
/// header. When that header can't be serialized for the check, both fronts
/// refuse `persistence_error`, exit 3, and write nothing. The replace runs
/// from the workspace, which no move retired, so only the check itself
/// stands between the fault and a close.
#[test]
fn a_replace_fails_closed_when_the_rebind_check_cannot_serialize_the_header() {
    for session_front in [false, true] {
        let what = format!("session_front={session_front}");
        let host = Host::new();
        let (_old, a, anchor) = movable(&host);
        if session_front {
            host.init_at(&host.ws, NEW);
        }
        expect_ok(host.whole_at(&a, NAME, &anchor), "rebind --whole");
        assert_eq!(
            header(&host.log(NAME))["origin"]["whole_epoch"],
            1,
            "{what}: the move didn't commit"
        );
        let before = files(&host.sessions());

        let message = if session_front {
            let mut cmd = host.session_replace(NAME, &[]);
            cmd.env(FAULT_ENV, "rebind-check-serialize");
            let out = run(cmd);
            assert_refused_nested(&out, 3, "persistence_error");
            assert_eq!(host.replaces_key(), None, "{what}: {}", out.describe());
            out.json()["error"]["message"]
                .as_str()
                .unwrap_or("")
                .to_string()
        } else {
            let mut cmd = host.replace(NAME, &[]);
            cmd.env(FAULT_ENV, "rebind-check-serialize");
            let out = run(cmd);
            assert_refused(&out, 3, "persistence_error");
            assert!(
                !host.session_dir(NEW).exists(),
                "{what}: the replace created {NEW}: {}",
                out.describe()
            );
            out.json()["error"].as_str().unwrap_or("").to_string()
        };
        assert!(
            message.contains("doesn't serialize for the rebind check"),
            "{what}: the message doesn't name the rebind check: {message}"
        );
        assert!(message.contains("nothing was written"), "{what}: {message}");
        assert_eq!(
            files(&host.sessions()),
            before,
            "{what}: the refused replace wrote something"
        );
        assert!(
            payloads(&host.log(NAME), "session_superseded").is_empty(),
            "{what}: {NAME} was closed"
        );
    }
}
