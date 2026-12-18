//! `koto session path-index rebuild`: write the index `koto session needed`
//! reads (`<sessions>/.path-index.jsonl`, see [`crate::session::path_index`])
//! from every session's state log. Works on this host's sessions directory,
//! the one `koto session needed` reads, under either backend, and touches
//! nothing else.

use anyhow::Result;
use clap::Subcommand;

use crate::session::path_index;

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
    }
}
