//! The change signal as another program meets it: `koto session dir --json`
//! says where the file is, and each command that changes a session appends
//! one line there, naming the anchors whose reads can differ. The line's own
//! format is unit-tested in `src/engine/change_signal.rs`.

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use assert_fs::TempDir;
use serde_json::{json, Value};

struct Env {
    tmp: TempDir,
}

impl Env {
    fn new() -> Self {
        Env {
            tmp: TempDir::new().unwrap(),
        }
    }

    fn try_koto(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = koto_command::koto();
        for name in [
            "CLAUDE_CODE_SESSION_ID",
            "KOTO_ANCHOR",
            "KOTO_DISPATCHER_ANCHOR",
            "KOTO_AGENT_ID",
            "KOTO_AUTHORITY",
            "KOTO_RUN_MODE",
            "KOTO_SESSIONS_BASE",
            "KOTO_SESSION_BACKEND",
            "KOTO_TICK_SESSION",
        ] {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.tmp.path())
            .env("HOME", self.tmp.path())
            .env("KOTO_HOME", self.tmp.path().join("koto"))
            .args(args)
            .output()
            .unwrap()
    }

    fn koto(&self, args: &[&str]) -> String {
        let out = self.try_koto(args);
        assert!(
            out.status.success(),
            "koto {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn file(&self) -> PathBuf {
        let report: Value =
            serde_json::from_str(&self.koto(&["session", "dir", "--json"])).unwrap();
        assert_eq!(report["changes"]["version"], 1, "{report}");
        PathBuf::from(report["changes"]["path"].as_str().unwrap())
    }

    /// The lines `args` appended.
    fn lines_of(&self, args: &[&str]) -> Vec<Value> {
        let file = self.file();
        let before = std::fs::read_to_string(&file).unwrap_or_default().len();
        self.koto(args);
        std::fs::read_to_string(&file).unwrap_or_default()[before..]
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn open(&self, id: &str, by: Option<&str>) {
        let mut args = vec!["session", "anchor", "open", "--harness-session", id];
        args.extend(["--source", "startup"]);
        if let Some(by) = by {
            args.extend(["--dispatched-by", by]);
        }
        self.koto(&args);
    }

    /// `args`, which raise a question from `anchor`.
    fn raise(&self, anchor: &str) -> Vec<Value> {
        let need = self.tmp.path().join("need.json");
        let content = json!({
            "need_kind": "action", "context": "A trial.", "problem": "It can't go on.",
            "options": [{"label": "Yes", "meaning": "done", "reason": "Ready."}, {"label": "No", "meaning": "declined", "reason": "Can wait."}],
        });
        std::fs::write(&need, content.to_string()).unwrap();
        self.lines_of(&[
            "decisions",
            "record",
            anchor,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--need-file",
            need.to_str().unwrap(),
            "--by",
            "person:owner",
            "--surface",
            "terminal",
            "--reason",
            "asked",
            "--subject",
            "question=colour",
            "--subject",
            "text=Which colour?",
            "--subject",
            "recipient=person:owner",
        ])
    }
}

#[test]
fn a_raise_is_one_line_naming_every_tree_it_shows_in() {
    let env = Env::new();
    env.open("top", None);
    env.open("mid", Some("anchor-top"));
    env.open("low", Some("anchor-mid"));
    let got = env.raise("anchor-low");
    assert_eq!(got.len(), 1, "{got:?}");
    let change = &got[0]["changes"][0];
    assert_eq!(change["session"], "anchor-low");
    assert!(change["kinds"]
        .as_array()
        .unwrap()
        .contains(&json!("question")));
    assert_eq!(change["anchors"], json!(["anchor-low"]));
    assert_eq!(change["above"], json!(["anchor-mid", "anchor-top"]));
}

#[test]
fn a_mode_and_a_wait_each_have_their_kind() {
    let env = Env::new();
    env.open("top", None);
    let mode = env.lines_of(&[
        "session", "mode", "set", "--mode", "auto", "--by", "person", "--label", "x", "top",
    ]);
    assert_eq!(mode.len(), 1, "{mode:?}");
    assert_eq!(mode[0]["changes"][0]["kinds"], json!(["mode"]));
    let items = r#"[{"kind":"time","at":"2099-01-01T00:00:00Z"}]"#;
    let wait = env.lines_of(&["wait", "set", "anchor-top", "--items", items]);
    assert_eq!(wait.len(), 1, "{wait:?}");
    assert_eq!(wait[0]["changes"][0]["session"], "anchor-top");
    let kinds = wait[0]["changes"][0]["kinds"].as_array().unwrap();
    assert!(kinds.contains(&json!("wait")), "{kinds:?}");
}

/// Reads and refused commands change nothing, so nothing is announced.
#[test]
fn a_read_or_a_refused_command_has_no_line() {
    let env = Env::new();
    env.open("top", None);
    assert!(env
        .lines_of(&["decisions", "open", "--at", "anchor-top"])
        .is_empty());
    let file = env.file();
    let before = std::fs::read(&file).unwrap();
    let out = env.try_koto(&["wait", "set", "anchor-top", "--items", "[{}]"]);
    assert!(!out.status.success());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

/// A place koto can't append to costs the line, never the command.
#[test]
fn a_folder_in_the_files_place_fails_no_command() {
    let env = Env::new();
    env.open("top", None);
    let file = env.file();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    env.koto(&[
        "session", "mode", "set", "--mode", "auto", "--by", "person", "--label", "x", "top",
    ]);
    assert!(file.is_dir());
}
