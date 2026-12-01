//! `koto session workflows`: the workflows an agent session ran, through
//! `koto_session_reader::chain::session_workflows`, the same read a program
//! linking the crate makes.
//!
//! Unlike the older `koto session` reads, which print a refusal on stdout,
//! every refusal here prints nothing on stdout and one JSON object on
//! stderr, `{"error", "command"}`, with `"unknown": [<ID>]` added for an id
//! no anchor was opened for. A program reading stdout as the answer never
//! mistakes a refusal for one.

use std::ffi::OsString;

use koto_session_reader::chain::{
    self, ChainSource, PositionState, ReadError, ReadState, Stop, WorkflowEntry, WorkflowsOptions,
    WorkflowsRead,
};
use koto_session_reader::source::LocalDirSource;

use crate::session::chain_source::BucketChainSource;
use crate::session::cloud::CloudBackend;
use crate::session::local::repo_id;

use super::{EXIT_CALLER_ERROR, EXIT_INFRASTRUCTURE};

/// The verb, as its refusals name it.
const COMMAND: &str = "session workflows";

/// The exit code for an id no anchor was opened for.
const EXIT_UNKNOWN: i32 = 4;

/// End the process with `code`: nothing on stdout, the refusal object on
/// stderr.
fn refuse(error: &str, unknown: Option<&str>, code: i32) -> ! {
    let mut body = serde_json::json!({ "error": error, "command": COMMAND });
    if let Some(id) = unknown {
        body["unknown"] = serde_json::json!([id]);
    }
    eprintln!("{body}");
    crate::exit::exit(code);
}

/// Whether `args` (the process's arguments after the program name) run
/// this verb: their first two words, past a global `--workspace` and its
/// value, are `session workflows`.
pub(super) fn names_this_verb(args: impl IntoIterator<Item = OsString>) -> bool {
    let mut words = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.to_string_lossy().into_owned();
        if words.is_empty() && arg == "--workspace" {
            args.next();
            continue;
        }
        if words.is_empty() && arg.starts_with("--workspace=") {
            continue;
        }
        words.push(arg);
        if words.len() == 2 {
            break;
        }
    }
    words == ["session", "workflows"]
}

/// Refuse a usage error clap found under this verb: exit 2 with the
/// verb's error object. The message is clap's first line, without its usage
/// text.
pub(super) fn refuse_usage(err: &clap::Error) -> ! {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let message = match (err.kind(), err.get(ContextKind::InvalidArg)) {
        (ErrorKind::UnknownArgument, Some(ContextValue::String(arg))) => {
            format!("unexpected argument '{arg}'")
        }
        _ => "invalid usage; see koto session workflows --help".to_string(),
    };
    refuse(&message, None, EXIT_CALLER_ERROR)
}

/// The store the configured backend keeps, opened for reading: the local
/// sessions directory, or under the cloud backend the bucket, under this
/// directory's workspace prefix, through a read-only reader. Templates are
/// read only from the cache koto itself compiles them into, and finished
/// records from this host's sessions directory, on either backend.
fn open_store() -> anyhow::Result<Box<dyn ChainSource>> {
    let (dir, cloud) = super::session::needed_store()?;
    let cache = crate::cache::cache_dir();
    let Some(cloud) = cloud else {
        return Ok(Box::new(
            LocalDirSource::new(dir)?.with_template_cache(cache),
        ));
    };
    let prefix = repo_id(&std::env::current_dir()?)?;
    let host = LocalDirSource::mirror(dir.clone())?.with_template_cache(cache);
    let bucket = CloudBackend::bucket_reader(dir, &cloud)?;
    Ok(Box::new(BucketChainSource::new(bucket, prefix, host)))
}

/// Handle `koto session workflows --harness-session <ID> [--json]`.
pub fn handle(harness: Option<&str>, json: bool) -> anyhow::Result<()> {
    let Some(harness) = harness else {
        refuse(
            "a harness session id is required: pass --harness-session <ID>",
            None,
            EXIT_CALLER_ERROR,
        );
    };
    // Checked before the store is opened, so a malformed id exits 2 even
    // where the store can't be read.
    if !chain::valid_harness_session(harness) {
        refuse(
            "the harness session id must match ^[A-Za-z0-9_-]{1,128}$ and not end in \
             -closed or -s<n>",
            None,
            EXIT_CALLER_ERROR,
        );
    }
    let source = match open_store() {
        Ok(source) => source,
        Err(e) => refuse(
            &format!("the session store can't be read: {e:#}"),
            None,
            EXIT_INFRASTRUCTURE,
        ),
    };
    let read = match chain::session_workflows(&*source, harness, WorkflowsOptions::default()) {
        Ok(read) => read,
        Err(ReadError::UnknownName(_)) => {
            refuse("unknown harness session", Some(harness), EXIT_UNKNOWN)
        }
        Err(e) => refuse(&e.to_string(), None, e.exit_code()),
    };
    if json {
        println!("{}", serde_json::to_string(&read)?);
    } else {
        print!("{}", text(&read));
    }
    Ok(())
}

