//! A script koto runs during a tick, and only reads the session's context,
//! keeps its session active (koto#1240): most of its reads are in the read
//! spool beside the session, which counts as nobody's activity, and one goes
//! into the log whenever the log has been quiet for two minutes.
//!
//! Each test runs a real `koto next` whose gate script reads one key each
//! time the test tells it to, and looks at the places that judge a session
//! by its log's last write: the second wake of a requester
//! (`src/engine/wake.rs`), and the rule that takes an import's source as
//! replaced (`src/session/hierarchy/graph.rs`), which `koto session
//! hierarchy` shows. No test waits for minutes: each sets the log's times back instead.
//! Every session is in a scratch `HOME`, on the local store or the
//! in-process endpoint `tests/support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/migration_carrier.rs"]
mod migration_carrier;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use fake_s3::FakeS3;
use migration_carrier::{prefix_of, project_trust, Cloud, Host};
use serde_json::{json, Value};

const BUCKET: &str = "koto-own-read-activity";
const SPOOL: &str = "context-reads.jsonl";
const MINUTE: Duration = Duration::from_secs(60);

/// `work`'s gate reads `note` each time the test writes a `go<n>` file, then
/// notes it in `did<n>`, until the test writes `end`. It ends by itself once
/// koto, the shell's parent, is gone.
const READER: &str = r#"---
name: reader
version: "1.0"
initial_state: work
states:
  work:
    gates:
      script:
        type: command
        timeout: 60
        command: 'touch DIR/started; n=1; while [ ! -f DIR/end ] && kill -0 $PPID 2>/dev/null; do if [ -f DIR/go$n ]; then KOTO context get src note >/dev/null 2>>DIR/err; touch DIR/did$n; n=$((n+1)); fi; sleep 0.02; done; false'
    transitions:
      - target: done
        when:
          gates.script.exit_code: 0
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// Waits for evidence, runs nothing.
const PLAIN: &str = r#"---
name: plain
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [done]
    transitions:
      - target: done
        when:
          go: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

struct World {
    host: Host,
    /// A second workspace on the same host.
    other: PathBuf,
    steps: PathBuf,
    s3: FakeS3,
    _root: tempfile::TempDir,
}

impl World {
    /// A host with the session `src`, whose script reads `note`; on the
    /// cloud backend over the stand-in bucket when `cloud`.
    fn new(cloud: bool) -> World {
        World::reading(cloud, "")
    }

