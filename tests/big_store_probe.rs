//! A reproducible large cloud store, and the timings of the reads `shirabe
//! question pending` makes against it. Ignored by default: it's a
//! measurement, not a check, and a 2000-session build takes several minutes.
//!
//! The store, on the fake bucket with `PROBE_LATENCY_MS` (default 100) added
//! to every reply once it's built:
//!
//! - machine-a: anchor `top`; workflows `mine0`..`mine2` held by it;
//!   `PROBE_J` (default 5) provisional judgments in `mine1` and as many in
//!   `mine1s`, which supersedes `mine1` (so the run `S` = `mine1s` holds
//!   2 x `PROBE_J`); an owner question in each of `mine1`, `mine2`, `mine1s`.
//! - machine-b: anchor `kid` dispatched by `top`, holding `kidwork` with an
//!   owner question.
//! - `PROBE_N` (default 2000) more sessions on machine-a and `PROBE_N`/2 on
//!   machine-b, held by `PROBE_N`/20 and `PROBE_N`/40 anchors dispatched by
//!   `top` and homed in each machine's run directory (100 and 50 at 2000).
//!   Every tenth session is superseded; every fiftieth has an owner question
//!   and a judgment.
//!
//! `probe_all` times, for each koto in `PROBE_BINS` (`label=path,...`), the
//! three raw reads (`decisions open --person=owner --at=mine1s`, `decisions
//! attempts --at=mine1s --result=provisional`, `decisions precedent
//! --person=owner --chain=mine1s`) cold (the workspace migration's marker
//! removed) and warm, each stopped at the cap shirabe gives it (25, 10 and
//! 10 seconds). Then, for each shirabe in `PROBE_SHIRABES`, `question
//! pending --in mine1s` and `question attempt`, over the last koto, before
//! and after `decisions backfill-aimed-index` builds the bucket's index of
//! aimed records. `PROBE_WRAP` is a directory holding a `koto` that logs
//! each call to `PROBE_KOTO_LOG` and runs `PROBE_REAL_KOTO`.
//! The wrapper logs when a call exits, so a call stopped at its cap leaves
//! no line, only a gap between the lines around it:
//!
//! ```sh
//! #!/bin/sh
//! s=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
//! "$PROBE_REAL_KOTO" "$@"
//! rc=$?
//! e=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
//! echo "$s $e rc=$rc koto $*" >> "$PROBE_KOTO_LOG"
//! exit $rc
//! ```
//!
//! cargo test --release --test big_store_probe probe_all -- --ignored --nocapture

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use std::path::Path;
use std::time::{Duration, Instant};

fn run_bin(h: &Home, bin: &Path, env: &[(&str, &str)], args: &[&str]) -> (Out, Duration) {
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear()
        .current_dir(&h.ws)
        .env(
            "PATH",
            format!("{}:{SYSTEM_PATH}", bin.parent().unwrap().display()),
        )
        .env("HOME", &h.home)
        .env(
            koto_command::TEST_ACCOUNT_HOME,
            koto_command::test_account_home(),
        )
        .env("XDG_CACHE_HOME", &h.cache)
        .env("KOTO_MACHINE_NAME", &h.machine)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", &h.endpoint)
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
        .args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let t = Instant::now();
    let o = cmd.output().unwrap();
    (
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        t.elapsed(),
    )
}

fn ok(h: &Home, bin: &Path, env: &[(&str, &str)], args: &[&str]) {
    let (o, _) = run_bin(h, bin, env, args);
    assert_eq!(o.code, Some(0), "{args:?}\n{}\n{}", o.stdout, o.stderr);
}

const TEMPLATE: &str = "---\nname: work\nversion: \"1.0\"\ninitial_state: start\nstates:\n  start:\n    transitions:\n      - target: done\n  done:\n    terminal: true\n---\n\n## start\n\nWork.\n\n## done\n\nDone.\n";

