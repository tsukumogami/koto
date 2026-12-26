//! The koto home's id: who makes `home-id.json`, who writes the id into a
//! session's version record, what a question says about where it was raised,
//! and `koto session new-home-id`.
//!
//! Every test runs scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`. `KOTO_TEST_SYSTEM_ID`, which only a debug build
//! reads, stands in for the operating system's identifier, so a home copied
//! to another machine is the same root under another value.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use fake_s3::FakeS3;
use fleet_home::{workspace_prefix, Home, Out, BUCKET};
use serde_json::{json, Value};

/// `start` stays on `stay` and moves to `done` on `go`.
const WORK: &str = r#"---
name: home-id-demo
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: done
        when:
          choice: go
      - target: start
        when:
          choice: stay
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#;

/// One koto home on a machine of its own.
struct Host {
    home: Home,
    system: String,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str) -> Self {
        Host {
            home: Home::new(s3, machine),
            system: format!("system of {machine}"),
        }
    }

    /// Another home on another machine that works in this one's workspace,
    /// and so on the same sessions in the bucket.
    fn beside(&self, s3: &FakeS3, machine: &str) -> Self {
        let mut other = Host::new(s3, machine);
        other.home.ws = self.home.ws.clone();
        // The session names its compiled template by path.
        other.home.cache = self.home.cache.clone();
        other
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut all = vec![("KOTO_TEST_SYSTEM_ID", self.system.as_str())];
        all.extend_from_slice(env);
        self.home.run_env(&all, args)
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out
    }

    fn template(&self) -> String {
        let path = self.home.ws.join("work.md");
        std::fs::write(&path, WORK).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn init(&self, name: &str) -> Out {
        self.ok(&["init", name, "--template", &self.template()])
    }

    fn next(&self, name: &str) -> Out {
        self.ok(&["next", name, "--with-data", r#"{"choice":"stay"}"#])
    }

    /// Put a new, empty home on machine `machine` where this one was, as on
    /// two machines whose homes have the same path: a session's commands
    /// run with the `HOME` recorded at its creation, which is then the
    /// ticking home on either. The id of the home that was here.
    fn replaced_by(&mut self, machine: &str) -> String {
        let id = self.id();
        let home = &self.home.home;
        std::fs::rename(home, home.with_file_name("home-before")).unwrap();
        std::fs::create_dir(home).unwrap();
        self.home.machine = machine.to_string();
        id
    }

    /// Start `name` from a template whose first state runs a command that
    /// writes into the session. With a file `drop` in the workspace the
    /// command then removes the session's version record.
    fn init_writing(&self, name: &str) {
        // A command gets none of the test's variables from the tick.
        let writes = format!(
            "  start:\n    default_action:\n      command: \"date +%s%N > made.txt; \
             KOTO_TEST_SYSTEM_ID='{}' koto context add {name} made.txt --from-file made.txt; \
             if [ -e drop ]; then rm ~/.koto/sessions/{name}/version.json; fi\"\n",
            self.system
        );
        let path = self.home.ws.join("writing.md");
        std::fs::write(&path, WORK.replacen("  start:\n", &writes, 1)).unwrap();
        self.ok(&["init", name, "--template", path.to_str().unwrap()]);
    }

    fn state_key(&self, name: &str) -> String {
        let prefix = workspace_prefix(&self.home.ws);
        format!("{prefix}/{name}/koto-{name}.state.jsonl")
    }

    /// Take `execution_dir` out of the header of `name`'s log, here and in
    /// the bucket: a session from before koto recorded it.
    fn forget_execution_dir(&self, s3: &FakeS3, name: &str) {
        let key = self.state_key(name);
        let log = String::from_utf8(s3.object(&key).expect("no log in the bucket")).unwrap();
        let (header, events) = log.split_once('\n').unwrap();
        let mut header: Value = serde_json::from_str(header).unwrap();
        assert!(header
            .as_object_mut()
            .unwrap()
            .remove("execution_dir")
            .is_some());
        let log = format!("{header}\n{events}");
        let session = self.root().join("sessions").join(name);
        std::fs::write(session.join(format!("koto-{name}.state.jsonl")), &log).unwrap();
        s3.put(&key, log.as_bytes());
    }

    fn root(&self) -> PathBuf {
        self.home.home.join(".koto")
    }

    fn file(&self) -> PathBuf {
        self.root().join("home-id.json")
    }

    /// The id file's bytes, or `None` when there is none.
    fn stored(&self) -> Option<String> {
        std::fs::read_to_string(self.file()).ok()
    }

    /// The id the file names, whatever its state.
    fn id(&self) -> String {
        let stored: Value = serde_json::from_str(&self.stored().expect("no id file")).unwrap();
        stored["home_id"].as_str().unwrap().to_string()
    }

    /// `home_id_state` and `home_id` as `koto session dir --json` prints
    /// them.
    fn says(&self) -> (String, Option<String>) {
        let dir = self.ok(&["session", "dir", "--json"]).json();
        (
            dir["home_id_state"].as_str().unwrap().to_string(),
            dir.get("home_id").map(|v| v.as_str().unwrap().to_string()),
        )
    }

    fn version_path(&self, name: &str) -> PathBuf {
        self.root().join("sessions").join(name).join("version.json")
    }

    fn local_version(&self, name: &str) -> Value {
        let path = self.version_path(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    }

    fn version_key(&self, name: &str) -> String {
        format!("{}/{name}/version.json", workspace_prefix(&self.home.ws))
    }

    fn bucket_version(&self, s3: &FakeS3, name: &str) -> Value {
        let bytes = s3
            .object(&self.version_key(name))
            .unwrap_or_else(|| panic!("{name} has no version record in the bucket"));
        serde_json::from_slice(&bytes).unwrap()
    }

    /// Raise question `question` in `session`; the record as printed.
    fn raise_with(&self, session: &str, question: &str, extra: &[&str]) -> Out {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &q,
            "--subject",
            &text,
            "--by",
            "session",
        ];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    /// Raise a question in `session`, an anchor's child, to its parent.
    fn raise_up(&self, session: &str, question: &str) -> Value {
        let out = self.raise_with(session, question, &[]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.json()["decision"].clone()
    }

    /// Raise a question in `session` to the owner.
    fn raise(&self, session: &str, question: &str) -> Value {
        let out = self.ask_owner(session, question, &[]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.json()["decision"].clone()
    }

    fn ask_owner(&self, session: &str, question: &str, extra: &[&str]) -> Out {
        let need = json!({
            "need_kind": "action",
            "context": "The release is cut tonight.",
            "problem": "The new default changes every user's cache path.",
            "options": [
                {"label": "yes", "meaning": "done", "reason": "The note covers it."},
                {"label": "no", "meaning": "declined", "reason": "Users lose their caches."}
            ]
        });
        let file = self.home.ws.join("need.json");
        std::fs::write(&file, need.to_string()).unwrap();
        let mut args = vec![
            "--subject",
            "recipient=person:owner",
            "--need-file",
            file.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        self.raise_with(session, question, &args)
    }

    /// Question `q` as `koto decisions history` reads it here.
    fn history_question(&self, q: &Value) -> Value {
        let history = self.ok(&["decisions", "history", &identity(q)]).json();
        find_question(&history, q["id"].as_str().unwrap())
            .unwrap_or_else(|| panic!("no question element: {history}"))
            .clone()
    }

    /// The anchor `parent` dispatches, holding the new session `name`.
    fn child(&self, name: &str, parent: &str) {
        let harness = format!("--harness-session=h-{name}");
        let prefix = workspace_prefix(&self.home.ws);
        let out = self.run_env(
            &[
                ("KOTO_DISPATCHER_ANCHOR", parent),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ],
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        let anchor = out
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}\n{}", out.stdout, out.stderr))
            .to_string();
        let out = self.run_env(
            &[("KOTO_ANCHOR", &anchor)],
            &["init", name, "--template", &self.template()],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }
}

fn identity(q: &Value) -> String {
    format!(
        "{}/{}",
        q["session"]["id"].as_str().unwrap(),
        q["id"].as_str().unwrap()
    )
}

/// The first object below `v` that reads question `id` and says where it
/// was raised.
fn find_question<'v>(v: &'v Value, id: &str) -> Option<&'v Value> {
    match v {
        Value::Object(map) => {
            let is_it = map.contains_key("raised_in_this_home")
                && (map.get("id").is_some_and(|i| i == id)
                    || map
                        .get("identity")
                        .and_then(Value::as_str)
                        .is_some_and(|i| i.ends_with(id)));
            if is_it {
                return Some(v);
            }
            map.values().find_map(|v| find_question(v, id))
        }
        Value::Array(list) => list.iter().find_map(|v| find_question(v, id)),
        _ => None,
    }
}

/// `q` reads as raised in this home or another, or as something koto can't
/// tell for `reason`.
fn assert_here(q: &Value, here: Result<bool, &str>) {
    match here {
        Ok(here) => {
            assert_eq!(q["raised_in_this_home"], here, "{q}");
            assert!(q.get("raised_in_this_home_reason").is_none(), "{q}");
        }
        Err(reason) => {
            assert_eq!(q["raised_in_this_home"], Value::Null, "{q}");
            assert_eq!(q["raised_in_this_home_reason"], reason, "{q}");
        }
    }
}

// ---------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------

/// The first `init` makes the id, and every later command keeps it.
#[test]
fn a_new_home_gets_one_id_and_keeps_it() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    assert_eq!(h.says(), ("none".into(), None));
    h.init("s");
    let stored = h.stored().unwrap();
    let id = h.id();
    assert_eq!(id.len(), 32, "{stored}");
    assert_eq!(h.says(), ("ok".into(), Some(id)));
    h.next("s");
    h.init("t");
    h.raise("t", "q1");
    assert_eq!(h.stored().unwrap(), stored);
    // The system's identifier itself is nowhere in the file.
    assert!(!stored.contains(&h.system), "{stored}");
}

/// Two first commands at once leave one id, and both write that one.
#[test]
fn two_first_commands_at_once_share_one_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let template = h.template();
    let names = ["s0", "s1", "s2", "s3"];
    std::thread::scope(|threads| {
        for name in names {
            let (h, template) = (&h, &template);
            threads.spawn(move || h.ok(&["init", name, "--template", template]));
        }
    });
    let id = h.id();
    for name in names {
        assert_eq!(h.local_version(name)["home_id"], id, "{name}");
    }
}

/// A `next` on a home whose sessions are older than the id makes it too.
#[test]
fn next_makes_the_id_of_a_home_that_has_none_yet() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    std::fs::remove_file(h.file()).unwrap();
    h.next("s");
    assert_eq!(h.local_version("s")["home_id"], h.id());
}

/// Commands that only read make no id.
#[test]
fn reading_commands_make_no_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let q = identity(&h.raise("s", "q1"));
    std::fs::remove_file(h.file()).unwrap();
    for args in [
        &["session", "dir"][..],
        &["session", "dir", "--json"],
        &["session", "dir", "s"],
        &["session", "list"],
        &["workflows"],
        &["status", "s"],
        &["decisions", "open", "--at", "s"],
        &["decisions", "history", &q],
    ] {
        h.ok(args);
        assert_eq!(h.stored(), None, "{args:?} made an id");
    }
}

/// A home whose root can't be written goes on without an id, says so on one
/// line, and works as before.
#[test]
fn a_root_that_cant_be_written_is_no_error() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    std::fs::remove_file(h.file()).unwrap();
    mode(&h.root(), 0o555);
    let writable = std::fs::write(h.root().join("probe"), "").is_ok();
    let out = h.run(&["next", "s", "--with-data", r#"{"choice":"stay"}"#]);
    mode(&h.root(), 0o755);
    if writable {
        eprintln!("skipped: this user writes into a directory with mode 0555");
        return;
    }
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let said = out
        .stderr
        .lines()
        .filter(|l| l.contains("couldn't make an id for this koto home"))
        .count();
    assert_eq!(said, 1, "{}", out.stderr);
    assert_eq!(h.stored(), None);
    assert!(h.local_version("s").get("home_id").is_none());
}

/// A file with no `check` can't be read; one whose check says the system
/// had no identifier can, and stays as it is on a system that has one now.
#[test]
fn a_file_with_no_check_isnt_a_home_with_no_identifier() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.system = String::new();
    h.init("s");
    let (id, stored) = (h.id(), h.stored().unwrap());
    let none = ("no_system_identifier".to_string(), Some(id.clone()));
    assert_eq!(h.says(), none);

    h.system = "the system has one now".into();
    h.next("s");
    assert_eq!(h.says(), none);
    assert_eq!(h.stored().unwrap(), stored);
    assert_eq!(h.local_version("s")["home_id"], id);

    let bare = json!({ "home_id": id }).to_string();
    std::fs::write(h.file(), &bare).unwrap();
    assert_eq!(h.says(), ("unreadable".into(), None));
    let out = h.next("s");
    assert!(out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert_eq!(h.stored().unwrap(), bare);
    assert!(h.local_version("s").get("home_id").is_none());
}

/// A file in order on a system that gives no identifier now: the warning
/// doesn't send a person to replace the good id, which is back with the
/// identifier.
#[test]
fn a_good_id_isnt_given_up_while_the_system_gives_no_identifier() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let (id, stored) = (h.id(), h.stored().unwrap());
    let own = std::mem::take(&mut h.system);
    assert_eq!(h.says(), ("unreadable".into(), None));
    let out = h.next("s");
    assert!(out.stderr.contains("gives no identifier"), "{}", out.stderr);
    assert!(!out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert_eq!(h.stored().unwrap(), stored);

    h.system = own;
    assert_eq!(h.says(), ("ok".into(), Some(id)));
}

// ---------------------------------------------------------------------
// A copied home
// ---------------------------------------------------------------------

/// A copied home writes no id: its `next` takes the original's id out of
/// the version record, and its questions name the machine alone. The
/// command gives it an id of its own, once.
#[test]
fn a_copied_home_writes_no_id_until_a_person_gives_it_one() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    h.next("s");
    let original = h.id();
    let before = h.raise("s", "before");
    assert_eq!(before["raised_in"]["home_id"], original);
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], original);

    h.system = "another machine".into();
    assert_eq!(h.says(), ("copied".into(), None));
    let out = h.next("s");
    assert!(out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert!(h.local_version("s").get("home_id").is_none());
    assert!(h.bucket_version(&s3, "s").get("home_id").is_none());
    let copied = h.raise("s", "copied");
    assert_eq!(copied["raised_in"], json!({ "machine": "a" }));
    assert_here(&h.history_question(&before), Err("this_home_copied"));

    let new = h.ok(&["session", "new-home-id"]).json();
    assert_eq!(new["old_home_id"], original);
    let id = h.id();
    assert_eq!(new["home_id"], id);
    assert_ne!(id, original);
    assert_eq!(h.says(), ("ok".into(), Some(id.clone())));
    h.next("s");
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], id);
    assert_here(&h.history_question(&before), Ok(false));

    let stored = h.stored();
    let again = h.run(&["session", "new-home-id"]);
    assert_eq!(again.code, Some(2), "{}\n{}", again.stdout, again.stderr);
    let refusal = again.json();
    assert_eq!(refusal["code"], "new_home_id_not_needed", "{refusal}");
    assert_eq!(refusal["home_id_state"], "ok", "{refusal}");
    assert_eq!(h.stored(), stored);
}