    /// As [`World::new`], with `before` put in front of the script's read,
    /// `DIR` in it standing for the scripts' directory.
    fn reading(cloud: bool, before: &str) -> World {
        let s3 = FakeS3::start(BUCKET);
        let root = tempfile::TempDir::new().unwrap();
        let host = Host::new(
            root.path(),
            "host",
            &Cloud {
                endpoint: s3.endpoint(),
                bucket: BUCKET.to_string(),
                region: "us-east-1".to_string(),
                path_style: true,
                credentials: Some(("test-access-key".into(), "test-secret-key".into())),
            },
        );
        let mk = |name: &str| {
            let p = root.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        let (other, steps) = (mk("other"), mk("steps"));
        let config = host.ws.join(".koto").join("config.toml");
        if cloud {
            std::fs::create_dir_all(other.join(".koto")).unwrap();
            std::fs::copy(&config, other.join(".koto").join("config.toml")).unwrap();
            project_trust::trust(&host.home.join(".koto"), &other);
        } else {
            std::fs::remove_file(&config).unwrap();
        }
        let w = World {
            host,
            other,
            steps,
            s3,
            _root: root,
        };
        if cloud {
            // A gate's command isn't given the credentials in koto's
            // environment, so its reads take them from the user's config.
            for (name, value) in [
                ("access_key", "test-access-key"),
                ("secret_key", "test-secret-key"),
            ] {
                let name = format!("session.cloud.{name}");
                w.ok(&w.host.ws, &["config", "set", "--user", &name, value]);
            }
        }
        let read = format!("{before}{}", koto_command::koto_bin().to_str().unwrap());
        let reader = READER
            .replace("KOTO", &read)
            .replace("DIR", w.steps.to_str().unwrap());
        w.init("src", &reader);
        let note = w.host.ws.join("note.txt");
        std::fs::write(&note, "a value").unwrap();
        w.ok(
            &w.host.ws,
            &[
                "context",
                "add",
                "src",
                "note",
                "--from-file",
                note.to_str().unwrap(),
            ],
        );
        w
    }

    fn run(&self, ws: &Path, args: &[&str]) -> std::process::Output {
        self.host.cmd().current_dir(ws).args(args).output().unwrap()
    }

    fn ok(&self, ws: &Path, args: &[&str]) {
        let out = self.run(ws, args);
        assert!(
            out.status.success(),
            "koto {args:?}: {:?}\n{}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init(&self, name: &str, template: &str) {
        let file = self.host.ws.join(format!("{name}.md"));
        std::fs::write(&file, template).unwrap();
        self.ok(
            &self.host.ws,
            &["init", name, "--template", file.to_str().unwrap()],
        );
    }

    /// Set every event of `name`'s local log, and the file, `ago` back.
    fn set_back(&self, name: &str, ago: Duration) {
        let path = self.host.state_path(name);
        let when = SystemTime::now() - ago;
        let at = koto::engine::types::iso8601_at(when);
        let mut lines = self.host.state_lines(name);
        for line in lines.iter_mut().skip(1) {
            let mut event: Value = serde_json::from_str(line).unwrap();
            event["timestamp"] = at.as_str().into();
            *line = event.to_string();
        }
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_system_time(when)).unwrap();
    }

    /// Read `src`'s `note` from a bare shell, outside any tick.
    fn look(&self) {
        self.ok(&self.host.ws, &["context", "get", "src", "note"]);
    }

    /// The reads `koto context get` made that are in `src`'s log.
    fn logged_reads(&self) -> usize {
        self.host
            .state_lines("src")
            .iter()
            .skip(1)
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e["type"] == "context_read" && e["payload"]["reader"] == "cli")
            .count()
    }

