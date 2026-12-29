//! A session whose log a test can end in an unfinished line, for the tests of
//! the cut and of its mark.
//!
//! The including test also declares `koto_command`, `fake_s3` and
//! `push_fixture`.

use crate::koto_command;
use crate::push_fixture::*;
use koto::session::owed::{self, OwedClass, OwedObject};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};

/// Part of an event's line.
pub const HALF: &[u8] = br#"{"seq":9,"timestamp":"2026-12-27T00:00:"#;
/// The same, cut inside a character of two bytes.
pub const HALF_CHARACTER: &[u8] = b"{\"seq\":9,\"type\":\"caf\xc3";
pub const LOCAL: &[(&str, &str)] = &[("KOTO_SESSION_BACKEND", "local")];
pub const ADD: &[&str] = &["context", "add", "s", "note.md", "--from-file", "note.txt"];
/// Whether the session is under the cloud backend.
pub const BOTH: [bool; 2] = [false, true];

pub struct Session {
    pub f: Fixture,
    cloud: bool,
}

/// A koto command still running. One nobody waited for is ended when it goes
/// out of scope, so a test that fails leaves no process behind.
pub struct Running(Option<Child>);

/// A koto command standing at a stop point.
pub struct Held {
    run: Running,
    at: PathBuf,
}

impl Held {
    /// Let the command go on, and wait for its end.
    pub fn go_on(self) -> Output {
        std::fs::remove_file(&self.at).unwrap();
        self.run.output()
    }

    /// End the command with SIGKILL where it stands.
    pub fn kill(mut self) {
        let mut child = self.run.0.take().unwrap();
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );
        assert!(self.at.exists(), "koto had left its stop point");
    }
}

impl Running {
    fn start(mut cmd: std::process::Command) -> Self {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        Running(Some(cmd.spawn().unwrap()))
    }

    pub fn output(mut self) -> Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Session {
    pub fn new(cloud: bool) -> Self {
        let s = Session {
            f: Fixture::new(),
            cloud,
        };
        if cloud {
            s.f.prefix();
        }
        s.ok(&["init", "s", "--template", "demo.md"]);
        s
    }

    pub fn koto(&self, args: &[&str]) -> Output {
        self.koto_env(args, &[])
    }

    pub fn koto_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut env = if self.cloud { vec![] } else { LOCAL.to_vec() };
        env.extend_from_slice(extra);
        self.f.koto_on(&self.f.host, args, &env)
    }

