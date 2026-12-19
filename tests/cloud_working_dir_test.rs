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

/// The key of `NAME`'s home pointer under `dir`'s prefix.
fn pointer_key(dir: &Path) -> String {
    format!("{}/{NAME}/koto/home", prefix_of(dir))
}

/// A cloud host on `s3` laid out under `root`.
fn cloud_host(s3: &FakeS3, root: &Path) -> Host {
    cloud_host_named(s3, root, "host")
}

/// A cloud host on `s3` laid out under `root/<label>`, with its own `HOME`
/// and so its own local copies: a second machine on the same bucket.
fn cloud_host_named(s3: &FakeS3, root: &Path, label: &str) -> Host {
    Host::new(
        root,
        label,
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
    // the session's own prefix; under the other directory's there is only
    // the home pointer.
    let keys_after: BTreeSet<String> = s3.keys().into_iter().collect();
    assert!(
        keys_before.is_subset(&keys_after),
        "{keys_before:?} -> {keys_after:?}"
    );
    let home = format!("{}/{NAME}/", prefix_of(&old));
    let new_prefix = format!("{}/", prefix_of(&new));
    let added: Vec<&String> = keys_after.difference(&keys_before).collect();
    assert!(
        added
            .iter()
            .all(|k| k.starts_with(&home) || **k == pointer_key(&new)),
        "every added key is under the session's home, or is the pointer: {added:?}"
    );
    let under_new: Vec<&String> = keys_after
        .iter()
        .filter(|k| k.starts_with(&new_prefix))
        .collect();
    assert_eq!(under_new, vec![&pointer_key(&new)], "{keys_after:?}");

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
    let under_new: Vec<String> = s3
        .keys()
        .into_iter()
        .filter(|k| k.starts_with(&new_prefix))
        .collect();
    assert_eq!(under_new, vec![pointer_key(&new)], "only the pointer");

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

/// `koto session rebind NAME --to DIR` as `host`, run from `dir`.
fn rebind(host: &Host, dir: &Path) -> Run {
    koto_in(host, dir, &["session", "rebind", NAME, "--to", s(dir)])
}

/// The deprecated `koto session rebind` away and back: the old command's
/// stdout, exit codes and event, with the update's effect on the bucket. The
/// session stays under its own prefix and only the home pointer appears
/// under the other directory's.
#[test]
fn the_rebind_alias_moves_a_session_away_and_back() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);
    let id = host.header(NAME)["session_id"].clone();

    for (from, to) in [(&old, &new), (&new, &old)] {
        let run = rebind(&host, to);
        assert!(run.ok(), "{}", run.describe());
        let printed: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
        assert_eq!(
            printed,
            serde_json::json!({"name": NAME, "rebound": true, "from": s(from), "to": s(to)})
        );
        assert_eq!(
            run.stderr.matches("deprecated").count(),
            1,
            "{}",
            run.describe()
        );
        let remote = remote_header(&s3, &state_key(&old));
        assert_eq!(remote["execution_dir"], s(to));
        assert_eq!(remote["session_id"], id);
        assert_eq!(remote["origin"]["anchor"], s(&old));
    }
    assert_eq!(keys_under(&s3, &new), [pointer_key(&new)]);

    let moves = events_of(&host, "execution_anchor_rebound");
    let payloads: Vec<&serde_json::Value> = moves.iter().map(|e| &e["payload"]).collect();
    assert_eq!(
        payloads,
        [
            &serde_json::json!({"from": s(&old), "to": s(&new)}),
            &serde_json::json!({"from": s(&new), "to": s(&old)}),
        ]
    );
    assert!(events_of(&host, "execution_dir_changed").is_empty());

    let lines = host.state_lines(NAME);
    let run = rebind(&host, &old);
    assert!(run.ok(), "{}", run.describe());
    assert_eq!(run.json["rebound"], false, "{}", run.describe());

    for args in [
        ["session", "rebind", "nope", "--to", s(&new)],
        ["session", "rebind", NAME, "--to", "/no/such/dir"],
    ] {
        let run = koto_in(&host, &old, &args);
        assert_eq!(run.code, Some(1), "{}", run.describe());
        assert!(run.stdout.is_empty(), "{}", run.describe());
    }
    assert_eq!(host.state_lines(NAME), lines, "nothing was written");
    tick_in(&host, &old);
}

