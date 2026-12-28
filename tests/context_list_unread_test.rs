//! A session whose list of context keys is in the bucket and can't be read
//! (koto#1428): the bucket answers the listing of the session, which shows
//! `ctx/manifest.json`, and the fetch of that object fails or its bytes
//! don't parse. `koto context list` fails then rather than printing this
//! host's keys as if they were all of them, and the commands that read a
//! session's links stop, or go on and say that links may be missing.
//!
//! Two machines share one workspace and one bucket, the in-process endpoint
//! in `support/fake_s3.rs`; the second holds none of the first one's keys.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::{json, Value};

const WF: &str = "wf";

/// `work` waits for a key and a word; `done` ends the run.
const TEMPLATE: &str = r#"---
name: gated
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go: {type: enum, required: true, values: [finish]}
    gates:
      has_plan:
        type: context-exists
        key: plan.md
    transitions:
      - target: done
        when:
          gates.has_plan.exists: true
          go: finish
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// How the bucket's list can't be read.
#[derive(Clone, Copy, Debug)]
enum Fault {
    /// Its fetch is answered with an error.
    Refused,
    /// Its bytes aren't a list.
    Garbled,
}

const FAULTS: [Fault; 2] = [Fault::Refused, Fault::Garbled];

fn list_key(ws: &Home, session: &str) -> String {
    format!("{}/{session}/ctx/manifest.json", workspace_prefix(&ws.ws))
}

/// Make `session`'s list unreadable, and return the bytes that were there. The
/// object also changes, as when another host wrote it: a host whose own copy
/// is still the bucket's has nothing to fetch.
fn break_list(s3: &FakeS3, home: &Home, session: &str, fault: Fault) -> Vec<u8> {
    let key = list_key(home, session);
    let good = s3.object(&key).expect("the bucket has a list");
    match fault {
        Fault::Refused => {
            s3.put(&key, &[&good[..], b"\n"].concat());
            s3.fail("GET", &key, 500);
        }
        Fault::Garbled => s3.put(&key, b"not a list"),
    }
    good
}

fn mend_list(s3: &FakeS3, home: &Home, session: &str, good: &[u8]) {
    s3.clear_faults();
    s3.put(&list_key(home, session), good);
}