fn raise(h: &Home, bin: &Path, s: &str, q: &str) {
    let qs = format!("question={q}");
    let text = format!("text={q}?");
    ok(
        h,
        bin,
        &[],
        &[
            "decisions",
            "record",
            s,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &qs,
            "--subject",
            &text,
            "--by",
            "session",
            "--subject",
            "recipient=person:owner",
        ],
    );
}

fn judge(h: &Home, bin: &Path, s: &str, i: usize) {
    let q = format!("what=j{i}");
    ok(
        h,
        bin,
        &[],
        &[
            "decisions",
            "record",
            s,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            &q,
            "--subject",
            "result=provisional",
            "--by",
            "session",
        ],
    );
}

/// The store: on machine-a, anchor `top` with workflows holding decisions
/// and owner questions, `mine1` superseded by `mine1s` (S), and `n`
/// unrelated sessions under other anchors, one in ten superseded, one in
/// fifty with an owner question and a judgment. On machine-b, a child
/// anchor of `top` with work and a question, and `n / 2` unrelated
/// sessions of its own. `bin` builds; `sup` (a koto that supersedes under
/// the cloud backend) writes the supersedes.
fn build(s3: &FakeS3, bin: &Path, sup: &Path, n: usize) -> (Home, Home, String) {
    let a = Home::new(s3, "machine-a");
    let b = Home::new(s3, "machine-b");
    let top = a.anchor("top", &[]);
    let mut ts = Vec::new();
    for h in [&a, &b] {
        let template = h.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        ts.push(template.to_str().unwrap().to_string());
    }
    let t = &ts[0];
    for i in 0..3 {
        ok(
            &a,
            bin,
            &[("KOTO_ANCHOR", top.as_str())],
            &["init", &format!("mine{i}"), "--template", t],
        );
    }
    let j: usize = std::env::var("PROBE_J")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    for i in 0..j {
        judge(&a, bin, "mine1", i);
    }
    raise(&a, bin, "mine1", "q-top");
    raise(&a, bin, "mine2", "q-top2");
    ok(
        &a,
        sup,
        &[("KOTO_ANCHOR", top.as_str())],
        &[
            "init",
            "mine1s",
            "--template",
            t,
            "--continues",
            "mine1",
            "--supersede",
        ],
    );
    for i in j..2 * j {
        judge(&a, bin, "mine1s", i);
    }
    raise(&a, bin, "mine1s", "q-s");
    let kid = b.child_of("kid", &top, &a, s3);
    ok(
        &b,
        bin,
        &[("KOTO_ANCHOR", kid.as_str())],
        &["init", "kidwork", "--template", &ts[1]],
    );
    raise(&b, bin, "kidwork", "q-kid");
    for (h, count, t) in [(&a, n, &ts[0]), (&b, n / 2, &ts[1])] {
        // Every unrelated anchor is a child of `top`, so it names a
        // dispatcher and the store migration owes it a pointer.
        let others: Vec<String> = (0..(count / 20).max(1))
            .map(|i| h.child_of(&format!("other{i}"), &top, &a, s3))
            .collect();
        std::thread::scope(|scope| {
            for w in 0..16 {
                let (h, others, t) = (h, &others, t);
                scope.spawn(move || {
                    for j in (w..count).step_by(16) {
                        let name = format!("u{j}");
                        let anchor = others[j % others.len()].as_str();
                        ok(
                            h,
                            bin,
                            &[("KOTO_ANCHOR", anchor)],
                            &["init", &name, "--template", t],
                        );
                        if j % 50 == 0 {
                            raise(h, bin, &name, "q-unrelated");
                            judge(h, bin, &name, 0);
                        }
                        if j % 10 == 0 {
                            ok(
                                h,
                                sup,
                                &[("KOTO_ANCHOR", anchor)],
                                &[
                                    "init",
                                    &format!("{name}s"),
                                    "--template",
                                    t,
                                    "--continues",
                                    &name,
                                    "--supersede",
                                ],
                            );
                        }
                    }
                });
            }
        });
    }
    (a, b, top)
}