    pub fn ok(&self, args: &[&str]) -> Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let env = if self.cloud { &[][..] } else { LOCAL };
        self.f.command_on(&self.f.host, args, env)
    }

    /// `koto <args>`, started and standing at the stop point `hold` names. It
    /// goes on once [`Held::go_on`] is called.
    pub fn spawn_held(&self, args: &[&str], hold: &str) -> Held {
        self.hold_at(self.command(args), hold)
    }

    /// [`Session::spawn_held`] with no file able to grow past `room` bytes.
    pub fn spawn_held_with_room(&self, args: &[&str], hold: &str, room: u64) -> Held {
        let mut cmd = self.command(args);
        koto_command::limit_file_size(&mut cmd, room);
        self.hold_at(cmd, hold)
    }

    fn hold_at(&self, mut cmd: std::process::Command, hold: &str) -> Held {
        let at = self.f.root.join(hold);
        cmd.env(hold, &at);
        let run = Running::start(cmd);
        let started = std::time::Instant::now();
        while !at.exists() {
            assert!(started.elapsed().as_secs() < 60, "koto never got to {hold}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Held { run, at }
    }

    /// `koto <args>` with no file able to grow past `room` bytes.
    pub fn koto_with_room(&self, args: &[&str], room: u64) -> Output {
        let mut cmd = self.command(args);
        koto_command::limit_file_size(&mut cmd, room);
        cmd.output().unwrap()
    }

    pub fn spawn(&self, args: &[&str]) -> Running {
        Running::start(self.command(args))
    }

    pub fn finish(&self) {
        for _ in 0..2 {
            self.ok(&["next", "s", "--no-cleanup", "--with-data", GO]);
        }
    }

    /// A local session `s` started under an anchor that holds it, so
    /// `koto session workflows` lists it.
    pub fn held() -> Self {
        let s = Session {
            f: Fixture::new(),
            cloud: false,
        };
        s.ok(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "h1",
            "--source",
            "startup",
        ]);
        let anchor = s
            .names_in_store()
            .into_iter()
            .find(|n| n.starts_with("anchor-"))
            .expect("the anchor's session");
        let out = s.koto_env(
            &["init", "s", "--template", "demo.md"],
            &[("KOTO_ANCHOR", &anchor)],
        );
        assert!(out.status.success(), "{}", describe(&out));

        let holds = Fixture::session_dir_on(&s.f.host, &anchor).join("ctx/koto/holds");
        std::fs::create_dir_all(&holds).unwrap();
        let id = lines(&s.log())[0]["session_id"].clone();
        let at = "2026-01-01T00:00:00Z";
        let body = serde_json::json!({ "v": 1, "holder_session_id": id, "at": at });
        std::fs::write(holds.join("s"), body.to_string()).unwrap();
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        std::fs::set_permissions(holds.join("s"), private).unwrap();
        s
    }

    /// The sessions on this host, by name.
    pub fn names(&self) -> Vec<String> {
        let mut names = self.names_in_store();
        names.retain(|n| self.path_of(n).exists());
        names
    }

    /// Everything in the sessions directory, by name.
    fn names_in_store(&self) -> Vec<String> {
        let base = self.f.host.home.join(".koto").join("sessions");
        let mut names: Vec<String> = std::fs::read_dir(base)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    fn path_of(&self, name: &str) -> PathBuf {
        Fixture::session_dir_on(&self.f.host, name).join(format!("koto-{name}.state.jsonl"))
    }

    pub fn log_path(&self) -> PathBuf {
        self.path_of("s")
    }

    pub fn lock_path(&self) -> PathBuf {
        Fixture::session_dir_on(&self.f.host, "s").join(koto::engine::persistence::APPEND_LOCK_FILE)
    }

    pub fn log_of(&self, name: &str) -> Vec<u8> {
        self.f.local_log(name)
    }

    pub fn log(&self) -> Vec<u8> {
        self.log_of("s")
    }

    pub fn end_in(&self, tail: &[u8]) {
        self.end_log_in("s", tail);
    }

    pub fn end_log_in(&self, name: &str, tail: &[u8]) {
        let mut log = self.log_of(name);
        log.extend_from_slice(tail);
        std::fs::write(self.path_of(name), log).unwrap();
    }

    /// Whether the session's log is listed as not yet in the bucket.
    pub fn log_is_owed(&self) -> bool {
        owed::owed(&Fixture::session_dir_on(&self.f.host, "s"))
            .contains(&OwedObject::class(OwedClass::StateLog))
    }

    pub fn needed(&self) -> Output {
        self.koto(&["session", "needed", self.f.host.ws.to_str().unwrap()])
    }

    /// The session the fixture learns the bucket's prefix from is closed
    /// first, since it stands under the same path.
    pub fn assert_not_needed(&self) {
        if self.path_of("probe").exists() {
            self.ok(&["cancel", "probe"]);
        }
        let out = self.needed();
        assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
        assert_eq!(out.stdout, b"not needed\n", "{}", describe(&out));
    }

    pub fn assert_needed(&self) {
        let out = self.needed();
        assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
        assert!(!out.stdout.starts_with(b"not needed"), "{}", describe(&out));
    }
}

/// `got` is `expected` byte for byte; a difference is shown as text.
#[track_caller]
pub fn assert_same_log(got: &[u8], expected: &[u8], context: &str) {
    assert!(
        got == expected,
        "{context}\n--- got ---\n{}\n--- expected ---\n{}",
        String::from_utf8_lossy(got),
        String::from_utf8_lossy(expected)
    );
}

/// Every line of `log`, header included; each has to parse, and the log ends
/// in a newline.
pub fn lines(log: &[u8]) -> Vec<Value> {
    assert_eq!(log.last(), Some(&b'\n'));
    lines_before_tail(log)
}

/// The finished lines of `log`, whatever follows the last newline.
pub fn lines_before_tail(log: &[u8]) -> Vec<Value> {
    let end = log.iter().rposition(|b| *b == b'\n').unwrap();
    std::str::from_utf8(&log[..end])
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

pub fn of_type(log: &[u8], kind: &str) -> Vec<Value> {
    lines(log)
        .into_iter()
        .filter(|l| l["type"] == kind)
        .collect()
}