/// With no id yet the command refuses and makes none; over a damaged file
/// it makes one and has no old id to name.
#[test]
fn new_home_id_at_the_other_states() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    assert_eq!(refusal.json()["home_id_state"], "none");
    assert_eq!(h.stored(), None);

    h.init("s");
    std::fs::write(h.file(), "{").unwrap();
    let new = h.ok(&["session", "new-home-id"]).json();
    assert_eq!(new["old_home_id"], Value::Null);
    assert_eq!(new["home_id"], h.id());

    std::fs::remove_file(h.file()).unwrap();
    h.system = String::new();
    h.next("s");
    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    assert_eq!(refusal.json()["home_id_state"], "no_system_identifier");
}

// ---------------------------------------------------------------------
// The version record
// ---------------------------------------------------------------------

/// A record an older koto wrote has no id and gets one at the next `next`.
#[test]
fn a_record_without_an_id_gets_one_at_the_next_next() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    assert_eq!(h.local_version("s")["home_id"], h.id());
    h.next("s");
    for version in [h.local_version("s"), h.bucket_version(&s3, "s")] {
        let mut old = version;
        assert!(old.as_object_mut().unwrap().remove("home_id").is_some());
        std::fs::write(h.version_path("s"), old.to_string()).unwrap();
        s3.put(&h.version_key("s"), old.to_string().as_bytes());
    }
    h.ok(&["status", "s"]);
    h.next("s");
    assert_eq!(h.local_version("s")["home_id"], h.id());
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id());
}

