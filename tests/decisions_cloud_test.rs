//! Integration tests for the decision record under the cloud backend,
//! against the in-process S3 endpoint in `support/fake_s3.rs`.
//!
//! A decision is its own bucket object, written create-only, outside the
//! session's manifest. A host with no local copy, and a `--workspace` read,
//! find decisions by listing the decision areas.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use fake_s3::FakeS3;
use sha2::{Digest, Sha256};

const BUCKET: &str = "koto-decisions";
const NAME: &str = "w";
const TEMPLATE_FILE: &str = "work.md";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

const TEMPLATE: &str = r#"---
name: work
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

fn koto_dir() -> PathBuf {
    koto_command::koto_bin().parent().unwrap().to_path_buf()
}

/// The remote prefix koto derives for a workspace.
fn prefix_of(dir: &Path) -> String {
    let canonical = std::fs::canonicalize(dir).unwrap();
    hex::encode(Sha256::digest(canonical.to_string_lossy().as_bytes()))[..16].to_string()
}

fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

/// The bucket key of decision `id` in `ws`'s copy of the session.
fn decision_key(ws: &Path, id: &str) -> String {
    format!("{}/{NAME}/ctx/koto/decisions/{id}", prefix_of(ws))
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// One simulated host: a disposable `HOME` and template cache.
struct Host {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    endpoint: String,
}

impl Host {
    fn new(s3: &FakeS3) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let home = mk(root.path().join("home"));
        let cache = mk(root.path().join("cache"));
        Host {
            _root: root,
            home,
            cache,
            endpoint: s3.endpoint(),
        }
    }

    fn run(&self, ws: &Path, args: &[&str]) -> Out {
        self.run_env(ws, &[], args)
    }

    /// [`Host::run`] with `envs` set beside the host's own.
    fn run_env(&self, ws: &Path, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let mut cmd: Command = koto_command::koto();
        cmd.env_clear()
            .current_dir(ws)
            .env("PATH", format!("{}:{}", koto_dir().display(), SYSTEM_PATH))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .envs(envs.iter().copied())
            .args(args);
        let o = cmd.output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn ok(&self, ws: &Path, args: &[&str]) -> serde_json::Value {
        let out = self.run(ws, args);
        assert_eq!(
            out.code,
            Some(0),
            "expected success from {args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out.json()
    }

    fn record_args(what: &str) -> Vec<String> {
        [
            "decisions",
            "record",
            NAME,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            what,
            "--by",
            "person:dana",
            "--surface",
            "terminal",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn record(&self, ws: &Path, what: &str) -> Out {
        let args = Self::record_args(what);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(ws, &args)
    }

    fn decision_path(&self, id: &str) -> PathBuf {
        self.home
            .join(".koto/sessions")
            .join(NAME)
            .join("ctx/koto/decisions")
            .join(id)
    }

    fn local_decisions(&self) -> Vec<String> {
        let dir = self.decision_path("x");
        let dir = dir.parent().unwrap();
        let mut names: Vec<String> = match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }
}

fn workspace(root: &Path) -> PathBuf {
    let ws = mk(root.join("ws"));
    std::fs::write(ws.join(TEMPLATE_FILE), TEMPLATE).unwrap();
    ws
}

fn ids(listing: &serde_json::Value) -> Vec<String> {
    listing["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_decision_is_its_own_create_only_object_outside_the_manifest() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", NAME, "--template", TEMPLATE_FILE]);

    s3.clear_requests();
    let out = host.record(&ws, "what=x");
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let key = decision_key(&ws, "000000000001");
    let stored = s3.object(&key).expect("the decision is its own object");
    let local = std::fs::read(
        host.home
            .join(".koto/sessions")
            .join(NAME)
            .join("ctx/koto/decisions/000000000001"),
    )
    .unwrap();
    assert_eq!(stored, local);
    let put = s3
        .requests()
        .into_iter()
        .find(|r| r.method == "PUT" && r.key == key)
        .expect("a PUT of the decision");
    assert_eq!(put.if_none_match.as_deref(), Some("*"));

    // The decision is outside the manifest.
    for manifest in s3
        .keys_under(&prefix_of(&ws))
        .into_iter()
        .filter(|k| k.ends_with("manifest.json"))
    {
        let text = String::from_utf8(s3.object(&manifest).unwrap()).unwrap();
        assert!(!text.contains("koto/decisions"), "{manifest}: {text}");
    }

    // Another writer's object lands at the next id between the listing
    // that allocated it and the put: the put gets 412 and the record is
    // refused, leaving the other object as it was.
    let next = decision_key(&ws, "000000000002");
    let area = format!("{}/{NAME}/ctx/koto/decisions/", prefix_of(&ws));
    s3.put_after("LIST", &area, &next, b"{\"another\":\"writer\"}");
    s3.clear_requests();
    let out = host.record(&ws, "what=y");
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["code"], "decision_exists", "{}", out.stdout);
    assert!(
        s3.requests()
            .iter()
            .any(|r| r.method == "PUT" && r.key == next && r.if_none_match.as_deref() == Some("*")),
        "no conditional PUT of {next}"
    );
    assert_eq!(s3.object(&next).unwrap(), b"{\"another\":\"writer\"}");
    assert_eq!(host.local_decisions(), ["000000000001"]);
}

#[test]
fn a_bucket_that_fails_the_create_only_probe_refuses_decisions() {
    let s3 = FakeS3::start(BUCKET);
    s3.ignore_if_none_match();
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", NAME, "--template", TEMPLATE_FILE]);

    let out = host.record(&ws, "what=x");
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.json()["code"],
        "decision_bucket_unsupported",
        "{}",
        out.stdout
    );
    assert!(s3.object(&decision_key(&ws, "000000000001")).is_none());
    assert!(host.local_decisions().is_empty());
    assert!(
        s3.keys_under(&prefix_of(&ws))
            .iter()
            .all(|k| !k.contains(".koto-probe")),
        "the probe object was left behind"
    );
    // Refused again on the next try: a failed probe is never remembered.
    let out = host.record(&ws, "what=x");
    assert_eq!(out.json()["code"], "decision_bucket_unsupported");
}

#[test]
fn a_host_with_no_local_copy_and_a_workspace_read_list_the_decisions() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let first = Host::new(&s3);
    first.ok(&ws, &["init", NAME, "--template", TEMPLATE_FILE]);
    for what in ["what=a", "what=b"] {
        let out = first.record(&ws, what);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    // A second host with no local copy reads them from the bucket.
    let second = Host::new(&s3);
    assert!(second.local_decisions().is_empty());
    let listing = second.ok(&ws, &["decisions", "list", NAME, "--format", "v1"]);
    assert_eq!(ids(&listing), ["000000000001", "000000000002"], "{listing}");
    assert!(listing["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["status"] == "in-effect"));
    let shown = second.ok(&ws, &["decisions", "show", NAME, "000000000002"]);
    assert_eq!(shown["decision"]["subject"]["what"], "b");

    // A pull onto the second host brings the decision objects down,
    // though the manifest doesn't name them, and its next record takes the
    // next id.
    let pulled = second.run(&ws, &["session", "resolve", NAME, "--keep", "remote"]);
    assert_eq!(pulled.code, Some(0), "{}\n{}", pulled.stdout, pulled.stderr);
    assert_eq!(second.local_decisions(), ["000000000001", "000000000002"]);
    for id in ["000000000001", "000000000002"] {
        assert_eq!(
            std::fs::read(second.decision_path(id)).unwrap(),
            s3.object(&decision_key(&ws, id)).unwrap()
        );
    }
    let listing = second.ok(&ws, &["decisions", "list", NAME, "--format", "v1"]);
    assert_eq!(ids(&listing), ["000000000001", "000000000002"], "{listing}");
    let out = second.record(&ws, "what=c");
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["id"], "000000000003");
    let listing = first.ok(&ws, &["decisions", "list", NAME, "--format", "v1"]);
    assert_eq!(
        ids(&listing),
        ["000000000001", "000000000002", "000000000003"],
        "{listing}"
    );

    // A pull never overwrites a decision file this host already holds.
    let held = std::fs::read(first.decision_path("000000000001")).unwrap();
    s3.put(&decision_key(&ws, "000000000001"), b"{\"changed\":true}");
    let pulled = first.run(&ws, &["session", "resolve", NAME, "--keep", "remote"]);
    assert_eq!(pulled.code, Some(0), "{}\n{}", pulled.stdout, pulled.stderr);
    assert_eq!(
        std::fs::read(first.decision_path("000000000001")).unwrap(),
        held
    );
    assert_eq!(first.local_decisions().len(), 3);
    s3.put(&decision_key(&ws, "000000000001"), &held);

    // A --workspace read from another workspace lists and shows them,
    // without importing the session.
    let elsewhere = workspace(&mk(shared.path().join("other")));
    let target = prefix_of(&ws);
    let reader = Host::new(&s3);
    let listing = reader.ok(
        &elsewhere,
        &[
            "--workspace",
            &target,
            "decisions",
            "list",
            NAME,
            "--format",
            "v1",
        ],
    );
    assert_eq!(
        ids(&listing),
        ["000000000001", "000000000002", "000000000003"],
        "{listing}"
    );
    let shown = reader.ok(
        &elsewhere,
        &[
            "--workspace",
            &target,
            "decisions",
            "show",
            NAME,
            "000000000001",
        ],
    );
    assert_eq!(shown["decision"]["subject"]["what"], "a");
    assert!(reader.local_decisions().is_empty());
    let refused = reader.run(
        &elsewhere,
        &[
            "--workspace",
            &target,
            "decisions",
            "record",
            NAME,
            "--kind",
            "judgment",
        ],
    );
    assert_ne!(refused.code, Some(0));
}

#[test]
fn the_open_reads_make_no_request_under_the_cloud_backend() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    host.ok(
        &ws,
        &[
            "init",
            NAME,
            "--template",
            TEMPLATE_FILE,
            "--dispatched-by",
            "director",
        ],
    );
    // The question names its content's hash, so it can be passed up to a
    // person.
    let (shown, labels) = prompt_fixture::shown(&prompt_fixture::lines("accepted"), 1);
    let packet = format!(
        "packet={}",
        prompt_fixture::packet(&prompt_fixture::content(&shown, &labels))
    );
    let q = host.ok(
        &ws,
        &[
            "decisions",
            "record",
            NAME,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=q1",
            "--subject",
            "text=which?",
            "--subject",
            "recipient=session:director",
            "--subject",
            &packet,
            "--by",
            "session",
        ],
    );
    let id = q["id"].as_str().unwrap();
    // A pass-up to a person cites the passer's own undecided attempt, tied
    // to the question by its basis.
    let tied = format!("{NAME}:{id}");
    let attempt = host.ok(
        &ws,
        &[
            "decisions",
            "record",
            "director",
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide q1",
            "--subject",
            "result=undecided",
            "--basis",
            &tied,
            "--by",
            "session",
        ],
    );
    let basis = format!("director:{}", attempt["id"].as_str().unwrap());
    host.ok(
        &ws,
        &[
            "decisions",
            "readdress",
            NAME,
            id,
            "--in",
            "director",
            "--to",
            "person:owner",
            "--basis",
            &basis,
            "--by",
            "session",
        ],
    );

    s3.clear_requests();
    let at = host.ok(&ws, &["decisions", "open", "--at", "director"]);
    assert_eq!(at["questions"].as_array().unwrap().len(), 1, "{at}");
    let person = host.ok(&ws, &["decisions", "open", "--person", "owner"]);
    assert_eq!(person["questions"].as_array().unwrap().len(), 1, "{person}");
    assert!(
        s3.requests().is_empty(),
        "an open read reached the bucket: {:?}",
        s3.requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.key))
            .collect::<Vec<_>>()
    );
}

