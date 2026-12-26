//! `koto decisions open --at` over sessions this machine holds (koto#1250):
//! a copy the bucket confirms is read from disk, and one it doesn't is read
//! from the bucket or named in `unread`.
//!
//! Every test uses scratch homes against the in-process endpoint of
//! `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// One home holding `top` and `child`: an anchor `top` dispatched, or a
/// workflow it holds.
struct Here {
    s3: FakeS3,
    a: Home,
    top: String,
    child: String,
    prefix: String,
}

fn here() -> Here {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let child = a.child_of("child", &top, &a, &s3);
    let prefix = prefix_of(&s3, &a, &child);
    Here {
        s3,
        a,
        top,
        child,
        prefix,
    }
}

/// [`here`], with a workflow `top` holds as the child.
fn here_held() -> Here {
    let mut h = here();
    h.child = "job".to_string();
    h.a.held(&h.child, &h.top);
    h
}

impl Here {
    fn dir(&self) -> PathBuf {
        session_dir(&self.a, &self.child)
    }

    /// The bucket prefix every object of the child sits under.
    fn root(&self) -> String {
        format!("{}/{}/", self.prefix, self.child)
    }

    fn state_key(&self) -> String {
        format!("{}koto-{}.state.jsonl", self.root(), self.child)
    }

    fn part(&self) -> String {
        format!("{}/{}", self.prefix, self.child)
    }

    /// Run `write` as another machine would: what it puts in the bucket
    /// stays, and this machine's directory of the child doesn't change.
    fn elsewhere<T>(&self, write: impl FnOnce(&Here) -> T) -> T {
        let kept = tempfile::TempDir::new().unwrap();
        let copy = kept.path().join("copy");
        copy_dir(&self.dir(), &copy);
        let out = write(self);
        std::fs::remove_dir_all(self.dir()).unwrap();
        copy_dir(&copy, &self.dir());
        out
    }

    fn gate(&self) -> (Option<i32>, Value) {
        gate(&self.a, &self.top)
    }

    fn fetched(&self, key: &str) -> bool {
        self.s3
            .requests()
            .iter()
            .any(|r| r.method == "GET" && r.list_prefix.is_none() && r.key == key)
    }

    /// The child is read from the bucket: its state file is fetched, and
    /// when that fails it is named unread and the gate doesn't pass.
    fn assert_read_from_the_bucket(&self) {
        self.s3.clear_requests();
        let read = self.a.fleet_read(&self.top);
        assert!(unread(&read).is_empty(), "{read}");
        assert!(self.fetched(&self.state_key()), "the local copy was used");

        self.s3.fail("GET", &self.state_key(), 500);
        self.assert_unread();
        self.s3.clear_faults();
    }

    /// The child is named unread and the gate doesn't pass because of it.
    fn assert_unread(&self) -> Value {
        let read = self.a.fleet_read(&self.top);
        assert!(names(&read["unread"], &self.part()), "{read}");
        let (code, verdict) = self.gate();
        assert_eq!(code, Some(1), "{verdict}");
        assert!(names(&verdict["unknown"], &self.part()), "{verdict}");
        read
    }

    /// The child is read, nothing is unread, and its state file wasn't
    /// fetched.
    fn assert_read_from_disk(&self) -> Value {
        self.s3.clear_requests();
        let read = self.a.fleet_read(&self.top);
        assert_eq!(read["unread"], json!([]), "{read}");
        assert!(
            !self.fetched(&self.state_key()),
            "the state file was fetched"
        );
        read
    }

    /// Put 1,000 other objects under the child, so that a listing of it
    /// takes more than one page and its log is on a later one.
    fn fill_a_page(&self) {
        for i in 0..1000 {
            self.s3.put(&format!("{}ctx/a-{i:04}", self.root()), b"x");
        }
    }

    /// The one object of the child in the bucket whose key holds `id`.
    fn record_key(&self, id: &str) -> String {
        let keys = self.s3.keys_under(&self.root());
        let found: Vec<String> = keys.into_iter().filter(|k| k.contains(id)).collect();
        assert_eq!(found.len(), 1, "{id}: {found:?}");
        found[0].clone()
    }

    /// Take the child's pointers out of the bucket, so that only the links
    /// on this machine lead to it.
    fn unlink(&self) {
        let (prefix, top, child) = (&self.prefix, &self.top, &self.child);
        let holds = format!("{prefix}/{top}/ctx/koto/holds/{prefix}/{child}");
        self.s3.remove(&pointer_key(prefix, top, prefix, child));
        self.s3.remove(&holds);
    }

    /// The child is named unread until a command brings the copy here up to
    /// date, and is read after that. Returns that read.
    fn assert_unread_until_status(&self) -> Value {
        self.unlink();
        self.assert_unread();
        let out = self.a.run(&["status", &self.child]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        self.unlink();
        let read = self.a.fleet_read(&self.top);
        assert_eq!(read["unread"], json!([]), "{read}");
        read
    }

    /// Replace the child on another machine, and return that machine.
    fn replaced_elsewhere(&self) -> Home {
        let b = self.other_machine();
        // The version floor a replace needs, in effect for an hour.
        let floor = "koto-floor.v1.0.1.0";
        self.s3.put(floor, b"{}");
        let since = SystemTime::now() - Duration::from_secs(3600);
        self.s3.set_last_modified(floor, since);
        let out = b.run_env(
            &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")],
            &["session", "replace", &self.child],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        b
    }

    /// Another machine working in the same workspace directory.
    fn other_machine(&self) -> Home {
        let mut b = Home::new(&self.s3, "machine-b");
        b.ws = self.a.ws.clone();
        // The compiled templates are at the same place on both machines.
        b.cache = self.a.cache.clone();
        b
    }
}

/// The gate's exit code and verdict at `top`.
fn gate(home: &Home, top: &str) -> (Option<i32>, Value) {
    let out = home.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        top,
        "--gate",
    ]);
    (out.code, out.json())
}