/// Commands of another home that only read a session or change its context
/// leave the id of the home that ticked it last, also where that home had
/// no record of the session. The other home's own `next` writes its id.
#[test]
fn only_a_next_moves_the_id_to_another_home() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.init("s");
    a.next("s");
    let b = a.beside(&s3, "b");
    let note = b.home.ws.join("note.txt");
    std::fs::write(&note, "note").unwrap();
    let note = note.to_str().unwrap();

    b.ok(&["status", "s"]);
    assert_eq!(b.stored(), None);
    b.ok(&["context", "add", "s", "note.txt", "--from-file", note]);
    assert_eq!(b.stored(), None);
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], a.id());
    b.ok(&["context", "add", "s", "more.txt", "--from-file", note]);
    assert_eq!(b.local_version("s")["home_id"], a.id());
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], a.id());

    b.next("s");
    assert_ne!(b.id(), a.id());
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], b.id());
    assert_eq!(b.local_version("s")["home_id"], b.id());
}

/// How another home comes to tick a session of `a` with a write that isn't
/// the tick's ordinary first one.
const FIRST_WRITES: [&str; 2] = ["the state's command", "the folder adoption"];

/// A session `s` that home `a` ticked last, now at a new home at the same
/// path whose next tick begins with `first_write`. The host and `a`'s id.
fn at_another_home(s3: &FakeS3, first_write: &str) -> (Host, String) {
    let mut h = Host::new(s3, "a");
    if first_write == "the state's command" {
        h.init_writing("s");
        h.ok(&["next", "s"]);
    } else {
        h.init("s");
        h.next("s");
        h.forget_execution_dir(s3, "s");
    }
    let a = h.replaced_by("b");
    assert_eq!(h.bucket_version(s3, "s")["home_id"], json!(a));
    (h, a)
}