#[test]
fn show_and_attempts_agree_on_a_provisional_judgments_review() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    host.ok(
        &ws,
        &[
            "init",
            NAME,
            "--template",
            TEMPLATE_FILE,
            "--dispatched-by",
            "director",
        ],
    );
    let p = host.ok(
        &ws,
        &[
            "decisions",
            "record",
            NAME,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=p",
            "--subject",
            "result=provisional",
            "--by",
            "session",
        ],
    );
    let id = p["id"].as_str().unwrap().to_string();
    let session_id = p["decision"]["session"]["id"].as_str().unwrap().to_string();

    let agree = |state: &str| {
        let shown = host.ok(&ws, &["decisions", "show", NAME, &id]);
        let listed = host.ok(&ws, &["decisions", "attempts", "--in", NAME]);
        let element = &listed["attempts"][0];
        assert_eq!(shown["review"]["state"], state, "{shown}");
        assert_eq!(shown["review"], element["review"], "{shown}\n{listed}");
    };
    agree("awaiting");

    let r = host.ok(
        &ws,
        &[
            "decisions",
            "reverse",
            NAME,
            &id,
            "--in",
            "director",
            "--by",
            "session",
            "--reason",
            "wrong call",
        ],
    );
    let rid = r["id"].as_str().unwrap().to_string();
    agree("reversed");

    // With the reversal left only in the bucket, `show`'s remote-aware
    // status reads reversed, and its review says the same. The attempts
    // read uses this host's store alone, so it doesn't see the reversal.
    let held = host
        .home
        .join(".koto/sessions/director/ctx/koto/aimed")
        .join(&session_id)
        .join(&rid);
    std::fs::remove_file(&held).unwrap();
    let shown = host.ok(&ws, &["decisions", "show", NAME, &id]);
    assert_eq!(shown["status"], "reversed", "{shown}");
    assert_eq!(shown["review"]["state"], "reversed", "{shown}");
    assert_eq!(
        shown["review"]["reversed_by"]["id"],
        rid.as_str(),
        "{shown}"
    );
    let listed = host.ok(&ws, &["decisions", "attempts", "--in", NAME]);
    assert_eq!(
        listed["attempts"][0]["review"]["state"], "awaiting",
        "{listed}"
    );
}

