//! A successor's start-copy and the writer's late-copy re-check under the
//! cloud backend, through the real binary over the in-process stand-in
//! bucket (`support/fake_s3.rs`): what a tick with no owed mark asks the
//! bucket, what one copy put costs while its receiver carries no supersede
//! marker, and what `koto session needed` answers when the bucket can't say
//! whether the start-copy landed.
//!
//! One host in one workspace: a scratch `HOME`, `KOTO_HOME` and cache, with
//! every inherited `KOTO_*` variable removed before the cloud backend is set
//! on the stand-in, so no command reaches any other bucket or store.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: start-copy-cloud
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

const BUCKET: &str = "koto-start-copy-cloud";

struct Host {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    ws: PathBuf,
    template: PathBuf,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Host {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        for d in ["ws", "home", "koto-home", "cache"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("koto-home/config.toml"),
            "[session]\nbackend = \"cloud\"\n",
        )
        .unwrap();
        let template = root.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let host = Host {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            ws,
            template,
        };
        let out = host.ok(&["session", "dir"]);
        assert_eq!(
            PathBuf::from(out.stdout.trim()),
            host.root.join("koto-home"),
            "the store isn't the scratch one"
        );
        host
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("koto-home").join("sessions")
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(args, &[])
    }

    /// `koto session replace name`, with the floor a development build is
    /// below lowered and put in effect in the bucket.
    fn replace(&self, name: &str) -> Out {
        let floor = "koto-floor.v1.0.1.0";
        if self.s3.object(floor).is_none() {
            self.s3.put(floor, b"{}");
            self.s3.set_last_modified(
                floor,
                std::time::SystemTime::now() - std::time::Duration::from_secs(3600),
            );
        }
        self.run_env(
            &["session", "replace", name],
            &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")],
        )
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.ws)
            .env("HOME", self.root.join("home"))
            .env("KOTO_HOME", self.root.join("koto-home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.args(args).output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(out.code, 0, "koto {args:?}\n{}\n{}", out.stdout, out.stderr);
        out
    }

    fn init(&self, name: &str, by: Option<&str>) {
        let mut args = vec!["init", name, "--template", self.template.to_str().unwrap()];
        if let Some(by) = by {
            args.extend_from_slice(&["--dispatched-by", by]);
        }
        self.ok(&args);
    }

    fn supersede(&self, succ: &str, pred: &str) {
        self.ok(&[
            "init",
            succ,
            "--template",
            self.template.to_str().unwrap(),
            "--continues",
            pred,
            "--supersede",
        ]);
    }

    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient=session:{recipient}");
        let out = self.ok(&[
            "decisions",
            "record",
            raiser,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &q,
            "--subject",
            &t,
            "--subject",
            &r,
            "--by",
            "session",
        ]);
        let body: Value = serde_json::from_str(out.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}", out.stdout));
        body["id"].as_str().unwrap().to_string()
    }

    /// Raise a question in `raiser` naming no recipient, so routing picks
    /// the live owner; the recipient stored on it.
    fn raise_to_owner(&self, raiser: &str, question: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let out = self.ok(&[
            "decisions",
            "record",
            raiser,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &q,
            "--subject",
            &t,
            "--by",
            "session",
        ]);
        let body: Value = serde_json::from_str(out.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}", out.stdout));
        let id = body["id"].as_str().unwrap().to_string();
        let show = self.ok(&["decisions", "show", raiser, &id]);
        let show: Value = serde_json::from_str(show.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}", show.stdout));
        show["decision"]["subject"]["recipient"]
            .as_str()
            .unwrap_or_else(|| panic!("no recipient: {show}"))
            .to_string()
    }

    /// The requests about `session`'s supersede marker: a GET of it or a
    /// listing of its exact key.
    fn asked_about_marker(&self, session: &str) -> Vec<fake_s3::Request> {
        let marker = self.ctx(session, "koto/superseded-by");
        self.s3
            .requests()
            .into_iter()
            .filter(|r| r.key == marker || r.list_prefix.as_deref() == Some(marker.as_str()))
            .collect()
    }

