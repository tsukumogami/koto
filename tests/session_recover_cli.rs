//! koto#193: `koto session recover` reports what the migration quarantine
//! holds.
//!
//! The migration moves a session whose name is already taken at the flat
//! level into `sessions/.migration-conflicts/<repo-id>/<name>/`, where it is
//! preserved and unreachable. These cases drive the real binary through
//! collide, migrate and report, and check that the report names each
//! stranded session and the id it would come back under, and that reporting
//! moves, writes and deletes nothing.
//!
//! `KOTO_SESSIONS_BASE` is deliberately not set. That override bypasses
//! `migrate_if_needed`, and the migration is what creates the condition.

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// A `koto` command rooted at a throwaway HOME, so the real local backend
/// and its migration run against a controlled `~/.koto/sessions/`.
fn koto_at_home(home: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.env("HOME", home);
    cmd.env_remove("KOTO_SESSIONS_BASE");
    cmd
}

fn sessions_dir(home: &Path) -> PathBuf {
    home.join(".koto").join("sessions")
}

/// A header line good enough for `list()` to read.
fn header_line(workflow: &str) -> String {
    format!(
        r#"{{"schema_version":1,"workflow":"{workflow}","template_hash":"testhash","created_at":"2026-01-01T00:00:00Z"}}
"#
    )
}

/// Write a session directory with a readable state file at `dir/<name>/`.
fn write_session(dir: &Path, name: &str) {
    let session = dir.join(name);
    fs::create_dir_all(&session).unwrap();
    fs::write(
        session.join(format!("koto-{name}.state.jsonl")),
        header_line(name),
    )
    .unwrap();
}

/// Stage the defect: `name` exists at the flat level and in `repo_id`'s
/// old-layout directory, so the migration can only keep one of them.
fn stage_collision(home: &Path, repo_id: &str, name: &str) {
    let sessions = sessions_dir(home);
    write_session(&sessions, name);
    write_session(&sessions.join(repo_id), name);
}

fn run_json(cmd: &mut Command) -> serde_json::Value {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "command failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout must be JSON, got {:?}: {e}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn listed_ids(home: &Path) -> Vec<String> {
    let json = run_json(koto_at_home(home).args(["session", "list"]));
    json.as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect()
}

/// Every file under `dir` with its contents, keyed by path relative to
/// `dir`: what a command that touches nothing must leave as it found it.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).unwrap().flatten() {
            let path = entry.path();
            let rel = path.strip_prefix(dir).unwrap().to_path_buf();
            if path.is_dir() {
                found.insert(rel, Vec::new());
                stack.push(path);
            } else {
                found.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    found
}

#[test]
fn recover_reports_a_stranded_session_and_the_id_it_would_take() {
    let home = tempfile::tempdir().unwrap();
    let repo_id = "0123456789abcdef";
    stage_collision(home.path(), repo_id, "deploy");

    let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));

    let quarantine = sessions_dir(home.path()).join(".migration-conflicts");
    assert_eq!(
        report["quarantine_dir"],
        quarantine.display().to_string().as_str()
    );
    assert_eq!(report["summary"]["total"], 1);
    assert_eq!(report["summary"]["skipped"], 0);
    let row = &report["sessions"][0];
    assert_eq!(row["session"], "deploy");
    assert_eq!(row["repo_id"], repo_id);
    assert_eq!(row["status"], "pending");
    assert_eq!(row["recovered_as"], "r0123456789abcdef-deploy");
    assert_eq!(
        row["path"],
        quarantine
            .join(repo_id)
            .join("deploy")
            .display()
            .to_string()
            .as_str()
    );
    assert!(row["reason"].is_null(), "{row}");
}

