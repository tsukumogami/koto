//! A session an anchor holds is found from another home only through its
//! holds pointer in the bucket. A pointer whose write was refused, or that
//! the bucket lost later, is written again by the home that holds the
//! session (koto#1442): at `koto next` under the anchor and at `koto session
//! anchor open`.
//!
//! Homes are scratch ones and the bucket is the in-process endpoint in
//! `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::{json, Value};

/// A run that waits for `go`, so a tick leaves it where it is.
const WAITING: &str = r#"---
name: waits
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go: {type: enum, values: ["yes"], required: true}
    transitions:
      - target: done
        when: {go: "yes"}
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// Every comparison is due.
const ALWAYS: (&str, &str) = ("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");

fn assert_ok(out: &Out) {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
}

fn template(home: &Home) -> String {
    let path = home.ws.join("waits.md");
    std::fs::write(&path, WAITING).unwrap();
    path.to_str().unwrap().to_string()
}

fn init(home: &Home, name: &str, anchor: &str, extra: &[&str]) -> Out {
    let template = template(home);
    let mut args = vec!["init", name, "--template", template.as_str()];
    args.extend_from_slice(extra);
    home.run_env(&[("KOTO_ANCHOR", anchor)], &args)
}

fn tick(home: &Home, name: &str, anchor: &str, env: &[(&str, &str)]) -> Out {
    let mut all = vec![("KOTO_ANCHOR", anchor)];
    all.extend_from_slice(env);
    home.run_env(&all, &["next", name, "--no-cleanup"])
}

fn open_again(home: &Home, harness: &str, env: &[(&str, &str)]) -> Out {
    let harness = format!("--harness-session={harness}");
    home.run_env(
        env,
        &["session", "anchor", "open", &harness, "--source=startup"],
    )
}

/// Every holds pointer under `anchor` of `home`.
fn holds_root(home: &Home, anchor: &str) -> String {
    let p = workspace_prefix(&home.ws);
    format!("{p}/{anchor}/ctx/koto/holds/")
}

/// The holds pointer naming `workflow` of `home` under its `anchor`.
fn pointer(home: &Home, anchor: &str, workflow: &str) -> String {
    let p = workspace_prefix(&home.ws);
    format!("{}{p}/{workflow}", holds_root(home, anchor))
}

fn stamp(home: &Home, anchor: &str) -> PathBuf {
    home.home
        .join(".koto/sessions")
        .join(anchor)
        .join("cloud-holds-check.json")
}

/// How often the holds area under `anchor` was listed, and how many holds
/// pointers were written, since the requests were last cleared.
fn asked(s3: &FakeS3, home: &Home, anchor: &str) -> (usize, usize) {
    let root = holds_root(home, anchor);
    let requests = s3.requests();
    let lists = requests
        .iter()
        .filter(|r| r.list_prefix.as_deref() == Some(root.as_str()))
        .count();
    let puts = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.key.starts_with(&root))
        .count();
    (lists, puts)
}

/// Asserts that the only request since the requests were last cleared is one
/// listing of `session`'s own folder.
#[track_caller]
fn assert_only_own_listing(s3: &FakeS3, home: &Home, session: &str) {
    let requests = s3.requests();
    let own = format!("{}/{session}/", workspace_prefix(&home.ws));
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].method, "GET", "{requests:?}");
    assert_eq!(requests[0].list_prefix, Some(own), "{requests:?}");
}

/// The warnings about pointers in `out`.
fn told(out: &Out) -> Vec<&str> {
    out.stderr
        .lines()
        .filter(|l| l.contains("pointer"))
        .collect()
}

/// `lane` on home B, held by the anchor home A's top dispatched, with an
/// open question; the question's identity.
fn lane(p: &Pair) -> String {
    assert_ok(&init(&p.b, "lane", &p.child, &[]));
    p.b.ask("lane", "lane-q", "person:owner")
}

fn listed(p: &Pair, question: &str) -> bool {
    identities(&p.a.fleet_read(&p.top)).contains(&question.to_string())
}

#[test]
fn a_pointer_the_bucket_lost_is_written_again_at_the_next_tick() {
    let p = pair();
    let q = lane(&p);
    assert!(listed(&p, &q), "the question isn't listed to begin with");
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    assert!(!listed(&p, &q), "the read found it without its pointer");

    let out = tick(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.object(&key).is_some(), "no pointer was written");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
    assert!(unread(&read).is_empty(), "{read}");
}

#[test]
fn a_tick_of_one_session_writes_the_pointer_of_another() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&init(&p.b, "other", &p.child, &[]));
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    assert_ok(&tick(&p.b, "other", &p.child, &[]));
    assert!(listed(&p, &q));
}

#[test]
fn opening_the_anchor_again_writes_a_lost_pointer() {
    let p = pair();
    let q = lane(&p);
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    let out = open_again(&p.b, "child", &[]);
    assert_ok(&out);
    assert!(out.stdout.contains("opened=continued"), "{}", out.stdout);
    assert!(listed(&p, &q));
}

/// Removing an anchor takes its holds pointers out of the bucket with it.
/// The sessions it held keep their links to its name, so this home still
/// lists their questions under it.
#[test]
fn an_anchor_opened_under_a_removed_ones_name_writes_the_pointers_too() {
    let p = pair();
    let q = lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    assert_ok(&p.b.run(&["session", "cleanup", &p.child]));
    assert!(p.s3.object(&key).is_none());
    let out = open_again(&p.b, "child", &[]);
    assert_ok(&out);
    assert!(out.stdout.contains("opened=new"), "{}", out.stdout);
    assert!(p.s3.object(&key).is_some(), "no pointer was written");
    let read = p.b.fleet_read(&p.child);
    assert_eq!(identities(&read), [q], "{read}");
}

/// Its successor is the anchor koto opens and ticks under from now on. What
/// only the closed one holds is compared when the successor opens.
#[test]
fn opening_a_successor_writes_the_pointers_the_closed_anchor_lost() {
    let p = pair();
    let prefix = prefix_of(&p.s3, &p.a, &p.top);
    let env = [
        ("KOTO_DISPATCHER_ANCHOR", p.top.as_str()),
        ("KOTO_DISPATCHER_PREFIX", prefix.as_str()),
    ];
    let first = p.b.anchor_with("seat", &env, &["--observed-key=k1"]);
    assert_ok(&init(&p.b, "seat-run", &first, &[]));
    let q = p.b.ask("seat-run", "seat-q", "person:owner");
    // A complete comparison just now doesn't put this one off.
    assert_ok(&tick(&p.b, "seat-run", &first, &[]));
    p.b.close("seat", "k1");
    p.s3.remove(&pointer(&p.b, &first, "seat-run"));
    assert!(!listed(&p, &q));

    let out = open_again(&p.b, "seat", &env);
    assert_ok(&out);
    assert!(out.stdout.contains("opened=successor"), "{}", out.stdout);
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
}

/// The bucket doesn't answer while one successor opens, and while the next
/// does. The first anchor's comparison is still made, by the last one.
#[test]
fn a_closed_anchor_is_compared_by_later_ones_until_that_is_complete() {
    let p = pair();
    let prefix = prefix_of(&p.s3, &p.a, &p.top);
    let env = [
        ("KOTO_DISPATCHER_ANCHOR", p.top.as_str()),
        ("KOTO_DISPATCHER_PREFIX", prefix.as_str()),
    ];
    let first = p.b.anchor_with("seat", &env, &["--observed-key=k1"]);
    assert_ok(&init(&p.b, "seat-run", &first, &[]));
    let q = p.b.ask("seat-run", "seat-q", "person:owner");
    p.s3.remove(&pointer(&p.b, &first, "seat-run"));
    p.s3.fail("LIST", &holds_root(&p.b, &first), 503);

    p.b.close("seat", "k1");
    let open = |harness: &str, source: &str| {
        let verb = ["session", "anchor", "open", "--process=host:1:1"];
        p.b.run_env(&env, &[verb.as_slice(), &[harness, source]].concat())
    };
    let out = open("--harness-session=seat", "--source=resume");
    assert_ok(&out);
    assert!(out.stdout.contains("opened=successor"), "{}", out.stdout);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    assert!(told(&out)[0].contains(&format!("'{first}'")));
    assert!(told(&out)[0].contains("or its successor"), "{}", out.stderr);
    // A `/clear` in the same process succeeds it.
    let out = open("--harness-session=cleared", "--source=clear");
    assert_ok(&out);
    let previous = format!("previous={first}-s2\n");
    assert!(out.stdout.contains(&previous), "{}", out.stdout);
    let third = "anchor-cleared".to_string();
    assert!(!listed(&p, &q));

    p.s3.clear_faults();
    assert_ok(&init(&p.b, "later-run", &third, &[]));
    let out = tick(&p.b, "later-run", &third, &[ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(listed(&p, &q));

    // It was complete, so the closed anchor isn't asked about again.
    p.s3.clear_requests();
    assert_ok(&tick(&p.b, "later-run", &third, &[ALWAYS]));
    assert_eq!(asked(&p.s3, &p.b, &third), (1, 0));
    assert_eq!(asked(&p.s3, &p.b, &first), (0, 0));
}

/// A session whose header has no session id can get no pointer, now or
/// later. koto says nothing about it, and goes on with the others.
#[test]
fn a_session_with_no_id_is_passed_over_in_silence() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&init(&p.b, "noid", &p.child, &[]));
    let state = "koto-noid.state.jsonl";
    let path = p.b.home.join(".koto/sessions/noid").join(state);
    let text = std::fs::read_to_string(&path).unwrap();
    let (header, events) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    header["session_id"] = "".into();
    let text = format!("{header}\n{events}");
    std::fs::write(&path, &text).unwrap();
    let key = format!("{}/noid/{state}", workspace_prefix(&p.b.ws));
    assert!(p.s3.object(&key).is_some(), "{key}");
    p.s3.put(&key, text.as_bytes());
    let mirror = p.b.home.join(".koto/sessions").join(&p.child);
    std::fs::remove_file(mirror.join("ctx/koto/holds/noid")).unwrap();
    p.s3.remove(&pointer(&p.b, &p.child, "noid"));
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));

    for _ in 0..2 {
        let out = tick(&p.b, "noid", &p.child, &[ALWAYS]);
        assert_ok(&out);
        assert!(told(&out).is_empty(), "{}", out.stderr);
    }
    assert!(p.s3.object(&pointer(&p.b, &p.child, "noid")).is_none());
    assert!(listed(&p, &q));
}