/// Unrelated sessions each host holds beside the one read.
const UNRELATED: usize = 6;

/// The decision-area listings the endpoint was asked for, sorted: each as
/// `(session, area)`, the area being `decisions`, `aimed` or `packs` for a
/// whole area and `aimed/<id>` for the records aimed at one session.
fn listings(s3: &FakeS3) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = s3
        .requests()
        .into_iter()
        .filter_map(|r| r.list_prefix)
        .filter_map(|p| {
            let (head, area) = p.split_once("/ctx/koto/")?;
            let area = area.trim_end_matches('/');
            let whole = ["decisions", "aimed", "packs"].contains(&area);
            if !whole && !area.starts_with("aimed/") {
                return None;
            }
            let session = head.rsplit('/').next()?;
            Some((session.to_string(), area.to_string()))
        })
        .collect();
    out.sort();
    out
}

/// What a read printing the sessions `printed` may list: every decision
/// area of each, and the aimed area of each of `others`, once each,
/// however many targets the printing looks up.
fn printing_cost(printed: &[&str], others: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = printed
        .iter()
        .flat_map(|p| {
            ["aimed", "decisions", "packs"]
                .iter()
                .map(move |a| (p.to_string(), a.to_string()))
        })
        .chain(others.iter().map(|s| (s.clone(), "aimed".to_string())))
        .collect();
    out.sort();
    out
}

/// koto#837: `decisions show` and a filtered `decisions list` read every
/// decision area of the session they print and, of every other session the
/// host holds, only the aimed area, which holds all that can change a
/// printed decision's status. Before the fix the read listed every area of
/// every local session, so it grew with the store.
#[test]
fn show_and_list_read_in_full_only_the_named_session() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let first = Host::new(&s3);
    first.ok(&ws, &["init", NAME, "--template", TEMPLATE_FILE]);
    for i in 0..UNRELATED {
        first.ok(
            &ws,
            &["init", &format!("other-{i}"), "--template", TEMPLATE_FILE],
        );
    }
    let out = first.record(&ws, "what=a");
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let others: Vec<String> = (0..UNRELATED).map(|i| format!("other-{i}")).collect();
    let expected = printing_cost(&[NAME], &others);

    // Held locally.
    s3.clear_requests();
    let shown = first.ok(&ws, &["decisions", "show", NAME, "000000000001"]);
    assert_eq!(shown["decision"]["subject"]["what"], "a", "{shown}");
    assert_eq!(listings(&s3), expected, "koto decisions show listed");

    s3.clear_requests();
    let listing = first.ok(&ws, &["decisions", "list", NAME, "--format", "v1"]);
    assert_eq!(ids(&listing), ["000000000001"], "{listing}");
    assert_eq!(listings(&s3), expected, "koto decisions list listed");

    // Not held locally: a second host holding only unrelated sessions of
    // its own reads the named one from the bucket.
    let second = Host::new(&s3);
    let mine: Vec<String> = (0..UNRELATED).map(|i| format!("mine-{i}")).collect();
    for s in &mine {
        second.ok(&ws, &["init", s, "--template", TEMPLATE_FILE]);
    }
    assert!(second.local_decisions().is_empty());
    let expected = printing_cost(&[NAME], &mine);
    s3.clear_requests();
    let shown = second.ok(&ws, &["decisions", "show", NAME, "000000000001"]);
    assert_eq!(shown["decision"]["subject"]["what"], "a", "{shown}");
    assert_eq!(listings(&s3), expected, "show listed");

    s3.clear_requests();
    let listing = second.ok(&ws, &["decisions", "list", NAME, "--format", "v1"]);
    assert_eq!(ids(&listing), ["000000000001"], "{listing}");
    assert_eq!(listings(&s3), expected, "list listed");
}

