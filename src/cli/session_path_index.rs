//! `koto session path-index`: the verbs for the index `koto session needed`
//! reads (`<sessions>/.path-index.jsonl`, see [`crate::session::path_index`]).
//! They work on this host's sessions directory, the one `koto session
//! needed` reads, under either backend, and touch nothing else.

use anyhow::Result;
use clap::Subcommand;
use serde_json::json;

use crate::session::path_index::{self, Status};

/// The `koto session path-index` verbs.
#[derive(Subcommand)]
pub enum PathIndexCommand {
    /// Build the path index from scratch and put it in place.
    ///
    /// Reads every session's state log and header, writes
    /// `.path-index.jsonl` beside the sessions, and renames it over the old
    /// one. `koto session needed` answers from the index while it is
    /// trusted and from a full scan, with one line on stderr, while it is
    /// missing or damaged. Prints one line saying what it wrote and exits 0;
    /// exits 3 when the index can't be written.
    Rebuild,

    /// Say what the path index knows and whether `needed` would trust it.
    ///
    /// Prints the rows per type, the sessions the store lists and how many
    /// of them `needed` would read for having no witness, a witness that
    /// differs from the log or a fact row after the newest witness, the last
    /// rebuild and the age of the refresh clock. The verdict is `trusted`
    /// exactly when `needed` would answer from the index; otherwise it names
    /// the cause `needed`'s stderr notice names. An oversized index and an
    /// expired clock are facts beside the verdict, not causes. Writes
    /// nothing. Exits 0 whenever the store could be read, whatever the
    /// verdict, and 2 when the sessions directory can't be found or listed.
    Status {
        /// Print one JSON object instead of text.
        #[arg(long)]
        json: bool,
    },
}

/// Run a `path-index` verb.
pub fn handle(action: PathIndexCommand) -> Result<()> {
    match action {
        PathIndexCommand::Rebuild => {
            let (base, _) = super::session::needed_store()?;
            match path_index::rebuild(&base) {
                Ok(report) => {
                    println!(
                        "rebuilt the path index: {} sessions, {} with a witness, {} lineage rows",
                        report.sessions, report.witnessed, report.lineage_rows
                    );
                    Ok(())
                }
                Err(e) => {
                    eprintln!("can't rebuild the path index: {e:#}");
                    crate::exit::exit(super::EXIT_INFRASTRUCTURE);
                }
            }
        }
        PathIndexCommand::Status { json } => {
            let status = super::session::needed_store()
                .and_then(|(base, _)| {
                    path_index::status(&base, |base, names| {
                        crate::session::needed::read_anchors(base, names).map(|_| ())
                    })
                })
                .unwrap_or_else(|e| {
                    eprintln!("can't read the path index: the sessions directory can't be found or listed: {e:#}");
                    crate::exit::exit(super::EXIT_CALLER_ERROR);
                });
            if json {
                println!("{}", status_json(&status));
            } else {
                print!("{}", status_text(&status));
            }
            Ok(())
        }
    }
}

fn status_json(s: &Status) -> serde_json::Value {
    json!({
        "verdict": if s.cause.is_none() { "trusted" } else { "untrusted" },
        "cause": s.cause,
        "rows": s.rows,
        "sessions": {
            "listed": s.sessions,
            "no_witness": s.unvouched.map(|u| u.no_witness),
            "witness_differs": s.unvouched.map(|u| u.witness_differs),
            "fact_after_witness": s.unvouched.map(|u| u.fact_after_witness),
        },
        "built": s.built.as_ref().map(|b| json!({ "koto": b.koto, "at": b.at })),
        "clock": {
            "age_seconds": s.clock_age.map(|a| a.as_secs()),
            "expired": s.clock_expired,
        },
        "oversized": s.oversized,
    })
}

fn status_text(s: &Status) -> String {
    let mut out = String::new();
    match &s.cause {
        None => out.push_str("verdict: trusted\n"),
        Some(cause) => out.push_str(&format!("verdict: untrusted ({cause})\n")),
    }
    let rows: Vec<String> = s.rows.iter().map(|(t, n)| format!("{t} {n}")).collect();
    out.push_str(&format!("rows: {}\n", rows.join(", ")));
    match s.unvouched {
        Some(u) => out.push_str(&format!(
            "sessions: {} listed; {} with no witness, {} with a witness that differs from the log, {} with a fact row after the newest witness\n",
            s.sessions, u.no_witness, u.witness_differs, u.fact_after_witness
        )),
        None => out.push_str(&format!(
            "sessions: {} listed; the index can't be read, so none can be compared with it\n",
            s.sessions
        )),
    }
    match &s.built {
        Some(b) => out.push_str(&format!(
            "last rebuild: {} by koto {}\n",
            b.at.as_deref().unwrap_or("unknown time"),
            b.koto.as_deref().unwrap_or("unknown")
        )),
        None => out.push_str("last rebuild: none recorded\n"),
    }
    let clock = match s.clock_age {
        Some(age) => format!("{}s old", age.as_secs()),
        None => "not set".to_string(),
    };
    out.push_str(&format!(
        "refresh clock: {clock} ({})\n",
        if s.clock_expired {
            "expired: the next koto next refreshes"
        } else {
            "young"
        }
    ));
    out.push_str(&format!(
        "oversized: {}\n",
        if s.oversized {
            "yes: the next refresh rebuilds"
        } else {
            "no"
        }
    ));
    out
}
