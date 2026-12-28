//! Context reads on the cloud backend, end to end against the in-process
//! S3-compatible endpoint (`tests/support/fake_s3.rs`): which of two
//! differing copies of a key a read keeps, and what a read pushes to the
//! session's home.

#![cfg(unix)]

#[path = "support/decider_stub.rs"]
mod decider_stub;
#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/migration_carrier.rs"]
mod migration_carrier;

use std::path::Path;

use fake_s3::FakeS3;
use migration_carrier::{prefix_of, Cloud, Host, Run};

const BUCKET: &str = "koto-context-read";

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

/// `koto context add <name> <key> --from-file` as `host` from `dir`.
fn add_in(host: &Host, dir: &Path, name: &str, key: &str, content: &str) -> Run {
    let file = dir.join("value.txt");
    std::fs::write(&file, content).unwrap();
    koto_in(
        host,
        dir,
        &[
            "context",
            "add",
            name,
            key,
            "--from-file",
            file.to_str().unwrap(),
        ],
    )
}

/// The `context_added` events naming `key` with writer `sync`, from the
/// state log and the host-local read spool.
fn sync_writes(host: &Host, name: &str, key: &str) -> Vec<String> {
    let spool = std::fs::read_to_string(host.session_dir(name).join("context-reads.jsonl"))
        .unwrap_or_default();
    host.state_lines(name)
        .into_iter()
        .chain(spool.lines().map(str::to_string))
        .filter(|line| {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
                return false;
            };
            event["type"] == "context_added"
                && event["payload"]["key"] == key
                && event["payload"]["writer"] == "sync"
        })
        .collect()
}

/// A cloud host on `s3` laid out under `root`, and a sibling checkout
/// directory carrying the same project config.
fn host_and_sibling(s3: &FakeS3, root: &Path) -> (Host, std::path::PathBuf) {
    let host = Host::new(
        root,
        "host",
        &Cloud {
            endpoint: s3.endpoint(),
            bucket: s3.bucket().to_string(),
            region: "us-east-1".to_string(),
            path_style: true,
            credentials: Some(("test-access-key".to_string(), "test-secret-key".to_string())),
        },
    );
    let sibling = root.join("host").join("moved");
    std::fs::create_dir_all(sibling.join(".koto")).unwrap();
    std::fs::copy(
        host.ws.join(".koto").join("config.toml"),
        sibling.join(".koto").join("config.toml"),
    )
    .unwrap();
    let sibling = std::fs::canonicalize(&sibling).unwrap();
    migration_carrier::project_trust::trust(&host.home.join(".koto"), &sibling);
    (host, sibling)
}

