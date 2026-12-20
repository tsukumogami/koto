//! `koto session ensure` keeps to its 5 s run deadline when the bucket
//! doesn't answer (issue 1113). niwa runs it and then `koto session needed`
//! inside 10 s, so a run that waits on the bucket past its deadline is
//! killed before it can say what it left.
//!
//! Every test runs the real binary in a throwaway home against the stand-in
//! bucket of `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::process::Stdio;
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::{workspace_prefix, Home, Out, BUCKET, TEMPLATE};

/// Longer than any command here may take: a reply held this long never
/// comes as far as the command can tell.
const NEVER: Duration = Duration::from_secs(120);

/// No answer a moment old stands in for a request. The sessions here were
/// made just before the run, so by default some checks would be borrowed
/// from the commands that made them, depending on how long those took.
const FRESH: &[(&str, &str)] = &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")];

/// The run's 5 s deadline, with room for a loaded host.
const ENDED_BY: Duration = Duration::from_secs(7);

/// Start `name` in `home`'s workspace, with `env` set.
fn init(home: &Home, env: &[(&str, &str)], name: &str) {
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let out = home.run_env(
        env,
        &["init", name, "--template", template.to_str().unwrap()],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
}

/// Start `parent`, and `child` under an anchor `parent` dispatched, with a
/// question the child raised.
fn pair(home: &Home, parent: &str, child: &str) {
    init(home, &[], parent);
    let prefix = workspace_prefix(&home.ws);
    let anchor = home.anchor(
        &format!("h-{child}"),
        &[
            ("KOTO_DISPATCHER_ANCHOR", parent),
            ("KOTO_DISPATCHER_PREFIX", &prefix),
        ],
    );
    init(home, &[("KOTO_ANCHOR", &anchor)], child);
    home.raise_to(child, "q1", None);
}

/// Run `koto session ensure` on the workspace and say how long it took.
/// A run still going at `within` is killed and fails the test.
fn ensure_within(home: &Home, within: Duration) -> (Out, Duration) {
    let ws = home.ws.to_str().unwrap();
    let started = Instant::now();
    let mut run = home
        .command_env(FRESH, &["session", "ensure", ws])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    while run.try_wait().unwrap().is_none() {
        if started.elapsed() > within {
            run.kill().unwrap();
            let out = run.wait_with_output().unwrap();
            panic!(
                "koto session ensure was still running after {within:?}\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = started.elapsed();
    let out = run.wait_with_output().unwrap();
    (
        Out {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        took,
    )
}

/// A bucket that takes each request and never answers doesn't hold the run
/// past its deadline, and the run says it stopped.
#[test]
fn a_bucket_that_never_answers_ends_at_the_deadline() {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    pair(&home, "cp", "cpw");
    s3.set_latency(NEVER);
    let (out, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(out.code, Some(1), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["stopped"], true, "{}", out.stdout);
}

/// The keys of the decision copies in the bucket.
fn copies(s3: &FakeS3) -> Vec<String> {
    s3.keys()
        .into_iter()
        .filter(|k| k.contains("/ctx/koto/children/"))
        .collect()
}

/// Remove every decision copy from the bucket and return their keys, as if
/// the records had been written before copies existed.
fn lose_copies(s3: &FakeS3) -> Vec<String> {
    let keys = copies(s3);
    for key in &keys {
        s3.remove(key);
    }
    keys
}

/// The names `field` of a run's summary lists.
fn names(out: &Out, field: &str) -> Vec<String> {
    out.json()[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect()
}

/// Sessions the run couldn't read are named and counted as unread, never
/// passed over as having nothing to copy, and the next run, with the bucket
/// answering, writes what the first one missed.
#[test]
fn what_a_silent_bucket_hid_is_unread_and_the_next_run_writes_it() {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let children = ["cpw-a", "cpw-b", "cpw-c"];
    for child in children {
        pair(&home, &format!("{child}-up"), child);
    }
    let missing = lose_copies(&s3);
    assert_eq!(missing.len(), children.len(), "{missing:?}");

    s3.set_latency(NEVER);
    let (out, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(out.code, Some(1), "{}\n{}", out.stdout, out.stderr);
    let unread = names(&out, "unread");
    for child in children {
        assert!(unread.iter().any(|s| s == child), "{child}: {unread:?}");
    }
    let count = format!("{} session(s) not checked", unread.len());
    assert!(out.stderr.contains(&count), "{}", out.stderr);
    assert!(copies(&s3).is_empty());

    s3.set_latency(Duration::ZERO);
    let (again, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(again.code, Some(0), "{}\n{}", again.stdout, again.stderr);
    assert!(names(&again, "unread").is_empty(), "{}", again.stdout);
    assert_eq!(copies(&s3), missing);
}

/// A put the deadline cuts off leaves the copy owed, and when it landed
/// after all, the next run finds it in place rather than writing a second.
#[test]
fn a_put_cut_off_by_the_deadline_stays_owed_and_is_found_in_place() {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    pair(&home, "cp", "cpw");
    let missing = lose_copies(&s3);
    assert_eq!(missing.len(), 1, "{missing:?}");

    s3.hold("PUT", &missing[0], NEVER);
    let (out, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(out.code, Some(1), "{}\n{}", out.stdout, out.stderr);
    let summary = out.json();
    assert_eq!(summary["stopped"], true, "{}", out.stdout);
    assert_eq!(summary["owed"][0]["session"], "cpw", "{}", out.stdout);
    assert_eq!(copies(&s3), missing, "it landed, unknown to the run");

    let (again, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(again.code, Some(0), "{}\n{}", again.stdout, again.stderr);
    assert_eq!(copies(&s3), missing);
}

/// What niwa runs before it removes an instance: `ensure`, then `needed`,
/// inside 10 s, with the path kept.
#[test]
fn ensure_then_needed_on_a_silent_bucket_end_inside_ten_seconds() {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    pair(&home, "cp", "cpw");
    s3.set_latency(NEVER);
    let started = Instant::now();
    let (out, _) = ensure_within(&home, ENDED_BY);
    assert_eq!(out.code, Some(1), "{}\n{}", out.stdout, out.stderr);
    let needed = home.run(&["session", "needed", home.ws.to_str().unwrap()]);
    let took = started.elapsed();
    eprintln!("ensure then needed on a silent bucket: {took:?}");
    assert_ne!(needed.code, Some(0), "{}\n{}", needed.stdout, needed.stderr);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// `children` sessions, each reporting to a parent of its own, whose copies
/// the bucket lost; the copies' keys.
fn uncopied(s3: &FakeS3, home: &Home, children: usize) -> Vec<String> {
    for i in 0..children {
        pair(home, &format!("k{i}-up"), &format!("k{i}"));
    }
    let missing = lose_copies(s3);
    assert_eq!(missing.len(), children, "{missing:?}");
    missing
}

/// How many runs of `ensure` it takes to exit 0 with `missing` back in the
/// bucket; `None` when `at_most` runs don't.
fn runs_to_finish(s3: &FakeS3, home: &Home, missing: &[String], at_most: usize) -> Option<usize> {
    for run in 1..=at_most {
        let (out, took) = ensure_within(home, ENDED_BY);
        eprintln!(
            "{} children, run {run}: {:?} in {took:?}",
            missing.len(),
            out.code
        );
        if run == 1 {
            let waiting = s3.not_gathered();
            assert!(
                waiting.iter().all(|keys| keys.is_empty()),
                "never asked for side by side: {waiting:?}\n{}",
                out.stderr
            );
        }
        if out.code == Some(0) {
            assert_eq!(copies(s3), missing);
            return Some(run);
        }
    }
    None
}

/// Sessions don't wait for each other, so on a slow bucket a run costs about
/// what its slowest session does, not the sum of them all. The bucket here
/// answers no session's first listing until every child's is waiting, and no
/// copy's write until every copy's is: a run that checks, or writes, one
/// session after another never gets past the first. Nothing is timed but the
/// run's own deadline, and every other reply comes at once.
#[test]
fn every_childs_listing_and_write_wait_side_by_side() {
    for children in [3, 6, 12] {
        let s3 = FakeS3::start(BUCKET);
        let home = Home::new(&s3, "machine-a");
        let missing = uncopied(&s3, &home, children);
        let prefix = workspace_prefix(&home.ws);
        let listings: Vec<String> = (0..children).map(|i| format!("{prefix}/k{i}/")).collect();
        s3.gather("LIST", &listings);
        s3.gather("PUT", &missing);
        assert_eq!(runs_to_finish(&s3, &home, &missing, 1), Some(1));
    }
}

/// How long real runs take on a bucket that answers each request after
/// 300 ms. It measures the host as much as koto, so it isn't part of the
/// suite: run it by name with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement: its result depends on the host's speed"]
fn runs_needed_at_300_ms_a_request() {
    for children in [3, 6, 12, 16, 24] {
        let s3 = FakeS3::start(BUCKET);
        let home = Home::new(&s3, "machine-a");
        let missing = uncopied(&s3, &home, children);
        s3.set_latency(Duration::from_millis(300));
        let runs = runs_to_finish(&s3, &home, &missing, 5);
        eprintln!("{children} children: finished in {runs:?} runs");
    }
}
