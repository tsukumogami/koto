//! What `koto context add` answers when it stored the content and couldn't
//! write the `context_added` event to the session's log on this host
//! (koto#1340).
//!
//! The command's own error is the answer, the same on both stores: it says
//! the content is stored, what became of the event, and whether running the
//! command again adds it. Nothing in it calls the write applied, and nothing
//! advises a flush, which can't write the event. What another command still
//! owes the bucket keeps its line on stderr.
//!
//! The log runs out of room for real: the command runs under a limit on the
//! size of a file it writes (`RLIMIT_FSIZE`) at the log's own size, or a few
//! bytes above it, with the limit's signal ignored, so the write fails with
//! an error as on a full disk.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[allow(dead_code)]
#[path = "support/push_fixture.rs"]
mod push_fixture;

use koto::session::owed::{self, OwedClass, OwedObject};
use push_fixture::*;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

const KEY: &str = "mine.md";
const ADD: &[&str] = &["context", "add", "s", KEY, "--from-file", "new.txt"];
const NEW: &str = "new value";
const WINDOW: &[(&str, &str)] = &[("KOTO_WRITE_WINDOW", "s")];
/// Makes a debug build's sync of an event's line fail.
const SYNC_FAULT: &[(&str, &str)] = &[("KOTO_TEST_LOG_SYNC_FAULT", "1")];
const RUN_AGAIN: &str = "Run the same command again to add the event.";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Store {
    Local,
    Cloud,
}

const BOTH: [Store; 2] = [Store::Local, Store::Cloud];

/// Session `s` on one store, holding `mine.md` with an old value when
/// `replaces` is set.
struct Session {
    f: Fixture,
    store: Store,
}

impl Session {
    fn new(store: Store, replaces: bool) -> Self {
        let s = Session {
            f: Fixture::new(),
            store,
        };
        std::fs::write(s.f.host.ws.join("old.txt"), "old value").unwrap();
        std::fs::write(s.f.host.ws.join("new.txt"), NEW).unwrap();
        if store == Store::Cloud {
            s.f.prefix();
        }
        s.ok(&["init", "s", "--template", "demo.md"]);
        if replaces {
            s.ok(&["context", "add", "s", KEY, "--from-file", "old.txt"]);
        }
        s
    }

    /// `koto <args>` with no file able to grow past `room` bytes.
    fn run(&self, args: &[&str], env: &[(&str, &str)], room: Option<u64>) -> Output {
        let host = &self.f.host;
        let mut cmd = koto_command::koto_std();
        for name in CLEARED {
            cmd.env_remove(name);
        }
        cmd.current_dir(&host.ws)
            .env("HOME", &host.home)
            .env("XDG_CACHE_HOME", &host.cache)
            .stdin(std::process::Stdio::null())
            .args(args);
        if self.store == Store::Cloud {
            cmd.env("KOTO_SESSION_BACKEND", "cloud")
                .env("KOTO_SESSION_CLOUD_ENDPOINT", self.f.s3.endpoint())
                .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
                .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
                .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
                .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "add-event-access-key")
                .env("KOTO_SESSION_CLOUD_SECRET_KEY", "add-event-secret-key")
                .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        }
        cmd.envs(env.iter().copied());
        if let Some(room) = room {
            limit_file_size(&mut cmd, room);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.run(args, &[], None);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    /// The add of the new value, with room in the log for `bytes` more.
    fn add_with_room(&self, bytes: u64, env: &[(&str, &str)]) -> Output {
        let size = std::fs::metadata(self.log_path()).unwrap().len();
        self.run(ADD, env, Some(size + bytes))
    }

    fn dir(&self) -> PathBuf {
        Fixture::session_dir_on(&self.f.host, "s")
    }

    fn log_path(&self) -> PathBuf {
        self.dir().join("koto-s.state.jsonl")
    }

    fn log(&self) -> Vec<u8> {
        std::fs::read(self.log_path()).unwrap()
    }

    fn stored(&self) -> String {
        std::fs::read_to_string(self.dir().join("ctx").join(KEY)).unwrap()
    }

    fn owed(&self) -> Vec<OwedObject> {
        owed::owed(&self.dir())
    }

    /// The add answered with its own error in the usual shape, and the
    /// content is stored. Returns the error's text.
    fn own_error(&self, out: &Output) -> String {
        let text = format!("{:?}: {}", self.store, describe(out));
        assert_eq!(out.status.code(), Some(3), "{text}");
        let object = only_object(out);
        let fields: Vec<&String> = object.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["command", "error"], "{text}");
        assert_eq!(object["command"], "context add", "{text}");
        assert_eq!(self.stored(), NEW, "{text}");
        let error = object["error"].as_str().unwrap().to_string();
        assert!(
            error.starts_with("context key 'mine.md' of session 's' is stored"),
            "{text}"
        );
        assert!(!error.contains("flush"), "{text}");
        error
    }