    fn spooled_reads(&self) -> usize {
        std::fs::read_to_string(self.host.session_dir("src").join(SPOOL))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Start `src`'s tick and wait until its script runs.
    fn tick(&self) -> Tick {
        let mut cmd = koto_command::koto_std();
        cmd.current_dir(&self.host.ws)
            .env("HOME", &self.host.home)
            .env("XDG_CACHE_HOME", &self.host.cache)
            .env("AWS_ACCESS_KEY_ID", "test-access-key")
            .env("AWS_SECRET_ACCESS_KEY", "test-secret-key")
            .args(["next", "src", "--no-cleanup"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for name in [
            "XDG_CONFIG_HOME",
            "KOTO_SESSIONS_BASE",
            "KOTO_ANCHOR",
            "KOTO_DISPATCHER_ANCHOR",
        ] {
            cmd.env_remove(name);
        }
        let tick = Tick {
            child: cmd.spawn().unwrap(),
            steps: self.steps.clone(),
            reads: 0,
        };
        tick.wait_for("started");
        tick
    }

    /// Start the coordinator `coord`, which recorded twenty minutes ago that
    /// it woke `src`: longer than the ten a requester is given.
    fn coordinator(&self) {
        self.init("coord", PLAIN);
        let path = self.host.state_path("coord");
        let lines = self.host.state_lines("coord");
        let last: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        let woken = json!({
            "seq": last["seq"].as_u64().unwrap() + 1,
            "timestamp": koto::engine::types::iso8601_at(SystemTime::now() - 20 * MINUTE),
            "type": "evidence_submitted",
            "payload": {"state": "work", "fields": {
                "kind": "RequesterWoken", "summary": "x", "child_count": 1,
                "child_session_ids": ["child-1"], "child_dispatch_epochs": [1],
                "requested_by": "src",
            }},
        });
        std::fs::write(&path, format!("{}\n{woken}\n", lines.join("\n"))).unwrap();
    }

    /// Tick `coord`, then count the times koto has rung `src` so far.
    fn rings(&self) -> usize {
        self.run(&self.host.ws, &["next", "coord", "--no-cleanup"]);
        std::fs::read_to_string(self.host.home.join(".koto").join("wakes").join("src"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Import `src` into the other workspace as `copy`, then set the
    /// source's log back, as if the import had come after a long quiet.
    fn import(&self) {
        let ws = self.host.ws_str();
        self.ok(
            &self.other,
            &[
                "session",
                "import",
                "src",
                "--from",
                &ws,
                "--as",
                "copy",
                "--trust-template",
            ],
        );
        self.set_back("src", 10 * MINUTE);
    }

    /// Whether `koto session hierarchy` still judges the import's source
    /// alive. Asked from a directory with no bucket configured, so this
    /// host's store alone answers.
    fn source_alive(&self) -> bool {
        let out = self.run(&self.steps, &["session", "hierarchy", "src", "--json"]);
        let json: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("hierarchy: {e}: {out:?}"));
        let members = json["members"].as_array().unwrap();
        let src = members.iter().find(|m| m["name"] == "src").unwrap();
        assert_ne!(
            src["alive"],
            src["migrated"].as_bool().unwrap_or(false),
            "{src}"
        );
        src["alive"].as_bool().unwrap()
    }
}

/// A running `koto next src`. Dropping it ends its script.
struct Tick {
    child: std::process::Child,
    steps: PathBuf,
    reads: usize,
}

impl Tick {
    fn wait_for(&self, name: &str) {
        let since = Instant::now();
        while !self.steps.join(name).exists() {
            assert!(
                since.elapsed() < Duration::from_secs(30),
                "the script never wrote {name}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Have the script read `note` once.
    fn read(&mut self) {
        self.reads += 1;
        std::fs::write(self.steps.join(format!("go{}", self.reads)), "").unwrap();
        self.wait_for(&format!("did{}", self.reads));
    }
}

impl Drop for Tick {
    fn drop(&mut self) {
        let _ = std::fs::write(self.steps.join("end"), "");
        let _ = self.child.wait();
    }
}

#[test]
fn a_requester_whose_script_only_reads_is_not_woken_again() {
    let w = World::new(false);
    w.coordinator();
    w.set_back("src", 180 * MINUTE);
    let mut tick = w.tick();
    tick.read();
    assert_eq!(w.rings(), 0, "the script's first read is activity");
    // Quiet since before the wake once more, then another read.
    w.set_back("src", 30 * MINUTE);
    tick.read();
    assert_eq!(w.rings(), 0, "and so is a later one");
}

#[test]
fn a_look_at_a_requester_that_never_woke_does_not_stop_its_next_wake() {
    let w = World::new(false);
    w.coordinator();
    w.set_back("src", 180 * MINUTE);
    w.look();
    assert_eq!((w.logged_reads(), w.spooled_reads()), (0, 1));
    assert_eq!(w.rings(), 1);
}

#[test]
fn a_scripts_many_reads_add_at_most_one_line_to_the_log_every_two_minutes() {
    let w = World::new(false);
    w.set_back("src", 180 * MINUTE);
    let mut tick = w.tick();
    for _ in 0..12 {
        tick.read();
    }
    assert_eq!((w.logged_reads(), w.spooled_reads()), (1, 11));
    // Two minutes later the next read is logged, and only that one.
    w.set_back("src", 2 * MINUTE + Duration::from_secs(1));
    tick.read();
    tick.read();
    assert_eq!((w.logged_reads(), w.spooled_reads()), (2, 12));
}

#[test]
fn a_spool_that_is_missing_or_unusable_never_makes_a_requester_look_idle() {
    for unusable in [false, true] {
        let w = World::new(false);
        w.coordinator();
        w.set_back("src", 180 * MINUTE);
        let spool = w.host.session_dir("src").join(SPOOL);
        if unusable {
            // It can be neither read nor appended to.
            std::fs::create_dir(&spool).unwrap();
        }
        let mut tick = w.tick();
        tick.read();
        assert_eq!(spool.exists(), unusable);
        assert_eq!(w.rings(), 0, "unusable: {unusable}");
    }
}

/// While the bucket answers, koto refuses to write to an import's source, so
/// its script's reads keep nothing. A bucket that can't be read refuses
/// nothing, and then a source whose script reads on isn't taken as replaced.
#[test]
fn an_imports_source_stays_alive_while_its_script_only_reads() {
    for unusable in [false, true] {
        let w = World::new(true);
        let mut tick = w.tick();
        w.import();
        if unusable {
            std::fs::create_dir(w.host.session_dir("src").join(SPOOL)).unwrap();
        }
        assert!(!w.source_alive(), "nothing ran in the source since");
        w.s3.fail_all(500);
        tick.read();
        w.s3.clear_faults();
        assert!(w.source_alive(), "the source's script still runs");
    }
}

/// It goes into one place or neither, so no visit counts a read twice, and
/// the script is told of one that went into neither.
#[test]
fn a_read_an_imports_source_refuses_is_not_spooled_instead() {
    let w = World::new(true);
    let mut tick = w.tick();
    w.import();
    tick.read();
    assert_eq!((w.logged_reads(), w.spooled_reads()), (0, 0));
    let warned = std::fs::read_to_string(w.steps.join("err")).unwrap();
    assert!(
        warned.contains("failed to record context_read") && warned.contains("session_migrated"),
        "{warned}"
    );
    assert!(!w.source_alive());
}

#[test]
fn a_look_at_an_imports_source_does_not_keep_it() {
    let w = World::new(true);
    w.import();
    // With the bucket unreadable the look is answered from this host's copy.
    w.s3.fail_all(500);
    w.look();
    w.s3.clear_faults();
    assert_eq!((w.logged_reads(), w.spooled_reads()), (0, 1));
    assert!(!w.source_alive());
}

/// The bucket's walk (`src/session/continues_bucket.rs`) judges a source by
/// its log there. A tick's logged read reaches it with the tick's push, as
/// any event does. Once the source is imported, koto pushes nothing more of
/// it, so its last event there stays older than the import whether or not
/// its script reads on: that rule never depended on these reads.
#[test]
fn a_scripts_logged_read_reaches_the_bucket_until_the_session_is_imported() {
    let bucket = |w: &World| {
        let key = format!("{}/src/koto-src.state.jsonl", prefix_of(&w.host.ws));
        String::from_utf8(w.s3.object(&key).unwrap()).unwrap()
    };

    let w = World::new(true);
    let mut tick = w.tick();
    w.set_back("src", 10 * MINUTE);
    tick.read();
    tick.read();
    drop(tick);
    assert_eq!((w.logged_reads(), w.spooled_reads()), (1, 1));
    assert_eq!(
        bucket(&w).lines().collect::<Vec<_>>(),
        w.host.state_lines("src")
    );

    let w = World::new(true);
    let mut tick = w.tick();
    let before = bucket(&w);
    w.import();
    tick.read();
    drop(tick);
    assert_eq!(bucket(&w), before);
}

/// The spool drops a read made under other store settings than its session's,
/// and the log takes one, so a script run with such settings logs every read
/// and none is lost.
#[test]
fn a_script_under_other_store_settings_logs_its_reads() {
    let other = FakeS3::start("koto-own-read-other");
    let another_bucket = format!(
        "env KOTO_SESSION_CLOUD_BUCKET=koto-own-read-other KOTO_SESSION_CLOUD_ENDPOINT={} ",
        other.endpoint()
    );
    for (settings, before, logged, spooled) in [
        ("the session's", "", 0, 2),
        // A directory with no project configuration: the local store.
        ("none", "cd DIR && ", 2, 0),
        ("another bucket's", another_bucket.as_str(), 2, 0),
    ] {
        let w = World::reading(true, before);
        let mut tick = w.tick();
        tick.read();
        tick.read();
        drop(tick);
        assert_eq!(
            (w.logged_reads(), w.spooled_reads()),
            (logged, spooled),
            "{settings}"
        );
        // The tick's push takes them to the session's bucket.
        let key = format!("{}/src/koto-src.state.jsonl", prefix_of(&w.host.ws));
        let bucket = String::from_utf8(w.s3.object(&key).unwrap()).unwrap();
        assert_eq!(
            bucket.lines().collect::<Vec<_>>(),
            w.host.state_lines("src"),
            "{settings}"
        );
        let err = std::fs::read_to_string(w.steps.join("err")).unwrap();
        assert_eq!(err, "", "{settings}");
    }
}