fn session_dir(home: &Home, name: &str) -> PathBuf {
    home.home.join(".koto/sessions").join(name)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Whether one of `parts` (an `unread` or `unknown` list) is about `part`.
fn names(parts: &Value, part: &str) -> bool {
    parts
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {parts}"))
        .iter()
        .any(|u| u["part"].as_str().is_some_and(|p| p.contains(part)))
}

#[test]
fn a_tree_held_here_is_listed_whole_from_a_slow_bucket() {
    const CHILDREN: usize = 48;
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let children: Vec<String> = (0..CHILDREN)
        .map(|i| a.child_of(&format!("child-{i}"), &top, &a, &s3))
        .collect();
    let mut asked: Vec<String> = [0, CHILDREN / 2, CHILDREN - 1]
        .iter()
        .map(|&i| a.ask(&children[i], &format!("question {i}"), "person:owner"))
        .collect();

    s3.set_latency(Duration::from_millis(1500));
    s3.clear_requests();
    let started = Instant::now();
    let read = a.fleet_read(&top);
    eprintln!(
        "{CHILDREN} children: {} requests in {:?}",
        s3.requests().len(),
        started.elapsed()
    );
    assert_eq!(
        read["unread"],
        json!([]),
        "every open question is listed and `unread` is empty: {read}"
    );
    let mut listed = identities(&read);
    listed.sort();
    asked.sort();
    assert_eq!(listed, asked);
}

#[test]
fn a_confirmed_copy_is_read_from_disk_and_the_gate_can_pass() {
    let h = here();
    h.assert_read_from_disk();
    let (code, verdict) = h.gate();
    assert_eq!(code, Some(0), "{verdict}");
    assert_eq!(verdict["pass"], true, "{verdict}");
}

#[test]
fn a_session_another_machine_continued_is_read_from_the_bucket() {
    let h = here();
    let asked = h.elsewhere(|h| h.a.ask(&h.child, "continued", "person:owner"));
    // The other machine's log is longer too.
    let mut log = h.s3.object(&h.state_key()).unwrap();
    let last = log.iter().rposition(|b| *b == b'\n').unwrap();
    log.truncate(last + 1);
    log.push(b'\n');
    h.s3.put(&h.state_key(), &log);

    assert_eq!(identities(&h.a.fleet_read(&h.top)), [asked]);
    assert_eq!(h.gate().0, Some(1));
    h.assert_read_from_the_bucket();
}

#[test]
fn a_record_another_machine_added_is_listed_though_the_log_is_unchanged() {
    let h = here();
    let log = h.s3.object(&h.state_key()).unwrap();
    let asked = h.elsewhere(|h| h.a.ask(&h.child, "added", "person:owner"));
    h.s3.put(&h.state_key(), &log);

    assert_eq!(identities(&h.a.fleet_read(&h.top)), [asked]);
    assert_eq!(h.gate().0, Some(1));
    h.assert_read_from_the_bucket();
}

#[test]
fn a_copy_this_machine_still_owes_a_push_of_isnt_confirmed() {
    let h = here();
    let path = h.dir().join(format!("koto-{}.state.jsonl", h.child));
    let mut log = std::fs::read(&path).unwrap();
    log.push(b'\n');
    std::fs::write(&path, log).unwrap();
    h.assert_read_from_the_bucket();
}

#[test]
fn an_equal_etag_with_a_shorter_local_file_isnt_confirmed() {
    let h = here();
    let path = h.dir().join(format!("koto-{}.state.jsonl", h.child));
    let mut log = std::fs::read(&path).unwrap();
    log.pop();
    std::fs::write(&path, &log).unwrap();
    // The stamp describes the shorter file, so only the listed size differs.
    let stamp_path = h.dir().join("cloud-sync.json");
    let mut stamp: Value = serde_json::from_slice(&std::fs::read(&stamp_path).unwrap()).unwrap();
    stamp["state_len"] = json!(log.len());
    stamp["state_sha256"] = json!(hex::encode(Sha256::digest(&log)));
    std::fs::write(&stamp_path, serde_json::to_vec(&stamp).unwrap()).unwrap();
    h.assert_read_from_the_bucket();
}

#[test]
fn a_child_known_only_from_the_bucket_is_read_there() {
    let p = pair();
    let (code, verdict) = gate(&p.a, &p.top);
    assert_eq!(code, Some(0), "{verdict}");

    let asked = p.b.ask(&p.child, "elsewhere", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [asked.as_str()]);
    assert_eq!(read["items"][0]["machine"], "machine-b");
    assert_eq!(read["unread"], json!([]));
    // The open question alone fails the gate.
    let (code, verdict) = gate(&p.a, &p.top);
    assert_eq!(code, Some(1), "{verdict}");
    assert_eq!(verdict["open"][0]["identity"], asked.as_str(), "{verdict}");
    assert_eq!(verdict["unknown"], json!([]), "{verdict}");
}

#[test]
fn a_session_whose_listing_breaks_off_is_named_on_this_machine() {
    let h = here();
    h.s3.garble_listing(&h.root());
    let read = h.a.fleet_read(&h.top);
    let named: Vec<&Value> = unread(&read)
        .iter()
        .filter(|u| u["part"].as_str().is_some_and(|p| p.contains(&h.part())))
        .collect();
    assert!(!named.is_empty(), "{read}");
    assert!(named.iter().all(|u| u["machine"] == "machine-a"), "{read}");
    let (code, verdict) = h.gate();
    assert_eq!(code, Some(1), "{verdict}");
}

#[test]
fn a_bucket_that_doesnt_answer_leaves_local_questions_listed_and_the_gate_failing() {
    let h = here();
    let asked = h.a.ask(&h.child, "here", "person:owner");
    h.s3.fail_all(500);
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked.as_str()]);
    assert!(
        unread(&read)
            .iter()
            .any(|u| u["machine"] == "machine-a" && u["part"] == h.part().as_str()),
        "{read}"
    );
    let (code, verdict) = h.gate();
    assert_eq!(code, Some(1), "{verdict}");
    assert_eq!(verdict["open"][0]["identity"], asked.as_str(), "{verdict}");
    assert!(names(&verdict["unknown"], &h.part()), "{verdict}");

    // With no question open, what wasn't read fails the gate by itself.
    let h = here();
    assert_eq!(h.gate().0, Some(0));
    h.s3.fail_all(500);
    h.assert_unread();
}

#[test]
fn a_record_that_doesnt_answer_after_the_listing_did_fails_the_gate() {
    let h = here();
    // An attempt asks nobody anything, so only the read can fail the gate.
    let attempt = h.a.attempt(&h.child, "later", None);
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    // The bucket's record differs from the one here, at the same length.
    let key = h.record_key(attempt.rsplit(':').next().unwrap());
    let ours = String::from_utf8(h.s3.object(&key).unwrap()).unwrap();
    let theirs = ours.replace("could not decide later", "could not decide other");
    assert_ne!(ours, theirs);
    assert_eq!(ours.len(), theirs.len());
    h.s3.put(&key, theirs.as_bytes());
    h.s3.fail("GET", &key, 500);
    h.assert_unread();
}

#[test]
fn a_session_listed_over_two_pages_is_confirmed_by_both() {
    let h = here();
    h.fill_a_page();
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    let log = h.s3.object(&h.state_key()).unwrap();
    let asked = h.elsewhere(|h| h.a.ask(&h.child, "added", "person:owner"));
    h.s3.put(&h.state_key(), &log);
    assert_eq!(identities(&h.a.fleet_read(&h.top)), [asked]);
    h.assert_read_from_the_bucket();
}

#[test]
fn a_listing_that_ends_at_its_first_page_counts_as_not_read() {
    for truncated in [true, false] {
        let h = here();
        h.fill_a_page();
        h.s3.end_listing(&h.root(), truncated);
        let read = h.assert_unread();
        let ours: Vec<&Value> = unread(&read)
            .iter()
            .filter(|u| u["part"] == h.part().as_str())
            .collect();
        assert_eq!(ours.len(), 1, "truncated={truncated}: {read}");
        assert_eq!(ours[0]["machine"], "machine-a", "{read}");
        let reason = ours[0]["reason"].as_str().unwrap();
        assert!(
            reason.contains("the listing ended before its last page"),
            "truncated={truncated}: {reason}"
        );
    }
}

