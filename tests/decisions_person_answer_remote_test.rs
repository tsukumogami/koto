//! A person's verified answer read from a copy of its session that this
//! host didn't record it in (PRD R68): a copy brought in by `koto session
//! import`, and one brought down by a pull from shared storage. Both read
//! it as a remote session's answer, though the entry's stored bytes are
//! the original's; the host that recorded it still reads it verified after
//! its session has synced. Runs against the in-process S3 endpoint in
//! `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use prompt_fixture as fx;
use serde_json::Value;

const BUCKET: &str = "koto-person-answer";
const TEMPLATE_FILE: &str = "work.md";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const RAISER: &str = "raiser";
const ANSWERER: &str = "answerer";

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

fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

fn workspace(dir: PathBuf) -> PathBuf {
    let ws = mk(dir);
    std::fs::write(ws.join(TEMPLATE_FILE), TEMPLATE).unwrap();
    ws
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// One simulated host: its own `HOME` and template cache.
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

    fn run(&self, ws: &Path, harness: Option<&str>, args: &[&str]) -> Out {
        let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(ws)
            .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
            .env("HOME", &self.home)
            .env(
                koto_command::TEST_ACCOUNT_HOME,
                koto_command::test_account_home(),
            )
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        if let Some(h) = harness {
            cmd.env("CLAUDE_CODE_SESSION_ID", h);
        }
        let o = cmd.output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn ok(&self, ws: &Path, harness: Option<&str>, args: &[&str]) -> Value {
        let out = self.run(ws, harness, args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out.json()
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.home.join(".koto/sessions").join(name)
    }
}

/// The answer as recorded: its id, and the path of its file relative to
/// the answering session's directory.
struct Answer {
    id: String,
    question: String,
    rel: PathBuf,
}

/// On `host` in `ws`: raise a question in the raiser, store its content,
/// install the accepted fixture as harness A's record and record a person's
/// answer from the answerer citing it.
fn record_verified_answer(host: &Host, ws: &Path) -> Answer {
    record_verified_answer_after(host, ws, "")
}

/// [`record_verified_answer`], with `before` ahead of the card's lines in the
/// record.
fn record_verified_answer_after(host: &Host, ws: &Path, before: &str) -> Answer {
    for name in [RAISER, ANSWERER] {
        host.ok(ws, None, &["init", name, "--template", TEMPLATE_FILE]);
    }
    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let content = fx::content(&question, &labels);
    let packet = format!("packet={}", fx::packet(&content));
    // An ask reaching a person cites the raiser's own undecided attempt
    // (DESIGN-typed-needs.md, Decision 6).
    let attempt = host.ok(
        ws,
        None,
        &[
            "decisions",
            "record",
            RAISER,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide which-way",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ],
    );
    let basis = format!("{RAISER}:{}", attempt["id"].as_str().unwrap());
    let q = host.ok(
        ws,
        None,
        &[
            "decisions",
            "record",
            RAISER,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which-way",
            "--subject",
            "text=which way?",
            "--subject",
            "recipient=person:owner",
            "--subject",
            &packet,
            "--basis",
            &basis,
            "--by",
            "session",
        ],
    );
    let qid = q["id"].as_str().unwrap().to_string();
    let qsid = q["decision"]["session"]["id"].as_str().unwrap().to_string();
    let file = ws.join("content.json");
    std::fs::write(&file, &content).unwrap();
    let written = host.ok(
        ws,
        None,
        &[
            "decisions",
            "content",
            "write",
            RAISER,
            &qid,
            "--file",
            file.to_str().unwrap(),
        ],
    );
    let header = written["prompt_header"].as_str().unwrap();
    fx::install(
        &fx::harness(),
        &format!("{before}{}", fx::render(&lines, &fx::harness(), &[header])),
    );
    let pointer = format!("{}/{}/1", fx::harness(), fx::CALL);
    let answer = host.ok(
        ws,
        Some(fx::harness().as_str()),
        &[
            "decisions",
            "answer",
            RAISER,
            &qid,
            "--in",
            ANSWERER,
            "--by",
            "person:owner",
            "--prompt",
            &pointer,
        ],
    );
    let id = answer["id"].as_str().unwrap().to_string();
    let shown = host.ok(ws, None, &["decisions", "show", ANSWERER, &id]);
    assert_eq!(shown["reading"], "verified");
    assert_eq!(shown["decision"]["prompt"]["mark"]["value"], "verified");
    assert_eq!(shown["decision"]["prompt"]["mark"]["source"], "observed");
    Answer {
        id,
        question: answer["question"].as_str().unwrap().to_string(),
        rel: PathBuf::from("ctx/koto/aimed")
            .join(qsid)
            .join(answer["id"].as_str().unwrap()),
    }
}

fn assert_remote(shown: &Value) {
    assert_eq!(shown["reading"], "a remote session's answer", "{shown}");
    assert_eq!(shown["decision"]["prompt"]["mark"]["value"], "remote");
    assert_eq!(shown["decision"]["prompt"]["mark"]["source"], "observed");
    assert_ne!(shown["reading"], "verified");
}

#[test]
fn an_imported_copy_reads_the_answer_as_a_remote_sessions_answer() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let first = Host::new(&s3);
    let shared = tempfile::TempDir::new().unwrap();
    let ws_a = workspace(shared.path().join("ws-a"));
    let answer = record_verified_answer(&first, &ws_a);

    let second = Host::new(&s3);
    let ws_b = workspace(shared.path().join("ws-b"));
    let compiled = second.run(&ws_b, None, &["template", "compile", TEMPLATE_FILE]);
    assert_eq!(compiled.code, Some(0), "{}", compiled.stderr);
    second.ok(
        &ws_b,
        None,
        &[
            "session",
            "import",
            ANSWERER,
            "--from",
            ws_a.to_str().unwrap(),
        ],
    );
    let original = std::fs::read(first.session_dir(ANSWERER).join(&answer.rel)).unwrap();
    let imported = std::fs::read(second.session_dir(ANSWERER).join(&answer.rel)).unwrap();
    assert_eq!(original, imported, "the entry's stored bytes differ");
    // The host-local note that marks an answer verified here stays behind:
    // it sits outside the copy's context and manifest.
    assert!(first
        .session_dir(ANSWERER)
        .join("koto-verified-here")
        .is_file());
    assert!(!second
        .session_dir(ANSWERER)
        .join("koto-verified-here")
        .exists());

    assert_remote(&second.ok(&ws_b, None, &["decisions", "show", ANSWERER, &answer.id]));
    let listed = second.ok(
        &ws_b,
        None,
        &["decisions", "list", ANSWERER, "--format", "v1"],
    );
    let entry = listed["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == answer.id.as_str())
        .unwrap_or_else(|| panic!("the imported copy lists no answer: {listed}"))
        .clone();
    assert_remote(&entry);
}

#[test]
fn a_copy_imported_on_the_recording_host_reads_remote() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3);
    let shared = tempfile::TempDir::new().unwrap();
    let ws_a = workspace(shared.path().join("ws-a"));
    let answer = record_verified_answer(&host, &ws_a);

    let ws_b = workspace(shared.path().join("ws-b"));
    let compiled = host.run(&ws_b, None, &["template", "compile", TEMPLATE_FILE]);
    assert_eq!(compiled.code, Some(0), "{}", compiled.stderr);
    host.ok(
        &ws_b,
        None,
        &[
            "session",
            "import",
            ANSWERER,
            "--from",
            ws_a.to_str().unwrap(),
            "--as",
            "copy",
        ],
    );
    // The body names the answerer, but the copy's own directory holds no
    // note, so the copy reads remote on the very host that checked it.
    assert!(!host.session_dir("copy").join("koto-verified-here").exists());
    assert_remote(&host.ok(&ws_b, None, &["decisions", "show", "copy", &answer.id]));
    let shown = host.ok(&ws_a, None, &["decisions", "show", ANSWERER, &answer.id]);
    assert_eq!(shown["reading"], "verified");
}

#[test]
fn a_pulled_copy_reads_remote_and_the_recording_host_still_reads_verified() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let shared = tempfile::TempDir::new().unwrap();
    let ws = workspace(shared.path().join("ws"));
    let first = Host::new(&s3);
    let answer = record_verified_answer(&first, &ws);

    let second = Host::new(&s3);
    let pulled = second.run(
        &ws,
        None,
        &["session", "resolve", ANSWERER, "--keep", "remote"],
    );
    assert_eq!(pulled.code, Some(0), "{}\n{}", pulled.stdout, pulled.stderr);
    let original = std::fs::read(first.session_dir(ANSWERER).join(&answer.rel)).unwrap();
    let copy = std::fs::read(second.session_dir(ANSWERER).join(&answer.rel)).unwrap();
    assert_eq!(original, copy, "the entry's stored bytes differ");
    assert_remote(&second.ok(&ws, None, &["decisions", "show", ANSWERER, &answer.id]));

    // The recording host, after its session has synced (and pulled back
    // what the bucket holds), still reads the answer verified.
    let pulled = first.run(
        &ws,
        None,
        &["session", "resolve", ANSWERER, "--keep", "remote"],
    );
    assert_eq!(pulled.code, Some(0), "{}\n{}", pulled.stdout, pulled.stderr);
    let shown = first.ok(&ws, None, &["decisions", "show", ANSWERER, &answer.id]);
    assert_eq!(shown["reading"], "verified");
    assert_eq!(shown["decision"]["prompt"]["mark"]["value"], "verified");
}

