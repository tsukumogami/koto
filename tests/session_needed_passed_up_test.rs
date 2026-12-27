//! Integration tests for `koto session needed` and a question that was
//! passed up, carried or settled: the answer counts whichever session
//! recorded it, unless that session had been superseded by then. A question
//! nobody answered, or whose answer no longer stands, still keeps the path,
//! and an answer that can't be read never releases it (koto#1185).
//!
//! `worker` asks `manager`, which `director` dispatched, while `lead` owns
//! `worker`: the owner is read early, so a session both asked and owning
//! would hide the fault. Each is anchored in a directory of its own, so
//! asking about one puts only that session under the path, and a session
//! that continues it. Every verdict is read twice, from a trusted path
//! index and from a full scan, and the two must agree; only the tests that
//! count reads or age the index ask it alone, and a damaged log header, which
//! rules the index out, is asked about by the scan alone. A person's answer is recorded
//! from the accepted fixture under `tests/fixtures/prompt/`, never from a live prompt.

#![cfg(unix)]

#[path = "support/copied_records.rs"]
mod copied_records;
#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;
#[path = "support/question_env.rs"]
mod question_env;
#[path = "support/trusted_index.rs"]
mod trusted_index;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use question_env::{Env, Out, Q};

/// The filesystem type a trusted index needs, whatever the test's
/// temporary directory sits on.
const FSTYPE: (&str, &str) = ("KOTO_TEST_PATH_INDEX_FSTYPE", "ext4");

/// The directory `session` is anchored in.
fn dir(env: &Env, session: &str) -> PathBuf {
    env.root.join("ws").join(session)
}

/// Run koto in `session`'s own directory, where its run is anchored.
fn at(env: &Env, session: &str, args: &[&str]) {
    at_env(env, session, &[], args);
}

fn at_env(env: &Env, session: &str, envs: &[(&str, &str)], args: &[&str]) {
    let out = env
        .command(envs, args)
        .current_dir(dir(env, session))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Start `session` in its own directory, dispatched by `parent`.
fn start(env: &Env, session: &str, parent: Option<&str>) {
    match parent {
        Some(p) => start_with(env, session, &[], &["--dispatched-by", p]),
        None => start_with(env, session, &[], &[]),
    }
}

/// Start `session` in its own directory, with `extra` init flags.
fn start_with(env: &Env, session: &str, envs: &[(&str, &str)], extra: &[&str]) {
    std::fs::create_dir_all(dir(env, session)).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", session, "--template", template.to_str().unwrap()];
    args.extend_from_slice(extra);
    at_env(env, session, envs, &args);
}

/// director > manager, and lead > worker: the session `worker` asks isn't
/// the one responsible for it.
fn chain() -> Env {
    chain_under("lead")
}

/// director > manager, a separate lead, and worker under `owner`.
fn chain_under(owner: &str) -> Env {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "director", None);
    start(&env, "manager", Some("director"));
    start(&env, "worker", Some(owner));
    env
}

fn finish(env: &Env, session: &str) {
    let go = r#"{"go": "go"}"#;
    let args = ["next", session, "--with-data", go, "--no-cleanup"];
    at(env, session, &args);
}

fn ask(env: &Env, session: &str, envs: &[(&str, &str)]) -> Out {
    ask_with(env, session, envs, &[])
}

fn ask_with(env: &Env, session: &str, envs: &[(&str, &str)], flags: &[&str]) -> Out {
    let mut all = vec![FSTYPE];
    all.extend_from_slice(envs);
    let path = dir(env, session);
    let args = ["session", "needed", path.to_str().unwrap()];
    env.run_env(&all, &[&args[..], flags].concat())
}

/// The answer line: stdout for 0 and 1, the last stderr line for 2.
fn line(out: &Out) -> String {
    let text = if out.code == 2 {
        &out.stderr
    } else {
        &out.stdout
    };
    text.lines().last().unwrap_or_default().to_string()
}

fn index(env: &Env) -> PathBuf {
    env.sessions().join(".path-index.jsonl")
}

/// Build an index that vouches for every session of the store as it is now.
fn build_index(env: &Env) {
    trusted_index::build(env, &[FSTYPE], &[]);
}

/// Whether `session`'s directory is needed: the exit code and line, the
/// same from a trusted path index and from a full scan.
fn needed(env: &Env, session: &str) -> (i32, String) {
    needed_with(env, session, &[])
}

fn needed_with(env: &Env, session: &str, flags: &[&str]) -> (i32, String) {
    build_index(env);
    both_routes(env, session, flags)
}

/// The answer from the index as it is, and then from a full scan without it.
fn both_routes(env: &Env, session: &str, flags: &[&str]) -> (i32, String) {
    let indexed = ask_with(env, session, &[], flags);
    assert!(
        !indexed.stderr.contains("full scan"),
        "the index wasn't trusted: {}",
        indexed.stderr
    );
    std::fs::remove_file(index(env)).unwrap();
    let scanned = ask_with(env, session, &[], flags);
    assert!(
        scanned.stderr.contains("full scan"),
        "the scan wasn't taken: {}",
        scanned.stderr
    );
    assert_eq!(
        (indexed.code, line(&indexed)),
        (scanned.code, line(&scanned)),
        "the index and the scan disagree"
    );
    (indexed.code, line(&indexed))
}

/// Whether `koto decisions history` shows `q` open.
fn history_open(env: &Env, q: &Q) -> bool {
    env.ok(&["decisions", "history", &q.identity()]).json()["open"]
        .as_bool()
        .unwrap()
}

/// `worker`'s directory isn't needed, and the history shows `q` answered.
fn assert_released(env: &Env, q: &Q) {
    assert!(!history_open(env, q), "the history shows it open");
    assert_eq!(needed(env, "worker"), (0, "not needed".to_string()));
}

/// `worker`'s directory is needed for `q`, and the history shows it open.
fn assert_kept(env: &Env, q: &Q) {
    assert!(history_open(env, q), "the history shows it closed");
    let want = format!(
        "needed: session worker has undecided question {} for lead",
        q.identity()
    );
    assert_eq!(needed(env, "worker"), (1, want));
}

#[test]
fn passed_to_a_person_and_answered_in_the_session_that_passed_it() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "person:owner");
    env.person(&q, "manager");
    finish(&env, "worker");
    assert_released(&env, &q);
}

#[test]
fn passed_up_once_and_answered_by_the_session_it_reached() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.say_ok(&q, "director", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

#[test]
fn passed_up_twice_and_answered_by_a_person_at_the_top() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.readdress(&q, "director", "person:owner");
    env.person(&q, "director");
    finish(&env, "worker");
    assert_released(&env, &q);
}

#[test]
fn passed_up_and_never_answered_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.readdress(&q, "director", "person:owner");
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// The answer is there, but in a session that can't be read, so nothing
/// readable shows it.
#[test]
fn an_unreadable_session_at_the_end_of_the_chain_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.say_ok(&q, "director", "yes");
    finish(&env, "worker");
    let area = env.sessions().join("director/ctx/koto/aimed");
    let lock =
        |mode| std::fs::set_permissions(&area, std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0o000);
    if std::fs::read_dir(&area).is_ok() {
        // A user the mode doesn't stop (root): nothing to test.
        lock(0o700);
        return;
    }
    let got = needed(&env, "worker");
    lock(0o700);
    let want = format!(
        "needed: session worker has undecided question {} for lead",
        q.identity()
    );
    assert_eq!(got, (1, want));
}

/// Start `<session>2` in `session`'s place, which fences `session`.
fn supersede(env: &Env, session: &str) {
    let template = env.root.join("work.md");
    let next = format!("{session}2");
    let mut args = vec!["init", &next, "--template", template.to_str().unwrap()];
    args.extend_from_slice(&["--continues", session, "--supersede"]);
    at(env, session, &args);
}

/// `director` answers `q` after it was superseded, as a writer on another
/// machine could.
fn answer_late(env: &Env, q: &Q) {
    let id = env.say_ok(q, "director", "yes");
    let late = env.stored("director", q, &id);
    std::fs::remove_file(env.aimed("director", q, &id)).unwrap();
    supersede(env, "director");
    env.plant("director", q, &id, &late);
}

