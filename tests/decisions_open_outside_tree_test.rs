//! A session outside the tree costs no request to the bucket:
//! `koto decisions open --person --at` makes the same requests however many
//! other sessions this host's store holds. The sessions planted here record
//! no prefix and name another folder, so finding theirs takes a listing.
//!
//! `figures_for_a_wide_tree` is a measurement, left out of every ordinary
//! run. It prints what one read of a tree of 300 sessions costs with 100
//! more outside it and a bucket that takes 200 ms a request, for the koto
//! binary `KOTO_TREE_FIGURES_BIN` names, or the one under test without it:
//!
//! ```text
//! KOTO_TREE_FIGURES_BIN=<path to koto> cargo test --locked \
//!   --test decisions_open_outside_tree_test figures_for_a_wide_tree \
//!   -- --ignored --nocapture
//! ```
//!
//! `figures_with_copies_missing_or_out_of_date` measures the same tree when
//! this host holds no copy of 30 of its sessions and an older copy of 30
//! more, and `figures_with_linked_sessions_of_no_recorded_prefix` with five
//! more sessions that only this host's links lead to. Put either name in
//! the command.
//!
//! That binary writes and reads only a scratch home and the stand-in bucket,
//! and gets none of the caller's environment.

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::{
    identities, mk, packet_subject, pointer_key, unread, workspace_prefix, Home, BUCKET,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const OUTSIDE: usize = 100;

/// What the sessions outside the tree hold.
#[derive(Clone, Copy, PartialEq)]
enum Holding {
    Nothing,
    /// A record aimed at the raiser of the tree's question.
    Aimed,
    /// An open question to the same person.
    Question,
}

fn sessions(home: &Home) -> PathBuf {
    home.home.join(".koto/sessions")
}

fn state_file(home: &Home, session: &str) -> PathBuf {
    sessions(home)
        .join(session)
        .join(format!("koto-{session}.state.jsonl"))
}

fn header(home: &Home, session: &str) -> Value {
    let log = std::fs::read_to_string(state_file(home, session)).unwrap();
    serde_json::from_str(log.lines().next().unwrap()).unwrap()
}

/// Rewrite `session`'s header to record no prefix; its session id.
fn drop_recorded_prefix(home: &Home, session: &str) -> String {
    let path = state_file(home, session);
    let log = std::fs::read_to_string(&path).unwrap();
    let (_, rest) = log.split_once('\n').unwrap();
    let mut header = header(home, session);
    header["origin"]["store"]
        .as_object_mut()
        .expect("the header records a store")
        .remove("prefix")
        .expect("the store records a prefix");
    std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
    header["session_id"].as_str().unwrap().to_string()
}

fn copy_dir(from: &Path, to: &Path, rename: &dyn Fn(&str) -> String) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = rename(entry.file_name().to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to.join(name), rename);
        } else if let Ok(text) = std::fs::read_to_string(entry.path()) {
            std::fs::write(to.join(name), rename(&text)).unwrap();
        }
    }
}

/// `count` copies of `made`, a session whose header records no prefix, in
/// place of it, each under a name and id of its own.
fn spread(home: &Home, made: &str, own_id: &str, count: usize) {
    let from = sessions(home).join(made);
    for i in 0..count {
        let name = format!("{made}-{i:03}");
        let id = format!("{}{i:04}", &own_id[..own_id.len() - 4]);
        copy_dir(&from, &sessions(home).join(&name), &|s| {
            s.replace(made, &name).replace(own_id, &id)
        });
    }
    std::fs::remove_dir_all(from).unwrap();
}

/// An anchor and its child with an open question to the owner, and one
/// session opened from another folder.
struct Store {
    s3: FakeS3,
    a: Home,
    top: String,
    question: String,
    other: String,
    other_id: String,
    elsewhere: PathBuf,
}

