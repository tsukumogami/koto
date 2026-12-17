//! `koto session mode set|launch|get` (DESIGN-session-mode.md, Decision 3). The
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

    /// Record the mode a session was launched with.
    ///
    /// Records MODE for RUNNER_ID's anchor with origin `launch`, the setter
    /// `--by` names, `--label` and koto's clock, only when no anchor on the
    /// session's chain holds a record; otherwise nothing changes and it
    /// exits 0. A launch `interactive` also takes a launch lease for the
    /// person who may be on the way: holder LABEL, kind `launch`, expiring
    /// 900 seconds after the earlier of `--at` and koto's clock. Nothing
    /// renews it; an agent's own `set --mode auto` ends it early. A launch
    /// time so old that the lease has already expired records it as ended.
    ///
    /// Refused inside an agent session with `other_session`.
    ///
    /// Prints what `koto session mode get` prints right after.
    Launch {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// `auto` or `interactive`
        #[arg(long, value_name = "MODE")]
        mode: String,

        /// Who chose it: `person` or `agent`
        #[arg(long, value_name = "SETTER")]
        by: String,

        /// When the session was launched, RFC 3339
        #[arg(long, value_name = "TIME")]
        at: String,

        /// What launched it: 1 to 64 characters from A-Z a-z 0-9 . _ : -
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
    /// know. Writes nothing without `--caller-*` values.
    ///
    /// The five `--caller-*` flags, given together or not at all, carry
    /// the caller's own record of the session's mode, applied before the
    /// answer: a `launch` record as `koto session mode launch` would, and
    /// a `hand` record when the chain holds none, or when it is strictly
    /// later than the chain's record and no more than 60 seconds ahead of
    /// koto's clock, keeping the caller's time. When koto holds no anchor
    /// for RUNNER_ID, the answer comes from the caller's values alone, with
    /// `anchored` false and `source` `caller`, and nothing is written. A
    /// read carrying any `--caller-*` flag is refused inside an agent
    /// session with `other_session`.
    Get {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// The activity window in seconds, 1 to 86400 (default 900)
        #[arg(long, value_name = "SECONDS")]
        window: Option<String>,

        /// The caller's record: `auto` or `interactive`
        #[arg(long, value_name = "MODE")]
        caller_mode: Option<String>,

        /// The caller's record: `launch` or `hand`
        #[arg(long, value_name = "ORIGIN")]
        caller_origin: Option<String>,

        /// The caller's record: `person` or `agent`
        #[arg(long, value_name = "SETTER")]
        caller_by: Option<String>,

        /// The caller's record: when it was set, RFC 3339
        #[arg(long, value_name = "TIME")]
        caller_at: Option<String>,

        /// The caller's record: its label
        #[arg(long, value_name = "LABEL")]
        caller_label: Option<String>,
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
        ModeCommand::Launch {
            runner_id,
            mode,
            by,
            at,
            label,
        } => (|| {
            let launch = mode::Launch {
                mode: mode::Mode::parse(&mode)?,
                by: mode::Setter::parse(&by)?,
                at: mode::parse_time("--at", &at)?,
                label,
            };
            let scope = crate::host_env::session_scope();
            mode::launch(backend, &scope, &runner_id, &launch, now)
        })(),
        ModeCommand::Get {
            runner_id,
            window,
            caller_mode,
            caller_origin,
            caller_by,
            caller_at,
            caller_label,
        } => {
            let caller = [
                caller_mode,
                caller_origin,
                caller_by,
                caller_at,
                caller_label,
            ];
            (|| {
                let window = window.as_deref().map(mode::parse_window).transpose()?;
                if caller.iter().all(Option::is_none) {
                    return mode::get(backend, &runner_id, now, window);
                }
                // Any caller value makes the read a write, so where it runs
                // is judged before the values are.
                let scope = crate::host_env::session_scope();
                mode::refuse_inside(&scope, "a caller's values on a read")?;
                let caller = parse_caller(caller)?;
                mode::get_with_caller(backend, &scope, &runner_id, &caller, now, window)
            })()
        }
    };
    match result {
        Ok(Read { answer, .. }) => {
            println!("{}", serde_json::to_string(&answer)?);
            Ok(())
        }
        Err(e) => fail(&e),
    }
}

/// The caller's record from the five `--caller-*` values, all present.
fn parse_caller(values: [Option<String>; 5]) -> Result<mode::CallerRecord, ModeError> {
    let [Some(m), Some(origin), Some(by), Some(at), Some(label)] = values else {
        return Err(ModeError::InvalidValue(
            "--caller-mode, --caller-origin, --caller-by, --caller-at and --caller-label come \
             together or not at all"
                .to_string(),
        ));
    };
    Ok(mode::CallerRecord {
        mode: mode::Mode::parse(&m)?,
        origin: mode::Origin::parse(&origin)?,
        by: mode::Setter::parse(&by)?,
        at: mode::parse_time("--caller-at", &at)?,
        label,
    })
}

fn fail(e: &ModeError) -> ! {
    super::exit_with_error_code(
        serde_json::json!({"error": {"code": e.code(), "message": e.message()}}),
        e.exit_code(),
    )
}