#[test]
fn a_session_that_fills_its_last_page_exactly_is_confirmed() {
    let h = here();
    let held = h.s3.keys_under(&h.root()).len();
    for i in held..1000 {
        h.s3.put(&format!("{}ctx/a-{i:04}", h.root()), b"x");
    }
    assert_eq!(h.s3.keys_under(&h.root()).len(), 1000);
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));
}

#[test]
fn a_record_the_bucket_lacks_leaves_the_copy_unconfirmed() {
    let h = here();
    let asked = h.a.ask(&h.child, "closed here", "person:owner");
    let before = h.s3.keys_under(&h.root());
    let id = asked.rsplit('/').next().unwrap();
    h.a.ok(&[
        "decisions",
        "answer",
        &h.child,
        id,
        "--in",
        &h.child,
        "--outcome",
        "withdrawn",
        "--reason",
        "settled here",
        "--by",
        "session",
    ]);
    // The bucket lacks the entry; the logs are the same on both sides.
    let added: Vec<String> =
        h.s3.keys_under(&format!("{}ctx/", h.root()))
            .into_iter()
            .filter(|k| !before.contains(k))
            .collect();
    assert!(!added.is_empty());
    for key in added {
        h.s3.remove(&key);
    }
    let log = std::fs::read(h.dir().join(format!("koto-{}.state.jsonl", h.child))).unwrap();
    assert_eq!(h.s3.object(&h.state_key()).unwrap(), log);

    // The session is read from the bucket, where the question is open.
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked], "{read}");
    h.assert_read_from_the_bucket();
}

#[test]
fn a_held_workflow_is_read_from_disk_until_another_machine_goes_on() {
    let h = here_held();
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));
    let asked = h.a.ask(&h.child, "here", "person:owner");
    assert_eq!(
        identities(&h.assert_read_from_disk()),
        std::slice::from_ref(&asked)
    );

    let theirs = h.elsewhere(|h| h.a.ask(&h.child, "elsewhere", "person:owner"));
    let mut listed = identities(&h.a.fleet_read(&h.top));
    listed.sort();
    let mut all = [asked, theirs];
    all.sort();
    assert_eq!(listed, all);
    h.assert_read_from_the_bucket();
}

#[test]
fn a_session_another_machine_replaced_is_followed_to_its_successor() {
    let h = here_held();
    let b = h.replaced_elsewhere();
    let asked = b.ask(&h.child, "after the replace", "person:owner");

    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked], "{read}");
    assert_eq!(read["unread"], json!([]), "{read}");
    assert_eq!(h.gate().0, Some(1));
    h.assert_read_from_the_bucket();
}