#[test]
fn an_answer_recorded_after_its_session_was_superseded_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    answer_late(&env, &q);
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// The same when the superseded session once asked `worker` something, so
/// its own question is judged for the path too.
#[test]
fn a_late_answer_from_a_session_that_also_asked_keeps_the_path() {
    let env = chain();
    let own = env.raise("director", "q0", "session:worker", &[]);
    env.say_ok(&own, "worker", "yes");
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    answer_late(&env, &q);
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// The session that took a chain session's place answers for it.
#[test]
fn answered_by_the_successor_of_the_session_it_reached() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    supersede(&env, "director");
    env.say_ok(&q, "director2", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// So does a later one, which the session the question was addressed to
/// doesn't name.
#[test]
fn answered_by_the_successor_of_a_successor() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    supersede(&env, "manager");
    std::fs::create_dir_all(dir(&env, "manager2")).unwrap();
    supersede(&env, "manager2");
    env.say_ok(&q, "manager22", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// `worker` asked the anchor `manager` runs under; `manager`'s run was then
/// handed to one under another anchor, which answers for the old one.
#[test]
fn answered_by_the_run_that_took_the_anchor_over() {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "lead", None);
    start_with(&env, "manager", &[("KOTO_ANCHOR", &old)], &[]);
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", &format!("anchor:{old}"), &[]);
    start_with(
        &env,
        "manager2",
        &[("KOTO_ANCHOR", &new)],
        &["--continues", "manager", "--supersede"],
    );
    env.say_ok(&q, "manager2", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// Carry `q`, which `worker` raised, from `session` to the session `to`.
fn carry(env: &Env, q: &Q, session: &str, to: &str) {
    let identity = q.identity();
    let to = format!("session:{to}");
    let mut args = vec!["decisions", "carry", "--in", session, "--by", "session"];
    args.extend_from_slice(&["--to", &to, "--reason", "taken over", "--", "worker"]);
    args.push(identity.split('/').nth(1).unwrap());
    env.ok(&args);
}

/// boss > lead > worker, with `worker`'s question to `manager` carried to
/// `boss`, which neither `worker` nor its owner names.
fn carried_up() -> (Env, Q) {
    let env = Env::new();
    start(&env, "boss", None);
    start(&env, "lead", Some("boss"));
    start(&env, "manager", None);
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    carry(&env, &q, "boss", "boss");
    (env, q)
}

#[test]
fn carried_to_a_session_above_and_answered_there() {
    let (env, q) = carried_up();
    env.say_ok(&q, "boss", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

#[test]
fn carried_to_a_session_above_and_not_answered_keeps_the_path() {
    let (env, q) = carried_up();
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// The carry's recipient is a session nothing else names.
#[test]
fn carried_to_another_session_and_answered_there() {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "aide", Some("lead"));
    start(&env, "manager", None);
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    carry(&env, &q, "lead", "aide");
    env.say_ok(&q, "aide", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// Damage an event in `session`'s log, leaving its header readable.
fn damage_log(env: &Env, session: &str) {
    let log = env
        .sessions()
        .join(format!("{session}/koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(&log).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() > 2, "no event to damage in {session}'s log");
    lines[1] = "{not json";
    std::fs::write(&log, lines.join("\n") + "\n").unwrap();
}

/// While the log of a session above the asking one can't be read, nothing
/// shows whether a carry counts, so an answer from the session the question
/// had already left doesn't release the path.
#[test]
fn a_carry_that_cant_be_judged_doesnt_release_the_path() {
    let stores = ["lead", "aide"].map(|damaged| {
        let env = Env::new();
        start(&env, "director", None);
        start(&env, "manager", Some("director"));
        start(&env, "lead", None);
        start(&env, "aide", Some("lead"));
        start(&env, "worker", Some("lead"));
        let q = env.raise("worker", "q1", "session:manager", &[]);
        env.readdress(&q, "manager", "session:director");
        carry(&env, &q, "lead", "aide");
        finish(&env, "worker");
        (damaged, env, q)
    });
    // Step by step for all stores, so their logs age together: see `trusted_index`.
    for (damaged, env, _) in &stores {
        assert_eq!(needed(env, "worker").0, 1, "{damaged}");
    }
    for (damaged, env, q) in &stores {
        damage_log(env, damaged);
        env.say_ok(q, "director", "yes");
    }
    for (damaged, env, q) in &stores {
        let (code, text) = needed(env, "worker");
        assert_eq!(code, 2, "{damaged}: {text}");
        assert!(text.contains(&q.identity()), "{damaged}: {text}");
    }
}

/// Start `next` in a directory of its own to go on with `session`.
fn go_on_elsewhere(env: &Env, session: &str, next: &str) {
    std::fs::create_dir_all(dir(env, next)).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", next, "--template", template.to_str().unwrap()];
    args.extend_from_slice(&["--continues", session, "--supersede"]);
    at(env, next, &args);
}

/// `worker`'s work went on in `second` and then in `third`, which passed the
/// question up. While what shows that `third` goes on with `worker` can't be
/// read, nothing shows whether the pass-up counts, so an answer from the
/// session the question had already left doesn't release the path.
#[test]
fn a_pass_up_by_a_successor_that_cant_be_judged_doesnt_release_the_path() {
    // `second`'s links also show that `worker`'s run goes on, which keeps the
    // path by itself while `worker` hadn't finished.
    let stores = [
        ("third/ctx/koto/links/continues", false, 2),
        ("second/ctx/koto/links/continues", false, 1),
        ("second/ctx/koto/superseded-by", false, 2),
        ("third/ctx/koto/links/continues", true, 2),
        ("second/ctx/koto/links/continues", true, 2),
        ("second/ctx/koto/superseded-by", true, 2),
    ]
    .map(|(what, finished, want)| {
        let env = chain();
        let q = env.raise("worker", "q1", "session:manager", &[]);
        if finished {
            finish(&env, "worker");
        }
        go_on_elsewhere(&env, "worker", "second");
        go_on_elsewhere(&env, "second", "third");
        env.readdress(&q, "third", "person:owner");
        (what, want, env, q)
    });
    for (what, want, env, q) in &stores {
        assert_eq!(needed(env, "worker").0, 1, "{what}");
        let path = env.sessions().join(what);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
            std::fs::write(&path, "").unwrap();
        } else {
            cut(&path);
        }
        env.say_ok(q, "manager", "yes");
        let (code, text) = needed(env, "worker");
        assert_eq!(code, *want, "{what}: {text}");
    }
}

/// `worker` asked the anchor `manager` ran under. The run was handed on
/// twice, under another anchor, and its newest member passed the question up.
/// With the log header of the member between unreadable, or of a format only a
/// newer koto knows, or the links that name `manager`'s anchor, nothing shows that the newest one stands for that
/// anchor, whose own answer then doesn't release the path. koto trusts no path
/// index with such a header, so only the full scan answers then.
#[test]
fn a_pass_up_for_an_anchor_that_cant_be_judged_doesnt_release_the_path() {
    let stores = ["header", "newer header", "links"].map(|broken| {
        let env = Env::new();
        let old = env.open_anchor("m-1", &[]);
        let new = env.open_anchor("m-2", &[]);
        start(&env, "lead", None);
        start_with(&env, "manager", &[("KOTO_ANCHOR", &old)], &[]);
        start(&env, "worker", Some("lead"));
        let q = env.raise("worker", "q1", &format!("anchor:{old}"), &[]);
        for (next, before) in [("manager2", "manager"), ("manager3", "manager2")] {
            let on = ["--continues", before, "--supersede"];
            start_with(&env, next, &[("KOTO_ANCHOR", &new)], &on);
        }
        env.readdress(&q, "manager3", "person:owner");
        finish(&env, "worker");
        (broken, env, q, old)
    });
    // Step by step for all stores, so their logs age together: see `trusted_index`.
    for (broken, env, ..) in &stores {
        assert_eq!(needed(env, "worker").0, 1, "{broken}");
    }
    for (broken, env, q, old) in &stores {
        let log = env.sessions().join("manager2/koto-manager2.state.jsonl");
        let text = std::fs::read_to_string(&log).unwrap();
        match *broken {
            "header" => {
                let rest = text.split_once('\n').unwrap().1;
                std::fs::write(&log, format!("{{not json\n{rest}")).unwrap();
            }
            "newer header" => {
                let newer = text.replacen("\"schema_version\":1", "\"schema_version\":99", 1);
                assert_ne!(newer, text);
                std::fs::write(&log, newer).unwrap();
            }
            _ => {
                let links = env.sessions().join("manager/ctx/koto/links/held-by");
                std::fs::remove_dir_all(&links).unwrap();
                std::fs::write(&links, "").unwrap();
            }
        }
        env.say_ok(q, old, "yes");
        assert!(!history_open(env, q));
    }
    for (broken, env, ..) in &stores {
        let code = if *broken == "header" {
            let out = ask(env, "worker", &[]);
            assert!(out.stderr.contains("full scan"), "{}", out.all());
            out.code
        } else {
            needed(env, "worker").0
        };
        assert_eq!(code, 2, "{broken}");
    }
}

/// A question that a carry took from the session it asked, where the carry
/// counts only because one session took over from another.
struct Moved {
    env: Env,
    q: Q,
    /// The session the question had already left, and an answer it records
    /// after the carry, as one on another machine could: koto refuses it
    /// here.
    left: &'static str,
    answer: (String, serde_json::Value),
    /// The session the question was carried to.
    now: &'static str,
}

impl Moved {
    /// `carrier` carries `q` from `left` to `now`, and `worker` finishes.
    fn new(env: Env, q: Q, left: &'static str, carrier: &str, now: &'static str) -> Moved {
        let id = env.say_ok(&q, left, "yes");
        let mut answer = env.stored(left, &q, &id);
        std::fs::remove_file(env.aimed(left, &q, &id)).unwrap();
        let later = question_env::shift(answer["time"].as_str().unwrap(), 1);
        answer["time"] = later.into();
        carry(&env, &q, carrier, now);
        finish(&env, "worker");
        let answer = (id, answer);
        Moved {
            env,
            q,
            left,
            answer,
            now,
        }
    }

    fn answer_late(&self) {
        let (id, body) = &self.answer;
        self.env.plant(self.left, &self.q, id, body);
    }
}

/// director > manager and boss > lead > worker; `boss`'s work went on in
/// `boss2` and then in `boss3`. `lead` carried the question to `boss3`.
fn carried_to_a_successor_above() -> Moved {
    let env = Env::new();
    start(&env, "director", None);
    start(&env, "manager", Some("director"));
    start(&env, "boss", None);
    start(&env, "lead", Some("boss"));
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    go_on_elsewhere(&env, "boss", "boss2");
    go_on_elsewhere(&env, "boss2", "boss3");
    Moved::new(env, q, "director", "lead", "boss3")
}

/// lead > worker and aide; `aide`'s work went on in `aide2`, which names no
/// dispatcher of its own. `lead` carried the question to `aide2`.
fn carried_to_a_successor_beside() -> Moved {
    let env = Env::new();
    start(&env, "manager", None);
    start(&env, "lead", None);
    start(&env, "worker", Some("lead"));
    start(&env, "aide", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    go_on_elsewhere(&env, "aide", "aide2");
    Moved::new(env, q, "manager", "lead", "aide2")
}

/// `worker` was dispatched by the anchor `boss` ran under. `boss2` goes on
/// with `boss` under another anchor, and `helper`, a third run under that
/// one, carried the question to it.
fn carried_by_a_run_beside_the_successor() -> Moved {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "manager", None);
    start_with(&env, "boss", &[("KOTO_ANCHOR", &old)], &[]);
    start(&env, "worker", Some(&old));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    let under = [("KOTO_ANCHOR", new.as_str())];
    let on = ["--continues", "boss", "--supersede"];
    start_with(&env, "boss2", &under, &on);
    start_with(&env, "helper", &under, &[]);
    Moved::new(env, q, "manager", "helper", "boss2")
}

/// Break `path` in the store: a directory of links becomes a file, a log
/// loses an event, any other file is cut short.
fn break_file(env: &Env, path: &str) {
    let full = env.sessions().join(path);
    if full.is_dir() {
        std::fs::remove_dir_all(&full).unwrap();
        std::fs::write(&full, "").unwrap();
    } else if path.ends_with(".jsonl") {
        damage_log(env, path.split('/').next().unwrap());
    } else {
        cut(&full);
    }
}

type Layout = fn() -> Moved;

const LAYOUTS: [(Layout, &[&str]); 3] = [
    (
        carried_to_a_successor_above,
        &[
            "boss2/ctx/koto/superseded-by",
            "boss2/ctx/koto/links/continues",
            "boss2/koto-boss2.state.jsonl",
            "boss/ctx/koto/superseded-by",
        ],
    ),
    (
        carried_to_a_successor_beside,
        &[
            "aide/ctx/koto/superseded-by",
            "aide/koto-aide.state.jsonl",
            "aide/ctx/koto/links/dispatched-by",
            "aide2/ctx/koto/links/continues",
        ],
    ),
    (
        carried_by_a_run_beside_the_successor,
        &[
            "boss/ctx/koto/superseded-by",
            "boss/ctx/koto/links/held-by",
            "boss/koto-boss.state.jsonl",
            "helper/ctx/koto/links/held-by",
        ],
    ),
];

/// While what shows that the carry counts can't be read, an answer from the
/// session the question had left doesn't release the path. Where koto counts
/// the carry all the same, the question is open and keeps the path itself.
#[test]
fn a_carry_that_rests_on_a_successor_that_cant_be_read_doesnt_release_the_path() {
    let stores = LAYOUTS.map(|(layout, files)| {
        let store = |file: &&'static str| {
            let m = layout();
            m.answer_late();
            (*file, m)
        };
        files.iter().map(store).collect::<Vec<_>>()
    });
    // Step by step for all stores, so their logs age together: see `trusted_index`.
    for (file, m) in stores.iter().flatten() {
        assert_eq!(needed(&m.env, "worker").0, 1, "{file} before");
    }
    for (file, m) in stores.iter().flatten() {
        break_file(&m.env, file);
    }
    for (layout, (_, files)) in stores.iter().zip(LAYOUTS) {
        let mut dropped = 0;
        for (file, m) in layout {
            let open = history_open(&m.env, &m.q);
            dropped += usize::from(!open);
            let (code, text) = needed(&m.env, "worker");
            assert_eq!(code, if open { 1 } else { 2 }, "{file}: {text}");
            assert!(text.contains(&m.q.identity()), "{file}: {text}");
            assert!(text.len() <= 200, "{file}: {text}");
        }
        assert!(dropped > 0, "koto dropped the carry in none of {files:?}");
    }
}

/// While everything reads, such a carry counts: the answer that came too
/// late from the session it left keeps the path, and one from the session it
/// went to releases it, though a session nobody asks about is broken.
#[test]
fn a_carry_that_rests_on_a_successor_counts_while_everything_reads() {
    let stores = LAYOUTS.map(|(layout, _)| {
        let m = layout();
        start(&m.env, "bystander", None);
        start(&m.env, "bystander2", Some("bystander"));
        go_on_elsewhere(&m.env, "bystander", "bystander3");
        m.answer_late();
        m
    });
    // Step by step for all stores, so their logs age together: see `trusted_index`.
    for m in &stores {
        assert!(history_open(&m.env, &m.q), "{}", m.now);
        assert_eq!(needed(&m.env, "worker").0, 1, "{}", m.now);
        m.env.say_ok(&m.q, m.now, "yes");
        assert_released(&m.env, &m.q);
        for file in [
            "bystander/ctx/koto/superseded-by",
            "bystander2/ctx/koto/links/dispatched-by",
            "bystander3/ctx/koto/links/continues",
            "bystander2/koto-bystander2.state.jsonl",
        ] {
            break_file(&m.env, file);
        }
    }
    for m in &stores {
        assert_eq!(needed(&m.env, "worker"), not_needed(), "{}", m.now);
    }
}

/// `worker` asked the anchor `manager` ran under, which also holds `other`,
/// still running. `manager2` took `manager`'s run over under another anchor,
/// but doesn't answer for the old one while `other` runs.
///
/// With `other`'s links unreadable, koto reads the old anchor as taken over
/// and counts `manager2`'s answer. So nothing can be told of `worker`'s
/// question. `worker2`'s names no anchor, and its directory goes.
#[test]
fn an_unreadable_link_counts_only_for_the_questions_it_can_affect() {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "lead", None);
    for held in ["manager", "other"] {
        start_with(&env, held, &[("KOTO_ANCHOR", &old)], &[]);
    }
    start(&env, "worker", Some("lead"));
    start(&env, "worker2", Some("lead"));
    let q = env.raise("worker", "q1", &format!("anchor:{old}"), &[]);
    let q2 = env.raise("worker2", "q2", "session:lead", &[]);
    let on = ["--continues", "manager", "--supersede"];
    start_with(&env, "manager2", &[("KOTO_ANCHOR", &new)], &on);
    env.say_ok(&q2, "lead", "yes");
    finish(&env, "worker");
    finish(&env, "worker2");
    assert_kept(&env, &q);
    assert_eq!(needed(&env, "worker2"), not_needed());
    break_file(&env, "other/ctx/koto/links/held-by");
    env.say_ok(&q, "manager2", "yes");
    assert!(!history_open(&env, &q));
    assert_undecided(&env, "other");
    assert_eq!(needed(&env, "worker2"), not_needed());
}

/// `third` goes on with `worker`'s run in a directory of its own, and answers
/// for `worker`'s open question there. While what links them can't be read,
/// that question can't be found from `third`, so its directory isn't
/// released either.
#[test]
fn a_run_whose_earlier_members_cant_be_told_keeps_its_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "person:owner", &[]);
    go_on_elsewhere(&env, "worker", "second");
    go_on_elsewhere(&env, "second", "third");
    finish(&env, "third");
    let (code, text) = needed(&env, "third");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
    cut(&env.sessions().join("second/ctx/koto/superseded-by"));
    let (code, text) = needed(&env, "third");
    assert_eq!(code, 2, "{text}");
}

/// `boss` runs under the anchor that dispatched `worker`, which names the
/// anchor alone.
#[test]
fn carried_by_a_run_under_an_anchor_above() {
    let env = Env::new();
    let anchor = env.open_anchor("m-1", &[]);
    start(&env, "manager", None);
    start_with(&env, "boss", &[("KOTO_ANCHOR", &anchor)], &[]);
    start(&env, "worker", Some(&anchor));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    carry(&env, &q, "boss", "boss");
    env.say_ok(&q, "boss", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// An inherited question is closed by an answer to the one it came from.
#[test]
fn inherited_and_the_original_answered_in_another_session() {
    let env = chain();
    let q = env.raise("worker", "q1", "person:owner", &[]);
    finish(&env, "worker");
    let identity = q.identity();
    let args = ["decisions", "inherit", &identity, "--in", "lead"];
    env.ok(&[&args[..], &["--by", "session"]].concat());
    finish(&env, "lead");
    assert_eq!(needed(&env, "lead").0, 1);
    env.person(&q, "director");
    assert_eq!(needed(&env, "lead"), not_needed());
}

/// A person's answer counts in whichever session they gave it.
#[test]
fn answered_by_a_person_in_a_session_off_the_chain() {
    let env = chain();
    let q = env.raise("worker", "q1", "person:owner", &[]);
    env.person(&q, "director");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// A settle counts while the decision it rests on reads back.
#[test]
fn settled_on_a_decision_in_a_session_off_the_chain() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:worker", &[]);
    let basis = env.attempt("director", "something else").unwrap();
    env.settle_ok(&q, "worker", &format!("director:{basis}"));
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// `worker` settles its question on the person's answer to another one, `q1`,
/// which `boss`, above `worker`, holds. The person then answers `q1` again in
/// `bystander`, which nothing on the way names, and `worker`'s question is
/// open again. Gives `worker`'s question.
fn settled_on_an_answer_since_replaced(env: &Env) -> Q {
    start(env, "boss", None);
    start(env, "lead", Some("boss"));
    start(env, "worker", Some("lead"));
    start(env, "other", None);
    start(env, "bystander", None);
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let answer = env.person(&first, "boss");
    let basis = format!("boss:{answer}");
    env.settle_ok(&q, "worker", &basis);
    assert!(!history_open(env, &q));
    env.person_with(&first, "bystander", &["--basis", &basis]);
    finish(env, "worker");
    q
}

/// The file holding the later answer [`settled_on_an_answer_since_replaced`]
/// leaves in `bystander`.
fn later_answer(env: &Env) -> std::path::PathBuf {
    let only = |dir: std::path::PathBuf| {
        let mut found = std::fs::read_dir(dir).unwrap();
        found.next().unwrap().unwrap().path()
    };
    only(only(env.sessions().join("bystander/ctx/koto/aimed")))
}

/// Missing the later answer would lose a directory still needed.
#[test]
fn settled_on_an_answer_since_replaced_keeps_the_path() {
    let env = Env::new();
    let q = settled_on_an_answer_since_replaced(&env);
    assert_kept(&env, &q);
}

/// The later answer is there but its bytes are cut short, as a damaged disk
/// leaves them, so the earlier one can't be taken to stand.
#[test]
fn a_damaged_later_answer_doesnt_release_the_path() {
    let env = Env::new();
    settled_on_an_answer_since_replaced(&env);
    cut(&later_answer(&env));
    assert_undecided(&env, "bystander");
}

/// The folder holding the later answer can't be listed, so nothing says
/// which questions it answers.
#[test]
fn an_unlistable_later_answer_doesnt_release_the_path() {
    let env = Env::new();
    settled_on_an_answer_since_replaced(&env);
    let aimed = env.sessions().join("bystander/ctx/koto/aimed");
    let lock =
        |mode| std::fs::set_permissions(&aimed, std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0o000);
    if std::fs::read_dir(&aimed).is_ok() {
        // A user the mode doesn't stop (root): nothing to test.
        lock(0o700);
        return;
    }
    let got = needed(&env, "worker");
    lock(0o700);
    assert_eq!(got.0, 2, "{}", got.1);
    assert!(got.1.contains("session bystander"), "{}", got.1);
}

/// Cut the file at `path` to half its bytes, as a damaged disk leaves it.
fn cut(path: &std::path::Path) {
    let bytes = std::fs::read(path).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, &bytes[..bytes.len() / 2]).unwrap();
}

/// `worker`'s directory can't be judged, for something wrong in `session`.
fn assert_undecided(env: &Env, session: &str) {
    let (code, line) = needed(env, "worker");
    assert_eq!(code, 2, "{line}");
    assert!(line.contains(&format!("session {session}")), "{line}");
}

/// Ways a stored record stops reading, each with the bytes it leaves; none
/// for one that can't be opened.
fn unreadable(sound: &[u8]) -> Vec<(&'static str, Option<Vec<u8>>)> {
    vec![
        ("damaged", Some(b"{".to_vec())),
        ("cut short", Some(sound[..sound.len() / 2].to_vec())),
        ("empty", Some(Vec::new())),
        ("too large", Some([sound, &[b' '; 17 * 1024]].concat())),
        ("not openable", None),
    ]
}

/// Leave `path`, which holds `sound`, unreadable as `bytes` says. False when
/// nothing stops this user from reading it (root).
fn make_unreadable(path: &std::path::Path, bytes: &Option<Vec<u8>>) -> bool {
    let Some(bytes) = bytes else {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        return std::fs::read(path).is_err();
    };
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, bytes).unwrap();
    true
}

/// The file that can't be read is the question itself, open and the only
/// one, so nothing readable says there was one (koto#1233). The line names
/// the session and the record.
#[test]
fn an_unreadable_question_doesnt_release_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "person:owner", &[]);
    finish(&env, "worker");
    let stored = env.sessions().join("worker/ctx/koto/decisions").join(&q.id);
    let sound = std::fs::read(&stored).unwrap();
    for (how, bytes) in unreadable(&sound) {
        if make_unreadable(&stored, &bytes) {
            for flags in [&[][..], &["--owner-ended"]] {
                let (code, line) = needed_with(&env, "worker", flags);
                assert_eq!(code, 2, "{how} {flags:?}: {line}");
                assert!(line.contains("session worker"), "{how}: {line}");
                assert!(line.contains(&q.id), "{how}: {line}");
                assert!(line.len() <= 200, "{how}: {line}");
            }
        }
        std::fs::remove_file(&stored).unwrap();
        std::fs::write(&stored, &sound).unwrap();
    }
    assert_eq!(needed(&env, "worker").0, 1, "readable again");
}

/// A second question, open and readable, keeps the path whatever became of
/// the first.
#[test]
fn an_unreadable_question_beside_an_open_one_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "person:owner", &[]);
    let open = env.raise("worker", "q2", "person:owner", &[]);
    finish(&env, "worker");
    let stored = env.sessions().join("worker/ctx/koto/decisions").join(&q.id);
    let sound = std::fs::read(&stored).unwrap();
    for (how, bytes) in unreadable(&sound) {
        if make_unreadable(&stored, &bytes) {
            for flags in [&[][..], &["--owner-ended"]] {
                let (code, line) = needed_with(&env, "worker", flags);
                assert_eq!(code, 1, "{how} {flags:?}: {line}");
                assert!(line.contains(&open.identity()), "{how}: {line}");
            }
        }
        std::fs::remove_file(&stored).unwrap();
        std::fs::write(&stored, &sound).unwrap();
    }
}

/// Without its supersede marker nothing says the answer came too late.
#[test]
fn a_damaged_supersede_marker_doesnt_release_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    answer_late(&env, &q);
    finish(&env, "worker");
    cut(&env.sessions().join("director/ctx/koto/superseded-by"));
    assert_undecided(&env, "director");
}

/// `manager`'s removal stopped after its log was gone, so `koto decisions
/// history` no longer reads the answer in it.
#[test]
fn an_answer_in_a_half_removed_session_doesnt_release_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.say_ok(&q, "manager", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
    std::fs::remove_file(env.sessions().join("manager/koto-manager.state.jsonl")).unwrap();
    assert!(history_open(&env, &q));
    // The index can't vouch for `manager`, which has no log.
    trusted_index::build(&env, &[FSTYPE], &["manager"]);
    let (code, line) = both_routes(&env, "worker", &[]);
    assert_eq!(code, 2, "{line}");
    assert!(line.contains("session manager"), "{line}");
}

/// `bystander`'s replace stopped before its successor was in place, so what
/// it recorded is read there: its later answer opens the question again. koto
/// refuses to replace a session holding a person's answer, so the answer is
/// put back after the seal.
#[test]
fn a_later_answer_in_a_stopped_replace_doesnt_release_the_path() {
    let env = Env::new();
    let q = settled_on_an_answer_since_replaced(&env);
    let answer = later_answer(&env);
    let bytes = std::fs::read(&answer).unwrap();
    std::fs::remove_dir_all(answer.parent().unwrap()).unwrap();
    let out = env.run_env(
        &[("KOTO_TEST_REPLACE_FAULT", "after-seal")],
        &["session", "replace", "bystander"],
    );
    assert_eq!(out.code, 86, "{}", out.all());
    std::fs::create_dir_all(answer.parent().unwrap()).unwrap();
    std::fs::write(&answer, bytes).unwrap();
    let want = format!(
        "needed: session worker has undecided question {} for lead",
        q.identity()
    );
    assert_eq!(needed(&env, "worker"), (1, want));
}

/// A finished replace isn't damage: the successor holds what the session
/// recorded, and after a second replace what the first one's did.
#[test]
fn passed_up_by_a_session_replaced_twice_since() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.say_ok(&q, "director", "yes");
    finish(&env, "worker");
    for _ in 0..2 {
        let out = env.run(&["session", "replace", "manager"]);
        assert_eq!(out.code, 0, "{}", out.all());
        assert_released(&env, &q);
    }
}

