//! Concurrent appends to one session log (DESIGN-koto-failure-reporting.md,
//! Decision 4: the per-session append lock).
//!
//! Other processes append while a tick appends. Each append reads the log's
//! last seq and writes the next one; without a lock around that window two
//! processes can take the same seq. This test runs twenty `koto decisions
//! record` processes against one session while a `koto next` advances it and a
//! thread appends through the idempotent path, and checks the log comes out
//! with every seq exactly once, in order, and every decision logged exactly
//! once. Twenty `koto context get` processes, run as the tick's own scripts,
//! read at the same time: each read is in the read spool exactly once, and
//! none is in the log. With the append lock removed
//! it fails: two appends take the same seq, and the tick's next read of the
//! log refuses it as corrupted ("sequence gap").

#![cfg(unix)]

#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};

use assert_fs::TempDir;
use koto::engine::persistence::append_event_idempotent;
use koto::engine::types::{now_iso8601, EventPayload};
use serde_json::Value;

const READERS: usize = 20;
const WRITERS: usize = 20;
const IDEMPOTENT_APPENDS: usize = 10;
const ROUNDS: usize = 3;
const NOTE: &str = "shared note";

fn sessions_base(dir: &Path) -> PathBuf {
    dir.join("sessions")
}

fn koto(dir: &Path) -> StdCommand {
    let mut cmd = koto_command::koto_std();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.current_dir(dir);
    cmd.env("KOTO_SESSIONS_BASE", sessions_base(dir));
    cmd.env("HOME", dir);
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.env_remove("KOTO_WORKFLOWS_DIR");
    // Every command runs as `s`'s own agent session, whose anchor holds it.
    cmd.env("KOTO_ANCHOR", "anchor-own");
    cmd
}

fn run_ok(dir: &Path, args: &[&str]) {
    let out = koto(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "koto {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A chain of states, each behind a passing command gate that takes a
/// moment, so one `koto next` appends a gate_evaluated and a transitioned
/// per state spread over the time the readers run.
fn chain_template(states: usize) -> String {
    let mut yaml =
        String::from("---\nname: append-race\nversion: \"1.0\"\ninitial_state: s0\nstates:\n");
    for i in 0..states {
        yaml.push_str(&format!(
            "  s{i}:\n    gates:\n      g:\n        type: command\n        command: \"sleep 0.02\"\n    transitions:\n      - target: s{}\n",
            i + 1
        ));
    }
    yaml.push_str(&format!("  s{states}:\n    terminal: true\n---\n"));
    for i in 0..=states {
        yaml.push_str(&format!("\n## s{i}\n\nStep {i}.\n"));
    }
    yaml
}

#[test]
fn concurrent_appends_keep_seq_unique_and_every_event_and_read_recorded_once() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    std::fs::create_dir_all(sessions_base(dir)).unwrap();
    run_ok(
        dir,
        &[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "own",
            "--source",
            "startup",
        ],
    );
    let template = dir.join("race.md");
    std::fs::write(&template, chain_template(12)).unwrap();
    run_ok(
        dir,
        &["init", "s", "--template", template.to_str().unwrap()],
    );
    let note = dir.join("note.txt");
    std::fs::write(&note, NOTE).unwrap();
    run_ok(
        dir,
        &[
            "context",
            "add",
            "s",
            "note",
            "--from-file",
            note.to_str().unwrap(),
        ],
    );
    std::fs::write(
        dir.join("decision.json"),
        r#"{"choice": "a", "rationale": "b", "alternatives_considered": []}"#,
    )
    .unwrap();
    let log = sessions_base(dir).join("s").join("koto-s.state.jsonl");

    for round in 0..ROUNDS {
        let tick = koto(dir)
            .args(["next", "s", "--no-cleanup"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let writers: Vec<_> = (0..WRITERS)
            .map(|_| {
                koto(dir)
                    .args(["decisions", "record", "s", "--with-data", "@decision.json"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                // Each reader carries the tick's marker naming `s`, as a
                // command `s`'s own tick runs does.
                koto(dir)
                    .env("KOTO_TICK_SESSION", "s")
                    .args(["context", "get", "s", "note"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let log_for_thread = log.clone();
        let idempotent = std::thread::spawn(move || {
            for i in 0..IDEMPOTENT_APPENDS {
                let intent = format!("round {round} append {i}");
                append_event_idempotent(
                    &log_for_thread,
                    &EventPayload::IntentUpdated {
                        intent: intent.clone(),
                    },
                    // The time matters: a read is logged, not spooled, when
                    // the log's last event is more than two minutes old.
                    &now_iso8601(),
                    "s",
                    Some(&format!("race-{round}-{i}")),
                )
                .unwrap();
            }
        });

        for writer in writers {
            let out = writer.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "a writer failed: {} {}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            );
        }
        for reader in readers {
            let out = reader.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "a reader failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), NOTE);
        }
        let out = tick.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "koto next failed: {} {}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        idempotent.join().unwrap();
    }

    let raw = std::fs::read_to_string(&log).unwrap();
    let events: Vec<Value> = raw
        .lines()
        .skip(1)
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("torn line {l:?}: {e}")))
        .collect();
    let seqs: Vec<u64> = events.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    let expected: Vec<u64> = (1..=seqs.len() as u64).collect();
    assert_eq!(
        seqs, expected,
        "seq must run 1..=n with no gap or duplicate"
    );

    let count = |kind: &str| events.iter().filter(|e| e["type"] == kind).count();
    assert_eq!(count("decision_recorded"), WRITERS * ROUNDS);
    assert_eq!(count("context_read"), 0, "no read is in the log");
    // The ticks ended visits on the way, each taking the reads made by then
    // out of the spool and into the run journal.
    let lines = |path: &Path| -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("torn line {l:?}: {e}")))
            .collect()
    };
    let spooled = lines(&log.with_file_name("context-reads.jsonl"))
        .iter()
        .filter(|e| e["type"] == "context_read" && e["payload"]["reader"] == "cli")
        .count() as u64;
    let journaled: u64 = lines(&sessions_base(dir).join("_run_journal.jsonl"))
        .iter()
        .filter(|r| r["kind"] == "context_reads" && r["koto.context.reader"] == "cli")
        .map(|r| r["koto.context.read_count"].as_u64().unwrap())
        .sum();
    assert_eq!(
        spooled + journaled,
        (READERS * ROUNDS) as u64,
        "every read is spooled or journaled exactly once"
    );
    let idempotent = events
        .iter()
        .filter(|e| {
            e["type"] == "intent_updated"
                && e["payload"]["intent"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("round "))
        })
        .count();
    assert_eq!(idempotent, IDEMPOTENT_APPENDS * ROUNDS);
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "transitioned" && e["payload"]["to"] == "s12"),
        "the tick advanced through the chain"
    );
}
