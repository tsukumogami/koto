//! `koto old-forms`: each run of an old form appends a line to
//! `<koto root>/_old_forms.jsonl` naming what ran koto, and `koto old-forms`
//! reads the file back.
//!
//! Every command runs with `HOME` and `KOTO_HOME` at scratch directories.
//! A run from a script file and a run from a command string under an
//! agent's environment are both recorded, each with its own caller; a
//! command that uses no old form writes nothing.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

struct Home {
    dir: TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        std::fs::create_dir_all(dir.path().join("root")).unwrap();
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        Home { dir }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("root")
    }

    fn ws(&self) -> std::path::PathBuf {
        self.dir.path().join("ws")
    }

    /// `cmd` with the scratch home and root, run from the workspace, with
    /// no agent environment unless the test sets one.
    fn prepare<'a>(&self, cmd: &'a mut Command) -> &'a mut Command {
        koto_command::scrub(cmd);
        cmd.env("HOME", self.dir.path().join("home"))
            .env("KOTO_HOME", self.root())
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_ANCHOR")
            .env_remove("CLAUDECODE")
            .current_dir(self.ws())
    }

    fn koto(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = koto_command::koto_std();
        self.prepare(&mut cmd).args(args).output().unwrap()
    }

    fn lines(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.root().join("_old_forms.jsonl")) {
            Ok(text) => text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn read_back(&self) -> Value {
        let out = self.koto(&["old-forms", "--json"]);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn write_script(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("run-chain.sh");
    std::fs::write(&path, "#!/bin/sh\n\"$1\" session chain no-such-session\n").unwrap();
    path
}

#[test]
fn an_empty_record_reads_back_as_no_runs() {
    let home = Home::new();
    let v = home.read_back();
    assert_eq!(v["runs"], 0);
    assert_eq!(v["forms"], Value::Array(Vec::new()));
    let text = home.koto(&["old-forms"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("no old forms recorded"));
}

#[test]
fn a_command_with_no_old_form_writes_nothing() {
    let home = Home::new();
    home.koto(&["workflows"]);
    home.koto(&["session", "list"]);
    assert!(!home.root().join("_old_forms.jsonl").exists());
}

/// The deprecated alias is recorded, refused runs included, so what still
/// runs it can be found before it's removed.
#[test]
fn a_session_rebind_is_recorded() {
    let home = Home::new();
    home.koto(&["session", "rebind", "no-such-session"]);
    let lines = home.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["forms"], serde_json::json!(["session rebind"]));
}

#[test]
fn a_script_run_and_an_agent_run_are_each_recorded_with_what_ran_them() {
    let home = Home::new();
    let script = write_script(&home.ws());

    // From a script file.
    let mut cmd = Command::new("/bin/sh");
    home.prepare(&mut cmd)
        .arg(&script)
        .arg(koto_command::koto_bin());
    cmd.output().unwrap();

    // From a command string under an agent's environment. The trailing
    // `true` keeps the shell from replacing itself with koto.
    let line = format!(
        "{} session chain no-such-session; true",
        koto_command::koto_bin().display()
    );
    let mut cmd = Command::new("/bin/sh");
    home.prepare(&mut cmd)
        .env("CLAUDECODE", "1")
        .env("KOTO_ANCHOR", "anchor-test")
        .args(["-c", &line]);
    cmd.output().unwrap();

    let lines = home.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["forms"][0], "session chain");
    assert_eq!(lines[0]["caller"]["kind"], "script");
    assert!(lines[0]["caller"]["ran_by"]
        .as_str()
        .unwrap()
        .contains("run-chain.sh"));
    assert!(lines[0]["caller"].get("anchor").is_none());
    assert_eq!(lines[1]["caller"]["kind"], "agent");
    assert_eq!(lines[1]["caller"]["anchor"], "anchor-test");
    assert!(lines[0]["at"].is_string() && lines[0]["koto"].is_string());

    let v = home.read_back();
    assert_eq!(v["runs"], 2);
    let forms = v["forms"].as_array().unwrap();
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["form"], "session chain");
    assert_eq!(forms[0]["count"], 2);
    let kinds: Vec<&str> = forms[0]["callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"script") && kinds.contains(&"agent"),
        "{kinds:?}"
    );
}

#[test]
fn the_record_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.koto(&["session", "chain", "no-such-session"]);
    let mode = std::fs::metadata(home.root().join("_old_forms.jsonl"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn an_unreadable_line_is_skipped_and_counted() {
    let home = Home::new();
    home.koto(&["session", "chain", "no-such-session"]);
    let path = home.root().join("_old_forms.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("not json\n");
    std::fs::write(&path, text).unwrap();
    let v = home.read_back();
    assert_eq!(v["runs"], 1);
    assert_eq!(v["unreadable_lines"], 1);
}