#[test]
fn a_session_imported_elsewhere_is_read_from_the_bucket() {
    let h = here_held();
    let b = Home::new(&h.s3, "machine-b");
    std::fs::write(b.ws.join("work.md"), TEMPLATE).unwrap();
    let out = b.run(&["template", "compile", "work.md"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let from = h.a.ws.to_str().unwrap();
    let out = b.run(&["session", "import", &h.child, "--from", from]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    h.assert_read_from_the_bucket();
}

#[test]
fn a_session_of_the_same_name_in_another_workspace_isnt_taken_for_it() {
    let p = pair();
    let apart = p.a.anchor("apart", &[]);
    p.a.held("job", &apart);
    p.b.held("job", &p.child);
    let asked = p.b.ask("job", "theirs", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), [asked]);
    assert_eq!(read["unread"], json!([]), "{read}");
}

#[test]
fn a_session_reached_by_local_links_is_checked_against_the_bucket() {
    let h = here();
    h.s3.remove(&pointer_key(&h.prefix, &h.top, &h.prefix, &h.child));
    let read = h.a.fleet_read(&h.top);
    assert_eq!(read["unread"], json!([]), "{read}");
    assert_eq!(h.gate().0, Some(0));

    // A record another machine added is listed.
    let asked = h.elsewhere(|h| h.a.ask(&h.child, "added", "person:owner"));
    // Recording the question wrote the pointer again.
    h.s3.remove(&pointer_key(&h.prefix, &h.top, &h.prefix, &h.child));
    assert_eq!(identities(&h.a.fleet_read(&h.top)), [asked]);
    assert_eq!(h.gate().0, Some(1));

    // With no listing to confirm it, the session is named.
    h.s3.fail("LIST", &h.root(), 500);
    let read = h.a.fleet_read(&h.top);
    assert!(
        unread(&read)
            .iter()
            .any(|u| u["machine"] == "machine-a" && u["part"] == h.part().as_str()),
        "{read}"
    );
    assert_eq!(h.gate().0, Some(1));
}

#[test]
fn a_linked_session_whose_record_differs_at_the_same_length_is_named_unread() {
    let h = here();
    // An attempt asks nobody anything, so only the read can fail the gate.
    let attempt = h.a.attempt(&h.child, "later", None);
    h.unlink();
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    let key = h.record_key(attempt.rsplit(':').next().unwrap());
    let ours = String::from_utf8(h.s3.object(&key).unwrap()).unwrap();
    let theirs = ours.replace("could not decide later", "could not decide other");
    assert_ne!(ours, theirs);
    assert_eq!(ours.len(), theirs.len());
    h.s3.put(&key, theirs.as_bytes());
    h.assert_unread();
}

#[test]
fn a_session_known_only_through_links_whose_state_moved_elsewhere_is_named_unread() {
    let h = here_held();
    h.unlink();
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    h.s3.put(&format!("{}migrated.json", h.root()), b"{}");
    h.assert_unread();
}

#[test]
fn a_linked_session_whose_copy_here_is_refused_is_named_unread() {
    let h = here_held();
    h.unlink();
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    let staged = h.a.home.join(".koto/sessions/.takeover-job");
    std::fs::create_dir_all(staged).unwrap();
    h.assert_unread();
}

#[test]
fn a_linked_session_that_went_on_on_both_machines_is_named_unread() {
    let h = here_held();
    h.unlink();
    let path = h.dir().join(format!("koto-{}.state.jsonl", h.child));
    let log = std::fs::read_to_string(&path).unwrap();
    let with_event = |at: &str| {
        let mut event: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        event["seq"] = json!(event["seq"].as_u64().unwrap() + 1);
        event["timestamp"] = json!(at);
        format!("{log}{event}\n")
    };
    // One that went on only there is read.
    h.s3.put(
        &h.state_key(),
        with_event("2026-01-01T00:00:01Z").as_bytes(),
    );
    assert_eq!(h.a.fleet_read(&h.top)["unread"], json!([]));
    assert_eq!(h.gate().0, Some(0));

    std::fs::write(&path, with_event("2026-01-01T00:00:02Z")).unwrap();
    h.assert_unread();
}

#[test]
fn a_linked_session_whose_listed_state_file_is_gone_is_named_unread() {
    let h = here();
    h.elsewhere(|h| h.a.ask(&h.child, "continued", "person:owner"));
    h.unlink();
    assert_eq!(h.a.fleet_read(&h.top)["unread"], json!([]));
    assert!(h.fetched(&h.state_key()));

    h.s3.fail("GET", &h.state_key(), 404);
    h.assert_unread();
}

#[test]
fn a_linked_session_of_another_workspace_with_no_state_file_there_is_named_unread() {
    let mut h = here();
    let ws = h.a.ws.clone();
    h.a.ws = mk(ws.with_file_name("apart"));
    let dispatcher = [
        ("KOTO_DISPATCHER_ANCHOR", h.top.as_str()),
        ("KOTO_DISPATCHER_PREFIX", h.prefix.as_str()),
    ];
    let child = h.a.anchor("apart", &dispatcher);
    let apart = prefix_of(&h.s3, &h.a, &child);
    assert_ne!(apart, h.prefix);
    h.a.ws = ws;
    let pointer = pointer_key(&h.prefix, &h.top, &apart, &child);
    assert!(h.s3.object(&pointer).is_some());
    h.s3.remove(&pointer);
    h.child = child;
    h.prefix = apart;
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    h.s3.remove(&h.state_key());
    h.assert_unread();
    for key in h.s3.keys_under(&h.root()) {
        h.s3.remove(&key);
    }
    h.assert_unread();
}

// A copy here that can't say which records are the session's is named in
// `unread`: the next three tests.

#[test]
fn a_copy_of_another_session_is_named_unread() {
    let h = here_held();
    // Another machine removed the session and started one of the same name.
    let asked = h.elsewhere(|h| {
        h.a.ok(&["session", "cleanup", &h.child]);
        h.a.held(&h.child, &h.top);
        h.a.ask(&h.child, "in the new one", "person:owner")
    });
    let read = h.assert_unread_until_status();
    assert_eq!(identities(&read), [asked], "{read}");
}

#[test]
fn a_copy_from_before_a_takeover_is_named_unread() {
    let h = here_held();
    let log = String::from_utf8(h.s3.object(&h.state_key()).unwrap()).unwrap();
    let (header, events) = log.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    header["absorbed"] = json!([{
        "session_id": "11111111-1111-4111-8111-111111111111",
        "name": "earlier",
        "kind": "replaced",
    }]);
    let log = format!("{header}\n{events}");
    h.s3.put(&h.state_key(), log.as_bytes());
    h.assert_unread_until_status();
    assert_eq!(h.gate().0, Some(0));
}

#[test]
fn a_copy_of_a_replaced_session_is_named_unread() {
    let h = here_held();
    h.replaced_elsewhere();
    h.unlink();
    h.assert_unread();
}

#[test]
fn sessions_reached_by_local_links_are_checked_within_the_deadline() {
    let h = here();
    h.s3.remove(&pointer_key(&h.prefix, &h.top, &h.prefix, &h.child));
    let names = copies_on_disk(&h, 160);
    for name in &names {
        let root = format!("{}/{name}/", h.prefix);
        h.s3.stall("LIST", &root, Duration::from_secs(60));
    }
    let started = Instant::now();
    let read = h.a.fleet_read(&h.top);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(28), "took {took:?}");
    for name in &names {
        let part = format!("{}/{name}", h.prefix);
        let named = unread(&read).iter().find(|u| u["part"] == part.as_str());
        let named = named.unwrap_or_else(|| panic!("{name} isn't named: {read}"));
        assert_eq!(named["machine"], "machine-a", "{named}");
    }
    assert!(
        unread(&read)
            .iter()
            .any(|u| u["reason"].as_str().unwrap().contains("20 s")),
        "{read}"
    );
}

/// `n` copies of the child in this machine's store, each under a name and a
/// session id of its own; the bucket holds none of them.
fn copies_on_disk(h: &Here, n: usize) -> Vec<String> {
    let log = std::fs::read_to_string(h.dir().join(format!("koto-{}.state.jsonl", h.child)));
    let log = log.unwrap();
    let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    let id = header["session_id"].as_str().unwrap();
    (0..n)
        .map(|i| {
            let name = format!("{}-{i:03}", h.child);
            let own_id = format!("{}{i:04}", &id[..id.len() - 4]);
            let dir = session_dir(&h.a, &name);
            std::fs::create_dir_all(&dir).unwrap();
            let own = log.replace(&h.child, &name).replace(id, &own_id);
            std::fs::write(dir.join(format!("koto-{name}.state.jsonl")), own).unwrap();
            name
        })
        .collect()
}

/// The machine a read of `h.top` names for the question `identity`.
fn listed_under(read: &Value, identity: &str) -> String {
    let items = read["items"].as_array().unwrap();
    let item = items.iter().find(|i| i["identity"] == json!(identity));
    let item = item.unwrap_or_else(|| panic!("{identity} isn't listed: {read}"));
    item["machine"].as_str().unwrap().to_string()
}

impl Here {
    /// Rewrite the child's log, here and in the bucket, and what this host
    /// noted of it, so that the copy here is still confirmed.
    fn rewrite_log(&self, change: impl FnOnce(&mut Vec<Value>)) {
        let path = self.dir().join(format!("koto-{}.state.jsonl", self.child));
        let log = std::fs::read_to_string(&path).unwrap();
        let before = self.s3.etag_of(&self.state_key()).unwrap();
        let mut lines: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        change(&mut lines);
        let log: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, &log).unwrap();
        self.s3.put(&self.state_key(), log.as_bytes());

        let after = self.s3.etag_of(&self.state_key()).unwrap();
        let stamp_path = self.dir().join("cloud-sync.json");
        let stamp = std::fs::read_to_string(&stamp_path).unwrap();
        assert!(stamp.contains(&before), "{stamp}");
        let mut stamp: Value = serde_json::from_str(&stamp.replace(&before, &after)).unwrap();
        stamp["state_len"] = json!(log.len());
        stamp["state_sha256"] = json!(hex::encode(Sha256::digest(log.as_bytes())));
        std::fs::write(&stamp_path, stamp.to_string()).unwrap();
    }

    /// Take the store prefix out of the child's log.
    fn record_no_prefix(&self) {
        self.rewrite_log(|lines| {
            let store = lines[0]["origin"]["store"].as_object_mut();
            let prefix = store.expect("the header records a store").remove("prefix");
            prefix.expect("the store records a prefix");
        });
    }

    /// Take the machine out of the child's log, as an older koto wrote it.
    fn name_no_machine(&self) {
        self.rewrite_log(|lines| {
            let opened = lines
                .iter_mut()
                .find(|l| l["type"] == "workflow_initialized");
            let payload = opened.expect("an opening event")["payload"].as_object_mut();
            let machine = payload.unwrap().remove("machine");
            machine.expect("the log names a machine");
        });
    }

    fn pointer(&self) -> String {
        pointer_key(&self.prefix, &self.top, &self.prefix, &self.child)
    }

    /// Set `field` of the pointer to the child.
    fn set_in_pointer(&self, field: &str, value: &str) {
        let mut body: Value =
            serde_json::from_slice(&self.s3.object(&self.pointer()).unwrap()).unwrap();
        assert!(body[field].is_string(), "{body}");
        body[field] = json!(value);
        self.s3.put(&self.pointer(), body.to_string().as_bytes());
    }
}