/// Each command asks the bucket itself, not through an earlier one's check.
fn koto(home: &Home, args: &[&str]) -> Out {
    home.run_env(&[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")], args)
}

fn ok(home: &Home, args: &[&str]) -> Out {
    let out = koto(home, args);
    assert_eq!(
        out.code,
        Some(0),
        "{args:?}\n{}\n{}",
        out.stdout,
        out.stderr
    );
    out
}

fn init(home: &Home, session: &str) {
    let template = home.ws.join("gated.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    ok(
        home,
        &["init", session, "--template", template.to_str().unwrap()],
    );
}

fn add(home: &Home, session: &str, key: &str, value: &str) {
    let file = home.home.join("value.txt");
    std::fs::write(&file, value).unwrap();
    let file = file.to_str().unwrap();
    ok(home, &["context", "add", session, key, "--from-file", file]);
}

/// Two machines in one workspace, with one cache of compiled templates. The
/// first added `plan.md` and `review/a.md`; the second then added `mine.md`,
/// and its own copy of the session has neither of the first one's keys. The
/// test puts the bucket's list together from both machines' entries, so that
/// it names all three keys whatever an add does with those it doesn't hold.
fn two_machines() -> (FakeS3, Home, Home) {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let mut b = Home::new(&s3, "machine-b");
    b.ws = a.ws.clone();
    b.cache = a.cache.clone();
    init(&a, WF);
    add(&a, WF, "plan.md", "the plan");
    add(&a, WF, "review/a.md", "a review");
    let key = list_key(&a, WF);
    let read = || -> Value { serde_json::from_slice(&s3.object(&key).unwrap()).unwrap() };
    let mut list = read();
    add(&b, WF, "mine.md", "my own");
    list["keys"]["mine.md"] = read()["keys"]["mine.md"].clone();
    s3.put(&key, &serde_json::to_vec(&list).unwrap());
    for key in ["plan.md", "review/a.md"] {
        let file = b.home.join(".koto/sessions").join(WF).join("ctx").join(key);
        assert!(!file.exists(), "the second machine holds {key}");
    }
    (s3, a, b)
}

fn log_of(home: &Home, session: &str) -> String {
    let file = format!(".koto/sessions/{session}/koto-{session}.state.jsonl");
    std::fs::read_to_string(home.home.join(file)).unwrap()
}

fn state_of(home: &Home) -> Value {
    ok(home, &["status", WF]).json()["current_state"].clone()
}

/// The issue's case: the answer is an error that says so, and never the list
/// of the keys this host happens to hold.
#[test]
fn a_list_the_bucket_shows_and_koto_cannot_read_is_an_error() {
    for fault in FAULTS {
        let (s3, _a, b) = two_machines();
        let good = break_list(&s3, &b, WF, fault);
        for prefix in [None, Some("review/"), Some("mine")] {
            let mut args = vec!["context", "list", WF];
            args.extend(prefix.iter().flat_map(|p| ["--prefix", p]));
            let out = koto(&b, &args);
            let what = format!("{fault:?} {prefix:?}\n{}\n{}", out.stdout, out.stderr);
            assert_eq!(
                out.code,
                Some(3),
                "the command prints this host's keys alone: {what}"
            );
            let answer = out.json();
            assert_eq!(answer["command"], "context list", "{what}");
            let error = answer["error"].as_str().expect("an error").to_string();
            for part in ["'wf'", "may be missing", "run the command again"] {
                assert!(error.contains(part), "no {part}: {what}");
            }
            assert!(!out.stdout.contains("mine.md"), "{what}");
        }

        mend_list(&s3, &b, WF, &good);
        let list = |args: &[&str]| ok(&b, args).json();
        assert_eq!(
            list(&["context", "list", WF]),
            json!(["mine.md", "plan.md", "review/a.md"])
        );
        assert_eq!(
            list(&["context", "list", WF, "--prefix", "review/"]),
            json!(["review/a.md"])
        );
    }
}

/// koto writes nothing more to a superseded session, so no add or removal
/// replaces its damaged list, and `context list` and `context get` go on
/// failing. This host's copy is read with the store set to local, as the
/// guides say, and that asks nothing of the bucket.
#[test]
fn a_superseded_session_with_a_damaged_list_is_read_from_this_hosts_copy() {
    let (s3, _a, b) = two_machines();
    let template = b.ws.join("gated.md");
    let mut next = vec!["init", "later", "--template", template.to_str().unwrap()];
    next.extend(["--continues", WF, "--supersede"]);
    ok(&b, &next);
    break_list(&s3, &b, WF, Fault::Garbled);
    let damaged = s3.object(&list_key(&b, WF));

    let file = b.home.join("value.txt");
    let file = file.to_str().unwrap();
    for refused in [
        vec!["context", "add", WF, "new.md", "--from-file", file],
        vec!["context", "remove", WF, "mine.md"],
    ] {
        let out = koto(&b, &refused);
        let what = format!("{refused:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(2), "{what}");
        assert_eq!(out.json()["code"], "session_superseded", "{what}");
    }
    assert_eq!(s3.object(&list_key(&b, WF)), damaged);

    let list = ["context", "list", WF];
    let mine = ["context", "get", WF, "mine.md"];
    let theirs = ["context", "get", WF, "plan.md"];
    for read in [&list[..], &mine, &theirs] {
        let out = koto(&b, read);
        let what = format!("{read:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(3), "{what}");
    }

    s3.clear_requests();
    let here = |args: &[&str]| b.run_env(&[("KOTO_SESSION_BACKEND", "local")], args);
    let out = here(&list);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json(), json!(["mine.md"]));
    let out = here(&mine);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.stdout, "my own");
    let out = here(&theirs);
    assert_eq!(out.code, Some(3), "{}\n{}", out.stdout, out.stderr);
    assert!(s3.requests().is_empty(), "a read asked the bucket");
}

/// With nothing of the bucket in reach, the listing included, the answer
/// comes from this host, as it did before.
#[test]
fn with_the_whole_bucket_out_of_reach_this_host_answers() {
    let (s3, _a, b) = two_machines();
    s3.fail_all(503);
    let out = koto(&b, &["context", "list", WF]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json(), json!(["mine.md"]), "{}", out.stderr);
    assert!(out.stderr.contains("warning: "), "{}", out.stderr);
}

/// A bucket that has no list for the session holds no keys of it, which
/// isn't a failed read.
#[test]
fn a_session_without_a_list_in_the_bucket_has_no_keys() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    init(&a, WF);
    assert!(s3.object(&list_key(&a, WF)).is_none());
    assert_eq!(ok(&a, &["context", "list", WF]).json(), json!([]));
}

/// A list that works costs what it did: the listing, and one fetch when the
/// bucket's list changed since this host last read it.
#[test]
fn a_list_that_works_costs_no_further_request() {
    let (s3, _a, b) = two_machines();
    let key = list_key(&b, WF);
    let mut list: Value = serde_json::from_slice(&s3.object(&key).unwrap()).unwrap();
    list["keys"]["later.md"] = list["keys"]["plan.md"].clone();
    s3.put(&key, &serde_json::to_vec(&list).unwrap());
    let asked = |args: &[&str]| -> Vec<String> {
        s3.clear_requests();
        ok(&b, args);
        let requests = s3.requests();
        let own = |r: &fake_s3::Request| {
            let of = r.list_prefix.clone().unwrap_or(r.key.clone());
            let of = of.split_once('/').map(|(_, rest)| rest.to_string());
            let method = if r.list_prefix.is_some() {
                "LIST"
            } else {
                &r.method
            };
            format!("{method} {}", of.unwrap_or_default())
        };
        requests.iter().map(own).collect()
    };
    let first = asked(&["context", "list", WF]);
    assert_eq!(first, ["LIST wf/", "GET wf/ctx/manifest.json"]);
    let again = asked(&["context", "list", WF, "--prefix", "review/"]);
    assert_eq!(again, ["LIST wf/"]);
}

/// A tick doesn't list a run's keys, so it isn't stopped by the list. Its
/// gate on a key only the bucket holds isn't met while the list can't be
/// read; the run stays where it was, and the same tick passes a moment
/// later.
#[test]
fn the_same_tick_works_once_the_list_can_be_read() {
    for fault in FAULTS {
        let (s3, _a, b) = two_machines();
        let good = break_list(&s3, &b, WF, fault);
        let tick = [
            "next",
            WF,
            "--with-data",
            r#"{"go":"finish"}"#,
            "--no-cleanup",
        ];
        let out = koto(&b, &tick);
        assert!(
            !out.stdout.contains(r#""action":"done""#),
            "{fault:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        mend_list(&s3, &b, WF, &good);
        assert_eq!(state_of(&b), "work", "{fault:?}");

        let out = ok(&b, &tick);
        assert_eq!(out.json()["action"], "done", "{fault:?}\n{}", out.stdout);
        assert_eq!(state_of(&b), "done", "{fault:?}");
        let listed = ok(&b, &["context", "list", WF]).json();
        assert_eq!(listed, json!(["mine.md", "plan.md", "review/a.md"]));
    }
}

/// A run that ends rings the sessions waiting on it, which it finds in its
/// links. When the bucket's list can't be read it still ends, rings those
/// this host knows of, and says that others may wait.
#[test]
fn a_run_that_ends_rings_the_waiters_it_knows_and_says_that_some_may_be_missing() {
    for fault in FAULTS {
        let (s3, _a, b) = two_machines();
        add(&b, WF, "plan.md", "the plan");
        init(&b, "waiter");
        let items = json!([{"kind": "session", "sessions": [WF]}]).to_string();
        ok(&b, &["wait", "set", "waiter", "--items", &items]);

        break_list(&s3, &b, WF, fault);
        let tick = [
            "next",
            WF,
            "--with-data",
            r#"{"go":"finish"}"#,
            "--no-cleanup",
        ];
        let out = koto(&b, &tick);
        let what = format!("{fault:?}\n{}\n{}", out.stdout, out.stderr);
        assert!(out.stdout.contains(r#""action":"done""#), "{what}");
        let wakes = b.home.join(".koto/wakes/waiter");
        let rung = std::fs::read_to_string(wakes).unwrap_or_default();
        assert_eq!(rung.lines().count(), 1, "{what}");
        assert!(out.stderr.contains("may be missing"), "{what}");
    }
}

/// Questions at an anchor are found through the links on this host, which
/// asks nothing of the bucket's lists: the answer is the same.
#[test]
fn questions_at_an_anchor_are_listed_as_before() {
    for fault in FAULTS {
        let p = pair();
        p.b.held("held", &p.child);
        let asked = p.b.ask("held", "ship-it", "person:owner");
        let args = ["decisions", "open", "--at", &p.child, "--format", "v1"];
        let before = ok(&p.b, &args).json();
        assert_eq!(before["questions"].as_array().unwrap().len(), 1, "{before}");
        let fleet = identities(&p.a.fleet_read(&p.top));
        assert!(fleet.contains(&asked), "{fleet:?}");

        for session in ["held", p.child.as_str()] {
            break_list(&p.s3, &p.b, session, fault);
        }
        assert_eq!(ok(&p.b, &args).json(), before, "{fault:?}");
        assert_eq!(identities(&p.a.fleet_read(&p.top)), fleet, "{fault:?}");
    }
}

/// Running `koto init --continues --supersede` again checks which session the
/// successor already continues. It can't tell while the list can't be read, so
/// it stops and writes nothing, and the same command works a moment later.
#[test]
fn recording_a_relation_again_stops_and_writes_nothing() {
    for fault in FAULTS {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        init(&a, "earlier");
        let template = a.ws.join("gated.md");
        let template = template.to_str().unwrap();
        let mut again = vec!["init", "later", "--template", template];
        again.extend(["--continues", "earlier", "--supersede"]);
        ok(&a, &again);

        let good = break_list(&s3, &a, "later", fault);
        let before = log_of(&a, "later");
        let out = koto(&a, &again);
        let what = format!("{fault:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(3), "{what}");
        assert!(out.stdout.contains("nothing was written"), "{what}");
        // The relation is there: only the check of it failed.
        let unchecked = "couldn't check whether it has the relation already";
        assert!(out.stdout.contains(unchecked), "{what}");
        assert!(!out.stdout.contains("opened without it"), "{what}");
        assert_eq!(log_of(&a, "later"), before, "{what}");
        mend_list(&s3, &a, "later", &good);
        ok(&a, &again);
    }
}

/// Recording a relation moves the anchors that hold the successor. When the
/// successor's list can't be fetched any more once the relation is in the
/// bucket, the anchor known here is moved and koto says that another may be
/// missing. The command then stops at the carry, and the same one finishes it
/// later. The relation's own write fetches the list twice.
#[test]
fn a_new_relation_moves_the_anchor_it_knows_and_says_that_one_may_be_missing() {
    let p = pair();
    p.b.held("earlier", &p.child);
    let anchor = p.b.child_of("next", &p.child, &p.b, &p.s3);
    let key = list_key(&p.b, "later");
    p.s3.fail_later("GET", &key, 500, 2);
    let out = p.b.continues_run(&anchor, "later", "earlier");
    let what = format!("{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.code, Some(1), "{what}");
    assert_eq!(out.json()["code"], "carry_incomplete", "{what}");
    let warned = "an anchor that holds it may be missing from those moved";
    assert!(out.stderr.contains(warned), "{what}");
    let origin = p.b.ok(&["session", "origin", &anchor])["origin"].clone();
    assert_eq!(origin["dispatcher"], p.top.as_str(), "{origin}\n{what}");

    p.s3.clear_faults();
    p.b.continues(&anchor, "later", "earlier");
}

/// Running an import again on a host that has the copy but not its relation
/// can't tell whether the bucket has it while the copy's list can't be read. It
/// stops then and leaves the back-reference that another host wrote beside
/// the source. Once the list can be read, the same command goes through.
#[test]
fn an_import_run_again_leaves_the_back_reference_that_is_there() {
    for fault in [None, Some(Fault::Refused), Some(Fault::Garbled)] {
        let s3 = FakeS3::start(BUCKET);
        let source = Home::new(&s3, "machine-source");
        let mut a = Home::new(&s3, "machine-a");
        let mut b = Home::new(&s3, "machine-b");
        a.cache = source.cache.clone();
        b.cache = source.cache.clone();
        b.ws = a.ws.clone();
        init(&source, WF);
        let from = source.ws.to_str().unwrap();
        let import = ["session", "import", WF, "--from", from];
        ok(&a, &import);
        // The second host's tick brings it the copy's log, not its keys.
        ok(&b, &["next", WF, "--no-cleanup"]);
        let relation = format!("ctx/koto/links/continues/{WF}");
        let held = b.home.join(".koto/sessions").join(WF).join(&relation);
        assert!(!held.exists(), "the second host holds the relation");

        let (at, own) = (workspace_prefix(&source.ws), workspace_prefix(&a.ws));
        let pointer = format!("{at}/{WF}/ctx/koto/continued-by/{own}/{WF}");
        let relation = format!("{own}/{WF}/{relation}");
        let before = (s3.object(&pointer), s3.object(&relation));
        assert!(before.0.is_some() && before.1.is_some());

        if let Some(fault) = fault {
            let good = break_list(&s3, &b, WF, fault);
            let out = koto(&b, &import);
            let what = format!("{fault:?}\n{}\n{}", out.stdout, out.stderr);
            assert_eq!(out.code, Some(1), "{what}");
            assert_eq!(out.json()["error"]["code"], "import_push_failed", "{what}");
            assert!(out.stdout.contains("run the same import again"), "{what}");
            let now = (s3.object(&pointer), s3.object(&relation));
            assert!(now == before, "the bucket's records changed\n{what}");
            mend_list(&s3, &b, WF, &good);
        }
        ok(&b, &import);
        let now = (s3.object(&pointer), s3.object(&relation));
        assert!(now == before, "{fault:?}");
    }
}
