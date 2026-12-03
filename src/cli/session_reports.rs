//! `koto session reports NAME [--json]`: the sessions recorded as dispatched
//! from NAME. The read lives in [`crate::session::reports`]; this module
//! validates the name, prints the result and picks the exit code.

use std::path::Path;

use anyhow::Result;

use crate::engine::types::ValidatedSessionId;
use crate::session::hierarchy::sanitize;
use crate::session::reports::{read, HolderState, LocalSource, ReadError};

/// Handle `koto session reports NAME [--json]`. It reads only NAME's own
/// files and those of the sessions NAME's pointers name, never lists the
/// sessions directory and writes nothing. An unknown session exits 4, one
/// whose header can't be read exits 3, a bad name exits 2; every printed
/// result exits 0.
pub fn handle_reports(sessions_dir: &Path, name: &str, json: bool) -> Result<()> {
    if let Err(e) = ValidatedSessionId::new(name) {
        super::exit_with_error_code(
            serde_json::json!({ "error": e.to_string(), "command": "session reports" }),
            super::EXIT_CALLER_ERROR,
        );
    }
    let source = LocalSource {
        base: sessions_dir.to_path_buf(),
    };
    let reports = match read(&source, name) {
        Ok(reports) => reports,
        Err(failure) => {
            let (error, code, extra) = match failure {
                ReadError::Unknown => (
                    format!("session '{}' does not exist", sanitize(name)),
                    4,
                    Some(serde_json::json!([sanitize(name)])),
                ),
                ReadError::Unreadable => (
                    format!("session '{}' can't be read", sanitize(name)),
                    super::EXIT_INFRASTRUCTURE,
                    None,
                ),
            };
            let mut body = serde_json::json!({ "error": error, "command": "session reports" });
            if let Some(unknown) = extra {
                body["unknown"] = unknown;
            }
            crate::read_deadline::settle();
            eprintln!("{}", serde_json::to_string(&body).unwrap_or_default());
            crate::exit::exit(code);
        }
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
    Ok(())
}
