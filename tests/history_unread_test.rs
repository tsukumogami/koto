//! What `decisions history` says of the records aimed at a question that it
//! can't read (koto#1245): it names them in `unread`, the list is always
//! there, and it's empty when there is nothing to name.
//!
//! The scratch homes share one in-process bucket from `support/fake_s3.rs`;
//! the local-store cases use one home and no bucket.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use fleet_home::*;
use koto::decisions::attest::Attestation;
use serde_json::{json, Value};

/// Two machines with a checkout of one workspace at the same path, so a
/// session keeps its place in the bucket whichever of them writes it.
/// `worker` raised a question to `director`, which dispatched it.
struct Shared {
    s3: FakeS3,
    here: Home,
    there: Home,
    /// The question's identity.
    question: String,
}

fn start(home: &Home, name: &str, by: Option<&str>) {
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
    if let Some(by) = by {
        args.extend(["--dispatched-by", by]);
    }
    home.ok(&args);
}

/// Give `to` the copy of `session` that `from` holds, without what `from`
/// noted of its own syncs, and read the session there once: that read asks
/// the bucket and leaves `to`'s own sync stamp.
fn copy_over(from: &Home, to: &Home, session: &str) {
    let dir = |home: &Home| home.home.join(".koto/sessions").join(session);
    copy_dir(&dir(from), &dir(to));
    to.ok(&["status", session]);
    assert!(dir(to).join(STAMP).is_file(), "{session} has no sync stamp");
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let (path, target) = (entry.path(), to.join(&name));
        if path.is_dir() {
            copy_dir(&path, &target);
        } else if !name.to_str().unwrap().starts_with("cloud-") && name != VERSION {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

impl Shared {
    /// This machine holds a copy of both sessions.
    fn new() -> Self {
        Self::holding(&["director", "worker"])
    }

    /// This machine holds a copy of `held`, made before any answer.
    fn holding(held: &[&str]) -> Self {
        let s3 = FakeS3::start(BUCKET);
        let there = Home::new(&s3, "machine-there");
        let mut here = Home::new(&s3, "machine-here");
        here.ws = there.ws.clone();
        start(&there, "director", None);
        start(&there, "worker", Some("director"));
        let question = there.raise("worker", "which-way", "session:director");
        there.ok(&["decisions", "backfill-aimed-index"]);
        for session in held {
            copy_over(&there, &here, session);
        }
        Shared {
            s3,
            here,
            there,
            question,
        }
    }

    fn sid(&self) -> &str {
        self.question.split_once('/').unwrap().0
    }

    fn id(&self) -> &str {
        self.question.split_once('/').unwrap().1
    }

    /// `director` answers on the other machine: the answer's id.
    fn answer_there(&self) -> String {
        self.answer(&self.there)
    }

    fn answer(&self, home: &Home) -> String {
        let to = ["decisions", "answer", "worker", self.id()];
        let how = ["--in", "director", "--text", "go left", "--by", "session"];
        let made = home.ok(&[&to[..], &how].concat());
        made["id"].as_str().unwrap().to_string()
    }

    /// `name`'s place in the bucket.
    fn at(&self, name: &str) -> String {
        format!("{}/{name}", workspace_prefix(&self.here.ws))
    }

    /// The bucket's key of record `id`, held by `holder`.
    fn key(&self, holder: &str, id: &str) -> String {
        let key = format!("{}/ctx/koto/aimed/{}/{id}", self.at(holder), self.sid());
        assert!(
            self.s3.object(&key).is_some(),
            "{key}: {:?}",
            self.s3.keys()
        );
        key
    }

    /// The part that stands for the index's records at this raiser.
    fn all(&self) -> String {
        format!("records aimed at questions of {}", self.sid())
    }

    /// The part that names record `id` of `holder`.
    fn record(&self, holder: &str, id: &str) -> String {
        format!(
            "record {id} of {holder} aimed at a question of {}",
            self.sid()
        )
    }

    /// Store a record in the bucket under `holder`, with its pointer.
    fn put_record(&self, holder: &str, id: &str, bytes: &[u8]) {
        let pointer = format!("koto-aimed/{}/{}/{id}", self.sid(), self.at(holder));
        self.s3.put(&pointer, b"");
        let key = format!("{}/ctx/koto/aimed/{}/{id}", self.at(holder), self.sid());
        self.s3.put(&key, bytes);
    }

    /// The history here names exactly `parts`, each `[machine, part, words
    /// of the reason]`; the history.
    fn names(&self, parts: &[[&str; 3]]) -> Value {
        names(&self.here, &[], &self.question, parts)
    }
}

const LOCAL: (&str, &str) = ("KOTO_SESSION_BACKEND", "local");
const ELSEWHERE: &str = "not known";
/// The part that says the index isn't marked complete, as koto prints it.
const MARK: &str = "completion mark of the index of aimed records";
/// The files a synced session's directory holds: its sync stamp, and its
/// version record.
const STAMP: &str = "cloud-sync.json";
const VERSION: &str = "version.json";

fn history_env(home: &Home, env: &[(&str, &str)], identity: &str) -> Value {
    let out = home.run_env(env, &["decisions", "history", identity]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()
}

/// The help says what the command reads under each backend.
#[test]
fn the_help_says_what_history_reads_under_each_backend() {
    use clap::CommandFactory;
    let mut root = koto::cli::App::command();
    let decisions = root.find_subcommand_mut("decisions").unwrap();
    let history = decisions.find_subcommand_mut("history").unwrap();
    let help = history.render_long_help().to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for says in [
        "Under the local backend it reads the local store only",
        "under the cloud backend it may also ask the bucket",
    ] {
        assert!(help.contains(says), "the help doesn't say {says:?}: {help}");
    }
}

fn names(home: &Home, env: &[(&str, &str)], identity: &str, parts: &[[&str; 3]]) -> Value {
    let read = history_env(home, env, identity);
    assert_eq!(unread(&read).len(), parts.len(), "{read}");
    for [machine, part, words] in parts {
        let found = unread(&read).iter().any(|u| {
            u["part"] == *part
                && u["machine"].as_str().unwrap().contains(machine)
                && u["reason"].as_str().unwrap().contains(words)
        });
        assert!(found, "{machine}, {part}, {words}: {read}");
    }
    read
}

/// How many of the history's entries are of kind `entry`.
fn count(read: &Value, entry: &str) -> usize {
    let entries = read["entries"].as_array().unwrap();
    entries.iter().filter(|e| e["entry"] == entry).count()
}

/// The directory here that holds `holder`'s records aimed at `sid`.
fn aimed_dir(home: &Home, holder: &str, sid: &str) -> std::path::PathBuf {
    let sessions = home.home.join(".koto/sessions");
    sessions.join(holder).join("ctx/koto/aimed").join(sid)
}

fn history(home: &Home, identity: &str) -> Value {
    home.ok(&["decisions", "history", identity])
}

/// A session the index names may also be held here. The copy here is older
/// than the bucket's, so the answer in the bucket is read from there. Both
/// copies hold a sync stamp, so the bucket is asked.
#[test]
fn an_answer_missing_from_an_older_copy_here_is_read_from_the_bucket() {
    let s = Shared::new();
    assert_eq!(history(&s.here, &s.question)["open"], true);
    s.answer_there();
    assert_eq!(history(&s.there, &s.question)["open"], false);

    s.s3.clear_requests();
    let read = history(&s.here, &s.question);
    let index = format!("koto-aimed/{}/", s.sid());
    let asked = s.s3.requests();
    assert!(
        (asked.iter()).any(|r| r.list_prefix.as_deref() == Some(index.as_str())),
        "the bucket's index wasn't asked"
    );
    assert_eq!(
        read["answer"]["text"], "go left",
        "the history is just shorter, and nothing says so: {read}"
    );
    assert_eq!(read["open"], false, "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
}

// --- A complete read --------------------------------------------------------

/// The list is there and empty when everything was read, wherever the
/// records are: here, or only in the bucket.
#[test]
fn a_complete_read_has_an_empty_list() {
    for held in [&["director", "worker"][..], &["worker"]] {
        let s = Shared::holding(held);
        s.names(&[]);
        s.answer_there();
        for home in [&s.here, &s.there] {
            let read = names(home, &[], &s.question, &[]);
            assert_eq!(read["answer"]["text"], "go left", "{read}");
            assert_eq!(count(&read, "answer"), 1, "{read}");
        }
    }
}

/// A store that never met a bucket reads whole, and asks nothing of one.
#[test]
fn a_complete_read_of_a_local_store_has_an_empty_list() {
    let (s3, home, question) = local_pair();
    names(&home, &[LOCAL], &question, &[]);
    answer_here(&home, &question);
    let read = names(&home, &[LOCAL], &question, &[]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
    assert!(s3.requests().is_empty());
}

/// One local store holding `director` and `worker`, and the question.
fn local_pair() -> (FakeS3, Home, String) {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-here");
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let template = template.to_str().unwrap();
    let ok = |args: &[&str]| -> Value {
        let out = home.run_env(&[LOCAL], args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.json()
    };
    ok(&["init", "director", "--template", template]);
    let by = ["--dispatched-by", "director"];
    ok(&[&["init", "worker", "--template", template][..], &by].concat());
    let made = ok(&[
        "decisions",
        "record",
        "worker",
        "--by",
        "session",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=which-way",
        "--subject",
        "text=which way?",
        "--subject",
        "recipient=session:director",
    ]);
    let sid = made["decision"]["session"]["id"].as_str().unwrap();
    let question = format!("{sid}/{}", made["id"].as_str().unwrap());
    (s3, home, question)
}

fn answer_here(home: &Home, question: &str) -> String {
    let id = question.split_once('/').unwrap().1;
    let to = ["decisions", "answer", "worker", id, "--in", "director"];
    let how = ["--text", "go left", "--by", "session"];
    let out = home.run_env(&[LOCAL], &[&to[..], &how].concat());
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()["id"].as_str().unwrap().to_string()
}

// --- The index --------------------------------------------------------------

#[test]
fn an_index_the_bucket_wont_list_is_named() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    s.s3.fail("LIST", &format!("koto-aimed/{}/", s.sid()), 500);
    let read = s.names(&[[ELSEWHERE, &s.all(), "couldn't be read from the bucket"]]);
    assert_eq!(read["open"], true, "{read}");
}

#[test]
fn an_index_that_doesnt_answer_in_time_is_named() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    let root = format!("koto-aimed/{}/", s.sid());
    s.s3.stall("LIST", &root, std::time::Duration::from_secs(30));
    let begun = std::time::Instant::now();
    let why = "couldn't be read from the bucket: no answer within 3 s";
    s.names(&[[ELSEWHERE, &s.all(), why]]);
    assert!(begun.elapsed().as_secs() < 25, "{:?}", begun.elapsed());
}

/// A listing that stops at its first page leaves out what comes after it,
/// whether that page says there is more or says it is the last one.
#[test]
fn an_index_whose_listing_ends_early_is_named() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    // A full page of pointers that sort before the answer's. The session
    // they name holds nothing, so they add nothing to the history.
    for n in 1..=1000 {
        let pointer = format!("koto-aimed/{}/{}/{n:012}", s.sid(), s.at("aaa"));
        s.s3.put(&pointer, b"");
    }
    let whole = s.names(&[]);
    assert_eq!(whole["answer"]["text"], "go left", "{whole}");
    for truncated in [true, false] {
        s.s3.clear_faults();
        let root = format!("koto-aimed/{}/", s.sid());
        s.s3.end_listing(&root, truncated);
        let why = "couldn't be read from the bucket: the listing ended before its last page";
        let cut = s.names(&[[ELSEWHERE, &s.all(), why]]);
        assert_eq!(cut["open"], true, "truncated={truncated}: {cut}");
    }
}

#[test]
fn an_index_not_marked_complete_is_named_and_what_it_names_still_read() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    s.s3.remove("koto-aimed/_complete");
    let read = s.names(&[[ELSEWHERE, MARK, "koto decisions backfill-aimed-index"]]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
}

/// A mark or an index that can't be read is a failed read, and doesn't have
/// the part of an index that isn't marked complete.
#[test]
fn a_failed_read_of_the_mark_or_the_index_has_another_part() {
    for (failing, why) in [("_complete", "is complete"), ("", "aimed at a question")] {
        let s = Shared::holding(&["worker"]);
        s.answer_there();
        let key = match failing {
            "" => format!("koto-aimed/{}/", s.sid()),
            mark => format!("koto-aimed/{mark}"),
        };
        s.s3.fail("LIST", &key, 500);
        let read = s.names(&[[ELSEWHERE, &s.all(), why]]);
        assert!(!read["unread"].to_string().contains(MARK), "{read}");
    }
}

/// An inherited question's history reads two raisers' records, and says
/// once that the index isn't marked complete.
#[test]
fn an_index_not_marked_complete_is_named_once_for_an_inherited_question() {
    let s = Shared::new();
    s.there.ok(&["next", "worker", "--no-cleanup"]);
    let to = ["--in", "director", "--by", "session"];
    let made = (s.there).ok(&[&["decisions", "inherit", &s.question][..], &to].concat());
    let item = &made["item"];
    let sid = item["session"]["id"].as_str().unwrap();
    let inherited = format!("{sid}/{}", item["id"].as_str().unwrap());
    s.s3.remove("koto-aimed/_complete");
    let mark = [ELSEWHERE, MARK, "koto decisions backfill-aimed-index"];
    names(&s.there, &[], &inherited, &[mark]);
}

/// A name in the index that isn't a session's is counted as a part not
/// read, and never printed.
#[test]
fn a_name_in_the_index_koto_cant_read_is_named_without_the_name() {
    let s = Shared::new();
    let pointer = format!("koto-aimed/{}/not-a-prefix/odd words/1", s.sid());
    s.s3.put(&pointer, b"");
    let read = s.names(&[[ELSEWHERE, &s.all(), "in a form koto can't read"]]);
    assert!(!read.to_string().contains("odd words"), "{read}");
}

// --- A session the index names ----------------------------------------------

#[test]
fn a_session_whose_log_cant_be_read_is_named_and_the_others_still_read() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    s.put_record("aside", "000000000009", b"{}");
    let log = format!("{}/koto-aside.state.jsonl", s.at("aside"));
    s.s3.put(&log, b"private words");
    let read = s.names(&[[ELSEWHERE, &s.at("aside"), "header couldn't be read"]]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
    assert!(!read.to_string().contains("private words"), "{read}");
    s.s3.fail("GET", &log, 500);
    s.names(&[[ELSEWHERE, &s.at("aside"), "header couldn't be read"]]);
}

#[test]
fn a_session_whose_records_the_bucket_wont_list_is_named() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    let area = format!("{}/ctx/koto/aimed/{}/", s.at("director"), s.sid());
    s.s3.fail("LIST", &area, 500);
    s.names(&[[
        ELSEWHERE,
        &s.at("director"),
        "couldn't be read from the bucket",
    ]]);
}

/// A session with no log in the bucket is named when records are there
/// under it, and not when none are.
#[test]
fn a_session_with_no_log_in_the_bucket_is_named_only_with_records() {
    let s = Shared::holding(&["worker"]);
    let pointer = format!("koto-aimed/{}/{}/000000000009", s.sid(), s.at("aside"));
    s.s3.put(&pointer, b"");
    s.names(&[]);
    s.put_record("aside", "000000000009", b"{}");
    s.names(&[[ELSEWHERE, &s.at("aside"), "no session log"]]);
    let area = format!("{}/ctx/koto/aimed/{}/", s.at("aside"), s.sid());
    s.s3.fail("LIST", &area, 500);
    s.names(&[[
        ELSEWHERE,
        &s.at("aside"),
        "couldn't be read from the bucket",
    ]]);
}

/// One of a session's records that can't be read is in `unread` alone,
/// with nothing of what it holds, whether or not this machine has an older
/// copy of the session.
#[test]
fn a_record_in_the_bucket_that_cant_be_read_is_named() {
    for held in [&["director", "worker"][..], &["worker"]] {
        let s = Shared::holding(held);
        let id = s.answer_there();
        let key = s.key("director", &id);
        let whole = s.s3.object(&key).unwrap();
        let mut kind: Value = serde_json::from_slice(&whole).unwrap();
        kind["kind"] = json!("frobbed");
        kind["outcome"] = json!("frobbed");
        let mut words: Value = serde_json::from_slice(&whole).unwrap();
        words["v"] = json!("private words");
        let holder = s.at("director");
        let record = s.record(&holder, &id);
        let odd = format!("record {id} in {holder} aimed at question {}", s.question);
        for (bytes, part, why) in [
            (b"{".to_vec(), &record, "doesn't parse"),
            (serde_json::to_vec(&words).unwrap(), &odd, "doesn't parse"),
            (
                [&whole[..], &[b' '; 17 * 1024]].concat(),
                &record,
                "larger than",
            ),
            (
                serde_json::to_vec(&kind).unwrap(),
                &odd,
                "of a kind or shape",
            ),
        ] {
            s.s3.put(&key, &bytes);
            let read = s.names(&[[ELSEWHERE, part, why]]);
            assert_eq!(read["open"], true, "{read}");
            assert_eq!(count(&read, "unreadable"), 0, "{read}");
            for held in ["private words", "go left"] {
                assert!(!read.to_string().contains(held), "{read}");
            }
        }
        s.s3.put(&key, &whole);
        s.s3.fail("GET", &key, 500);
        s.names(&[[ELSEWHERE, &record, "500"]]);
    }
}

/// The area is the raiser's: a damaged record is named in the history of
/// each of its questions.
#[test]
fn a_damaged_record_is_named_for_every_question_of_its_raiser() {
    let s = Shared::holding(&["worker"]);
    let id = s.answer_there();
    let other = s.there.raise("worker", "how-far", "session:director");
    copy_over(&s.there, &s.here, "worker");
    s.s3.put(&s.key("director", &id), b"{");
    let part = s.record(&s.at("director"), &id);
    for question in [&s.question, &other] {
        let parts = [[ELSEWHERE, part.as_str(), "doesn't parse"]];
        names(&s.here, &[], question, &parts);
    }
}

// --- A session held here and in the bucket ----------------------------------

/// A record the two sides hold differently is named and neither is dropped
/// for the other: the copy here stays in the history.
#[test]
fn a_record_held_differently_here_and_in_the_bucket_is_named() {
    let s = Shared::new();
    let id = s.answer(&s.here);
    let key = s.key("director", &id);
    let mut body: Value = serde_json::from_slice(&s.s3.object(&key).unwrap()).unwrap();
    s.names(&[]);
    body["subject"]["text"] = json!("go right");
    s.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    let part = s.record(&s.at("director"), &id);
    let read = s.names(&[[
        ELSEWHERE,
        &part,
        "the copies of it that koto read aren't the same",
    ]]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
    assert!(!read.to_string().contains("go right"), "{read}");
}

/// Sessions are told apart by their id: a record of another session of the
/// same name isn't added to the one held here, and one whose session can't
/// be told isn't either. Both are named.
#[test]
fn a_session_of_the_same_name_with_another_id_or_none_is_named() {
    let s = Shared::new();
    let id = s.answer_there();
    let log = format!("{}/koto-director.state.jsonl", s.at("director"));
    let whole = String::from_utf8(s.s3.object(&log).unwrap()).unwrap();
    let (first, rest) = whole.split_once('\n').unwrap();
    let other = "7b0c7a52-6f0f-4b52-9d6e-0d8f3a1c2b4e";
    // Another session is named whole. With no id to tell by, its record is.
    let (session, record) = (s.at("director"), s.record(&s.at("director"), &id));
    for (sid, part, why) in [
        (other, &session, "another session of that name"),
        ("", &record, "couldn't be told"),
    ] {
        let mut header: Value = serde_json::from_str(first).unwrap();
        header["session_id"] = json!(sid);
        s.s3.put(&log, format!("{header}\n{rest}").as_bytes());
        let key = s.key("director", &id);
        let mut body: Value = serde_json::from_slice(&s.s3.object(&key).unwrap()).unwrap();
        body["session"]["id"] = json!(sid);
        s.s3.put(&key, &serde_json::to_vec(&body).unwrap());
        let read = s.names(&[[ELSEWHERE, part, why]]);
        assert_eq!(read["open"], true, "{read}");
    }
}

/// A session both sides hold alike costs one request for each of its
/// records the index names, and no log or listing of it.
#[test]
fn a_session_held_alike_on_both_sides_is_compared_record_by_record() {
    let s = Shared::new();
    let id = s.answer(&s.here);
    let key = s.key("director", &id);
    s.s3.clear_requests();
    s.names(&[]);
    let asked: Vec<String> = (s.s3.requests().iter())
        .map(|r| format!("{} {}", r.method, r.key))
        .collect();
    let director = asked.iter().filter(|a| a.contains(&s.at("director")));
    assert_eq!(director.count(), 1, "{asked:?}");
    assert!(asked.iter().any(|a| a.contains(&key)), "{asked:?}");
}

/// Two sessions with the same name and different ids are told apart: the
/// session held here under the raiser's name isn't the raiser, so the bucket
/// is asked, and named when it can't be read.
#[test]
fn two_sessions_with_the_same_name_and_different_ids_are_told_apart() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    // The raiser's copy is held here under another name, and `worker` is a
    // session of its own.
    let sessions = s.here.home.join(".koto/sessions");
    let kept = sessions.join("kept");
    std::fs::rename(sessions.join("worker"), &kept).unwrap();
    let log = kept.join("koto-kept.state.jsonl");
    std::fs::rename(kept.join("koto-worker.state.jsonl"), &log).unwrap();
    let template = s.here.ws.join("work.md");
    let init = ["init", "worker", "--template", template.to_str().unwrap()];
    let out = s.here.run_env(&[LOCAL], &init);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let id = |log: &std::path::Path| -> Value {
        let whole = std::fs::read_to_string(log).unwrap();
        let header: Value = serde_json::from_str(whole.lines().next().unwrap()).unwrap();
        header["session_id"].clone()
    };
    assert_eq!(id(&log), s.sid());
    assert_ne!(
        id(&sessions.join("worker/koto-worker.state.jsonl")),
        s.sid()
    );

    asks_the_bucket(&s);
}

/// A sync stamp that is there and can't be read: the bucket is asked, and
/// named when it can't be read either.
#[test]
fn a_sync_stamp_that_cant_be_read_has_the_bucket_asked() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    let stamp = s.here.home.join(".koto/sessions/worker").join(STAMP);
    assert!(stamp.is_file());
    std::fs::write(&stamp, "{").unwrap();

    asks_the_bucket(&s);
}

/// A copy with a version record and no sync stamp: the bucket is asked, and
/// named when it can't be read.
#[test]
fn a_copy_with_a_version_record_and_no_sync_stamp_has_the_bucket_asked() {
    let s = Shared::holding(&["worker"]);
    s.answer_there();
    let worker = s.here.home.join(".koto/sessions/worker");
    std::fs::remove_file(worker.join(STAMP)).unwrap();
    version_record(&worker);

    asks_the_bucket(&s);
}

/// Under the cloud backend, a raiser held here with neither a sync stamp nor
/// a version record: the bucket isn't asked, and the list doesn't say so.
#[test]
fn a_copy_with_neither_a_sync_stamp_nor_a_version_record_asks_nothing() {
    let (s3, home, question) = local_pair();
    answer_here(&home, &question);
    let worker = home.home.join(".koto/sessions/worker");
    assert!(!worker.join(STAMP).exists() && !worker.join(VERSION).exists());
    let read = names(&home, &[], &question, &[]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}

/// The bucket is asked about a session it doesn't know and has nothing, so
/// nothing is unread.
#[test]
fn a_session_the_bucket_doesnt_know_adds_nothing_to_the_list() {
    let (s3, home, question) = unknown_to_the_bucket();
    names(&home, &[], &question, &[]);
    let index = format!("koto-aimed/{}/", question.split_once('/').unwrap().0);
    let asked = s3.requests();
    assert!((asked.iter()).any(|r| r.list_prefix.as_deref() == Some(index.as_str())));
}

/// The same session, and the request fails: that is named.
#[test]
fn a_failed_request_about_a_session_the_bucket_doesnt_know_is_named() {
    let (s3, home, question) = unknown_to_the_bucket();
    let sid = question.split_once('/').unwrap().0;
    s3.fail("LIST", &format!("koto-aimed/{sid}/"), 500);
    let part = format!("records aimed at questions of {sid}");
    let parts = [[ELSEWHERE, &part, "couldn't be read from the bucket"]];
    names(&home, &[], &question, &parts);
}

/// A question whose raiser holds a version record and was never pushed, and
/// a bucket whose index is marked complete.
fn unknown_to_the_bucket() -> (FakeS3, Home, String) {
    let (s3, home, question) = local_pair();
    let other = Home::new(&s3, "machine-there");
    other.ok(&["decisions", "backfill-aimed-index"]);
    let worker = home.home.join(".koto/sessions/worker");
    assert!(!worker.join(STAMP).exists());
    version_record(&worker);
    s3.clear_requests();
    (s3, home, question)
}

/// Write a version record that counts no push into the session directory.
fn version_record(dir: &std::path::Path) {
    let record = json!({"version": 0, "last_sync_base": 0, "machine_id": "machine-here"});
    std::fs::write(dir.join(VERSION), record.to_string()).unwrap();
}

/// The history here reads the answer from the bucket, and names the bucket's
/// index once it can't be listed.
fn asks_the_bucket(s: &Shared) {
    let read = history(&s.here, &s.question);
    assert_eq!(read["answer"]["text"], "go left", "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
    s.s3.fail("LIST", &format!("koto-aimed/{}/", s.sid()), 500);
    s.names(&[[ELSEWHERE, &s.all(), "couldn't be read from the bucket"]]);
}

// --- The local store --------------------------------------------------------

/// Under the local store the bucket isn't asked, and a raiser that was
/// synced with one says so.
#[test]
fn a_synced_raiser_read_under_the_local_store_says_the_bucket_wasnt_asked() {
    let s = Shared::new();
    s.answer_there();
    s.s3.clear_requests();
    let parts = [[ELSEWHERE, &s.all(), "wasn't asked"]];
    let read = names(&s.here, &[LOCAL], &s.question, &parts);
    assert_eq!(read["open"], true, "{read}");
    assert!(s.s3.requests().is_empty());
}

/// A signed answer can only be judged beside the question it answers. For an
/// inherited question, one to the original is named when the original isn't
/// held here, and an unsigned one in the same place isn't.
#[test]
fn a_signed_answer_to_an_original_not_held_here_is_named() {
    let (_s3, home, question) = local_pair();
    let sid = question.split_once('/').unwrap().0;
    let ok = |args: &[&str]| -> Value {
        let out = home.run_env(&[LOCAL], args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.json()
    };
    // An answer koto wrote, set aside so that the question can be inherited.
    let written = aimed_dir(&home, "director", sid).join(answer_here(&home, &question));
    let answer: Value = serde_json::from_slice(&std::fs::read(&written).unwrap()).unwrap();
    std::fs::remove_file(&written).unwrap();
    ok(&["next", "worker", "--no-cleanup"]);
    let to = ["--in", "director", "--by", "session"];
    let made = ok(&[&["decisions", "inherit", &question][..], &to].concat());
    let item = &made["item"];
    let raiser = item["session"]["id"].as_str().unwrap();
    let inherited = format!("{raiser}/{}", item["id"].as_str().unwrap());

    let (unsigned, signed) = ("000000000101", "000000000102");
    let attested = Attestation {
        machine: "machine-there".to_string(),
        harness_session: "h".to_string(),
        question: question.clone(),
        option: "go left".to_string(),
        content_digest: format!("sha256:{}", "0".repeat(64)),
        at: answer["time"].as_str().unwrap().to_string(),
        sequence: 1,
        signature: String::new(),
        typed: None,
    }
    .sign(&ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]));
    for id in [unsigned, signed] {
        let mut body = answer.clone();
        body["id"] = json!(id);
        if id == signed {
            body["attestation"] = serde_json::to_value(&attested).unwrap();
        }
        std::fs::write(
            written.with_file_name(id),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    names(&home, &[LOCAL], &inherited, &[]);
    std::fs::remove_dir_all(home.home.join(".koto/sessions/worker")).unwrap();
    let part = format!("decision {signed} of director aimed at question {question}");
    let why = "the question it answers isn't held on this machine";
    names(&home, &[LOCAL], &inherited, &[[ELSEWHERE, &part, why]]);
}

/// Under the local store, a question held only as a copy, its raiser not
/// here: the list says the bucket wasn't asked.
#[test]
fn a_copy_of_a_question_under_the_local_store_says_the_bucket_wasnt_asked() {
    let (s3, home, question) = local_pair();
    let sessions = home.home.join(".koto/sessions");
    let kept = sessions.join("kept");
    std::fs::rename(sessions.join("worker"), &kept).unwrap();
    std::fs::rename(
        kept.join("koto-worker.state.jsonl"),
        kept.join("koto-kept.state.jsonl"),
    )
    .unwrap();
    assert!(!kept.join(STAMP).exists() && !kept.join(VERSION).exists());
    let sid = question.split_once('/').unwrap().0;
    let part = format!("records aimed at questions of {sid}");
    names(
        &home,
        &[LOCAL],
        &question,
        &[[ELSEWHERE, &part, "wasn't asked"]],
    );
    assert!(s3.requests().is_empty());
}

/// A damaged copy of an answer that this machine holds is named.
#[test]
fn a_damaged_copy_of_an_answer_this_machine_holds_is_named() {
    let (_s3, home, question) = local_pair();
    let sid = question.split_once('/').unwrap().0;
    let id = answer_here(&home, &question);
    let sessions = home.home.join(".koto/sessions");
    let written = aimed_dir(&home, "director", sid).join(&id);
    let answer: Value = serde_json::from_slice(&std::fs::read(&written).unwrap()).unwrap();
    let recorder = answer["session"]["id"].as_str().unwrap();
    let copies = sessions.join("worker/ctx/koto/copies").join(recorder);
    std::fs::create_dir_all(&copies).unwrap();
    std::fs::rename(&written, copies.join(&id)).unwrap();
    std::fs::remove_dir_all(sessions.join("director")).unwrap();

    // `worker` keeps its name and took over the raiser's id.
    let log = sessions.join("worker/koto-worker.state.jsonl");
    let whole = std::fs::read_to_string(&log).unwrap();
    let (first, rest) = whole.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(first).unwrap();
    header["absorbed"] = json!([{
        "name": "worker",
        "session_id": sid,
        "kind": "replaced",
        "from": header["created_at"],
        "until": "2026-12-19T08:00:00.000Z",
        "through_seq": 1,
        "package": format!("sha256:{}", "0".repeat(64)),
    }]);
    header["session_id"] = json!("5e5e5e5e-0000-4000-8000-000000000001");
    std::fs::write(&log, format!("{header}\n{rest}")).unwrap();

    let read = names(&home, &[LOCAL], &question, &[]);
    assert_eq!(read["answer"]["text"], "go left", "{read}");

    std::fs::write(copies.join(&id), "{ PLANTED").unwrap();
    let machine = "machine-here";
    let part = format!("decision {id} of worker");
    let read = names(
        &home,
        &[LOCAL],
        &question,
        &[[machine, &part, "body doesn't parse"]],
    );
    assert_eq!(read["open"], true, "{read}");
    assert!(!read.to_string().contains("PLANTED"), "{read}");
}

/// A damaged record on this machine keeps its entry in the history, and is
/// named in `unread` too.
#[test]
fn a_damaged_record_on_this_machine_is_in_both_lists() {
    let (_s3, home, question) = local_pair();
    let id = answer_here(&home, &question);
    let sid = question.split_once('/').unwrap().0;
    std::fs::write(aimed_dir(&home, "director", sid).join(&id), b"{").unwrap();
    let part = format!("record {id} of director aimed at a question of {sid}");
    let parts = [["machine-here", part.as_str(), "doesn't parse"]];
    let read = names(&home, &[LOCAL], &question, &parts);
    assert_eq!(count(&read, "unreadable"), 1, "{read}");
}

/// A record here whose id another area of its session holds too is refused,
/// so the question reads as open. It is in both lists, and named once.
#[test]
fn a_record_here_with_an_id_in_two_areas_is_in_both_lists() {
    let (_s3, home, question) = local_pair();
    let id = answer_here(&home, &question);
    let sid = question.split_once('/').unwrap().0;
    let record = aimed_dir(&home, "director", sid).join(&id);
    let second = home
        .home
        .join(".koto/sessions/director/ctx/koto/decisions")
        .join(&id);
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::copy(&record, &second).unwrap();
    let part = format!("record {id} of director aimed at a question of {sid}");
    let parts = [["machine-here", part.as_str(), "in more than one area"]];
    // The second time the record doesn't parse either.
    for _ in 0..2 {
        let read = names(&home, &[LOCAL], &question, &parts);
        assert_eq!(count(&read, "unreadable"), 1, "{read}");
        assert_eq!(read["open"], true, "{read}");
        std::fs::write(&record, b"{").unwrap();
    }
}

#[test]
fn a_session_here_whose_records_cant_be_listed_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let (_s3, home, question) = local_pair();
    answer_here(&home, &question);
    let sid = question.split_once('/').unwrap().0;
    let dir = aimed_dir(&home, "director", sid);
    let set = |dir: &std::path::Path, mode| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for dir in [dir.as_path(), dir.parent().unwrap()] {
        set(dir, 0o000);
        // Root reads it whatever its mode says.
        let closed = std::fs::read_dir(dir).is_err();
        let read = history_env(&home, &[LOCAL], &question);
        set(dir, 0o755);
        if closed {
            assert_eq!(unread(&read).len(), 1, "{read}");
            assert_eq!(unread(&read)[0]["part"], "director", "{read}");
        }
    }
}

/// A directory with no log is no session, so its records don't count; it is
/// named, since they are about the question.
#[test]
fn a_directory_here_with_no_log_is_named_when_it_holds_a_record() {
    let (_s3, home, question) = local_pair();
    answer_here(&home, &question);
    let sessions = home.home.join(".koto/sessions");
    std::fs::remove_file(sessions.join("director/koto-director.state.jsonl")).unwrap();
    let parts = [["machine-here", "director", "no session log"]];
    let read = names(&home, &[LOCAL], &question, &parts);
    assert_eq!(read["open"], true, "{read}");
}
