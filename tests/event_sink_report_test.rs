//! `koto config sink`: what it says about the event sink, driven through
//! the koto binary against a scratch home.
//!
//! Each test builds a scratch home that discovery accepts
//! (`tests/support/event_sink.rs`), installs the stub sink or leaves it
//! out, breaks one thing, and reads the command's answer. Every run also
//! checks that the command never called the stub and changed nothing under
//! the scratch home. The real home is never read: `SinkHome::koto` always
//! sets `HOME`. The owner check can't be broken here without `chown`; the
//! unit tests in `src/telemetry/sink.rs` drive it through the uid argument.

#![cfg(unix)]

#[path = "support/event_sink.rs"]
mod event_sink;
#[path = "support/koto_command.rs"]
mod koto_command;

use event_sink::{SinkHome, Stub};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Every entry under `dir` with its size and modification time, sorted.
fn tree(dir: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path.clone());
            }
            out.push((path, meta.len(), meta.modified().unwrap()));
        }
    }
    out.sort();
    out
}

/// Run `koto config sink` with `args` under `home`, after `setup` adjusts
/// the command, and return its stdout. The command must succeed, and must
/// leave the scratch home as it found it and the stub uncalled.
fn run(
    home: &SinkHome,
    stub: Option<&Stub>,
    args: &[&str],
    setup: &dyn Fn(&mut assert_cmd::Command),
) -> String {
    let before = tree(home.root());
    let mut cmd = home.koto();
    cmd.args(["config", "sink"]).args(args);
    setup(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "koto config sink {args:?}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        tree(home.root()),
        before,
        "the command wrote under the home"
    );
    if let Some(stub) = stub {
        assert_eq!(stub.call_count(), 0, "the command ran the sink");
    }
    String::from_utf8(out.stdout).unwrap()
}

/// The `--json` answer under `home`, parsed, with the text answer checked
/// against it: one line, `<status>: <message>`.
fn report_with(
    home: &SinkHome,
    stub: Option<&Stub>,
    setup: &dyn Fn(&mut assert_cmd::Command),
) -> Value {
    let raw = run(home, stub, &["--json"], setup);
    let report: Value = serde_json::from_str(raw.trim()).unwrap();
    let text = run(home, stub, &[], setup);
    assert_eq!(
        text,
        format!(
            "{}: {}\n",
            report["status"].as_str().unwrap(),
            report["message"].as_str().unwrap()
        ),
        "the text and JSON answers differ"
    );
    report
}

fn report(home: &SinkHome, stub: Option<&Stub>) -> Value {
    report_with(home, stub, &|_| {})
}

fn path_field(report: &Value, field: &str) -> PathBuf {
    PathBuf::from(report[field].as_str().unwrap_or_else(|| {
        panic!("no {field} in {report}");
    }))
}

/// A refused sink: the status, the sink, the path that failed, and why.
fn assert_refused(report: &Value, home: &SinkHome, path: &Path, reason: &str) {
    assert_eq!(report["status"], "refused", "{report}");
    assert_eq!(path_field(report, "sink"), home.sink_path(), "{report}");
    assert_eq!(path_field(report, "path"), path, "{report}");
    assert_eq!(report["reason"], reason, "{report}");
    let message = report["message"].as_str().unwrap();
    assert!(
        message.contains(&path.display().to_string()),
        "the message doesn't name {}: {message}",
        path.display()
    );
}

#[test]
fn a_sink_that_passes_every_check_is_accepted() {
    let (home, stub) = SinkHome::with_stub("report-ok");
    let r = report(&home, Some(&stub));
    assert_eq!(r["status"], "accepted", "{r}");
    assert_eq!(path_field(&r, "sink"), home.sink_path());
    for absent in ["path", "reason"] {
        assert!(r.get(absent).is_none(), "{absent} in {r}");
    }
}

