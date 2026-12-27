//! Integration tests for `koto session needed` and the directory of a
//! session that an open question of some other session waits on (koto#1215):
//! one the question was passed on to, whoever dispatched the session that
//! raised it, and one that a session whose decisions can't be read may have
//! asked.
//!
//! Each session is anchored in a directory of its own, so asking about one
//! puts only that session under the path. Every verdict is read twice, from
//! a trusted path index and from a full scan, and the two must agree; only
//! the tests that count reads or take rows out of the index ask it alone.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/mode_guard.rs"]
mod mode_guard;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;
#[path = "support/question_env.rs"]
mod question_env;
#[path = "support/trusted_index.rs"]
mod trusted_index;

use std::path::{Path, PathBuf};

use mode_guard::ModeGuard;
use question_env::{Env, Out, Q};
use serde_json::Value;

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
    if let Some(parent) = parent {
        args.extend_from_slice(&["--dispatched-by", parent]);
    }
    at(env, session, &args);
}

fn finish(env: &Env, session: &str) {
    finish_in(env, session, session);
}

/// Finish `session`, which is anchored in the directory of `place`.
fn finish_in(env: &Env, session: &str, place: &str) {
    let go = r#"{"go": "go"}"#;
    at(
        env,
        place,
        &["next", session, "--with-data", go, "--no-cleanup"],
    );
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

/// Build an index that vouches for every session of the store as it is now
/// but those in `logless`, whose logs the test took away.
fn build_index(env: &Env, logless: &[&str]) {
    trusted_index::build(env, &[FSTYPE], logless);
}

/// Whether `session`'s directory is needed: the exit code and line, the
/// same from a trusted path index and from a full scan.
fn needed(env: &Env, session: &str) -> (i32, String) {
    needed_without_logs(env, session, &[])
}

/// [`needed`] in a store where the sessions in `logless` have no log.
fn needed_without_logs(env: &Env, session: &str, logless: &[&str]) -> (i32, String) {
    build_index(env, logless);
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

fn assert_not_needed(env: &Env, session: &str) {
    assert_not_needed_without_logs(env, session, &[]);
}

fn assert_not_needed_without_logs(env: &Env, session: &str, logless: &[&str]) {
    let answer = needed_without_logs(env, session, logless);
    assert_eq!(answer, (0, "not needed".to_string()));
}

/// `session`'s directory is needed for `q`, which waits on it.
fn assert_needed(env: &Env, session: &str, q: &Q) {
    assert_needed_without_logs(env, session, q, &[]);
}

fn assert_needed_without_logs(env: &Env, session: &str, q: &Q, logless: &[&str]) {
    let (code, text) = needed_without_logs(env, session, logless);
    assert_eq!(code, 1, "{text}");
    let want = format!(
        "needed: session {session} has undecided question {}",
        q.identity()
    );
    assert!(text.starts_with(&want), "{text}");
}

/// Nothing is decided about `session`'s directory, and the line says so
/// starting with `why`.
fn assert_undecided(env: &Env, session: &str, why: &str) {
    assert_undecided_without_logs(env, session, why, &[]);
}

fn assert_undecided_without_logs(env: &Env, session: &str, why: &str, logless: &[&str]) {
    let (code, text) = needed_without_logs(env, session, logless);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.starts_with(&format!("can't decide: {why}")),
        "{text}, not {why}"
    );
    assert!(text.len() <= 200, "{text}");
}

/// What the line says of a session whose decision areas can't be listed.
fn unlisted(session: &str) -> String {
    format!("session {session}'s decisions can't be read; make its ctx/koto readable")
}

/// Lock `path` until the guard drops, or `None` for a user the mode doesn't
/// stop (root), who has nothing to test.
fn lock(path: PathBuf) -> Option<ModeGuard> {
    let locked = ModeGuard::set(&path, 0o000);
    std::fs::read_dir(&path).is_err().then_some(locked)
}

/// `session`'s own decision area.
fn own(env: &Env, session: &str) -> PathBuf {
    env.sessions().join(session).join("ctx/koto/decisions")
}

/// An empty folder in `holder` for records about the decisions of the
/// session with id `target`.
fn aimed_folder(env: &Env, holder: &str, target: &str) -> PathBuf {
    let folder = env
        .sessions()
        .join(holder)
        .join("ctx/koto/aimed")
        .join(target);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn session_id(env: &Env, session: &str) -> String {
    let log = env
        .sessions()
        .join(format!("{session}/koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(log).unwrap();
    let header: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    header["session_id"].as_str().unwrap().to_string()
}

fn body(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Put `body` where the record `path` is.
fn put(path: &Path, body: &Value) {
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, serde_json::to_vec(body).unwrap()).unwrap();
}

/// `asker` and `target`, with nothing between them, and `other`. `target`
/// is finished, so only a question keeps its directory.
fn strangers() -> Env {
    let env = Env::new();
    for s in ["asker", "other", "target"] {
        start(&env, s, None);
    }
    finish(&env, "target");
    env
}

// A session whose decisions can't be read may have asked anybody.

#[test]
fn an_unreadable_raiser_leaves_the_session_it_asked_undecided() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    assert_needed(&env, "target", &q);
    let Some(locked) = lock(own(&env, "asker")) else {
        return;
    };
    assert_undecided(&env, "target", &unlisted("asker"));
    drop(locked);
    env.say_ok(&q, "target", "yes");
    assert_not_needed(&env, "target");
}

/// Nothing readable says who a session asked, so it counts for a directory
/// it never asked about too, but not for one with no session under it.
#[test]
fn an_unreadable_raiser_counts_wherever_a_session_is() {
    let env = strangers();
    env.raise("asker", "q1", "session:other", &[]);
    assert_not_needed(&env, "target");
    std::fs::create_dir_all(dir(&env, "nobody")).unwrap();
    let Some(_locked) = lock(own(&env, "asker")) else {
        return;
    };
    assert_undecided(&env, "target", &unlisted("asker"));
    assert_not_needed(&env, "nobody");
}

/// What keeps a path is still said while another session can't be read.
#[test]
fn an_unreadable_raiser_never_hides_what_keeps_the_path() {
    let env = strangers();
    env.raise("asker", "q1", "session:target", &[]);
    let q = env.raise("other", "q2", "session:target", &[]);
    let Some(_locked) = lock(own(&env, "asker")) else {
        return;
    };
    assert_needed(&env, "target", &q);
}

/// Every record that could name the target counts, damaged or of a kind only
/// a newer koto knows; one that says it names somebody else doesn't.
#[test]
fn a_refused_record_counts_for_whom_it_may_name() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    let path = own(&env, "asker").join(&q.id);
    let sound = body(&path);
    let refused = format!("session asker's decision {} can't be read", q.id);
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut b = sound.clone();
        change(&mut b);
        put(&path, &b);
    };
    let no_time = |b: &mut Value| {
        b.as_object_mut().unwrap().remove("time");
    };

    changed(&|b| no_time(b));
    assert_undecided(&env, "target", &refused);
    changed(&|b| {
        no_time(b);
        b["subject"]["recipient"] = "session:other".into();
    });
    assert_not_needed(&env, "target");
    // Who it asks isn't there to read.
    changed(&|b| {
        b["subject"].as_object_mut().unwrap().remove("recipient");
        no_time(b);
    });
    assert_undecided(&env, "target", &refused);
    // In another format version the field may mean something else.
    changed(&|b| {
        b["v"] = 2.into();
        b["subject"]["recipient"] = "session:other".into();
    });
    assert_undecided(&env, "target", &refused);
    // A kind only a newer koto knows.
    changed(&|b| b["kind"] = "later-kind".into());
    assert_undecided(&env, "target", &refused);
    changed(&|b| {
        b["kind"] = "later-kind".into();
        b["subject"].as_object_mut().unwrap().remove("recipient");
    });
    assert_not_needed(&env, "target");
    // Bytes that say nothing.
    std::fs::write(&path, b"{\"v\": 1, \"id\"").unwrap();
    assert_undecided(&env, "target", &refused);
    // A file that isn't named as a record is.
    put(&path, &sound);
    start(&env, "bystander", None);
    finish(&env, "bystander");
    assert_not_needed(&env, "bystander");
    std::fs::write(path.with_file_name("notes.txt"), b"x").unwrap();
    let (code, text) = needed(&env, "bystander");
    assert_eq!(code, 2, "{text}");
    assert!(
        text.starts_with("can't decide: session asker holds a file "),
        "{text}"
    );
    assert!(text.contains("'notes.txt'"), "{text}");
}

/// One folder of records about `asker`'s decisions can't be listed. It can
/// hold a pass-up to anybody.
#[test]
fn an_unreadable_folder_may_hide_a_pass_up() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:other", &[]);
    let folder = aimed_folder(&env, "other", &q.session_id);
    assert_not_needed(&env, "target");
    let Some(_locked) = lock(folder) else {
        return;
    };
    assert_undecided(&env, "target", &unlisted("other"));
}