/// koto#837: a `--below` list of escalations, the read a question's
/// pending check makes, prints decisions of several sessions and so looks
/// up several targets' reversals. It still lists each other session's
/// aimed area once, not once per target, so it never costs more than the
/// full scan did.
#[test]
fn a_below_list_of_escalations_lists_each_other_session_once() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    let workers = ["worker-0", "worker-1", "worker-2"];
    for w in workers {
        host.ok(
            &ws,
            &[
                "init",
                w,
                "--template",
                TEMPLATE_FILE,
                "--dispatched-by",
                "director",
            ],
        );
        host.ok(
            &ws,
            &[
                "decisions",
                "record",
                w,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=q1",
                "--subject",
                "text=which?",
                "--subject",
                "recipient=session:director",
                "--by",
                "session",
            ],
        );
    }
    let others: Vec<String> = (0..UNRELATED).map(|i| format!("other-{i}")).collect();
    for s in &others {
        host.ok(&ws, &["init", s, "--template", TEMPLATE_FILE]);
    }

    s3.clear_requests();
    let listed = host.ok(
        &ws,
        &[
            "decisions",
            "list",
            "director",
            "--below",
            "--kind",
            "escalate",
            "--format",
            "v1",
        ],
    );
    assert_eq!(listed["sessions"], serde_json::json!(workers), "{listed}");
    assert_eq!(
        listed["decisions"].as_array().map(Vec::len),
        Some(3),
        "{listed}"
    );
    // A below list prints the sessions below the named one, not the named
    // one itself, which is swept like any other.
    let mut swept = others.clone();
    swept.push("director".to_string());
    assert_eq!(
        listings(&s3),
        printing_cost(&workers, &swept),
        "a below list of escalations listed"
    );
}

/// koto#837: a session the target sweep listed only the aimed area of,
/// and that a later pass then needs in full, has its other two areas
/// listed and not its aimed area again. Here the shown acceptance's
/// reversal is held only in the director's bucket copy, so only the
/// director's full read finds it, after the sweep has listed the worker's
/// aimed area; the reversed acceptance then lists its dependents, which
/// reads the worker below the director in full.
#[test]
fn a_session_needed_in_full_after_the_sweep_lists_each_area_once() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    host.ok(
        &ws,
        &[
            "init",
            NAME,
            "--template",
            TEMPLATE_FILE,
            "--dispatched-by",
            "director",
        ],
    );
    let others: Vec<String> = (0..UNRELATED).map(|i| format!("other-{i}")).collect();
    for s in &others {
        host.ok(&ws, &["init", s, "--template", TEMPLATE_FILE]);
    }
    let accept = |session: &str, location: &str, extra: &[&str]| {
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "accept",
            "--outcome",
            "accepted",
            "--subject",
            location,
            "--by",
            "session",
        ];
        args.extend_from_slice(extra);
        host.ok(&ws, &args)
    };
    let x = accept("director", "location=req-1", &[]);
    let xid = x["id"].as_str().unwrap().to_string();
    let director_id = x["decision"]["session"]["id"].as_str().unwrap().to_string();
    let basis = format!("director:{xid}");
    let later = accept(NAME, "location=req-2", &["--basis", &basis]);
    let r = host.ok(
        &ws,
        &[
            "decisions",
            "reverse",
            "director",
            &xid,
            "--in",
            "director",
            "--by",
            "session",
            "--reason",
            "wrong call",
        ],
    );
    let held = host.ok(&ws, &["decisions", "show", "director", &xid]);
    assert_eq!(held["status"], "reversed", "{held}");
    assert_eq!(
        held["affected"],
        serde_json::json!([{"session": NAME, "id": later["id"]}]),
        "{held}"
    );

    leave_in_bucket(&host, "director", &director_id, r["id"].as_str().unwrap());
    s3.clear_requests();
    let shown = host.ok(&ws, &["decisions", "show", "director", &xid]);
    assert_eq!(shown, held);
    assert_eq!(
        listings(&s3),
        printing_cost(&["director", NAME], &others),
        "a show reading a swept session in full listed"
    );
}

/// Delete this host's copy of the record `id` that `holder` keeps aimed
/// at the session whose id is `target`, leaving it in the bucket alone.
fn leave_in_bucket(host: &Host, holder: &str, target: &str, id: &str) {
    let held = host
        .home
        .join(".koto/sessions")
        .join(holder)
        .join("ctx/koto/aimed")
        .join(target)
        .join(id);
    std::fs::remove_file(&held).unwrap();
}