impl Store {
    fn new(holding: Holding) -> Self {
        let s3 = FakeS3::start(BUCKET);
        let mut a = Home::new(&s3, "machine-a");
        let top = a.anchor("top", &[]);
        let child = a.child_of("child", &top, &a, &s3);
        let question = a.ask(&child, "port", "person:owner");
        let answered = a.raise(&child, "name", &format!("session:{top}"));
        let answered = answered.split_once('/').unwrap().1;
        a.ok(&[
            "decisions",
            "answer",
            &child,
            answered,
            "--in",
            &top,
            "--text",
            "koto",
            "--by",
            "session",
        ]);

        let elsewhere = mk(a.home.join("elsewhere"));
        let ws = std::mem::replace(&mut a.ws, elsewhere.clone());
        let other = a.anchor("other", &[]);
        if holding == Holding::Question {
            a.ask(&other, "elsewhere", "person:owner");
        }
        a.ws = ws;
        let other_id = drop_recorded_prefix(&a, &other);
        if holding == Holding::Aimed {
            // The answer the anchor gave, as one of this session's.
            let area = PathBuf::from("ctx/koto/aimed").join(question.split_once('/').unwrap().0);
            let top_id = header(&a, &top)["session_id"].as_str().unwrap().to_string();
            let to = sessions(&a).join(&other).join(&area);
            copy_dir(&sessions(&a).join(&top).join(&area), &to, &|s| {
                s.replace(&top_id, &other_id).replace(&top, &other)
            });
            assert_eq!(std::fs::read_dir(to).unwrap().count(), 1);
        }
        Store {
            s3,
            a,
            top,
            question,
            other,
            other_id,
            elsewhere,
        }
    }

    fn spread(&self, count: usize) {
        spread(&self.a, &self.other, &self.other_id, count);
    }
}