/// Nothing this home can look at cheaply tells that a session it still has
/// is gone from the bucket, so it gets a pointer too. The read passes over
/// that one without a word.
#[test]
fn a_session_gone_from_the_bucket_gets_a_pointer_the_read_ignores() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&init(&p.b, "gone", &p.child, &[]));
    for key in
        p.s3.keys_under(&format!("{}/gone/", workspace_prefix(&p.b.ws)))
    {
        p.s3.remove(&key);
    }
    p.s3.remove(&pointer(&p.b, &p.child, "gone"));
    assert_ok(&tick(&p.b, "lane", &p.child, &[ALWAYS]));
    assert!(p.s3.object(&pointer(&p.b, &p.child, "gone")).is_some());
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
    assert!(unread(&read).is_empty(), "{read}");
}

/// Two machines keep the workspace at the same path, so both know a session
/// `lane` there. The other one starts it anew and writes its pointer just
/// after this one's comparison has listed the pointers. The comparison knows
/// only the old session, and leaves the new one's pointer alone.
#[test]
fn a_comparison_never_replaces_a_pointer_written_since_its_listing() {
    let p = pair();
    assert_ok(&init(&p.b, "other", &p.child, &[]));
    let twin = Home {
        ws: p.b.ws.clone(),
        ..Home::new(&p.s3, "machine-c")
    };
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .arg(p.b.home.join(".koto"))
        .arg(&twin.home)
        .status()
        .unwrap();
    assert!(copied.success());

    let old = lane(&p);
    let own = format!("{}/lane/", workspace_prefix(&p.b.ws));
    for key in p.s3.keys_under(&own) {
        p.s3.remove(&key);
    }
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    assert_ok(&init(&twin, "lane", &p.child, &[]));
    let new = twin.ask("lane", "new-q", "person:owner");
    assert_ne!(old, new);
    let there = || p.s3.object(&key).map(|b| String::from_utf8(b).unwrap());
    let good = there().expect("the new session's pointer");
    assert!(listed(&p, &new));

    let kept =
        p.b.home
            .join(".koto/sessions")
            .join(&p.child)
            .join("ctx/koto/holds/lane");
    for copy in [true, false] {
        if !copy {
            std::fs::remove_file(&kept).unwrap();
        }
        p.s3.remove(&key);
        p.s3.put_after("LIST", &holds_root(&p.b, &p.child), &key, good.as_bytes());
        p.s3.clear_requests();
        let out = tick(&p.b, "other", &p.child, &[ALWAYS]);
        assert_ok(&out);
        assert!(told(&out).is_empty(), "copy {copy}: {}", out.stderr);
        // The write was sent, so it's the bucket that refused it.
        assert!(asked(&p.s3, &p.b, &p.child).1 > 0, "copy {copy}");
        assert_eq!(there().as_ref(), Some(&good), "copy {copy}");
        assert!(listed(&p, &new), "copy {copy}");
        // The old session isn't recorded here as one whose pointer went up.
        assert_eq!(kept.exists(), copy);
    }
}

/// A bucket that has no conditional writes gets a lost pointer all the same.
#[test]
fn a_bucket_without_conditional_writes_gets_the_lost_pointer_too() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&init(&p.b, "other", &p.child, &[]));
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    p.s3.refuse_if_none_match();
    let out = tick(&p.b, "other", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(listed(&p, &q));
}

/// koto refuses to write below a holds directory that is a symlink until
/// somebody repairs it. `koto init` promises no later write, and the
/// comparison at the next tick names the folder.
#[test]
fn a_holds_folder_that_is_a_symlink_is_named_by_the_tick_and_not_called_owed() {
    let p = pair();
    lane(&p);
    let holds =
        p.b.home
            .join(".koto/sessions")
            .join(&p.child)
            .join("ctx/koto/holds");
    let aside = p.b.home.join("aside");
    std::fs::rename(&holds, &aside).unwrap();
    std::os::unix::fs::symlink(&aside, &holds).unwrap();
    let out = init(&p.b, "other", &p.child, &[]);
    assert_ok(&out);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    let out = tick(&p.b, "other", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    let line = told(&out)[0];
    assert!(line.contains("1 of the 2 sessions"), "{line}");
    let named = format!("{} is a symlink", holds.display());
    assert!(line.contains(&named), "{line}");
}

/// A holds folder koto can open and not write to keeps only this home's copy
/// away. The bucket gets the pointer, and there's nothing to report.
#[test]
fn a_holds_folder_that_is_read_only_keeps_no_pointer_from_the_bucket() {
    use std::os::unix::fs::PermissionsExt;
    let p = pair();
    lane(&p);
    let holds =
        p.b.home
            .join(".koto/sessions")
            .join(&p.child)
            .join("ctx/koto/holds");
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    let mode = |bits| std::fs::set_permissions(&holds, PermissionsExt::from_mode(bits)).unwrap();
    mode(0o500);
    let out = open_again(&p.b, "child", &[ALWAYS]);
    mode(0o700);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.object(&key).is_some());
}

#[test]
fn a_refused_pointer_is_named_by_init_and_written_by_the_next_tick() {
    let p = pair();
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.fail("PUT", &key, 403);
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    let answer = out.json();
    assert_eq!(answer["name"], "lane", "{answer}");
    let owed = answer["pointer_owed"].as_object().unwrap();
    assert_eq!(owed.keys().collect::<Vec<_>>(), ["anchor", "reason"]);
    assert_eq!(owed["anchor"], p.child.as_str());
    assert!(owed["reason"].as_str().unwrap().contains(&key), "{answer}");
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    let q = p.b.ask("lane", "lane-q", "person:owner");
    assert!(!listed(&p, &q));

    // Still refused: the tick does its work and says so.
    let out = tick(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert_eq!(out.json()["state"], "work", "{}", out.stdout);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);

    p.s3.clear_faults();
    let out = tick(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(listed(&p, &q));
}

#[test]
fn an_init_whose_pointer_is_written_names_none() {
    let p = pair();
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
}

/// Each way `koto init` prints an answer, with the pointer refused.
#[test]
fn every_way_through_init_still_prints_its_answer_when_the_pointer_is_refused() {
    let p = pair();
    let refuse = |name: &str| p.s3.fail("PUT", &pointer(&p.b, &p.child, name), 403);
    let check = |what: &str, out: &Out| {
        assert_eq!(out.code, Some(0), "{what}: {}\n{}", out.stdout, out.stderr);
        let answer = out.json();
        assert_eq!(answer["pointer_owed"]["anchor"], p.child.as_str(), "{what}");
        assert_eq!(told(out).len(), 1, "{what}: {}", out.stderr);
    };

    refuse("plain");
    check("--template", &init(&p.b, "plain", &p.child, &[]));

    // With an entry flag: created, then attached. An attach has printed its
    // answer by then, so only the warning names the pointer.
    refuse("entry");
    check(
        "--attach-live, created",
        &init(&p.b, "entry", &p.child, &["--attach-live"]),
    );
    let out = init(&p.b, "entry", &p.child, &["--attach-live"]);
    assert_ok(&out);
    assert_eq!(out.json()["outcome"], "attached", "{}", out.stdout);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);

    refuse("piped");
    let mut child =
        p.b.command_env(
            &[("KOTO_ANCHOR", &p.child)],
            &["init", "piped", "--from-stdin"],
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(WAITING.as_bytes()).unwrap();
    drop(stdin);
    let o = child.wait_with_output().unwrap();
    let out = Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    };
    check("--from-stdin", &out);

    refuse("after");
    check(
        "--supersede",
        &p.b.continues_run(&p.child, "after", "plain"),
    );
}

/// A supersede whose predecessor lost a line, with the pointer refused, names
/// both in its answer and on stderr. The lost line comes first: the pointer
/// can wait for the bucket, and a command killed then has said it.
#[test]
fn a_supersede_names_a_lost_line_and_a_refused_pointer() {
    let p = pair();
    assert_ok(&init(&p.b, "plain", &p.child, &[]));
    let log = p.b.home.join(".koto/sessions/plain/koto-plain.state.jsonl");
    let half = br#"{"seq":9,"timestamp":"2026-12-27T00:00:"#;
    let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    file.write_all(half).unwrap();
    drop(file);
    assert_ok(&p.b.run_env(&[], &["session", "flush", "plain"]));

    p.s3.fail("PUT", &pointer(&p.b, &p.child, "after"), 403);
    let out = p.b.continues_run(&p.child, "after", "plain");
    assert_ok(&out);
    let answer = out.json();
    assert_eq!(answer["outcome"], "superseded", "{answer}");
    assert_eq!(answer["tail_cut"]["bytes"], half.len(), "{answer}");
    assert_eq!(answer["pointer_owed"]["anchor"], p.child.as_str());
    let owed = told(&out);
    assert_eq!(owed.len(), 1, "{}", out.stderr);
    let lost = out.stderr.find("unfinished").expect(&out.stderr);
    let pointer = out.stderr.find(owed[0]).unwrap();
    assert!(lost < pointer, "{}", out.stderr);
}

