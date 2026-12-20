//! `koto session needed` keeps a path while a session under it holds the
//! only copy of a removed child's undecided item, on either backend (issue
//! 1106). Under the cloud backend that copy is in the bucket alone.
//!
//! Every test runs the real binary in throwaway homes, the cloud backend
//! against the stand-in bucket of `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use fleet_home::{workspace_prefix, Home, Out, BUCKET, TEMPLATE};

/// One koto home on one backend.
struct Host {
    home: Home,
    cloud: bool,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str, cloud: bool) -> Self {
        Host {
            home: Home::new(s3, machine),
            cloud,
        }
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut all = env.to_vec();
        if !self.cloud {
            all.push(("KOTO_SESSION_BACKEND", "local"));
        }
        self.home.run_env(&all, args)
    }

    fn ok_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.run_env(env, args);
        assert_eq!(
            out.code,
            Some(0),
            "cloud={} {args:?}\n{}\n{}",
            self.cloud,
            out.stdout,
            out.stderr
        );
        out
    }

    fn ok(&self, args: &[&str]) -> Out {
        self.ok_env(&[], args)
    }

    /// Start `name` in this home's workspace, with `env` set.
    fn init(&self, env: &[(&str, &str)], name: &str) {
        let template = self.home.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        self.ok_env(
            env,
            &["init", name, "--template", template.to_str().unwrap()],
        );
    }

    /// Start `name` under an anchor that `parent`, of this workspace,
    /// dispatched.
    fn child(&self, name: &str, parent: &str) {
        let prefix = workspace_prefix(&self.home.ws);
        let harness = format!("--harness-session=h-{name}");
        let opened = self.ok_env(
            &[
                ("KOTO_DISPATCHER_ANCHOR", parent),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ],
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        let anchor = opened
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout));
        self.init(&[("KOTO_ANCHOR", anchor)], name);
    }

    /// Raise a question in `session` to whoever is responsible for it; its
    /// identity.
    fn raise(&self, session: &str) -> String {
        let out = self
            .ok(&[
                "decisions",
                "record",
                session,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=q1",
                "--subject",
                "text=q1?",
                "--by",
                "session",
            ])
            .json();
        format!(
            "{}/{}",
            out["decision"]["session"]["id"].as_str().unwrap(),
            out["id"].as_str().unwrap()
        )
    }

    fn finish(&self, name: &str) {
        self.ok(&["next", name, "--no-cleanup"]);
    }

    /// `koto session needed [flags] <workspace>`: its exit code and answer,
    /// the last line of stderr on exit 2 and of stdout otherwise.
    fn needed(&self, flags: &[&str]) -> (Option<i32>, String) {
        let mut args = vec!["session", "needed"];
        args.extend_from_slice(flags);
        args.push(self.home.ws.to_str().unwrap());
        let out = self.run_env(&[], &args);
        let text = if out.code == Some(2) {
            &out.stderr
        } else {
            &out.stdout
        };
        (out.code, text.lines().last().unwrap_or("").to_string())
    }
}

/// A removed child's undecided question, left only as its parent's copy,
/// keeps the path on both backends: while the parent runs, which only
/// `--owner-ended` would release, and once it has finished.
#[test]
fn a_removed_childs_question_keeps_the_path_on_either_backend() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init(&[], "cp");
        host.child("cpw", "cp");
        let question = host.raise("cpw");
        host.ok(&["session", "cleanup", "cpw", "--force"]);

        let kept = (
            Some(1),
            format!(
                "needed: session cp has undecided question {question} for no reachable session"
            ),
        );
        assert_eq!(
            host.needed(&["--owner-ended"]),
            kept,
            "cloud={cloud}, cp running, --owner-ended"
        );
        host.finish("cp");
        for flags in [&[][..], &["--owner-ended"][..]] {
            assert_eq!(
                host.needed(flags),
                kept,
                "cloud={cloud}, cp finished, {flags:?}"
            );
        }
    }
}