/// `other`, whose question the settle's answer is about, is damaged, so
/// whether that question still stands isn't known.
#[test]
fn a_damaged_question_a_settle_rests_on_doesnt_release_the_path() {
    let env = Env::new();
    settled_on_an_answer_since_replaced(&env);
    std::fs::remove_dir_all(later_answer(&env).parent().unwrap()).unwrap();
    assert_eq!(needed(&env, "worker"), (0, "not needed".to_string()));
    let area = env.sessions().join("other/ctx/koto/decisions");
    for entry in std::fs::read_dir(area).unwrap() {
        cut(&entry.unwrap().path());
    }
    assert_undecided(&env, "other");
}

/// An answer whose file is gone leaves the question open.
#[test]
fn a_deleted_answer_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    let answer = env.say_ok(&q, "manager", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
    std::fs::remove_file(env.aimed("manager", &q, &answer)).unwrap();
    assert_kept(&env, &q);
}

/// The path index was built before the answer existed, and is still
/// trusted. It says where sessions are, never who answered what.
#[test]
fn an_index_older_than_the_answer_still_finds_it() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    finish(&env, "worker");
    build_index(&env);
    let before = ask(&env, "worker", &[]);
    assert_eq!(before.code, 1, "{}", before.stdout);
    env.say_ok(&q, "manager", "yes");
    let after = ask(&env, "worker", &[]);
    assert_eq!((after.code, line(&after)), (0, "not needed".to_string()));
}

