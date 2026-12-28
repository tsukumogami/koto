//! The koto home's id: who makes `home-id.json`, what a question says about
//! where it was raised, and `koto session new-home-id`.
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
    backend: &'static str,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str) -> Self {
        Host {
            home: Home::new(s3, machine),
            system: format!("system of {machine}"),
            backend: "cloud",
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
        let mut all = vec![
            ("KOTO_TEST_SYSTEM_ID", self.system.as_str()),
            ("KOTO_SESSION_BACKEND", self.backend),
        ];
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
        let file = self.home.ws.join(format!("need-{question}.json"));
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

/// `out` raised a question on machine `a` that names the home `home_id`, or
/// the machine alone.
fn assert_raised_in(out: &Out, home_id: Option<&str>) {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let expected = match home_id {
        Some(id) => json!({ "home_id": id, "machine": "a" }),
        None => json!({ "machine": "a" }),
    };
    assert_eq!(out.json()["decision"]["raised_in"], expected);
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

/// A home's first session makes the id, and every later command keeps it.
#[test]
fn a_new_home_gets_one_id_and_keeps_it() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    assert_eq!(h.says(), ("none".into(), None));
    h.init("s");
    let made = h.stored();
    let first = h.raise("s", "q1");
    assert_eq!(h.stored(), made);
    let stored = h.stored().unwrap();
    let id = h.id();
    assert_eq!(id.len(), 32, "{stored}");
    assert_eq!(h.says(), ("ok".into(), Some(id.clone())));
    h.next("s");
    h.init("t");
    let second = h.raise("t", "q2");
    assert_eq!(h.stored().unwrap(), stored);
    for q in [first, second] {
        assert_eq!(q["raised_in"], json!({ "home_id": id, "machine": "a" }));
    }
    // The system's identifier itself is nowhere in the file.
    assert!(!stored.contains(&h.system), "{stored}");
}

/// Two first questions at once leave one id, and both carry that one.
#[test]
fn two_first_questions_at_once_share_one_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let names = ["s0", "s1", "s2", "s3"];
    for name in names {
        h.init(name);
    }
    std::fs::remove_file(h.file()).unwrap();
    let start = std::sync::Barrier::new(names.len());
    let raised: Vec<Value> = std::thread::scope(|threads| {
        let raising: Vec<_> = names
            .iter()
            .map(|name| {
                let (h, start) = (&h, &start);
                threads.spawn(move || {
                    start.wait();
                    h.raise(name, &format!("q-{name}"))
                })
            })
            .collect();
        raising.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let id = h.id();
    for q in raised {
        assert_eq!(q["raised_in"]["home_id"], id, "{q}");
    }
}

/// Apart from raising a question, only starting, importing or carrying on a
/// session makes an id (`step_home_test.rs`). A command that writes
/// something else to a session makes none, and neither does one that only
/// reads.
#[test]
fn a_command_that_raises_no_question_makes_no_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let q = identity(&h.raise("s", "q1"));
    std::fs::remove_file(h.file()).unwrap();
    let template = h.template();
    let note = h.home.ws.join("note.txt");
    std::fs::write(&note, "note").unwrap();
    let note = note.to_str().unwrap();
    for args in [
        &["context", "add", "s", "note.txt", "--from-file", note][..],
        &["session", "update", "s", "--intent", "what it is for"],
        &[
            "session",
            "start",
            "r",
            "--parent=s",
            "--needs-agent",
            "--role=worker",
            "--template",
            &template,
            "--inputs={}",
        ],
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=h",
            "--source=startup",
        ],
        &["session", "dir"],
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
/// line, and raises the question as before.
#[test]
fn a_root_that_cant_be_written_is_no_error() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    // Makes what else a raise keeps in the root.
    h.raise("s", "q1");
    std::fs::remove_file(h.file()).unwrap();
    mode(&h.root(), 0o555);
    let writable = std::fs::write(h.root().join("probe"), "").is_ok();
    let out = h.ask_owner("s", "q2", &[]);
    mode(&h.root(), 0o755);
    if writable {
        eprintln!("skipped: this user writes into a directory with mode 0555");
        return;
    }
    let said = out
        .stderr
        .lines()
        .filter(|l| l.contains("couldn't make an id for this koto home"))
        .count();
    assert_eq!(said, 1, "{}", out.stderr);
    assert_eq!(h.stored(), None);
    assert_raised_in(&out, None);
}

/// A file with no `check` can't be read; one whose check says the system
/// had no identifier can, and stays as it is on a system that has one now.
#[test]
fn a_file_with_no_check_isnt_a_home_with_no_identifier() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.system = String::new();
    h.init("s");
    h.raise("s", "q1");
    let (id, stored) = (h.id(), h.stored().unwrap());
    let none = ("no_system_identifier".to_string(), Some(id.clone()));
    assert_eq!(h.says(), none);

    h.system = "the system has one now".into();
    assert_raised_in(&h.ask_owner("s", "q2", &[]), Some(&id));
    assert_eq!(h.says(), none);
    assert_eq!(h.stored().unwrap(), stored);

    let bare = json!({ "home_id": id }).to_string();
    std::fs::write(h.file(), &bare).unwrap();
    assert_eq!(h.says(), ("unreadable".into(), None));
    let out = h.ask_owner("s", "q3", &[]);
    assert_raised_in(&out, None);
    assert!(out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert_eq!(h.stored().unwrap(), bare);
}

/// A file in order on a system that gives no identifier now: the warning
/// doesn't send a person to replace the good id, which is back with the
/// identifier.
#[test]
fn a_good_id_isnt_given_up_while_the_system_gives_no_identifier() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    h.raise("s", "q1");
    let (id, stored) = (h.id(), h.stored().unwrap());
    let own = std::mem::take(&mut h.system);
    assert_eq!(h.says(), ("unreadable".into(), None));
    let out = h.ask_owner("s", "q2", &[]);
    assert_raised_in(&out, None);
    assert!(out.stderr.contains("gives no identifier"), "{}", out.stderr);
    assert!(!out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert_eq!(h.stored().unwrap(), stored);

    h.system = own;
    assert_eq!(h.says(), ("ok".into(), Some(id)));
}

// ---------------------------------------------------------------------
// A copied home
// ---------------------------------------------------------------------

/// A copied home writes no id: its questions name the machine alone, and
/// raising one says what a person can do. The command gives it an id of its
/// own, once.
#[test]
fn a_copied_home_writes_no_id_until_a_person_gives_it_one() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let before = h.raise("s", "before");
    let (original, copy) = (h.id(), h.stored());
    assert_eq!(before["raised_in"]["home_id"], original);

    h.system = "another machine".into();
    assert_eq!(h.says(), ("copied".into(), None));
    let out = h.ask_owner("s", "copied", &[]);
    assert_raised_in(&out, None);
    assert!(out.stderr.contains("new-home-id"), "{}", out.stderr);
    assert_eq!(h.stored(), copy);
    assert_here(&h.history_question(&before), Err("this_home_copied"));

    let new = h.ok(&["session", "new-home-id"]).json();
    assert_eq!(new["old_home_id"], original);
    let id = h.id();
    assert_eq!(new["home_id"], id);
    assert_ne!(id, original);
    assert_eq!(h.says(), ("ok".into(), Some(id.clone())));
    assert_raised_in(&h.ask_owner("s", "after", &[]), Some(&id));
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
    h.raise("s", "q1");
    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    assert_eq!(refusal.json()["home_id_state"], "no_system_identifier");
}