/// A printed reversal that lost its race says so, and names the winner,
/// when the winner is held in another session's bucket copy alone: the
/// output is the one this host printed while it held the winner itself.
#[test]
fn show_names_a_reversals_winner_held_only_in_the_bucket() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    host.ok(
        &ws,
        &[
            "init",
            NAME,
            "--template",
            TEMPLATE_FILE,
            "--dispatched-by",
            "director",
        ],
    );
    let d = host.ok(
        &ws,
        &[
            "decisions",
            "record",
            NAME,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=d",
            "--by",
            "session",
        ],
    );
    let id = d["id"].as_str().unwrap().to_string();
    let session_id = d["decision"]["session"]["id"].as_str().unwrap().to_string();
    let reverse = |in_session: &str, fault: &[(&str, &str)]| {
        let out = host.run_env(
            &ws,
            fault,
            &[
                "decisions",
                "reverse",
                NAME,
                &id,
                "--in",
                in_session,
                "--by",
                "session",
                "--reason",
                "wrong call",
            ],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        let r = out.json();
        assert_eq!(r["session"], in_session, "{r}");
        r["id"].as_str().unwrap().to_string()
    };
    let first = reverse(NAME, &[]);
    let second = reverse(
        "director",
        &[("KOTO_TEST_DECISIONS_FAULT", "hide_competitors")],
    );

    let held = host.ok(&ws, &["decisions", "show", "director", &second]);
    assert_eq!(held["status"], "refused", "{held}");
    assert_eq!(held["winner"]["session"], NAME, "{held}");
    assert_eq!(held["winner"]["id"], first.as_str(), "{held}");

    leave_in_bucket(&host, NAME, &session_id, &first);
    let shown = host.ok(&ws, &["decisions", "show", "director", &second]);
    assert_eq!(shown, held);
}

/// A printed answer is judged against its question's pass-ups wherever
/// they are held: one held in another session's bucket copy alone still
/// makes the answering session the addressee, and the output is the one
/// this host printed while it held the pass-up itself.
#[test]
fn show_judges_an_answer_by_a_pass_up_held_only_in_the_bucket() {
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
    for (s, by) in [("manager", "director"), ("worker", "manager")] {
        host.ok(
            &ws,
            &[
                "init",
                s,
                "--template",
                TEMPLATE_FILE,
                "--dispatched-by",
                by,
            ],
        );
    }
    let q = host.ok(
        &ws,
        &[
            "decisions",
            "record",
            "worker",
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=q1",
            "--subject",
            "text=what about q1?",
            "--subject",
            "recipient=session:manager",
            "--by",
            "session",
        ],
    );
    let qid = q["id"].as_str().unwrap().to_string();
    let worker_id = q["decision"]["session"]["id"].as_str().unwrap().to_string();
    let passed = host.ok(
        &ws,
        &[
            "decisions",
            "readdress",
            "worker",
            &qid,
            "--in",
            "manager",
            "--to",
            "session:director",
            "--by",
            "session",
        ],
    );
    let pid = passed["decision"]["id"].as_str().unwrap().to_string();
    let answer = host.ok(
        &ws,
        &[
            "decisions",
            "answer",
            "worker",
            &qid,
            "--in",
            "director",
            "--text",
            "yes",
            "--by",
            "session",
        ],
    );
    let aid = answer["id"].as_str().unwrap().to_string();

    let held = host.ok(&ws, &["decisions", "show", "director", &aid]);
    assert_eq!(held["counted"], true, "{held}");

    leave_in_bucket(&host, "manager", &worker_id, &pid);
    let shown = host.ok(&ws, &["decisions", "show", "director", &aid]);
    assert_eq!(shown, held);
}

// koto#841: the bucket-level index of aimed records, keyed by target.

/// Where the index keeps its pointers, at the bucket's root.
const INDEX_ROOT: &str = "koto-aimed/";
/// The object a finished backfill leaves.
const INDEX_COMPLETE: &str = "koto-aimed/_complete";
/// Unrelated sessions in the index tests: enough that a read sweeping
/// them is plain from one that doesn't.
const MANY: usize = 24;

/// The pointer the index keeps for record `id` that `holder`, a session
/// of the workspace whose prefix is `prefix`, aims at the session whose id
/// is `target`.
fn pointer_key(target: &str, prefix: &str, holder: &str, id: &str) -> String {
    format!("{INDEX_ROOT}{target}/{prefix}/{holder}/{id}")
}

/// Whether any request the endpoint saw touched one of `sessions`.
fn touched(s3: &FakeS3, sessions: &[String]) -> Vec<String> {
    s3.requests()
        .into_iter()
        .filter_map(|r| {
            let what = r.list_prefix.clone().unwrap_or_else(|| r.key.clone());
            sessions
                .iter()
                .any(|s| what.contains(&format!("/{s}/")))
                .then(|| format!("{} {what}", r.method))
        })
        .collect()
}

/// A store with a question passed up and answered and a reversal, each
/// recorded in a session other than its target's, beside [`MANY`]
/// unrelated sessions.
struct Aimed {
    s3: FakeS3,
    _shared: tempfile::TempDir,
    ws: PathBuf,
    host: Host,
    others: Vec<String>,
    /// `NAME`'s session id.
    name_id: String,
    /// `NAME`'s judgment, which `director` reverses.
    judgment: String,
    /// `NAME`'s question to `manager`, passed up to `director`.
    question: String,
    /// `director`'s reversal of the judgment.
    reversal: String,
    /// `manager`'s pass-up of the question.
    passup: String,
    /// `director`'s answer to the question.
    answer: String,
}