/// The anchor above `worker` was handed over with its run, and the run that
/// took it over carries the question and answers it.
#[test]
fn carried_by_the_run_that_took_over_an_anchor_above() {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "manager", None);
    start_with(&env, "boss", &[("KOTO_ANCHOR", &old)], &[]);
    start(&env, "worker", Some(&old));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    start_with(
        &env,
        "boss2",
        &[("KOTO_ANCHOR", &new)],
        &["--continues", "boss", "--supersede"],
    );
    carry(&env, &q, "boss2", "boss2");
    env.say_ok(&q, "boss2", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// A successor that has answered nothing leaves the question open.
#[test]
fn a_successor_that_hasnt_answered_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    supersede(&env, "director");
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// Finish and supersede `worker` so that `q`, which it raised, reads as
/// raised after that, then finish the session that took its place.
fn make_question_late(env: &Env, q: &Q) {
    let stored = env.sessions().join("worker/ctx/koto/decisions").join(&q.id);
    let late = std::fs::read(&stored).unwrap();
    std::fs::remove_file(&stored).unwrap();
    finish(env, "worker");
    supersede(env, "worker");
    std::fs::write(&stored, late).unwrap();
    // `worker2` runs in `worker`'s directory.
    let go = r#"{"go": "go"}"#;
    at(
        env,
        "worker",
        &["next", "worker2", "--with-data", go, "--no-cleanup"],
    );
}

/// A question raised after its session was superseded isn't dropped: it
/// keeps the path while nothing answers it.
#[test]
fn a_question_raised_after_its_session_was_superseded_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    make_question_late(&env, &q);
    let (code, line) = needed(&env, "worker");
    assert_eq!(code, 1, "{line}");
    assert!(line.contains(&q.identity()), "{line}");
}

/// Nor does an answer close it that was itself recorded too late.
#[test]
fn a_late_question_with_a_late_answer_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    answer_late(&env, &q);
    make_question_late(&env, &q);
    let (code, line) = needed(&env, "worker");
    assert_eq!(code, 1, "{line}");
    assert!(line.contains(&q.identity()), "{line}");
}

/// An answer recorded in time does close it.
#[test]
fn a_late_question_answered_in_time_releases_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.say_ok(&q, "director", "yes");
    make_question_late(&env, &q);
    let (code, line) = needed(&env, "worker");
    assert_eq!(code, 0, "{line}");
}

/// The chain one level longer, with the raiser dispatched by the session
/// it asked.
#[test]
fn passed_up_through_every_level_of_a_longer_chain() {
    let env = Env::new();
    start(&env, "board", None);
    start(&env, "director", Some("board"));
    start(&env, "manager", Some("director"));
    start(&env, "worker", Some("manager"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.readdress(&q, "director", "session:board");
    env.say_ok(&q, "board", "yes");
    finish(&env, "worker");
    assert_released(&env, &q);
}

/// Pass-ups that lead back to a session already asked leave the question
/// open. koto refuses to record one, and doesn't count one
/// it finds, so this one is planted.
#[test]
fn a_loop_of_pass_ups_ends_and_keeps_the_path() {
    let env = chain();
    let q = env.raise("worker", "q1", "session:manager", &[]);
    let up = env.readdress(&q, "manager", "session:director");
    let other = env.attempt("director", "something else").unwrap();
    let mut back = env.stored("manager", &q, &up);
    back["session"] = env.show("director", &other)["decision"]["session"].clone();
    back["id"] = "000000000050".into();
    back["subject"]["recipient"] = "session:manager".into();
    env.plant("director", &q, "000000000050", &back);
    finish(&env, "worker");
    assert_kept(&env, &q);
}

/// Each session holding a record about the question is read once, and
/// besides them only `lead`, which is responsible for `worker`.
#[test]
fn each_session_of_the_chain_is_read_once() {
    let env = chain();
    start(&env, "bystander", None);
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    env.say_ok(&q, "director", "yes");
    finish(&env, "worker");
    build_index(&env);
    let out = ask(&env, "worker", &[("KOTO_TEST_NEEDED_READ_PROBE", "1")]);
    assert_eq!(out.code, 0, "{}", out.all());
    let mut read: Vec<&str> = out
        .stderr
        .lines()
        .filter_map(|l| l.strip_prefix("koto: needed: read decisions "))
        .collect();
    read.sort_unstable();
    assert_eq!(read, ["director", "lead", "manager", "worker"]);
}

/// The raiser was removed with its question unanswered. The copy its owner
/// holds is all that is left of it, and nothing shows an answer.
#[test]
fn a_gone_raisers_unanswered_question_keeps_its_owners_path() {
    let env = chain_under("manager");
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    finish(&env, "worker");
    finish(&env, "manager");
    assert!(history_open(&env, &q));
    env.ok(&["session", "cleanup", "worker", "--force"]);
    let want = format!(
        "needed: session manager has undecided question {} for director",
        q.identity()
    );
    assert_eq!(needed(&env, "manager"), (1, want));
}

/// The session id in `session`'s header.
fn session_id(env: &Env, session: &str) -> String {
    let log = env
        .sessions()
        .join(format!("{session}/koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(log).unwrap();
    let header: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    header["session_id"].as_str().unwrap().to_string()
}

/// `worker` and `worker2` each asked a question that was answered, and are
/// finished, as is `quiet`, which asked nothing. `director` holds the answer
/// to `worker`'s, whose id is given last.
fn two_answered() -> (Env, Q, Q, String) {
    let env = chain();
    start(&env, "bystander", None);
    start(&env, "quiet", None);
    start(&env, "worker2", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    let answer = env.say_ok(&q, "director", "yes");
    let q2 = env.raise("worker2", "q2", "session:lead", &[]);
    env.say_ok(&q2, "lead", "yes");
    for s in ["worker", "worker2", "quiet"] {
        finish(&env, s);
    }
    (env, q, q2, answer)
}

/// A whole answer to `q` by `holder`, numbered `id`, for a test to change
/// and store. It is `from` with its recorder and question replaced.
fn record(env: &Env, from: &serde_json::Value, holder: &str, q: &Q, id: &str) -> serde_json::Value {
    let mut body = from.clone();
    body["id"] = id.into();
    body["session"] = serde_json::json!({"name": holder, "id": session_id(env, holder)});
    let (session, decision) = (q.session_id.as_str(), q.id.as_str());
    body["target"]["id"] = session.into();
    body["target"]["decision"] = decision.into();
    body
}

/// Store in `holder` a record about `q` of a kind this koto doesn't know,
/// as a newer koto might.
fn newer(env: &Env, from: &serde_json::Value, holder: &str, q: &Q, id: &str) {
    let mut body = record(env, from, holder, q, id);
    body["kind"] = "future-kind".into();
    body["outcome"] = "done".into();
    env.plant(holder, q, id, &body);
}

/// Give `session` the area that holds copies of others' records, which has
/// `needed` read it for every question it judges.
fn keeps_copies(env: &Env, session: &str) -> PathBuf {
    let area = env.sessions().join(session).join("ctx/koto/copies");
    std::fs::create_dir_all(&area).unwrap();
    area
}

/// The answer for a directory whose question `q` record `id` in `holder`,
/// of an unknown kind, is about.
fn unknown_kind(holder: &str, id: &str, q: &Q) -> (i32, String) {
    let line = format!(
        "can't decide: decision {id} in session {holder} on question {} has a kind this koto \
         doesn't know; a newer koto may",
        q.identity()
    );
    (2, line)
}

fn not_needed() -> (i32, String) {
    (0, "not needed".to_string())
}

const ID: &str = "000000000090";
const ID2: &str = "000000000091";

/// A record of a kind only a newer koto knows, in each place it can sit,
/// leaves the question it names undecided and no other.
#[test]
fn a_newer_kind_in_the_asking_session_counts_for_the_question_it_names() {
    let (env, q, q2, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    newer(&env, &from, "worker", &q2, ID);
    assert_eq!(needed(&env, "worker"), not_needed());
    assert_eq!(needed(&env, "worker2"), unknown_kind("worker", ID, &q2));
    newer(&env, &from, "worker", &q, ID2);
    assert_eq!(needed(&env, "worker"), unknown_kind("worker", ID2, &q));
}

#[test]
fn a_newer_kind_in_a_session_that_asked_nothing_doesnt_hold_its_own_directory() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    newer(&env, &from, "quiet", &q, ID);
    assert_eq!(needed(&env, "quiet"), not_needed());
    assert_eq!(needed(&env, "worker2"), not_needed());
    assert_eq!(needed(&env, "worker"), unknown_kind("quiet", ID, &q));
}

#[test]
fn a_newer_kind_beside_copies_of_others_records_counts_for_its_question_only() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    keeps_copies(&env, "bystander");
    newer(&env, &from, "bystander", &q, ID);
    assert_eq!(needed(&env, "worker2"), not_needed());
    assert_eq!(needed(&env, "quiet"), not_needed());
    assert_eq!(needed(&env, "worker"), unknown_kind("bystander", ID, &q));
}

#[test]
fn a_newer_kind_in_a_session_the_chain_never_names_counts_for_its_question() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    newer(&env, &from, "bystander", &q, ID);
    assert_eq!(needed(&env, "worker2"), not_needed());
    assert_eq!(needed(&env, "worker"), unknown_kind("bystander", ID, &q));
}

/// The bytes are whole, but the record sits under an id that it doesn't
/// name.
#[test]
fn a_record_filed_under_an_id_it_doesnt_name_counts_for_its_question_only() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    let dir = keeps_copies(&env, "bystander").join(session_id(&env, "lead"));
    std::fs::create_dir_all(&dir).unwrap();
    let body = record(&env, &from, "director", &q, ID);
    std::fs::write(dir.join(ID), serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(needed(&env, "worker2"), not_needed());
    let want = format!(
        "can't decide: decision {ID} in session bystander on question {} is filed under an id \
         that it doesn't name; koto can't fix it",
        q.identity()
    );
    assert_eq!(needed(&env, "worker"), (2, want));
}

/// In another format version the field that names the question may mean
/// something else, so the record may be about any question.
#[test]
fn an_unknown_format_version_isnt_taken_at_its_word() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    keeps_copies(&env, "bystander");
    let mut body = record(&env, &from, "bystander", &q, ID);
    body["v"] = 2.into();
    env.plant("bystander", &q, ID, &body);
    let want = format!(
        "can't decide: decision {ID} of session bystander can't be read by this koto, but a newer \
         one may: body is format version 2"
    );
    for session in ["worker", "worker2"] {
        assert_eq!(needed(&env, session), (2, want.clone()), "{session}");
    }
}

/// A sound record about the question, filed where koto keeps a session's own
/// decisions, but of a kind the question rules have no use for: the question
/// may not stand as they read it.
#[test]
fn a_sound_record_the_rules_pass_over_leaves_the_question_undecided() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    for (kind, outcome) in [
        ("verdict", "pass"),
        ("judgment", "settled"),
        ("gate-pass", "passed"),
    ] {
        let mut body = record(&env, &from, "director", &q, ID);
        body["kind"] = kind.into();
        body["outcome"] = outcome.into();
        let own = env.sessions().join("director/ctx/koto/decisions");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(ID), serde_json::to_vec(&body).unwrap()).unwrap();
        let want = format!(
            "can't decide: decision {ID} of session director is about a question, \
             but koto has no rule for it: kind {kind}"
        );
        assert_eq!(needed(&env, "worker"), (2, want), "{kind}");
        assert_eq!(needed(&env, "worker2"), not_needed(), "{kind}");
    }
}