/// The text form: one tab-separated line per workflow, then the reason a
/// read is incomplete. Not a stable shape; the JSON is.
fn text(read: &WorkflowsRead) -> String {
    let mut out = String::new();
    for w in &read.workflows {
        let mark = if w.read == ReadState::Removed {
            "removed"
        } else if read.current.as_deref() == Some(w.name.as_str()) {
            "current"
        } else {
            "past"
        };
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            escaped(&w.name),
            escaped(w.current_state.as_deref().unwrap_or("?")),
            position(w),
            mark
        ));
    }
    if !read.complete {
        let reason = match read.stop {
            Some(stop) => stop_name(stop).to_string(),
            None => format!("{} refused", read.refused),
        };
        out.push_str(&format!("incomplete: {reason}\n"));
    }
    out
}

fn position(w: &WorkflowEntry) -> String {
    match (w.position.state, w.position.n, w.position.m) {
        (PositionState::WithTotal, Some(n), Some(m)) => format!("{n}/{m}"),
        (PositionState::WithoutTotal, Some(n), _) => n.to_string(),
        _ => "?".to_string(),
    }
}

/// A stop's name, as the JSON spells it.
fn stop_name(stop: Stop) -> &'static str {
    match stop {
        Stop::HopCap => "hop_cap",
        Stop::RequestBudget => "request_budget",
        Stop::BrokenHop => "broken_hop",
        Stop::PointersPredateRecord => "pointers_predate_record",
    }
}

/// `value` with each control character escaped, so a state name a
/// template author chose can't move the terminal's cursor or break a line.
fn escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn names_this_verb_reads_past_a_workspace_flag() {
        assert!(names_this_verb(args(&["session", "workflows"])));
        assert!(names_this_verb(args(&["session", "workflows", "--bogus"])));
        assert!(names_this_verb(args(&[
            "--workspace",
            "x",
            "session",
            "workflows"
        ])));
        assert!(names_this_verb(args(&[
            "--workspace=x",
            "session",
            "workflows"
        ])));
        assert!(!names_this_verb(args(&["session", "list", "--bogus"])));
        assert!(!names_this_verb(args(&["session"])));
        assert!(!names_this_verb(args(&["workflows", "--bogus"])));
    }

    #[test]
    fn stop_names_match_the_json() {
        for stop in [
            Stop::HopCap,
            Stop::RequestBudget,
            Stop::BrokenHop,
            Stop::PointersPredateRecord,
        ] {
            assert_eq!(
                serde_json::to_value(stop).unwrap(),
                serde_json::Value::from(stop_name(stop))
            );
        }
    }

    /// The reader's id rule and the one `koto session anchor open` applies
    /// are two copies, since the reader crate can't import koto; they must
    /// accept and refuse the same ids.
    #[test]
    fn the_id_rule_matches_anchor_open() {
        let long = "a".repeat(129);
        let max = "a".repeat(128);
        for id in [
            "1f3c",
            "a_b-c",
            max.as_str(),
            long.as_str(),
            "",
            "bad/id",
            "x-closed",
            "x-s2",
            "x-s1",
            "x-s0",
            "x-s02",
            "x-s10",
            "x-s",
            "x-sa",
            "x-s4294967295",
            "x-s4294967296",
        ] {
            assert_eq!(
                chain::valid_harness_session(id),
                crate::session::anchor::validate_harness_session(id).is_ok(),
                "{id}"
            );
        }
    }

    #[test]
    fn escaped_keeps_text_and_escapes_control_characters() {
        assert_eq!(escaped("deploy-7"), "deploy-7");
        assert_eq!(escaped("a\tb\nc\u{1b}[2J"), "a\\tb\\nc\\u{1b}[2J");
    }

    /// A read whose one workflow has a control character in its name and
    /// in its state, as a hostile store could plant.
    fn hostile_read() -> WorkflowsRead {
        WorkflowsRead {
            v: chain::WORKFLOWS_READ_VERSION,
            harness_session: "h".into(),
            store: chain::StoreKind::Local,
            complete: true,
            stop: None,
            refused: 0,
            anchors: Vec::new(),
            current: None,
            workflows: vec![WorkflowEntry {
                name: "w\u{1b}[2J".into(),
                session_id: None,
                anchor: "anchor-h".into(),
                first_held_at: None,
                read: ReadState::Ok,
                unreadable: Vec::new(),
                current_state: Some("s\ttab\u{7}".into()),
                terminal: Some(false),
                finished_at: None,
                transitions: None,
                position: chain::Position::UNKNOWN,
            }],
        }
    }

    #[test]
    fn the_text_form_escapes_control_characters_in_names_and_states() {
        let out = text(&hostile_read());
        assert_eq!(out, "w\\u{1b}[2J\ts\\ttab\\u{7}\t?\tpast\n");
        // Only the form's own tabs and newline are raw.
        assert!(out
            .chars()
            .all(|c| !c.is_control() || c == '\t' || c == '\n'));
        assert_eq!(out.matches('\t').count(), 3);
    }

    #[test]
    fn the_json_form_escapes_control_characters() {
        let out = serde_json::to_string(&hostile_read()).unwrap();
        assert!(!out.chars().any(char::is_control), "{out}");
        assert!(out.contains(r#""name":"w\u001b[2J""#), "{out}");
        assert!(out.contains(r#""current_state":"s\ttab\u0007""#), "{out}");
    }
}
