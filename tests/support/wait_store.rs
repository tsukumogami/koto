//! A local koto store in a temporary directory, for the wait read's cost,
//! reader-parity and compatibility tests.
//!
//! Every command runs with `HOME`, `KOTO_HOME` and `KOTO_SESSIONS_BASE`
//! inside the directory, from the directory, with the anchor, harness and
//! authority variables removed, so nothing reads or writes outside it.
//!
//! Include it beside `koto_command.rs`:
//!
//! ```ignore
//! #[path = "support/koto_command.rs"]
//! mod koto_command;
//! #[path = "support/wait_store.rs"]
//! mod wait_store;
//! ```

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::Value;

/// A commit sha a `checks` item names.
pub const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// Two states: `work` takes `verdict`, goes back to `work` on `again` and
/// to the terminal `done` on `finish`.
pub const DEFINITION: &str = r#"---
name: wf
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      verdict:
        type: enum
        values: [again, finish]
        required: true
    transitions:
      - target: work
        when:
          verdict: again
      - target: done
        when:
          verdict: finish
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// Variables a run must not inherit: the caller's anchor, harness and
/// authority, which would point koto at the caller's own sessions.
const CLEARED: [&str; 6] = [
    "KOTO_ANCHOR",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_DISPATCHER_ANCHOR",
];

pub struct Store {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
}

impl Store {
    pub fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        Store { _tmp: tmp, root }
    }

    pub fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn state_file(&self, name: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    /// Point `cmd` at this store, from its root.
    pub fn setup<'c>(&self, cmd: &'c mut std::process::Command) -> &'c mut std::process::Command {
        cmd.current_dir(&self.root)
            .env("HOME", &self.root)
            .env("KOTO_HOME", self.root.join("koto-home"))
            .env("KOTO_SESSIONS_BASE", self.sessions());
        for name in CLEARED {
            cmd.env_remove(name);
        }
        cmd
    }

    /// This build of koto, pointed at the store.
    pub fn koto(&self) -> std::process::Command {
        let mut cmd = crate::koto_command::koto_std();
        self.setup(&mut cmd);
        cmd
    }

    /// Run `cmd` with `args`, require exit `code`, and return stdout.
    pub fn output(&self, mut cmd: std::process::Command, args: &[&str], code: i32) -> String {
        let out = cmd.args(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "koto {args:?}: stdout {} stderr {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Run this build with `args`, require exit 0, and parse stdout as one
    /// JSON object.
    pub fn run(&self, args: &[&str]) -> Value {
        let out = self.output(self.koto(), args, 0);
        serde_json::from_str(out.trim())
            .unwrap_or_else(|e| panic!("koto {args:?} printed no JSON ({e}): {out}"))
    }

    /// Create session `name` from [`DEFINITION`].
    pub fn init(&self, name: &str) {
        let mut cmd = self.koto();
        let mut child = cmd
            .args(["init", name, "--from-stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(DEFINITION.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success(), "init {name}");
    }

    /// Submit `verdict` to `name`. The tick keeps the session when it
    /// reaches the terminal state, so a wait can name it as ended.
    pub fn verdict(&self, name: &str, verdict: &str) {
        let data = format!(r#"{{"verdict":"{verdict}"}}"#);
        self.run(&["next", name, "--with-data", &data, "--no-cleanup"]);
    }

    /// Open the root anchor for harness session `h`.
    pub fn open_anchor(&self, h: &str) {
        self.output(
            self.koto(),
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                h,
                "--source",
                "startup",
            ],
            0,
        );
    }

    /// `wait set <name> --items <items>`, with `KOTO_ANCHOR` set to
    /// `anchor` when one is given; the read it prints.
    pub fn set(&self, name: &str, items: &Value, anchor: Option<&str>) -> Value {
        let mut cmd = self.koto();
        if let Some(anchor) = anchor {
            cmd.env("KOTO_ANCHOR", anchor);
        }
        let out = self.output(
            cmd,
            &["wait", "set", name, "--items", &items.to_string()],
            0,
        );
        serde_json::from_str(out.trim()).unwrap()
    }

    /// `wait show <name> --format v1`.
    pub fn show(&self, name: &str) -> Value {
        self.run(&["wait", "show", name, "--format", "v1"])
    }

    /// Raise a typed `ask` need in `name`, to the owner, citing an
    /// undecided attempt recorded first; its identity.
    pub fn raise_typed(&self, name: &str) -> String {
        let attempt = self.run(&[
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide which queue",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ]);
        let basis = format!("{name}:{}", attempt["id"].as_str().unwrap());
        let need = self.root.join("need.json");
        std::fs::write(
            &need,
            serde_json::json!({"need_kind": "ask", "context": "c", "problem": "p", "options": [
                {"label": "yes", "meaning": "confirmed", "reason": "r"},
                {"label": "no", "meaning": "declined", "reason": "r"},
            ]})
            .to_string(),
        )
        .unwrap();
        let v = self.run(&[
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Which queue?",
            "--subject",
            "text=the default ships unless the owner says otherwise",
            "--subject",
            "recipient=person:owner",
            "--need-file",
            need.to_str().unwrap(),
            "--basis",
            &basis,
            "--by",
            "session",
        ]);
        std::fs::remove_file(&need).unwrap();
        let id = v["id"].as_str().unwrap();
        let sid = v["decision"]["session"]["id"].as_str().unwrap();
        format!("{sid}/{id}")
    }

    /// The log lines of `name`, header first.
    pub fn lines(&self, name: &str) -> Vec<Value> {
        read_lines(&self.state_file(name))
    }
}

pub fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// A `checks` item with no signal.
pub fn checks_item() -> Value {
    serde_json::json!({"kind": "checks", "ref": SHA, "checks": ["build"]})
}

/// A `checks` item armed by task `task`.
pub fn checks_task_item(task: &str) -> Value {
    serde_json::json!({
        "kind": "checks", "ref": SHA, "checks": ["build"],
        "signal": {"kind": "task", "id": task},
    })
}
