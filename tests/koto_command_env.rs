//! Every test that runs koto builds its command through
//! `tests/support/koto_command.rs`, which removes each `KOTO_SESSION_*`
//! variable the test process inherited. Without it, `cargo test` in a shell
//! with the cloud session backend configured sends the tests' koto runs to
//! that shell's bucket instead of the store each test set up.
//!
//! The first test reads every file under `tests/` and fails on one that
//! builds a koto command any other way. `scripts/check-test-crate-rules.sh`
//! says the same before any build, and the second test holds the two to one
//! set of cases. Another runs this test binary again with a cloud backend in its environment, aimed at an in-process
//! endpoint, and checks that the koto runs the helper built sent it nothing.
//! Another checks that the helpers also remove every `HOST_SESSION_ENV`
//! name, so a crate that only runs the binary can't hand the calling Claude
//! Code session's identity to koto. The last runs this binary again in a
//! temporary directory of its own and checks that the stand-in account home
//! lasts until the process ends and is gone after it, also when a test
//! panics.

#[path = "support/fake_s3.rs"]
mod fake_s3;
// Also included by `koto_command.rs`; the second copy does nothing.
#[allow(clippy::duplicate_mod)]
#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;
#[cfg(unix)]
#[path = "support/rule_cases.rs"]
mod rule_cases;
// Also included by `host_session.rs` and `koto_command.rs`; the first copy to load redirects the home,
// and the others find that done and do nothing.
#[allow(clippy::duplicate_mod)]
#[path = "support/test_home.rs"]
mod test_home;

use fake_s3::FakeS3;
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-command-env";

/// Set on the re-run of this binary, so the probe runs only there.
const PROBE: &str = "KOTO_COMMAND_ENV_PROBE";

const TEMPLATE: &str = r#"---
name: env-probe
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        values: ["yes"]
        required: true
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Submit go.

## done