    fn moot(&self, raiser: &str, id: &str) {
        self.ok(&[
            "decisions",
            "moot",
            "--in",
            raiser,
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            raiser,
            id,
        ]);
    }

    fn session_id(&self, name: &str) -> String {
        let state = std::fs::read_to_string(
            self.sessions()
                .join(name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap();
        let header: Value = serde_json::from_str(state.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    /// The bucket key of `session`'s context key `key`.
    fn ctx(&self, session: &str, key: &str) -> String {
        format!("{}/{session}/ctx/{key}", prefix_of(&self.ws))
    }

    /// The requests the stand-in recorded whose key or listing prefix is
    /// under `under`.
    fn asked_under(&self, under: &str) -> Vec<fake_s3::Request> {
        self.s3
            .requests()
            .into_iter()
            .filter(|r| {
                r.key.starts_with(under)
                    || r.list_prefix
                        .as_deref()
                        .is_some_and(|p| p.starts_with(under))
            })
            .collect()
    }
}

fn prefix_of(dir: &Path) -> String {
    let digest = Sha256::digest(dir.to_string_lossy().as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// A tick of a successor with no owed mark reads nothing of its
/// predecessor's reserved area: no listing and no GET under it.
#[test]
fn start_copy_tick_without_a_mark_lists_nothing() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    h.raise("worker", "q1", "coord");
    h.supersede("coord-s2", "coord");
    let owed = h.root.join("koto-home/fleet/owed-start-copy/coord-s2");
    assert!(!owed.exists(), "the start-copy at init left a mark");

    h.s3.clear_requests();
    h.ok(&["next", "coord-s2"]);
    let area = h.ctx("coord", "koto/children/");
    let asked = h.asked_under(&area);
    assert!(asked.is_empty(), "{asked:#?}");
}

/// One copy put into a receiver with no supersede marker costs one request
/// about that marker, and no PUT beyond the copy itself.
///
/// The request is a listing of the marker's exact key, not a GET: rust-s3
/// retries a GET that answers 404 after a one-second sleep, so a GET of the
/// usually absent marker cost two requests and a second on every copy put.
/// The marker is GET only once the listing shows it.
#[test]
fn put_copy_without_a_marker_costs_one_get() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    h.s3.clear_requests();
    h.raise("worker", "q1", "coord");

    let marker = h.ctx("coord", "koto/superseded-by");
    let asked: Vec<fake_s3::Request> =
        h.s3.requests()
            .into_iter()
            .filter(|r| r.key == marker || r.list_prefix.as_deref() == Some(marker.as_str()))
            .collect();
    assert_eq!(asked.len(), 1, "{asked:#?}");
    assert_eq!(asked[0].list_prefix.as_deref(), Some(marker.as_str()));
    let area = h.ctx("coord", "koto/children/");
    let puts: Vec<String> =
        h.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && r.key.starts_with(&area))
            .map(|r| r.key)
            .collect();
    assert_eq!(puts.len(), 1, "{puts:#?}");
    let elsewhere: Vec<String> = h
        .s3
        .requests()
        .into_iter()
        .filter(|r| {
            r.method == "PUT" && r.key.contains("/ctx/koto/children/") && !r.key.starts_with(&area)
        })
        .map(|r| r.key)
        .collect();
    assert!(elsewhere.is_empty(), "{elsewhere:#?}");
}

/// A question with no recipient, raised under a dispatcher this host holds
/// that was superseded, goes to the successor. Under the cloud backend the
/// dispatcher's supersede marker lives only in the bucket, so routing reads
/// it there once the dispatcher's log here shows the fence.
#[test]
fn live_owner_passes_a_fenced_local_dispatcher_under_cloud() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    h.supersede("coord-s2", "coord");
    assert!(
        h.s3.object(&h.ctx("coord", "koto/superseded-by")).is_some(),
        "the marker isn't in the bucket"
    );

    h.s3.clear_requests();
    assert_eq!(h.raise_to_owner("worker", "q1"), "session:coord-s2");
    let asked = h.asked_about_marker("coord");
    assert!(!asked.is_empty(), "the marker wasn't read from the bucket");
}

/// Routing past a local workflow whose log holds no supersede fence asks
/// the bucket nothing about its marker: the raiser's marker isn't asked
/// about at all, and the dispatcher's only once, by the copy put's own
/// re-check (see `put_copy_without_a_marker_costs_one_get`).
#[test]
fn live_owner_reads_of_an_unfenced_local_workflow_ask_the_bucket_nothing() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));

    h.s3.clear_requests();
    assert_eq!(h.raise_to_owner("worker", "q1"), "session:coord");
    let worker = h.asked_about_marker("worker");
    assert!(worker.is_empty(), "{worker:#?}");
    let coord = h.asked_about_marker("coord");
    assert_eq!(coord.len(), 1, "{coord:#?}");
}