/// A child whose copy here is confirmed, holding one question.
fn here_asked() -> (Here, String) {
    let h = here();
    let asked = h.a.ask(&h.child, "asked", "person:owner");
    (h, asked)
}

#[test]
fn a_question_raised_here_is_listed_under_this_machine() {
    let (h, asked) = here_asked();
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine-a");
    assert!(!h.fetched(&h.pointer()), "the log names the machine");

    h.name_no_machine();
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine-a");
    assert!(h.fetched(&h.pointer()));
}

#[test]
fn a_question_of_a_session_another_machine_opened_is_listed_under_that_machine() {
    let mut h = here();
    let b = h.other_machine();
    h.child = b.child_of("far", &h.top, &h.a, &h.s3);
    b.held("far-job", &h.child);
    let own = b.ask(&h.child, "own", "person:owner");
    let held = b.ask("far-job", "held", "person:owner");
    for session in [h.child.as_str(), "far-job"] {
        copy_dir(&session_dir(&b, session), &session_dir(&h.a, session));
    }
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &own), "machine-b");
    assert_eq!(listed_under(&read, &held), "machine-b");
}

#[test]
fn a_log_and_a_pointer_that_name_no_machine_leave_it_not_known() {
    let (h, asked) = here_asked();
    h.name_no_machine();
    h.s3.fail("GET", &h.pointer(), 500);
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine not known");
    h.s3.clear_faults();

    // A pointer to an earlier session of the name says nothing of this one.
    h.set_in_pointer("holder_session_id", "another session");
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine not known");
}

#[test]
fn the_pointer_is_asked_when_the_version_record_here_isnt_the_buckets() {
    let (h, asked) = here_asked();
    h.set_in_pointer("machine", "machine-c");
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine-a");

    let key = format!("{}version.json", h.root());
    let mut record: Value = serde_json::from_slice(&h.s3.object(&key).unwrap()).unwrap();
    record["version"] = json!(record["version"].as_u64().unwrap() + 1);
    h.s3.put(&key, record.to_string().as_bytes());
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine-c");
}

/// One tree read twice: from the confirmed copies here, and from the bucket
/// once those copies are gone. Both reads say the same.
#[test]
fn a_tree_reads_the_same_from_the_copies_here_and_from_the_bucket() {
    let h = here();
    let (a, top, near) = (&h.a, h.top.as_str(), h.child.as_str());
    let b = h.other_machine();
    let far = &b.child_of("far", top, a, &h.s3);
    let ended = &b.anchor_with(
        "ended",
        &[
            ("KOTO_DISPATCHER_ANCHOR", top),
            ("KOTO_DISPATCHER_PREFIX", &h.prefix),
        ],
        &["--observed-key", "k"],
    );
    a.held("near-job", near);
    b.held("far-job", far);

    // One with options and a key, raised here.
    let need = a.ws.join("need.json");
    let options = json!([
        {"label": "yes", "meaning": "confirmed", "reason": "r", "description": "d"},
        {"label": "no", "meaning": "declined", "reason": "r"},
    ]);
    let need_text = json!({"need_kind": "ask", "context": "c", "problem": "p", "options": options});
    std::fs::write(&need, need_text.to_string()).unwrap();
    let basis = a.attempt(near, "the key", None);
    let raised = a.ok(&[
        "decisions",
        "record",
        near,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=keyed",
        "--subject",
        "text=keyed?",
        "--subject",
        "key=the-key",
        "--subject",
        "recipient=person:owner",
        "--need-file",
        need.to_str().unwrap(),
        "--basis",
        &basis,
        "--by",
        "session",
    ]);
    let identity = |raised: &Value| {
        let session = raised["decision"]["session"]["id"].as_str().unwrap();
        format!("{session}/{}", raised["id"].as_str().unwrap())
    };
    let keyed = identity(&raised);
    let plain = b.ask(far, "plain", "person:owner");
    let of_ended = b.ask(ended, "of the ended one", "person:owner");
    let near_job = a.ask("near-job", "held here", "person:owner");

    // One the workflow's holder passed up to the owner.
    let passed = identity(&b.ok(&[
        "decisions",
        "record",
        "far-job",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=passed up",
        "--subject",
        "text=passed up?",
        "--subject",
        &format!("recipient=session:{far}"),
        "--subject",
        &packet_subject("passed up"),
        "--by",
        "session",
    ]));
    let bring = |session: &str| copy_dir(&session_dir(&b, session), &session_dir(a, session));
    let id = |identity: &str| identity.split_once('/').unwrap().1.to_string();
    let basis = b.attempt(far, "that", Some(&format!("far-job:{}", id(&passed))));
    b.ok(&[
        "decisions",
        "readdress",
        "far-job",
        &id(&passed),
        "--in",
        far,
        "--to",
        "person:owner",
        "--basis",
        &basis,
        "--by",
        "session",
    ]);
    // One the position answered.
    let answered = b.raise(far, "answered", &format!("session:{top}"));
    bring(far);
    a.ok(&[
        "decisions",
        "answer",
        far,
        &id(&answered),
        "--in",
        top,
        "--text",
        "koto",
        "--by",
        "session",
    ]);
    // An entry by a session whose word doesn't count on it.
    let entry = a.ok(&[
        "decisions",
        "carry",
        far,
        &id(&plain),
        "--in",
        near,
        "--to",
        &format!("session:{top}"),
        "--reason",
        "a sibling says so",
        "--by",
        "session",
    ]);
    assert_eq!(entry["counts"], false, "{entry}");
    b.close("ended", "k");
    bring(ended);
    bring("far-job");

    let states: Vec<String> = [near, far, ended, "near-job", "far-job"]
        .iter()
        .map(|s| format!("{}/{s}/koto-{s}.state.jsonl", h.prefix))
        .collect();
    let read = || {
        h.s3.clear_requests();
        let mut read = a.fleet_read(top);
        let fetched = states.iter().filter(|k| h.fetched(k)).count();
        let mut gate = h.gate();
        for list in [&mut read["items"], &mut gate.1["open"]] {
            for item in list.as_array_mut().unwrap() {
                let age = item.as_object_mut().unwrap().remove("age_seconds");
                assert!(age.is_some(), "{item}");
            }
        }
        (read, fetched, gate)
    };
    let (from_disk, fetched, gate_from_disk) = read();
    assert_eq!(fetched, 0, "a state file was fetched");
    let mut listed = identities(&from_disk);
    listed.sort();
    let mut open = vec![keyed, plain.clone(), of_ended.clone(), near_job, passed];
    open.sort();
    assert_eq!(listed, open, "{from_disk}");
    let item = |identity: &str| {
        let items = from_disk["items"].as_array().unwrap();
        items
            .iter()
            .find(|i| i["identity"] == json!(identity))
            .unwrap()
    };
    assert_eq!(item(&of_ended)["raiser_ended"], true, "{from_disk}");
    assert_eq!(item(&plain)["anomalies"].as_array().unwrap().len(), 1);

    for session in [near, far, ended, "near-job", "far-job"] {
        std::fs::remove_dir_all(session_dir(a, session)).unwrap();
    }
    let (from_bucket, fetched, gate_from_bucket) = read();
    assert_eq!(
        fetched,
        states.len(),
        "a session wasn't read from the bucket"
    );
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap();
    assert_eq!(pretty(&from_disk), pretty(&from_bucket));
    assert_eq!(gate_from_disk.0, gate_from_bucket.0);
    assert_eq!(pretty(&gate_from_disk.1), pretty(&gate_from_bucket.1));
}