/// koto takes a home copied on the same machine for the original. With
/// `--replace` a person gives the copy an id of its own, and the original
/// keeps its one.
#[test]
fn a_copy_on_the_same_machine_gets_its_own_id_with_replace() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let before = h.raise("s", "before");
    let (original, stored) = (h.id(), h.stored());

    let copy = h.beside(&s3, "a");
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .args([h.root(), copy.root()])
        .status()
        .unwrap();
    assert!(copied.success());
    assert_eq!(copy.says(), ("ok".into(), Some(original.clone())));
    assert_here(&copy.history_question(&before), Ok(true));
    let refusal = copy.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    let refusal = refusal.json();
    assert_eq!(refusal["home_id_state"], "ok", "{refusal}");
    assert!(
        refusal["error"].as_str().unwrap().contains("--replace"),
        "{refusal}"
    );
    assert_eq!(copy.stored(), stored);

    let new = copy.ok(&["session", "new-home-id", "--replace"]).json();
    let id = copy.id();
    assert_eq!(new, json!({ "old_home_id": original, "home_id": id }));
    assert_ne!(id, original);
    assert_eq!(copy.says(), ("ok".into(), Some(id.clone())));
    assert_here(&copy.history_question(&before), Ok(false));
    assert_raised_in(&copy.ask_owner("s", "after", &[]), Some(&id));

    assert_eq!(h.stored(), stored);
    assert_eq!(h.says(), ("ok".into(), Some(original)));
    assert_here(&h.history_question(&before), Ok(true));
}