    /// [`Session::own_error`] for an event the log holds nothing of: running
    /// the command again adds it.
    fn assert_event_missing(&self, out: &Output, cause: &str) {
        let error = self.own_error(out);
        let text = format!("{:?}: {}", self.store, describe(out));
        assert!(
            error.contains("its context_added event couldn't be written to the session's log: "),
            "{text}"
        );
        assert!(error.contains(cause), "{text}");
        assert!(error.ends_with(RUN_AGAIN), "{text}");
    }

    /// [`Session::own_error`] for a log that ends in an unfinished line:
    /// nothing says that running the command again helps.
    fn assert_line_unfinished(&self, out: &Output) {
        let error = self.own_error(out);
        let text = format!("{:?}: {}", self.store, describe(out));
        assert!(
            error.contains(
                "its context_added event isn't in the session's log, which ends in an \
                 unfinished line: "
            ),
            "{text}"
        );
        assert!(!error.to_lowercase().contains("again"), "{text}");
    }

    /// Nothing is owed, and nothing on stderr says so.
    fn assert_owes_nothing(&self, out: &Output) {
        assert_eq!(self.owed(), [], "{}", describe(out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("flush"), "{}", describe(out));
    }
}

/// How many events of `log` add [`KEY`]; a line that doesn't parse is none.
fn events(log: &[u8]) -> usize {
    hashes(log).len()
}

/// The content hash of each event of `log` that adds [`KEY`], in order.
fn hashes(log: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(log)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["type"] == "context_added" && e["payload"]["key"] == KEY)
        .map(|e| e["payload"]["hash"].as_str().unwrap().to_string())
        .collect()
}