/// An answer from a hosted session reads and closes on the recording host and
/// in a second home that pulled both sessions exactly as one from a terminal.
#[test]
fn a_hosted_answer_reads_like_one_from_a_terminal_from_a_second_home() {
    let reads = ["terminal", "hosted"].map(|surface| {
        let _records = fx::Records::new();
        let before = match surface {
            "hosted" => format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "isSidechain": false,
                    "sessionId": fx::harness(),
                    "promptSource": "sdk",
                    "message": {"role": "user", "content": "go on"},
                })
            ),
            _ => String::new(),
        };
        let s3 = FakeS3::start(BUCKET);
        let shared = tempfile::TempDir::new().unwrap();
        let ws = workspace(shared.path().join("ws"));
        let first = Host::new(&s3);
        let answer = record_verified_answer_after(&first, &ws, &before);
        let second = Host::new(&s3);
        for name in [RAISER, ANSWERER] {
            let pulled = second.run(&ws, None, &["session", "resolve", name, "--keep", "remote"]);
            assert_eq!(pulled.code, Some(0), "{}\n{}", pulled.stdout, pulled.stderr);
        }
        [&first, &second].map(|host| {
            let shown = host.ok(&ws, None, &["decisions", "show", ANSWERER, &answer.id]);
            assert_eq!(shown["decision"]["decider"]["surface"], surface, "{shown}");
            let history = host.ok(&ws, None, &["decisions", "history", &answer.question]);
            let open = host.ok(&ws, None, &["decisions", "open", "--person", "owner"]);
            serde_json::json!({
                "reading": shown["reading"],
                "open": history["open"],
                "outcome": history["answer"]["outcome"],
                "settled_by": history["answer"]["settled_by"],
                "listed_open": open["questions"].as_array().unwrap().len(),
            })
        })
    });
    let [terminal, hosted] = reads;
    assert_eq!(terminal[0]["reading"], "verified", "{}", terminal[0]);
    assert_eq!(terminal[0]["open"], false, "{}", terminal[0]);
    assert_eq!(terminal[0]["listed_open"], 0, "{}", terminal[0]);
    assert_eq!(
        terminal[1]["reading"], "a remote session's answer",
        "{}",
        terminal[1]
    );
    assert_eq!(hosted, terminal);
}