/// The alias refuses a session koto can't locate as the update does, with
/// its own name in the refusal.
#[test]
fn the_rebind_alias_refuses_an_unlocated_session_as_the_update_does() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);
    let key = state_key(&old);
    drop_recorded_prefix(&host, &s3, &key);
    s3.remove(&key);
    let lines = host.state_lines(NAME);

    let update = set_dir(&host, &new, &new);
    let alias = rebind(&host, &new);
    assert_eq!(update.code, Some(2), "{}", update.describe());
    assert_eq!(alias.code, Some(2), "{}", alias.describe());
    assert_eq!(update.json["command"], "session update");
    assert_eq!(alias.json["command"], "session rebind");
    assert_eq!(alias.json["error"], update.json["error"]);
    assert_eq!(host.state_lines(NAME), lines, "nothing was written");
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

/// Host 1 creates the session in its workspace and sets it to run in `new`;
/// host 2, a second machine on the same bucket with no copy of the session,
/// trusts `new` too. Returns host 2 and the session id.
fn moved_with_a_second_host(
    s3: &FakeS3,
    root: &Path,
    host: &Host,
    new: &Path,
) -> (Host, serde_json::Value) {
    init_in(host, root, &host.ws);
    let id = host.header(NAME)["session_id"].clone();
    let run = set_dir(host, new, new);
    assert!(run.ok(), "update: {}", run.describe());
    let other = cloud_host_named(s3, root, "other");
    migration_carrier::project_trust::trust(&other.home.join(".koto"), new);
    (other, id)
}

/// The keys under `dir`'s prefix.
fn keys_under(s3: &FakeS3, dir: &Path) -> Vec<String> {
    let prefix = format!("{}/", prefix_of(dir));
    s3.keys()
        .into_iter()
        .filter(|k| k.starts_with(&prefix))
        .collect()
}

/// A directory change writes a pointer under the new directory's prefix
/// naming the session's home and id, and lists the prefix in the header. A
/// second host with no copy of the session, running from a directory with
/// that prefix, then reads and writes the session by name through it: its
/// one copy, under the prefix it was created under.
#[test]
fn a_second_host_opens_a_moved_session_by_name_from_its_new_directory() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    let (other, id) = moved_with_a_second_host(&s3, root.path(), &host, &new);

    let pointer: serde_json::Value =
        serde_json::from_slice(&s3.object(&pointer_key(&new)).expect("the pointer")).unwrap();
    assert_eq!(pointer["home"], prefix_of(&old).as_str());
    assert_eq!(pointer["session_id"], id);
    assert_eq!(
        remote_header(&s3, &state_key(&old))["origin"]["pointers"],
        serde_json::json!([prefix_of(&new)]),
        "the header lists the pointer's prefix"
    );

    let file = new.join("value.txt");
    std::fs::write(&file, "notes").unwrap();
    let run = koto_in(
        &host,
        &new,
        &["context", "add", NAME, "notes.md", "--from-file", s(&file)],
    );
    assert!(run.ok(), "{}", run.describe());

    let run = koto_in(&other, &new, &["status", NAME]);
    assert!(run.ok(), "status on the second host: {}", run.describe());
    assert!(run.json["error"].is_null(), "{}", run.describe());
    let run = koto_in(&other, &new, &["context", "get", NAME, "notes.md"]);
    assert!(
        run.ok(),
        "context get on the second host: {}",
        run.describe()
    );
    assert!(run.stdout.contains("notes"), "{}", run.describe());

    // A write from there lands in the session's one copy.
    let more = new.join("more.txt");
    std::fs::write(&more, "more").unwrap();
    let run = koto_in(
        &other,
        &new,
        &["context", "add", NAME, "more.md", "--from-file", s(&more)],
    );
    assert!(
        run.ok(),
        "context add on the second host: {}",
        run.describe()
    );
    let run = koto_in(&host, &old, &["context", "get", NAME, "more.md"]);
    assert!(run.ok(), "{}", run.describe());
    assert!(run.stdout.contains("more"), "{}", run.describe());
    assert_eq!(keys_under(&s3, &new), vec![pointer_key(&new)]);
    assert_eq!(other.header(NAME)["session_id"], id);

    // `--workspace` follows the same pointer, from anywhere.
    let third = cloud_host_named(&s3, root.path(), "third");
    let run = koto_in(&third, &third.ws, &["--workspace", s(&new), "status", NAME]);
    assert!(run.ok(), "--workspace status: {}", run.describe());
    assert!(run.json["error"].is_null(), "{}", run.describe());

    // A directory with neither prefix still doesn't find it.
    let run = koto_in(&third, &third.ws, &["status", NAME]);
    assert!(!run.ok(), "{}", run.describe());
    assert!(
        run.stdout.contains("no_local_copy") || run.stderr.contains("no_local_copy"),
        "{}",
        run.describe()
    );
}