/// A state's command that writes into its own session counts that write
/// before the tick counts one. The record names the ticking home.
#[test]
fn a_tick_whose_command_writes_first_names_its_home() {
    let s3 = FakeS3::start(BUCKET);
    let (h, a) = at_another_home(&s3, "the state's command");
    std::fs::remove_file(h.home.ws.join("made.txt")).unwrap();
    h.ok(&["next", "s"]);
    // The command ran, and its write went up.
    let made = std::fs::read(h.home.ws.join("made.txt")).unwrap();
    let key = format!("{}/s/ctx/made.txt", workspace_prefix(&h.home.ws));
    assert_eq!(s3.object(&key), Some(made));
    assert_ne!(h.id(), a);
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id());
    assert_eq!(h.local_version("s")["home_id"], h.id());
}

/// A session with no recorded folder takes the one it is ticked from, which
/// is written before anything else of the tick. The record names the
/// ticking home.
#[test]
fn a_tick_that_adopts_its_folder_names_its_home() {
    let s3 = FakeS3::start(BUCKET);
    let (h, a) = at_another_home(&s3, "the folder adoption");
    h.ok(&["next", "s"]);
    let log = String::from_utf8(s3.object(&h.state_key("s")).unwrap()).unwrap();
    assert!(log.contains("execution_anchor_adopted"), "{log}");
    assert_ne!(h.id(), a);
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id());
    assert_eq!(h.local_version("s")["home_id"], h.id());
}

/// A record that is gone when the tick sends its writes is made anew, and
/// names the ticking home. The bucket has none either: one there would be
/// ahead of the new record, a conflict.
#[test]
fn a_record_made_when_the_tick_sends_its_writes_names_its_home() {
    let s3 = FakeS3::start(BUCKET);
    let (h, _) = at_another_home(&s3, "the state's command");
    std::fs::write(h.home.ws.join("drop"), "").unwrap();
    s3.remove(&h.version_key("s"));
    h.ok(&["next", "s"]);
    // Counted from nothing again: the record is a new one.
    assert_eq!(h.bucket_version(&s3, "s")["version"], 1);
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id());
    assert_eq!(h.local_version("s")["home_id"], h.id());
}

/// A tick whose push failed, or that was killed before it, leaves its writes
/// to the next command, which sends on what the record holds: the ticking
/// home's id, whatever the tick began with. Only a tick killed after its
/// command wrote first had no chance to put the id in, so there it is
/// missing until the next `next`, and never the previous home's.
#[test]
fn a_push_made_up_later_names_the_home_that_ticked() {
    for first_write in FIRST_WRITES {
        for killed in [true, false] {
            let case = format!("{first_write}, killed: {killed}");
            let s3 = FakeS3::start(BUCKET);
            let (h, a) = at_another_home(&s3, first_write);
            let out = if killed {
                h.run_env(&[("KOTO_TEST_PUSH_FAULT", "before_push")], &["next", "s"])
            } else {
                s3.fail("PUT", &h.version_key("s"), 500);
                h.run(&["next", "s"])
            };
            assert_ne!(out.code, Some(0), "{case}\n{}", out.stdout);
            s3.clear_faults();
            let left = if killed && first_write == "the state's command" {
                Value::Null
            } else {
                json!(h.id())
            };
            assert_eq!(h.bucket_version(&s3, "s")["home_id"], json!(a), "{case}");
            assert_eq!(h.local_version("s")["home_id"], left, "{case}");

            let note = h.home.ws.join("note.txt");
            std::fs::write(&note, "note").unwrap();
            let note = note.to_str().unwrap();
            h.ok(&["context", "add", "s", "note.txt", "--from-file", note]);
            assert_ne!(h.id(), a, "{case}");
            assert_eq!(h.bucket_version(&s3, "s")["home_id"], left, "{case}");
            assert_eq!(h.local_version("s")["home_id"], left, "{case}");

            h.ok(&["next", "s"]);
            assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id(), "{case}");
            assert_eq!(h.local_version("s")["home_id"], h.id(), "{case}");
        }
    }
}