/// `coord-s2`'s start-copy left owed as another host would leave it: its
/// owed signal is in the bucket, its completion marker isn't, and neither
/// this host's copy of either nor an owed mark is here. `coord-s3`'s
/// start-copy still waits, from the signal the bucket holds.
#[test]
fn start_copy_waits_on_an_owed_signal_only_the_bucket_holds() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    h.raise("worker", "q1", "coord");
    let csid = h.session_id("coord");
    h.supersede("coord-s2", "coord");
    let owed = h.ctx("coord-s2", &format!("koto/children-start-owed/{csid}"));
    let done = h.ctx("coord-s2", &format!("koto/children-start-complete/{csid}"));
    assert!(
        h.s3.object(&owed).is_some(),
        "the signal isn't in the bucket"
    );
    assert!(
        h.s3.object(&done).is_some(),
        "the marker isn't in the bucket"
    );
    h.s3.remove(&done);
    let here = h.sessions().join("coord-s2").join("ctx").join("koto");
    for area in ["children-start-owed", "children-start-complete"] {
        let _ = std::fs::remove_dir_all(here.join(area));
    }
    assert!(!h
        .root
        .join("koto-home/fleet/owed-start-copy/coord-s2")
        .exists());

    let s2sid = h.session_id("coord-s2");
    let out = h.run(&[
        "init",
        "coord-s3",
        "--template",
        h.template.to_str().unwrap(),
        "--continues",
        "coord-s2",
        "--supersede",
    ]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let body: Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("not JSON: {e}\n{}", out.stdout));
    assert_eq!(body["start_copy"], "owed", "{body}\n{}", out.stderr);
    assert!(out.stderr.contains("coord-s2"), "{}", out.stderr);
    let s3_done = h.ctx("coord-s3", &format!("koto/children-start-complete/{s2sid}"));
    assert!(h.s3.object(&s3_done).is_none());
}