/// A pointer naming another session id than the copy at the home it names
/// is refused, and nothing is read or written through it.
#[test]
fn a_pointer_whose_session_id_does_not_match_is_refused() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    let (other, _) = moved_with_a_second_host(&s3, root.path(), &host, &new);
    let forged = serde_json::json!({ "home": prefix_of(&old), "session_id": "someone-else" });
    s3.put(&pointer_key(&new), forged.to_string().as_bytes());
    let keys = s3.keys();

    let run = koto_in(&other, &new, &["status", NAME]);
    assert!(!run.ok(), "{}", run.describe());
    let out = format!("{}{}", run.stdout, run.stderr);
    assert!(out.contains("session_unlocated"), "{}", run.describe());
    assert!(out.contains("pointer_mismatch"), "{}", run.describe());
    assert!(!other.state_path(NAME).exists(), "nothing was pulled");
    assert_eq!(s3.keys(), keys, "nothing was written");
}

/// A session created under the new directory's prefix with the same name is
/// that directory's own: the pointer doesn't stand in for it, and the moved
/// session's copy is left alone.
#[test]
fn a_same_named_session_in_the_new_directory_is_not_mistaken_for_the_moved_one() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    let (other, id) = moved_with_a_second_host(&s3, root.path(), &host, &new);
    let moved = s3.object(&state_key(&old)).unwrap();

    init_in(&other, root.path(), &new);
    let own = other.header(NAME)["session_id"].clone();
    assert_ne!(own, id, "a new session, with its own id");

    let reader = cloud_host_named(&s3, root.path(), "reader");
    migration_carrier::project_trust::trust(&reader.home.join(".koto"), &new);
    let run = koto_in(&reader, &new, &["status", NAME]);
    assert!(run.ok(), "{}", run.describe());
    assert_eq!(
        reader.header(NAME)["session_id"],
        own,
        "the directory's own session is read"
    );
    assert_eq!(s3.object(&state_key(&old)).unwrap(), moved);
}

/// Removing the session removes the pointer under every prefix its header
/// lists.
#[test]
fn cleanup_removes_the_session_s_pointers() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    let later = sibling(&host, root.path(), "later");
    init_in(&host, root.path(), &old);
    assert!(set_dir(&host, &new, &new).ok());
    assert!(set_dir(&host, &later, &later).ok());
    assert!(s3.object(&pointer_key(&new)).is_some());
    assert!(s3.object(&pointer_key(&later)).is_some());

    let run = koto_in(&host, &old, &["session", "cleanup", NAME]);
    assert!(run.ok(), "cleanup: {}", run.describe());
    assert!(keys_under(&s3, &new).is_empty(), "{:?}", s3.keys());
    assert!(keys_under(&s3, &later).is_empty(), "{:?}", s3.keys());
}

/// On the cloud backend a child carried by `--children` gets its own home
/// pointer under the new directory's prefix, so a second host finds it by
/// name there too.
#[test]
fn a_carried_child_gets_its_own_home_pointer() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = cloud_host(&s3, root.path());
    let old = host.ws.clone();
    let new = sibling(&host, root.path(), "new");
    init_in(&host, root.path(), &old);
    let template = root.path().join("marker.md");
    let run = koto_in(
        &host,
        &old,
        &["init", "kid", "--template", s(&template), "--parent", NAME],
    );
    assert!(run.ok(), "child init: {}", run.describe());

    let run = koto_in(
        &host,
        &new,
        &[
            "session",
            "update",
            NAME,
            "--execution-dir",
            s(&new),
            "--children",
        ],
    );
    assert!(run.ok(), "{}", run.describe());
    assert_eq!(run.json["execution_dir"]["children"][0]["name"], "kid");
    let kid_pointer = format!("{}/kid/koto/home", prefix_of(&new));
    let pointer: serde_json::Value =
        serde_json::from_slice(&s3.object(&kid_pointer).expect("the child's pointer")).unwrap();
    assert_eq!(pointer["home"], prefix_of(&old).as_str());
    assert_eq!(pointer["session_id"], host.header("kid")["session_id"]);

    let other = cloud_host_named(&s3, root.path(), "other");
    migration_carrier::project_trust::trust(&other.home.join(".koto"), &new);
    let run = koto_in(&other, &new, &["status", "kid"]);
    assert!(
        run.ok(),
        "status of the child on a second host: {}",
        run.describe()
    );
}