#[test]
fn init_answers_soon_when_the_bucket_never_answers_for_the_pointer() {
    let p = pair();
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.stall("PUT", &key, Duration::from_secs(40));
    let started = Instant::now();
    let out = init(&p.b, "lane", &p.child, &[]);
    let took = started.elapsed();
    assert_ok(&out);
    assert_eq!(out.json()["pointer_owed"]["anchor"], p.child.as_str());
    assert!(took < Duration::from_secs(20), "it took {took:?}");
}

/// The version floor is raised above this koto after init's own writes and
/// before its pointer, which is the only write it refuses. The session is
/// there, so init answers as for any refused pointer. Lowered again, the floor
/// lets the link after the answer through, and init exits 0. Left in place, it
/// refuses the link, and init has answered by the time it ends with exit 3.
#[test]
fn a_floor_raised_just_before_the_pointer_leaves_it_owed_and_the_answer_printed() {
    const FLOOR: &str = "koto-floor.";
    const RAISED: &str = "koto-floor.v1.999.0.0";
    for lowered in [true, false] {
        let p = pair();
        // See a_slow_lookup_of_the_anchor_leaves_the_pointer_its_own_time: the
        // lookup is then the last request before the pointer.
        assert_ok(&init(&p.b, "first", &p.child, &[]));
        let lookup = anchor_to_look_up(&p);
        // What init's own writes heard of the floor is out of date by the end
        // of the lookup, so the pointer asks. What the pointer heard isn't,
        // when the link goes up.
        let slow = Duration::from_secs(3);
        p.s3.hold("LIST", &lookup, slow);
        p.s3.put_after("LIST", &lookup, RAISED, b"{}");
        p.s3.hold_after(("LIST", &lookup), "LIST", FLOOR, slow);
        p.s3.clear_requests();
        let template = template(&p.b);
        let env = [
            ("KOTO_ANCHOR", p.child.as_str()),
            ("KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS", "2"),
        ];
        let child =
            p.b.command_env(&env, &["init", "lane", "--template", &template])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
        // The pointer's own question has been handled and waits for its reply.
        let asked_after_lookup = || {
            let requests = p.s3.requests();
            let of = |r: &fake_s3::Request, prefix: &str| r.list_prefix.as_deref() == Some(prefix);
            requests
                .iter()
                .position(|r| of(r, &lookup))
                .is_some_and(|at| requests[at..].iter().any(|r| of(r, FLOOR)))
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !asked_after_lookup() {
            assert!(Instant::now() < deadline, "the pointer asked for no floor");
            std::thread::sleep(Duration::from_millis(20));
        }
        if lowered {
            p.s3.remove(RAISED);
        }
        let o = child.wait_with_output().unwrap();
        let stdout = String::from_utf8(o.stdout).unwrap();
        let stderr = String::from_utf8(o.stderr).unwrap();

        let answer: Value = serde_json::from_str(&stdout).expect(&stdout);
        assert_eq!(answer["name"], "lane", "lowered {lowered}: {answer}");
        assert_eq!(answer["pointer_owed"]["anchor"], p.child.as_str());
        let reason = answer["pointer_owed"]["reason"].as_str().unwrap();
        assert!(reason.contains("version_floor_unmet"), "{reason}");
        assert!(stderr.contains("warning"), "{stderr}");
        let code = if lowered { 0 } else { 3 };
        assert_eq!(o.status.code(), Some(code), "{stderr}");
        let link_is_there = p.s3.object(&link(&p.b, &p.child, "lane")).is_some();
        assert_eq!(link_is_there, lowered, "{stderr}");

        // The session is there, and the next tick sends what is missing.
        assert_ok(&p.b.run(&["status", "lane"]));
        p.s3.remove(RAISED);
        let anew = [ALWAYS, ("KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS", "0")];
        assert_ok(&tick(&p.b, "lane", &p.child, &anew));
        assert!(p.s3.object(&link(&p.b, &p.child, "lane")).is_some());
        assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
    }
}

/// The held-by link of `workflow` of `home` to `anchor`, in the bucket.
fn link(home: &Home, anchor: &str, workflow: &str) -> String {
    let p = workspace_prefix(&home.ws);
    format!("{p}/{workflow}/ctx/koto/links/held-by/{anchor}")
}

/// `koto init lane` under the child anchor of `p`, started and not waited for.
fn start_init(p: &Pair) -> std::process::Child {
    let template = template(&p.b);
    p.b.command_env(
        &[("KOTO_ANCHOR", &p.child)],
        &["init", "lane", "--template", &template],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .unwrap()
}

/// The link is on this home's disk before the pointer is sent. So a `koto
/// init` that is killed while the bucket holds the pointer up leaves a
/// session this home lists under the anchor, and the next comparison writes
/// its pointer, whichever command makes that.
#[test]
fn an_init_killed_while_its_pointer_goes_up_leaves_a_session_the_anchor_holds() {
    for reopen in [false, true] {
        let p = pair();
        assert_ok(&init(&p.b, "other", &p.child, &[]));
        let key = pointer(&p.b, &p.child, "lane");
        p.s3.hold("PUT", &key, Duration::from_secs(60));
        let mut child = start_init(&p);
        let deadline = Instant::now() + Duration::from_secs(30);
        while p.s3.object(&key).is_none() {
            assert!(Instant::now() < deadline, "no pointer was sent");
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        // As if it never arrived.
        p.s3.remove(&key);

        let q = p.b.ask("lane", "lane-q", "person:owner");
        let read = p.b.fleet_read(&p.child);
        assert_eq!(identities(&read), [q.as_str()], "reopen {reopen}: {read}");
        assert!(!listed(&p, &q));
        assert_ok(&if reopen {
            open_again(&p.b, "child", &[ALWAYS])
        } else {
            tick(&p.b, "other", &p.child, &[ALWAYS])
        });
        assert!(listed(&p, &q), "reopen {reopen}");
    }
}

/// The link goes up after the answer, so a bucket that is slow to take it
/// doesn't hold the answer up.
#[test]
fn init_answers_before_the_bucket_takes_its_link() {
    use std::io::BufRead;
    let p = pair();
    let key = link(&p.b, &p.child, "lane");
    p.s3.stall("PUT", &key, Duration::from_secs(40));
    let started = Instant::now();
    let mut child = start_init(&p);
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let took = started.elapsed();
    child.kill().unwrap();
    child.wait().unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(answer["name"], "lane", "{answer}");
    assert!(answer.get("pointer_owed").is_none(), "{answer}");
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
}

/// An init that ends with exit 3 sends no pointer, and the next tick under the
/// anchor writes it.
#[test]
fn an_init_the_bucket_refuses_sends_no_pointer() {
    let p = pair();
    let key = pointer(&p.b, &p.child, "lane");
    let log = format!("{}/lane/koto-lane.state.jsonl", workspace_prefix(&p.b.ws));
    p.s3.fail("PUT", &log, 403);
    p.s3.clear_requests();
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_eq!(out.code, Some(3), "{}{}", out.stdout, out.stderr);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.requests().iter().all(|r| r.key != key));

    p.s3.clear_faults();
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(p.s3.object(&key).is_some());
}

/// Asserts that the bucket has all of `lane` that home B has, and that home B
/// counts nothing of it as owed.
#[track_caller]
fn assert_nothing_owed(p: &Pair) {
    let dir = p.b.home.join(".koto/sessions/lane");
    if let Ok(text) = std::fs::read_to_string(dir.join("cloud-ctx-owed.json")) {
        let owed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(owed["keys"], json!({}), "{owed}");
    }
    let log = "koto-lane.state.jsonl";
    let there =
        p.s3.object(&format!("{}/lane/{log}", workspace_prefix(&p.b.ws)));
    let here = std::fs::read(dir.join(log)).unwrap();
    assert!(there == Some(here), "the logs differ");
}

/// Without a fault everything is in the bucket once init has ended: the
/// link, or both of them when `KOTO_ANCHOR` names a closed anchor with a
/// successor, and the one pointer, under the live anchor.
#[test]
fn an_init_without_a_fault_leaves_its_links_in_the_bucket_and_owes_nothing() {
    let p = pair();
    assert_ok(&init(&p.b, "lane", &p.child, &[]));
    assert!(p.s3.object(&link(&p.b, &p.child, "lane")).is_some());
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
    assert_nothing_owed(&p);

    let p = pair();
    let first = p.b.anchor_with("seat", &[], &["--observed-key=k1"]);
    p.b.close("seat", "k1");
    assert_ok(&open_again(&p.b, "seat", &[]));
    let successor = format!("{first}-s2");
    assert_ok(&init(&p.b, "lane", &first, &[]));
    for anchor in [&first, &successor] {
        assert!(
            p.s3.object(&link(&p.b, anchor, "lane")).is_some(),
            "{anchor}"
        );
    }
    assert!(p.s3.object(&pointer(&p.b, &first, "lane")).is_none());
    assert!(p.s3.object(&pointer(&p.b, &successor, "lane")).is_some());
    assert_nothing_owed(&p);
}

/// A link that can't be written on this host costs a warning, and neither
/// the answer nor the pointer. A file lies where the new session's links
/// folder goes.
#[test]
fn a_link_that_cannot_be_written_here_does_not_stop_the_pointer() {
    let p = pair();
    let links = p.b.home.join(".koto/sessions/lane/ctx/koto/links");
    std::fs::create_dir_all(links.parent().unwrap()).unwrap();
    std::fs::write(&links, "in the way").unwrap();
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    assert_eq!(out.stderr.matches("warning").count(), 1, "{}", out.stderr);
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
}

/// A second home of home B's workspace, on a host of its own.
fn second_home(p: &Pair) -> Home {
    home_beside_b(p, "machine-c", "id-of-c")
}

/// A home of its own, named `machine`, in home B's workspace.
fn home_beside_b(p: &Pair, machine: &str, id: &str) -> Home {
    let mut c = Home::new(&p.s3, machine);
    c.ws = p.b.ws.clone();
    c.cache = p.b.cache.clone();
    std::fs::create_dir_all(c.home.join(".koto")).unwrap();
    std::fs::write(
        c.home.join(".koto/config.toml"),
        format!("[machine]\nid = \"{id}\"\n"),
    )
    .unwrap();
    c
}

/// Attaching to a session another home works on leaves that home's copy in
/// step with the bucket, also while the bucket is slow to take the link: the
/// attach writes nothing of it here before it is sent.
#[test]
fn an_attach_with_a_slow_link_does_not_stop_another_home_of_the_session() {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "lane", "--template", &template]));
    assert_ok(&p.b.run(&["next", "lane", "--no-cleanup"]));
    let c = second_home(&p);

    let key = link(&p.b, &p.child, "lane");
    p.s3.hold("PUT", &key, Duration::from_secs(8));
    let mut attach =
        p.b.command_env(
            &[("KOTO_ANCHOR", &p.child)],
            &["init", "lane", "--template", &template, "--attach-live"],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while p.s3.object(&key).is_none() {
        assert!(Instant::now() < deadline, "no link was sent");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_ok(&c.run(&["next", "lane", "--no-cleanup"]));
    assert!(attach.try_wait().unwrap().is_none(), "the attach was over");
    assert!(attach.wait().unwrap().success());

    let go = r#"{"go":"yes"}"#;
    let out = c.run(&["next", "lane", "--no-cleanup", "--with-data", go]);
    assert_ok(&out);
    assert_eq!(out.json()["state"], "done", "{}", out.stdout);
}

/// The command that makes `after` supersede `plain`.
fn supersede(template: &str) -> [&str; 7] {
    [
        "init",
        "after",
        "--template",
        template,
        "--continues",
        "plain",
        "--supersede",
    ]
}

/// `koto init --supersede` run a second time finds the successor there, and
/// another home may be working on it. So it holds it as an attach does: it
/// writes no link here that isn't sent at once, also while the bucket is slow
/// to take the pointer.
#[test]
fn a_repeated_supersede_does_not_stop_another_home_of_the_successor() {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "plain", "--template", &template]));
    assert_ok(&p.b.run(&supersede(&template)));
    let c = second_home(&p);
    let stderr = repeat_while_another_home_finishes(&p, &c, &template);
    assert_eq!(stderr, "");
}