/// With this host's copy of the completion marker gone, only the bucket
/// can say whether the start-copy landed; a GET of it that fails makes the
/// answer undecided (exit 2), never released.
#[test]
fn session_needed_is_undecided_when_the_successor_cant_be_read() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    let id = h.raise("worker", "q1", "coord");
    h.moot("worker", &id);
    let csid = h.session_id("coord");
    h.supersede("coord-s2", "coord");

    let key = format!("koto/children-start-complete/{csid}");
    let local = h.sessions().join("coord-s2").join("ctx").join(&key);
    if local.exists() {
        std::fs::remove_file(&local).unwrap();
    }
    let object = h.ctx("coord-s2", &key);
    assert!(
        h.s3.object(&object).is_some(),
        "the marker isn't in the bucket"
    );
    h.s3.fail("GET", &object, 500);

    let out = h.run(&["session", "needed", "--owner-ended", h.ws.to_str().unwrap()]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(
        said.contains("whether session coord's decision copies are in its successor"),
        "{said}"
    );

    h.s3.clear_faults();
    let out = h.run(&["session", "needed", "--owner-ended", h.ws.to_str().unwrap()]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(!said.contains("successor"), "{said}");
}

/// The line `coord` -> `coord-s2` -> `coord-s3`, settled, then left as a
/// host that never pulled the successors sees it: `coord-s2`'s start-copy
/// of `coord` owed (its owed signal in the bucket, its completion marker
/// not), and no local copy of `coord-s2` or `coord-s3`. Returns the bucket
/// key of `coord-s2`'s completion marker for `coord`, with its bytes, and
/// the key of `coord-s2`'s back-reference beside `coord`.
fn an_unpulled_successor_owing_its_copy(h: &Host) -> (String, Vec<u8>, String) {
    h.init("coord", None);
    h.init("worker", Some("coord"));
    let id = h.raise("worker", "q1", "coord");
    h.moot("worker", &id);
    let csid = h.session_id("coord");
    h.supersede("coord-s2", "coord");
    h.supersede("coord-s3", "coord-s2");
    let pointer = h.ctx(
        "coord",
        &format!("koto/continued-by/{}/coord-s2", prefix_of(&h.ws)),
    );
    assert!(h.s3.object(&pointer).is_some(), "no back-reference");
    let owed = h.ctx("coord-s2", &format!("koto/children-start-owed/{csid}"));
    assert!(
        h.s3.object(&owed).is_some(),
        "the signal isn't in the bucket"
    );
    let done = h.ctx("coord-s2", &format!("koto/children-start-complete/{csid}"));
    let bytes = h.s3.object(&done).expect("the marker isn't in the bucket");
    h.s3.remove(&done);
    for s in ["coord-s2", "coord-s3"] {
        std::fs::remove_dir_all(h.sessions().join(s)).unwrap();
    }
    (done, bytes, pointer)
}

const KEPT: &str = "session coord's decision copies aren't copied into its successor coord-s2 yet";

/// A successor this host never pulled, whose start-copy is owed, still
/// keeps its predecessor: its owed signal and completion marker are read
/// from the bucket at the prefix its back-reference names. Once the
/// marker is there, the predecessor is released.
#[test]
fn session_needed_keeps_a_predecessor_whose_unpulled_successor_owes_its_copy() {
    let h = Host::new();
    let (done, bytes, _) = an_unpulled_successor_owing_its_copy(&h);
    let ws = h.ws.to_str().unwrap();

    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stdout.contains(KEPT), "{}\n{}", out.stdout, out.stderr);

    h.s3.put(&done, &bytes);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(!said.contains("successor"), "{said}");
}

/// When the unpulled successor's prefix can't be found (no back-reference
/// beside the predecessor names it) or read (the listing fails), whether
/// its start-copy landed isn't known: undecided, exit 2, never released.
/// The predecessor's owed record is removed, as a koto that wrote none
/// leaves it: with the record, no back-reference keeps the predecessor
/// (see `session_needed_keeps_a_predecessor_on_its_owed_record_alone`).
#[test]
fn session_needed_is_undecided_when_an_unpulled_successors_prefix_isnt_known() {
    let h = Host::new();
    let (_, _, pointer) = an_unpulled_successor_owing_its_copy(&h);
    let ws = h.ws.to_str().unwrap();
    h.s3.remove(&h.ctx("coord", RECORD));
    let _ = std::fs::remove_file(h.sessions().join("coord/ctx").join(RECORD));
    let pointer_bytes = h.s3.object(&pointer).unwrap();
    h.s3.remove(&pointer);

    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(
        said.contains("whether session coord's decision copies are in its successor"),
        "{said}"
    );
    assert!(said.contains("no back-reference"), "{said}");

    h.s3.put(&pointer, &pointer_bytes);
    let area = h.ctx("coord", "koto/continued-by/");
    h.s3.fail("LIST", &area, 500);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(
        said.contains("whether session coord's decision copies are in its successor"),
        "{said}"
    );
}

/// The start-copy owed record's context key, in the predecessor.
const RECORD: &str = "koto/start-copy-owed";