/// [`here`], with a child opened from another folder, which only the links on
/// this machine lead to. It holds `question`, whose identity comes with it.
fn apart(question: Option<&str>) -> (Here, Option<String>) {
    let mut h = here();
    let ws = h.a.ws.clone();
    h.a.ws = mk(ws.with_file_name("apart"));
    let dispatcher = [
        ("KOTO_DISPATCHER_ANCHOR", h.top.as_str()),
        ("KOTO_DISPATCHER_PREFIX", h.prefix.as_str()),
    ];
    let child = h.a.anchor("apart", &dispatcher);
    let asked = question.map(|q| h.a.ask(&child, q, "person:owner"));
    let prefix = prefix_of(&h.s3, &h.a, &child);
    assert_ne!(prefix, h.prefix);
    h.a.ws = ws;
    h.s3.remove(&pointer_key(&h.prefix, &h.top, &prefix, &child));
    h.child = child;
    h.prefix = prefix;
    (h, asked)
}

/// [`apart`], with a log that records no store prefix, so that koto looks
/// the child's place up in the bucket.
fn unplaced(question: Option<&str>) -> (Here, Option<String>) {
    let (h, asked) = apart(question);
    h.record_no_prefix();
    (h, asked)
}

impl Here {
    /// The child is named under this machine by its name alone, for a reason
    /// that starts with `why`, and the gate doesn't pass because of it.
    fn assert_place_unread(&self, why: &str) -> Value {
        let read = self.a.fleet_read(&self.top);
        let named = unread(&read).iter().find(|u| u["part"] == self.child);
        let named = named.unwrap_or_else(|| panic!("the child isn't named: {read}"));
        assert_eq!(named["machine"], "machine-a", "{named}");
        let reason = named["reason"].as_str().unwrap();
        assert!(reason.starts_with(why), "{reason}");
        let (code, verdict) = self.gate();
        assert_eq!(code, Some(1), "{verdict}");
        assert!(names(&verdict["unknown"], &self.child), "{verdict}");
        read
    }

    /// Put a second copy of the child under another prefix, the one this
    /// machine's sync stamp names from now on.
    fn copy_to_a_second_place(&self) {
        let second = "0123456789abcdef";
        for key in self.s3.keys_under(&self.root()) {
            let body = self.s3.object(&key).unwrap();
            self.s3.put(&key.replacen(&self.prefix, second, 1), &body);
        }
        let path = self.dir().join("cloud-sync.json");
        let stamp = std::fs::read_to_string(&path).unwrap();
        assert!(stamp.contains(&self.prefix), "{stamp}");
        std::fs::write(&path, stamp.replace(&self.prefix, second)).unwrap();
    }
}

const PLACE_READ: &str = "the session's place in the bucket couldn't be looked up";
const TWO_PLACES: &str = "two places in the bucket hold a copy of it";

/// `log` with its last event once more, as the next one.
fn one_event_more(log: &str) -> String {
    let mut event: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    event["seq"] = json!(event["seq"].as_u64().unwrap() + 1);
    format!("{log}{event}\n")
}

#[test]
fn a_child_known_only_from_the_bucket_below_a_linked_session_is_listed() {
    let h = here();
    let b = h.other_machine();
    let below = b.child_of("below", &h.child, &h.a, &h.s3);
    let asked = b.ask(&below, "below", "person:owner");
    h.unlink();

    let read = h.a.fleet_read(&h.top);
    assert_eq!(
        identities(&read),
        [asked.as_str()],
        "the read covers children pointers written by other machines: {read}"
    );
    assert_eq!(listed_under(&read, &asked), "machine-b");
    assert_eq!(read["unread"], json!([]), "{read}");
    assert_eq!(h.gate().0, Some(1));
}

#[test]
fn a_workflow_known_only_from_the_bucket_below_a_linked_session_is_listed() {
    let h = here();
    let asked = h.elsewhere(|h| {
        h.a.held("job", &h.child);
        h.a.ask("job", "held below", "person:owner")
    });
    std::fs::remove_dir_all(session_dir(&h.a, "job")).unwrap();
    h.unlink();

    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked], "{read}");
    assert_eq!(read["unread"], json!([]), "{read}");
    assert_eq!(h.gate().0, Some(1));
}

#[test]
fn children_of_a_linked_session_that_cant_be_listed_are_named_unread() {
    let h = here();
    // The copy here isn't current, so the children are listed on their own.
    // An attempt asks nobody anything, so only the read can fail the gate.
    h.elsewhere(|h| h.a.attempt(&h.child, "later", None));
    h.unlink();
    assert_eq!(h.a.fleet_read(&h.top)["unread"], json!([]));
    assert_eq!(h.gate().0, Some(0));

    let children = format!("{}ctx/koto/dispatched/", h.root());
    h.s3.fail("LIST", &children, 500);
    let read = h.assert_unread();
    let part = format!("children of {}", h.part());
    assert!(names(&read["unread"], &part), "{read}");
}

#[test]
fn a_session_reached_by_links_and_by_a_pointer_is_read_once() {
    for held_here in [true, false] {
        let (h, asked) = here_asked();
        let below = h.a.child_of("below", &h.child, &h.a, &h.s3);
        let asked_below = h.a.ask(&below, "below", "person:owner");
        // A pointer back up, so that following pointers would never end.
        let up = h.s3.object(&h.pointer()).unwrap();
        let back = pointer_key(&h.prefix, &below, &h.prefix, &h.child);
        h.s3.put(&back, &up);
        h.unlink();
        if !held_here {
            std::fs::remove_dir_all(session_dir(&h.a, &below)).unwrap();
        }

        let read = h.a.fleet_read(&h.top);
        let mut listed = identities(&read);
        listed.sort();
        let mut both = [asked, asked_below];
        both.sort();
        assert_eq!(listed, both, "held_here={held_here}: {read}");
        assert_eq!(read["unread"], json!([]), "held_here={held_here}: {read}");
    }
}

#[test]
fn a_linked_session_whose_place_cant_be_looked_up_is_named_unread() {
    let (h, _) = unplaced(None);
    h.assert_read_from_disk();
    assert_eq!(h.gate().0, Some(0));

    h.s3.fail("LIST", &h.root(), 500);
    h.assert_place_unread(PLACE_READ);
    h.s3.clear_faults();
    h.s3.stall("LIST", &h.root(), Duration::from_secs(60));
    h.assert_place_unread(PLACE_READ);
}