#[test]
fn no_sink_is_not_installed() {
    // The fixed directory exists and holds nothing.
    let home = SinkHome::new("report-none");
    let r = report(&home, None);
    assert_eq!(r["status"], "not_installed", "{r}");
    assert_eq!(path_field(&r, "sink"), home.sink_path());

    // No directory at all.
    let bare = SinkHome::new("report-bare");
    std::fs::remove_dir_all(bare.home.join(".local")).unwrap();
    let r = report(&bare, None);
    assert_eq!(r["status"], "not_installed", "{r}");
    assert_eq!(path_field(&r, "sink"), bare.sink_path());

    // A directory that would fail its check refuses nothing while no sink
    // is in it.
    let open = SinkHome::new("report-open-empty");
    set_mode(&open.sink_dir(), 0o770);
    let r = report(&open, None);
    assert_eq!(r["status"], "not_installed", "{r}");
    set_mode(&open.sink_dir(), 0o700);
}

#[test]
fn a_symlink_is_refused() {
    let home = SinkHome::new("report-symlink");
    let real = home.sink_dir().join("real-sink");
    let stub = home.install_stub_at(&real);
    std::os::unix::fs::symlink(&real, home.sink_path()).unwrap();
    let r = report(&home, Some(&stub));
    assert_refused(&r, &home, &home.sink_path(), "symlink");
}

#[test]
fn something_other_than_a_regular_file_is_refused() {
    let home = SinkHome::new("report-dir");
    std::fs::create_dir(home.sink_path()).unwrap();
    set_mode(&home.sink_path(), 0o700);
    let r = report(&home, None);
    assert_refused(&r, &home, &home.sink_path(), "not_regular_file");
}

#[test]
fn the_sink_s_mode_is_refused_with_the_mode() {
    for (label, mode, words) in [
        ("gw", 0o770, "group or others can write"),
        ("ow", 0o702, "group or others can write"),
        ("noexec", 0o600, "no execute bit"),
    ] {
        let (home, stub) = SinkHome::with_stub(&format!("report-{label}"));
        set_mode(&home.sink_path(), mode);
        let r = report(&home, Some(&stub));
        assert_refused(&r, &home, &home.sink_path(), "mode");
        assert_eq!(r["mode"], format!("{mode:o}"), "{r}");
        assert!(r["message"].as_str().unwrap().contains(words), "{r}");
    }
}

#[test]
fn a_writable_directory_above_the_sink_is_named() {
    // The sink's own directory, then two and three directories further up:
    // the group-writable `~/.local/libexec` this command was written for,
    // and the home.
    for (label, up) in [("fleet", 0), ("libexec", 1), ("home", 3)] {
        let (home, stub) = SinkHome::with_stub(&format!("report-parent-{label}"));
        let mut dir = home.sink_dir();
        for _ in 0..up {
            dir = dir.parent().unwrap().to_path_buf();
        }
        set_mode(&dir, 0o770);
        let r = report(&home, Some(&stub));
        assert_refused(&r, &home, &dir, "mode");
        assert_eq!(r["mode"], "770", "{r}");
        // Put it back so the scratch home can be removed.
        set_mode(&dir, 0o700);
    }
}

#[test]
fn off_is_reported_as_sending_switched_off() {
    let (home, stub) = SinkHome::with_stub("report-off");
    let r = report_with(&home, Some(&stub), &|cmd| {
        cmd.env("FLEET_EVENT_SINK", "off");
    });
    assert_eq!(r["status"], "off", "{r}");
    assert_eq!(r["variable"], "FLEET_EVENT_SINK", "{r}");
    assert!(r["message"]
        .as_str()
        .unwrap()
        .contains("FLEET_EVENT_SINK=off"));

    // No other value switches it, as for the sender.
    let r = report_with(&home, Some(&stub), &|cmd| {
        cmd.env("FLEET_EVENT_SINK", "OFF");
    });
    assert_eq!(r["status"], "accepted", "{r}");
}

#[test]
fn a_relative_home_has_no_sink() {
    let (home, stub) = SinkHome::with_stub("report-relhome");
    let r = report_with(&home, Some(&stub), &|cmd| {
        cmd.env("HOME", "relative/home");
    });
    assert_eq!(r["status"], "not_installed", "{r}");
    assert!(r.get("sink").is_none(), "{r}");
    assert!(r["message"].as_str().unwrap().contains("HOME"), "{r}");
}
