//! `koto session ensure` keeps to its 6 s run deadline when the bucket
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

/// The run's 6 s deadline, with room for a loaded host.
const ENDED_BY: Duration = Duration::from_secs(8);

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
        .command_env(&[], &["session", "ensure", ws])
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