/// A command that outlives the tick that started it still reads as that
/// tick's. Another home ticks the session meanwhile, and `resolve` levels
/// the first home's record with the bucket's, so the command's write is
/// accepted. It takes the id out and never puts its own home's back.
#[test]
fn a_command_that_outlives_its_tick_never_names_its_home() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let file = |name: &str| a.home.ws.join(name);
    // The command leaves its process group, so koto's end of the tick
    // doesn't stop it. macOS has no setsid(1), so perl makes the call.
    let start = "if [ -e detach ]; then\n  rm detach\n  \
                 perl -MPOSIX -e 'POSIX::setsid() > 0 or die; exec @ARGV' \
                 sh ./late.sh < /dev/null > /dev/null 2>&1 &\nfi\n";
    std::fs::write(file("start.sh"), start).unwrap();
    // It waits for the file `write`, and ends when the workspace is gone.
    let late = format!(
        "while [ ! -e write ]; do [ -e late.sh ] || exit 1; sleep 0.1; done\n\
         KOTO_TEST_SYSTEM_ID='{}' koto context add s late.txt --from-file late.sh\n\
         echo \"$KOTO_TICK_SESSION $?\" > ended.new\nmv ended.new ended\n",
        a.system
    );
    std::fs::write(file("late.sh"), late).unwrap();
    let runs = "  start:\n    default_action:\n      command: \"sh ./start.sh\"\n";
    std::fs::write(file("leaving.md"), WORK.replacen("  start:\n", runs, 1)).unwrap();
    a.ok(&[
        "init",
        "s",
        "--template",
        file("leaving.md").to_str().unwrap(),
    ]);
    std::fs::write(file("detach"), "").unwrap();
    a.ok(&["next", "s"]);
    assert!(!file("detach").exists());

    let b = a.beside(&s3, "b");
    b.ok(&["next", "s"]);
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], b.id());
    a.ok(&["session", "resolve", "s", "--keep", "remote"]);
    assert_eq!(a.local_version("s")["home_id"], b.id());

    assert!(!file("ended").exists());
    std::fs::write(file("write"), "").unwrap();
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !file("ended").exists() {
        assert!(std::time::Instant::now() < limit, "the command never ended");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // It wrote, and as a command of the session's tick.
    assert_eq!(std::fs::read_to_string(file("ended")).unwrap(), "s 0\n");
    assert_ne!(a.id(), b.id());
    assert_ne!(a.bucket_version(&s3, "s")["home_id"], a.id());
    assert_eq!(a.local_version("s")["home_id"], Value::Null);

    let note = file("late.sh");
    let note = note.to_str().unwrap();
    a.ok(&["context", "add", "s", "note.txt", "--from-file", note]);
    let key = format!("{}/s/ctx/late.txt", workspace_prefix(&a.home.ws));
    assert!(s3.object(&key).is_some());
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], Value::Null);
    assert_eq!(a.local_version("s")["home_id"], Value::Null);
}

/// A session's command runs with the `HOME` recorded when it was created.
/// Ticked under another one on the same machine, it writes into a store the
/// tick doesn't use, and the record there names no home: its own didn't run
/// the session.
#[test]
fn a_command_that_writes_another_store_than_its_tick_names_no_home() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.init_writing("s");
    a.ok(&["next", "s"]);
    assert_eq!(a.local_version("s")["home_id"], a.id());
    let before = a.local_version("s")["version"].as_u64().unwrap();
    let b = a.beside(&s3, "b");
    b.ok(&["next", "s"]);
    assert_eq!(b.local_version("s")["home_id"], b.id());
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], b.id());
    let left = a.local_version("s");
    assert!(left["version"].as_u64().unwrap() > before, "{left}");
    assert!(left.get("home_id").is_none(), "{left}");
}

/// Nobody runs a finished session any more, so the home that finished it
/// stays the one its record names. A `next` in another home answers `done`
/// and sends no request that writes.
#[test]
fn a_finished_session_keeps_the_id_of_the_home_that_finished_it() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let go = r#"{"choice":"go"}"#;
    h.ok(&["next", "s", "--with-data", go, "--no-cleanup"]);
    let a = h.replaced_by("b");
    let record = h.bucket_version(&s3, "s");
    assert_eq!(record["home_id"], json!(a));
    s3.clear_requests();
    for _ in 0..2 {
        let out = h.ok(&["next", "s", "--no-cleanup"]).json();
        assert_eq!(out["action"], "done", "{out}");
    }
    let wrote: Vec<_> = s3
        .requests()
        .into_iter()
        .filter(|r| r.method != "GET" && r.method != "HEAD")
        .collect();
    assert!(wrote.is_empty(), "{wrote:?}");
    assert_eq!(h.bucket_version(&s3, "s"), record);
}