/// A record of a kind koto knows, but that says nothing the question rules
/// take up, leaves the question it is aimed at undecided and no other.
#[test]
fn a_record_no_rule_takes_up_counts_for_its_question_only() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    for (kind, outcome) in [
        ("verdict", "pass"),
        ("judgment", "settled"),
        ("gate-pass", "passed"),
    ] {
        let mut body = record(&env, &from, "bystander", &q, ID);
        body["kind"] = kind.into();
        body["outcome"] = outcome.into();
        env.plant("bystander", &q, ID, &body);
        let (code, line) = needed(&env, "worker");
        let want = format!(
            "can't decide: decision {ID} in session bystander on question {} ",
            q.identity()
        );
        assert_eq!(code, 2, "{kind}: {line}");
        assert!(line.starts_with(&want), "{kind}: {line}");
        assert_eq!(needed(&env, "worker2"), not_needed(), "{kind}");
    }
}

/// A record that doesn't say what it is about, whose id or target isn't the
/// one it is filed under, or that is a question itself may be about any
/// question too.
#[test]
fn a_record_that_names_no_question_counts_for_every_question() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    keeps_copies(&env, "bystander");
    let whole = {
        let mut body = record(&env, &from, "bystander", &q, ID);
        body["kind"] = "future-kind".into();
        body
    };
    let with = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut body = whole.clone();
        change(&mut body);
        body
    };
    let cases = [
        with(&|b| drop(b.as_object_mut().unwrap().remove("target"))),
        with(&|b| b["target"]["decision"] = "the first one".into()),
        with(&|b| b["target"]["id"] = "another-session".into()),
        with(&|b| b["id"] = ID2.into()),
        with(&|b| {
            b["kind"] = "escalate".into();
            b["outcome"] = "asked".into();
        }),
    ];
    for body in cases {
        env.plant("bystander", &q, ID, &body);
        let (code, line) = needed(&env, "worker2");
        let want = format!(
            "can't decide: decision {ID} of session bystander can't be read or fixed by koto: "
        );
        assert_eq!(code, 2, "{line}\n{body}");
        assert!(line.starts_with(&want), "{line}\n{body}");
    }
}

#[test]
fn two_refused_records_in_one_session_each_count_for_their_own_question() {
    let (env, q, q2, answer) = two_answered();
    start(&env, "worker3", Some("lead"));
    let q3 = env.raise("worker3", "q3", "session:lead", &[]);
    env.say_ok(&q3, "lead", "yes");
    finish(&env, "worker3");
    let from = env.stored("director", &q, &answer);
    keeps_copies(&env, "bystander");
    newer(&env, &from, "bystander", &q, ID);
    newer(&env, &from, "bystander", &q2, ID2);
    assert_eq!(needed(&env, "worker"), unknown_kind("bystander", ID, &q));
    assert_eq!(needed(&env, "worker2"), unknown_kind("bystander", ID2, &q2));
    assert_eq!(needed(&env, "worker3"), not_needed());
}

/// `worker`'s question was settled on an answer that a later one replaced,
/// which opens it again. When koto refuses that later one, the question
/// isn't taken as closed.
#[test]
fn a_refused_record_that_would_reopen_the_question_doesnt_release_the_path() {
    let env = Env::new();
    settled_on_an_answer_since_replaced(&env);
    let path = later_answer(&env);
    let mut body: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    body["kind"] = "future-kind".into();
    std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let want = format!(
        "can't decide: decision {} in session bystander on question {}/{} has a kind this koto \
         doesn't know; a newer koto may",
        text(&body["id"]),
        text(&body["target"]["id"]),
        text(&body["target"]["decision"]),
    );
    assert_eq!(needed(&env, "worker"), (2, want));
}

/// `worker`'s question was settled on two answers to other questions, and
/// koto refuses one. The settle still stands on the other, but it rests on
/// the refused one as well, though that names neither `worker`'s question
/// nor `worker`. With both refused, the settle doesn't stand at all.
#[test]
fn a_refused_record_a_settle_rests_on_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "boss", None);
    start(&env, "lead", Some("boss"));
    start(&env, "worker", Some("lead"));
    start(&env, "other", None);
    let [first, second] = ["q1", "q2"].map(|text| {
        let about = env.raise("other", text, "person:owner", &["label=same"]);
        let answer = env.person(&about, "boss");
        (about, answer)
    });
    let q = env.raise("worker", "q3", "person:owner", &["label=same"]);
    let basis = [&first, &second].map(|(_, answer)| format!("boss:{answer}"));
    let settled = env.settle(&q, "worker", &["--basis", &basis[0], "--basis", &basis[1]]);
    assert_eq!(settled.code, 0, "{}", settled.all());
    finish(&env, "worker");
    assert_released(&env, &q);

    let refuse = |(about, answer): &(Q, String)| {
        let mut body = env.stored("boss", about, answer);
        body["kind"] = "future-kind".into();
        env.plant("boss", about, answer, &body);
    };
    refuse(&first);
    assert!(!history_open(&env, &q));
    let (code, line) = needed(&env, "worker");
    let want = format!("can't decide: decision {} in session boss on ", first.1);
    assert_eq!(code, 2, "{line}");
    assert!(line.starts_with(&want), "{line}");
    refuse(&second);
    assert_kept(&env, &q);
}

/// A record about the answer to a question is about the question.
#[test]
fn a_refused_record_about_an_answer_counts_for_its_question() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    let about = Q {
        session_id: session_id(&env, "director"),
        id: answer,
        ..q.clone()
    };
    newer(&env, &from, "bystander", &about, ID);
    assert_eq!(needed(&env, "worker"), unknown_kind("bystander", ID, &q));
    assert_eq!(needed(&env, "worker2"), not_needed());
}

/// Make the record `id` about `q` that `holder` stores one of a kind this
/// koto doesn't know.
fn refuse(env: &Env, holder: &str, q: &Q, id: &str) {
    let mut body = env.stored(holder, q, id);
    body["kind"] = "future-kind".into();
    env.plant(holder, q, id, &body);
}

/// `lead` answered `worker`'s question, and `quiet` asked and holds nothing.
/// `worker` is removed, so `lead`'s copy of the question is all that is
/// left of it. Gives `lead`'s answer too, for a test to change.
fn answered_and_removed() -> (Env, Q, serde_json::Value) {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "quiet", None);
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:lead", &[]);
    let answer = env.say_ok(&q, "lead", "yes");
    let from = env.stored("lead", &q, &answer);
    for s in ["worker", "lead", "quiet"] {
        finish(&env, s);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    (env, q, from)
}

/// A refused record counts for a question its session holds only as a
/// removed child's copy, as it does for one of its own.
#[test]
fn a_refused_record_counts_for_a_removed_childs_question() {
    let (env, q, from) = answered_and_removed();
    assert_eq!(needed(&env, "lead"), not_needed());
    newer(&env, &from, "quiet", &q, ID);
    assert_eq!(needed(&env, "quiet"), not_needed());
    let other = Q {
        id: ID2.to_string(),
        ..q.clone()
    };
    newer(&env, &from, "lead", &other, ID);
    assert_eq!(needed(&env, "lead"), not_needed());
    newer(&env, &from, "lead", &q, ID2);
    assert_eq!(needed(&env, "lead"), unknown_kind("lead", ID2, &q));
}

/// The pass-up keeps a removed child's question open, so a koto that can't
/// read it doesn't take the question for answered.
#[test]
fn a_refused_pass_up_of_a_removed_childs_question_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "worker", Some("lead"));
    let first = env.raise("worker", "q1", "session:lead", &[]);
    let answer = env.say_ok(&first, "lead", "yes");
    let from = env.stored("lead", &first, &answer);
    let q = env.raise("worker", "q2", "session:lead", &[]);
    let up = env.readdress(&q, "lead", "person:owner");
    env.plant("lead", &q, ID, &record(&env, &from, "lead", &q, ID));
    for s in ["worker", "lead"] {
        finish(&env, s);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    let (code, text) = needed(&env, "lead");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
    refuse(&env, "lead", &q, &up);
    assert_eq!(needed(&env, "lead"), unknown_kind("lead", &up, &q));
}

/// The files of the copies `holder` keeps.
fn copies(env: &Env, holder: &str) -> Vec<PathBuf> {
    let mut dirs = vec![env.sessions().join(holder).join("ctx/koto/children")];
    let mut found = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// Change every record of `kind` in the copies `holder` keeps, and give the
/// number of copies that held one.
fn change_copies(
    env: &Env,
    holder: &str,
    kind: &str,
    change: &dyn Fn(&mut serde_json::Value),
) -> usize {
    let mut n = 0;
    for path in copies(env, holder) {
        let bytes = std::fs::read(&path).unwrap();
        if let Some(new) = copied_records::changed(&bytes, kind, change) {
            std::fs::write(&path, new).unwrap();
            n += 1;
        }
    }
    n
}

/// `worker` passed its question up itself, to the owner, so once it is
/// removed only `lead`'s copies say that. `lead` holds an answer too, which
/// doesn't count while the pass-up stands. Gives the pass-up's id.
fn passed_up_and_removed(env: &Env) -> (Q, String) {
    start(env, "worker", Some("lead"));
    let first = env.raise("worker", "q1", "session:lead", &[]);
    let answer = env.say_ok(&first, "lead", "yes");
    let from = env.stored("lead", &first, &answer);
    let q = env.raise("worker", "q2", "session:lead", &[]);
    let up = env.readdress(&q, "worker", "person:owner");
    env.plant("lead", &q, ID, &record(env, &from, "lead", &q, ID));
    for s in ["worker", "lead"] {
        finish(env, s);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    (q, up)
}

/// The records inside the copies a removed child leaves are judged by the
/// same rule: one of a kind or format version this koto doesn't know may be
/// what keeps the question open.
#[test]
fn a_refused_record_inside_a_copy_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    let (q, up) = passed_up_and_removed(&env);
    let (code, text) = needed(&env, "lead");
    assert_eq!(code, 1, "{text}");

    let kind = |b: &mut serde_json::Value| b["kind"] = "future-kind".into();
    assert!(change_copies(&env, "lead", "readdress", &kind) > 0);
    assert_eq!(needed(&env, "lead"), unknown_kind("lead", &up, &q));

    let version = |b: &mut serde_json::Value| b["v"] = 2.into();
    assert!(change_copies(&env, "lead", "future-kind", &version) > 0);
    let (code, text) = needed(&env, "lead");
    assert_eq!(code, 2, "{text}");
    let want = format!("can't decide: decision {up} of session lead can't be read by this koto");
    assert!(text.starts_with(&want), "{text}");
}

/// [`passed_up_and_removed`], with no copy of the pass-up itself: it only
/// came along with the question's, whose path comes last.
fn passed_up_with_its_question(env: &Env) -> (Q, String, PathBuf) {
    let (q, up) = passed_up_and_removed(env);
    let read = |path: &PathBuf| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let find = |id: &str| {
        let mut all = copies(env, "lead").into_iter();
        all.find(|path| read(path)["record"]["id"] == id).unwrap()
    };
    let (asked, passed) = (find(&q.id), find(&up));
    let mut copy = read(&asked);
    copy["aimed"] = serde_json::json!([read(&passed)["record"]]);
    std::fs::write(&asked, serde_json::to_vec(&copy).unwrap()).unwrap();
    std::fs::remove_file(passed).unwrap();
    let (code, text) = needed(env, "lead");
    assert_eq!(code, 1, "{text}");
    (q, up, asked)
}

/// The same when the pass-up has no copy of its own and only came along
/// with the question's.
#[test]
fn a_refused_entry_copied_with_its_question_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    let (q, up, _) = passed_up_with_its_question(&env);
    let kind = |b: &mut serde_json::Value| b["kind"] = "future-kind".into();
    assert_eq!(change_copies(&env, "lead", "readdress", &kind), 1);
    assert_eq!(needed(&env, "lead"), unknown_kind("lead", &up, &q));
}