/// Every request of one read, with `count` sessions outside the tree. The
/// read asks the bucket about the anchor however long ago the setup last
/// did, so a slow setup doesn't change the count.
fn requests_with(count: usize, holding: Holding) -> Vec<String> {
    let store = Store::new(holding);
    store.spread(count);
    store.s3.clear_requests();
    let out = store.a.run_env(
        &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")],
        &[
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            &store.top,
            "--format",
            "v1",
        ],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let read = out.json();
    let requests = store.s3.requests();
    assert_eq!(identities(&read), vec![store.question.clone()], "{read}");
    assert_eq!(unread(&read).len(), 0, "{read}");
    let mut requests: Vec<String> = requests
        .into_iter()
        .map(|r| {
            let listed = r.list_prefix.unwrap_or_default();
            format!("{} {}{listed}", r.method, r.key)
        })
        .collect();
    requests.sort();
    requests
}

/// The prefixes differ from home to home, so what is compared is the count.
fn assert_no_request_each(holding: Holding) {
    let none = requests_with(0, holding);
    let some = requests_with(OUTSIDE, holding);
    assert_eq!(
        none.len(),
        some.len(),
        "requests with 0 and with {OUTSIDE} sessions outside the tree; with 0:\n{}\n\
         with {OUTSIDE}:\n{}",
        none.join("\n"),
        some.join("\n")
    );
}

#[test]
fn a_session_outside_the_tree_costs_no_request() {
    assert_no_request_each(Holding::Nothing);
}

#[test]
fn a_session_outside_the_tree_with_a_record_aimed_at_its_raiser_costs_no_request() {
    assert_no_request_each(Holding::Aimed);
}

#[test]
fn a_session_outside_the_tree_with_a_question_of_its_own_costs_no_request() {
    assert_no_request_each(Holding::Question);
}

/// The listing has 20 s, and one request for each of these sessions would
/// take longer than that.
#[test]
fn sessions_outside_the_tree_take_no_time_from_the_listing() {
    let store = Store::new(Holding::Nothing);
    store.spread(OUTSIDE + 10);
    store.s3.set_latency(Duration::from_millis(200));
    let read = store.a.fleet_read(&store.top);
    assert_eq!(identities(&read), vec![store.question.clone()], "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
}

/// A record koto can't read is named with the place of the session holding
/// it, outside the tree too.
#[test]
fn an_unreadable_record_outside_the_tree_is_named_with_its_sessions_place() {
    let store = Store::new(Holding::Nothing);
    let raiser = store.question.split_once('/').unwrap().0;
    let area = sessions(&store.a)
        .join(&store.other)
        .join("ctx/koto/aimed")
        .join(raiser);
    std::fs::write(mk(area).join("000000000777"), "not a record").unwrap();
    let read = store.a.fleet_read(&store.top);
    assert_eq!(identities(&read), vec![store.question.clone()], "{read}");
    let parts: Vec<&str> = unread(&read)
        .iter()
        .map(|u| u["part"].as_str().unwrap())
        .collect();
    let at = format!("{}/{}", workspace_prefix(&store.elsewhere), store.other);
    assert_eq!(
        parts,
        vec![format!(
            "record 000000000777 of {at} aimed at a question of {raiser}"
        )],
        "{read}"
    );
}

/// The koto binary the figures are for.
const BIN_VAR: &str = "KOTO_TREE_FIGURES_BIN";

/// Run `bin` as [`Home::run_env`] runs the koto under test; its standard
/// output.
fn run_bin(bin: Option<&Path>, home: &Home, env: &[(&str, &str)], args: &[&str]) -> String {
    let mut cmd = home.command_env(env, args);
    if let Some(bin) = bin {
        let mut other = std::process::Command::new(bin);
        other.env_clear().args(cmd.get_args()).current_dir(&home.ws);
        for (name, value) in cmd.get_envs() {
            if let Some(value) = value {
                other.env(name, value);
            }
        }
        let dir = bin.parent().unwrap().display().to_string();
        other.env("PATH", format!("{dir}:{}", fleet_home::SYSTEM_PATH));
        cmd = other;
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

const LANES: usize = 10;
const EACH: usize = 29;

/// An anchor with [`LANES`] anchors of [`EACH`] children each, three open
/// questions, and [`OUTSIDE`] sessions outside the tree.
struct WideTree {
    bin: Option<PathBuf>,
    s3: FakeS3,
    a: Home,
    prefix: String,
    elsewhere: PathBuf,
    top: String,
    children: Vec<Vec<String>>,
}

fn wide_tree() -> WideTree {
    let bin = std::env::var_os(BIN_VAR).map(|b| std::fs::canonicalize(b).unwrap());
    let s3 = FakeS3::start(BUCKET);
    let mut a = Home::new(&s3, "machine-a");
    let prefix = workspace_prefix(&a.ws);
    let anchor = |a: &Home, harness: &str, under: Option<&str>| -> String {
        let env = under.map(|d| {
            [
                ("KOTO_DISPATCHER_ANCHOR", d),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ]
        });
        let id = format!("--harness-session={harness}");
        let args = ["session", "anchor", "open", &id, "--source=startup"];
        let env: &[(&str, &str)] = env.as_ref().map_or(&[], |e| e);
        let out = run_bin(bin.as_deref(), a, env, &args);
        let name = out.lines().find_map(|l| l.strip_prefix("anchor="));
        name.expect("an anchor= line").to_string()
    };

    let top = anchor(&a, "top", None);
    let lanes: Vec<String> = (0..LANES)
        .map(|l| anchor(&a, &format!("lane-{l}"), Some(&top)))
        .collect();
    let children: Vec<Vec<String>> = std::thread::scope(|scope| {
        let (a, anchor) = (&a, &anchor);
        let made: Vec<_> = lanes
            .iter()
            .enumerate()
            .map(|(l, lane)| {
                scope.spawn(move || {
                    (0..EACH)
                        .map(|i| anchor(a, &format!("child-{l}-{i}"), Some(lane)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        made.into_iter().map(|m| m.join().unwrap()).collect()
    });
    for (n, raiser) in [
        &children[0][0],
        &children[LANES / 2][EACH / 2],
        &children[LANES - 1][EACH - 1],
    ]
    .into_iter()
    .enumerate()
    {
        let subject = [
            format!("question=q{n}"),
            format!("text=q{n}?"),
            "recipient=person:owner".to_string(),
            packet_subject(&format!("q{n}")),
        ];
        let judged = judge(bin.as_deref(), &a, raiser);
        let judged: Value = serde_json::from_str(judged.trim()).unwrap();
        let basis = format!("{raiser}:{}", judged["id"].as_str().unwrap());
        let mut args = vec![
            "decisions",
            "record",
            raiser,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--basis",
            &basis,
            "--by",
            "session",
        ];
        for s in &subject {
            args.extend(["--subject", s]);
        }
        run_bin(bin.as_deref(), &a, &[], &args);
    }

    let elsewhere = mk(a.home.join("elsewhere"));
    let ws = std::mem::replace(&mut a.ws, elsewhere.clone());
    let other = anchor(&a, "other", None);
    a.ws = ws;
    let other_id = drop_recorded_prefix(&a, &other);
    spread(&a, &other, &other_id, OUTSIDE);

    WideTree {
        bin,
        s3,
        a,
        prefix,
        elsewhere,
        top,
        children,
    }
}

/// Record a judgment of `session`; what koto printed.
fn judge(bin: Option<&Path>, home: &Home, session: &str) -> String {
    run_bin(
        bin,
        home,
        &[],
        &[
            "decisions",
            "record",
            session,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ],
    )
}

/// One read of the tree on a slow bucket, and what it cost.
fn print_figures(tree: &WideTree) {
    tree.s3.set_latency(Duration::from_millis(200));
    tree.s3.clear_requests();
    let started = Instant::now();
    let out = run_bin(
        tree.bin.as_deref(),
        &tree.a,
        &[],
        &[
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            &tree.top,
            "--format",
            "v1",
        ],
    );
    let took = started.elapsed();
    let requests = tree.s3.requests().len();
    let read: Value = serde_json::from_str(out.trim()).unwrap();
    println!(
        "figures: {requests} requests, {:.1} s, {} questions listed, {} parts in unread",
        took.as_secs_f64(),
        identities(&read).len(),
        unread(&read).len()
    );
    let text = |v: &Value| v.as_str().unwrap().to_string();
    let mut listed: Vec<String> = read["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            [&i["raised_by"], &i["question"], &i["machine"]]
                .map(text)
                .join(" ")
        })
        .collect();
    listed.sort();
    for question in listed {
        println!("question: {question}");
    }
    for u in unread(&read) {
        println!("unread: {u}");
    }
}

#[test]
#[ignore = "a measurement, minutes long"]
fn figures_for_a_wide_tree() {
    print_figures(&wide_tree());
}

/// The ordinary case: other machines work in the tree too. Three children of
/// each lane have no copy here, and three were continued elsewhere, so the
/// bucket holds a record the copy here lacks. One question is in a session of
/// each kind, and one in a session whose copy is current.
#[test]
#[ignore = "a measurement, minutes long"]
fn figures_with_copies_missing_or_out_of_date() {
    let tree = wide_tree();
    let store = sessions(&tree.a);
    let kept = tempfile::TempDir::new().unwrap();
    for lane in &tree.children {
        for name in &lane[..3] {
            std::fs::remove_dir_all(store.join(name)).unwrap();
        }
        for name in &lane[EACH / 2 - 1..EACH / 2 + 2] {
            let (here, copy) = (store.join(name), kept.path().join(name));
            copy_dir(&here, &copy, &|s| s.to_string());
            judge(tree.bin.as_deref(), &tree.a, name);
            std::fs::remove_dir_all(&here).unwrap();
            copy_dir(&copy, &here, &|s| s.to_string());
        }
    }
    print_figures(&tree);
}

/// Five more sessions the top anchor dispatched into another folder. Only
/// the links on this host lead to them, and neither copy of their logs
/// records a prefix.
#[test]
#[ignore = "a measurement, minutes long"]
fn figures_with_linked_sessions_of_no_recorded_prefix() {
    let mut tree = wide_tree();
    let ws = std::mem::replace(&mut tree.a.ws, tree.elsewhere.clone());
    let at = workspace_prefix(&tree.elsewhere);
    for i in 0..5 {
        let id = format!("--harness-session=linked-{i}");
        let out = run_bin(
            tree.bin.as_deref(),
            &tree.a,
            &[
                ("KOTO_DISPATCHER_ANCHOR", &tree.top),
                ("KOTO_DISPATCHER_PREFIX", &tree.prefix),
            ],
            &["session", "anchor", "open", &id, "--source=startup"],
        );
        let name = out.lines().find_map(|l| l.strip_prefix("anchor=")).unwrap();
        tree.s3
            .remove(&pointer_key(&tree.prefix, &tree.top, &at, name));

        let key = format!("{at}/{name}/koto-{name}.state.jsonl");
        let before = tree.s3.etag_of(&key).expect("the bucket holds the log");
        drop_recorded_prefix(&tree.a, name);
        let log = std::fs::read(state_file(&tree.a, name)).unwrap();
        tree.s3.put(&key, &log);
        // This host synced that log.
        let stamp = sessions(&tree.a).join(name).join("cloud-sync.json");
        let text = std::fs::read_to_string(&stamp).unwrap();
        let (before, after) = (before.trim_matches('"'), tree.s3.etag_of(&key).unwrap());
        assert!(text.contains(before), "{text}");
        let mut stamp_now: Value =
            serde_json::from_str(&text.replace(before, after.trim_matches('"'))).unwrap();
        stamp_now["state_len"] = log.len().into();
        stamp_now["state_sha256"] = hex::encode(Sha256::digest(&log)).into();
        std::fs::write(&stamp, stamp_now.to_string()).unwrap();
    }
    tree.a.ws = ws;
    print_figures(&tree);
}
