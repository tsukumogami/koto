//! The decisions of a run that `koto init --replace-terminal` moved to
//! another name and `koto session replace` then replaced (koto#1482). They
//! keep the name they were recorded under, which the successor's header
//! doesn't hold; the session id beside it does, and that makes them the
//! successor's own. An entry of another session with the same name stays
//! refused.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

use fleet_home::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const STRANGER: &str = "11111111-2222-4333-8444-555555555555";

fn id_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().1
}

fn sid_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().0
}

/// One home with an anchor, on the shared store or on this machine's alone.
struct Desk {
    s3: fake_s3::FakeS3,
    home: Home,
    env: Vec<(&'static str, &'static str)>,
    anchor: String,
}

impl Desk {
    fn new(backend: &'static str) -> Self {
        let s3 = fake_s3::FakeS3::start(BUCKET);
        let floor = "koto-floor.v1.0.1.0";
        s3.put(floor, b"");
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        s3.set_last_modified(floor, std::time::SystemTime::now() - day);
        let home = Home::new(&s3, "machine-a");
        std::fs::write(home.ws.join("work.md"), TEMPLATE).unwrap();
        let env = vec![
            ("KOTO_SESSION_BACKEND", backend),
            ("KOTO_TEST_REPLACE_FLOOR", "0.1.0"),
        ];
        let anchor = home.anchor("top", &env);
        Desk {
            s3,
            home,
            env,
            anchor,
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        let held = [&self.env[..], &[("KOTO_ANCHOR", self.anchor.as_str())]].concat();
        self.home.run_env(&held, args)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let said = format!("{args:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(0), "{said}");
        serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null)
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "work.md"]);
    }

    /// Move the finished `name` aside for a new session of that name.
    fn move_aside(&self, name: &str) {
        let init = ["init", name, "--template", "work.md"];
        self.ok(&[&init[..], &["--replace-terminal"]].concat());
    }

    fn finish(&self, name: &str) {
        self.ok(&["next", name, "--no-cleanup"]);
    }

    /// Replace `name`; the successor's session id.
    fn replace(&self, name: &str, extra: &[&str]) -> String {
        let v = self.ok(&[&["session", "replace", name], extra].concat());
        v["successor"]["id"].as_str().unwrap().to_string()
    }

    fn record(&self, session: &str, kind: &[&str]) -> String {
        let head = ["decisions", "record", session, "--by", "session"];
        let v = self.ok(&[&head[..], kind].concat());
        let sid = v["decision"]["session"]["id"].as_str().unwrap();
        format!("{sid}/{}", v["id"].as_str().unwrap())
    }

    /// Ask `question` in `session`, of the session `of`.
    fn ask(&self, session: &str, question: &str, of: &str) -> String {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let to = format!("recipient=session:{of}");
        let kind = ["--kind", "escalate", "--outcome", "escalated"];
        let said = ["--subject", &q, "--subject", &text, "--subject", &to];
        self.record(session, &[&kind[..], &said].concat())
    }

    /// Ask `question` in `session` with its content stored beside it, of
    /// `to`, a recipient as `koto decisions record` takes it. An ask of the
    /// owner cites the attempt that couldn't decide it.
    fn ask_with_content(&self, session: &str, question: &str, to: &str) -> String {
        let options = json!([
            {"label": "left", "description": "d", "reason": "r"},
            {"label": "right", "description": "d", "reason": "r"},
        ]);
        let content = json!({
            "context": "c", "problem": "p", "question": "which way?", "options": options,
        });
        let content = serde_json::to_vec(&content).unwrap();
        let file = self.home.ws.join("content.json");
        std::fs::write(&file, &content).unwrap();
        let what = [
            "--subject",
            "what=which way",
            "--subject",
            "result=undecided",
        ];
        let kind = ["--kind", "judgment", "--outcome", "settled"];
        let tried = self.record(session, &[&kind[..], &what].concat());
        let basis = format!("{session}:{}", id_of(&tried));
        let q = format!("question={question}");
        let packet = format!("packet=sha256:{}", hex::encode(Sha256::digest(&content)));
        let to = format!("recipient={to}");
        let kind = [
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--basis",
            &basis,
        ];
        let said = ["--subject", &q, "--subject", "text=which way?"];
        let more = ["--subject", &to, "--subject", &packet];
        let asked = self.record(session, &[&kind[..], &said, &more].concat());
        let write = ["decisions", "content", "write", session, id_of(&asked)];
        self.ok(&[&write[..], &["--file", file.to_str().unwrap()]].concat());
        asked
    }

    /// A decision of `session` that is no question.
    fn judge(&self, session: &str) -> String {
        let kind = ["--kind", "judgment", "--outcome", "settled"];
        let said = ["--subject", "what=which way", "--subject", "result=decided"];
        self.record(session, &[&kind[..], &said].concat())
    }

    /// Answer `target`'s question `asked` with `text`, in the session `by`.
    fn answer(&self, target: &str, asked: &str, by: &str, text: &str) {
        let args = ["decisions", "answer", target, id_of(asked), "--in", by];
        self.ok(&[&args[..], &["--by", "session", "--text", text]].concat());
    }

    /// What `koto decisions raised` prints for `session`.
    fn raised(&self, session: &str) -> Value {
        self.ok(&["decisions", "raised", session])
    }

    /// The one entry `koto decisions raised` has in `session` for `asked`.
    fn need(&self, session: &str, asked: &str) -> Value {
        let raised = self.raised(session);
        let needs = raised["needs"].as_array().unwrap();
        let of_it: Vec<&Value> = needs.iter().filter(|n| n["identity"] == asked).collect();
        assert_eq!(of_it.len(), 1, "raised {session}, for {asked}: {raised}");
        of_it[0].clone()
    }

    fn history(&self, asked: &str) -> Value {
        self.ok(&["decisions", "history", asked])
    }

    /// Every entry `koto decisions list` has for `session`, one it can't
    /// read included.
    fn listed(&self, session: &str) -> Vec<Value> {
        let v = self.ok(&["decisions", "list", session, "--format", "v1"]);
        v["decisions"].as_array().unwrap().clone()
    }

    /// The entry [`Desk::listed`] has for the decision `identity`.
    fn listed_as(&self, session: &str, identity: &str) -> Value {
        let listed = self.listed(session);
        let of_it = listed.iter().find(|d| d["id"] == id_of(identity));
        of_it
            .unwrap_or_else(|| panic!("{identity}: {listed:?}"))
            .clone()
    }

    /// The questions `koto decisions open` has at the anchor.
    fn open(&self) -> Vec<String> {
        let read = self.ok(&["decisions", "open", "--at", &self.anchor]);
        let questions = read["questions"].as_array().unwrap().iter();
        let of = |q: &Value| q["identity"].as_str().unwrap().to_string();
        questions.map(of).collect()
    }

    /// The owner's listing at the anchor: the questions, and what it couldn't
    /// read. It reads the records on its own, apart from [`Desk::open`].
    fn owners(&self) -> (Vec<String>, Vec<Value>) {
        let args = ["decisions", "open", "--person", "owner", "--at"];
        let read = self.ok(&[&args[..], &[&self.anchor, "--format", "v1"]].concat());
        let of = |i: &Value| i["identity"].as_str().unwrap().to_string();
        let items = read["items"].as_array().unwrap().iter().map(of).collect();
        (items, unread(&read).clone())
    }

    /// The open questions, which both listings agree on, with nothing unread.
    fn open_questions(&self) -> Vec<String> {
        let (items, unread) = self.owners();
        assert_eq!(unread, Vec::<Value>::new());
        assert_eq!(items, self.open());
        items
    }

    /// All that both listings have for each open question, less its age.
    fn listings(&self) -> (Value, Value) {
        let here = self.ok(&["decisions", "open", "--at", &self.anchor]);
        let args = ["decisions", "open", "--person", "owner", "--at"];
        let mut owners = self.ok(&[&args[..], &[&self.anchor, "--format", "v1"]].concat());
        for item in owners["items"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("age_seconds").unwrap();
        }
        (here["questions"].clone(), owners["items"].clone())
    }

    fn koto_area(&self, session: &str) -> PathBuf {
        let sessions = self.home.home.join(".koto/sessions");
        sessions.join(session).join("ctx/koto")
    }

    /// Put `body` into `session`'s own store as its decision, here and, on
    /// the shared store, in the bucket.
    fn plant(&self, session: &str, body: &Value) {
        let id = body["id"].as_str().unwrap();
        let bytes = serde_json::to_vec(body).unwrap();
        std::fs::write(self.koto_area(session).join("decisions").join(id), &bytes).unwrap();
        if self.env[0].1 == "cloud" {
            let at = prefix_of(&self.s3, &self.home, session);
            let key = format!("{at}/{session}/ctx/koto/decisions/{id}");
            self.s3.put(&key, &bytes);
        }
    }
}