fn spawn_bin(h: &Home, bin: &Path, cwd: &Path, args: &[&str]) -> std::process::Child {
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear()
        .current_dir(cwd)
        .env(
            "PATH",
            format!("{}:{SYSTEM_PATH}", bin.parent().unwrap().display()),
        )
        .env("HOME", &h.home)
        .env(
            koto_command::TEST_ACCOUNT_HOME,
            koto_command::test_account_home(),
        )
        .env("XDG_CACHE_HOME", &h.cache)
        .env("KOTO_MACHINE_NAME", &h.machine)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", &h.endpoint)
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .args(args);
    cmd.spawn().unwrap()
}

/// Run to the end, or kill at `cap`; the wall time and whether it finished.
fn capped(h: &Home, bin: &Path, cwd: &Path, args: &[&str], cap: Duration) -> (Duration, bool) {
    let t = Instant::now();
    let mut c = spawn_bin(h, bin, cwd, args);
    loop {
        if c.try_wait().unwrap().is_some() {
            return (t.elapsed(), true);
        }
        if t.elapsed() >= cap {
            let _ = c.kill();
            let _ = c.wait();
            return (t.elapsed(), false);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn clear_markers(h: &Home) {
    let _ = std::fs::remove_dir_all(h.home.join(".koto/fleet/migrated-v1"));
}

fn shirabe_run(
    a: &Home,
    shirabe: &Path,
    real: &Path,
    wrap: &Path,
    log: &Path,
    args: &[&str],
) -> (Duration, std::process::Output) {
    let mut cmd = std::process::Command::new(shirabe);
    cmd.env_clear()
        .current_dir(&a.ws)
        .env("PATH", format!("{}:{SYSTEM_PATH}", wrap.display()))
        .env("PROBE_REAL_KOTO", real)
        .env("PROBE_KOTO_LOG", log)
        .env("HOME", &a.home)
        .env(
            koto_command::TEST_ACCOUNT_HOME,
            koto_command::test_account_home(),
        )
        .env("XDG_CACHE_HOME", &a.cache)
        .env("KOTO_MACHINE_NAME", &a.machine)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", &a.endpoint)
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
        .args(args);
    let t = Instant::now();
    let o = cmd.output().unwrap();
    (t.elapsed(), o)
}

/// One store, every timing: the three raw reads per koto build, cold (the
/// workspace's migration marker gone) and warm, each held to the cap shirabe
/// gives it; then `pending` and `attempt` per shirabe build, over the last
/// koto build.
#[test]
#[ignore = "a measurement"]
fn probe_all() {
    let bins: Vec<(String, std::path::PathBuf)> = std::env::var("PROBE_BINS")
        .unwrap()
        .split(',')
        .map(|p| {
            let (l, b) = p.split_once('=').unwrap();
            (l.to_string(), b.into())
        })
        .collect();
    let shirabes: Vec<(String, std::path::PathBuf)> = std::env::var("PROBE_SHIRABES")
        .unwrap()
        .split(',')
        .map(|p| {
            let (l, b) = p.split_once('=').unwrap();
            (l.to_string(), b.into())
        })
        .collect();
    let wrap = std::path::PathBuf::from(std::env::var("PROBE_WRAP").unwrap());
    let log = std::path::PathBuf::from(std::env::var("PROBE_KOTO_LOG").unwrap());
    let n: usize = std::env::var("PROBE_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let latency = Duration::from_millis(
        std::env::var("PROBE_LATENCY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100),
    );
    let s3 = FakeS3::start(BUCKET);
    let t = Instant::now();
    let (a, b, _top) = build(&s3, &bins[0].1, &bins[bins.len() - 1].1, n);
    let count = |h: &Home| {
        std::fs::read_dir(h.home.join(".koto/sessions"))
            .map(|d| d.count())
            .unwrap_or(0)
    };
    eprintln!(
        "== n={n} built in {:.0}s; sessions a {} b {}; latency {latency:?}",
        t.elapsed().as_secs_f64(),
        count(&a),
        count(&b)
    );
    s3.set_latency(latency);
    let reads: [(&str, &[&str], u64); 3] = [
        (
            "open",
            &[
                "decisions",
                "open",
                "--person=owner",
                "--at=mine1s",
                "--format=v1",
            ],
            25,
        ),
        (
            "attempts",
            &[
                "decisions",
                "attempts",
                "--at=mine1s",
                "--result=provisional",
            ],
            10,
        ),
        (
            "precedent",
            &["decisions", "precedent", "--person=owner", "--chain=mine1s"],
            10,
        ),
    ];
    let puts = |s3: &FakeS3| s3.requests().iter().filter(|q| q.method == "PUT").count();
    for (label, bin) in &bins {
        for (name, args, cap) in reads {
            clear_markers(&a);
            for run in ["cold", "again", "warm"] {
                s3.clear_requests();
                let (took, done) = capped(&a, bin, &a.ws, args, Duration::from_secs(cap));
                eprintln!(
                    "koto={label} {name} {run}: {:.2}s finished {done} (cap {cap}s), puts {}",
                    took.as_secs_f64(),
                    puts(&s3)
                );
            }
        }
    }
    let real = &bins[bins.len() - 1].1;
    for phase in ["no aimed index", "aimed index built"] {
        if phase == "aimed index built" {
            let (out, took) = run_bin(&a, real, &[], &["decisions", "backfill-aimed-index"]);
            eprintln!(
                "backfill: {:.2}s code {:?} {}",
                took.as_secs_f64(),
                out.code,
                out.stderr.chars().take(300).collect::<String>()
            );
            for (name, args, cap) in reads {
                let (took, done) = capped(&a, real, &a.ws, args, Duration::from_secs(cap));
                eprintln!(
                    "koto=branch (indexed) {name}: {:.2}s finished {done}",
                    took.as_secs_f64()
                );
            }
        }
        eprintln!("-- {phase}");
        for (label, shirabe) in &shirabes {
            clear_markers(&a);
            for run in ["cold", "warm", "warm"] {
                let (took, o) = shirabe_run(
                    &a,
                    shirabe,
                    real,
                    &wrap,
                    &log,
                    &["question", "pending", "--in", "mine1s"],
                );
                let v: Option<serde_json::Value> = serde_json::from_slice(&o.stdout).ok();
                let listing = v.as_ref().and_then(|v| v.get("listing").cloned());
                let prov = v
                    .as_ref()
                    .and_then(|v| v.pointer("/provisional"))
                    .map(|p| p.to_string().chars().take(60).collect::<String>());
                eprintln!(
                "shirabe={label} [{phase}] pending {run}: {:.2}s exit {:?} listing {listing:?} provisional {prov:?}",
                took.as_secs_f64(),
                o.status.code()
            );
                if o.status.code() != Some(0) {
                    eprintln!(
                        "  {}",
                        String::from_utf8_lossy(&o.stderr)
                            .chars()
                            .take(400)
                            .collect::<String>()
                    );
                }
            }
            for i in 0..2 {
                let what = format!("probe {label} {i}");
                let (took, o) = shirabe_run(
                    &a,
                    shirabe,
                    real,
                    &wrap,
                    &log,
                    &[
                        "question", "attempt", "--in", "mine1s", "--what", &what, "--result",
                        "decided", "--chosen", "a",
                    ],
                );
                eprintln!(
                    "shirabe={label} [{phase}] attempt {i}: {:.2}s exit {:?} {}",
                    took.as_secs_f64(),
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr)
                        .chars()
                        .take(300)
                        .collect::<String>()
                );
            }
        }
    }
    let _ = b;
}
