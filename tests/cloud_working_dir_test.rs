//! `koto session update --execution-dir` on the cloud backend, end to end
//! against the in-process S3-compatible endpoint (`tests/support/fake_s3.rs`).
//!
//! A session's working directory is a setting. Changing it rewrites the
//! header's `execution_dir` and logs an `execution_dir_changed` event, and
//! nothing else: the session keeps its id, its name and the bucket prefix it
//! lives under, and no later write, from any directory, is refused because
//! the directory changed. The tests here pin each of those, plus the two
//! cases that used to strand a session: a creation directory that no longer
//! exists, and a session from before koto recorded its prefix, whose home
//! followed its directory.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/migration_carrier.rs"]
mod migration_carrier;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use migration_carrier::{prefix_of, Cloud, Host, Run};

const BUCKET: &str = "koto-working-dir";
const NAME: &str = "wf";

/// Writes `marker.txt` in the directory the tick runs in, so the test can
/// see where the action ran.
const MARKER_TEMPLATE: &str = r#"---
name: marker
version: "1.0"
initial_state: mark
states:
  mark:
    default_action:
      command: "printf ok > marker.txt"
      requires_confirmation: true
    transitions:
      - target: done
  done:
    terminal: true
---

## mark

Write the marker.

## done

Done.
"#;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// Run koto as `host` (its `HOME`, cache and credentials) from `dir`.
fn koto_in(host: &Host, dir: &Path, args: &[&str]) -> Run {
    let output = host.cmd().current_dir(dir).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let json = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        let last = stdout.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
        serde_json::from_str(last).unwrap_or(serde_json::Value::Null)
    });
    Run {
        code: output.status.code(),
        stdout,
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        json,
    }
}

/// `koto session update NAME --execution-dir DIR` as `host`, run from `from`.
fn set_dir(host: &Host, from: &Path, dir: &Path) -> Run {
    koto_in(
        host,
        from,
        &["session", "update", NAME, "--execution-dir", s(dir)],
    )
}

/// The header line of a remote state file.
fn remote_header(s3: &FakeS3, key: &str) -> serde_json::Value {
    let bytes = s3
        .object(key)
        .unwrap_or_else(|| panic!("no remote object at {key}; keys: {:?}", s3.keys()));
    let text = String::from_utf8(bytes).unwrap();
    serde_json::from_str(text.lines().next().unwrap()).unwrap()
}

fn state_key(home: &Path) -> String {
    format!("{}/{NAME}/koto-{NAME}.state.jsonl", prefix_of(home))
}

/// A cloud host on `s3` laid out under `root`.
fn cloud_host(s3: &FakeS3, root: &Path) -> Host {
    Host::new(
        root,
        "host",
        &Cloud {
            endpoint: s3.endpoint(),
            bucket: s3.bucket().to_string(),
            region: "us-east-1".to_string(),
            path_style: true,
            credentials: Some(("test-access-key".to_string(), "test-secret-key".to_string())),
        },
    )
}

/// A trusted directory `name` beside the host's workspace, carrying the
/// same project config, canonical.
fn sibling(host: &Host, root: &Path, name: &str) -> PathBuf {
    let dir = root.join("host").join(name);
    std::fs::create_dir_all(dir.join(".koto")).unwrap();
    std::fs::copy(
        host.ws.join(".koto").join("config.toml"),
        dir.join(".koto").join("config.toml"),
    )
    .unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    migration_carrier::project_trust::trust(&host.home.join(".koto"), &dir);
    dir
}

/// `koto init` of the marker template from `dir`.
fn init_in(host: &Host, root: &Path, dir: &Path) {
    let template = root.join("marker.md");
    std::fs::write(&template, MARKER_TEMPLATE).unwrap();
    let run = koto_in(host, dir, &["init", NAME, "--template", s(&template)]);
    assert!(run.ok(), "init: {}", run.describe());
}