/// The same folder once `asker` withdrew its only question. A reversal of
/// that withdrawal would be filed there.
#[test]
fn an_unreadable_folder_may_hide_a_reversal_of_a_withdrawal() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.withdraw(&q, "asker", "no longer needed");
    let folder = aimed_folder(&env, "other", &q.session_id);
    assert_not_needed(&env, "target");
    let Some(_locked) = lock(folder) else {
        return;
    };
    assert_undecided(&env, "target", &unlisted("other"));
}

/// The folder is about `target`, which asked nothing itself but answered
/// `asker`'s question. A reversal of that answer would be filed there.
#[test]
fn an_unreadable_folder_may_hide_a_reversal_of_an_answer() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.say_ok(&q, "target", "yes");
    let folder = aimed_folder(&env, "other", &session_id(&env, "target"));
    assert_not_needed(&env, "target");
    let Some(_locked) = lock(folder) else {
        return;
    };
    assert_undecided(&env, "target", &unlisted("other"));
}

/// A replaced session's decisions are read in its successor, so the sealed
/// one holds nothing up while the successor holds them. What the successor
/// lacks, or can't be read for, is read in the sealed one.
#[test]
fn a_replaced_raiser_is_read_in_its_successor() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    // koto replaces no session with an open question.
    let answer = env.say_ok(&q, "target", "yes");
    env.ok(&["session", "replace", "asker"]);
    assert_not_needed(&env, "target");
    std::fs::remove_file(env.aimed("target", &q, &answer)).unwrap();
    assert_needed(&env, "target", &q);
    {
        let Some(_locked) = lock(own(&env, "asker")) else {
            return;
        };
        assert_needed(&env, "target", &q);
    }
    // The successor lost the question, and then is gone altogether.
    std::fs::remove_file(own(&env, "asker").join(&q.id)).unwrap();
    assert_needed(&env, "target", &q);
    std::fs::remove_dir_all(env.sessions().join("asker")).unwrap();
    assert_needed(&env, "target", &q);
}