/// `--replace` has nothing to replace in a home with no id, and replaces
/// one made on a system with no identifier.
#[test]
fn replace_at_the_other_states() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    let refusal = h.run(&["session", "new-home-id", "--replace"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    let refusal = refusal.json();
    assert_eq!(refusal["code"], "new_home_id_not_needed", "{refusal}");
    assert_eq!(refusal["home_id_state"], "none", "{refusal}");
    assert_eq!(h.stored(), None);

    h.system = String::new();
    h.init("s");
    h.raise("s", "q1");
    let old = h.id();
    let new = h.ok(&["session", "new-home-id", "--replace"]).json();
    assert_eq!(new, json!({ "old_home_id": old, "home_id": h.id() }));
    assert_ne!(h.id(), old);
}

/// While the system gives no identifier, a file in order is replaced only
/// when a person asks for that.
#[test]
fn a_good_id_koto_cant_check_is_replaced_only_when_asked_for() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    h.raise("s", "q1");
    let (good, stored) = (h.id(), h.stored());
    h.system = String::new();

    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    let refusal = refusal.json();
    assert_eq!(refusal["code"], "new_home_id_not_needed", "{refusal}");
    assert_eq!(refusal["home_id_state"], "unreadable", "{refusal}");
    let why = refusal["error"].as_str().unwrap();
    assert!(why.contains("gives no identifier"), "{why}");
    assert!(why.contains("--replace"), "{why}");
    assert_eq!(h.stored(), stored);

    let new = h.ok(&["session", "new-home-id", "--replace"]).json();
    assert_eq!(new, json!({ "old_home_id": good, "home_id": h.id() }));
    assert_eq!(h.says(), ("no_system_identifier".into(), Some(h.id())));
}

/// An id file koto may not open can hold a good id: the warning says to
/// mend the access and doesn't name the command that would replace it.
#[test]
fn a_file_koto_cant_open_isnt_a_reason_for_a_new_id() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.raise("s", "q1");
    let id = h.id();
    mode(&h.file(), 0o000);
    if h.stored().is_some() {
        eprintln!("skipped: this user reads a file with mode 0000");
        return;
    }
    let out = h.ask_owner("s", "q2", &[]);
    assert_raised_in(&out, None);
    assert!(out.stderr.contains("can't open"), "{}", out.stderr);
    assert!(!out.stderr.contains("new-home-id"), "{}", out.stderr);
    mode(&h.file(), 0o600);
    assert_eq!(h.says(), ("ok".into(), Some(id)));
}

/// The command doesn't replace a file koto can't open either, unless a
/// person asks for that; it then has no old id to name.
#[test]
fn a_file_koto_cant_open_is_replaced_only_when_asked_for() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.raise("s", "q1");
    let stored = h.stored();
    mode(&h.file(), 0o000);
    if h.stored().is_some() {
        eprintln!("skipped: this user reads a file with mode 0000");
        return;
    }
    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    let refusal = refusal.json();
    assert_eq!(refusal["code"], "new_home_id_not_needed", "{refusal}");
    assert_eq!(refusal["home_id_state"], "unreadable", "{refusal}");
    let why = refusal["error"].as_str().unwrap();
    assert!(why.contains("mend the access"), "{why}");
    mode(&h.file(), 0o600);
    assert_eq!(h.stored(), stored);

    mode(&h.file(), 0o000);
    let new = h.ok(&["session", "new-home-id", "--replace"]).json();
    assert_eq!(new, json!({ "old_home_id": null, "home_id": h.id() }));
    assert_eq!(h.says(), ("ok".into(), Some(h.id())));
}