/// Every event of `NAME`'s local log with type `ty`.
fn events_of(host: &Host, ty: &str) -> Vec<serde_json::Value> {
    host.state_lines(NAME)
        .iter()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|e| e["type"] == ty)
        .collect()
}

/// `koto next` from `dir`, asserting it ran, then confirming the
/// `requires_confirmation` action so the tick runs it.
fn tick_in(host: &Host, dir: &Path) -> Run {
    let run = koto_in(host, dir, &["next", NAME]);
    assert!(
        run.ok(),
        "koto next from {}: {}",
        dir.display(),
        run.describe()
    );
    assert!(
        run.json["error"].is_null(),
        "koto next from {} refused: {}",
        dir.display(),
        run.describe()
    );
    run
}

/// Moving a session away and back is two settings changes, not two moves:
/// the session id stays, nothing under the bucket is added or removed, no
/// write is refused as `session_rebound`, and each change is an
/// `execution_dir_changed` event naming where it came from and went.
#[test]
fn a_session_moved_away_and_back_keeps_its_id_and_its_bucket_keys() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);

    let id = host.header(NAME)["session_id"].clone();
    assert!(id.is_string(), "init records a session id");
    let keys_before: BTreeSet<String> = s3.keys().into_iter().collect();

    let run = set_dir(&host, &new, &new);
    assert!(run.ok(), "update to the new directory: {}", run.describe());
    assert_eq!(
        run.json["execution_dir"]["changed"],
        true,
        "{}",
        run.describe()
    );
    assert_eq!(run.json["execution_dir"]["to"], s(&new));
    assert_eq!(
        remote_header(&s3, &state_key(&old))["execution_dir"],
        s(&new),
        "the bucket's copy carries the new directory"
    );

    // A context write from the new directory lands, under the same home.
    let file = new.join("value.txt");
    std::fs::write(&file, "notes").unwrap();
    let run = koto_in(
        &host,
        &new,
        &["context", "add", NAME, "notes.md", "--from-file", s(&file)],
    );
    assert!(
        run.ok(),
        "context add from the new directory: {}",
        run.describe()
    );

    let run = set_dir(&host, &old, &old);
    assert!(run.ok(), "update back: {}", run.describe());

    assert_eq!(host.header(NAME)["session_id"], id, "the session id stays");
    assert_eq!(host.header(NAME)["execution_dir"], s(&old));
    let remote = remote_header(&s3, &state_key(&old));
    assert_eq!(remote["session_id"], id);
    assert_eq!(remote["execution_dir"], s(&old));
    assert_eq!(
        remote["origin"]["anchor"],
        s(&old),
        "origin.anchor keeps the creation directory"
    );

    // Nothing was removed, and the keys the context write added sit under
    // the session's own prefix; nothing landed under the other directory's.
    let keys_after: BTreeSet<String> = s3.keys().into_iter().collect();
    assert!(
        keys_before.is_subset(&keys_after),
        "{keys_before:?} -> {keys_after:?}"
    );
    let home = format!("{}/{NAME}/", prefix_of(&old));
    let added: Vec<&String> = keys_after.difference(&keys_before).collect();
    assert!(
        added.iter().all(|k| k.starts_with(&home)),
        "every added key is under the session's home: {added:?}"
    );
    let new_prefix = format!("{}/", prefix_of(&new));
    assert!(
        keys_after.iter().all(|k| !k.starts_with(&new_prefix)),
        "{keys_after:?}"
    );

    let changes = events_of(&host, "execution_dir_changed");
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0]["payload"]["from"], s(&old));
    assert_eq!(changes[0]["payload"]["to"], s(&new));
    assert_eq!(changes[1]["payload"]["from"], s(&new));
    assert_eq!(changes[1]["payload"]["to"], s(&old));
    assert!(events_of(&host, "execution_anchor_rebound").is_empty());

    // The tick runs back in the first directory, and no output anywhere
    // names the fence that used to refuse writes after a move.
    let run = tick_in(&host, &old);
    assert!(
        !run.stdout.contains("session_rebound"),
        "{}",
        run.describe()
    );
    assert!(
        !run.stderr.contains("session_rebound"),
        "{}",
        run.describe()
    );
    tick_in(&host, &old);
    assert!(
        old.join("marker.txt").exists(),
        "the action ran in the first directory"
    );
    assert!(!new.join("marker.txt").exists());

    // Setting the directory the session already has writes nothing.
    let lines = host.state_lines(NAME).len();
    let run = set_dir(&host, &old, &old);
    assert!(run.ok(), "{}", run.describe());
    assert_eq!(
        run.json["execution_dir"]["changed"],
        false,
        "{}",
        run.describe()
    );
    assert_eq!(
        host.state_lines(NAME).len(),
        lines,
        "a no-op appends nothing"
    );
}