impl Aimed {
    fn new() -> Self {
        let s3 = FakeS3::start(BUCKET);
        let shared = tempfile::TempDir::new().unwrap();
        let ws = workspace(shared.path());
        let host = Host::new(&s3);
        host.ok(&ws, &["init", "director", "--template", TEMPLATE_FILE]);
        for (s, by) in [("manager", "director"), (NAME, "manager")] {
            host.ok(
                &ws,
                &[
                    "init",
                    s,
                    "--template",
                    TEMPLATE_FILE,
                    "--dispatched-by",
                    by,
                ],
            );
        }
        let others: Vec<String> = (0..MANY).map(|i| format!("other-{i}")).collect();
        for s in &others {
            host.ok(&ws, &["init", s, "--template", TEMPLATE_FILE]);
        }
        let d = host.ok(
            &ws,
            &[
                "decisions",
                "record",
                NAME,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                "what=d",
                "--by",
                "session",
            ],
        );
        let judgment = d["id"].as_str().unwrap().to_string();
        let name_id = d["decision"]["session"]["id"].as_str().unwrap().to_string();
        let q = host.ok(
            &ws,
            &[
                "decisions",
                "record",
                NAME,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=q1",
                "--subject",
                "text=what about q1?",
                "--subject",
                "recipient=session:manager",
                "--by",
                "session",
            ],
        );
        let question = q["id"].as_str().unwrap().to_string();
        let r = host.ok(
            &ws,
            &[
                "decisions",
                "reverse",
                NAME,
                &judgment,
                "--in",
                "director",
                "--by",
                "session",
                "--reason",
                "wrong call",
            ],
        );
        let reversal = r["id"].as_str().unwrap().to_string();
        let p = host.ok(
            &ws,
            &[
                "decisions",
                "readdress",
                NAME,
                &question,
                "--in",
                "manager",
                "--to",
                "session:director",
                "--by",
                "session",
            ],
        );
        let passup = p["decision"]["id"].as_str().unwrap().to_string();
        let a = host.ok(
            &ws,
            &[
                "decisions",
                "answer",
                NAME,
                &question,
                "--in",
                "director",
                "--text",
                "yes",
                "--by",
                "session",
            ],
        );
        let answer = a["id"].as_str().unwrap().to_string();
        Aimed {
            s3,
            _shared: shared,
            ws,
            host,
            others,
            name_id,
            judgment,
            question,
            reversal,
            passup,
            answer,
        }
    }

    fn prefix(&self) -> String {
        prefix_of(&self.ws)
    }

    /// The reads under test, each as printed.
    fn reads(&self) -> Vec<serde_json::Value> {
        let reads: [&[&str]; 5] = [
            &["decisions", "show", NAME, &self.judgment],
            &["decisions", "show", NAME, &self.question],
            &["decisions", "show", "director", &self.answer],
            &[
                "decisions",
                "list",
                NAME,
                "--kind",
                "escalate",
                "--format",
                "v1",
            ],
            &[
                "decisions",
                "list",
                "manager",
                "--below",
                "--kind",
                "escalate",
                "--format",
                "v1",
            ],
        ];
        reads
            .iter()
            .map(|args| self.host.ok(&self.ws, args))
            .collect()
    }

    /// Leave every aimed record in the bucket alone, so only a bucket read
    /// finds it.
    fn leave_aimed_in_bucket(&self) {
        leave_in_bucket(&self.host, "director", &self.name_id, &self.reversal);
        leave_in_bucket(&self.host, "manager", &self.name_id, &self.passup);
        leave_in_bucket(&self.host, "director", &self.name_id, &self.answer);
    }

    fn backfill(&self) -> serde_json::Value {
        self.host
            .ok(&self.ws, &["decisions", "backfill-aimed-index"])
    }

    /// Record another judgment in `NAME`, returning its id.
    fn judge(&self, what: &str) -> String {
        let subject = format!("what={what}");
        let d = self.host.ok(
            &self.ws,
            &[
                "decisions",
                "record",
                NAME,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                &subject,
                "--by",
                "session",
            ],
        );
        d["id"].as_str().unwrap().to_string()
    }

    /// `director` reverses `NAME`'s decision `id`.
    fn reverse_in_director(&self, id: &str) -> Out {
        self.host.run(
            &self.ws,
            &[
                "decisions",
                "reverse",
                NAME,
                id,
                "--in",
                "director",
                "--by",
                "session",
                "--reason",
                "wrong call",
            ],
        )
    }
}

/// Recording a reversal, an answer or a pass-up also writes its pointer
/// in the index, create-only and before the record itself, so a record
/// is never in the bucket without one.
#[test]
fn recording_an_aimed_record_writes_its_pointer_first() {
    let a = Aimed::new();
    let p = a.prefix();
    let mut want = vec![
        pointer_key(&a.name_id, &p, "director", &a.reversal),
        pointer_key(&a.name_id, &p, "manager", &a.passup),
        pointer_key(&a.name_id, &p, "director", &a.answer),
    ];
    want.sort();
    assert_eq!(a.s3.keys_under(INDEX_ROOT), want);

    // A second reversal, watched request by request.
    let j2 = a.judge("e");
    a.s3.clear_requests();
    let out = a.reverse_in_director(&j2);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let id = out.json()["id"].as_str().unwrap().to_string();
    let pointer = pointer_key(&a.name_id, &p, "director", &id);
    let object = format!("{p}/director/ctx/koto/aimed/{}/{id}", a.name_id);
    let puts: Vec<_> =
        a.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && (r.key == pointer || r.key == object))
            .collect();
    assert_eq!(
        puts.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        [pointer.as_str(), object.as_str()],
        "the pointer goes first"
    );
    assert!(
        puts.iter().all(|r| r.if_none_match.as_deref() == Some("*")),
        "both writes are create-only: {puts:?}"
    );
}