fn body_at(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

/// `w`, which asked the anchor a question, had its answer and recorded a
/// decision of its own, finished and moved aside to `w_r1`: the question and
/// the decision.
fn moved(desk: &Desk) -> (String, String) {
    desk.init("w");
    let asked = desk.ask("w", "which-way", &desk.anchor);
    desk.answer("w", &asked, &desk.anchor, "left");
    let judged = desk.judge("w");
    desk.finish("w");
    desk.move_aside("w");
    (asked, judged)
}

/// The question reads as settled with its answer, in `raised` and in
/// `history`, and isn't listed as open.
fn settled(desk: &Desk, session: &str, asked: &str) {
    let need = desk.need(session, asked);
    assert_eq!(need["state"], "settled", "{need}");
    let history = desk.history(asked);
    assert_eq!(history["standing"], "answered", "{history}");
    assert_eq!(history["answer"]["text"], "left", "{history}");
    assert_eq!(desk.open_questions(), Vec::<String>::new());
}

#[test]
fn a_question_of_a_run_moved_aside_and_replaced_reads_as_before_the_replace() {
    for backend in ["cloud", "local"] {
        let desk = Desk::new(backend);
        let (asked, _) = moved(&desk);
        settled(&desk, "w_r1", &asked);
        let before = (desk.need("w_r1", &asked), desk.history(&asked));

        let sid = desk.replace("w_r1", &[]);
        assert_ne!(sid, sid_of(&asked));
        settled(&desk, "w_r1", &asked);
        let after = (desk.need("w_r1", &asked), desk.history(&asked));
        assert_eq!(after, before, "{backend}");
    }
}

/// `history` finds the content stored with a question at the successor too,
/// after one move aside and after two.
#[test]
fn the_content_stored_with_a_question_is_found_at_the_successor() {
    for backend in ["cloud", "local"] {
        for moves in [1, 2] {
            let desk = Desk::new(backend);
            desk.init("w");
            let to = format!("session:{}", desk.anchor);
            let asked = desk.ask_with_content("w", "which-way", &to);
            desk.answer("w", &asked, &desk.anchor, "left");
            desk.finish("w");
            let mut name = "w".to_string();
            for _ in 0..moves {
                desk.move_aside(&name);
                name.push_str("_r1");
            }
            let before = desk.history(&asked);
            assert_eq!(before["question"]["content_stored"], true, "{before}");
            desk.replace(&name, &[]);
            assert_eq!(desk.history(&asked), before, "{backend}, {moves}");
        }
    }
}

#[test]
fn a_run_moved_aside_twice_and_replaced_keeps_its_decisions() {
    let desk = Desk::new("cloud");
    let (asked, judged) = moved(&desk);
    desk.move_aside("w_r1");
    settled(&desk, "w_r1_r1", &asked);
    let before = desk.need("w_r1_r1", &asked);
    let decided = desk.listed_as("w_r1_r1", &judged);

    desk.replace("w_r1_r1", &[]);
    settled(&desk, "w_r1_r1", &asked);
    assert_eq!(desk.need("w_r1_r1", &asked), before);
    assert_eq!(desk.listed_as("w_r1_r1", &judged), decided);
}

/// Under the name it was moved to, under another one, and with a new log.
#[test]
fn a_decision_that_is_no_question_is_kept_too() {
    for (extra, name) in [
        (&[][..], "w_r1"),
        (&["--as", "next"], "next"),
        (&["--restart"], "w_r1"),
    ] {
        let desk = Desk::new("cloud");
        let (asked, judged) = moved(&desk);
        let before = desk.listed_as("w_r1", &judged);
        desk.replace("w_r1", extra);
        assert_eq!(desk.listed_as(name, &judged), before, "{extra:?}");
        settled(&desk, name, &asked);
    }
}

/// The successor can be replaced and moved aside again, since nothing it
/// holds is unreadable. It holds no question: an answered one refuses both,
/// moved aside or not.
#[test]
fn a_run_moved_aside_and_replaced_can_be_replaced_and_moved_aside_again() {
    let desk = Desk::new("cloud");
    desk.init("w");
    let judged = desk.judge("w");
    desk.finish("w");
    desk.move_aside("w");
    let before = desk.listed("w_r1");
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(before[0]["id"], id_of(&judged));

    desk.replace("w_r1", &[]);
    assert_eq!(desk.listed("w_r1"), before);
    desk.replace("w_r1", &[]);
    assert_eq!(desk.listed("w_r1"), before);
    desk.move_aside("w_r1");
    assert_eq!(desk.listed("w_r1_r1"), before);
}

/// The run closed another run's question, in one of four ways. The question
/// reads after the replace as after the move aside alone, in `history` and in
/// both open listings. A mooted one isn't listed. The owner's listing keeps
/// one settled on their intent and one carried, each named as such.
#[test]
fn a_close_the_run_made_of_another_runs_question_still_counts() {
    let why = ["--reason", "the plan changed"];
    let words = ["--words", "yes", "--source-link", "x"];
    for (command, of, how, standing) in [
        ("moot", "w", &why[..], "moot"),
        ("moot", "owner", &why, "moot"),
        ("settle-on-intent", "owner", &words, "settled-on-intent"),
        ("carry", "owner", &why, "carried"),
    ] {
        for backend in ["cloud", "local"] {
            let what = format!("{command}, asked of {of}, {backend}");
            let desk = Desk::new(backend);
            desk.init("w");
            desk.init("x");
            let asked = match of {
                "owner" => desk.ask_with_content("x", "which-way", "person:owner"),
                run => desk.ask("x", "which-way", run),
            };
            let to = format!("anchor:{}", desk.anchor);
            let to = match command {
                "carry" => vec!["--to", &to],
                _ => Vec::new(),
            };
            let close = ["decisions", command, "x", id_of(&asked), "--in", "w"];
            desk.ok(&[&close[..], &["--by", "session"], how, &to].concat());
            desk.finish("w");
            desk.move_aside("w");
            let (history, listed) = (desk.history(&asked), desk.listings());
            assert_eq!(history["standing"], standing, "{what}");
            let items = listed.1.as_array().unwrap();
            let kinds: Vec<&str> = items.iter().map(|i| i["kind"].as_str().unwrap()).collect();
            let kept = Vec::from_iter((standing != "moot").then_some(standing));
            assert_eq!(kinds, kept, "{what}: {items:?}");
            assert_eq!(desk.owners().1, Vec::<Value>::new(), "{what}");

            desk.replace("w_r1", &[]);
            assert_eq!(desk.history(&asked), history, "{what}");
            assert_eq!(desk.listings(), listed, "{what}");
        }
    }
}

/// `koto session cleanup` can read what the run recorded, so it removes a
/// run that holds nothing of a question.
#[test]
fn a_run_moved_aside_and_replaced_can_be_cleaned_up() {
    for backend in ["cloud", "local"] {
        let desk = Desk::new(backend);
        desk.init("w");
        desk.judge("w");
        desk.finish("w");
        desk.move_aside("w");
        desk.replace("w_r1", &[]);
        assert!(desk.koto_area("w_r1").exists());
        let out = desk.run(&["session", "cleanup", "w_r1"]);
        let said = format!("{backend}: {}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(0), "{said}");
        assert!(!desk.koto_area("w_r1").exists(), "{said}");
    }
}

/// A question the successor asks afterwards is its own and is listed.
#[test]
fn a_question_asked_after_the_replace_is_listed_beside_the_settled_one() {
    let desk = Desk::new("cloud");
    let (asked, _) = moved(&desk);
    let sid = desk.replace("w_r1", &[]);
    let since = desk.ask("w_r1", "what-now", &desk.anchor);
    assert_eq!(sid_of(&since), sid);
    assert_eq!(desk.open_questions(), [since]);
    assert_eq!(desk.need("w_r1", &asked)["state"], "settled");
}

/// Entries of another session, one with the name the run had and one with
/// the name it was moved to, are no entries of the successor: `raised` and
/// `history` don't have them, and the open listing names them as unread.
#[test]
fn an_entry_of_another_session_with_the_same_name_stays_refused() {
    for backend in ["cloud", "local"] {
        let desk = Desk::new(backend);
        moved(&desk);
        desk.replace("w_r1", &[]);
        // The new `w` is another session with the name the run had, and
        // koto wrote this question for it.
        let theirs = desk.ask("w", "their-way", &desk.anchor);
        let file = desk.koto_area("w").join("decisions").join(id_of(&theirs));
        for (name, sid) in [
            ("w", sid_of(&theirs)),
            ("w", STRANGER),
            ("w_r1", sid_of(&theirs)),
            ("w_r1", STRANGER),
        ] {
            let mut body = body_at(&file);
            assert_eq!(body["session"]["name"], "w");
            body["session"] = json!({"name": name, "id": sid});
            body["id"] = json!("000000000777");
            desk.plant("w_r1", &body);

            let what = format!("{backend}, {name} {sid}");
            let identity = format!("{sid}/000000000777");
            let raised = desk.raised("w_r1").to_string();
            assert!(!raised.contains("000000000777"), "{what}: {raised}");
            let out = desk.run(&["decisions", "history", &identity]);
            assert_eq!(out.code, Some(2), "{what}: {}", out.stdout);
            assert!(
                out.stdout.contains("decision_not_found"),
                "{what}: {}",
                out.stdout
            );
            assert_eq!(desk.open(), [theirs.as_str()], "{what}");
            let (items, named) = desk.owners();
            assert_eq!(items, [theirs.as_str()], "{what}");
            assert_eq!(named.len(), 1, "{what}: {named:?}");
            let part = named[0]["part"].as_str().unwrap();
            assert!(part.contains("000000000777"), "{what}: {named:?}");
        }
    }
}

/// `w` was imported from another workspace, with a decision it had recorded
/// there. After a move aside and a replace, that decision and the question
/// it asked since the import both read as before.
#[test]
fn an_import_moved_aside_and_replaced_keeps_what_it_brought_and_what_it_asked() {
    let desk = Desk::new("cloud");
    let from = mk(desk.home._root.path().join("ws-from"));
    std::fs::write(from.join("work.md"), TEMPLATE).unwrap();
    let there = |args: &[&str]| -> Value {
        let out = desk
            .home
            .command_env(&desk.env, args)
            .env("KOTO_ANCHOR", &desk.anchor)
            .current_dir(&from)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {said}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    there(&["init", "w", "--template", "work.md"]);
    let kind = ["--kind", "judgment", "--outcome", "settled"];
    let said = ["--subject", "what=first", "--subject", "result=decided"];
    let record = ["decisions", "record", "w", "--by", "session"];
    let brought = there(&[&record[..], &kind, &said].concat());
    let brought = brought["id"].clone();
    desk.ok(&["session", "import", "w", "--from", from.to_str().unwrap()]);

    let asked = desk.ask("w", "which-way", &desk.anchor);
    desk.answer("w", &asked, &desk.anchor, "left");
    desk.finish("w");
    desk.move_aside("w");
    settled(&desk, "w_r1", &asked);
    let before = desk.listed("w_r1");
    assert!(before.iter().any(|d| d["id"] == brought), "{before:?}");

    desk.replace("w_r1", &[]);
    settled(&desk, "w_r1", &asked);
    // The successor lists the answer it was given beside them.
    let (answers, after): (Vec<Value>, Vec<Value>) = desk
        .listed("w_r1")
        .into_iter()
        .partition(|d| d["decision"]["kind"] == "answer");
    assert_eq!(after, before);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["counted"], true, "{answers:?}");
}