/// A session whose creation directory was deleted is pointed at a new one
/// from anywhere: nothing checks the old directory, and the update runs as
/// well from the new directory as from a third one.
#[test]
fn a_session_whose_creation_directory_was_deleted_is_pointed_at_a_new_one() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let created = sibling(&host, root.path(), "created");
    let new = sibling(&host, root.path(), "new");
    let third = sibling(&host, root.path(), "third");
    init_in(&host, root.path(), &created);
    let key = state_key(&created);
    std::fs::remove_dir_all(&created).unwrap();

    let run = set_dir(&host, &third, &new);
    assert!(
        run.ok(),
        "update from a third directory: {}",
        run.describe()
    );
    assert_eq!(run.json["execution_dir"]["from"], s(&created));
    assert_eq!(run.json["execution_dir"]["changed"], true);

    let run = set_dir(&host, &new, &new);
    assert!(
        run.ok(),
        "update from the new directory: {}",
        run.describe()
    );
    assert_eq!(run.json["execution_dir"]["changed"], false);

    assert_eq!(
        remote_header(&s3, &key)["execution_dir"],
        s(&new),
        "the session stays under its creation prefix"
    );
    tick_in(&host, &new);
    tick_in(&host, &new);
    assert!(
        new.join("marker.txt").exists(),
        "the action ran in the new directory"
    );
}

/// Drop `origin.store.prefix` from the header of the local state file and
/// the bucket's copy at `key`, as a koto from before the session recorded
/// its prefix left it: the session's home then follows its directory.
fn drop_recorded_prefix(host: &Host, s3: &FakeS3, key: &str) {
    let path = host.state_path(NAME);
    let text = std::fs::read_to_string(&path).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(first).unwrap();
    let store = header["origin"]["store"].as_object_mut().unwrap();
    assert!(
        store.remove("prefix").is_some(),
        "a new session records its prefix"
    );
    let text = format!("{}\n{}", serde_json::to_string(&header).unwrap(), rest);
    std::fs::write(&path, &text).unwrap();
    s3.put(key, text.as_bytes());
}

/// A session from before koto recorded its prefix has the prefix it lives
/// under recorded by the update, before the directory changes, so the
/// change can't move it: its keys stay where they were and the tick from
/// the new directory finds it there.
#[test]
fn a_session_without_a_recorded_prefix_has_it_recorded_and_stays_put() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);
    let key = state_key(&old);
    drop_recorded_prefix(&host, &s3, &key);

    let run = set_dir(&host, &new, &new);
    assert!(run.ok(), "update: {}", run.describe());

    let home = prefix_of(&old);
    assert_eq!(
        host.header(NAME)["origin"]["store"]["prefix"],
        home.as_str()
    );
    let remote = remote_header(&s3, &key);
    assert_eq!(remote["origin"]["store"]["prefix"], home.as_str());
    assert_eq!(remote["execution_dir"], s(&new));
    let new_prefix = format!("{}/", prefix_of(&new));
    assert!(
        s3.keys().iter().all(|k| !k.starts_with(&new_prefix)),
        "{:?}",
        s3.keys()
    );

    tick_in(&host, &new);
    tick_in(&host, &new);
    assert!(new.join("marker.txt").exists());
}

