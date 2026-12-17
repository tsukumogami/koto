//! The session-mode read on a large store (DESIGN-session-mode.md,
//! Decision 2).
//!
//! Seeds 5,000 anchors in a scratch local store: every tenth anchor and
//! the first of every chain carry a mode file, and runs of eight are linked
//! into chains the way a cleared context links them. Then it reads the
//! newest anchor of one chain with `koto::session::mode::get` and checks
//! two things:
//!
//! 1. the read opened exactly the chain's anchors and nothing else (the
//!    primary check: a store scan would show here first), and
//! 2. it finished in under two seconds.
//!
//! Either failure exits non-zero. The bench is a plain `main` (`harness =
//! false`), since one read's bound is the claim, not a distribution.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use koto::session::anchor::{anchor_key_path, anchor_name, write_anchor_key, MODE_KEY};
use koto::session::anchor_chain::seed_anchor;
use koto::session::local::LocalBackend;
use koto::session::mode;

const ANCHORS: usize = 5_000;
const CHAIN: usize = 8;
const BOUND: Duration = Duration::from_secs(2);

fn id(i: usize) -> String {
    format!("bench-{i:05}")
}

fn seed(base: &Path, store: &LocalBackend) {
    for i in 0..ANCHORS {
        let pred = (i % CHAIN != 0).then(|| anchor_name(&id(i - 1)));
        seed_anchor(base, &id(i), pred.as_deref()).expect("seed an anchor");
        if i % 10 == 0 || i % CHAIN == 0 {
            let body = r#"{"v":1,"record":{"mode":"auto","origin":"hand","set_by":"person","label":"bench","set_at":"2026-12-17T20:00:00.000Z"}}"#;
            write_anchor_key(store, &anchor_name(&id(i)), MODE_KEY, body.as_bytes())
                .expect("seed a mode file");
        }
    }
}

fn main() -> std::process::ExitCode {
    let tmp = tempfile::TempDir::new().expect("scratch dir");
    let base = tmp.path().join("sessions");
    let store = LocalBackend::with_base_dir(base.clone());
    seed(&base, &store);

    // The newest anchor of a chain in the middle of the store.
    let head = (ANCHORS / 2 / CHAIN) * CHAIN + CHAIN - 1;
    assert!(anchor_key_path(&store, &anchor_name(&id(head - 7)), MODE_KEY).exists());

    let start = Instant::now();
    let read = mode::get(&store, &id(head), SystemTime::now(), None).expect("read");
    let took = start.elapsed();

    println!(
        "session_mode_read: {ANCHORS} anchors, chain of {CHAIN}: opened {} anchors in {took:?}, \
         because {:?}",
        read.anchors_opened, read.answer.because
    );
    let mut failed = false;
    if read.anchors_opened != CHAIN {
        eprintln!(
            "BREACH: the read opened {} anchors; its chain has {CHAIN}",
            read.anchors_opened
        );
        failed = true;
    }
    if took >= BOUND {
        eprintln!("BREACH: the read took {took:?}, over {BOUND:?}");
        failed = true;
    }
    if failed {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}
