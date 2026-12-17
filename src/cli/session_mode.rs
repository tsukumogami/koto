//! `koto session mode set|get` (DESIGN-session-mode.md, Decision 3). The
//! logic lives in [`crate::session::mode`]; this module parses, prints and
//! exits.
//!
//! Every verb prints one JSON object on stdout: the read's answer, or
//! `{"error":{"code":"…","message":"…"}}` with exit 2 for `no_anchor`,
//! `invalid_value`, `other_session` and `person_turn_required`, and exit 3
//! for `store_unreadable`.

use std::time::SystemTime;

use anyhow::Result;
use clap::Subcommand;

use crate::session::mode::{self, ModeError, Read};
use crate::session::Backend;

/// The `koto session mode` verbs.
#[derive(Subcommand)]
pub enum ModeCommand {
    /// Set a session's mode by hand.
    ///
    /// Records MODE for RUNNER_ID's anchor with origin `hand`, the setter
    /// `--by` names, `--label` and koto's clock, replacing the anchor's
    /// record. An agent may set only `auto`, and over a person's hand-set
    /// record it doesn't replace that record: its switch is kept beside it
    /// and printed as `agent_switch`. A person's set clears that switch.
    ///
    /// Inside an agent session (an id-shaped CLAUDE_CODE_SESSION_ID or a
    /// KOTO_ANCHOR), a set is accepted only on the session's own chain and
    /// only as `--by agent --mode auto`; anything else exits 2 with
    /// `other_session` or `person_turn_required`. Set a mode as a person
    /// from a shell outside the session.
    ///
    /// Prints what `koto session mode get` prints right after the set.
    Set {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// `auto` or `interactive`
        #[arg(long, value_name = "MODE")]
        mode: String,

        /// Who sets it: `person` or `agent`
        #[arg(long, value_name = "SETTER")]
        by: String,

        /// What set it: 1 to 64 characters from A-Z a-z 0-9 . _ : -
        #[arg(long, value_name = "LABEL")]
        label: String,
    },

    /// Read whether a session is interactive now, and why.
    ///
    /// Walks RUNNER_ID's chain back through the anchors a resume or a
    /// cleared context linked, and answers from the first that holds:
    /// a person's hand-set mode (`because` `hand`), a live lease (`lease`),
    /// activity within the window (`activity`), any other record
    /// (`record`, not interactive), else interactive with `no-record`.
    /// Prints one JSON object with `v`, `runner_id`, `anchored`, `source`,
    /// `read_at`, `interactive`, `because`, `record`, `leases`, `ended`,
    /// `agent_switch` and `activity`. A reader ignores members it doesn't
    /// know. Writes nothing.
    Get {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// The activity window in seconds, 1 to 86400 (default 900)
        #[arg(long, value_name = "SECONDS")]
        window: Option<String>,
    },
}

/// Run one `koto session mode` verb.
pub fn handle(backend: &Backend, action: ModeCommand) -> Result<()> {
    let now = SystemTime::now();
    let result = match action {
        ModeCommand::Set {
            runner_id,
            mode,
            by,
            label,
        } => mode::Mode::parse(&mode).and_then(|m| {
            let by = mode::Setter::parse(&by)?;
            let scope = crate::host_env::session_scope();
            mode::set(backend, &scope, &runner_id, m, by, &label, now)
        }),
        ModeCommand::Get { runner_id, window } => window
            .as_deref()
            .map(mode::parse_window)
            .transpose()
            .and_then(|w| mode::get(backend, &runner_id, now, w)),
    };
    match result {
        Ok(Read { answer, .. }) => {
            println!("{}", serde_json::to_string(&answer)?);
            Ok(())
        }
        Err(e) => fail(&e),
    }
}

fn fail(e: &ModeError) -> ! {
    super::exit_with_error_code(
        serde_json::json!({"error": {"code": e.code(), "message": e.message()}}),
        e.exit_code(),
    )
}