/// The copy reader drops such an entry too when it parses but names another
/// session, or is filed under a name that isn't its id.
#[test]
fn a_misfiled_entry_copied_with_its_question_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    let (q, up, asked) = passed_up_with_its_question(&env);
    let sound = std::fs::read(&asked).unwrap();
    let on = format!("on question {} can't be read", q.identity());

    for field in ["id", "name"] {
        let elsewhere = |b: &mut serde_json::Value| b["session"][field] = "elsewhere".into();
        std::fs::write(&asked, &sound).unwrap();
        assert_eq!(change_copies(&env, "lead", "readdress", &elsewhere), 1);
        let (code, text) = needed(&env, "lead");
        assert_eq!(code, 2, "{field}: {text}");
        let want = format!("can't decide: decision {up} in session lead {on}");
        assert!(text.starts_with(&want), "{field}: {text}");
    }

    let renamed = |part: &mut serde_json::Value| part["id"] = "note.json".into();
    let new = copied_records::changed_parts(&sound, "readdress", &renamed).unwrap();
    std::fs::write(&asked, new).unwrap();
    let (code, text) = needed(&env, "lead");
    assert_eq!(code, 2, "{text}");
    let want = "can't decide: a decision of session lead can't be read";
    assert!(text.starts_with(want), "{text}");
}

/// Nor is a pass-up whose target isn't the session it is filed under one
/// the store takes, and the copy reader doesn't say so.
#[test]
fn a_misaimed_entry_copied_with_its_question_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    let (_, up, _) = passed_up_with_its_question(&env);
    let elsewhere = |b: &mut serde_json::Value| b["target"]["id"] = "elsewhere".into();
    assert_eq!(change_copies(&env, "lead", "readdress", &elsewhere), 1);
    let (code, text) = needed(&env, "lead");
    assert_eq!(code, 2, "{text}");
    let want = format!("can't decide: decision {up} of session lead can't be read");
    assert!(text.starts_with(&want), "{text}");
}

/// Each way of spoiling the bytes of a copy as a whole.
fn spoiled(sound: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let with = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut copy: serde_json::Value = serde_json::from_slice(sound).unwrap();
        change(&mut copy);
        serde_json::to_vec(&copy).unwrap()
    };
    fn bundle(copy: &mut serde_json::Value) -> &mut serde_json::Value {
        match copy.get("bundle") {
            Some(_) => &mut copy["bundle"],
            None => copy,
        }
    }
    vec![
        ("cut", sound[..sound.len() / 2].to_vec()),
        ("empty", Vec::new()),
        ("version", with(&|c| c["v"] = 2.into())),
        ("inner version", with(&|c| bundle(c)["v"] = 2.into())),
        ("id", with(&|c| bundle(c)["record"]["id"] = "note".into())),
        ("area", with(&|c| bundle(c)["record"]["area"] = "x".into())),
    ]
}

/// A copy that is damaged itself may be the only trace of an open question,
/// so it doesn't release the path once the child is gone: neither a direct
/// copy nor one carried on, whether it is its bytes or its name.
#[test]
fn a_damaged_copy_of_a_removed_childs_question_doesnt_release_the_path() {
    let stores = [false, true].map(|carried| {
        let env = Env::new();
        let holder = if carried { "boss" } else { "lead" };
        start(&env, "boss", None);
        start(&env, "lead", Some("boss"));
        start(&env, "worker", Some("lead"));
        let q = env.raise("worker", "q1", "session:lead", &[]);
        finish(&env, "worker");
        env.ok(&["session", "cleanup", "worker", "--force"]);
        finish(&env, "lead");
        if carried {
            env.ok(&["session", "cleanup", "lead", "--force"]);
        }
        finish(&env, "boss");
        (carried, env, holder, q)
    });
    for (carried, env, holder, q) in &stores {
        let (code, text) = needed(env, holder);
        assert_eq!(code, 1, "{carried}: {text}");
        let held = copies(env, holder);
        assert_eq!(held.len(), 1, "{carried}: {held:?}");
        let sound = std::fs::read(&held[0]).unwrap();

        for (how, bytes) in spoiled(&sound) {
            std::fs::write(&held[0], bytes).unwrap();
            let (code, text) = needed(env, holder);
            assert_eq!(code, 2, "{carried} {how}: {text}");
            let mut want = format!("decision {} of session {holder} can't be read", q.id);
            if how.ends_with("version") {
                want.push_str(" by this koto, but a newer one may");
            }
            assert!(text.contains(&want), "{carried} {how}: {text}");
        }

        std::fs::write(&held[0], &sound).unwrap();
        std::fs::rename(&held[0], held[0].with_file_name("note.json")).unwrap();
        let (code, text) = needed(env, holder);
        assert_eq!(code, 2, "{carried} renamed: {text}");
        let want = format!("a decision of session {holder} can't be read");
        assert!(text.contains(&want), "{carried} renamed: {text}");
    }
}

/// The same for a copy carried on, once the session that held it is
/// removed too. A question names no other it is about, so one this koto
/// can't read isn't taken at its word.
#[test]
fn a_refused_record_inside_a_carried_copy_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "boss", None);
    start(&env, "lead", Some("boss"));
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:lead", &[]);
    env.say_ok(&q, "lead", "yes");
    for s in ["worker", "lead"] {
        finish(&env, s);
        env.ok(&["session", "cleanup", s, "--force"]);
    }
    finish(&env, "boss");
    assert_eq!(needed(&env, "boss"), not_needed());

    let kind = |b: &mut serde_json::Value| b["kind"] = "future-kind".into();
    assert!(change_copies(&env, "boss", "escalate", &kind) > 0);
    let (code, text) = needed(&env, "boss");
    assert_eq!(code, 2, "{text}");
    let want = format!(
        "can't decide: decision {} of session boss can't be read",
        q.id
    );
    assert!(text.starts_with(&want), "{text}");
}

/// A copied record has its recorder's number, so it isn't taken for a
/// decision of the holder's that a settle cites under the same number.
#[test]
fn a_refused_copy_numbered_like_a_cited_decision_counts_for_its_question_only() {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "worker", Some("lead"));
    start(&env, "other", Some("lead"));
    start(&env, "asker", None);
    let about = env.raise("asker", "q1", "person:owner", &["label=same"]);
    let cited = env.person(&about, "lead");
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let settled = env.settle(&q, "worker", &["--basis", &format!("lead:{cited}")]);
    assert_eq!(settled.code, 0, "{}", settled.all());
    // `other`'s decision with the same number.
    let theirs = loop {
        let raised = env.raise("other", "q3", "session:lead", &[]);
        env.say_ok(&raised, "lead", "yes");
        if raised.id >= cited {
            break raised;
        }
    };
    assert_eq!(theirs.id, cited);
    for s in ["worker", "other", "asker", "lead"] {
        finish(&env, s);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    env.ok(&["session", "cleanup", "other", "--force"]);
    assert_eq!(needed(&env, "lead"), not_needed());

    let elsewhere = session_id(&env, "asker");
    let changed = std::cell::Cell::new(0);
    change_copies(&env, "lead", "escalate", &|b| {
        if b["id"] == theirs.id.as_str() && b["session"]["name"] == "other" {
            changed.set(changed.get() + 1);
            b["kind"] = "future-kind".into();
            b["target"] = serde_json::json!({
                "name": "asker", "id": elsewhere, "decision": ID2
            });
        }
    });
    assert!(changed.get() > 0, "no copy of `other`'s record was changed");
    assert_eq!(needed(&env, "lead"), not_needed());
}

/// A record filed under an id that it doesn't name is told apart from the
/// same record filed where it belongs.
#[test]
fn a_record_filed_twice_counts_for_its_question_only() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    let body = record(&env, &from, "bystander", &q, ID);
    env.plant("bystander", &q, ID, &body);
    let dir = keeps_copies(&env, "bystander").join(session_id(&env, "lead"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(ID), serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(needed(&env, "worker2"), not_needed());
    let (code, text) = needed(&env, "worker");
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("is filed under an id that it doesn't name"),
        "{text}"
    );
}

/// What a removed child's question was settled on counts for it too.
#[test]
fn a_refused_record_a_removed_childs_question_rests_on_doesnt_release_the_path() {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "worker", Some("lead"));
    start(&env, "other", None);
    let [first, second] = ["q1", "q2"].map(|text| {
        let about = env.raise("other", text, "person:owner", &["label=same"]);
        let answer = env.person(&about, "lead");
        (about, answer)
    });
    let q = env.raise("worker", "q3", "person:owner", &["label=same"]);
    let basis = [&first, &second].map(|(_, answer)| format!("lead:{answer}"));
    let settled = env.settle(&q, "worker", &["--basis", &basis[0], "--basis", &basis[1]]);
    assert_eq!(settled.code, 0, "{}", settled.all());
    for s in ["worker", "other", "lead"] {
        finish(&env, s);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    assert_eq!(needed(&env, "lead"), not_needed());

    // About the settle itself, which only the copy still holds.
    let settle = Q {
        id: settled.json()["id"].as_str().unwrap().to_string(),
        ..q.clone()
    };
    let from = env.stored("lead", &first.0, &first.1);
    newer(&env, &from, "lead", &settle, ID);
    assert_eq!(needed(&env, "lead"), unknown_kind("lead", ID, &q));
    let planted = format!("lead/ctx/koto/aimed/{}/{ID}", q.session_id);
    std::fs::remove_file(env.sessions().join(planted)).unwrap();

    refuse(&env, "lead", &first.0, &first.1);
    let (code, text) = needed(&env, "lead");
    let want = format!("can't decide: decision {} in session lead on ", first.1);
    assert_eq!(code, 2, "{text}");
    assert!(text.starts_with(&want), "{text}");
}

