//! `koto session needed` never releases the directory of the session that
//! raised a question, or that holds a removed child's copy of one, because
//! something in the store couldn't be read. The directory of the session a
//! question is addressed to is koto#1215's, and isn't asked about here.
//!
//! Each store here holds a question that is still open. Every file and
//! directory in it, and in the koto home beside it, is damaged in turn, and
//! `needed` must not say "not needed" for any of them, from a trusted path
//! index or from a full scan. The files are found by listing the store, so
//! one koto starts to keep later is covered without being named here.
//!
//! The other half keeps "can't decide" from becoming the usual answer: every
//! store whose question is closed is asked about undamaged, with the machine
//! key and the list of trusted machines in each state an honest host has
//! them, never made included, and each must say "not needed".

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;
#[path = "support/question_env.rs"]
mod question_env;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use koto::decisions::attest;
use question_env::{Env, Out, Q};

/// The filesystem type the path index is told it sits on: one it trusts,
/// and one it doesn't, which makes `needed` read every session.
const INDEXED: &str = "ext4";
const SCANNED: &str = "nfs";
const FSTYPE: &str = "KOTO_TEST_PATH_INDEX_FSTYPE";

fn dir(env: &Env, session: &str) -> PathBuf {
    env.root.join("ws").join(session)
}

fn koto_home(env: &Env) -> PathBuf {
    env.root.join("home")
}

/// Start `session` in a directory of its own, with `extra` flags.
fn start(env: &Env, session: &str, extra: &[&str]) {
    start_under(env, session, &[], extra);
}

fn start_under(env: &Env, session: &str, envs: &[(&str, &str)], extra: &[&str]) {
    start_in(env, session, session, envs, extra);
}