/// The same when the repeat's first look for the successor gets no answer and
/// only the one before the create finds it. A third home made it, so this one
/// has no copy that would answer the first look. The maker isn't the home that
/// ticks it either: a home that already has a copy can be refused a tick after
/// another home's write, whatever the repeat does.
#[test]
fn a_repeated_supersede_that_finds_the_successor_late_does_not_stop_its_home() {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "plain", "--template", &template]));
    let maker = home_beside_b(&p, "machine-d", "id-of-d");
    assert_ok(&maker.run(&supersede(&template)));
    let c = second_home(&p);
    let state = format!("{}/after/koto-after.state.jsonl", workspace_prefix(&p.b.ws));
    assert!(p.s3.object(&state).is_some());
    p.s3.clear_requests();
    // One look: rust-s3 asks a second time by itself.
    p.s3.fail_times("HEAD", &state, 503, 2);
    let stderr = repeat_while_another_home_finishes(&p, &c, &template);
    // The failed look is said, and nothing else.
    assert!(
        stderr.starts_with("koto: checking whether the bucket holds session 'after' failed"),
        "{stderr}"
    );
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let looks =
        p.s3.requests()
            .iter()
            .filter(|r| r.method == "HEAD" && r.key == state)
            .count();
    assert!(
        looks > 2,
        "{looks} requests: no look came after the failed one"
    );
}

/// Home B supersedes `plain` with `after`, and its first look for `after` gets
/// no answer. The bucket holds an `after` of another home, which `prepare`
/// sets up. The command must end with `exit` and `code` and put nothing into
/// that session. Returns its answer.
#[track_caller]
fn refused_at_the_second_look(prepare: impl Fn(&Pair, &str), exit: i32, code: &str) -> Value {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "plain", "--template", &template]));
    prepare(&p, &template);
    let own = format!("{}/after/", workspace_prefix(&p.b.ws));
    let state = format!("{own}koto-after.state.jsonl");
    let there = || -> Vec<(String, Option<Vec<u8>>)> {
        let keys = p.s3.keys_under(&own).into_iter();
        keys.map(|k| (k.clone(), p.s3.object(&k))).collect()
    };
    let before = there();
    assert!(before.iter().any(|(k, _)| *k == state), "no session there");
    // One look: rust-s3 asks a second time by itself.
    p.s3.fail_times("HEAD", &state, 503, 2);
    let out =
        p.b.run_env(&[("KOTO_ANCHOR", &p.child)], &supersede(&template));
    assert_eq!(out.code, Some(exit), "{}\n{}", out.stdout, out.stderr);
    let answer = out.json();
    assert_eq!(answer["code"], code, "{answer}");
    assert!(there() == before, "the other session was written into");
    let holds = p.s3.object(&pointer(&p.b, &p.child, "after"));
    assert!(holds.is_none(), "a pointer names the other session");
    answer
}

/// A session of the successor's name that only the second look finds isn't
/// the successor when its session id isn't the one the fence names. This run
/// wrote the fence.
#[test]
fn a_supersede_that_finds_another_session_late_writes_nothing_into_it() {
    let another = |p: &Pair, template: &str| {
        let maker = home_beside_b(p, "machine-d", "id-of-d");
        assert_ok(&maker.run(&["init", "after", "--template", template]));
    };
    let answer = refused_at_the_second_look(another, 2, "session_exists");
    assert_eq!(answer["fenced"], "plain", "{answer}");
}

/// The same when an earlier run wrote the fence: its successor is gone, and
/// another session has the name.
#[test]
fn a_repeated_supersede_that_finds_another_session_late_writes_nothing_into_it() {
    let another = |p: &Pair, template: &str| {
        let maker = home_beside_b(p, "machine-d", "id-of-d");
        assert_ok(&maker.run(&supersede(template)));
        let own = format!("{}/after/", workspace_prefix(&p.b.ws));
        for key in p.s3.keys_under(&own) {
            p.s3.remove(&key);
        }
        let other = home_beside_b(p, "machine-e", "id-of-e");
        assert_ok(&other.run(&["init", "after", "--template", template]));
    };
    let answer = refused_at_the_second_look(another, 2, "session_exists");
    assert_eq!(answer["fenced"], "plain", "{answer}");
}

/// A session id that can't be read settles nothing: the session is neither
/// taken for the successor nor called another one.
#[test]
fn a_supersede_that_cannot_read_a_late_found_session_writes_nothing_into_it() {
    let unreadable = |p: &Pair, template: &str| {
        let maker = home_beside_b(p, "machine-d", "id-of-d");
        assert_ok(&maker.run(&supersede(template)));
        let state = format!("{}/after/koto-after.state.jsonl", workspace_prefix(&p.b.ws));
        p.s3.fail("GET", &state, 403);
    };
    let answer = refused_at_the_second_look(unreadable, 3, "persistence_error");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("session id couldn't be read"), "{error}");
}

/// A key only the test writes, to end a [`FakeS3::gather`] by hand.
const RELEASE: &str = "release";

/// Write [`RELEASE`] by a request, since a gather counts only those.
fn release(s3: &FakeS3) {
    let endpoint = s3.endpoint();
    let (host, id) = endpoint["http://".len()..].split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(host).unwrap();
    let put = format!("PUT /{id}/{}/{RELEASE} HTTP/1.1\r\n", s3.bucket());
    write!(stream, "{put}Content-Length: 0\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}

/// The successor can be there at the second look although this run wrote the
/// fence: while it still waits for the fence's answer, another home runs the
/// same command and creates the session that fence names. Both succeed.
#[test]
fn a_supersede_that_finds_its_successor_late_goes_on() {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "plain", "--template", &template]));
    let ws = workspace_prefix(&p.b.ws);
    let plain = format!("{ws}/plain/koto-plain.state.jsonl");
    let unfenced = p.s3.object(&plain).unwrap();
    // The fence's answer waits until the other home is through.
    p.s3.gather("PUT", &[plain.clone(), RELEASE.to_string()]);
    let mut first =
        p.b.command_env(&[("KOTO_ANCHOR", &p.child)], &supersede(&template))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while p.s3.object(&plain).unwrap() == unfenced {
        assert!(Instant::now() < deadline, "no fence was sent");
        std::thread::sleep(Duration::from_millis(20));
    }
    let other = home_beside_b(&p, "machine-d", "id-of-d");
    let out = other.run(&supersede(&template));
    assert_ok(&out);
    assert_eq!(out.json()["outcome"], "unchanged", "{}", out.stdout);
    assert!(first.try_wait().unwrap().is_none(), "the first was over");
    release(&p.s3);

    let o = first.wait_with_output().unwrap();
    let stderr = String::from_utf8(o.stderr).unwrap();
    let stdout = String::from_utf8(o.stdout).unwrap();
    assert_eq!(o.status.code(), Some(0), "{stdout}\n{stderr}");
    let answer: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(answer["outcome"], "superseded", "{answer}");
    assert!(p.s3.object(&pointer(&p.b, &p.child, "after")).is_some());
}