/// `text` without what differs between two runs of the same commands: the
/// scratch folder's path, the endpoint's address, the workspace's prefix,
/// session ids and times. Version numbers stay in: they have to agree.
fn settled(h: &Host, text: &str) -> String {
    let root = h.home.home.parent().unwrap().to_str().unwrap();
    let mut text = text
        .replace(root, "ROOT")
        .replace(&h.home.endpoint, "ENDPOINT")
        .replace(&workspace_prefix(&h.home.ws), "PREFIX");
    for (pattern, name) in [
        (r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", "ID"),
        (r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z", "TIME"),
    ] {
        let pattern = regex::Regex::new(pattern).unwrap();
        text = pattern.replace_all(&text, name).into_owned();
    }
    text
}

/// A record that names another home changes nothing any command answers:
/// not its exit code, and not a word it prints.
#[test]
fn a_record_that_names_another_home_has_no_effect() {
    let run = |other: bool| -> Vec<(Option<i32>, String, String)> {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3, "a");
        h.init("s");
        h.next("s");
        let name_another = || {
            if !other {
                return;
            }
            for version in [h.local_version("s"), h.bucket_version(&s3, "s")] {
                let mut version = version;
                version["home_id"] = json!("ffffffffffffffffffffffffffffffff");
                std::fs::write(h.version_path("s"), version.to_string()).unwrap();
                s3.put(&h.version_key("s"), version.to_string().as_bytes());
            }
        };
        let note = h.home.ws.join("note.txt");
        std::fs::write(&note, "note").unwrap();
        let note = note.to_str().unwrap();
        [
            &["status", "s"][..],
            &["session", "list"],
            &["context", "add", "s", "note.txt", "--from-file", note],
            &["context", "get", "s", "note.txt"],
            &["next", "s", "--with-data", r#"{"choice":"stay"}"#],
            &["rewind", "s"],
            &["next", "s", "--with-data", r#"{"choice":"go"}"#],
        ]
        .iter()
        .map(|args| {
            name_another();
            let out = h.run(args);
            (out.code, settled(&h, &out.stdout), settled(&h, &out.stderr))
        })
        .collect()
    };
    assert_eq!(run(true), run(false));
}

/// `rewind` leaves the id in the record; the `next` after it writes this
/// home's.
#[test]
fn rewind_leaves_the_id() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.init("s");
    a.next("s");
    let b = a.beside(&s3, "b");
    b.ok(&["rewind", "s"]);
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], a.id());
    assert_eq!(b.stored(), None);
    b.next("s");
    assert_eq!(a.bucket_version(&s3, "s")["home_id"], b.id());
}

/// The homes [`diverge`] has each side name.
const LOCAL_SIDE: &str = "11111111111111111111111111111111";
const REMOTE_SIDE: &str = "22222222222222222222222222222222";

/// Leave `h`'s session `s` in conflict: both sides moved on from one base,
/// each in a home of its own.
fn diverge(h: &Host, s3: &FakeS3) {
    let mut local = h.local_version("s");
    let version = local["version"].as_u64().unwrap();
    let mut remote = local.clone();
    local["version"] = json!(version + 1);
    local["last_sync_base"] = json!(version);
    remote["version"] = json!(version + 2);
    remote["last_sync_base"] = json!(version + 2);
    local["home_id"] = json!(LOCAL_SIDE);
    remote["home_id"] = json!(REMOTE_SIDE);
    std::fs::write(h.version_path("s"), local.to_string()).unwrap();
    s3.put(&h.version_key("s"), remote.to_string().as_bytes());
}

/// Every form of `koto init` that creates a session makes the id of a home
/// that has none, and the session's version record names it. Most forms
/// leave that record on this machine until the session's next write; where
/// the bucket has one already, it names the id too.
#[test]
fn every_init_that_creates_a_session_makes_the_id() {
    let forms = [
        "plain",
        "--parent",
        "--supersede",
        "--from-stdin",
        "--vars-file",
        "--attach-live",
        "--replace-terminal",
        "--koto-leg",
    ];
    let mut without = Vec::new();
    for form in forms {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3, "a");
        let template = h.template();
        let vars = h.home.ws.join("vars.json");
        std::fs::write(&vars, "[]").unwrap();
        let mut leg = String::new();
        match form {
            "--parent" | "--supersede" => {
                h.init("old");
            }
            "--replace-terminal" => {
                h.init("new");
                let go = r#"{"choice":"go"}"#;
                h.ok(&["next", "new", "--with-data", go, "--no-cleanup"]);
            }
            "--koto-leg" => {
                let legs = r#"{"legs":[{"name":"run","role":"run","template":"work.md"}]}"#;
                let mut args = vec!["request", "create", "--with-data", legs];
                args.extend(["--requested-by", "c", "--coordinator-of-record", "c"]);
                let request = h.ok(&args).json();
                leg = format!("{}:run", request["request_id"].as_str().unwrap());
            }
            _ => {}
        }
        // What the setup made is not what's asked about.
        if h.stored().is_some() {
            std::fs::remove_file(h.file()).unwrap();
        }

        let mut args = vec!["init", "new"];
        if form != "--from-stdin" {
            args.extend(["--template", template.as_str()]);
        }
        match form {
            "plain" => {}
            "--parent" => args.extend([form, "old"]),
            "--supersede" => args.extend(["--continues", "old", form]),
            "--vars-file" => args.extend([form, vars.to_str().unwrap()]),
            "--koto-leg" => args.extend([form, leg.as_str()]),
            _ => args.push(form),
        }
        let mut command = h
            .home
            .command_env(&[("KOTO_TEST_SYSTEM_ID", h.system.as_str())], &args);
        // The definition `--from-stdin` reads; the other forms read none.
        command.stdin(std::fs::File::open(&template).unwrap());
        let out = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{form}: {out:?}\n{stderr}");

        let mut records = vec![h.local_version("new")];
        if s3.object(&h.version_key("new")).is_some() {
            records.push(h.bucket_version(&s3, "new"));
        }
        let id = h.stored().map(|_| json!(h.id()));
        if id.is_none() || records.iter().any(|r| r.get("home_id") != id.as_ref()) {
            without.push(form);
        }
    }
    assert!(without.is_empty(), "no id made or named by: {without:?}");
}