Done.
"#;

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The ways a test could build a koto command without the helper: naming
/// the binary (`assert_cmd`'s lookup or Cargo's path variable), or handing
/// the helper's path straight to a `Command`. Matched on the file with its
/// whitespace removed, so a call rustfmt split across lines still counts.
/// The literals are split so this file doesn't match itself.
///
/// `scripts/check-test-crate-rules.sh` has the same patterns. Change both,
/// with a case in `tests/fixtures/test-crate-rules.txt` that shows the
/// difference.
fn bypasses() -> Vec<(regex::Regex, &'static str)> {
    vec![
        (
            regex::Regex::new(concat!("cargo_bin", r#"\("koto"\)"#)).unwrap(),
            "names the binary through assert_cmd",
        ),
        (
            regex::Regex::new(concat!("CARGO_BIN_EXE", "_koto")).unwrap(),
            "names the binary through Cargo's path variable",
        ),
        (
            regex::Regex::new(concat!(
                r"Command::new\(&?(crate::)?koto_command::",
                r"koto_bin\(\)"
            ))
            .unwrap(),
            "builds a Command on the helper's path",
        ),
    ]
}

/// The files under `root`'s `tests/` that build a koto command without the
/// helper, each with the way it does.
fn bypassing(root: &Path) -> Vec<(String, &'static str)> {
    let tests = root.join("tests");
    let helper = tests.join("support").join("koto_command.rs");
    let mut files = Vec::new();
    rs_files(&tests, &mut files);
    files.sort();
    assert!(
        files.len() > 1,
        "no test files found under {}",
        tests.display()
    );

    let mut found = Vec::new();
    for file in files.iter().filter(|f| **f != helper) {
        let text = std::fs::read_to_string(file).unwrap();
        let squashed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        for (pattern, what) in bypasses() {
            if pattern.is_match(&squashed) {
                let file = file.strip_prefix(root).unwrap_or(file);
                found.push((file.display().to_string(), what));
            }
        }
    }
    found
}

#[test]
fn every_test_builds_its_koto_command_through_the_helper() {
    let found: Vec<String> = bypassing(Path::new(env!("CARGO_MANIFEST_DIR")))
        .iter()
        .map(|(file, what)| format!("{file} {what}"))
        .collect();
    assert!(
        found.is_empty(),
        "these test files build a koto command that inherits KOTO_SESSION_* from \
         the shell running cargo test, which can send their sessions to a real \
         bucket; build it with koto_command::koto() or koto_command::koto_std() \
         from tests/support/koto_command.rs, and pass a process that runs koto \
         itself through koto_command::scrub():\n  {}",
        found.join("\n  ")
    );
}

/// The rule above and `scripts/check-test-crate-rules.sh` refuse the same
/// files, so neither passes a file the other rejects.
#[cfg(unix)]
#[test]
fn the_fast_check_agrees_on_what_bypasses_the_helper() {
    let seen = std::cell::RefCell::new(std::collections::BTreeSet::new());
    rule_cases::agree("koto-command", |root| {
        let found = bypassing(root);
        seen.borrow_mut()
            .extend(found.iter().map(|(_, what)| *what));
        found.into_iter().map(|(file, _)| file).collect()
    });
    for (pattern, what) in bypasses() {
        assert!(
            seen.borrow().contains(what),
            "no case of tests/fixtures/test-crate-rules.txt matches {pattern}, so \
             nothing shows that scripts/check-test-crate-rules.sh refuses it too; \
             add one"
        );
    }
}

/// The probe that [`a_cloud_backend_in_the_environment_never_reaches_the_helpers_commands`]
/// runs in a child of this binary. Elsewhere it does nothing.
/// The stub-sink harness is the one place a test gets a koto command that
/// can reach an event sink, and koto finds a sink through `HOME` alone. So
/// the harness must set `HOME` on every command it builds, to its scratch
/// home: a command that inherited another `HOME` would look for a sink
/// there. Its command builder is read here, and it must set the variable
/// from the harness's own home and build the command through the helper.
#[test]
fn the_stub_sink_harness_always_sets_home_on_its_commands() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/event_sink.rs");
    let text = std::fs::read_to_string(&path).unwrap();
    let start = text
        .find("pub fn koto(&self) -> assert_cmd::Command {")
        .expect("the harness has a koto command builder");
    let body = &text[start..];
    let body = &body[..body.find("\n    }\n").expect("the builder ends")];
    assert!(
        body.contains("crate::koto_command::koto()"),
        "the harness builds its command outside the helper:\n{body}"
    );
    assert!(
        body.contains(".env(\"HOME\", &self.home)"),
        "the harness's koto command doesn't set HOME to its scratch home:\n{body}"
    );
    assert!(
        !body.contains("env_remove(\"HOME\")"),
        "the harness's koto command unsets HOME:\n{body}"
    );
    // No other function in the harness builds a command.
    assert_eq!(
        text.matches("koto_command::").count(),
        1,
        "the harness builds a koto command in more than one place"
    );
}

#[test]
fn probe_runs_koto_under_an_inherited_cloud_backend() {
    if std::env::var_os(PROBE).is_none() {
        return;
    }
    let inherited = koto_command::session_env_names();
    assert!(
        inherited.iter().any(|n| n == "KOTO_SESSION_BACKEND"),
        "the probe ran without the cloud backend in its environment: {inherited:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("probe.md"), TEMPLATE).unwrap();
    let sessions = root.join("sessions");
    let run = |args: &[&str]| {
        let mut cmd = koto_command::koto();
        cmd.env_remove("CLAUDE_CODE_SESSION_ID")
            .current_dir(root)
            .env("HOME", root)
            .env("KOTO_SESSIONS_BASE", &sessions)
            .args(args)
            .assert()
            .success();
    };
    run(&["init", "wf", "--template", "probe.md"]);
    run(&["next", "wf"]);

    let out = koto_command::koto_std()
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .current_dir(root)
        .env("HOME", root)
        .env("KOTO_SESSIONS_BASE", &sessions)
        .args(["next", "wf", "--with-data", r#"{"go": "yes"}"#])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    #[cfg(unix)]
    {
        let path = format!(
            "{}:{}",
            koto_command::koto_bin().parent().unwrap().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = koto_command::scrub(&mut std::process::Command::new("sh"))
            .args(["-c", "koto status wf"])
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .current_dir(root)
            .env("PATH", path)
            .env("HOME", root)
            .env("KOTO_SESSIONS_BASE", &sessions)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn cloud_env(s3: &FakeS3) -> Vec<(&'static str, String)> {
    vec![
        ("KOTO_SESSION_BACKEND", "cloud".to_string()),
        ("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint()),
        ("KOTO_SESSION_CLOUD_BUCKET", s3.bucket().to_string()),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1".to_string()),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true".to_string()),
        (
            "KOTO_SESSION_CLOUD_ACCESS_KEY",
            "koto-access-key-id".to_string(),
        ),
        (
            "KOTO_SESSION_CLOUD_SECRET_KEY",
            "koto-secret-key-value".to_string(),
        ),
        ("KOTO_SESSION_CLOUD_MARKER_RETAIN_DAYS", "1".to_string()),
    ]
}

#[test]
fn a_cloud_backend_in_the_environment_never_reaches_the_helpers_commands() {
    let s3 = FakeS3::start(BUCKET);

    // Control: the same koto run with the backend set on its command does
    // reach the endpoint, so a silent endpoint below is the helper's doing.
    let control = tempfile::tempdir().unwrap();
    std::fs::write(control.path().join("probe.md"), TEMPLATE).unwrap();
    koto_command::koto()
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .current_dir(control.path())
        .env("HOME", control.path())
        .envs(cloud_env(&s3))
        .args(["init", "wf", "--template", "probe.md"])
        .assert()
        .success();
    assert!(
        !s3.requests().is_empty(),
        "the control run made no request, so a silent endpoint proves nothing"
    );
    s3.clear_requests();

    let out = test_home::rerun_this_binary()
        .envs(cloud_env(&s3))
        .env(PROBE, "1")
        .args([
            "--exact",
            "probe_runs_koto_under_an_inherited_cloud_backend",
            "--test-threads=1",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "the probe failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the probe didn't run:\n{stdout}"
    );
    assert_eq!(
        s3.requests().len(),
        0,
        "koto commands built by the helper reached the cloud endpoint in their \
         inherited environment: {:?}",
        s3.requests()
    );
}

/// The `HOST_SESSION_ENV` names a command built by `koto_std` or passed
/// through `scrub` doesn't have removed. This binary clears them at load,
/// so the helpers must remove them whether or not they are set: a name is
/// removed only when the command records it with no value. `koto` is built
/// from `koto_std`, so this covers it too.
fn host_names_kept(cmd: &std::process::Command) -> Vec<&'static str> {
    host_session::HOST_SESSION_ENV
        .into_iter()
        .filter(|name| {
            !cmd.get_envs()
                .any(|(key, value)| key == std::ffi::OsStr::new(name) && value.is_none())
        })
        .collect()
}

#[test]
fn the_helpers_remove_every_host_session_variable() {
    let kept = host_names_kept(&koto_command::koto_std());
    assert!(
        kept.is_empty(),
        "koto_std() leaves {kept:?} to be inherited"
    );
    let mut sh = std::process::Command::new("sh");
    let kept = host_names_kept(koto_command::scrub(&mut sh));
    assert!(kept.is_empty(), "scrub() leaves {kept:?} to be inherited");
}

/// Set on a re-run of this binary to `pass`, `panic` or `child`: how the
/// account-home probes end. `child` leaves a process running.
const HOME_PROBE: &str = "KOTO_ACCOUNT_HOME_PROBE";

/// The start of the stand-in account home's folder name.
const ACCOUNT_HOME_PREFIX: &str = "koto-test-account-home-";

/// The file a child that outlives the probes makes in the temporary
/// directory when it still finds the account home.
const LATE_LOOK: &str = "late-look";

/// The first of two probes [`the_account_home_lasts_as_long_as_its_process`]
/// runs in one child of this binary. Elsewhere it does nothing.
#[test]
fn account_home_probe_1_makes_the_home() {
    let Some(end) = std::env::var_os(HOME_PROBE) else {
        return;
    };
    koto_command::koto().arg("version").assert().success();
    let home = koto_command::test_account_home();
    std::fs::write(home.join(".claude/projects/record"), "x").unwrap();
    println!("made {}", home.display());
    if end == "panic" {
        panic!("the probe panics on purpose");
    }
}

/// The second probe: the home the first one made is still there.
#[cfg(unix)]
#[test]
fn account_home_probe_2_finds_the_home() {
    let Some(end) = std::env::var_os(HOME_PROBE) else {
        return;
    };
    let home = koto_command::test_account_home();
    assert!(
        home.join(".claude/projects/record").is_file(),
        "the first test to end took the account home with it"
    );
    println!("kept {}", home.display());
    if end != "child" {
        return;
    }
    // Left running on purpose, as a test that panics can leave a koto: it
    // looks for the home after this process has ended.
    let seen = std::env::temp_dir().join(LATE_LOOK);
    #[allow(clippy::zombie_processes)]
    koto_command::scrub(&mut std::process::Command::new("sh"))
        .args([
            "-c",
            r#"sleep 1; test -d "$KOTO_TEST_ACCOUNT_HOME" && : > "$0""#,
        ])
        .arg(seen)
        .spawn()
        .unwrap();
}

/// Tests of one binary share the home, so it must outlast each of them, and
/// the process must remove it at its end, unless a process a test started
/// still runs: a koto whose stand-in home is gone reads the real one. The
/// child has a temporary directory of its own, so homes other processes
/// have open don't count.
#[cfg(unix)]
#[test]
fn the_account_home_lasts_as_long_as_its_process() {
    for end in ["pass", "panic", "child"] {
        let scratch = tempfile::tempdir().unwrap();
        // `output` returns once the process left running has closed the
        // pipes too, so its look is done by then.
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env(HOME_PROBE, end)
            .env("TMPDIR", scratch.path())
            .args(["account_home_probe_", "--test-threads=1", "--nocapture"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let home = scratch.path().join(ACCOUNT_HOME_PREFIX);
        for step in ["made", "kept"] {
            assert!(
                stdout.contains(&format!("{step} {}", home.display())),
                "{end}: no probe {step} a home in the child's own TMPDIR:\n{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_eq!(out.status.success(), end != "panic", "{end}:\n{stdout}");
        if end == "child" {
            assert!(
                scratch.path().join(LATE_LOOK).is_file(),
                "the account home was removed while a process a test started \
                 still ran; a koto would now read the real one"
            );
            continue;
        }
        let left: Vec<_> = std::fs::read_dir(scratch.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().starts_with(ACCOUNT_HOME_PREFIX))
            .collect();
        assert!(
            left.is_empty(),
            "{end}: test_account_home() left its folder behind: {left:?}"
        );
    }
}