/// A directory that doesn't exist, or isn't a directory, is refused, with
/// nothing written; and the flag set needs at least one change.
#[test]
fn a_directory_that_does_not_resolve_is_refused_and_nothing_is_written() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    init_in(&host, root.path(), &old);
    let lines = host.state_lines(NAME);

    let missing = root.path().join("no-such-dir");
    let run = set_dir(&host, &old, &missing);
    assert!(
        !run.ok(),
        "a missing directory is refused: {}",
        run.describe()
    );
    assert!(
        run.stderr.contains("no such directory") || run.stdout.contains("no such directory"),
        "{}",
        run.describe()
    );

    let file = old.join("plain.txt");
    std::fs::write(&file, "x").unwrap();
    let run = set_dir(&host, &old, &file);
    assert!(!run.ok(), "a file is refused: {}", run.describe());

    let run = koto_in(&host, &old, &["session", "update", NAME]);
    assert_eq!(
        run.code,
        Some(2),
        "no change given is a usage error: {}",
        run.describe()
    );

    assert_eq!(host.state_lines(NAME), lines, "nothing was written");
}

/// A refreshed command environment goes up with the header, so the next
/// pull doesn't put the old record back.
#[test]
fn a_refreshed_environment_reaches_the_session_s_copy_in_the_bucket() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let ws = host.ws.clone();
    init_in(&host, root.path(), &ws);
    let key = state_key(&ws);

    let path = "/opt/refreshed/bin:/usr/bin:/bin";
    let output = host
        .cmd()
        .current_dir(&ws)
        .env("PATH", path)
        .args(["session", "update", NAME, "--refresh-environment"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        remote_header(&s3, &key)["command_environment"]["path"],
        path
    );
    assert_eq!(events_of(&host, "environment_refreshed").len(), 1);

    // A read pulls the bucket's copy; the record stays the refreshed one.
    let run = koto_in(&host, &ws, &["status", NAME]);
    assert!(run.ok(), "{}", run.describe());
    let header: serde_json::Value = serde_json::from_str(&host.state_lines(NAME)[0]).unwrap();
    assert_eq!(header["command_environment"]["path"], path);
}

/// `koto session rebind` is gone.
#[test]
fn session_rebind_no_longer_exists() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let run = koto_in(
        &host,
        &host.ws,
        &["session", "rebind", NAME, "--to", s(&host.ws)],
    );
    assert_eq!(run.code, Some(2), "{}", run.describe());
    assert!(
        run.stderr.contains("unrecognized subcommand"),
        "{}",
        run.describe()
    );
}

/// Hold a shared `flock` on `path`, as a tick in progress does, until the
/// returned file is dropped.
fn hold_shared(path: &Path) -> std::fs::File {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) }, 0);
    file
}

/// The change waits for a tick in progress, within the bound a tick waits
/// for another, and past it refuses `concurrent_access` with nothing
/// written; once the tick ends the same update goes through.
#[test]
fn a_directory_change_waits_for_a_tick_in_progress() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);
    let lines = host.state_lines(NAME);

    let tick = hold_shared(&host.session_dir(NAME).join("tick.lock"));
    let output = host
        .cmd()
        .current_dir(&new)
        .env("KOTO_TEST_TICK_WAIT_MS", "200")
        .args(["session", "update", NAME, "--execution-dir", s(&new)])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["error"]["code"], "concurrent_access", "{json}");
    assert_eq!(host.state_lines(NAME), lines, "nothing was written");

    drop(tick);
    let run = set_dir(&host, &new, &new);
    assert!(run.ok(), "update once the tick ended: {}", run.describe());
    assert_eq!(host.header(NAME)["execution_dir"], s(&new));
}