/// A key whose bucket copy really is newer than this host's (another host
/// wrote it after this host last synced) is still pulled, and the pull is
/// logged as a `sync` write.
#[test]
fn a_read_still_pulls_a_key_the_bucket_holds_a_newer_copy_of() {
    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let (host, _) = host_and_sibling(&s3, root.path());
    let ws = host.ws.clone();
    let template = root.path().join("marker.md");
    std::fs::write(&template, MARKER_TEMPLATE).unwrap();

    let name = "wf";
    let key = "record/run";
    let run = koto_in(
        &host,
        &ws,
        &["init", name, "--template", template.to_str().unwrap()],
    );
    assert!(run.ok(), "init: {}", run.describe());
    let run = add_in(&host, &ws, name, key, "mine");
    assert!(run.ok(), "add: {}", run.describe());

    // Another host's later write of the key.
    let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
    let theirs = b"theirs";
    s3.put(&format!("{ctx}{key}"), theirs);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&s3.object(&format!("{ctx}manifest.json")).unwrap()).unwrap();
    manifest["keys"][key] = serde_json::json!({
        "created_at": "2999-01-01T00:00:00.000Z",
        "size": theirs.len(),
        "hash": migration_carrier::sha256_hex(theirs),
        "writer": "agent",
    });
    s3.put(
        &format!("{ctx}manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );

    let run = koto_in(&host, &ws, &["context", "get", name, key]);
    assert!(run.ok(), "context get: {}", run.describe());
    assert_eq!(run.stdout, "theirs", "{}", run.describe());
    assert_eq!(sync_writes(&host, name, key).len(), 1);
}

/// `poll`'s gate script reads `note` as often as the file `count` says, next
/// to a context gate koto reads itself; then it waits for evidence.
const POLL_TEMPLATE: &str = r#"---
name: poll
version: "1.0"
initial_state: poll
states:
  poll:
    accepts:
      go: {type: enum, required: true, values: [move]}
    gates:
      script:
        type: command
        timeout: 60
        command: "i=0; while [ $i -lt $(cat count) ]; do KOTO context get wf note >/dev/null || exit 1; i=$((i+1)); done"
      has_note:
        type: context-exists
        key: note
    transitions:
      - target: done
        when: {go: move}
  done:
    terminal: true
---

## poll

Poll.

## done

Done.
"#;

/// The reads a tick's own script makes add nothing to the session's log or
/// to its copy in the bucket, however many there are (koto#1240): they are in
/// this host's read spool. The gate's own read stays in both.
#[test]
fn a_ticks_own_script_reads_stay_out_of_the_log_and_the_bucket() {
    let types_after = |rounds: usize| -> Vec<String> {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        // A gate's command isn't given the credentials in koto's environment,
        // so the reads its script makes take them from the user's config.
        for (name, value) in [
            ("access_key", "test-access-key"),
            ("secret_key", "test-secret-key"),
        ] {
            let name = format!("session.cloud.{name}");
            let run = koto_in(&host, &ws, &["config", "set", "--user", &name, value]);
            assert!(run.ok(), "config set: {}", run.describe());
        }
        let template = root.path().join("poll.md");
        let koto = koto_command::koto_bin();
        std::fs::write(
            &template,
            POLL_TEMPLATE.replace("KOTO", koto.to_str().unwrap()),
        )
        .unwrap();
        let run = koto_in(
            &host,
            &ws,
            &["init", "wf", "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = add_in(&host, &ws, "wf", "note", "a value");
        assert!(run.ok(), "add: {}", run.describe());
        std::fs::write(ws.join("count"), rounds.to_string()).unwrap();
        for _ in 0..2 {
            koto_in(&host, &ws, &["next", "wf", "--no-cleanup"]);
        }

        let log = host.state_lines("wf");
        let key = format!("{}/wf/koto-wf.state.jsonl", prefix_of(&ws));
        let bucket = String::from_utf8(s3.object(&key).expect("the log is pushed")).unwrap();
        assert_eq!(bucket.lines().collect::<Vec<_>>(), log);
        let events: Vec<serde_json::Value> = log[1..]
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let readers: Vec<&str> = events
            .iter()
            .filter(|e| e["type"] == "context_read")
            .map(|e| e["payload"]["reader"].as_str().unwrap())
            .collect();
        assert_eq!(readers, ["gate", "gate"], "{log:?}");
        let spool =
            std::fs::read_to_string(host.session_dir("wf").join("context-reads.jsonl")).unwrap();
        assert_eq!(spool.lines().count(), 2 * rounds);
        assert!(s3.keys().iter().all(|k| !k.contains("context-reads")));
        events
            .iter()
            .map(|e| e["type"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(types_after(1), types_after(8));
}

/// `ask` stops at an experimental question about `notes`, which `gather`'s
/// gate checks because koto refuses an input that no gate does.
const TRIAL_TEMPLATE: &str = r#"---
name: trial
version: "1.0"
initial_state: ask
states:
  ask:
    accepts:
      ready:
        type: boolean
        required: true
        description: Is it ready?
        decider:
          stability: experimental
          answers:
            true: {description: "Yes."}
            false: {description: "No."}
          inputs:
            - {context: notes, label: notes}
    transitions:
      - target: done
        when: {ready: true}
      - target: gather
        when: {ready: false}
  gather:
    gates:
      has_notes: {type: context-exists, key: notes}
    transitions:
      - target: ask
        when: {gates.has_notes.exists: true}
  done:
    terminal: true
---

## ask

Say whether it is ready.

## gather

Gather the notes.

## done

Done.
"#;

/// The question's input is a key that only the bucket has. A trial doesn't
/// wait for the bucket, so it leaves the key there and says it has no input.
#[test]
fn a_trial_reads_context_from_this_machine_only() {
    // The response, the consultations in the log and the bucket's requests.
    let run = |setting: &str, written: bool| {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let template = root.path().join("trial.md");
        std::fs::write(&template, TRIAL_TEMPLATE).unwrap();
        let template = template.to_str().unwrap();
        let init = koto_in(&host, &ws, &["init", "wf", "--template", template]);
        assert!(init.ok(), "init: {}", init.describe());
        let add = add_in(&host, &ws, "wf", "other", "a value");
        assert!(add.ok(), "add: {}", add.describe());

        let prefix = prefix_of(&ws);
        let manifest_key = format!("{prefix}/wf/ctx/manifest.json");
        let notes = b"notes from another host";
        s3.put(&format!("{prefix}/wf/ctx/notes"), notes);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&s3.object(&manifest_key).unwrap()).unwrap();
        manifest["keys"]["notes"] = serde_json::json!({
            "created_at": "2999-01-01T00:00:00.000Z",
            "size": notes.len(),
            "hash": migration_carrier::sha256_hex(notes),
            "writer": "agent",
        });
        s3.put(&manifest_key, &serde_json::to_vec(&manifest).unwrap());
        s3.clear_requests();

        let stub = decider_stub::DeciderStub::start();
        let mut cmd = host.cmd();
        cmd.env("KOTO_CLASSIFIER_STABILITY", setting)
            .env_remove("KOTO_DECIDER")
            .env("KOTO_DECIDER_API_KEY", "a-key")
            .env("KOTO_DECIDER_ENDPOINT", stub.url())
            .env("KOTO_TEST_TRIAL_LIMIT_MS", "60000");
        if written {
            cmd.env("KOTO_TEST_HELD_RECORDS", "append");
        }
        let out = cmd.args(["next", "wf", "--no-cleanup"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let response: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(response["state"], "ask", "{response}");
        assert_eq!(stub.request_count(), 0, "{setting}");

        let requests: Vec<String> = s3
            .requests()
            .iter()
            .map(|r| {
                let list = r.list_prefix.as_deref().unwrap_or_default();
                format!("{} {}{list}", r.method, r.key).replace(&prefix, "")
            })
            .collect();
        assert!(!requests.is_empty(), "the session is in the bucket");
        let named = requests.iter().find(|r| r.ends_with("/notes"));
        assert_eq!(named, None, "{setting}");
        let consulted: Vec<serde_json::Value> = host
            .state_lines("wf")
            .iter()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .filter(|e| e["type"] == "decider_consulted")
            .map(|e| e["payload"].clone())
            .collect();
        (response, consulted, requests)
    };

    let (expected, none, _) = run("stable", true);
    assert!(none.is_empty(), "{none:?}");
    let (response, consulted, _) = run("experimental", true);
    assert_eq!(response, expected);
    assert_eq!(consulted.len(), 1, "{consulted:?}");
    assert_eq!(consulted[0]["outcome"], "input_unavailable");
    assert_eq!(consulted[0]["reason"], "unset");
    assert_eq!(consulted[0]["input_label"], "notes");

    let (_, _, expected) = run("stable", false);
    let (_, dropped, requests) = run("experimental", false);
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(requests, expected);
}

/// koto#524: which of two differing copies of a key a read keeps, and what
/// a read pushes to the home.
mod context_carry {
    use super::*;

    /// The bucket's manifest under the context prefix `ctx`, or `Null` when
    /// it has none.
    fn bucket_manifest(s3: &FakeS3, ctx: &str) -> serde_json::Value {
        s3.object(&format!("{ctx}manifest.json"))
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .unwrap_or(serde_json::Value::Null)
    }

    /// Rewrite the bucket's manifest under `ctx` with `edit`.
    fn edit_bucket_manifest(s3: &FakeS3, ctx: &str, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut manifest = bucket_manifest(s3, ctx);
        edit(&mut manifest);
        s3.put(
            &format!("{ctx}manifest.json"),
            &serde_json::to_vec(&manifest).unwrap(),
        );
    }

    /// Rewrite `host`'s local manifest of `name` with `edit`.
    fn edit_local_manifest(host: &Host, name: &str, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = host.session_dir(name).join("ctx").join("manifest.json");
        let mut manifest = host.manifest(name);
        edit(&mut manifest);
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    /// The stderr lines that report a kept copy of `key`.
    fn kept_lines(run: &Run, key: &str) -> Vec<String> {
        run.stderr
            .lines()
            .filter(|l| l.contains("kept this host's copy") && l.contains(&format!("'{key}'")))
            .map(str::to_string)
            .collect()
    }

    /// koto#524: a read of a key the home's manifest didn't list left the home
    /// without it until the key was next written, so another host reading the
    /// session there didn't see it. Here the key's own push failed when it was
    /// written; the read pushes it, as a read of a kept newer key does.
    #[test]
    fn a_read_pushes_a_key_the_homes_manifest_lacks() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let template = root.path().join("marker.md");
        std::fs::write(&template, MARKER_TEMPLATE).unwrap();
        let name = "wf";
        let key = "record/run";
        let run = koto_in(
            &host,
            &ws,
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = add_in(&host, &ws, name, "record/other", "other");
        assert!(run.ok(), "add other: {}", run.describe());

        let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
        s3.fail("PUT", &format!("{ctx}{key}"), 500);
        let run = add_in(&host, &ws, name, key, "mine");
        assert!(
            run.code == Some(3) && run.stdout.contains(key),
            "add: {}",
            run.describe()
        );
        assert!(
            bucket_manifest(&s3, &ctx)["keys"][key].is_null(),
            "the failed push must leave the key out of the home's manifest"
        );
        s3.clear_faults();

        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(run.ok(), "context get: {}", run.describe());
        assert_eq!(run.stdout, "mine", "{}", run.describe());
        assert_eq!(
            s3.object(&format!("{ctx}{key}")).as_deref(),
            Some(&b"mine"[..]),
            "a read of a key the home lacks must push it there: {}",
            run.describe()
        );
        assert_eq!(
            bucket_manifest(&s3, &ctx)["keys"][key]["hash"],
            host.manifest(name)["keys"][key]["hash"],
            "the home's manifest must name the pushed copy"
        );
    }

    /// `koto session origin` reads link bodies without the push `context
    /// get` makes: a dispatched-by link the home's manifest lacks stays out
    /// of the bucket after the verb read it.
    #[test]
    fn session_origin_never_pushes_a_link_the_home_lacks() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let template = root.path().join("marker.md");
        std::fs::write(&template, MARKER_TEMPLATE).unwrap();
        let name = "wf";
        let run = koto_in(
            &host,
            &ws,
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = koto_in(
            &host,
            &ws,
            &["session", "link", name, "--dispatched-by", "zeta"],
        );
        assert!(run.ok(), "link zeta: {}", run.describe());

        // Two links, so the verb reads their bodies to choose; the second's
        // push fails, so only this host holds it.
        let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
        let key = "koto/links/dispatched-by/alpha";
        s3.fail("PUT", &format!("{ctx}{key}"), 500);
        let _ = koto_in(
            &host,
            &ws,
            &["session", "link", name, "--dispatched-by", "alpha"],
        );
        s3.clear_faults();
        assert!(
            bucket_manifest(&s3, &ctx)["keys"][key].is_null(),
            "the failed push must leave the link out of the home's manifest"
        );
        assert!(host.manifest(name)["keys"][key].is_object());

        let run = koto_in(&host, &ws, &["session", "origin", name]);
        assert!(run.ok(), "session origin: {}", run.describe());
        let got: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap();
        assert_eq!(got["origin"]["state"], "dispatched", "{}", run.describe());
        assert_eq!(got["origin"]["dispatcher_kind"], "workflow");
        assert_eq!(
            s3.object(&format!("{ctx}{key}")),
            None,
            "{}",
            run.describe()
        );
        assert!(
            bucket_manifest(&s3, &ctx)["keys"][key].is_null(),
            "the verb must not push the link: {}",
            run.describe()
        );
    }

    /// A key removed from the home after this host last synced it isn't pushed
    /// back by a read: the home lacks it because another host removed it.
    #[test]
    fn a_read_leaves_out_a_key_removed_from_the_home_since_this_host_synced_it() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let template = root.path().join("marker.md");
        std::fs::write(&template, MARKER_TEMPLATE).unwrap();
        let name = "wf";
        let key = "record/run";
        let run = koto_in(
            &host,
            &ws,
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = add_in(&host, &ws, name, key, "mine");
        assert!(run.ok(), "add: {}", run.describe());
        let run = add_in(&host, &ws, name, "record/other", "other");
        assert!(run.ok(), "add other: {}", run.describe());

        // Another host's removal of the key.
        let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
        s3.remove(&format!("{ctx}{key}"));
        edit_bucket_manifest(&s3, &ctx, |m| {
            m["keys"].as_object_mut().unwrap().remove(key);
        });

        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(run.ok(), "context get: {}", run.describe());
        assert!(
            s3.object(&format!("{ctx}{key}")).is_none(),
            "a read must not put back a key removed from the home: {}",
            run.describe()
        );
        assert!(bucket_manifest(&s3, &ctx)["keys"][key].is_null());
    }

    /// A session whose local copy of `key` was written after its last push
    /// failed: the bucket holds `synced`, this host `local`.
    fn kept_key_session(s3: &FakeS3, host: &Host, root: &Path, name: &str, key: &str) -> String {
        let ws = host.ws.clone();
        let template = root.join("marker.md");
        std::fs::write(&template, MARKER_TEMPLATE).unwrap();
        let run = koto_in(
            host,
            &ws,
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = add_in(host, &ws, name, key, "synced");
        assert!(run.ok(), "add synced: {}", run.describe());
        let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
        std::thread::sleep(std::time::Duration::from_millis(20));
        s3.fail("PUT", &format!("{ctx}{key}"), 500);
        let run = add_in(host, &ws, name, key, "local");
        assert!(
            run.code == Some(3) && run.stdout.contains(key),
            "add local: {}",
            run.describe()
        );
        s3.clear_faults();
        assert_eq!(
            s3.object(&format!("{ctx}{key}")).as_deref(),
            Some(&b"synced"[..])
        );
        ctx
    }

    /// koto#524: the kept-key warning said this host's copy "is pushed over"
    /// the bucket's and only then pushed it, so a push that failed was still
    /// reported as done. The message now follows the push and says what
    /// happened.
    #[test]
    fn the_kept_key_message_follows_the_push_and_says_whether_it_went_up() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let name = "wf";
        let key = "record/run";
        let ctx = kept_key_session(&s3, &host, root.path(), name, key);

        // The bucket is unreachable for the push.
        s3.fail("PUT", &format!("{ctx}{key}"), 500);
        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(run.ok(), "context get: {}", run.describe());
        assert_eq!(run.stdout, "local", "{}", run.describe());
        let lines = kept_lines(&run, key);
        assert!(
            lines.len() == 1 && lines[0].contains("failed") && !lines[0].contains("pushed over"),
            "a kept copy whose push failed must be reported as failed, not as pushed: {}",
            run.describe()
        );
        assert_eq!(
            s3.object(&format!("{ctx}{key}")).as_deref(),
            Some(&b"synced"[..])
        );

        // The bucket answers again: the push goes up and the message says so.
        s3.clear_faults();
        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(run.ok(), "context get: {}", run.describe());
        assert_eq!(run.stdout, "local", "{}", run.describe());
        let lines = kept_lines(&run, key);
        assert!(
            lines.len() == 1 && lines[0].contains("pushed") && !lines[0].contains("failed"),
            "a kept copy that went up must be reported as pushed: {}",
            run.describe()
        );
        assert_eq!(
            s3.object(&format!("{ctx}{key}")).as_deref(),
            Some(&b"local"[..])
        );
    }

    /// A kept copy whose push the version check refuses is reported as failed,
    /// and the read fails with the conflict, as it did.
    #[test]
    fn a_kept_key_push_refused_as_a_version_conflict_is_reported_as_failed() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let name = "wf";
        let key = "record/run";
        kept_key_session(&s3, &host, root.path(), name, key);

        // This host has unpushed writes, and another host pushed past the base
        // both started from.
        let path = host.session_dir(name).join("version.json");
        let mut local: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let base = local["last_sync_base"].as_u64().unwrap();
        local["version"] = serde_json::json!(base + 1);
        std::fs::write(&path, serde_json::to_vec(&local).unwrap()).unwrap();
        s3.put(
            &format!("{}/{name}/version.json", prefix_of(&ws)),
            &serde_json::to_vec(&serde_json::json!({
                "version": base + 5,
                "last_sync_base": base + 5,
                "machine_id": "other-host",
            }))
            .unwrap(),
        );

        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(
            !run.ok(),
            "the conflict must fail the read: {}",
            run.describe()
        );
        let lines = kept_lines(&run, key);
        assert!(
            lines.len() == 1 && lines[0].contains("failed") && !lines[0].contains("pushed over"),
            "a kept copy whose push the version check refused must be reported as failed: {}",
            run.describe()
        );
    }

    /// koto#524: which copy of a key is newer came from the manifests'
    /// `created_at`, stamped by each writer's own clock. A host whose clock ran
    /// ahead kept its own copy over a later write from a host whose clock was
    /// right, and pushed it over that write. This host's clock is set far
    /// ahead in its stamps; the other host's later write still comes down.
    #[test]
    fn a_later_write_from_a_host_whose_clock_is_behind_still_comes_down() {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let (host, _) = host_and_sibling(&s3, root.path());
        let ws = host.ws.clone();
        let template = root.path().join("marker.md");
        std::fs::write(&template, MARKER_TEMPLATE).unwrap();
        let name = "wf";
        let key = "record/run";
        let run = koto_in(
            &host,
            &ws,
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert!(run.ok(), "init: {}", run.describe());
        let run = add_in(&host, &ws, name, key, "mine");
        assert!(run.ok(), "add: {}", run.describe());

        // This host's clock runs years ahead: its write carries that stamp, here
        // and in the bucket.
        let ahead = "2999-01-01T00:00:00.000Z";
        edit_local_manifest(&host, name, |m| {
            m["keys"][key]["created_at"] = serde_json::json!(ahead);
        });
        let ctx = format!("{}/{name}/ctx/", prefix_of(&ws));
        edit_bucket_manifest(&s3, &ctx, |m| {
            m["keys"][key]["created_at"] = serde_json::json!(ahead);
        });

        // Another host, whose clock is right, read that write and wrote the
        // key after it.
        let theirs = b"theirs";
        s3.put(&format!("{ctx}{key}"), theirs);
        edit_bucket_manifest(&s3, &ctx, |m| {
            m["keys"][key] = serde_json::json!({
                "created_at": "2030-01-01T00:00:00.000Z",
                "size": theirs.len(),
                "hash": migration_carrier::sha256_hex(theirs),
                "writer": "agent",
            });
        });

        let run = koto_in(&host, &ws, &["context", "get", name, key]);
        assert!(run.ok(), "context get: {}", run.describe());
        assert_eq!(
            run.stdout,
            "theirs",
            "the later write must win whatever the hosts' clocks say: {}",
            run.describe()
        );
        assert_eq!(
            s3.object(&format!("{ctx}{key}")).as_deref(),
            Some(&theirs[..]),
            "this host's older copy must not be pushed over the later write"
        );
        assert!(kept_lines(&run, key).is_empty(), "{}", run.describe());
    }
}