/// The predecessor's owed record alone keeps it, read from the bucket when
/// this host's copy lacks it: with the unpulled successor's owed signal
/// gone, `coord` is still kept while `coord-s2` has no completion marker,
/// and so it is with no back-reference naming `coord-s2` either (the create
/// writes it, so the successor may not exist yet). Once the completion
/// marker is there, `coord` is released.
#[test]
fn session_needed_keeps_a_predecessor_on_its_owed_record_alone() {
    let h = Host::new();
    let (done, bytes, pointer) = an_unpulled_successor_owing_its_copy(&h);
    let ws = h.ws.to_str().unwrap();
    let csid = h.session_id("coord");
    h.s3.remove(&h.ctx("coord-s2", &format!("koto/children-start-owed/{csid}")));
    let record = h.ctx("coord", RECORD);
    let held: Value = serde_json::from_slice(&h.s3.object(&record).expect("no owed record"))
        .unwrap_or_else(|e| panic!("the owed record isn't JSON: {e}"));
    assert_eq!(held["successor"]["name"], "coord-s2");
    // This host's copy may hold it too; without it only the bucket can say.
    let _ = std::fs::remove_file(h.sessions().join("coord/ctx").join(RECORD));

    h.s3.clear_requests();
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stdout.contains(KEPT), "{}\n{}", out.stdout, out.stderr);
    assert!(
        h.s3.requests().iter().any(|r| r.key == record),
        "the owed record wasn't read from the bucket"
    );

    let pointer_bytes = h.s3.object(&pointer).unwrap();
    h.s3.remove(&pointer);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stdout.contains(KEPT), "{}\n{}", out.stdout, out.stderr);

    h.s3.put(&pointer, &pointer_bytes);
    h.s3.put(&done, &bytes);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(!said.contains("successor"), "{said}");
}

/// A host whose copy of the predecessor predates its fence still keeps it:
/// the fence, the owed record and the marker went into the bucket from the
/// host that ran `init --supersede`, and this host never pulled them. Its
/// log here shows no fence, so the owed record is asked of the bucket
/// anyway, and with the successor's completion marker missing the
/// predecessor is kept. Once the marker is there, it is released.
#[test]
fn session_needed_keeps_a_predecessor_whose_copy_here_predates_its_fence() {
    let h = Host::new();
    h.init("coord", None);
    h.init("worker", Some("coord"));
    let id = h.raise("worker", "q1", "coord");
    h.moot("worker", &id);
    let csid = h.session_id("coord");
    let log = h.sessions().join("coord").join("koto-coord.state.jsonl");
    let unfenced = std::fs::read(&log).unwrap();
    h.supersede("coord-s2", "coord");
    let record = h.ctx("coord", RECORD);
    assert!(
        h.s3.object(&record).is_some(),
        "no owed record in the bucket"
    );
    let done = h.ctx("coord-s2", &format!("koto/children-start-complete/{csid}"));
    let bytes = h.s3.object(&done).expect("the marker isn't in the bucket");
    h.s3.remove(&done);
    // This host as one that never pulled the fence or the successor.
    std::fs::remove_dir_all(h.sessions().join("coord-s2")).unwrap();
    std::fs::write(&log, &unfenced).unwrap();
    for key in [RECORD, "koto/superseded-by"] {
        let _ = std::fs::remove_file(h.sessions().join("coord/ctx").join(key));
    }
    let ws = h.ws.to_str().unwrap();

    h.s3.clear_requests();
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stdout.contains(KEPT), "{}\n{}", out.stdout, out.stderr);
    let asked: Vec<fake_s3::Request> =
        h.s3.requests()
            .into_iter()
            .filter(|r| r.list_prefix.as_deref() == Some(record.as_str()))
            .collect();
    assert_eq!(asked.len(), 1, "{asked:#?}");

    h.s3.put(&done, &bytes);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(!said.contains("successor"), "{said}");
}