/// A successor under the path that lacks its own question, which the
/// replaced session still holds. It asked somebody outside the path, whose
/// answer is gone, so the question is open.
#[test]
fn a_successor_without_its_own_question_counts() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.say_ok(&q, "target", "yes");
    // The successor is anchored where the replace is run.
    std::fs::create_dir_all(dir(&env, "next")).unwrap();
    at(&env, "next", &["session", "replace", "asker"]);
    finish_in(&env, "asker", "next");
    assert_not_needed(&env, "next");
    std::fs::remove_dir_all(env.sessions().join("target")).unwrap();
    let (code, text) = needed(&env, "next");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
    std::fs::remove_file(own(&env, "asker").join(&q.id)).unwrap();
    let (code, text) = needed(&env, "next");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
}

/// The same for a run that goes on from the successor: what an earlier member
/// of the run asked keeps the later one's directory.
#[test]
fn a_run_whose_replaced_member_lacks_its_question_counts() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.say_ok(&q, "target", "yes");
    env.ok(&["session", "replace", "asker"]);
    std::fs::create_dir_all(dir(&env, "later")).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", "later", "--template", template.to_str().unwrap()];
    args.extend_from_slice(&["--continues", "asker", "--supersede"]);
    at(&env, "later", &args);
    finish(&env, "later");
    assert_not_needed(&env, "later");
    std::fs::remove_dir_all(env.sessions().join("target")).unwrap();
    std::fs::remove_file(own(&env, "asker").join(&q.id)).unwrap();
    let (code, text) = needed(&env, "later");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&q.identity()), "{text}");
}

