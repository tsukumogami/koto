//! Declared waits keep the session store additive (PRD-declared-waits R29).
//!
//! - A session log koto v0.55.0, the release before waits, wrote reads as
//!   `none-declared`. The log is `tests/fixtures/wait-compat/v0.55.0/wf/`,
//!   written by that release (`init`, then one `again` tick) with its host
//!   paths and machine name replaced by `@ROOT@` and `fixture-host`; the
//!   test puts the store's root back in place of `@ROOT@`.
//! - A log holding `wait_recorded` and `wait_ended` keeps the header's
//!   `schema_version`, the same one v0.55.0 wrote.
//! - The previous release reads that log without error. Always run: the
//!   event types v0.55.0's reader parses to a typed payload
//!   (`tests/fixtures/wait-compat/v0.55.0-event-types.txt`, taken from its
//!   source) don't include the two wait types, so its reader lands them in
//!   `Unknown` and reads on, and every other type the log holds is one it
//!   parses. Opt in to running the release itself by setting
//!   `KOTO_COMPAT_V0_55_BIN` to a koto v0.55.0 binary (its `koto version`
//!   must say 0.55.0): it runs `koto status` on the log and must exit 0 and
//!   report the state this build reports. Without the variable that part
//!   passes having checked nothing, and says so.
//!
//! Everything sits in a temporary directory used as `HOME`, `KOTO_HOME` and
//! the session store.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/wait_store.rs"]
mod wait_store;

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use wait_store::Store;

const BIN_VAR: &str = "KOTO_COMPAT_V0_55_BIN";
const WAIT_TYPES: [&str; 2] = ["wait_recorded", "wait_ended"];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wait-compat")
}

/// The v0.55.0 session `wf`, planted in `store` with its paths restored.
fn plant_v0_55_session(store: &Store) {
    let from = fixtures().join("v0.55.0/wf");
    let to = store.sessions().join("wf");
    std::fs::create_dir_all(&to).unwrap();
    let root = store.root.to_str().unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            to.join(path.file_name().unwrap()),
            text.replace("@ROOT@", root),
        )
        .unwrap();
    }
}

fn v0_55_header() -> Value {
    let lines = wait_store::read_lines(&fixtures().join("v0.55.0/wf/koto-wf.state.jsonl"));
    lines[0].clone()
}

/// The event types v0.55.0's reader parses to a typed payload.
fn v0_55_types() -> Vec<String> {
    std::fs::read_to_string(fixtures().join("v0.55.0-event-types.txt"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// `wf` with a wait recorded, cleared and recorded again, so its log holds
/// both wait event types.
fn waited_session() -> Store {
    let store = Store::new();
    store.init("wf");
    store.set("wf", &json!([wait_store::checks_task_item("b7")]), None);
    store.run(&["wait", "clear", "wf"]);
    store.set("wf", &json!([wait_store::checks_task_item("b8")]), None);
    store
}

#[test]
fn a_v0_55_log_reads_none_declared() {
    let store = Store::new();
    plant_v0_55_session(&store);
    let r = store.show("wf");
    assert_eq!(r["armed"], false, "{r}");
    assert_eq!(r["reason"], "none-declared", "{r}");
    assert!(r["wait"].is_null(), "{r}");
    assert_eq!(r["needs"], json!([]), "{r}");
}

#[test]
fn a_log_holding_wait_records_keeps_the_schema_version() {
    let store = waited_session();
    let lines = store.lines("wf");
    for ty in WAIT_TYPES {
        assert!(lines.iter().any(|l| l["type"] == ty), "no {ty} in the log");
    }
    assert_eq!(lines[0]["schema_version"], v0_55_header()["schema_version"]);
}

#[test]
fn v0_55s_reader_parses_every_other_type_and_lands_the_wait_types_in_unknown() {
    let known = v0_55_types();
    assert!(known.iter().any(|t| t == "evidence_submitted"), "{known:?}");
    for ty in WAIT_TYPES {
        assert!(!known.iter().any(|t| t == ty), "v0.55.0 parses {ty}");
    }
    let store = waited_session();
    for line in &store.lines("wf")[1..] {
        let ty = line["type"].as_str().unwrap();
        assert!(
            WAIT_TYPES.contains(&ty) || known.iter().any(|t| t == ty),
            "the log holds {ty}, which v0.55.0 doesn't parse"
        );
    }
}

/// The v0.55.0 binary the run opted in with; `None` when it didn't.
fn old_binary() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(BIN_VAR)?);
    let out = std::process::Command::new(&path)
        .arg("version")
        .output()
        .unwrap();
    let version = String::from_utf8_lossy(&out.stdout);
    assert!(
        version.starts_with("koto 0.55.0 "),
        "{} is not koto v0.55.0: {version}",
        path.display()
    );
    Some(path)
}

#[test]
fn koto_v0_55_reads_a_log_holding_wait_records() {
    let Some(old) = old_binary() else {
        eprintln!("{BIN_VAR} is not set; the v0.55.0 compatibility check did not run");
        return;
    };
    let store = waited_session();
    let ours: Value =
        serde_json::from_str(store.output(store.koto(), &["status", "wf"], 0).trim()).unwrap();
    let mut cmd = std::process::Command::new(old);
    koto_command::scrub(&mut cmd);
    store.setup(&mut cmd);
    let theirs: Value =
        serde_json::from_str(store.output(cmd, &["status", "wf"], 0).trim()).unwrap();
    assert_eq!(theirs["current_state"], ours["current_state"], "{theirs}");
    assert_eq!(theirs["current_state"], "work");
}