/// Run `cmd` with no file able to grow past `room` bytes; a write past it
/// fails. An instrumented koto writes its coverage profile nowhere, since
/// the limit would cut that file off too.
fn limit_file_size(cmd: &mut std::process::Command, room: u64) {
    use std::os::unix::process::CommandExt;
    cmd.env("LLVM_PROFILE_FILE", "/dev/null");
    let limit = libc::rlimit {
        rlim_cur: room as libc::rlim_t,
        rlim_max: room as libc::rlim_t,
    };
    // SAFETY: `setrlimit` and `signal` are async-signal-safe, and nothing
    // else runs between the fork and the exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                || libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// The log has no room for the event: the add says so and owes nothing, and
/// the same add again writes one event.
#[test]
fn an_add_whose_event_does_not_fit_says_so_and_adds_it_when_run_again() {
    for store in BOTH {
        for replaces in [false, true] {
            let s = Session::new(store, replaces);
            let before = s.log();
            let out = s.add_with_room(0, &[]);
            s.assert_event_missing(&out, "failed to write event to ");
            s.assert_owes_nothing(&out);
            assert_eq!(s.log(), before, "the log is as it was");

            s.ok(ADD);
            assert_eq!(events(&s.log()), events(&before) + 1);
            assert_eq!(s.stored(), NEW);
            if store == Store::Cloud {
                assert_eq!(s.f.bucket_log("s").unwrap(), s.log());
            }
        }
    }
}

/// The same for a log this host can't open for writing.
#[test]
fn an_add_whose_log_cannot_be_opened_says_so() {
    for store in BOTH {
        let s = Session::new(store, false);
        set_mode(&s.log_path(), 0o444);
        let out = s.run(ADD, &[], None);
        set_mode(&s.log_path(), 0o600);
        s.assert_event_missing(&out, "failed to open state file ");
        s.assert_owes_nothing(&out);
        s.ok(ADD);
        assert_eq!(events(&s.log()), 1);
    }
}

/// What another command owes the bucket stays owed and keeps its line, for
/// an add whose event doesn't fit and for one that left half a line.
#[test]
fn another_commands_owed_push_keeps_its_line() {
    for room in [0, 40] {
        let s = Session::new(Store::Cloud, false);
        let _other = OtherWriter::start(&s.f, "s");
        owed::mark(&s.dir(), OwedClass::StateLog).unwrap();
        let out = s.add_with_room(room, &[]);
        if room == 0 {
            s.assert_event_missing(&out, "failed to write event to ");
        } else {
            s.assert_line_unfinished(&out);
        }
        assert_owed_line_last(&out, "s");
        let owed = s.owed();
        assert!(
            owed.contains(&OwedObject::class(OwedClass::StateLog)),
            "{owed:?}"
        );
    }
}

/// Part of the line is left at the end of the log: the add promises nothing
/// about a second run and sends nothing, and the second run says the same.
#[test]
fn an_add_that_leaves_half_a_line_promises_nothing() {
    for store in BOTH {
        let s = Session::new(store, false);
        let before = s.log();
        let sent = (store == Store::Cloud).then(|| s.f.bucket_log("s").unwrap());
        let out = s.add_with_room(40, &[]);
        s.assert_line_unfinished(&out);
        s.assert_owes_nothing(&out);
        assert_eq!(s.log().len(), before.len() + 40);
        assert_eq!(events(&s.log()), 0);

        let out = s.run(ADD, &[], None);
        s.assert_line_unfinished(&out);
        s.assert_owes_nothing(&out);
        if let Some(sent) = sent {
            assert_eq!(s.f.bucket_log("s").unwrap(), sent, "nothing was sent");
        }
    }
}

/// The log's last line is whole and isn't an event, so none can follow it:
/// the add names that as the cause and doesn't promise that a second run
/// adds the event.
#[test]
fn an_add_to_a_log_with_an_unreadable_last_line_promises_nothing() {
    use std::io::Write;
    for store in BOTH {
        let s = Session::new(store, false);
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(s.log_path())
            .unwrap();
        log.write_all(b"not an event\n").unwrap();
        let before = s.log();
        let out = s.run(ADD, &[], None);
        let error = s.own_error(&out);
        let text = format!("{store:?}: {}", describe(&out));
        assert!(
            error.contains(
                "its context_added event couldn't be written to the session's log: \
                 failed to parse last event line: "
            ),
            "{text}"
        );
        assert!(!error.to_lowercase().contains("again"), "{text}");
        s.assert_owes_nothing(&out);
        assert_eq!(s.log(), before);
    }
}

/// The log holds bytes that aren't UTF-8, so no event can follow: the add
/// never promises that a second run adds the event, and the second run
/// answers the same. The cloud store reads the whole log before it stores the
/// content, so there nothing is stored.
#[test]
fn an_add_to_a_log_that_is_not_utf8_promises_nothing() {
    let cut = &b"{\"seq\":2,\"note\":\"caf\xc3"[..];
    let ended = &b"{\"seq\":2,\"note\":\"caf\xc3\n"[..];
    let earlier = &b"{\"seq\":2,\"note\":\"caf\xc3\"}\n{\"seq\":3}\n"[..];
    for store in BOTH {
        for (tail, unfinished) in [(cut, true), (ended, false), (earlier, false)] {
            let s = Session::new(store, false);
            let before = [&s.log()[..], tail].concat();
            std::fs::write(s.log_path(), &before).unwrap();
            for _ in 0..2 {
                let out = s.run(ADD, &[], None);
                let tail = String::from_utf8_lossy(tail);
                let text = format!("{store:?}, {tail}: {}", describe(&out));
                if store == Store::Cloud {
                    assert_eq!(out.status.code(), Some(3), "{text}");
                    let object = only_object(&out);
                    let error = object["error"].as_str().unwrap();
                    assert!(error.starts_with("failed to read state file "), "{text}");
                    assert!(object.get("applied").is_none(), "{text}");
                    assert!(!s.dir().join("ctx").join(KEY).exists(), "{text}");
                } else if unfinished {
                    s.assert_line_unfinished(&out);
                } else {
                    let error = s.own_error(&out);
                    assert!(
                        error.contains("event couldn't be written to the session's log: "),
                        "{text}"
                    );
                    assert!(!error.to_lowercase().contains("again"), "{text}");
                }
                s.assert_owes_nothing(&out);
                assert_eq!(s.log(), before, "{text}");
            }
        }
    }
}

/// The line is whole and its sync failed: the event is in the log and its
/// push is owed, and nothing asks for a second run, which would add it twice.
#[test]
fn an_add_whose_line_was_not_synced_says_the_event_is_in_the_log() {
    for store in BOTH {
        let s = Session::new(store, false);
        let out = s.run(ADD, SYNC_FAULT, None);
        let error = s.own_error(&out);
        let text = format!("{store:?}: {}", describe(&out));
        assert!(
            error.contains(
                "and its context_added event is in the session's log, but koto couldn't \
                 confirm that the log is on disk: failed to sync state file "
            ),
            "{text}"
        );
        assert!(!error.to_lowercase().contains("again"), "{text}");
        assert_eq!(events(&s.log()), 1, "{text}");
        if store == Store::Cloud {
            assert!(s.owed().contains(&OwedObject::class(OwedClass::StateLog)));
            assert_owed_line_last(&out, "s");
            s.ok(&["session", "flush", "s"]);
            assert_eq!(events(&s.f.bucket_log("s").unwrap()), 1);
            assert_eq!(s.owed(), []);
        }
    }
}

/// The content is kept here and owed, since the bucket's version record
/// can't be read, and the event doesn't fit: the add gives its own error,
/// and the owed push, which a flush does send, keeps its line.
#[test]
fn content_that_is_owed_keeps_its_line_when_the_event_does_not_fit() {
    let s = Session::new(Store::Cloud, false);
    let version_key = s.f.key("s", "version.json");
    s.f.s3.put(&version_key, b"not a version record");
    let out = s.add_with_room(0, &[]);
    s.assert_event_missing(&out, "failed to write event to ");
    assert_owed_line_last(&out, "s");
    let owed = s.owed();
    assert!(owed.contains(&OwedObject::context(KEY)), "{owed:?}");
    assert!(
        !owed.contains(&OwedObject::class(OwedClass::StateLog)),
        "the log holds nothing new: {owed:?}"
    );
    s.f.s3.remove(&version_key);
    s.ok(&["session", "flush", "s"]);
    let sent = s.f.s3.object(&s.f.key("s", &format!("ctx/{KEY}")));
    assert_eq!(sent.as_deref(), Some(NEW.as_bytes()));
    s.ok(ADD);
    assert_eq!(events(&s.f.bucket_log("s").unwrap()), 1);
}

/// Inside a write window the answer is the same, and the same add again in
/// that window writes one event, which the window's flush sends.
#[test]
fn an_add_in_a_window_gives_the_same_error_and_adds_one_event_when_run_again() {
    let s = Session::new(Store::Cloud, false);
    let out = s.add_with_room(0, WINDOW);
    s.assert_event_missing(&out, "failed to write event to ");
    let again = s.run(ADD, WINDOW, None);
    assert!(again.status.success(), "{}", describe(&again));
    assert_eq!(events(&s.log()), 1);
    s.ok(&["session", "flush", "s"]);
    assert_eq!(events(&s.f.bucket_log("s").unwrap()), 1);
    assert_eq!(s.owed(), []);
}

/// Content whose folder can't be written is stored nowhere, and that is the
/// answer.
#[test]
fn an_add_into_a_folder_it_cannot_write_stores_nothing() {
    for store in BOTH {
        let s = Session::new(store, true);
        let before = s.log();
        let ctx = s.dir().join("ctx");
        set_mode(&ctx, 0o555);
        let out = s.run(ADD, &[], None);
        set_mode(&ctx, 0o755);
        let text = format!("{store:?}: {}", describe(&out));
        assert_eq!(out.status.code(), Some(3), "{text}");
        let object = only_object(&out);
        let error = object["error"].as_str().unwrap();
        assert!(error.contains("failed to write content file"), "{text}");
        assert!(object.get("applied").is_none(), "{text}");
        assert_eq!(s.stored(), "old value");
        assert_eq!(s.log(), before);
        s.assert_owes_nothing(&out);
    }
}

/// Everything is written here and only the log's push failed: that is an
/// applied write whose push is owed, and the flush finishes it.
#[test]
fn an_add_whose_push_failed_is_applied_and_owed() {
    let s = Session::new(Store::Cloud, false);
    s.f.s3.fail("PUT", &s.f.log_key("s"), 500);
    let out = s.run(ADD, &[], None);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert_eq!(object["push_command"], "koto session flush s", "{object}");
    assert_eq!(events(&s.log()), 1);
    s.f.s3.clear_faults();
    s.ok(&["session", "flush", "s"]);
    assert_eq!(events(&s.f.bucket_log("s").unwrap()), 1);
}

/// The bucket refuses the content, or the list that names it, for a new key
/// and for one that already has a value (koto#1369). The event is in this
/// host's log all the same, both answers name the flush, and the flush
/// finishes the add with that one event.
#[test]
fn an_add_whose_upload_was_refused_is_finished_by_the_flush_it_names() {
    for replaces in [false, true] {
        for (object, status) in [
            ("ctx/mine.md", 500),
            ("ctx/mine.md", 403),
            ("ctx/manifest.json", 500),
        ] {
            let s = Session::new(Store::Cloud, replaces);
            let before = events(&s.log());
            s.f.s3.fail("PUT", &s.f.key("s", object), status);
            let out = s.run(ADD, &[], None);
            let text = format!("{object} {status}, replaces {replaces}: {}", describe(&out));

            assert_eq!(out.status.code(), Some(3), "{text}");
            let answer = only_object(&out);
            assert_eq!(answer["code"], "push_owed", "{text}");
            assert_eq!(answer["applied"], true, "{text}");
            assert_eq!(answer["push_command"], "koto session flush s", "{text}");
            assert_eq!(s.stored(), NEW, "{text}");
            let logged = events(&s.log());
            assert_eq!(logged, before + 1, "the event is never written: {text}");
            // No event for content the bucket's list doesn't name.
            assert_eq!(events(&s.f.bucket_log("s").unwrap()), before, "{text}");

            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("`koto session flush s`"), "{text}");
            assert!(!stderr.contains("run the command again"), "{text}");

            s.f.s3.clear_faults();
            s.ok(&["session", "flush", "s"]);
            assert_eq!(
                s.f.s3.object(&s.f.key("s", "ctx/mine.md")).as_deref(),
                Some(NEW.as_bytes()),
                "{text}"
            );
            assert_eq!(s.f.bucket_log("s").unwrap(), s.log(), "{text}");
            assert_eq!(events(&s.log()), before + 1, "{text}");
            assert_eq!(s.owed(), [], "{text}");
        }
    }
}