/// The replaced session's question is closed by what was recorded since,
/// though its successor lacks the question: an answer in the session it
/// asked, or a withdrawal only the successor holds.
#[test]
fn a_question_closed_since_the_replace_isnt_open_for_ever() {
    let stores = [false, true].map(|withdrawn| {
        let env = strangers();
        let q = env.raise("asker", "q1", "session:target", &[]);
        let closing = if withdrawn {
            env.withdraw(&q, "asker", "no longer needed")
        } else {
            env.say_ok(&q, "target", "yes")
        };
        std::fs::create_dir_all(dir(&env, "next")).unwrap();
        at(&env, "next", &["session", "replace", "asker"]);
        finish_in(&env, "asker", "next");
        (withdrawn, env, q, closing)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (withdrawn, env, q, closing) in &stores {
        // The file of the record that closes the question, in `holder`.
        let file = |holder: &str| {
            let aimed = env.aimed(holder, q, closing);
            if aimed.is_file() {
                aimed
            } else {
                own(env, holder).join(closing)
            }
        };
        if *withdrawn {
            std::fs::remove_file(file("asker_r1")).unwrap();
        }
        std::fs::remove_file(own(env, "asker").join(&q.id)).unwrap();
        assert_not_needed(env, "target");
        assert_not_needed(env, "next");
        let holder = if *withdrawn { "asker" } else { "target" };
        std::fs::remove_file(file(holder)).unwrap();
        assert_needed(env, "target", q);
    }
}

/// Only the replaced session still holds a record that a newer koto may take
/// for one that opens the question again: of a later kind, or with a later
/// outcome of a kind this koto knows.
#[test]
fn a_successor_without_a_record_of_a_later_kind_counts() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    let answer = env.say_ok(&q, "target", "yes");
    env.ok(&["session", "replace", "other"]);
    assert_not_needed(&env, "target");
    let mut b = body(&env.aimed("target", &q, &answer));
    b["id"] = "000000000005".into();
    b["session"]["name"] = "other".into();
    b["session"]["id"] = session_id(&env, "other_r1").into();
    let path = aimed_folder(&env, "other_r1", &q.session_id).join("000000000005");
    for (kind, outcome) in [("later-kind", "reopened"), ("moot", "later-outcome")] {
        b["kind"] = kind.into();
        b["outcome"] = outcome.into();
        std::fs::write(&path, serde_json::to_vec(&b).unwrap()).unwrap();
        let line = format!(
            "decision 000000000005 in session other_r1 on question {} ",
            q.identity()
        );
        assert_undecided(&env, "target", &line);
    }
}

/// The usual end of a replaced session: its successor finishes and is
/// removed, and the sealed one is left for a week. Here it was replaced
/// twice. It asked `other`, withdrew that, and asked `target`, which
/// answered, so it holds up neither of them nor anybody else.
#[test]
fn a_replaced_raiser_left_behind_is_read_itself() {
    let env = strangers();
    start(&env, "bystander", None);
    finish(&env, "other");
    finish(&env, "bystander");
    let first = env.raise("asker", "q0", "session:other", &[]);
    env.withdraw(&first, "asker", "no longer needed");
    env.ok(&["session", "replace", "asker"]);
    let q = env.raise("asker", "q1", "session:target", &[]);
    let answer = env.say_ok(&q, "target", "yes");
    env.ok(&["session", "replace", "asker"]);
    std::fs::remove_dir_all(env.sessions().join("asker")).unwrap();
    assert!(env.sessions().join("asker_r2").is_dir());
    for s in ["target", "other", "bystander"] {
        assert_not_needed(&env, s);
    }
    std::fs::remove_file(env.aimed("target", &q, &answer)).unwrap();
    assert_needed(&env, "target", &q);
    assert_not_needed(&env, "other");
}

/// A record of the sealed session that can't be read counts for whom it may
/// name, and one that says nothing for everybody.
#[test]
fn a_damaged_record_of_a_replaced_raiser_left_behind_counts() {
    let env = strangers();
    finish(&env, "other");
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.say_ok(&q, "target", "yes");
    env.ok(&["session", "replace", "asker"]);
    std::fs::remove_dir_all(env.sessions().join("asker")).unwrap();
    let path = own(&env, "asker_r1").join(&q.id);
    let mut b = body(&path);
    b.as_object_mut().unwrap().remove("time");
    put(&path, &b);
    let refused = format!("session asker_r1's decision {} can't be read", q.id);
    assert_undecided(&env, "target", &refused);
    assert_not_needed(&env, "other");
    std::fs::write(&path, b"{").unwrap();
    assert_undecided(&env, "target", &refused);
    assert_undecided(&env, "other", &refused);
}

/// `ctx`, or `koto` in it, is a link to nothing, so what `asker` recorded is
/// out of reach rather than absent. A link to a folder that is there reads
/// as before: koto follows `ctx`, and takes no link for `koto`.
#[test]
fn a_link_to_nothing_hides_what_a_session_asked() {
    let stores = ["ctx", "ctx/koto"].map(|part| {
        let env = strangers();
        let q = env.raise("asker", "q1", "session:target", &[]);
        (part, env, q)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (part, env, q) in &stores {
        assert_needed(env, "target", q);
        let at = env.sessions().join("asker").join(part);
        let away = env.root.join("away");
        std::fs::rename(&at, &away).unwrap();
        std::os::unix::fs::symlink(&away, &at).unwrap();
        if *part == "ctx" {
            assert_needed(env, "target", q);
        } else {
            assert_undecided(env, "target", &unlisted("asker"));
        }
        std::fs::rename(&away, env.root.join("gone")).unwrap();
        assert_undecided(env, "target", &unlisted("asker"));
    }
}

/// `target` itself has such a link. It may have asked something too.
#[test]
fn a_link_to_nothing_under_the_path_counts() {
    let env = strangers();
    assert_not_needed(&env, "target");
    let ctx = env.sessions().join("target/ctx");
    if ctx.exists() {
        std::fs::remove_dir_all(&ctx).unwrap();
    }
    std::os::unix::fs::symlink(env.root.join("nowhere"), &ctx).unwrap();
    assert_undecided(&env, "target", &unlisted("target"));
}

/// `ctx/koto` is a link to a folder that is there but holds no records, as
/// an unmounted disk leaves one. Nothing else tells whether the session
/// asked, so one that did and one that didn't count alike.
#[test]
fn a_link_to_an_empty_folder_counts_whoever_asked() {
    let stores = ["asker", "other"].map(|linked| {
        let env = strangers();
        if linked == "asker" {
            env.raise("asker", "q1", "session:target", &[]);
        }
        (linked, env)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (linked, env) in &stores {
        if *linked == "other" {
            assert_not_needed(env, "target");
        }
        let at = env.sessions().join(linked).join("ctx/koto");
        if at.exists() {
            std::fs::remove_dir_all(&at).unwrap();
        }
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        let empty = env.root.join("empty");
        std::fs::create_dir(&empty).unwrap();
        std::os::unix::fs::symlink(&empty, &at).unwrap();
        assert_undecided(env, "target", &unlisted(linked));
    }
}

/// `other` holds nothing but a stray file in `koto/packs`, which no question
/// is ever kept in.
#[test]
fn a_stray_file_in_the_packs_area_hides_no_question() {
    let env = strangers();
    let packs = env.sessions().join("other/ctx/koto/packs");
    std::fs::create_dir_all(&packs).unwrap();
    std::fs::write(packs.join("stray"), b"x").unwrap();
    assert_not_needed(&env, "target");
}

/// The line is cut at its end, so the session to look at stays whole.
#[test]
fn a_long_name_stays_whole_in_the_line() {
    let env = strangers();
    let long = "s".repeat(150);
    start(&env, &long, None);
    let q = env.raise(&long, "q1", "session:target", &[]);
    let path = own(&env, &long).join(&q.id);
    let sound = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    assert_undecided(&env, "target", &format!("session {long}'s decision "));
    std::fs::write(&path, sound).unwrap();
    let Some(_locked) = lock(own(&env, &long)) else {
        return;
    };
    assert_undecided(&env, "target", &format!("session {long}'s decisions "));
}

// A question that was passed on waits on the session it reached.

/// `worker` asked `manager`, which passed it up to `director`, with
/// `worker` dispatched by `owner`; all are finished.
fn passed_up(owner: Option<&str>) -> (Env, Q) {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "director", None);
    start(&env, "manager", Some("director"));
    start(&env, "worker", owner);
    let q = env.raise("worker", "q1", "session:manager", &[]);
    env.readdress(&q, "manager", "session:director");
    for s in ["worker", "manager", "director", "lead"] {
        finish(&env, s);
    }
    (env, q)
}

#[test]
fn passed_up_from_a_session_nobody_dispatched() {
    let (env, q) = passed_up(None);
    assert_needed(&env, "director", &q);
}

#[test]
fn passed_up_from_a_session_dispatched_elsewhere() {
    let (env, q) = passed_up(Some("lead"));
    assert_needed(&env, "director", &q);
    // An answer releases it.
    env.say_ok(&q, "director", "yes");
    assert_not_needed(&env, "director");
}

#[test]
fn passed_up_from_a_session_below_the_one_it_reached() {
    let stores = ["director", "manager"].map(|owner| (owner, passed_up(Some(owner))));
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (owner, (env, q)) in &stores {
        let (code, text) = needed(env, "director");
        assert_eq!(code, 1, "{owner}: {text}");
        assert!(text.contains(&q.identity()), "{owner}: {text}");
    }
}

#[test]
fn carried_to_a_session_that_didnt_ask_for_it() {
    let env = Env::new();
    start(&env, "lead", None);
    start(&env, "aide", Some("lead"));
    start(&env, "manager", None);
    start(&env, "worker", Some("lead"));
    let q = env.raise("worker", "q1", "session:manager", &[]);
    finish(&env, "aide");
    assert_not_needed(&env, "aide");
    let mut args = vec!["decisions", "carry", "--in", "lead", "--by", "session"];
    args.extend_from_slice(&["--to", "session:aide", "--reason", "taken over"]);
    args.extend_from_slice(&["--", "worker", &q.id]);
    env.ok(&args);
    assert_needed(&env, "aide", &q);
    env.say_ok(&q, "aide", "yes");
    assert_not_needed(&env, "aide");
}

/// The pass-up names a question that the session which raised it no longer
/// shows. Once that session is gone as well, nobody waits.
#[test]
fn passed_up_but_the_question_is_missing() {
    let (env, q) = passed_up(Some("lead"));
    std::fs::remove_file(own(&env, "worker").join(&q.id)).unwrap();
    assert_undecided(
        &env,
        "director",
        &format!("session worker has no readable question {}", q.id),
    );
    std::fs::remove_dir_all(env.sessions().join("worker")).unwrap();
    assert_not_needed(&env, "director");
}

/// A known limit: with the session that raised a question gone from this
/// machine, nothing here says whether the question is still open, and what
/// is left releases the directory. It may be open on another machine. A
/// question addressed to the session directly is lost the same way.
#[test]
fn a_raiser_that_is_gone_keeps_nothing() {
    let (passed_on, passed_on_q) = passed_up(None);
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);

    // Every store is set up by now, so their logs age together: see `trusted_index`.
    assert_needed(&passed_on, "director", &passed_on_q);
    std::fs::remove_dir_all(passed_on.sessions().join("worker")).unwrap();
    assert_not_needed(&passed_on, "director");

    assert_needed(&env, "target", &q);
    std::fs::remove_dir_all(env.sessions().join("asker")).unwrap();
    assert_not_needed(&env, "target");
}

/// The session holding the pass-up can't be read.
#[test]
fn passed_up_by_a_session_that_cant_be_read() {
    let (env, _) = passed_up(Some("lead"));
    let Some(_locked) = lock(env.sessions().join("manager/ctx/koto/aimed")) else {
        return;
    };
    assert_undecided(&env, "director", &unlisted("manager"));
}

/// `second` took `manager` over in `director`'s directory and passed the
/// question on to `director` from there, and koto refuses that pass-up.
/// Nothing else ties the question to the path.
#[test]
fn a_refused_pass_up_under_the_path_counts() {
    let env = Env::new();
    start(&env, "director", None);
    start(&env, "manager", Some("director"));
    start(&env, "worker", None);
    let q = env.raise("worker", "q1", "session:manager", &[]);
    std::os::unix::fs::symlink(dir(&env, "director"), dir(&env, "second")).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", "second", "--template", template.to_str().unwrap()];
    args.extend_from_slice(&["--continues", "manager", "--supersede"]);
    at(&env, "second", &args);
    env.readdress(&q, "second", "session:director");
    finish(&env, "director");
    finish(&env, "second");
    assert_needed(&env, "director", &q);
    let folder = env.sessions().join("second/ctx/koto/aimed");
    let folder = folder.join(&q.session_id);
    let mut files = std::fs::read_dir(folder).unwrap();
    let path = files.next().unwrap().unwrap().path();
    let sound = body(&path);
    let id = sound["id"].as_str().unwrap().to_string();
    let refused = format!("session second's decision {id} can't be read");
    let no_time = |b: &mut Value| {
        b.as_object_mut().unwrap().remove("time");
    };
    let changes: [&dyn Fn(&mut Value); 3] =
        [&no_time, &|b| b["outcome"] = "later-outcome".into(), &|b| {
            b["kind"] = "later-kind".into()
        }];
    for change in changes {
        let mut b = sound.clone();
        change(&mut b);
        put(&path, &b);
        assert_undecided(&env, "director", &refused);
        // One that names somebody else doesn't count.
        b["subject"]["recipient"] = "session:manager".into();
        put(&path, &b);
        assert_not_needed(&env, "director");
    }
}

/// All that is left of the pass-up is a copy in `keeper`, where a replace
/// puts one, and koto refuses it: the sessions that asked and passed it on
/// are gone. `keeper` is outside the path, and nothing else names `director`.
#[test]
fn a_refused_copy_of_a_pass_up_outside_the_path_counts() {
    let (env, q) = passed_up(None);
    start(&env, "keeper", None);
    let passed = env.sessions().join("manager/ctx/koto/aimed");
    let mut files = std::fs::read_dir(passed.join(&q.session_id)).unwrap();
    let mut b = body(&files.next().unwrap().unwrap().path());
    let id = b["id"].as_str().unwrap().to_string();
    let manager = session_id(&env, "manager");
    for gone in ["worker", "manager"] {
        std::fs::remove_dir_all(env.sessions().join(gone)).unwrap();
    }
    assert_not_needed(&env, "director");
    let copies = env.sessions().join("keeper/ctx/koto/copies").join(manager);
    std::fs::create_dir_all(&copies).unwrap();
    let path = copies.join(&id);
    b.as_object_mut().unwrap().remove("time");
    std::fs::write(&path, serde_json::to_vec(&b).unwrap()).unwrap();
    let refused = format!("session keeper's decision {id} can't be read");
    assert_undecided(&env, "director", &refused);
    // It names somebody else.
    b["subject"]["recipient"] = "session:lead".into();
    put(&path, &b);
    assert_not_needed(&env, "director");
}

/// `worker` lost its log, so nothing ties its records to its id, and koto
/// refuses the question itself. The pass-up can still be read.
#[test]
fn passed_up_from_a_session_with_no_log_and_a_damaged_question() {
    let (env, q) = passed_up(None);
    std::fs::remove_file(env.sessions().join("worker/koto-worker.state.jsonl")).unwrap();
    assert_needed_without_logs(&env, "director", &q, &["worker"]);
    let path = own(&env, "worker").join(&q.id);
    let mut b = body(&path);
    b.as_object_mut().unwrap().remove("time");
    put(&path, &b);
    assert_undecided_without_logs(&env, "director", &astray("worker", &q), &["worker"]);
}

/// What the line says of a session that holds `q` where koto can't take it.
fn astray(session: &str, q: &Q) -> String {
    format!("session {session} may hold decision {}, a question ", q.id)
}

/// Give the header of `session`'s log another session id.
fn give_another_id(env: &Env, session: &str) {
    let log = env
        .sessions()
        .join(format!("{session}/koto-{session}.state.jsonl"));
    let text = std::fs::read_to_string(&log).unwrap();
    let (header, rest) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    header["session_id"] = "00000000-0000-4000-8000-000000000000".into();
    std::fs::write(&log, format!("{header}\n{rest}")).unwrap();
}

/// `worker`'s log gives another id, so koto refuses the question it holds.
#[test]
fn passed_up_from_a_session_whose_log_gives_another_id() {
    let (env, q) = passed_up(None);
    assert_needed(&env, "director", &q);
    give_another_id(&env, "worker");
    assert_undecided(&env, "director", &astray("worker", &q));
    // Nothing was passed on to `lead`.
    assert_not_needed(&env, "lead");
}

/// `worker` was replaced and its successor is gone. Its log is what lets it
/// be read itself; without it, or with another id in it, the question is
/// still there to be seen.
#[test]
fn passed_up_from_a_replaced_session_with_a_damaged_log() {
    let stores = [Log::Gone, Log::AnotherId].map(|log| {
        let (env, q) = passed_up(None);
        // koto replaces no session with an open question.
        let answer = env.say_ok(&q, "director", "yes");
        env.ok(&["session", "replace", "worker"]);
        std::fs::remove_dir_all(env.sessions().join("worker")).unwrap();
        (log, env, q, answer)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (log, env, q, answer) in &stores {
        assert_not_needed(env, "director");
        std::fs::remove_file(env.aimed("director", q, answer)).unwrap();
        assert_needed(env, "director", q);
        damage(env, "worker_r1", *log);
        let logless = without_log("worker_r1", *log);
        assert_undecided_without_logs(env, "director", &astray("worker_r1", q), &logless);
        assert_not_needed_without_logs(env, "lead", &logless);
    }
}

/// `solo` has nothing to do with the question passed on to `director`, whose
/// raiser is gone. Decisions are numbered in each session, so `solo` holds
/// one of the same number, and without its log koto refuses it. It says that
/// `solo` made it, so it isn't the question. One that doesn't say who made
/// it may be.
#[test]
fn a_record_of_the_same_number_from_another_session_isnt_the_question() {
    let (env, q) = passed_up(None);
    start(&env, "solo", None);
    let judgment = ["--kind", "judgment", "--outcome", "settled"];
    let about = ["--subject", "what=x", "--by", "session"];
    let record = ["decisions", "record", "solo"];
    env.ok(&[&record[..], &judgment, &about].concat());
    env.ok(&["session", "replace", "solo"]);
    std::fs::remove_dir_all(env.sessions().join("solo")).unwrap();
    std::fs::remove_dir_all(env.sessions().join("worker")).unwrap();
    let same = own(&env, "solo_r1").join(&q.id);
    assert!(same.exists(), "not the same number");
    assert_not_needed(&env, "director");
    damage(&env, "solo_r1", Log::Gone);
    assert_not_needed_without_logs(&env, "director", &["solo_r1"]);

    // A record of that number that says who made it, copied from another
    // session, doesn't speak for the one that doesn't.
    let copies = env.sessions().join("solo_r1/ctx/koto/copies/elsewhere");
    std::fs::create_dir_all(&copies).unwrap();
    std::fs::copy(&same, copies.join(&q.id)).unwrap();
    let mut b = body(&same);
    b.as_object_mut().unwrap().remove("session");
    put(&same, &b);
    assert_undecided_without_logs(&env, "director", &astray("solo_r1", &q), &["solo_r1"]);
}

/// Seal `session` by a replace that stops before its successor is in place.
fn stopped_replace(env: &Env, session: &str) {
    let fault = [("KOTO_TEST_REPLACE_FAULT", "after-seal")];
    let out = env.run_env(&fault, &["session", "replace", session]);
    assert_eq!(out.code, 86, "{}", out.all());
}

/// The replace of the session holding what closes the question stopped
/// halfway, so a question that rests on that record isn't known to be
/// closed. Here it is the asked session's answer. koto replaces no session
/// holding such an answer, so the answer is put back after the seal, and a
/// withdrawal closes the question until then.
#[test]
fn an_answer_in_a_stopped_replace_doesnt_release_the_path() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    let answer = env.aimed("target", &q, &env.say_ok(&q, "target", "yes"));
    finish(&env, "asker");
    assert_not_needed(&env, "asker");
    let bytes = std::fs::read(&answer).unwrap();
    std::fs::remove_dir_all(answer.parent().unwrap()).unwrap();
    let withdrawal = env.withdraw(&q, "asker", "no longer needed");
    stopped_replace(&env, "target");
    std::fs::remove_file(env.aimed("asker", &q, &withdrawal)).unwrap();
    std::fs::create_dir_all(answer.parent().unwrap()).unwrap();
    std::fs::write(&answer, bytes).unwrap();
    let why = "session target was replaced by one that isn't here";
    assert_undecided(&env, "asker", why);
}

/// The same for the asking session's own withdrawal.
#[test]
fn a_withdrawal_in_a_stopped_replace_doesnt_release_the_path() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    env.withdraw(&q, "asker", "no longer needed");
    assert_not_needed(&env, "target");
    stopped_replace(&env, "asker");
    let why = "session asker was replaced by one that isn't here";
    assert_undecided(&env, "target", why);
}

// A replaced session with its successor here, in every state of three things:
// the replaced session's log, what it recorded, and whether the successor
// holds that too. No state may end in a wrong "not needed".

/// The state of a replaced session's log.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Log {
    There,
    Gone,
    AnotherId,
}

/// Every state of the log, each with the successor holding the record and
/// without.
const CELLS: [(Log, bool); 6] = [
    (Log::There, true),
    (Log::There, false),
    (Log::Gone, true),
    (Log::Gone, false),
    (Log::AnotherId, true),
    (Log::AnotherId, false),
];

fn damage(env: &Env, session: &str, log: Log) {
    let file = env
        .sessions()
        .join(format!("{session}/koto-{session}.state.jsonl"));
    match log {
        Log::There => {}
        Log::Gone => std::fs::remove_file(file).unwrap(),
        Log::AnotherId => give_another_id(env, session),
    }
}

/// `session`, when [`damage`] took its log away.
fn without_log(session: &str, log: Log) -> Vec<&str> {
    (log == Log::Gone).then_some(session).into_iter().collect()
}

/// Replace `session`, with the flags in `new`, by a successor anchored in
/// `next`, a directory of its own. `unfinished` names it unless `session` had
/// finished. Its open question was answered by `answerer`, since koto replaces
/// no session with one, and the answer is deleted again.
fn replaced_with_an_open_question(
    env: &Env,
    session: &str,
    q: &Q,
    answerer: &str,
    new: &[&str],
    unfinished: Option<&str>,
) {
    let answer = env.say_ok(q, answerer, "yes");
    std::fs::create_dir_all(dir(env, "next")).unwrap();
    let mut args = vec!["session", "replace", session];
    args.extend_from_slice(new);
    at(env, "next", &args);
    if let Some(successor) = unfinished {
        finish_in(env, successor, "next");
    }
    std::fs::remove_file(env.aimed(answerer, q, &answer)).unwrap();
}

/// The exit code a cell must give when the record is an open question: it is
/// read where it can be, and otherwise nothing is decided.
fn expected((log, held): (Log, bool)) -> i32 {
    if held || log == Log::There {
        1
    } else {
        2
    }
}

/// The answer about `session` has the exit code `code`, in the store where
/// `damaged`'s log is in the state `cell` gives.
fn assert_code(env: &Env, session: &str, damaged: &str, cell: (Log, bool), code: i32) {
    let (got, text) = needed_without_logs(env, session, &without_log(damaged, cell.0));
    assert_eq!(got, code, "{cell:?}, asked about {session}: {text}");
}

/// Its own question, asked about the session that was asked and about the
/// successor's directory.
#[test]
fn every_state_of_a_replaced_sessions_own_question() {
    let stores = CELLS.map(|cell| {
        let env = strangers();
        let q = env.raise("asker", "q1", "session:target", &[]);
        replaced_with_an_open_question(&env, "asker", &q, "target", &[], Some("asker"));
        if !cell.1 {
            std::fs::remove_file(own(&env, "asker").join(&q.id)).unwrap();
        }
        damage(&env, "asker_r1", cell.0);
        (cell, env)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (cell, env) in &stores {
        assert_code(env, "target", "asker_r1", *cell, expected(*cell));
        assert_code(env, "next", "asker_r1", *cell, expected(*cell));
    }
}

/// The same with a successor under another name, which only the ids tie to
/// the replaced session. That one keeps its name, which its records give too,
/// so with its log gone koto still takes them for its own.
#[test]
fn every_state_of_a_question_whose_successor_has_another_name() {
    let stores = CELLS.map(|cell| {
        let env = strangers();
        let q = env.raise("asker", "q1", "session:target", &[]);
        let new = ["--as", "heir"];
        replaced_with_an_open_question(&env, "asker", &q, "target", &new, Some("heir"));
        if !cell.1 {
            std::fs::remove_file(own(&env, "heir").join(&q.id)).unwrap();
        }
        damage(&env, "asker", cell.0);
        (cell, env)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (cell, env) in &stores {
        let code = if cell.0 == Log::Gone {
            1
        } else {
            expected(*cell)
        };
        assert_code(env, "target", "asker", *cell, code);
        assert_code(env, "next", "asker", *cell, code);
    }
}

/// Its question, passed on by the session it asked.
#[test]
fn every_state_of_a_replaced_sessions_question_that_was_passed_on() {
    let stores = CELLS.map(|cell| {
        let (env, q) = passed_up(None);
        replaced_with_an_open_question(&env, "worker", &q, "director", &[], None);
        if !cell.1 {
            std::fs::remove_file(own(&env, "worker").join(&q.id)).unwrap();
        }
        damage(&env, "worker_r1", cell.0);
        (cell, env)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (cell, env) in &stores {
        assert_code(env, "director", "worker_r1", *cell, expected(*cell));
        assert_not_needed_without_logs(env, "lead", &without_log("worker_r1", cell.0));
    }
}

/// A record of a kind koto doesn't know about its answered question, which a
/// newer koto may take for one that opens it again.
#[test]
fn every_state_of_a_replaced_sessions_record_of_unknown_kind() {
    let stores = CELLS.map(|cell| {
        let env = strangers();
        let q = env.raise("asker", "q1", "session:target", &[]);
        let answer = env.say_ok(&q, "target", "yes");
        std::fs::create_dir_all(dir(&env, "next")).unwrap();
        at(&env, "next", &["session", "replace", "asker"]);
        finish_in(&env, "asker", "next");
        let mut b = body(&env.aimed("target", &q, &answer));
        b["id"] = "000000000005".into();
        b["session"]["name"] = "asker".into();
        b["session"]["id"] = q.session_id.clone().into();
        b["kind"] = "later-kind".into();
        let holders: &[&str] = if cell.1 {
            &["asker_r1", "asker"]
        } else {
            &["asker_r1"]
        };
        for holder in holders {
            env.plant(holder, &q, "000000000005", &b);
        }
        damage(&env, "asker_r1", cell.0);
        (cell, env)
    });
    // Every store is set up by now, so their logs age together: see `trusted_index`.
    for (cell, env) in &stores {
        assert_code(env, "target", "asker_r1", *cell, 2);
        assert_code(env, "next", "asker_r1", *cell, 2);
    }
}

/// A known limit, not what is wanted (koto#1269): only a session's log says
/// where it is anchored, so without it nothing ties its own open question to
/// its own directory. The directory of the session it asked is still kept,
/// until that session's log is gone too.
#[test]
fn a_session_without_its_log_doesnt_keep_its_own_directory() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    finish(&env, "asker");
    let (code, text) = needed(&env, "asker");
    assert_eq!(code, 1, "{text}");
    damage(&env, "asker", Log::Gone);
    assert_not_needed_without_logs(&env, "asker", &["asker"]);
    assert_needed_without_logs(&env, "target", &q, &["asker"]);
    damage(&env, "target", Log::Gone);
    assert_not_needed_without_logs(&env, "target", &["asker", "target"]);
}

// What the index route reads.

/// An index that never learned of the question gives the same answer: the
/// sessions holding records are found in the store, not through its rows.
#[test]
fn an_index_without_the_question_still_finds_it() {
    let env = strangers();
    let q = env.raise("asker", "q1", "session:target", &[]);
    build_index(&env, &[]);
    let text = std::fs::read_to_string(index(&env)).unwrap();
    let is_wait = |l: &&str| serde_json::from_str::<Value>(l).unwrap()["t"] == "waits";
    assert!(text.lines().any(|l| is_wait(&l)), "no row to drop: {text}");
    let kept: String = text
        .lines()
        .filter(|l| !is_wait(l))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(index(&env), kept).unwrap();
    let out = ask(&env, "target", &[]);
    assert!(!out.stderr.contains("full scan"), "{}", out.stderr);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(line(&out).contains(&q.identity()), "{}", line(&out));
}

/// Each session holding records is read once, and one holding none isn't
/// read at all unless it is under the path.
#[test]
fn only_sessions_holding_records_are_read() {
    let env = strangers();
    start(&env, "quiet", None);
    env.raise("asker", "q1", "session:other", &[]);
    build_index(&env, &[]);
    let out = ask(&env, "target", &[("KOTO_TEST_NEEDED_READ_PROBE", "1")]);
    assert_eq!(out.code, 0, "{}", out.all());
    let mut read: Vec<&str> = out
        .stderr
        .lines()
        .filter_map(|l| l.strip_prefix("koto: needed: read decisions "))
        .collect();
    read.sort_unstable();
    assert_eq!(read, ["asker", "target"]);
}