/// An `init` refused because its name is taken makes no id. One refused
/// later, for a template that doesn't compile say, can leave an id behind.
#[test]
fn an_init_on_a_taken_name_makes_no_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    std::fs::remove_file(h.file()).unwrap();
    let template = h.template();
    let vars = h.home.ws.join("vars.json");
    std::fs::write(&vars, "[]").unwrap();
    let with_vars = ["--vars-file", vars.to_str().unwrap()];
    for extra in [&[][..], &with_vars, &["--replace-terminal"]] {
        let mut args = vec!["init", "s", "--template", template.as_str()];
        args.extend(extra);
        let out = h.run(&args);
        assert_ne!(out.code, Some(0), "{extra:?}\n{}", out.stdout);
        assert_eq!(h.stored(), None, "{extra:?}");
    }
}

/// `init --attach-live` on a session the local store started moves it into
/// the bucket, and makes the id for its version record when there is none.
#[test]
fn attaching_a_local_session_makes_the_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let template = h.template();
    let local = [("KOTO_SESSION_BACKEND", "local")];
    let out = h.run_env(&local, &["init", "s", "--template", &template]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    std::fs::remove_file(h.file()).unwrap();
    h.ok(&["init", "s", "--template", &template, "--attach-live"]);
    assert_eq!(h.bucket_version(&s3, "s")["home_id"], h.id());
    assert_eq!(h.local_version("s")["home_id"], h.id());
}

/// `resolve` keeps the id of the side that wins, not the one of the home it
/// is run in, and makes none. A side with none, or with a record koto can't
/// read, leaves the field out.
#[test]
fn resolve_keeps_the_id_of_the_side_that_wins() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.next("s");
    std::fs::remove_file(h.file()).unwrap();
    let resolve = |keep: &str| {
        h.ok(&["session", "resolve", "s", "--keep", keep]);
        let kept = h.bucket_version(&s3, "s");
        assert_eq!(h.local_version("s"), kept, "{keep}");
        kept.get("home_id").cloned()
    };
    for (keep, id) in [("local", LOCAL_SIDE), ("remote", REMOTE_SIDE)] {
        diverge(&h, &s3);
        assert_eq!(resolve(keep), Some(json!(id)), "{keep}");

        diverge(&h, &s3);
        if keep == "local" {
            let mut record = h.local_version("s");
            record.as_object_mut().unwrap().remove("home_id");
            std::fs::write(h.version_path("s"), record.to_string()).unwrap();
        } else {
            let mut record = h.bucket_version(&s3, "s");
            record.as_object_mut().unwrap().remove("home_id");
            s3.put(&h.version_key("s"), record.to_string().as_bytes());
        }
        assert_eq!(resolve(keep), None, "{keep}");
    }
    diverge(&h, &s3);
    s3.put(&h.version_key("s"), b"not a record");
    assert_eq!(resolve("remote"), None);
    assert_eq!(h.stored(), None);
}

/// `resolve --children` leaves a child's record as it is, the id included.
#[test]
fn resolve_leaves_a_childs_record() {
    for children in ["auto", "skip", "accept-local", "accept-remote"] {
        let s3 = FakeS3::start(BUCKET);
        let h = Host::new(&s3, "a");
        h.init("s");
        h.ok(&["init", "c", "--template", &h.template(), "--parent", "s"]);
        h.next("c");
        h.next("s");
        let mut child = h.local_version("c");
        child["home_id"] = json!("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee");
        std::fs::write(h.version_path("c"), child.to_string()).unwrap();
        s3.put(&h.version_key("c"), child.to_string().as_bytes());
        diverge(&h, &s3);
        h.ok(&[
            "session",
            "resolve",
            "s",
            "--keep",
            "local",
            "--children",
            children,
        ]);
        assert_eq!(
            h.bucket_version(&s3, "s")["home_id"],
            LOCAL_SIDE,
            "{children}"
        );
        assert_eq!(h.local_version("c"), child, "{children}");
        assert_eq!(h.bucket_version(&s3, "c"), child, "{children}");
    }
}

/// An import makes the id when it is the home's first command, writes it
/// into the copy's record, and leaves the question saying where it was
/// raised.
#[test]
fn an_import_writes_the_id_and_keeps_where_a_question_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let q = h.raise("s", "q1");
    let raised = h.id();
    std::fs::remove_file(h.file()).unwrap();

    let from = h.home.ws.clone();
    let to = fleet_home::mk(from.parent().unwrap().join("ws-other"));
    h.home.ws = to;
    h.ok(&["session", "import", "s", "--from", from.to_str().unwrap()]);
    assert_ne!(h.id(), raised);
    assert_eq!(h.local_version("s")["home_id"], h.id());

    let open = h.ok(&["decisions", "open", "--at", "s"]).json();
    let read = find_question(&open, q["id"].as_str().unwrap())
        .unwrap_or_else(|| panic!("no question: {open}"));
    assert_eq!(
        read["raised_in"],
        json!({ "home_id": raised, "machine": "a" })
    );
    assert_here(read, Ok(false));
}

// ---------------------------------------------------------------------
// Questions
// ---------------------------------------------------------------------