/// Home B supersedes `plain` with `after` again under an anchor. While its
/// pointer is held up, home `c` finishes `after`. Both must succeed and agree
/// on the session afterwards. Returns what the repeat said on stderr.
fn repeat_while_another_home_finishes(p: &Pair, c: &Home, template: &str) -> String {
    let key = pointer(&p.b, &p.child, "after");
    p.s3.hold("PUT", &key, Duration::from_secs(4));
    let again =
        p.b.command_env(&[("KOTO_ANCHOR", &p.child)], &supersede(template))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while p.s3.object(&key).is_none() {
        assert!(Instant::now() < deadline, "no pointer was sent");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The other home finishes the successor while the pointer is held up.
    let go = r#"{"go":"yes"}"#;
    let out = c.run(&["next", "after", "--no-cleanup", "--with-data", go]);
    assert_ok(&out);
    assert_eq!(out.json()["state"], "done", "{}", out.stdout);
    let o = again.wait_with_output().unwrap();
    let stderr = String::from_utf8(o.stderr).unwrap();
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    let answer: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(answer["outcome"], "unchanged", "{answer}");
    assert!(answer.get("pointer_owed").is_none(), "{answer}");

    // Both homes still agree on it.
    assert!(p.s3.object(&link(&p.b, &p.child, "after")).is_some());
    for home in [&p.b, c] {
        let out = home.run(&["status", "after"]);
        assert_ok(&out);
        assert_eq!(out.json()["current_state"], "done", "{}", out.stdout);
    }
    stderr
}

/// An attach has printed its answer by the time it sends the pointer, and no
/// tick may follow soon. So it waits for a bucket that takes its time, longer
/// than a tick would.
#[test]
fn an_attach_waits_for_a_bucket_that_is_slow_to_take_its_pointer() {
    let p = pair();
    let template = template(&p.b);
    assert_ok(&p.b.run(&["init", "lane", "--template", &template]));
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.hold("PUT", &key, Duration::from_secs(8));
    let out = init(&p.b, "lane", &p.child, &["--attach-live"]);
    assert_ok(&out);
    assert_eq!(out.json()["outcome"], "attached", "{}", out.stdout);
    assert_eq!(out.stderr, "");
    assert!(p.s3.object(&key).is_some());
    // This home has a copy only of a pointer the bucket confirmed.
    let copy = format!(".koto/sessions/{}/ctx/koto/holds/lane", p.child);
    assert!(p.b.home.join(copy).is_file());
}

/// A link the bucket refuses costs a warning, and neither the answer, the
/// exit code nor the pointer. The next tick sends it.
#[test]
fn a_refused_link_is_a_warning_and_goes_up_with_the_next_tick() {
    let p = pair();
    let key = link(&p.b, &p.child, "lane");
    p.s3.fail("PUT", &key, 403);
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    assert_eq!(out.json()["name"], "lane", "{}", out.stdout);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    let warning = format!(
        "context upload 'koto/links/held-by/{}': Got HTTP 403",
        p.child
    );
    assert!(out.stderr.contains(&warning), "{}", out.stderr);
    assert!(p.s3.object(&key).is_none());
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());

    p.s3.clear_faults();
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(p.s3.object(&key).is_some());
}

#[test]
fn a_complete_comparison_costs_one_listing_and_is_not_repeated_at_once() {
    let p = pair();
    for name in ["one", "two", "three"] {
        assert_ok(&init(&p.b, name, &p.child, &[]));
    }
    p.s3.clear_requests();
    assert_ok(&tick(&p.b, "one", &p.child, &[]));
    assert_eq!(asked(&p.s3, &p.b, &p.child), (1, 0));
    p.s3.clear_requests();
    assert_ok(&tick(&p.b, "one", &p.child, &[]));
    assert_ok(&open_again(&p.b, "child", &[]));
    assert_eq!(asked(&p.s3, &p.b, &p.child), (0, 0));
    // A window of 0 compares every time.
    assert_ok(&tick(&p.b, "one", &p.child, &[ALWAYS]));
    assert_eq!(asked(&p.s3, &p.b, &p.child), (1, 0));
}

#[test]
fn an_anchor_that_holds_nothing_asks_the_bucket_nothing() {
    let p = pair();
    p.s3.clear_requests();
    assert_ok(&open_again(&p.b, "child", &[ALWAYS]));
    assert_eq!(asked(&p.s3, &p.b, &p.child), (0, 0));
}