#[test]
fn a_question_held_here_is_listed_when_its_sessions_place_isnt_known() {
    let (h, asked) = unplaced(Some("held here"));
    let asked = asked.unwrap();
    h.s3.fail("LIST", &h.root(), 500);
    let read = h.assert_place_unread(PLACE_READ);
    assert_eq!(identities(&read), [asked.as_str()], "{read}");
    assert_eq!(listed_under(&read, &asked), "machine-a");
}

#[test]
fn a_linked_session_the_bucket_holds_no_copy_of_is_read_from_disk() {
    let (h, asked) = unplaced(Some("held here"));
    for key in h.s3.keys_under(&h.root()) {
        h.s3.remove(&key);
    }
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked.unwrap()], "{read}");
    assert_eq!(read["unread"], json!([]), "{read}");
}

#[test]
fn a_linked_session_with_a_copy_in_two_places_is_named_unread() {
    let (h, _) = unplaced(None);
    h.copy_to_a_second_place();
    h.assert_place_unread(TWO_PLACES);

    let (h, asked) = unplaced(Some("held here"));
    h.copy_to_a_second_place();
    let read = h.assert_place_unread(TWO_PLACES);
    assert_eq!(identities(&read), [asked.unwrap()], "{read}");
}

#[test]
fn places_of_linked_sessions_are_looked_up_within_the_deadline() {
    let (h, _) = unplaced(None);
    let names = copies_on_disk(&h, 12);
    for name in &names {
        let root = format!("{}/{name}/", h.prefix);
        h.s3.stall("LIST", &root, Duration::from_secs(60));
    }
    let started = Instant::now();
    let read = h.a.fleet_read(&h.top);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(28), "took {took:?}");
    for name in &names {
        let named = unread(&read).iter().any(|u| u["part"] == name.as_str());
        assert!(named, "{name} isn't named: {read}");
    }
}

#[test]
fn a_linked_sessions_question_is_listed_under_the_machine_its_log_names() {
    let mut h = here();
    let b = h.other_machine();
    h.child = b.child_of("far", &h.top, &h.a, &h.s3);
    let asked = b.ask(&h.child, "theirs", "person:owner");
    copy_dir(&session_dir(&b, &h.child), &h.dir());
    h.unlink();
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine-b");

    // The check fails: the copy here is named under this machine, and its
    // question still under the one its log names.
    h.s3.fail("LIST", &h.root(), 500);
    let read = h.assert_unread();
    assert_eq!(listed_under(&read, &asked), "machine-b");
    let part = h.part();
    let named = unread(&read).iter().find(|u| u["part"] == part.as_str());
    assert_eq!(named.unwrap()["machine"], "machine-a", "{read}");
}

#[test]
fn a_linked_session_whose_log_names_no_machine_leaves_it_not_known() {
    let (h, asked) = here_asked();
    h.name_no_machine();
    h.unlink();
    let read = h.assert_read_from_disk();
    assert_eq!(listed_under(&read, &asked), "machine not known");

    h.s3.fail("LIST", &h.root(), 500);
    let read = h.assert_unread();
    assert_eq!(listed_under(&read, &asked), "machine not known");
}

#[test]
fn two_copies_that_record_no_session_id_arent_taken_for_one_session() {
    let more_there = |h: &Here| {
        let log = String::from_utf8(h.s3.object(&h.state_key()).unwrap()).unwrap();
        h.s3.put(&h.state_key(), one_event_more(&log).as_bytes());
    };
    let (h, _) = apart(None);
    more_there(&h);
    assert_eq!(h.a.fleet_read(&h.top)["unread"], json!([]));
    assert_eq!(h.gate().0, Some(0));

    let (h, _) = apart(None);
    h.rewrite_log(|lines| lines[0]["session_id"] = json!(""));
    more_there(&h);
    h.assert_unread();
}

/// [`here`], with a session `twin` that this machine holds below the child,
/// which only links lead to.
struct Twins {
    h: Here,
    twin: String,
    /// The session id of the twin here.
    id: String,
    /// Its log and the pointer to it.
    log: String,
    pointer: String,
}

const SECOND: &str = "0123456789abcdef";

impl Twins {
    fn new() -> Self {
        let h = here();
        let twin = h.a.child_of("twin", &h.child, &h.a, &h.s3);
        h.unlink();
        let object = |key: &str| String::from_utf8(h.s3.object(key).unwrap()).unwrap();
        let log = object(&format!("{}/{twin}/koto-{twin}.state.jsonl", h.prefix));
        let pointer = object(&pointer_key(&h.prefix, &h.child, &h.prefix, &twin));
        let body: Value = serde_json::from_str(&pointer).unwrap();
        let id = body["holder_session_id"].as_str().unwrap().to_string();
        Twins {
            h,
            twin,
            id,
            log,
            pointer,
        }
    }

    /// The part a session of the twin's name at the second place is named by.
    fn part(&self) -> String {
        format!("{SECOND}/{}", self.twin)
    }

    /// Put a session of the twin's name, with the session id `id`, at the
    /// second place, and a pointer under the child that leads there.
    fn plant(&self, id: &str) {
        let state = format!("{}/koto-{}.state.jsonl", self.part(), self.twin);
        let s3 = &self.h.s3;
        s3.put(&state, self.log.replace(&self.id, id).as_bytes());
        let key = pointer_key(&self.h.prefix, &self.h.child, SECOND, &self.twin);
        s3.put(&key, self.pointer.replace(&self.id, id).as_bytes());
    }

    /// The session at the second place is named, and the gate doesn't pass
    /// because of it; the reason.
    fn assert_named(&self, what: &str) -> String {
        let part = self.part();
        let read = self.h.a.fleet_read(&self.h.top);
        let named = unread(&read).iter().find(|u| u["part"] == part.as_str());
        let named = named.unwrap_or_else(|| panic!("{what}: it isn't named: {read}"));
        let (code, verdict) = self.h.gate();
        assert_eq!(code, Some(1), "{what}: {verdict}");
        assert!(names(&verdict["unknown"], &part), "{what}: {verdict}");
        named["reason"].as_str().unwrap().to_string()
    }

    fn assert_nothing_unread(&self) {
        let read = self.h.a.fleet_read(&self.h.top);
        assert_eq!(read["unread"], json!([]), "{read}");
        assert_eq!(self.h.gate().0, Some(0));
    }
}

#[test]
fn a_session_of_a_members_name_below_a_linked_session_is_named_unread() {
    let t = Twins::new();
    t.assert_nothing_unread();

    t.plant("another-session");
    let other = t.assert_named("another session");
    assert!(other.contains("another session of that name"), "{other}");
    t.plant(&t.id);
    let copy = t.assert_named("the same session");
    assert!(copy.contains("from another place"), "{copy}");
    // With no id, the pointer itself is refused.
    t.plant("");
    t.assert_named("no session id");
}