/// `open`, `history`, `show` and the answered questions of `next` all say
/// where a question was raised.
#[test]
fn every_question_read_says_where_it_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("p");
    h.child("c", "p");
    let q = h.raise_up("c", "q1");
    let id = q["id"].as_str().unwrap();
    let raised = json!({ "home_id": h.id(), "machine": "a" });
    assert_eq!(q["raised_in"], raised);
    let check = |what: &str, out: Value| {
        let read = find_question(&out, id).unwrap_or_else(|| panic!("{what}: {out}"));
        assert_eq!(read["raised_in"], raised, "{what}");
        assert_here(read, Ok(true));
    };
    check("open", h.ok(&["decisions", "open", "--at", "p"]).json());
    check(
        "history",
        h.ok(&["decisions", "history", &identity(&q)]).json(),
    );
    check("show", h.ok(&["decisions", "show", "c", id]).json());

    // The parent's copy of it keeps the field.
    let copies = h.ok(&["decisions", "copies", "--in", "p", "--json"]).json();
    assert_eq!(copies["accepted"][0]["record"]["raised_in"], raised);

    h.ok(&[
        "decisions",
        "answer",
        "c",
        id,
        "--in",
        "p",
        "--text",
        "yes",
        "--by",
        "session",
    ]);
    let next = h.next("c").json();
    let answered = &next["questions"][0];
    assert_eq!(answered["raised_in"], raised, "{next}");
    assert_here(answered, Ok(true));
}

/// The read across machines says it too, for a question raised here and,
/// from another machine's home, for the same one.
#[test]
fn the_fleet_read_says_where_a_question_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.init("p");
    a.child("c", "p");
    let out = a.ask_owner("c", "q1", &[]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let raised = json!({ "home_id": a.id(), "machine": "a" });
    let args = ["decisions", "open", "--person", "owner", "--at", "p"];
    let item = |h: &Host| {
        let read = h.ok(&args).json();
        let items = read["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{read}");
        assert_eq!(items[0]["raised_in"], raised, "{read}");
        items[0].clone()
    };
    assert_here(&item(&a), Ok(true));

    let b = a.beside(&s3, "b");
    b.next("p");
    assert_here(&item(&b), Ok(false));
}

/// Put `raised_in` (or none) into question `q`'s stored record.
fn rewrite_raised_in(h: &Host, session: &str, q: &Value, raised_in: Option<Value>) {
    let id = q["id"].as_str().unwrap();
    let mut changed = 0;
    let mut dirs = vec![h.root().join("sessions").join(session)];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut body) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if body["id"] != id || body["kind"] != "escalate" {
                continue;
            }
            match &raised_in {
                Some(r) => body["raised_in"] = r.clone(),
                None => {
                    body.as_object_mut().unwrap().remove("raised_in");
                }
            }
            std::fs::write(&path, body.to_string()).unwrap();
            changed += 1;
        }
    }
    assert!(changed > 0, "no record of {id} below {session}");
}

/// Each reason koto can't tell, in the order it checks them.
#[test]
fn each_reason_koto_cant_tell_where_a_question_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let q = h.raise("s", "q1");
    let own = h.system.clone();
    assert_here(&h.history_question(&q), Ok(true));

    h.system = "another machine".into();
    assert_here(&h.history_question(&q), Err("this_home_copied"));
    // The system gives no identifier now: not a copy, and not in order.
    h.system = String::new();
    assert_here(&h.history_question(&q), Err("this_home_id_unreadable"));
    h.system = own;
    std::fs::remove_file(h.file()).unwrap();
    assert_here(&h.history_question(&q), Err("this_home_has_no_id"));

    // A question raised before koto kept this comes first of all.
    rewrite_raised_in(&h, "s", &q, None);
    let read = h.history_question(&q);
    assert_here(&read, Err("question_has_no_home_id"));
    assert!(read.get("raised_in").is_none(), "{read}");
}

/// A question that names this machine and no home isn't one raised here,
/// whatever this home's id says.
#[test]
fn a_question_with_a_machine_and_no_home_isnt_raised_here() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let q = h.raise("s", "q1");
    rewrite_raised_in(&h, "s", &q, Some(json!({ "machine": "a" })));
    let read = h.history_question(&q);
    assert_eq!(read["raised_in"], json!({ "machine": "a" }));
    assert_here(&read, Err("question_has_no_home_id"));

    std::fs::remove_file(h.file()).unwrap();
    let read = h.history_question(&q);
    assert_here(&read, Err("question_has_no_home_id"));
}

/// A caller can't say where a question was raised.
#[test]
fn a_caller_cant_set_where_a_question_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let out = h.ask_owner("s", "q1", &["--subject", "raised_in=elsewhere"]);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    assert!(out.stdout.contains("raised_in"), "{}", out.stdout);
}

/// A decision that isn't a question says nothing about a home.
#[test]
fn only_a_question_says_where_it_was_raised() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let out = h
        .ok(&[
            "decisions",
            "record",
            "s",
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=which way",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ])
        .json();
    assert!(out["decision"].get("raised_in").is_none(), "{out}");
}

/// An inherited question is raised anew where it is inherited; the original
/// keeps its own home.
#[test]
fn an_inherited_question_names_the_home_that_inherited_it() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("p");
    h.child("c", "p");
    let q = h.raise_up("c", "q1");
    let first = h.id();
    h.ok(&[
        "next",
        "c",
        "--with-data",
        r#"{"choice":"go"}"#,
        "--no-cleanup",
    ]);
    std::fs::remove_file(h.file()).unwrap();
    let out = h
        .ok(&[
            "decisions",
            "inherit",
            &identity(&q),
            "--in",
            "p",
            "--by",
            "session",
        ])
        .json();
    let item = &out["item"];
    assert_ne!(h.id(), first);
    assert_eq!(
        item["raised_in"],
        json!({ "home_id": h.id(), "machine": "a" }),
        "{out}"
    );
    let original = h.ok(&["decisions", "show", "c", q["id"].as_str().unwrap()]);
    let original = original.json();
    let read =
        find_question(&original, q["id"].as_str().unwrap()).unwrap_or_else(|| panic!("{original}"));
    assert_eq!(read["raised_in"]["home_id"], first);
}