#[test]
fn a_stamp_that_cant_be_read_or_lies_in_the_future_makes_a_comparison_due() {
    let p = pair();
    lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    let path = stamp(&p.b, &p.child);
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["complete"], true, "{written}");
    let mut ahead = written.clone();
    ahead["checked_at_ms"] = (written["checked_at_ms"].as_u64().unwrap() + 86_400_000).into();
    for bytes in [b"{not json".to_vec(), serde_json::to_vec(&ahead).unwrap()] {
        std::fs::write(&path, &bytes).unwrap();
        p.s3.remove(&key);
        assert_ok(&tick(&p.b, "lane", &p.child, &[]));
        assert!(
            p.s3.object(&key).is_some(),
            "nothing was compared after {}",
            String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn a_listing_that_fails_is_said_and_leaves_the_tick_as_it_is() {
    let p = pair();
    lane(&p);
    let usual = tick(&p.b, "lane", &p.child, &[]);
    assert_ok(&usual);
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    p.s3.fail("LIST", &holds_root(&p.b, &p.child), 403);
    let out = tick(&p.b, "lane", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(out.json(), usual.json());
    let lines = told(&out);
    assert_eq!(lines.len(), 1, "{}", out.stderr);
    assert!(lines[0].contains("could not tell"), "{}", lines[0]);
    assert!(lines[0].contains(&p.child), "{}", lines[0]);
    // Not taken for a complete one.
    let written: Value =
        serde_json::from_slice(&std::fs::read(stamp(&p.b, &p.child)).unwrap()).unwrap();
    assert_eq!(written["complete"], false, "{written}");
    // An answer that isn't a listing says no more than one that fails.
    p.s3.clear_faults();
    p.s3.garble_listing(&holds_root(&p.b, &p.child));
    let out = tick(&p.b, "lane", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    assert!(told(&out)[0].contains("could not tell"), "{}", out.stderr);

    p.s3.clear_faults();
    let out = tick(&p.b, "lane", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.object(&key).is_some());
}

#[test]
fn a_write_the_comparison_is_refused_is_counted_and_tried_again() {
    let p = pair();
    lane(&p);
    assert_ok(&init(&p.b, "other", &p.child, &[]));
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    p.s3.fail("PUT", &key, 403);
    let out = tick(&p.b, "other", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    assert!(
        out.stderr
            .contains(&format!("1 of the 2 sessions anchor '{}'", p.child)),
        "{}",
        out.stderr
    );
    p.s3.clear_faults();
    assert_ok(&tick(&p.b, "other", &p.child, &[ALWAYS]));
    assert!(p.s3.object(&key).is_some());
}

/// The bucket refused one pointer, so another may be missing too: the next
/// tick doesn't rely on the comparison before.
#[test]
fn a_refused_pointer_makes_the_next_comparison_due() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(!listed(&p, &q), "a complete comparison didn't stand");

    p.s3.fail("PUT", &pointer(&p.b, &p.child, "next"), 403);
    assert_ok(&init(&p.b, "next", &p.child, &[]));
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(listed(&p, &q));
}

/// A session goes on in a second home of the same workspace, which closes
/// its question and raises another. The first home still has its folder and
/// its link. The pointer it writes again shows what the bucket has, not that
/// old copy.
#[test]
fn a_session_that_went_on_in_another_home_is_listed_as_the_bucket_has_it() {
    let p = pair();
    let first = lane(&p);
    let (_, id) = first.split_once('/').unwrap();
    let mut c = Home::new(&p.s3, "machine-c");
    c.ws = p.b.ws.clone();
    // The run's compiled template, which a home needs to go on with it.
    c.cache = p.b.cache.clone();
    assert_ok(&c.run(&["next", "lane", "--no-cleanup"]));
    let moot = [
        "decisions",
        "moot",
        "lane",
        id,
        "--in",
        "lane",
        "--by",
        "session",
        "--reason",
        "settled",
    ];
    assert_ok(&c.run(&moot));
    let second = c.ask("lane", "second-q", "person:owner");
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    assert_ok(&open_again(&p.b, "child", &[]));
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [second], "{read}");
}

/// A session ticked under one anchor and then under another holds a link to
/// each. Each anchor's comparison counts it, the read finds it by either,
/// and lists it once.
#[test]
fn a_session_held_by_two_anchors_is_compared_for_each_and_listed_once() {
    let p = pair();
    let q = lane(&p);
    let second = p.b.child_of("second", &p.top, &p.a, &p.s3);
    assert_ok(&tick(&p.b, "lane", &second, &[]));
    let keys = [&p.child, &second].map(|a| pointer(&p.b, a, "lane"));
    for key in &keys {
        assert!(p.s3.object(key).is_some(), "{key}");
        p.s3.remove(key);
    }
    assert_ok(&open_again(&p.b, "child", &[ALWAYS]));
    assert!(p.s3.object(&keys[0]).is_some());
    assert!(p.s3.object(&keys[1]).is_none());
    assert_ok(&open_again(&p.b, "second", &[ALWAYS]));
    assert!(p.s3.object(&keys[1]).is_some());
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
}

/// An older koto wrote a pointer under the prefix of the directory the
/// command ran in. It leads to no session, and the right one beside it does.
#[test]
fn a_pointer_under_another_prefix_neither_lists_twice_nor_stays_unread() {
    let p = pair();
    let q = lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    let body = p.s3.object(&key).unwrap();
    let wrong = format!("{}0123456789abcdef/lane", holds_root(&p.b, &p.child));
    p.s3.remove(&key);
    p.s3.put(&wrong, &body);
    let read = p.a.fleet_read(&p.top);
    assert!(identities(&read).is_empty(), "{read}");
    assert_ok(&tick(&p.b, "lane", &p.child, &[ALWAYS]));
    assert!(p.s3.object(&key).is_some());
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
    assert!(unread(&read).is_empty(), "{read}");
}

/// The pointer names the prefix the session's header records, whatever
/// directory the tick that writes it runs in.
#[test]
fn a_tick_from_a_folder_below_the_workspace_writes_the_sessions_own_prefix() {
    let p = pair();
    let below = p.b.ws.join("below");
    std::fs::create_dir_all(&below).unwrap();
    let q = lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    let mirror = p.b.home.join(".koto/sessions").join(&p.child);
    std::fs::remove_file(mirror.join("ctx/koto/holds/lane")).unwrap();
    let out =
        p.b.command_env(
            &[("KOTO_ANCHOR", &p.child)],
            &["next", "lane", "--no-cleanup"],
        )
        .current_dir(&below)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(p.s3.keys_under(&holds_root(&p.b, &p.child)), [key]);
    assert!(listed(&p, &q));
}

/// A run imported from another workspace, held here by a tick.
#[test]
fn an_imported_copys_lost_pointer_is_written_again() {
    let p = pair();
    let origin = Home::new(&p.s3, "machine-c");
    let away = origin.anchor("away", &[]);
    assert_ok(&init(&origin, "moved", &away, &[]));
    let from = origin.ws.to_str().unwrap();
    let env = [("KOTO_ANCHOR", p.child.as_str())];
    assert_ok(&p.b.run_env(
        &env,
        &[
            "session",
            "import",
            "moved",
            "--from",
            from,
            "--trust-template",
        ],
    ));
    assert_ok(&tick(&p.b, "moved", &p.child, &[]));
    let q = p.b.ask("moved", "moved-q", "person:owner");
    assert!(listed(&p, &q));
    p.s3.remove(&pointer(&p.b, &p.child, "moved"));
    assert!(!listed(&p, &q));
    assert_ok(&tick(&p.b, "moved", &p.child, &[ALWAYS]));
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [q], "{read}");
}

/// Under the local store there is no bucket to compare with, and nothing
/// new is said.
#[test]
fn the_local_store_compares_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let local = ("KOTO_SESSION_BACKEND", "local");
    let anchor = home.anchor("solo", &[local]);
    let template = template(&home);
    let out = home.run_env(
        &[local, ("KOTO_ANCHOR", &anchor)],
        &["init", "run", "--template", &template],
    );
    assert_ok(&out);
    assert!(out.json().get("pointer_owed").is_none(), "{}", out.stdout);
    let out = tick(&home, "run", &anchor, &[local, ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(!stamp(&home, &anchor).exists());
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}

/// The list `anchor` keeps of the anchors before it.
fn earlier_list(home: &Home, anchor: &str) -> PathBuf {
    stamp(home, anchor).with_file_name("cloud-holds-earlier.json")
}

/// The anchors on that list.
fn earlier_names(home: &Home, anchor: &str) -> Vec<String> {
    let bytes = std::fs::read(earlier_list(home, anchor)).unwrap();
    let list: Value = serde_json::from_slice(&bytes).unwrap();
    serde_json::from_value(list["anchors"].clone()).unwrap()
}

/// Home B's anchor `seat`, dispatched by A's top and closed, and the
/// question of the run it holds, whose pointer the bucket lost.
fn closed_seat(p: &Pair) -> (String, String) {
    let prefix = prefix_of(&p.s3, &p.a, &p.top);
    let env = [
        ("KOTO_DISPATCHER_ANCHOR", p.top.as_str()),
        ("KOTO_DISPATCHER_PREFIX", prefix.as_str()),
    ];
    let first =
        p.b.anchor_with("seat", &env, &["--observed-key=k1", PROCESS]);
    assert_ok(&init(&p.b, "seat-run", &first, &[]));
    let q = p.b.ask("seat-run", "seat-q", "person:owner");
    p.b.close("seat", "k1");
    p.s3.remove(&pointer(&p.b, &first, "seat-run"));
    (first, q)
}

/// The process `closed_seat`'s anchor was opened by. An open with the source
/// `clear` finds the anchor before it through this token.
const PROCESS: &str = "--process=host:1:1";

fn open_in_process(home: &Home, harness: &str, source: &str) -> Out {
    let harness = format!("--harness-session={harness}");
    let source = format!("--source={source}");
    home.run(&["session", "anchor", "open", PROCESS, &harness, &source])
}

/// The bucket refuses the successor's own log, so its open ends with exit 3
/// before anything is compared. The next open is an ordinary one, and still
/// finds the anchor before it.
#[test]
fn a_successor_whose_open_ended_early_still_compares_the_closed_anchor() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    let log = format!(
        "{}/anchor-cleared/koto-anchor-cleared.state.jsonl",
        workspace_prefix(&p.b.ws)
    );
    p.s3.fail("PUT", &log, 403);
    let out = open_in_process(&p.b, "cleared", "clear");
    assert_eq!(out.code, Some(3), "{}\n{}", out.stdout, out.stderr);
    let previous = format!("previous={first}\n");
    assert!(out.stdout.contains(&previous), "{}", out.stdout);
    assert!(!listed(&p, &q));

    p.s3.clear_faults();
    let out = open_again(&p.b, "cleared", &[ALWAYS]);
    assert_ok(&out);
    assert!(out.stdout.contains("opened=continued"), "{}", out.stdout);
    assert!(listed(&p, &q));
}

/// An anchor opened by an older koto has a successor and no list. Neither
/// does one whose list can't be read. Both are compared once, and after that
/// the bucket is asked nothing about them.
#[test]
fn an_anchor_succeeded_before_there_was_a_list_is_compared_once() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    assert_ok(&open_again(&p.b, "seat", &[]));
    let successor = format!("{first}-s2");
    assert_ok(&init(&p.b, "later-run", &successor, &[]));
    let list = earlier_list(&p.b, &successor);
    for unreadable in [false, true] {
        if unreadable {
            std::fs::write(&list, "{not json").unwrap();
        } else {
            let _ = std::fs::remove_file(&list);
            assert!(!list.exists());
        }
        p.s3.remove(&pointer(&p.b, &first, "seat-run"));
        assert!(!listed(&p, &q));
        assert_ok(&tick(&p.b, "later-run", &successor, &[]));
        assert!(listed(&p, &q), "unreadable list: {unreadable}");

        p.s3.clear_requests();
        assert_ok(&tick(&p.b, "later-run", &successor, &[ALWAYS]));
        assert_eq!(asked(&p.s3, &p.b, &successor), (1, 0));
        assert_eq!(asked(&p.s3, &p.b, &first), (0, 0));
    }
}

/// A `/clear` while the settings name another bucket opens the anchor after
/// the closed one there, and that settles nothing for the first bucket. The
/// anchor of the next `/clear`, back on the first one, still finds the closed
/// anchor through the one between, and compares it.
#[test]
fn an_anchor_opened_under_another_bucket_between_settles_nothing_for_this_one() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    let other = FakeS3::start("another-bucket");
    let endpoint = other.endpoint();
    let elsewhere = [
        ("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str()),
        ("KOTO_SESSION_CLOUD_BUCKET", other.bucket()),
    ];
    let clear = |env: &[(&str, &str)], harness: &str, previous: &str| {
        let harness = format!("--harness-session={harness}");
        let args = [
            "session",
            "anchor",
            "open",
            PROCESS,
            &harness,
            "--source=clear",
        ];
        let out = p.b.run_env(env, &args);
        assert_ok(&out);
        let previous = format!("previous={previous}\n");
        assert!(out.stdout.contains(&previous), "{}", out.stdout);
        out
    };
    clear(&elsewhere, "elsewhere", &first);
    assert!(earlier_list(&p.b, "anchor-elsewhere").exists());
    assert!(!listed(&p, &q));

    let out = clear(&[], "back", "anchor-elsewhere");
    let key = pointer(&p.b, &first, "seat-run");
    assert!(p.s3.object(&key).is_some(), "no pointer: {}", out.stderr);
    assert!(listed(&p, &q));
}

/// What came before an anchor isn't known while a log on the way can't be
/// read, so nothing is recorded as compared. Once it can, the first anchor
/// is found through the one between.
#[test]
fn a_log_that_cant_be_read_is_not_taken_for_the_first_anchors() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    assert_ok(&open_in_process(&p.b, "seat", "resume"));
    let between = format!("{first}-s2");
    let out = open_in_process(&p.b, "cleared", "clear");
    assert_ok(&out);
    let previous = format!("previous={between}\n");
    assert!(out.stdout.contains(&previous), "{}", out.stdout);
    let third = "anchor-cleared";
    assert_ok(&init(&p.b, "later-run", third, &[]));

    for anchor in [between.as_str(), third] {
        let _ = std::fs::remove_file(earlier_list(&p.b, anchor));
    }
    p.s3.remove(&pointer(&p.b, &first, "seat-run"));
    let log = earlier_list(&p.b, &between).with_file_name(format!("koto-{between}.state.jsonl"));
    let whole = std::fs::read_to_string(&log).unwrap();
    let (header, events) = whole.split_once('\n').unwrap();
    std::fs::write(&log, format!("{header}\n{}\n", &events[..40])).unwrap();
    assert_ok(&tick(&p.b, "later-run", third, &[ALWAYS]));
    assert!(!earlier_list(&p.b, third).exists());
    assert!(!listed(&p, &q));

    std::fs::write(&log, &whole).unwrap();
    assert_ok(&tick(&p.b, "later-run", third, &[ALWAYS]));
    assert!(listed(&p, &q));
}