#[test]
fn the_source_of_an_import_below_a_linked_session_is_passed_over() {
    let t = Twins::new();
    let marker_of = |prefix: &str| format!("{prefix}/{}/migrated.json", t.twin);
    let marker = marker_of(SECOND);
    let mark = |prefix: &str, id: &str| {
        let target = json!({
            "session": t.twin, "session_id": id, "workspace": "/work", "prefix": prefix,
        });
        let body = json!({"schema": 1, "target": target});
        t.h.s3.put(&marker, body.to_string().as_bytes());
    };
    // The marker is asked for only where two sessions share a name.
    t.h.s3.clear_requests();
    t.assert_nothing_unread();
    assert!(!t.h.fetched(&marker_of(&t.h.prefix)));

    t.plant("the-source");
    t.assert_named("no marker");
    mark(&t.h.prefix, &t.id);
    t.assert_nothing_unread();

    mark(&t.h.prefix, "a-third-session");
    t.assert_named("a marker for another session");
    mark("fedcba9876543210", &t.id);
    t.assert_named("a marker for another place");
    t.h.s3.put(&marker, b"{}");
    t.assert_named("a marker with no target");
    mark(&t.h.prefix, &t.id);
    t.h.s3.fail("GET", &marker, 500);
    t.assert_named("a marker that can't be fetched");
}

#[test]
fn two_copies_are_settled_by_a_read_from_the_folder_the_session_was_opened_in() {
    let (mut h, asked) = unplaced(Some("held here"));
    h.copy_to_a_second_place();
    h.assert_place_unread(TWO_PLACES);

    h.a.ws = h.a.ws.with_file_name("apart");
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked.unwrap()], "{read}");
    assert_eq!(read["unread"], json!([]), "{read}");
}

/// A position opened from another folder, whose log records no store prefix,
/// so that koto looks its own place up in the bucket. `write` ran in that
/// folder, and what it returned comes with the position. Both `top` and
/// `child` are the position, so each helper that acts on the child acts on
/// it.
fn unplaced_position<T>(write: impl FnOnce(&Here) -> T) -> (Here, T) {
    let mut h = here();
    let ws = h.a.ws.clone();
    h.a.ws = mk(ws.with_file_name("apart"));
    let position = h.a.anchor("position", &[]);
    let prefix = prefix_of(&h.s3, &h.a, &position);
    assert_ne!(prefix, h.prefix);
    h.top = position.clone();
    h.child = position;
    h.prefix = prefix;
    let written = write(&h);
    h.a.ws = ws;
    h.record_no_prefix();
    (h, written)
}

/// Raise a question in the position on this machine.
fn ask_here(h: &Here) -> String {
    h.a.ask(&h.child, "held here", "person:owner")
}

#[test]
fn a_position_whose_place_cant_be_looked_up_is_named_unread() {
    let (h, ()) = unplaced_position(|_| ());
    assert_eq!(h.a.fleet_read(&h.top)["unread"], json!([]));
    assert_eq!(h.gate().0, Some(0));
    h.s3.fail("LIST", &h.root(), 500);
    assert_eq!(h.gate().0, Some(1), "the gate passed");
    h.assert_place_unread(PLACE_READ);

    let (h, asked) = unplaced_position(ask_here);
    h.s3.fail("LIST", &h.root(), 500);
    let read = h.assert_place_unread(PLACE_READ);
    assert_eq!(identities(&read), [asked.as_str()], "{read}");
    assert_eq!(unread(&read).len(), 1, "{read}");
    assert_eq!(listed_under(&read, &asked), "machine-a");
}

#[test]
fn a_position_with_a_copy_in_two_places_is_named_unread() {
    let (h, ()) = unplaced_position(|_| ());
    h.copy_to_a_second_place();
    assert_eq!(h.gate().0, Some(1), "the gate passed");
    h.assert_place_unread(TWO_PLACES);

    let (mut h, asked) = unplaced_position(ask_here);
    h.copy_to_a_second_place();
    let read = h.assert_place_unread(TWO_PLACES);
    assert_eq!(identities(&read), [asked.as_str()], "{read}");
    assert_eq!(unread(&read).len(), 1, "{read}");

    // The folder it was opened in settles which copy is the position's.
    h.a.ws = h.a.ws.with_file_name("apart");
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked], "{read}");
    assert_eq!(read["unread"], json!([]), "{read}");
}

#[test]
fn a_position_whose_place_lookup_never_answers_is_named_within_the_deadline() {
    let (h, ()) = unplaced_position(|_| ());
    h.s3.stall("LIST", &h.root(), Duration::from_secs(60));
    let started = Instant::now();
    let read = h.a.fleet_read(&h.top);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(28), "took {took:?}");
    let named = unread(&read).iter().find(|u| u["part"] == h.top.as_str());
    let named = named.unwrap_or_else(|| panic!("the position isn't named: {read}"));
    let reason = named["reason"].as_str().unwrap();
    assert!(reason.starts_with(PLACE_READ), "{reason}");
}

#[test]
fn a_position_whose_place_is_found_is_read_from_the_bucket() {
    let (h, mut both) = unplaced_position(|h| {
        let theirs = h.elsewhere(|h| h.a.ask(&h.child, "only there", "person:owner"));
        [ask_here(h), theirs]
    });
    both.sort();
    let assert_whole = |h: &Here| {
        let read = h.a.fleet_read(&h.top);
        let mut listed = identities(&read);
        listed.sort();
        assert_eq!(listed, both, "{read}");
        assert_eq!(read["unread"], json!([]), "{read}");
    };
    assert_whole(&h);

    // Longer than a request below the position is waited for (3 s).
    h.s3.stall("LIST", &h.root(), Duration::from_secs(5));
    let started = Instant::now();
    assert_whole(&h);
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(5), "nothing was looked up");
}

#[test]
fn a_position_whose_place_is_found_is_looked_up_once() {
    let (h, asked) = unplaced_position(ask_here);
    h.s3.clear_requests();
    let read = h.a.fleet_read(&h.top);
    assert_eq!(identities(&read), [asked], "{read}");
    let requests = h.s3.requests();
    assert_eq!(requests.len(), 11, "{requests:?}");
}

#[test]
fn an_anchor_of_unknown_place_leaves_the_rest_of_its_family_listed() {
    let mut h = here();
    let ws = h.a.ws.clone();
    h.a.ws = mk(ws.with_file_name("apart"));
    let first = h.a.anchor_with("fam", &[], &["--observed-key=k1"]);
    h.a.close("fam", "k1");
    h.prefix = prefix_of(&h.s3, &h.a, &first);
    h.child = first;
    h.a.ws = ws;
    h.record_no_prefix();
    h.top = h.a.anchor("fam", &[]);
    assert_eq!(h.top, format!("{}-s2", h.child));
    let asked = h.a.ask(&h.top, "of the second", "person:owner");

    h.s3.fail("LIST", &h.root(), 500);
    let read = h.a.fleet_read(&h.top);
    assert_eq!(read["covered"], json!([h.child, h.top]), "{read}");
    assert_eq!(identities(&read), [asked], "{read}");
    let parts: Vec<&Value> = unread(&read).iter().map(|u| &u["part"]).collect();
    assert_eq!(parts, [&json!(h.child)], "{read}");
}
