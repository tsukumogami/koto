//! A command given a name that can't be a session's, on the cloud backend:
//! it is refused before any bucket request and leaves nothing under the
//! sessions directory (koto#1092). An empty name used to resolve to the
//! sessions directory itself, so the probe of it saved `cloud-check.json`
//! there.
//!
//! Each command runs through the real binary in a scratch `HOME` against
//! `support/fake_s3.rs`, with every inherited `KOTO_*` and `AWS_*` variable
//! removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use koto::session::{local::LocalBackend, SessionBackend};
use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use tempfile::TempDir;

const BUCKET: &str = "koto-invalid-name";

/// Names no session can have. The first three resolve to the sessions
/// directory or its parent when joined to it.
const INVALID: [&str; 6] = ["", ".", "..", "a/..", "../escape", "Bad Name"];

/// Every verb that takes a session name, with `{}` where the name goes.
const VERBS: &[&str] = &[
    "status {}",
    "--workspace 0123456789abcdef status {}",
    "next {}",
    "cancel {}",
    "rewind {}",
    "workflows --children {}",
    "workflows publish --dir /tmp/x --session {}",
    "dashboard {} --once",
    "__run-action {} r",
    "context get {} k",
    "context exists {} k",
    "context list {}",
    "context history {} k",
    "context add {} k",
    "context remove {} k",
    "decisions record {} --with-data {\"choice\":\"c\",\"rationale\":\"r\"}",
    "decisions list {}",
    "decisions list {} --format v1",
    "decisions show {} 000000000001",
    "decisions chain {}",
    "decisions raised {}",
    "decisions open --at {}",
    "decisions attempts --in {}",
    "decisions attempts --at {}",
    "decisions copies --in {}",
    "decisions precedent --person p --chain {}",
    "decisions backfill-copies {}",
    "decisions reverse {} 000000000001 --in s --reason r",
    "decisions reverse s 000000000001 --in {} --reason r",
    "decisions moot {} 000000000001 --in s --reason r",
    "decisions moot s 000000000001 --in {} --reason r",
    "decisions answer {} 000000000001 --in s",
    "decisions answer s 000000000001 --in {}",
    "decisions readdress {} 000000000001 --in s",
    "decisions readdress s 000000000001 --in {}",
    "decisions carry {} 000000000001 --in s",
    "decisions carry s 000000000001 --in {}",
    "decisions settle-on-intent {} 000000000001 --in s",
    "decisions settle-on-intent s 000000000001 --in {}",
    "decisions inherit s/000000000001 --in {}",
    "decisions inherit {}/000000000001 --in s",
    "decisions dismiss s/000000000001 --in {}",
    "decisions dismiss {}/000000000001 --in s",
    "decisions history {}/000000000001",
    "review record {} doc-checks --file /dev/null",
    "decider answer {} --gate g --criterion c --answer pass",
    "decisions content write {} 000000000001 --file /dev/null",
    "overrides list {}",
    "overrides record {} --gate g --rationale r",
    "disputes record {} --gate g --rule r --reason x",
    "session dir {}",
    "session cleanup {}",
    "session resolve {} --keep local",
    "session flush {}",
    "session update {} --intent x",
    "session rebind {}",
    "session pin {} --reason r",
    "session unpin {}",
    "session link {} --dispatched-by x",
    "session hierarchy {}",
    "session chain {}",
    "session origin {}",
    "session reports {}",
    "session start {} --parent p --needs-agent",
    "session start c --parent {} --needs-agent",
    "session anchor observe --anchor {} --key k",
    "session anchor correct --anchor {} --old  --new b",
    "session anchor correct --anchor a --old  --new {}",
    "session import {} --from /tmp/elsewhere",
    "session replace {} --from /tmp/elsewhere --as b",
    "session link s --dispatched-by {}",
    "session link s --adopted-by {}",
    "wait set {} --items [{\"kind\":\"ci\"}]",
    "wait clear {}",
    "wait show {}",
    "workspace prune --root {}",
    "request bind req-00000000-0000-4000-8000-000000000000 leg --child {}",
    "request attach req-00000000-0000-4000-8000-000000000000 leg --session {}",
    "request watch --session {} --timeout-secs 1",
    "init {} --template /nonexistent",
    "init {} --attach-live --template /nonexistent",
    "init {} --koto-leg req-00000000-0000-4000-8000-000000000000:leg --template /nonexistent",
    "init c --parent {} --template /nonexistent",
];

struct Host {
    tmp: TempDir,
    s3: FakeS3,
}

impl Host {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let host = Host {
            tmp,
            s3: FakeS3::start(BUCKET),
        };
        std::fs::create_dir_all(host.sessions()).unwrap();
        std::fs::create_dir_all(host.work()).unwrap();
        host
    }

    fn sessions(&self) -> PathBuf {
        self.tmp.path().join("home/.koto/sessions")
    }

    fn work(&self) -> PathBuf {
        self.tmp.path().join("work")
    }

    fn run(&self, args: &[String]) -> std::process::Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[String]) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            if text.starts_with("KOTO_") || text.starts_with("AWS_") {
                cmd.env_remove(&name);
            }
        }
        cmd.current_dir(self.work())
            .env("HOME", self.tmp.path().join("home"))
            .env("XDG_CACHE_HOME", self.tmp.path().join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        cmd
    }
}

/// Every file and directory under `dir`, by its path from there.
fn entries(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let path = e.path();
            out.push(path.strip_prefix(dir).unwrap().display().to_string());
            if e.file_type().unwrap().is_dir() {
                stack.push(path);
            }
        }
    }
    out.sort();
    out
}