/// A backfill writes the pointer of every aimed record already in the
/// bucket, then the object recording that it finished.
#[test]
fn a_backfill_writes_every_missing_pointer_then_its_marker() {
    let a = Aimed::new();
    let written = a.s3.keys_under(INDEX_ROOT);
    assert_eq!(written.len(), 3, "{written:?}");
    // Records from before the index have no pointer.
    for k in &written {
        a.s3.remove(k);
    }
    assert!(a.s3.object(INDEX_COMPLETE).is_none());
    a.backfill();
    assert_eq!(
        a.s3.keys_under(&format!("{INDEX_ROOT}{}/", a.name_id)),
        written
    );
    assert!(a.s3.object(INDEX_COMPLETE).is_some(), "no marker");
    // A second run writes nothing new and keeps the marker.
    a.backfill();
    assert_eq!(
        a.s3.keys_under(&format!("{INDEX_ROOT}{}/", a.name_id)),
        written
    );
    assert!(a.s3.object(INDEX_COMPLETE).is_some());
}

/// On a store that isn't backfilled the reads keep the sweep: each one
/// lists every unrelated session's aimed area. Once backfilled they read
/// no unrelated session at all, however many the store holds, and print
/// the same bytes.
#[test]
fn a_backfilled_store_reads_no_unrelated_session_and_prints_the_same() {
    let a = Aimed::new();
    let held = a.reads();
    a.leave_aimed_in_bucket();

    // Not backfilled: pointers exist for these records, but without the
    // marker a reader can't trust a miss, so it sweeps.
    a.s3.clear_requests();
    let swept = a.reads();
    assert_eq!(swept, held, "the sweep's output");
    assert!(
        !touched(&a.s3, &a.others).is_empty(),
        "a read of a store that isn't backfilled sweeps"
    );

    a.backfill();
    a.s3.clear_requests();
    let indexed = a.reads();
    assert_eq!(indexed, held, "the index's output");
    assert_eq!(
        touched(&a.s3, &a.others),
        Vec::<String>::new(),
        "a backfilled read touched unrelated sessions"
    );
}