/// The report is all the command does: run it over a quarantine and the
/// whole sessions tree is byte for byte what it was, and `session list`
/// still sees only the session that kept the name.
#[test]
fn recover_moves_writes_and_deletes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let repo_id = "0123456789abcdef";
    stage_collision(home.path(), repo_id, "deploy");
    // The migration runs on the first session-touching command.
    assert_eq!(listed_ids(home.path()), vec!["deploy".to_string()]);
    let before = snapshot(home.path());

    for _ in 0..2 {
        let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));
        assert_eq!(report["summary"]["total"], 1);
    }

    assert_eq!(snapshot(home.path()), before);
    assert_eq!(listed_ids(home.path()), vec!["deploy".to_string()]);
}

/// The reporter had a thousand of these. One run has to name the lot.
#[test]
fn recover_reports_every_stranded_session_in_one_run() {
    let home = tempfile::tempdir().unwrap();
    let repo_a = "0123456789abcdef";
    let repo_b = "fedcba9876543210";
    for name in ["alpha", "beta", "gamma"] {
        stage_collision(home.path(), repo_a, name);
        write_session(&sessions_dir(home.path()).join(repo_b), name);
    }

    let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));
    assert_eq!(report["summary"]["total"], 6);
    assert_eq!(report["summary"]["skipped"], 0);

    let mut proposed: Vec<String> = report["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["recovered_as"].as_str().unwrap().to_string())
        .collect();
    proposed.sort();
    let mut expected: Vec<String> = Vec::new();
    for name in ["alpha", "beta", "gamma"] {
        expected.push(format!("r{repo_a}-{name}"));
        expected.push(format!("r{repo_b}-{name}"));
    }
    expected.sort();
    assert_eq!(proposed, expected);
}

/// A quarantined directory with no state file isn't a session: it is
/// listed as skipped, with the reason, and counted apart.
#[test]
fn a_directory_with_no_state_file_is_reported_as_skipped() {
    let home = tempfile::tempdir().unwrap();
    let repo_id = "0123456789abcdef";
    stage_collision(home.path(), repo_id, "deploy");
    listed_ids(home.path());
    let junk = sessions_dir(home.path())
        .join(".migration-conflicts")
        .join(repo_id)
        .join("junk");
    fs::create_dir_all(&junk).unwrap();
    fs::write(junk.join("notes.txt"), b"not a session").unwrap();

    let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));
    assert_eq!(report["summary"]["total"], 2);
    assert_eq!(report["summary"]["skipped"], 1);
    let rows = report["sessions"].as_array().unwrap();
    let skipped: Vec<_> = rows.iter().filter(|r| r["status"] == "skipped").collect();
    assert_eq!(skipped.len(), 1, "{rows:?}");
    assert!(skipped[0]["recovered_as"].is_null());
    assert!(skipped[0]["reason"]
        .as_str()
        .unwrap()
        .contains("no state file"));
    assert!(junk.join("notes.txt").is_file());
}

/// koto#193's other finding: state files an older koto wrote without a
/// header. The report still names the session by its state file.
#[test]
fn a_headerless_session_is_reported_by_its_state_file_name() {
    let home = tempfile::tempdir().unwrap();
    let repo_id = "0123456789abcdef";
    let sessions = sessions_dir(home.path());
    write_session(&sessions, "headerless");
    let old = sessions.join(repo_id).join("headerless");
    fs::create_dir_all(&old).unwrap();
    fs::write(
        old.join("koto-headerless.state.jsonl"),
        "{\"seq\":1,\"type\":\"context_added\"}\n",
    )
    .unwrap();

    let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));
    assert_eq!(report["summary"]["total"], 1);
    assert_eq!(report["sessions"][0]["session"], "headerless");
    assert_eq!(report["sessions"][0]["status"], "pending");
    assert_eq!(
        report["sessions"][0]["recovered_as"],
        format!("r{repo_id}-headerless").as_str()
    );
}

#[test]
fn recover_on_a_clean_install_reports_an_empty_quarantine() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(sessions_dir(home.path())).unwrap();

    let report = run_json(koto_at_home(home.path()).args(["session", "recover"]));
    assert_eq!(report["summary"]["total"], 0);
    assert_eq!(report["sessions"], serde_json::json!([]));
    assert_eq!(report["summary"]["skipped"], 0);
}