/// What `verb` does wrong with `name`, `None` when it refuses it cleanly.
fn fault(verb: &str, name: &str) -> Option<String> {
    let host = Host::new();
    let args: Vec<String> = verb
        .split(' ')
        .map(|word| word.replacen("{}", name, 1))
        .collect();
    let out = host.run(&args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let left = entries(&host.sessions());
    let requests = host.s3.requests().len();
    let refused = matches!(out.status.code(), Some(1..=3));
    let usage = stderr.contains("Usage: koto");
    if refused && !usage && requests == 0 && left.is_empty() {
        return None;
    }
    Some(format!(
        "koto {args:?}: exit {:?}, {requests} bucket requests, left {left:?} in the sessions \
         directory\n    {}{stderr}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout)
    ))
}

#[test]
fn every_verb_refuses_an_invalid_name_before_any_request_or_write() {
    let faults: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = INVALID
            .iter()
            .map(|name| {
                scope.spawn(move || {
                    VERBS
                        .iter()
                        .filter_map(|verb| fault(verb, name))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    assert!(
        faults.is_empty(),
        "{} runs reached the bucket, wrote or weren't refused:\n{}",
        faults.len(),
        faults.join("\n")
    );
}

/// `koto workflows publish` takes its session from the environment when no
/// flag names it, and an empty variable is an invalid name like any other.
#[test]
fn publish_refuses_an_empty_host_session_from_the_environment() {
    let host = Host::new();
    let args = ["workflows", "publish", "--dir", "/tmp/x"].map(String::from);
    let out = host
        .command(&args)
        .env("KOTO_WORKFLOWS_HOST_SESSION", "")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(host.s3.requests().len(), 0);
    assert!(entries(&host.sessions()).is_empty());
}

/// A refusal keeps the shape the verb's other errors have, so a caller that
/// parses them reads this one too.
#[test]
fn the_refusal_keeps_each_verbs_error_shape() {
    let host = Host::new();
    let run = |line: &str| {
        let args: Vec<String> = line
            .split(' ')
            .map(|w| if w == "{}" { "" } else { w }.to_string())
            .collect();
        let out = host.run(&args);
        let body: serde_json::Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{line}: {e}: {out:?}"));
        (out.status.code().unwrap(), body)
    };
    let (code, body) = run("status {}");
    assert_eq!((code, &body["code"]), (2, &"invalid_session".into()));
    assert_eq!(body["command"], "status");
    assert!(body["error"].is_string(), "{body}");
    let (code, body) = run("next {}");
    assert_eq!(code, 2);
    assert_eq!(body["error"]["code"], "workflow_not_initialized");
    let (code, body) = run("wait show {}");
    assert_eq!((code, &body["v"]), (1, &1.into()));
    assert_eq!(body["error"]["code"], "unknown_session");
    let (code, body) = run("session pin {} --reason r");
    assert_eq!(code, 2);
    assert_eq!(body["error"]["code"], "invalid_session");
    let (code, body) = run("init {} --template /nonexistent");
    assert_eq!((code, &body["command"]), (2, &"init".into()));
    assert!(body["allowed_pattern"].is_string(), "{body}");
    let (code, body) = run("init {} --template /nonexistent --continues p --supersede");
    assert_eq!((code, &body["code"]), (2, &"invalid_usage".into()));
}

/// A run under a letter-led name with a `~` exists: rewinding a batch parent
/// used to rename its children to `<parent>~<N>.<task>`, through the store's
/// `relocate`. The refusal leaves such a run readable and drivable.
#[test]
fn a_run_under_an_epoch_branch_name_is_read_and_driven() {
    let host = Host::new();
    let template = host.work().join("t.md");
    std::fs::write(
        &template,
        "---\nname: t\nversion: \"1.0\"\ninitial_state: work\nstates:\n  work:\n    \
         accepts:\n      marker:\n        type: enum\n        required: true\n        \
         values: [done]\n    transitions:\n      - target: done\n        when:\n          \
         marker: done\n  done:\n    terminal: true\n---\n\n## work\n\nWork.\n\n## done\n\nDone.\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let out = host.run(&args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let json = |text: String| -> serde_json::Value { serde_json::from_str(&text).unwrap() };
    let template = template.to_str().unwrap();
    run(&["init", "parent", "--template", template]);
    let child = ["init", "parent.task", "--template", template];
    run(&[&child[..], &["--parent", "parent"]].concat());
    let name = "parent~1.task";
    LocalBackend::with_base_dir(host.sessions())
        .relocate("parent.task", name)
        .unwrap();

    assert_eq!(json(run(&["status", name]))["current_state"], "work");
    assert_eq!(json(run(&["next", name]))["state"], "work");
    run(&["context", "add", name, "k", "--from-file", template]);
    run(&["context", "exists", name, "k"]);
    assert!(run(&["context", "get", name, "k"]).contains("## work"));
    assert!(run(&["context", "list", name]).contains("\"k\""));
    assert!(run(&["session", "dir", name]).contains(name));
    run(&["session", "flush", name]);
    run(&["decisions", "list", name]);
    let done = json(run(&[
        "next",
        name,
        "--with-data",
        r#"{"marker":"done"}"#,
        "--no-cleanup",
    ]));
    assert_eq!(done["action"], "done", "{done}");
    assert_eq!(json(run(&["rewind", name]))["state"], "work");
    run(&["cancel", name]);
    run(&["session", "cleanup", name]);
    assert!(!host.sessions().join(name).exists());
}
