//! `koto wait`: declare what a session is waiting for, end it, and read it
//! (DESIGN-declared-waits.md, Decision 4).
//!
//! - `set` records a wait as a `wait_recorded` event on the session's own
//!   log. A wait already in effect is ended first with
//!   `wait_ended{replaced}`, so the log reads in order.
//! - `clear` ends the wait in effect with `wait_ended{cleared}`; with none in
//!   effect it writes nothing and exits 0.
//! - `show` prints the read, `koto_session_reader::waits::read`.
//!
//! `set` and `clear` print the read as it stands after their write. Neither
//! counts as the session working: the read ends a wait, reason `activity`,
//! at the session's next activity-class event (evidence, a transition, a
//! context write outside `koto/`), and koto writes nothing to record that
//! end.
//!
//! A read that can't answer prints a [`ReadRefusal`] instead of an answer.

use clap::{Subcommand, ValueEnum};
use sha2::{Digest, Sha256};

use crate::engine::types::{now_iso8601, Event, EventPayload, WaitEnded, WaitRecorded};
use crate::session::SessionBackend;
use koto_session_reader::waits::{self, ActivityHook, WaitEndReason, WaitItem, WaitSource};

use super::read_error::ReadRefusal;
use super::{
    exit_with_error_code, resolve_json_flag_source, EXIT_CALLER_ERROR, EXIT_INFRASTRUCTURE,
};

/// The read's output format. `v1` is the only one, and the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReadFormat {
    V1,
}

#[derive(Subcommand)]
pub enum WaitCommand {
    /// Record what the session is waiting for, replacing any wait in effect
    Set {
        /// Session name
        name: String,

        /// The wait's items: a JSON array of `{kind, <target fields>, signal?}`
        /// objects, inline or as `@<file>`
        #[arg(long)]
        items: String,
    },

    /// End the wait in effect, if there is one
    Clear {
        /// Session name
        name: String,
    },

    /// Read the session's wait: whether it is armed, why, and the wait itself
    Show {
        /// Session name
        name: String,

        /// Output format
        #[arg(long, value_enum, default_value = "v1")]
        format: ReadFormat,
    },
}

pub fn handle(backend: &crate::session::Backend, command: WaitCommand) -> anyhow::Result<()> {
    match command {
        WaitCommand::Set { name, items } => handle_set(backend, &name, &items),
        WaitCommand::Clear { name } => handle_clear(backend, &name),
        WaitCommand::Show { name, format: _ } => handle_show(backend, &name),
    }
}

/// A caller error in `set`'s input: exit 2, nothing written.
fn refuse_items(message: String) -> ! {
    exit_with_error_code(
        serde_json::json!({
            "v": waits::READ_VERSION,
            "error": {"code": "invalid_items", "message": message},
        }),
        EXIT_CALLER_ERROR,
    );
}

/// The session's whole log, or the refusal that says why it can't be read.
fn read_log(backend: &dyn SessionBackend, name: &str) -> Vec<Event> {
    if !backend.exists(name) {
        ReadRefusal::UnknownSession.emit(&format!("no session named '{name}'"));
    }
    match backend.read_events(name) {
        Ok((_, events)) => events,
        Err(e) => {
            ReadRefusal::StoreUnreadable.emit(&format!("the session's log could not be read: {e}"))
        }
    }
}

fn print_read(name: &str, events: &[Event]) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string(&waits::read(name, events))?);
    Ok(())
}

/// Append `payload`, or exit 3 with the store's error, nothing more written.
fn append(backend: &dyn SessionBackend, name: &str, payload: &EventPayload) {
    if let Err(e) = backend.append_event(name, payload, &now_iso8601()) {
        exit_with_error_code(
            serde_json::json!({
                "v": waits::READ_VERSION,
                "error": {"code": "write_failed", "message": e.to_string()},
            }),
            EXIT_INFRASTRUCTURE,
        );
    }
}

/// Parse `--items`: a non-empty JSON array of items. Checking each kind's
/// target fields is the item validation's job; this takes any item whose
/// kind and signal are known.
fn parse_items(raw: &str) -> Vec<WaitItem> {
    let text = match resolve_json_flag_source("--items", raw) {
        Ok(text) => text,
        Err(e) => refuse_items(e.message),
    };
    let items: Vec<WaitItem> = match serde_json::from_str(&text) {
        Ok(items) => items,
        Err(e) => refuse_items(format!("--items must be a JSON array of wait items: {e}")),
    };
    if items.is_empty() {
        refuse_items("--items must name at least one item".to_string());
    }
    items
}

/// A wait id unique within the session: the session's name, its log
/// length, the time and this process, hashed.
fn new_wait_id(name: &str, events: &[Event], now: &str) -> String {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update(events.last().map(|e| e.seq).unwrap_or(0).to_le_bytes());
    h.update(now.as_bytes());
    h.update(std::process::id().to_le_bytes());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.update(nanos.to_le_bytes());
    format!("w-{}", &hex::encode(h.finalize())[..12])
}

fn handle_set(
    backend: &crate::session::Backend,
    name: &str,
    raw_items: &str,
) -> anyhow::Result<()> {
    let items = parse_items(raw_items);
    let events = read_log(backend, name);
    // A wait in effect ends before the new one is recorded, so the log
    // never holds two waits in effect at once.
    if let Some(current) = waits::current_wait(&events).filter(|c| c.in_effect()) {
        append(
            backend,
            name,
            &EventPayload::WaitEnded(WaitEnded {
                wait_id: current.record.wait_id.clone(),
                reason: WaitEndReason::Replaced,
            }),
        );
    }
    let now = now_iso8601();
    let record = WaitRecorded {
        wait_id: new_wait_id(name, &events, &now),
        source: WaitSource::Declared,
        items,
        harness_session: None,
        activity_hook: ActivityHook::Unseen,
    };
    append(backend, name, &EventPayload::WaitRecorded(record));
    print_read(name, &read_log(backend, name))
}

fn handle_clear(backend: &crate::session::Backend, name: &str) -> anyhow::Result<()> {
    let events = read_log(backend, name);
    let Some(current) = waits::current_wait(&events).filter(|c| c.in_effect()) else {
        return print_read(name, &events);
    };
    append(
        backend,
        name,
        &EventPayload::WaitEnded(WaitEnded {
            wait_id: current.record.wait_id.clone(),
            reason: WaitEndReason::Cleared,
        }),
    );
    print_read(name, &read_log(backend, name))
}

fn handle_show(backend: &crate::session::Backend, name: &str) -> anyhow::Result<()> {
    print_read(name, &read_log(backend, name))
}