/// An import carries the source's aimed records into the bucket under
/// the new copy, and writes their pointers too, so a backfilled store's
/// reads find them as the sweep does.
#[test]
fn an_import_writes_the_pointers_of_the_aimed_records_it_carries() {
    let a = Aimed::new();
    a.backfill();
    let ws2 = mk(a._shared.path().join("ws2"));
    std::fs::write(ws2.join(TEMPLATE_FILE), TEMPLATE).unwrap();
    let from = a.ws.to_str().unwrap();
    let out = a.host.run(
        &ws2,
        &[
            "session", "import", "director", "--from", from, "--as", "copy",
        ],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let p2 = prefix_of(&ws2);
    let mut want = vec![
        pointer_key(&a.name_id, &p2, "copy", &a.reversal),
        pointer_key(&a.name_id, &p2, "copy", &a.answer),
    ];
    want.sort();
    assert_eq!(
        a.s3.keys_under(&format!("{INDEX_ROOT}{}/{p2}/", a.name_id)),
        want
    );
}

/// A pointer whose record never landed (its PUT failed after the pointer
/// was written) or whose holder this host doesn't hold changes nothing a
/// read prints.
#[test]
fn a_pointer_without_its_record_changes_nothing() {
    let a = Aimed::new();
    let held = a.reads();
    a.leave_aimed_in_bucket();
    a.backfill();
    let p = a.prefix();
    // `other-0` is held here but holds no such record; `ghost` isn't held.
    a.s3.put(&pointer_key(&a.name_id, &p, "other-0", "000000000099"), b"");
    a.s3.put(&pointer_key(&a.name_id, &p, "ghost", "000000000001"), b"");
    a.s3.put(
        &pointer_key(&a.name_id, "0123456789abcdef", "director", "000000000042"),
        b"",
    );
    assert_eq!(a.reads(), held);
}

/// A failed PUT of the record after its pointer landed leaves a pointer
/// alone, and the reads print what they printed before the attempt.
#[test]
fn a_failed_record_put_after_its_pointer_prints_as_before() {
    let a = Aimed::new();
    let j2 = a.judge("e");
    a.backfill();
    let held = a.reads();
    let shown = a.host.ok(&a.ws, &["decisions", "show", NAME, &j2]);
    // `director` holds the reversal and the answer, so its next record
    // takes the id after the later of them.
    let last: u64 = a.reversal.clone().max(a.answer.clone()).parse().unwrap();
    let next = format!("{:012}", last + 1);
    let object = format!(
        "{}/director/ctx/koto/aimed/{}/{next}",
        a.prefix(),
        a.name_id
    );
    a.s3.fail("PUT", &object, 500);
    let out = a.reverse_in_director(&j2);
    assert_ne!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    a.s3.clear_faults();
    assert!(a.s3.object(&object).is_none(), "the record landed");
    let dangling = pointer_key(&a.name_id, &a.prefix(), "director", &next);
    assert!(a.s3.object(&dangling).is_some(), "no dangling pointer");
    assert_eq!(a.reads(), held);
    assert_eq!(a.host.ok(&a.ws, &["decisions", "show", NAME, &j2]), shown);
}

/// The state file key `session` has in `prefix`.
fn state_key(prefix: &str, session: &str) -> String {
    format!("{prefix}/{session}/koto-{session}.state.jsonl")
}

/// Blank the session id in the header line of `session`'s local state
/// file, as a copy made before headers carried it reads.
fn forget_local_id(host: &Host, session: &str) {
    let path = host
        .home
        .join(".koto/sessions")
        .join(session)
        .join(format!("koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let (head, rest) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(head).unwrap();
    header["session_id"] = serde_json::json!("");
    std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
}

/// A local session whose header names no id has it read from its bucket
/// state object at most once per read, however many passes the printing
/// makes, and not at all when its listing holds nothing.
#[test]
fn a_session_with_no_local_id_is_resolved_at_most_once_per_read() {
    for backfilled in [false, true] {
        let a = Aimed::new();
        if backfilled {
            a.backfill();
        }
        let held = a.reads();
        a.leave_aimed_in_bucket();
        let mut blank = a.others.clone();
        blank.extend(["director", "manager", NAME].map(String::from));
        for s in &blank {
            forget_local_id(&a.host, s);
        }
        let p = a.prefix();
        let reads: [&[&str]; 2] = [
            &["decisions", "show", NAME, &a.judgment],
            &[
                "decisions",
                "list",
                NAME,
                "--kind",
                "escalate",
                "--format",
                "v1",
            ],
        ];
        for (args, want) in reads.iter().zip([&held[0], &held[3]]) {
            a.s3.clear_requests();
            assert_eq!(&a.host.ok(&a.ws, args), want, "{args:?}");
            let gets: Vec<String> =
                a.s3.requests()
                    .into_iter()
                    .filter(|r| r.method == "GET" && r.list_prefix.is_none())
                    .map(|r| r.key)
                    .collect();
            for s in &blank {
                let n = gets.iter().filter(|k| **k == state_key(&p, s)).count();
                assert!(n <= 1, "{args:?}: {s}'s state object read {n} times");
            }
            for s in &a.others {
                let n = gets.iter().filter(|k| **k == state_key(&p, s)).count();
                assert_eq!(n, 0, "{args:?}: {s} holds nothing, yet was read {n} times");
            }
        }
    }
}

/// The read-deadline refusal a run printed: its stdout is that one JSON
/// line, `code` `read_deadline`, and nothing else.
fn deadline_refusal(out: &Out) -> serde_json::Value {
    match serde_json::from_str::<serde_json::Value>(out.stdout.trim_end()) {
        Ok(v) if v["code"] == "read_deadline" => v,
        _ => panic!(
            "expected stdout to be only the read-deadline refusal (the bucket didn't answer \
             for its sessions in time), exit {:?}\nstdout: {}\nstderr: {}",
            out.code, out.stdout, out.stderr
        ),
    }
}

/// koto#846: a read-only decisions command ends within the bound its
/// caller sets with `--deadline-secs`, however slowly the bucket answers.
/// Past it the command prints only an error naming the cause, and exits 4. Before the fix nothing bounded the read as a
/// whole: a listing the bucket never answered held `show` and `list` for
/// as long as the transport's own timeouts and retries took, and a store's
/// worth of slow listings for hours.
#[test]
fn a_read_past_its_deadline_exits_4_naming_the_unanswered_sessions() {
    use std::time::{Duration, Instant};

    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path());
    let host = Host::new(&s3);
    host.ok(&ws, &["init", NAME, "--template", TEMPLATE_FILE]);
    for i in 0..UNRELATED {
        host.ok(
            &ws,
            &["init", &format!("other-{i}"), "--template", TEMPLATE_FILE],
        );
    }
    let out = host.record(&ws, "what=a");
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);

    let show = ["decisions", "show", NAME, "000000000001"];
    let list = ["decisions", "list", NAME, "--format", "v1"];
    let open = ["decisions", "open", "--person", "owner"];
    // Not a question's identity: the refusal is the same with the flag.
    let content = ["decisions", "content", "read", "w/000000000001"];

    // A healthy bucket: the flag changes neither the output nor the exit.
    for args in [&show[..], &list[..], &open[..], &content[..]] {
        let plain = host.run(&ws, args);
        let bounded: Vec<&str> = args
            .iter()
            .copied()
            .chain(["--deadline-secs", "60"])
            .collect();
        let bounded = host.run(&ws, &bounded);
        assert_eq!(
            (bounded.code, &bounded.stdout),
            (plain.code, &plain.stdout),
            "{args:?} with --deadline-secs\n{}",
            bounded.stderr
        );
    }

    // The bucket never answers a listing of the named session's decisions.
    s3.stall(
        "LIST",
        &format!("{}/{NAME}/ctx/koto/decisions/", prefix_of(&ws)),
        Duration::from_secs(60),
    );
    for args in [&show[..], &list[..]] {
        let bounded: Vec<&str> = args
            .iter()
            .copied()
            .chain(["--deadline-secs", "2"])
            .collect();
        let started = Instant::now();
        let out = host.run(&ws, &bounded);
        let took = started.elapsed();
        let refusal = deadline_refusal(&out);
        assert!(
            took < Duration::from_secs(10),
            "{args:?} took {took:?} under a 2 s deadline"
        );
        assert_eq!(out.code, Some(4), "{args:?}\n{}", out.stderr);
        assert_eq!(refusal["command"], args[..2].join(" "), "{refusal}");
        assert_eq!(refusal["deadline_secs"], 2, "{refusal}");
        assert_eq!(refusal["sessions_unanswered"], 1, "{refusal}");
        let message = refusal["error"].as_str().unwrap();
        assert!(
            message.contains("the bucket didn't answer for 1 of the 1 sessions"),
            "{message}"
        );
    }
}