/// A line a koto from before the supersede marker made, with its successor
/// only in the bucket: the predecessor is fenced with neither the owed
/// record nor the marker, and this host doesn't hold the successor. The
/// bucket lists the successor's state at the prefix its back-reference
/// names, so the predecessor clears. With no back-reference (as a run that
/// stopped before the create leaves it) the successor isn't found, and the
/// predecessor is undecided, naming the command to run again.
#[test]
fn session_needed_clears_an_older_kotos_fence_whose_successor_is_in_the_bucket() {
    let h = Host::new();
    let (_, _, pointer) = an_unpulled_successor_owing_its_copy(&h);
    for key in [RECORD, "koto/superseded-by"] {
        h.s3.remove(&h.ctx("coord", key));
        let _ = std::fs::remove_file(h.sessions().join("coord/ctx").join(key));
    }
    let ws = h.ws.to_str().unwrap();

    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert_ne!(out.code, 2, "{said}");
    assert!(!said.contains("successor"), "{said}");

    h.s3.remove(&pointer);
    let out = h.run(&["session", "needed", "--owner-ended", ws]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert_eq!(out.code, 2, "{said}");
    assert!(
        said.contains("koto init coord-s2 --continues coord --supersede again"),
        "{said}"
    );
}

/// Under the cloud backend the copies a start-copy writes land in the
/// bucket first, so a replace reads them there: an owed signal, a
/// completion marker or any entry in the children's area, held only in the
/// bucket, each refuses it with a `copies` tie and nothing written. With
/// none held, the replace goes ahead.
#[test]
fn session_replace_refuses_a_session_holding_start_copy_state_in_the_bucket() {
    let h = Host::new();
    h.init("coord", None);
    h.supersede("coord-s2", "coord");
    let csid = h.session_id("coord");
    let under = h.ctx("coord-s2", "koto/children");
    assert!(
        h.s3.object(&h.ctx("coord-s2", &format!("koto/children-start-complete/{csid}")))
            .is_some(),
        "no completion marker in the bucket"
    );
    let clear = || {
        for key in h.s3.keys_under(&under) {
            h.s3.remove(&key);
        }
        for area in ["children", "children-start-complete", "children-start-owed"] {
            let _ = std::fs::remove_dir_all(h.sessions().join("coord-s2/ctx/koto").join(area));
        }
    };
    let state = format!(
        "{}/coord-s2/koto-coord-s2.state.jsonl",
        prefix_of(&h.ws)
    );
    for (key, area) in [
        (
            format!("koto/children-start-complete/{csid}"),
            "koto/children-start-complete",
        ),
        (
            format!("koto/children-start-owed/{csid}"),
            "koto/children-start-owed",
        ),
        ("koto/children/p/coord/entry".to_string(), "koto/children"),
    ] {
        clear();
        h.s3.put(&h.ctx("coord-s2", &key), b"{}");
        let before = h.s3.object(&state);
        let out = h.replace("coord-s2");
        let said = format!("{}{}", out.stdout, out.stderr);
        assert_eq!(out.code, 2, "{said}");
        assert!(said.contains("replace_not_alone"), "{said}");
        assert!(said.contains(&format!("\"area\":\"{area}\"")), "{said}");
        assert_eq!(said.matches("\"kind\":\"copies\"").count(), 1, "{said}");
        assert_eq!(h.s3.object(&state), before, "the replace wrote");
    }

    clear();
    let old = h.session_id("coord-s2");
    let out = h.replace("coord-s2");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_ne!(h.session_id("coord-s2"), old, "replace kept the id");
}

/// The owed record is put beside the predecessor's state object with
/// `If-None-Match: *`, after the fence and before the supersede marker.
#[test]
fn init_supersede_puts_the_owed_record_before_the_marker() {
    let h = Host::new();
    h.init("coord", None);
    h.s3.clear_requests();
    h.supersede("coord-s2", "coord");
    let record = h.ctx("coord", RECORD);
    let marker = h.ctx("coord", "koto/superseded-by");
    let reqs = h.s3.requests();
    let first_put = |key: &str| {
        reqs.iter()
            .position(|r| r.method == "PUT" && r.key == key)
            .unwrap_or_else(|| panic!("no PUT of {key}"))
    };
    let (at_record, at_marker) = (first_put(&record), first_put(&marker));
    assert!(
        at_record < at_marker,
        "record {at_record} after marker {at_marker}"
    );
    assert_eq!(reqs[at_record].if_none_match.as_deref(), Some("*"));
    let held: Value = serde_json::from_slice(&h.s3.object(&record).unwrap()).unwrap();
    assert_eq!(held["successor"]["name"], "coord-s2");
    assert_eq!(held["successor"]["id"], h.session_id("coord-s2").as_str());
}