/// Start `session` in `place`'s directory.
fn start_in(env: &Env, place: &str, session: &str, envs: &[(&str, &str)], extra: &[&str]) {
    std::fs::create_dir_all(dir(env, place)).unwrap();
    let template = env.root.join("work.md");
    let mut args = vec!["init", session, "--template", template.to_str().unwrap()];
    args.extend_from_slice(extra);
    let out = env
        .command(envs, &args)
        .current_dir(dir(env, place))
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// Start `next` in `session`'s place.
fn go_on(env: &Env, session: &str, next: &str) {
    start(env, next, &["--continues", session, "--supersede"]);
}

fn finish(env: &Env, session: &str) {
    finish_in(env, session, session);
}

fn finish_in(env: &Env, place: &str, session: &str) {
    let go = r#"{"go": "go"}"#;
    let out = env
        .command(&[], &["next", session, "--with-data", go, "--no-cleanup"])
        .current_dir(dir(env, place))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

fn carry(env: &Env, q: &Q, from: &str, to: &str) {
    let to = format!("session:{to}");
    let mut args = vec!["decisions", "carry", "--in", from, "--by", "session"];
    args.extend_from_slice(&["--to", &to, "--reason", "taken over", "--", &q.session]);
    args.push(&q.id);
    env.ok(&args);
}

/// `session`'s session answer to `q`, recorded only once `then` has moved
/// the question on or superseded `session`, as one on another machine is.
fn answer_late(env: &Env, q: &Q, session: &str, then: impl FnOnce()) {
    let id = env.say_ok(q, session, "yes");
    let mut late = env.stored(session, q, &id);
    std::fs::remove_file(env.aimed(session, q, &id)).unwrap();
    let time = question_env::shift(late["time"].as_str().unwrap(), 1);
    late["time"] = time.into();
    then();
    env.plant(session, q, &id, &late);
}

// ---------------------------------------------------------------------
// Stores whose question is open
// ---------------------------------------------------------------------

/// director > manager, and lead > worker, which asked `manager`.
fn asked() -> (Env, Q) {
    let env = Env::new();
    start(&env, "lead", &[]);
    start(&env, "director", &[]);
    start(&env, "manager", &["--dispatched-by", "director"]);
    start(&env, "worker", &["--dispatched-by", "lead"]);
    let q = env.raise("worker", "q1", "session:manager", &[]);
    (env, q)
}

fn passed_up_and_unanswered() -> Env {
    let (env, q) = asked();
    env.readdress(&q, "manager", "session:director");
    finish(&env, "worker");
    env
}

fn passed_up_and_answered_too_late() -> Env {
    let (env, q) = asked();
    env.readdress(&q, "manager", "session:director");
    answer_late(&env, &q, "director", || go_on(&env, "director", "next"));
    finish(&env, "worker");
    env
}

/// The run that goes on with `worker`'s passed the question up, and the
/// session it had left answers.
fn passed_up_by_a_successor() -> Env {
    let (env, q) = asked();
    finish(&env, "worker");
    go_on(&env, "worker", "second");
    go_on(&env, "second", "third");
    answer_late(&env, &q, "manager", || {
        env.readdress(&q, "third", "person:owner");
    });
    env
}

/// `lead` carried the question to a session that counts only because it
/// went on from others, and the session it had left answers.
fn carried_to_a_successor() -> Env {
    let env = Env::new();
    start(&env, "director", &[]);
    start(&env, "manager", &["--dispatched-by", "director"]);
    start(&env, "boss", &[]);
    start(&env, "lead", &["--dispatched-by", "boss"]);
    start(&env, "worker", &["--dispatched-by", "lead"]);
    let q = env.raise("worker", "q1", "session:manager", &[]);
    go_on(&env, "boss", "boss2");
    go_on(&env, "boss2", "boss3");
    answer_late(&env, &q, "manager", || carry(&env, &q, "lead", "boss3"));
    finish(&env, "worker");
    env
}

/// `worker` asked twice. The first question was carried to `boss` and
/// answered. The second was carried to the run that took over the anchor
/// from `boss`, and the session it had left answers. What the rules read
/// for the first question mustn't hide what the second rests on.
fn a_second_question_carried_after_a_takeover() -> Env {
    two_questions("worker")
}

/// As above, with the second question asked by the run that went on with
/// `worker` in its directory.
fn a_successors_question_carried_after_a_takeover() -> Env {
    two_questions("worker2")
}

fn two_questions(second_from: &str) -> Env {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "manager", &[]);
    start_under(&env, "boss", &[("KOTO_ANCHOR", &old)], &[]);
    start(&env, "worker", &["--dispatched-by", &old]);
    let first = env.raise("worker", "q1", "session:manager", &[]);
    if second_from != "worker" {
        finish(&env, "worker");
        let on = [
            &["--continues", "worker", "--supersede"][..],
            &["--dispatched-by", &old],
        ]
        .concat();
        start_in(&env, "worker", second_from, &[], &on);
    }
    let second = env.raise(second_from, "q2", "session:manager", &[]);
    carry(&env, &first, "boss", "boss");
    env.say_ok(&first, "boss", "yes");
    let on = ["--continues", "boss", "--supersede"];
    start_under(&env, "boss2", &[("KOTO_ANCHOR", &new)], &on);
    answer_late(&env, &second, "manager", || {
        carry(&env, &second, "boss2", "boss2")
    });
    finish_in(&env, "worker", second_from);
    env
}

/// The question waits on an anchor. `manager2` went on with one of the runs
/// it held and answered, but doesn't stand for it while `other` runs.
fn answered_by_a_run_that_doesnt_stand_for_the_anchor() -> Env {
    let env = Env::new();
    let old = env.open_anchor("m-1", &[]);
    let new = env.open_anchor("m-2", &[]);
    start(&env, "lead", &[]);
    for held in ["manager", "other"] {
        start_under(&env, held, &[("KOTO_ANCHOR", &old)], &[]);
    }
    start(&env, "worker", &["--dispatched-by", "lead"]);
    let q = env.raise("worker", "q1", &format!("anchor:{old}"), &[]);
    let on = ["--continues", "manager", "--supersede"];
    start_under(&env, "manager2", &[("KOTO_ANCHOR", &new)], &on);
    // koto refuses the answer here, so it comes from a question `manager2`
    // may answer.
    let own = env.raise("worker", "q2", "session:manager2", &[]);
    let id = env.say_ok(&own, "manager2", "yes");
    let mut body = env.stored("manager2", &own, &id);
    std::fs::remove_file(env.aimed("manager2", &own, &id)).unwrap();
    body["target"]["decision"] = q.id.clone().into();
    env.plant("manager2", &q, &id, &body);
    env.say_ok(&own, "manager2", "yes");
    finish(&env, "worker");
    env
}

/// `worker` settled its question on a person's answer to another one, which
/// the person has since answered again in `bystander`.
fn settled_on_an_answer_since_replaced() -> Env {
    answered_again(|_| {})
}

/// As above, with `between` run before the second answer.
fn answered_again(between: fn(&Env)) -> Env {
    let env = Env::new();
    start(&env, "boss", &[]);
    start(&env, "lead", &["--dispatched-by", "boss"]);
    start(&env, "worker", &["--dispatched-by", "lead"]);
    start(&env, "other", &[]);
    start(&env, "bystander", &[]);
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    between(&env);
    env.person_with(&first, "bystander", &["--basis", &basis]);
    finish(&env, "worker");
    env
}

/// The same, the second answer arriving from another machine, whose key
/// this one trusts.
fn the_later_answer_came_from_a_trusted_machine() -> Env {
    let env = the_later_answer_came_back_signed_here();
    trust_own_key(&env);
    env
}

/// The same, the second answer signed with this machine's own key, which it
/// made since the first, and come back to it: only the signature vouches for
/// it.
fn the_later_answer_came_back_signed_here() -> Env {
    let env = answered_again(|env| {
        attest::create_key(&koto_home(env)).unwrap();
    });
    env.forget_verified("bystander");
    env
}

/// The first answer signed here and known by that signature alone, the
/// second given here, where only this host's note, by its host id, vouches
/// for it.
fn the_first_answer_is_known_by_its_signature() -> Env {
    let env = Env::new();
    start(&env, "boss", &[]);
    start(&env, "lead", &["--dispatched-by", "boss"]);
    start(&env, "worker", &["--dispatched-by", "lead"]);
    start(&env, "other", &[]);
    start(&env, "bystander", &[]);
    let first = env.raise("other", "q1", "person:owner", &["label=same"]);
    let q = env.raise("worker", "q2", "person:owner", &["label=same"]);
    attest::create_key(&koto_home(&env)).unwrap();
    let basis = format!("boss:{}", env.person(&first, "boss"));
    env.settle_ok(&q, "worker", &basis);
    trust_own_key(&env);
    env.person_with(&first, "bystander", &["--basis", &basis]);
    env.forget_verified("boss");
    finish(&env, "worker");
    env
}

/// `worker` holds the only copy of a removed session's question.
fn a_removed_childs_question() -> Env {
    let env = Env::new();
    start(&env, "lead", &[]);
    start(&env, "worker", &["--dispatched-by", "lead"]);
    start(&env, "child", &["--dispatched-by", "worker"]);
    env.raise("child", "q1", "person:owner", &[]);
    env.ok(&["session", "cleanup", "child", "--force"]);
    finish(&env, "worker");
    env
}

// ---------------------------------------------------------------------
// The damage
// ---------------------------------------------------------------------

/// Make this machine's key one it only trusts, as another's.
fn trust_own_key(env: &Env) {
    let home = koto_home(env);
    let attest::KeyState::Ready(key) = attest::load_key(&home) else {
        panic!("no key");
    };
    let entry = attest::TrustEntry {
        alias: "other-machine".to_string(),
        public_key: attest::public_hex(&key.verifying_key()),
        at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    let mut trust = attest::load_trust(&home).unwrap();
    trust.trusted.push(entry);
    attest::save_trust(&home, &trust).unwrap();
    std::fs::remove_file(attest::owner_dir(&home).join(attest::KEY_FILE)).unwrap();
}

/// One way a file or a directory stops being readable. None of them removes
/// it: `needed` doesn't notice a file that is gone, which the guide says.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Damage {
    Empty,
    Cut,
    TooLarge,
    Locked,
    /// Open to every account, which koto takes as a reason to pass some files
    /// over.
    Open,
    /// A directory where a file was, or a file where a directory was.
    Swapped,
}

const DAMAGES: [Damage; 6] = [
    Damage::Empty,
    Damage::Cut,
    Damage::TooLarge,
    Damage::Locked,
    Damage::Open,
    Damage::Swapped,
];

/// Every file and directory under `at`, logs last: a changed log makes koto
/// distrust the path index from then on.
fn listed(at: &Path) -> Vec<PathBuf> {
    fn walk(at: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            out.push(path.clone());
            if path.is_dir() {
                walk(&path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(at, &mut out);
    out.sort_by_key(|p| (is_log(p), p.clone()));
    out
}

fn is_log(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".state.jsonl")
}

/// Damage `path`, run `ask`, and put it back as it was. `None` when the
/// damage doesn't apply to it.
fn while_damaged<T>(env: &Env, path: &Path, how: Damage, ask: impl FnOnce() -> T) -> Option<T> {
    let is_dir = path.is_dir();
    if matches!(how, Damage::Locked | Damage::Open) {
        let new = if how == Damage::Open { 0o777 } else { 0o000 };
        let mode = std::fs::metadata(path).unwrap().permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(new)).unwrap();
        // A user the mode doesn't stop (root) has nothing to test.
        let applies = how == Damage::Open || std::fs::File::open(path).is_err();
        let got = applies.then(ask);
        std::fs::set_permissions(path, mode).unwrap();
        return got;
    }
    if is_dir && how != Damage::Swapped {
        return None;
    }
    // Moved aside rather than rewritten, so what is put back is the same
    // file.
    let aside = env.root.join("aside");
    std::fs::rename(path, &aside).unwrap();
    let whole = || std::fs::read(&aside).unwrap();
    match how {
        _ if is_dir => std::fs::write(path, "").unwrap(),
        Damage::Swapped => std::fs::create_dir(path).unwrap(),
        Damage::Empty => std::fs::write(path, "").unwrap(),
        Damage::Cut => std::fs::write(path, &whole()[..whole().len() / 2]).unwrap(),
        Damage::TooLarge => {
            let mut bytes = whole();
            bytes.resize(bytes.len() + (1 << 20) + 1, b' ');
            std::fs::write(path, bytes).unwrap();
        }
        Damage::Locked | Damage::Open => unreachable!(),
    }
    let mode = std::fs::metadata(&aside).unwrap().permissions();
    if path.is_file() && !is_dir {
        std::fs::set_permissions(path, mode).unwrap();
    }
    let got = ask();
    if path.is_dir() {
        std::fs::remove_dir_all(path).unwrap();
    } else {
        std::fs::remove_file(path).unwrap();
    }
    std::fs::rename(&aside, path).unwrap();
    Some(got)
}

fn needed(env: &Env, fstype: &str) -> Out {
    let path = dir(env, "worker");
    let args = ["session", "needed", path.to_str().unwrap()];
    env.run_env(&[(FSTYPE, fstype)], &args)
}

fn build_index(env: &Env) {
    // A witness is written only for a log whose ctime is 2 seconds old.
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let out = env.run_env(&[(FSTYPE, INDEXED)], &["session", "path-index", "rebuild"]);
    assert_eq!(out.code, 0, "{}", out.all());
}

/// The answer to an undamaged store, the same by both routes.
fn undamaged(env: &Env) -> Out {
    build_index(env);
    let indexed = needed(env, INDEXED);
    assert!(!indexed.stderr.contains("full scan"), "{}", indexed.all());
    let scanned = needed(env, SCANNED);
    assert!(scanned.stderr.contains("full scan"), "{}", scanned.all());
    assert_eq!(indexed.code, scanned.code, "{}", scanned.all());
    indexed
}

/// Damage everything in `env`'s store and koto home, one thing at a time,
/// and list each damage that released `worker`'s directory. A file where a
/// session's whole directory was isn't tried: nothing of that session is
/// left, as after its removal.
fn sweep(env: &Env) {
    let out = undamaged(env);
    assert_eq!(out.code, 1, "undamaged: {}", out.all());
    let mut released = Vec::new();
    let mut asked = 0;
    let places = [listed(&env.sessions()), listed(&koto_home(env))].concat();
    for path in &places {
        for how in DAMAGES {
            if how == Damage::Swapped && path.parent() == Some(env.sessions().as_path()) {
                continue;
            }
            let both = while_damaged(env, path, how, || {
                [INDEXED, SCANNED].map(|fstype| (fstype, needed(env, fstype)))
            });
            for (fstype, out) in both.into_iter().flatten() {
                asked += 1;
                if out.code == 0 {
                    let file = path.strip_prefix(&env.root).unwrap().display();
                    released.push(format!("{file} {how:?} ({fstype})"));
                }
            }
        }
    }
    println!("{} files and directories, {asked} answers", places.len());
    assert_eq!(undamaged(env).code, 1, "after the sweep");
    assert!(
        released.is_empty(),
        "{} released it:\n{}",
        released.len(),
        released.join("\n")
    );
}

macro_rules! sweeps {
    ($($store:ident => $test:ident,)*) => {
        $(#[test]
        fn $test() {
            sweep(&$store());
        })*
    };
}

sweeps! {
    the_first_answer_is_known_by_its_signature => no_damage_to_the_host_id_hides_the_later_answer,
    passed_up_and_unanswered => no_damage_releases_a_question_passed_up,
    passed_up_and_answered_too_late => no_damage_lets_a_late_answer_count,
    passed_up_by_a_successor => no_damage_drops_a_successors_pass_up,
    carried_to_a_successor => no_damage_drops_a_carry,
    a_second_question_carried_after_a_takeover => no_damage_hides_behind_an_earlier_question,
    a_successors_question_carried_after_a_takeover => no_damage_hides_behind_an_earlier_members_question,
    answered_by_a_run_that_doesnt_stand_for_the_anchor => no_damage_makes_a_run_stand_for_an_anchor,
    settled_on_an_answer_since_replaced => no_damage_restores_a_replaced_answer,
    the_later_answer_came_from_a_trusted_machine => no_damage_drops_a_trusted_machines_answer,
    the_later_answer_came_back_signed_here => no_damage_drops_an_answer_signed_here,
    a_removed_childs_question => no_damage_hides_a_removed_childs_question,
}

// ---------------------------------------------------------------------
// Stores whose question is closed
// ---------------------------------------------------------------------

type Close = fn(&Env, &Q);

/// The ways [`asked`]'s question is closed.
const CLOSED: [(&str, Close); 8] = [
    ("answered by the session asked", |env, q| {
        env.say_ok(q, "manager", "yes");
    }),
    ("answered by a person", |env, q| {
        env.readdress(q, "manager", "person:owner");
        env.person(q, "manager");
    }),
    ("answered by a person elsewhere", |env, q| {
        env.readdress(q, "manager", "person:owner");
        env.person(q, "director");
    }),
    ("passed up and answered", |env, q| {
        env.readdress(q, "manager", "session:director");
        env.say_ok(q, "director", "yes");
    }),
    ("answered by a successor", |env, q| {
        env.readdress(q, "manager", "session:director");
        go_on(env, "director", "director2");
        env.say_ok(q, "director2", "yes");
    }),
    ("carried and answered", |env, q| {
        carry(env, q, "lead", "lead");
        env.say_ok(q, "lead", "yes");
    }),
    ("withdrawn", |env, q| {
        env.withdraw(q, "worker", "no longer needed");
    }),
    ("reversed, and once more in vain", |env, q| {
        let mut args = vec!["decisions", "reverse", "worker", &q.id, "--in", "worker"];
        args.extend_from_slice(&["--by", "session", "--reason", "asked the wrong one"]);
        env.ok(&args);
        // koto records that it refused each of these, in the session that
        // asked for it.
        start(env, "bystander", &[]);
        for session in ["worker", "bystander"] {
            args[5] = session;
            assert_ne!(env.run(&args).code, 0);
        }
    }),
];

/// Brings the koto home into one state of key and list.
type Prepare = fn(&Env);

/// The machine key and the list of trusted machines, as an honest host may
/// have them: neither ever made, only one, or both.
const KEYS: [(&str, Prepare); 4] = [
    ("no key, no list", |_| {}),
    ("a key", |env| {
        attest::create_key(&koto_home(env)).unwrap();
    }),
    ("a list", |env| {
        attest::create_key(&koto_home(env)).unwrap();
        trust_own_key(env);
    }),
    ("both", |env| {
        attest::create_key(&koto_home(env)).unwrap();
        trust_own_key(env);
        attest::create_key(&koto_home(env)).unwrap();
    }),
];

/// Every one of them is released, and no other answer creeps in.
#[test]
fn every_closed_question_releases_the_path_while_everything_reads() {
    let mut kept = Vec::new();
    for (how, close) in CLOSED {
        for (keys, make) in KEYS {
            let (env, q) = asked();
            make(&env);
            close(&env, &q);
            finish(&env, "worker");
            let history = env.ok(&["decisions", "history", &q.identity()]).json();
            assert_eq!(history["open"], false, "{how}, {keys}");
            let out = undamaged(&env);
            if out.code != 0 {
                kept.push(format!("{how}, {keys}: {}", out.all()));
            }
        }
    }
    assert!(kept.is_empty(), "{} kept:\n{}", kept.len(), kept.join("\n"));
}

/// An answer only a signature vouches for closes a question too, whether
/// this machine made the signature or trusts the one that did.
#[test]
fn an_answer_a_signature_vouches_for_releases_the_path() {
    for keys in ["a key", "a list", "both"] {
        let (env, q) = asked();
        attest::create_key(&koto_home(&env)).unwrap();
        env.readdress(&q, "manager", "person:owner");
        env.person(&q, "director");
        env.forget_verified("director");
        if keys != "a key" {
            trust_own_key(&env);
        }
        if keys == "both" {
            attest::create_key(&koto_home(&env)).unwrap();
        }
        finish(&env, "worker");
        let out = undamaged(&env);
        assert_eq!(out.code, 0, "{keys}: {}", out.all());
    }
}