/// A record koto reads doesn't blur what a refused one that has the same
/// number, in another area of the session, says it is about.
#[test]
fn a_refused_record_numbered_like_a_sound_one_counts_for_its_question_only() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    let own = env.raise("bystander", "q3", "session:lead", &[]);
    env.say_ok(&own, "lead", "yes");
    let dir = keeps_copies(&env, "bystander").join(session_id(&env, "director"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut body = record(&env, &from, "director", &q, &own.id);
    body["kind"] = "future-kind".into();
    std::fs::write(dir.join(&own.id), serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(needed(&env, "worker2"), not_needed());
    assert_eq!(
        needed(&env, "worker"),
        unknown_kind("bystander", &own.id, &q)
    );
}

/// However long the session's name, the line still says what helps.
#[test]
fn a_long_session_name_never_hides_what_helps() {
    let (env, q, _, answer) = two_answered();
    let from = env.stored("director", &q, &answer);
    let long = "s".repeat(150);
    start(&env, &long, None);
    keeps_copies(&env, &long);
    let mut body = record(&env, &from, &long, &q, ID);
    for (change, helps) in [
        ("v", "can't be read by this koto, but a newer one may"),
        ("time", "can't be read or fixed by koto"),
    ] {
        let was = body[change].clone();
        body[change] = 2.into();
        env.plant(&long, &q, ID, &body);
        body[change] = was;
        let (code, text) = needed(&env, "worker");
        assert_eq!(code, 2, "{text}");
        assert!(text.contains(helps), "{change}: {text}");
    }
}

/// [`settled_on_an_answer_since_replaced`], the later answer signed with
/// this host's key, and nothing but the signature vouching for it. Gives the
/// question the person answered twice, and `worker`'s.
fn reopened_by_a_signed_answer(env: &Env) -> (Q, Q) {
    reopened_beside(env, |_| {})
}

/// [`reopened_by_a_signed_answer`], with `beside` run before `worker`
/// finishes.
fn reopened_beside(env: &Env, beside: impl FnOnce(&Env)) -> (Q, Q) {
    for (session, parent) in [
        ("boss", None),
        ("lead", Some("boss")),
        ("worker", Some("lead")),
        ("other", None),
        ("bystander", None),
    ] {
        start(env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
    env.person_with(&first, "bystander", &["--basis", &basis]);
    env.forget_verified("bystander");
    beside(env);
    finish(env, "worker");
    (first, q)
}

/// Hold a copy of what `old` recorded in the new session `new`, as an import
/// under another name leaves it: the records keep the name and the id they
/// were made under, and `koto/imported-from` gives both.
fn hold_as(env: &Env, old: &str, new: &str) {
    fn copy(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let to = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &to);
            } else {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    start(env, new, None);
    let from = env.sessions().join(old).join("ctx/koto");
    let to = env.sessions().join(new).join("ctx/koto");
    for part in ["decisions", "packets", "aimed"] {
        if from.join(part).exists() {
            copy(&from.join(part), &to.join(part));
        }
    }
    let source = serde_json::json!({
        "from_session": old,
        "from_session_id": session_id(env, old),
    });
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("imported-from"), source.to_string()).unwrap();
}

fn gone(env: &Env, session: &str) {
    std::fs::remove_dir_all(env.sessions().join(session)).unwrap();
}

/// A signed answer counts only beside the question it answers. `other`, which
/// asked it, is held under another name.
#[test]
fn a_signed_answer_to_a_session_held_under_another_name_keeps_the_path() {
    let env = Env::new();
    let (_, q) = reopened_by_a_signed_answer(&env);
    assert_kept(&env, &q);
    hold_as(&env, "other", "other-b");
    gone(&env, "other");
    assert_kept(&env, &q);
}

/// Two sessions hold what `other` recorded, and neither has its name.
#[test]
fn a_signed_answer_to_a_session_held_under_two_other_names_keeps_the_path() {
    let env = Env::new();
    let (_, q) = reopened_by_a_signed_answer(&env);
    hold_as(&env, "other", "other-b");
    hold_as(&env, "other", "other-c");
    gone(&env, "other");
    assert_kept(&env, &q);
}

/// `other` was replaced by a session under another name.
#[test]
fn a_signed_answer_to_a_session_replaced_under_another_name_keeps_the_path() {
    let env = Env::new();
    let (_, q) = reopened_by_a_signed_answer(&env);
    let out = env.run(&["session", "replace", "other", "--as", "other-b"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_kept(&env, &q);
    // The successor alone, as once the replaced session is cleaned up.
    let left = std::fs::read_dir(env.sessions()).unwrap();
    let left = left.map(|e| e.unwrap().file_name().into_string().unwrap());
    let old: Vec<String> = left
        .filter(|s| s == "other" || s.starts_with("other_r"))
        .collect();
    assert_eq!(old.len(), 1, "{old:?}");
    gone(&env, &old[0]);
    assert_kept(&env, &q);
}

/// The other way round: the settle rests on the signed answer, which stands
/// once the question it answers is found.
#[test]
fn settled_on_a_signed_answer_to_a_session_held_under_another_name() {
    let env = Env::new();
    for (session, parent) in [
        ("lead", None),
        ("worker", Some("lead")),
        ("other", None),
        ("bystander", None),
    ] {
        start(&env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
    let basis = format!("bystander:{}", env.person(&first, "bystander"));
    env.settle_ok(&q, "worker", &basis);
    env.forget_verified("bystander");
    finish(&env, "worker");
    assert_released(&env, &q);
    hold_as(&env, "other", "other-b");
    gone(&env, "other");
    assert_released(&env, &q);
}

/// `other` is nowhere here, so whether the signed answer to its question
/// counts can't be told.
#[test]
fn a_signed_answer_to_a_question_not_here_leaves_the_question_undecided() {
    let env = Env::new();
    let (first, _) = reopened_by_a_signed_answer(&env);
    gone(&env, "other");
    let want = format!(
        "can't decide: question {} isn't here, so whether a signed answer to it counts isn't known",
        first.identity()
    );
    assert_eq!(needed(&env, "worker"), (2, want));
}

/// What is really open under the path is named, with exit 1, before an answer
/// that can't be checked. Once it's settled, that answer is what is left.
#[test]
fn an_open_item_beside_an_unchecked_answer_keeps_the_path() {
    let kept = |q: &Q| {
        let id = q.identity();
        (
            1,
            format!("needed: session worker has undecided question {id} for lead"),
        )
    };

    // A question of `worker`'s own.
    let own = Env::new();
    let mut open = None;
    let (own_first, _) = reopened_beside(&own, |env| {
        open = Some(env.raise("worker", "q3", "person:owner", &[]));
    });
    gone(&own, "other");
    let own_open = open.unwrap();

    // The copy `worker` holds of a removed child's question.
    let copy = Env::new();
    let mut open = None;
    let (copy_first, _) = reopened_beside(&copy, |env| {
        start(env, "kid", Some("worker"));
        open = Some(env.raise("kid", "q3", "person:owner", &[]));
        finish(env, "kid");
        env.ok(&["session", "cleanup", "kid", "--force"]);
    });
    gone(&copy, "other");
    let copy_open = open.unwrap();

    // A run in `worker`'s directory that nobody finished.
    let run = Env::new();
    let (run_first, _) = reopened_beside(&run, |env| {
        let template = env.root.join("work.md");
        let init = ["init", "runner", "--template", template.to_str().unwrap()];
        at(env, "worker", &init);
    });
    gone(&run, "other");

    assert_eq!(needed(&own, "worker"), kept(&own_open));
    assert_eq!(needed(&copy, "worker"), kept(&copy_open));
    let line = "needed: session runner has an unfinished run; release it with koto cancel runner";
    assert_eq!(needed(&run, "worker"), (1, line.to_string()));

    own.person(&own_open, "lead");
    dismiss(&copy, &copy_open, "worker");
    at(&run, "worker", &["cancel", "runner"]);
    assert_eq!(needed(&own, "worker"), unchecked_answer_to(&own_first));
    assert_eq!(needed(&copy, "worker"), unchecked_answer_to(&copy_first));
    assert_eq!(needed(&run, "worker"), unchecked_answer_to(&run_first));
}

/// `other` is nowhere here, and no other answer to its question is.
#[test]
fn a_question_not_here_with_no_later_answer_keeps_nothing() {
    let env = Env::new();
    let q = settled_on_an_answer_since_replaced(&env);
    std::fs::remove_dir_all(later_answer(&env).parent().unwrap()).unwrap();
    assert_released(&env, &q);
    gone(&env, "other");
    assert_released(&env, &q);
}

/// The answer for a directory whose question, read as closed, had a signed
/// answer to `asked` passed over.
fn unchecked_answer_to(asked: &Q) -> (i32, String) {
    let line = format!(
        "can't decide: question {} isn't here, so whether a signed answer to it counts isn't known",
        asked.identity()
    );
    (2, line)
}

/// The same for a directory whose session holds a copy of such a question.
fn unchecked_answer_behind_a_copy(asked: &Q) -> (i32, String) {
    let line = format!(
        "can't decide: question {} isn't here under its own session's name, so whether a signed \
         answer to it counts isn't known",
        asked.identity()
    );
    (2, line)
}

/// `worker`'s question is settled on two answers, each replaced since: the
/// one to `other`'s by a signed one, the other by one that `clerk`'s note
/// alone vouches for. With `other` gone the first can't be checked, and
/// damage to the note, which matters only if it counts, changes nothing.
#[test]
fn a_damaged_note_behind_an_unchecked_answer_doesnt_release_the_path() {
    let env = Env::new();
    for (session, parent) in [
        ("lead", None),
        ("worker", Some("lead")),
        ("boss", None),
        ("deputy", None),
        ("other", None),
        ("another", None),
        ("bystander", None),
        ("clerk", None),
    ] {
        start(&env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let second = env.raise("another", "q3", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let one = format!("boss:{}", env.person(&first, "boss"));
    let two = format!("deputy:{}", env.person(&second, "deputy"));
    let settled = env.settle(&q, "worker", &["--basis", &one, "--basis", &two]);
    assert_eq!(settled.code, 0, "{}", settled.all());
    env.person_with(&second, "clerk", &["--basis", &two]);
    koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
    env.person_with(&first, "bystander", &["--basis", &one]);
    finish(&env, "worker");
    assert_kept(&env, &q);
    gone(&env, "other");
    assert_eq!(needed(&env, "worker"), unchecked_answer_to(&first));
    cut(&env.sessions().join("clerk/koto-verified-here"));
    assert_eq!(needed(&env, "worker"), unchecked_answer_to(&first));
}

/// Two signed answers whose questions are both gone. The one to `another`'s,
/// which the settle rests on, didn't match its question while that was here.
#[test]
fn two_signed_answers_to_questions_not_here_leave_the_question_undecided() {
    let env = Env::new();
    for (session, parent) in [
        ("lead", None),
        ("worker", Some("lead")),
        ("boss", None),
        ("deputy", None),
        ("other", None),
        ("another", None),
        ("bystander", None),
    ] {
        start(&env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let second = env.raise("another", "q3", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let one = format!("boss:{}", env.person(&first, "boss"));
    koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
    let two = format!("deputy:{}", env.person(&second, "deputy"));
    let settled = env.settle(&q, "worker", &["--basis", &one, "--basis", &two]);
    assert_eq!(settled.code, 0, "{}", settled.all());
    env.person_with(&first, "bystander", &["--basis", &one]);
    finish(&env, "worker");
    assert_released(&env, &q);

    let stored = env.sessions().join("another/ctx/koto/decisions");
    let stored = stored.join(&second.id);
    let mut body: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&stored).unwrap()).unwrap();
    assert!(body["subject"]["packet"].is_string(), "{body}");
    body["subject"]["packet"] = "0".repeat(64).into();
    std::fs::write(&stored, body.to_string()).unwrap();
    assert_kept(&env, &q);
    gone(&env, "other");
    gone(&env, "another");
    let got = needed(&env, "worker");
    let want = [&first, &second].map(unchecked_answer_to);
    assert!(want.contains(&got), "{got:?}");
}

/// What the rule costs, on purpose: any signed answer passed over leaves the
/// question undecided, also when the owner has since answered it directly
/// and nothing about the other answer could open it. It isn't worked out
/// whether that answer would matter, so the directory can stay longer than
/// it has to.
#[test]
fn an_unchecked_answer_leaves_a_question_answered_directly_undecided_too() {
    let env = Env::new();
    for (session, parent) in [
        ("boss", None),
        ("lead", None),
        ("worker", Some("lead")),
        ("other", None),
    ] {
        start(&env, session, parent);
    }
    koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    finish(&env, "worker");
    finish(&env, "other");
    assert_released(&env, &q);
    env.cleanup("other");
    assert_kept(&env, &q);
    env.person(&q, "lead");
    assert!(!history_open(&env, &q));
    assert_eq!(needed(&env, "worker"), unchecked_answer_to(&first));
}

/// `boss`, under `top`, holds the only copy of removed `worker`'s question,
/// which rests on a person's answer to `other`'s that `boss` holds too.
/// `signed` replaces that answer with a signed one. Gives `other`'s question
/// and `worker`'s.
fn copy_settled_on_an_answer(env: &Env, signed: bool) -> (Q, Q) {
    for (session, parent) in [
        ("top", None),
        ("boss", Some("top")),
        ("worker", Some("boss")),
        ("other", None),
    ] {
        start(env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    if signed {
        koto::decisions::attest::create_key(&env.root.join("home")).unwrap();
        env.person_with(&first, "boss", &["--basis", &basis]);
    }
    finish(env, "worker");
    finish(env, "other");
    env.ok(&["session", "cleanup", "worker", "--force"]);
    // Carries what it holds up to `top`.
    finish(env, "boss");
    (first, q)
}

/// The later answer opens the copied question while `other` is here. For a
/// copy, `other`'s question is looked for only in the session that asked it,
/// so it's missed whether `other` was cleaned up, is gone, or is held under
/// another name.
#[test]
fn an_unchecked_answer_leaves_a_copied_question_undecided() {
    let stores = ["cleaned up", "gone", "under another name"].map(|how| {
        let env = Env::new();
        let (first, q) = copy_settled_on_an_answer(&env, true);
        (how, env, first, q)
    });
    // Step by step for all stores, so their logs age together: see `trusted_index`.
    for (how, env, _, q) in &stores {
        let (code, text) = needed(env, "boss");
        assert_eq!(code, 1, "{how}: {text}");
        assert!(text.contains(&q.identity()), "{how}: {text}");
        match *how {
            "cleaned up" => env.cleanup("other"),
            "gone" => gone(env, "other"),
            _ => {
                hold_as(env, "other", "other-b");
                gone(env, "other");
            }
        }
    }
    for (how, env, first, _) in &stores {
        let want = unchecked_answer_behind_a_copy(first);
        assert_eq!(needed(env, "boss"), want, "{how}");
    }
}

/// Nothing replaced the answer the copied question rests on, so the copy
/// keeps nothing, with `other` here or cleaned up.
#[test]
fn a_copied_question_settled_on_an_answer_that_stands_keeps_nothing() {
    let env = Env::new();
    copy_settled_on_an_answer(&env, false);
    assert_eq!(needed(&env, "boss"), not_needed());
    env.cleanup("other");
    assert_eq!(needed(&env, "boss"), not_needed());
}

fn dismiss(env: &Env, q: &Q, holder: &str) {
    let to = ["--in", holder, "--by", "session"];
    let why = ["--disposition", "obsolete", "--reason", "gone stale"];
    env.ok(&[&["decisions", "dismiss", &q.identity()][..], &to, &why].concat());
}

/// A dismissal ends the copied question whatever was answered, so an answer
/// that can't be checked no longer matters: the holder's own dismissal, and
/// one by the session responsible for the holder.
#[test]
fn a_dismissed_copy_keeps_nothing_for_an_unchecked_answer() {
    let env = Env::new();
    let (first, q) = copy_settled_on_an_answer(&env, true);
    env.cleanup("other");
    let undecided = unchecked_answer_behind_a_copy(&first);
    assert_eq!(needed(&env, "boss"), undecided);
    dismiss(&env, &q, "boss");
    assert_eq!(needed(&env, "boss"), not_needed());

    // The same dismissal, as `top`'s alone.
    let in_boss = env.aimed("boss", &q, "").read_dir().unwrap();
    let in_boss: Vec<PathBuf> = in_boss
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().is_some_and(|n| n.len() == ID.len()))
        .collect();
    assert_eq!(in_boss.len(), 1, "{in_boss:?}");
    let id = in_boss[0].file_name().unwrap().to_str().unwrap();
    let from = env.stored("boss", &q, id);
    std::fs::remove_file(&in_boss[0]).unwrap();
    assert_eq!(needed(&env, "boss"), undecided);
    env.plant("top", &q, id, &record(&env, &from, "top", &q, id));
    assert_eq!(needed(&env, "boss"), not_needed());
}

/// [`copy_settled_on_an_answer`] with the copy in the bucket alone, the
/// stand-in of `tests/support/fake_s3.rs`, and every session in one
/// workspace.
fn copy_in_the_bucket(env: &Env, s3: &fake_s3::FakeS3, signed: bool) -> (Q, Q) {
    let config = format!(
        "[session]\nbackend = \"cloud\"\n\n[session.cloud]\nendpoint = \"{}\"\n\
         bucket = \"{}\"\nregion = \"us-east-1\"\npath_style = true\n\
         access_key = \"test-access-key\"\nsecret_key = \"test-secret-key\"\n",
        s3.endpoint(),
        s3.bucket()
    );
    std::fs::write(env.root.join("home/.koto/config.toml"), config).unwrap();
    env.init("boss", &[]);
    env.init("worker", &["--dispatched-by", "boss"]);
    env.init("other", &[]);
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    if signed {
        koto::decisions::attest::create_key(&env.root.join("home/.koto")).unwrap();
        env.person_with(&first, "boss", &["--basis", &basis]);
    }
    for session in ["worker", "other"] {
        let go = r#"{"go": "go"}"#;
        env.ok(&["next", session, "--with-data", go, "--no-cleanup"]);
    }
    env.ok(&["session", "cleanup", "worker", "--force"]);
    let go = r#"{"go": "go"}"#;
    env.ok(&["next", "boss", "--with-data", go, "--no-cleanup"]);
    let here = env.sessions().join("boss/ctx/koto/children");
    if here.exists() {
        std::fs::remove_dir_all(here).unwrap();
    }
    let copied = |k: &String| k.contains("/boss/ctx/koto/children/");
    assert!(s3.keys().iter().any(copied), "{:?}", s3.keys());
    (first, q)
}

/// Whether the one workspace of [`copy_in_the_bucket`] is needed, the same
/// from an index and from a scan.
fn workspace_needed(env: &Env) -> (i32, String) {
    trusted_index::build(env, &[FSTYPE, ("KOTO_SESSION_BACKEND", "local")], &[]);
    let ws = env.root.join("ws");
    let [indexed, scanned] = [false, true].map(|scan| {
        if scan {
            std::fs::remove_file(index(env)).unwrap();
        }
        let out = env.run_env(&[FSTYPE], &["session", "needed", ws.to_str().unwrap()]);
        assert_eq!(out.stderr.contains("full scan"), scan, "{}", out.all());
        (out.code, line(&out))
    });
    assert_eq!(indexed, scanned, "the index and the scan disagree");
    indexed
}

/// `other` is gone here and in the bucket.
fn gone_everywhere(env: &Env, s3: &fake_s3::FakeS3) {
    gone(env, "other");
    for key in s3.keys().iter().filter(|k| k.contains("/other/")) {
        s3.remove(key);
    }
}

#[test]
fn an_unchecked_answer_leaves_a_question_copied_to_the_bucket_undecided() {
    let env = Env::cloud_copy();
    let s3 = fake_s3::FakeS3::start("koto-needed-copies");
    let (first, q) = copy_in_the_bucket(&env, &s3, true);
    let (code, text) = workspace_needed(&env);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
    gone_everywhere(&env, &s3);
    let undecided = unchecked_answer_behind_a_copy(&first);
    assert_eq!(workspace_needed(&env), undecided);
    dismiss(&env, &q, "boss");
    assert_eq!(workspace_needed(&env), not_needed());
}

#[test]
fn a_question_copied_to_the_bucket_settled_on_an_answer_that_stands_keeps_nothing() {
    let env = Env::cloud_copy();
    let s3 = fake_s3::FakeS3::start("koto-needed-copies");
    copy_in_the_bucket(&env, &s3, false);
    assert_eq!(workspace_needed(&env), not_needed());
    gone_everywhere(&env, &s3);
    assert_eq!(workspace_needed(&env), not_needed());
}

/// `worker`'s question is settled on the answer `clerk` holds. Gives the
/// question and that answer's id.
fn settled_on_clerks_answer(env: &Env) -> (Q, String) {
    for (session, parent) in [
        ("lead", None),
        ("worker", Some("lead")),
        ("other", None),
        ("clerk", None),
    ] {
        start(env, session, parent);
    }
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let answer = env.person(&first, "clerk");
    env.settle_ok(&q, "worker", &format!("clerk:{answer}"));
    finish(env, "worker");
    assert_released(env, &q);
    (q, answer)
}

/// A settle cites an answer by its session's name alone. With no session of
/// that name the answer doesn't read back, whoever holds a copy, and the
/// question is open.
#[test]
fn an_answer_cited_under_a_name_no_session_has_keeps_the_path() {
    let env = Env::new();
    let (q, _) = settled_on_clerks_answer(&env);
    hold_as(&env, "clerk", "clerk-b");
    let kept = env.root.join("clerk-aside");
    std::fs::rename(env.sessions().join("clerk"), &kept).unwrap();
    assert_kept(&env, &q);
    std::fs::rename(&kept, env.sessions().join("clerk")).unwrap();
    hold_as(&env, "clerk", "clerk-c");
    gone(&env, "clerk");
    assert_kept(&env, &q);
}

/// Another session has the cited name now, and its answer has the cited id.
#[test]
fn an_answer_of_a_later_session_of_the_cited_name_isnt_the_one_cited() {
    let env = Env::new();
    let (q, answer) = settled_on_clerks_answer(&env);
    gone(&env, "clerk");
    start(&env, "clerk", None);
    let another = env.raise("other", "q3", "person:owner", &["label=same"]);
    assert_eq!(env.person(&another, "clerk"), answer, "the ids differ");
    assert_kept(&env, &q);
}

/// `other` held under another name through koto's own import, with the
/// in-process stand-in of `tests/support/fake_s3.rs` for a bucket. Every
/// session is anchored in the one workspace the import reads from, and
/// `needed` reads this host's copies alone, from an index and from a scan.
#[test]
fn a_signed_answer_to_a_session_imported_under_another_name_keeps_the_path() {
    let env = Env::cloud_copy();
    let s3 = fake_s3::FakeS3::start("koto-needed-import");
    let config = format!(
        "[session]\nbackend = \"cloud\"\n\n[session.cloud]\nendpoint = \"{}\"\n\
         bucket = \"koto-needed-import\"\nregion = \"us-east-1\"\npath_style = true\n\
         access_key = \"test-access-key\"\nsecret_key = \"test-secret-key\"\n",
        s3.endpoint()
    );
    std::fs::write(env.root.join("home/.koto/config.toml"), config).unwrap();
    env.init("boss", &[]);
    env.init("lead", &["--dispatched-by", "boss"]);
    env.init("worker", &["--dispatched-by", "lead"]);
    env.init("other", &[]);
    env.init("bystander", &[]);
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    koto::decisions::attest::create_key(&env.root.join("home/.koto")).unwrap();
    env.person_with(&first, "bystander", &["--basis", &basis]);
    env.forget_verified("bystander");

    let from = env.root.join("ws");
    let elsewhere = env.root.join("ws-b");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let from = from.to_str().unwrap();
    let import = [
        "session", "import", "other", "--from", from, "--as", "other-b",
    ];
    let out = env.command(&[], &import).current_dir(&elsewhere).output();
    let out = out.unwrap();
    assert!(out.status.success(), "{out:?}");
    if env.sessions().join("other").exists() {
        gone(&env, "other");
    }
    for session in ["worker", "lead", "boss", "bystander"] {
        let go = r#"{"go": "go"}"#;
        env.ok(&["next", session, "--with-data", go, "--no-cleanup"]);
    }

    let local = ("KOTO_SESSION_BACKEND", "local");
    trusted_index::build(&env, &[FSTYPE, local], &[]);
    let kept = format!("undecided question {}", q.identity());
    for scan in [false, true] {
        if scan {
            std::fs::remove_file(index(&env)).unwrap();
        }
        let out = env.run_env(&[FSTYPE, local], &["session", "needed", from]);
        assert_eq!(out.stderr.contains("full scan"), scan, "{}", out.all());
        assert_eq!(out.code, 1, "{}", out.all());
        assert!(line(&out).contains(&kept), "{}", out.all());
    }
}