/// While the content still can't go up, no push sends the event ahead of it.
#[test]
fn a_flush_that_fails_again_keeps_the_event_of_a_refused_upload_here() {
    let s = Session::new(Store::Cloud, false);
    let sent = s.f.bucket_log("s").unwrap();
    s.f.s3.fail("PUT", &s.f.key("s", "ctx/mine.md"), 500);
    for args in [ADD, &["session", "flush", "s"], &["session", "flush", "s"]] {
        let out = s.run(args, &[], None);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        assert_eq!(events(&s.log()), 1, "{}", describe(&out));
        assert_eq!(s.f.bucket_log("s").unwrap(), sent, "{}", describe(&out));
    }
}

/// The same add once more before any flush, as the older advice had it. While
/// the bucket still refuses the content, the second add writes nothing. Once
/// it answers, that add is a write of its own and logs its own event, exactly
/// as a repeat of an add that went through does: the log has one event for
/// each add that was applied, and both name the content that is stored.
#[test]
fn the_same_add_again_before_the_flush_logs_like_any_repeated_add() {
    let through = Session::new(Store::Cloud, false);
    through.ok(ADD);
    through.ok(ADD);
    let repeated = hashes(&through.log());
    assert_eq!(repeated.len(), 2);
    assert_eq!(repeated[0], repeated[1]);

    let s = Session::new(Store::Cloud, false);
    s.f.s3.fail("PUT", &s.f.key("s", "ctx/mine.md"), 500);
    let out = s.run(ADD, &[], None);
    assert_eq!(only_object(&out)["applied"], true, "{}", describe(&out));
    let after_first = s.log();
    assert_eq!(events(&after_first), 1);

    let out = s.run(ADD, &[], None);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(only_object(&out)["applied"], false, "{}", describe(&out));
    assert_eq!(s.log(), after_first, "{}", describe(&out));

    s.f.s3.clear_faults();
    s.ok(ADD);
    assert_eq!(hashes(&s.log()), repeated);
    assert_eq!(s.f.bucket_log("s").unwrap(), s.log());
    assert_eq!(s.stored(), NEW);
    assert_eq!(s.owed(), []);
}

/// The upload is refused and the log has no room for the event: nothing
/// calls that applied, and the same add again writes the one event and sends
/// the content.
#[test]
fn a_refused_upload_whose_event_does_not_fit_is_not_applied() {
    let s = Session::new(Store::Cloud, false);
    s.f.s3.fail("PUT", &s.f.key("s", "ctx/mine.md"), 500);
    let out = s.add_with_room(0, &[]);
    s.assert_event_missing(&out, "failed to write event to ");
    assert_eq!(events(&s.log()), 0);
    s.f.s3.clear_faults();
    s.ok(ADD);
    assert_eq!(events(&s.log()), 1);
    assert_eq!(s.f.bucket_log("s").unwrap(), s.log());
    assert_eq!(
        s.f.s3.object(&s.f.key("s", "ctx/mine.md")).as_deref(),
        Some(NEW.as_bytes())
    );
    assert_eq!(s.owed(), []);
}