/// A link whose target is missing is a file koto can't open, not a home
/// with no id: no question makes an id in its place, and a person can.
#[test]
fn a_link_to_a_missing_file_isnt_a_home_with_no_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    std::fs::remove_file(h.file()).unwrap();
    let target = h.root().join("not-there.json");
    std::os::unix::fs::symlink(&target, h.file()).unwrap();
    let is_link = || h.file().symlink_metadata().unwrap().is_symlink();
    assert_eq!(h.says(), ("unreadable".into(), None));
    let out = h.ask_owner("s", "q1", &[]);
    assert_raised_in(&out, None);
    assert!(out.stderr.contains("can't open"), "{}", out.stderr);

    let refusal = h.run(&["session", "new-home-id"]);
    assert_eq!(refusal.code, Some(2), "{}", refusal.stderr);
    let refusal = refusal.json();
    assert_eq!(refusal["home_id_state"], "unreadable", "{refusal}");
    let why = refusal["error"].as_str().unwrap();
    assert!(why.contains("mend the access"), "{why}");
    assert!(is_link());

    let new = h.ok(&["session", "new-home-id", "--replace"]).json();
    assert_eq!(new, json!({ "old_home_id": null, "home_id": h.id() }));
    assert_eq!(h.says(), ("ok".into(), Some(h.id())));
    assert!(!is_link());
    assert!(!target.exists());
    let q = h.raise("s", "q2");
    assert_eq!(q["raised_in"]["home_id"], json!(h.id()), "{q}");
}

/// A link to a file that is there reads as the file does, and stays a link.
#[test]
fn a_link_to_an_id_file_reads_as_the_file() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.raise("s", "q1");
    let id = h.id();
    let target = h.root().join("elsewhere.json");
    std::fs::rename(h.file(), &target).unwrap();
    std::os::unix::fs::symlink(&target, h.file()).unwrap();
    assert_eq!(h.says(), ("ok".into(), Some(id.clone())));
    let q = h.raise("s", "q2");
    assert_eq!(q["raised_in"]["home_id"], json!(id), "{q}");
    assert!(h.file().symlink_metadata().unwrap().is_symlink());
}

// ---------------------------------------------------------------------
// Questions
// ---------------------------------------------------------------------

/// An import leaves a question saying where it was raised, whatever id the
/// home it runs in has.
#[test]
fn an_import_keeps_where_a_question_was_raised() {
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

    let read = |here| {
        let open = h.ok(&["decisions", "open", "--at", "s"]).json();
        let read = find_question(&open, q["id"].as_str().unwrap())
            .unwrap_or_else(|| panic!("no question: {open}"));
        assert_eq!(
            read["raised_in"],
            json!({ "home_id": raised, "machine": "a" })
        );
        assert_here(read, here);
    };
    read(Ok(false));
    std::fs::remove_file(h.file()).unwrap();
    read(Err("this_home_has_no_id"));
}

/// `open`, `history`, `show`, `list` and the answered questions of `next`
/// all say where a question was raised.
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
    check(
        "list",
        h.ok(&["decisions", "list", "c", "--format", "v1"]).json(),
    );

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

    // The tick brings `p` to b's store and makes b's id.
    let b = a.beside(&s3, "b");
    b.next("p");
    assert_ne!(b.id(), a.id());
    assert_here(&item(&b), Ok(false));
    std::fs::remove_file(b.file()).unwrap();
    assert_here(&item(&b), Err("this_home_has_no_id"));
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

/// A `raised_in` in a shape only a later koto knows counts as none. The
/// question reads as before, and its record keeps what it says.
#[test]
fn a_raised_in_of_another_shape_counts_as_none() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    // The record is changed on disk alone, which a bucket would notice.
    h.backend = "local";
    h.init("s");
    let q = h.raise("s", "q1");
    let id = q["id"].as_str().unwrap();
    for later in [
        json!({ "home_id": h.id() }),
        json!({ "home_id": { "id": h.id() }, "machine": "a" }),
        json!("a"),
    ] {
        rewrite_raised_in(&h, "s", &q, Some(later.clone()));
        let show = h.ok(&["decisions", "show", "s", id]).json();
        assert_eq!(show["decision"]["raised_in"], later, "{show}");
        for read in [&show, &h.history_question(&q)] {
            assert_here(read, Err("question_has_no_home_id"));
            assert!(read.get("raised_in").is_none(), "{read}");
        }
    }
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
