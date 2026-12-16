//! Writes and the session list on a store with many sessions (koto#938).
//!
//! A measurement, not a check: it is ignored, and prints wall time, CPU time
//! and bucket requests for `koto decisions record` and `koto session list`
//! on a synthetic store under both backends. Run it with
//! `BUSY_SESSIONS=1600 BUSY_LATENCY_MS=100 cargo test --test
//! store_write_scale_test -- --ignored --nocapture`. The checks that hold
//! the behaviour are in `tests/store_lock_holder_test.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use std::time::{Duration, Instant};

const AGENT: &str = "11111111-2222-3333-4444-555555555555";

/// An anchor `top` holding `mine`, plus `unrelated` sessions under other
/// anchors, half of them finished.
struct Store {
    s3: FakeS3,
    home: Home,
    top: String,
}

fn store(unrelated: usize) -> Store {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    a.held("mine", &top);
    let others: Vec<String> = (0..(unrelated / 20).max(1))
        .map(|i| a.anchor(&format!("other{i}"), &[]))
        .collect();
    let template = a.ws.join("work.md");
    std::thread::scope(|scope| {
        for w in 0..16 {
            let (a, others, template) = (&a, &others, &template);
            scope.spawn(move || {
                for j in (w..unrelated).step_by(16) {
                    let name = format!("u{j}");
                    let anchor = others[j % others.len()].as_str();
                    let out = a.run_env(
                        &[("KOTO_ANCHOR", anchor)],
                        &["init", &name, "--template", template.to_str().unwrap()],
                    );
                    assert_eq!(out.code, Some(0), "{}", out.stderr);
                    if j % 2 == 0 {
                        let out = a.run_env(
                            &[("KOTO_ANCHOR", anchor)],
                            &["next", &name, "--to", "done", "--no-cleanup"],
                        );
                        assert_eq!(out.code, Some(0), "{}", out.stderr);
                    }
                }
            });
        }
    });
    Store { s3, home: a, top }
}

fn record_args() -> Vec<&'static str> {
    vec![
        "decisions",
        "record",
        "mine",
        "--kind=judgment",
        "--outcome=settled",
        "--subject",
        "what=probe",
        "--reason",
        "probe",
    ]
}

#[test]
#[ignore = "a measurement, minutes long"]
fn scale_probe_record_and_list() {
    let var = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let sessions = var("BUSY_SESSIONS", 1600) as usize;
    let latency = Duration::from_millis(var("BUSY_LATENCY_MS", 0));
    let t = Instant::now();
    let st = store(sessions);
    eprintln!("set up {sessions} sessions in {:?}", t.elapsed());
    st.s3.set_latency(latency);
    let cpu = || {
        // SAFETY: getrusage fills the struct it is handed.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut u) };
        let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        secs(u.ru_utime) + secs(u.ru_stime)
    };
    for backend in ["cloud", "local"] {
        let env = [
            ("KOTO_ANCHOR", st.top.as_str()),
            ("CLAUDE_CODE_SESSION_ID", AGENT),
            ("KOTO_SESSION_BACKEND", backend),
        ];
        for (label, args) in [
            ("decisions record", record_args()),
            ("session list", vec!["session", "list"]),
        ] {
            for round in 0..2 {
                st.s3.clear_requests();
                let before = cpu();
                let t = Instant::now();
                let out = st.home.run_env(&env, &args);
                let took = t.elapsed();
                assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
                let reqs = st.s3.requests();
                let mut by: std::collections::BTreeMap<String, usize> = Default::default();
                for r in &reqs {
                    let k = match &r.list_prefix {
                        Some(p) => format!("LIST {}", shape(p)),
                        None => format!("{} {}", r.method, shape(&r.key)),
                    };
                    *by.entry(k).or_default() += 1;
                }
                eprintln!(
                    "{backend} round {round} {label}: wall {took:?}, cpu {:.2}s, {} requests",
                    cpu() - before,
                    reqs.len()
                );
                for (k, n) in by.iter().filter(|(_, n)| **n > 2) {
                    eprintln!("    {n:5} {k}");
                }
            }
        }
    }
}

/// A key with session names folded, so requests group by kind.
fn shape(key: &str) -> String {
    key.split('/')
        .map(|p| {
            if p.starts_with('u') && p[1..].chars().all(|c| c.is_ascii_digit()) && p.len() > 1 {
                "<u>".to_string()
            } else if p.starts_with("anchor-") {
                "<anchor>".to_string()
            } else {
                p.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}