/// Under `--offline` no pointer is compared or written, and nothing is
/// recorded as compared: the next ordinary command writes what is missing. A
/// tick sends no request at all. An open makes one, a listing of the anchor's
/// own folder that isn't part of the comparison.
#[test]
fn an_offline_command_under_an_anchor_compares_nothing() {
    let p = pair();
    let q = lane(&p);
    assert_ok(&tick(&p.b, "lane", &p.child, &[ALWAYS]));
    let compared = std::fs::read(stamp(&p.b, &p.child)).unwrap();
    p.s3.remove(&pointer(&p.b, &p.child, "lane"));
    let env = [("KOTO_ANCHOR", p.child.as_str()), ALWAYS];

    p.s3.clear_requests();
    let offline = ["--offline", "next", "lane", "--no-cleanup"];
    let out = p.b.run_env(&env, &offline);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.requests().is_empty(), "{:?}", p.s3.requests());
    // It records no comparison: the record is still that of the tick before.
    assert_eq!(std::fs::read(stamp(&p.b, &p.child)).unwrap(), compared);

    // Nothing is said either when the pointer isn't kept here.
    let mirror = p.b.home.join(".koto/sessions").join(&p.child);
    std::fs::remove_file(mirror.join("ctx/koto/holds/lane")).unwrap();
    let out = p.b.run_env(&env, &offline);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(p.s3.requests().is_empty(), "{:?}", p.s3.requests());

    let open = [
        "--offline",
        "session",
        "anchor",
        "open",
        "--harness-session=child",
        "--source=startup",
    ];
    let out = p.b.run_env(&[ALWAYS], &open);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert_only_own_listing(&p.s3, &p.b, &p.child);
    assert!(!stamp(&p.b, &p.child).exists());

    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(listed(&p, &q));
}

/// Make the anchor in `p.b` one that records no prefix and was opened one
/// folder up, so that its place in the bucket takes a lookup. The first
/// listing of it, whose prefix this returns, finds nothing, and the second
/// finds the anchor.
fn anchor_to_look_up(p: &Pair) -> String {
    let log = stamp(&p.b, &p.child).with_file_name(format!("koto-{}.state.jsonl", p.child));
    let text = std::fs::read_to_string(&log).unwrap();
    let (header, events) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    let above = p.b.ws.parent().unwrap();
    header["execution_dir"] = above.to_str().unwrap().into();
    header["origin"]["anchor"] = above.to_str().unwrap().into();
    let store = header["origin"]["store"].as_object_mut().unwrap();
    assert!(store.remove("prefix").is_some());
    std::fs::write(&log, format!("{header}\n{events}")).unwrap();
    format!("{}/{}/", workspace_prefix(above), p.child)
}

/// The lookup of the anchor takes longer than the 5 seconds a pointer has.
/// These start after it, so the pointer goes up all the same, at `koto init`
/// and at a tick.
#[test]
fn a_slow_lookup_of_the_anchor_leaves_the_pointer_its_own_time() {
    let p = pair();
    let template = template(&p.b);
    // The first command in a workspace looks its anchors up for the fleet
    // migration, and koto keeps the answer until the command ends. So one
    // runs before the lookup is slow.
    assert_ok(&init(&p.b, "first", &p.child, &[]));
    let lookup = anchor_to_look_up(&p);
    let slow = Duration::from_secs(6);

    p.s3.clear_requests();
    p.s3.hold("LIST", &lookup, slow);
    let started = Instant::now();
    let out = init(&p.b, "lane", &p.child, &[]);
    let took = started.elapsed();
    assert_ok(&out);
    assert!(took >= slow, "it took {took:?}, so nothing was held");
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert!(out.json()["pointer_owed"].is_null(), "{}", out.stdout);
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());

    // One created offline has no pointer yet, so its first tick writes it.
    assert_ok(&p.b.run_env(
        &[("KOTO_ANCHOR", &p.child)],
        &["--offline", "init", "later", "--template", &template],
    ));
    let key = pointer(&p.b, &p.child, "later");
    assert!(p.s3.object(&key).is_none());
    p.s3.hold("LIST", &lookup, slow);
    let started = Instant::now();
    let out = tick(&p.b, "later", &p.child, &[]);
    let took = started.elapsed();
    assert_ok(&out);
    assert!(took >= slow, "it took {took:?}, so nothing was held");
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert!(p.s3.object(&key).is_some(), "{}", out.stderr);
}

/// The lookup of the anchor fails, so koto doesn't know where the pointer
/// goes. It isn't sent anywhere, the answer names it, and the next tick
/// whose lookup succeeds writes it.
#[test]
fn a_failed_lookup_of_the_anchor_leaves_the_pointer_owed() {
    let p = pair();
    let lookup = anchor_to_look_up(&p);
    p.s3.clear_requests();
    p.s3.fail("LIST", &lookup, 403);
    let out = init(&p.b, "lane", &p.child, &[]);
    assert_ok(&out);
    let owed = &out.json()["pointer_owed"];
    assert_eq!(owed["anchor"], p.child.as_str(), "{}", out.stdout);
    let reason = owed["reason"].as_str().unwrap();
    assert!(reason.contains("looking up the anchor failed"), "{reason}");
    let sent: Vec<String> =
        p.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && r.key.contains("/koto/holds/"))
            .map(|r| r.key)
            .collect();
    assert!(sent.is_empty(), "{sent:?}");

    p.s3.clear_faults();
    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
}

/// The pointer of a session created offline is missing, so the answer names
/// it, and the next ordinary tick writes it. The anchor here would take a
/// lookup. None is made, and no other request either.
#[test]
fn an_offline_init_names_its_pointer_as_owed_and_looks_up_no_anchor() {
    let p = pair();
    let template = template(&p.b);
    anchor_to_look_up(&p);
    p.s3.clear_requests();
    let out = p.b.run_env(
        &[("KOTO_ANCHOR", &p.child)],
        &["--offline", "init", "lane", "--template", &template],
    );
    assert_ok(&out);
    let owed = &out.json()["pointer_owed"];
    assert_eq!(owed["anchor"], p.child.as_str(), "{}", out.stdout);
    let reason = owed["reason"].as_str().unwrap();
    assert!(reason.contains("--offline"), "{reason}");
    assert!(p.s3.requests().is_empty(), "{:?}", p.s3.requests());

    assert_ok(&tick(&p.b, "lane", &p.child, &[]));
    assert!(p.s3.object(&pointer(&p.b, &p.child, "lane")).is_some());
}

