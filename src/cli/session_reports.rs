//! `koto session reports NAME [--json]`: the sessions recorded as dispatched
//! from NAME. The read lives in `koto_session_reader::chain::reports`; this
//! module validates the name, prints the result and picks the exit code.

use std::path::Path;

use anyhow::Result;

use koto_session_reader::chain::{reports, HolderState, ReportsOptions};
use koto_session_reader::source::LocalDirSource;

use crate::engine::types::ValidatedSessionId;
use crate::session::hierarchy::sanitize;

const COMMAND: &str = "session reports";

/// Handle `koto session reports NAME [--json]`. It reads only NAME's own
/// files and those of the sessions NAME's pointers name, never lists the
/// sessions directory and writes nothing. An unknown session exits 4, one
/// whose header can't be read exits 3, a bad name exits 2; every printed
/// result exits 0.
pub fn handle_reports(sessions_dir: &Path, name: &str, json: bool) -> Result<()> {
    if let Err(e) = ValidatedSessionId::new(name) {
        super::exit_with_error_code(
            serde_json::json!({ "error": e.to_string(), "command": COMMAND }),
            super::EXIT_CALLER_ERROR,
        );
    }
    let source = match LocalDirSource::new(sessions_dir) {
        Ok(source) => source,
        Err(e) => super::session::refuse_read(
            COMMAND,
            format!("the session store can't be read: {e}"),
            super::EXIT_INFRASTRUCTURE,
            None,
        ),
    };
    let reports = match reports(&source, name, ReportsOptions::default()) {
        Ok(reports) => reports,
        Err(e) => super::session::refuse_name(COMMAND, name, &e),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    for report in &reports.reports {
        println!(
            "{}  {}  {}",
            sanitize(&report.name),
            report.via.as_deref().map_or("-".to_string(), sanitize),
            report.at.as_deref().map_or("-".to_string(), sanitize),
        );
    }
    if reports.state == HolderState::PredatesRecord {
        println!("state: {}", reports.state.as_str());
    }
    if reports.unverified > 0 {
        println!("unverified: {}", reports.unverified);
    }
    if let Some(stop) = reports.stop {
        println!("stop: {}", stop.as_str());
    }
    Ok(())
}
