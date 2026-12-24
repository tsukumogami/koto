//! Integration tests for `koto session needed` and a question that was
//! passed up: the answer counts wherever along the chain it was recorded,
//! unless its session had been superseded by then, and a question nobody
//! answered still keeps the path (koto#1185).
//!
//! `worker` asks `manager`, which `director` dispatched, while `lead` owns
//! `worker`: the owner is read early, so a session both asked and owning
//! would hide the fault. Each is anchored in a directory of its own, so
//! asking about one puts only that session under the path, and a session
//! that continues it. Every verdict is read twice, from a trusted path
//! index and from a full scan, and the two must agree; only the test that
//! counts reads asks the index alone. A person's answer is recorded from the accepted fixture
//! under `tests/fixtures/prompt/`, never from a live prompt.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;
#[path = "support/question_env.rs"]
mod question_env;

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
    let out = env
        .command(&[], args)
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
    std::fs::create_dir_all(dir(env, session)).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", session, "--template", template.to_str().unwrap()];
    if let Some(p) = parent {
        args.extend_from_slice(&["--dispatched-by", p]);
    }
    at(env, session, &args);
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
    let mut all = vec![FSTYPE];
    all.extend_from_slice(envs);
    let path = dir(env, session);
    env.run_env(&all, &["session", "needed", path.to_str().unwrap()])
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

/// Build an index `needed` trusts for the store as it is now.
fn build_index(env: &Env) {
    // A witness is written only for a log whose ctime is 2 seconds old.
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let out = env.run_env(&[FSTYPE], &["session", "path-index", "rebuild"]);
    assert_eq!(out.code, 0, "{}", out.all());
}

/// Whether `session`'s directory is needed: the exit code and line, the
/// same from a trusted path index and from a full scan.
fn needed(env: &Env, session: &str) -> (i32, String) {
    build_index(env);
    let indexed = ask(env, session, &[]);
    assert!(
        !indexed.stderr.contains("full scan"),
        "the index wasn't trusted: {}",
        indexed.stderr
    );
    std::fs::remove_file(index(env)).unwrap();
    let scanned = ask(env, session, &[]);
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
/// it asked: each pass-up is found only once the session before it is read.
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

/// A pass-up that leads back to a session already read ends there, with the
/// question still open. koto refuses to record one, and doesn't count one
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

/// Following the pass-ups reads each session of the chain once, and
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