/// `--allow-store-mismatch` on a session of another store sends nothing to
/// either, for the other sessions of the anchor included.
#[test]
fn a_tick_that_allows_a_store_mismatch_compares_nothing() {
    let p = pair();
    lane(&p);
    assert_ok(&init(&p.b, "other", &p.child, &[]));
    let lost = pointer(&p.b, &p.child, "other");
    p.s3.remove(&lost);
    let path = p.b.home.join(".koto/sessions/lane/koto-lane.state.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let (header, events) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    header["origin"]["store"]["bucket"] = "another-bucket".into();
    std::fs::write(&path, format!("{header}\n{events}")).unwrap();

    // First with this home's copy of the session's own pointer, then without.
    let mirror = p.b.home.join(".koto/sessions").join(&p.child);
    let kept = mirror.join("ctx/koto/holds/lane");
    p.s3.clear_requests();
    for copy in [true, false] {
        if !copy {
            std::fs::remove_file(&kept).unwrap();
        }
        let out = p.b.run_env(
            &[("KOTO_ANCHOR", &p.child), ALWAYS],
            &["--allow-store-mismatch", "next", "lane", "--no-cleanup"],
        );
        assert_ok(&out);
        assert_eq!(out.json()["store"]["exception"], "store_mismatch");
        assert!(told(&out).is_empty(), "copy {copy}: {}", out.stderr);
        assert!(p.s3.requests().is_empty(), "{:?}", p.s3.requests());
    }
    assert_ok(&tick(&p.b, "other", &p.child, &[]));
    assert!(p.s3.object(&lost).is_some());
}

/// A pointer written again keeps the time its session was first held: from
/// this home's copy of the pointer, and without one from the held-by link.
#[test]
fn a_pointer_written_again_keeps_its_first_time() {
    let p = pair();
    lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    let sessions = p.b.home.join(".koto/sessions");
    let kept = sessions.join(&p.child).join("ctx/koto/holds/lane");
    let link = sessions.join("lane/ctx/koto/links/held-by").join(&p.child);
    let date = |path: &PathBuf, at: &str| {
        let mut body: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        body["at"] = at.into();
        std::fs::write(path, body.to_string()).unwrap();
    };
    date(&kept, "2026-01-01T10:00:00Z");
    date(&link, "2026-01-02T10:00:00Z");
    p.s3.put(&key, &std::fs::read(&kept).unwrap());
    let first_held = || {
        let read = p.b.ok(&[
            "session",
            "workflows",
            "--harness-session",
            "child",
            "--json",
        ]);
        read["workflows"][0]["first_held_at"].clone()
    };
    assert_eq!(first_held(), "2026-01-01T10:00:00Z");

    p.s3.remove(&key);
    assert_ok(&tick(&p.b, "lane", &p.child, &[ALWAYS]));
    assert_eq!(first_held(), "2026-01-01T10:00:00Z");

    p.s3.remove(&key);
    std::fs::remove_file(&kept).unwrap();
    assert_ok(&tick(&p.b, "lane", &p.child, &[ALWAYS]));
    assert_eq!(first_held(), "2026-01-02T10:00:00Z");
}

/// The bucket stops answering for its version floor just when the comparison
/// writes a pointer. That write is given up. The tick's own writes come
/// after it, ask for the floor again and go up as without a comparison.
#[test]
fn a_floor_that_isnt_answered_during_the_comparison_leaves_the_tick_its_own_writes() {
    const FLOOR: &str = "koto-floor.";
    let p = pair();
    lane(&p);
    let key = pointer(&p.b, &p.child, "lane");
    p.s3.remove(&key);
    let after = holds_root(&p.b, &p.child);
    p.s3.hold_after(("LIST", &after), "LIST", FLOOR, Duration::from_secs(40));
    p.s3.clear_requests();
    let env = [
        ("KOTO_ANCHOR", p.child.as_str()),
        ALWAYS,
        // Every write asks for the floor.
        ("KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS", "0"),
    ];
    let go = ["--with-data", r#"{"go":"yes"}"#];
    let args = [["next", "lane", "--no-cleanup"].as_slice(), &go].concat();
    let started = Instant::now();
    let out = p.b.run_env(&env, &args);
    let took = started.elapsed();
    assert_ok(&out);
    assert_eq!(out.json()["state"], "done", "{}", out.stdout);
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    assert!(
        told(&out)[0].contains("1 of the 1 sessions"),
        "{}",
        out.stderr
    );

    // Nothing was sent without the floor's answer, and the tick's own log was
    // sent after the comparison had asked for it.
    assert_eq!(asked(&p.s3, &p.b, &p.child), (1, 0));
    let log = format!("{}/lane/koto-lane.state.jsonl", workspace_prefix(&p.b.ws));
    let requests = p.s3.requests();
    let compared = requests
        .iter()
        .position(|r| r.list_prefix.as_deref() == Some(after.as_str()))
        .unwrap();
    let later = &requests[compared..];
    let asks = later
        .iter()
        .filter(|r| r.list_prefix.as_deref() == Some(FLOOR))
        .count();
    assert!(asks >= 2, "{later:?}");
    assert!(
        later.iter().any(|r| r.method == "PUT" && r.key == log),
        "{later:?}"
    );

    assert_ok(&open_again(&p.b, "child", &[ALWAYS]));
    assert!(p.s3.object(&key).is_some());
}

/// The comparison of the anchor the tick runs under fails. The closed one
/// before it is compared all the same.
#[test]
fn an_anchor_whose_comparison_fails_doesnt_keep_the_one_before_it_waiting() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    p.s3.fail("LIST", &holds_root(&p.b, &first), 403);
    assert_ok(&open_again(&p.b, "seat", &[]));
    let successor = format!("{first}-s2");
    assert_ok(&init(&p.b, "later-run", &successor, &[]));
    p.s3.clear_faults();
    assert!(!listed(&p, &q));

    // An answer that isn't a listing: after a refusal the client waits a
    // second and asks again, which leaves the closed one little time.
    p.s3.garble_listing(&holds_root(&p.b, &successor));
    let out = tick(&p.b, "later-run", &successor, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    assert!(told(&out)[0].contains(&format!("'{successor}'")));
    assert!(!told(&out)[0].contains("such anchors"), "{}", out.stderr);
    assert!(listed(&p, &q), "not compared: {}", out.stderr);
}

/// Two comparisons of one command fail, those of the live anchor and of the
/// closed one before it. The third is still made. One line tells of both,
/// and only the one that failed is still to be compared.
#[test]
fn several_failed_comparisons_are_one_line_and_leave_the_others_made() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    assert_ok(&open_in_process(&p.b, "seat", "resume"));
    let between = format!("{first}-s2");
    assert_ok(&init(&p.b, "between-run", &between, &[]));
    let out = open_in_process(&p.b, "cleared", "clear");
    assert_ok(&out);
    let previous = format!("previous={between}\n");
    assert!(out.stdout.contains(&previous), "{}", out.stdout);
    let third = "anchor-cleared";
    assert_ok(&init(&p.b, "later-run", third, &[]));

    let both = json!({"bucket": BUCKET, "anchors": [between, first]});
    std::fs::write(earlier_list(&p.b, third), both.to_string()).unwrap();
    p.s3.remove(&pointer(&p.b, &first, "seat-run"));
    assert!(!listed(&p, &q));
    // An answer that isn't a listing: the client asks again a second after a
    // refusal, and two of those would use up the time.
    p.s3.garble_listing(&holds_root(&p.b, third));
    p.s3.garble_listing(&holds_root(&p.b, &between));
    let out = tick(&p.b, "later-run", third, &[ALWAYS]);
    assert_ok(&out);
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    let line = told(&out)[0];
    assert!(line.contains(&format!("anchor '{third}'")), "{line}");
    assert!(line.contains("the first of 2 such anchors"), "{line}");
    // The third is begun only while enough of the 5 seconds is left.
    assert!(listed(&p, &q), "not compared: {}", out.stderr);
    assert_eq!(earlier_names(&p.b, third), [between]);
}

/// A closed anchor's holds folder is a symlink, which koto doesn't write
/// below. Each comparison names the folder and sends nothing, and the anchor
/// stays on the list, so its pointer goes up once the folder is repaired.
#[test]
fn a_closed_anchor_is_compared_again_once_its_holds_folder_is_repaired() {
    let p = pair();
    let (first, q) = closed_seat(&p);
    let holds =
        p.b.home
            .join(".koto/sessions")
            .join(&first)
            .join("ctx/koto/holds");
    let aside = p.b.home.join("aside");
    std::fs::rename(&holds, &aside).unwrap();
    std::os::unix::fs::symlink(&aside, &holds).unwrap();
    assert_ok(&open_again(&p.b, "seat", &[]));
    let successor = format!("{first}-s2");
    assert_ok(&init(&p.b, "later-run", &successor, &[]));
    let left = || earlier_names(&p.b, &successor);
    for _ in 0..2 {
        p.s3.clear_requests();
        let out = tick(&p.b, "later-run", &successor, &[ALWAYS]);
        assert_ok(&out);
        assert_eq!(told(&out).len(), 1, "{}", out.stderr);
        let line = told(&out)[0];
        assert!(line.contains(&format!("anchor '{first}'")), "{line}");
        let named = format!("{} is a symlink", holds.display());
        assert!(line.contains(&named), "{line}");
        assert_eq!(asked(&p.s3, &p.b, &first), (1, 0));
        assert_eq!(left(), [first.as_str()]);
    }
    assert!(!listed(&p, &q));

    std::fs::remove_file(&holds).unwrap();
    std::fs::rename(&aside, &holds).unwrap();
    let out = tick(&p.b, "later-run", &successor, &[ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert!(listed(&p, &q));
    assert!(left().is_empty(), "{:?}", left());
}

/// The bucket takes each pointer and never answers. koto writes eight at
/// once, gives them up after 5 seconds and doesn't start the ninth. A later
/// command writes that one.
#[test]
fn a_comparison_ends_after_five_seconds_and_a_later_one_writes_the_rest() {
    let p = pair();
    let names: Vec<String> = (1..=9).map(|n| format!("run-{n}")).collect();
    for name in &names {
        assert_ok(&init(&p.b, name, &p.child, &[]));
    }
    for name in &names {
        let key = pointer(&p.b, &p.child, name);
        p.s3.remove(&key);
        p.s3.stall("PUT", &key, Duration::from_secs(40));
    }
    let root = holds_root(&p.b, &p.child);
    let started = Instant::now();
    let out = tick(&p.b, "run-1", &p.child, &[ALWAYS]);
    let took = started.elapsed();
    assert_ok(&out);
    assert!(took >= Duration::from_secs(4), "it took {took:?}");
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    assert_eq!(told(&out).len(), 1, "{}", out.stderr);
    let line = told(&out)[0];
    assert!(line.contains("9 of the 9 sessions"), "{line}");
    // The bucket stored the eight whose answers never came.
    assert_eq!(p.s3.keys_under(&root).len(), 8);

    p.s3.clear_stalls();
    let out = tick(&p.b, "run-1", &p.child, &[ALWAYS]);
    assert_ok(&out);
    assert!(told(&out).is_empty(), "{}", out.stderr);
    assert_eq!(p.s3.keys_under(&root).len(), 9);
}
