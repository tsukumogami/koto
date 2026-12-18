//! `koto session mode set|launch|lease|activity|get`
//! (DESIGN-session-mode.md, Decision 3). The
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
    /// KOTO_ANCHOR), a set is accepted only on the session's own chain;
    /// anywhere else it exits 2 with `other_session`. There `--by agent
    /// --mode auto` is always accepted, and `--by person` only when the
    /// session's transcript shows its latest input was the person's own
    /// typing, no more than 600 seconds old; otherwise it exits 2 with
    /// `person_turn_required`, naming the check that failed. A person can
    /// always set a mode from a shell outside the session.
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

    /// Take, renew or release a program's lease on a session.
    ///
    /// A program outside any agent session holds RUNNER_ID interactive
    /// while its lease is live: holder `--holder`, kind `program`, expiring
    /// `--for` seconds (15 to 900, default 120) after koto's clock. Renew it
    /// on a timer shorter than the period; a take by a holder that already
    /// holds a lease replaces its expiry. Nothing needs to run for a lease to
    /// lapse: a read after its expiry reports it in `ended` with `how`
    /// `expired`. `--release` ends the holder's lease at once and records
    /// nothing; releasing a holder with no live lease exits 0. A program
    /// lease never touches a launch lease of the same name. An anchor keeps
    /// at most 16 live leases; a seventeenth holder exits 2 with
    /// `invalid_value`. `--for` with `--release` is `invalid_value` too,
    /// since a release has no period.
    ///
    /// Refused inside an agent session with `other_session`.
    ///
    /// Prints what `koto session mode get` prints right after.
    Lease {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// Who holds it: 1 to 64 characters from A-Z a-z 0-9 . _ : -
        #[arg(long, value_name = "HOLDER")]
        holder: String,

        /// The lease period in seconds, 15 to 900 (default 120)
        #[arg(long = "for", value_name = "SECONDS")]
        period: Option<String>,

        /// End the holder's lease now instead of taking it
        #[arg(long)]
        release: bool,
    },

    /// Report that a person was active in a session.
    ///
    /// Keeps `--at` and `--label` as RUNNER_ID's latest activity when the
    /// time is later than the activity already held on the session's chain
    /// and no more than 60 seconds ahead of koto's clock; otherwise nothing
    /// changes and it exits 0. A read answers interactive with `because`
    /// `activity` while the latest activity is within its window, unless a
    /// person's hand-set mode or a live lease answers first. Report only a
    /// person's own activity, never a prompt a program delivered.
    ///
    /// Refused inside an agent session with `other_session`.
    ///
    /// Prints what `koto session mode get` prints right after.
    Activity {
        /// The runner's session id
        #[arg(value_name = "RUNNER_ID")]
        runner_id: String,

        /// When the person was active, RFC 3339
        #[arg(long, value_name = "TIME")]
        at: String,

        /// What saw it: 1 to 64 characters from A-Z a-z 0-9 . _ : -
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
    ///
    /// `--caller-active-at` and `--caller-active-label`, given together or
    /// not at all, carry the caller's latest report of a person's activity,
    /// applied as `koto session mode activity` would, alone or beside the
    /// five record flags.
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

        /// The caller's latest activity: when a person was active, RFC 3339
        #[arg(long, value_name = "TIME")]
        caller_active_at: Option<String>,

        /// The caller's latest activity: its label
        #[arg(long, value_name = "LABEL")]
        caller_active_label: Option<String>,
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
        ModeCommand::Lease {
            runner_id,
            holder,
            period,
            release,
        } => (|| {
            // Where it runs is judged before the values are, as for a
            // read carrying caller values.
            let scope = crate::host_env::session_scope();
            mode::refuse_inside(&scope, "a lease")?;
            if release {
                if period.is_some() {
                    return Err(ModeError::InvalidValue(
                        "--for doesn't apply to --release".to_string(),
                    ));
                }
                return mode::release(backend, &scope, &runner_id, &holder, now);
            }
            let period = match period {
                Some(p) => mode::parse_lease_period(&p)?,
                None => mode::PROGRAM_LEASE_SECS,
            };
            mode::lease(backend, &scope, &runner_id, &holder, period, now)
        })(),
        ModeCommand::Activity {
            runner_id,
            at,
            label,
        } => (|| {
            let scope = crate::host_env::session_scope();
            mode::refuse_inside(&scope, "an activity report")?;
            let report = mode::ActivityReport {
                at: mode::parse_time("--at", &at)?,
                label,
            };
            mode::report_activity(backend, &scope, &runner_id, &report, now)
        })(),
        ModeCommand::Get {
            runner_id,
            window,
            caller_mode,
            caller_origin,
            caller_by,
            caller_at,
            caller_label,
            caller_active_at,
            caller_active_label,
        } => {
            let caller = [
                caller_mode,
                caller_origin,
                caller_by,
                caller_at,
                caller_label,
            ];
            let active = [caller_active_at, caller_active_label];
            (|| {
                let window = window.as_deref().map(mode::parse_window).transpose()?;
                if caller.iter().chain(&active).all(Option::is_none) {
                    return mode::get(backend, &runner_id, now, window);
                }
                // Any caller value makes the read a write, so where it runs
                // is judged before the values are.
                let scope = crate::host_env::session_scope();
                mode::refuse_inside(&scope, "a caller's values on a read")?;
                let values = mode::CallerValues {
                    record: parse_caller(caller)?,
                    activity: parse_active(active)?,
                };
                mode::get_with_caller(backend, &scope, &runner_id, values, now, window)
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

/// The caller's record from the five `--caller-*` record values: `None`
/// when none is given, refused unless all are.
fn parse_caller(values: [Option<String>; 5]) -> Result<Option<mode::CallerRecord>, ModeError> {
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(m), Some(origin), Some(by), Some(at), Some(label)] = values else {
        return Err(ModeError::InvalidValue(
            "--caller-mode, --caller-origin, --caller-by, --caller-at and --caller-label come \
             together or not at all"
                .to_string(),
        ));
    };
    Ok(Some(mode::CallerRecord {
        mode: mode::Mode::parse(&m)?,
        origin: mode::Origin::parse(&origin)?,
        by: mode::Setter::parse(&by)?,
        at: mode::parse_time("--caller-at", &at)?,
        label,
    }))
}

/// The caller's activity from `--caller-active-at` and
/// `--caller-active-label`: `None` when neither is given, refused when
/// only one is.
fn parse_active(values: [Option<String>; 2]) -> Result<Option<mode::ActivityReport>, ModeError> {
    match values {
        [None, None] => Ok(None),
        [Some(at), Some(label)] => Ok(Some(mode::ActivityReport {
            at: mode::parse_time("--caller-active-at", &at)?,
            label,
        })),
        _ => Err(ModeError::InvalidValue(
            "--caller-active-at and --caller-active-label come together or not at all".to_string(),
        )),
    }
}

fn fail(e: &ModeError) -> ! {
    super::exit_with_error_code(
        serde_json::json!({"error": {"code": e.code(), "message": e.message()}}),
        e.exit_code(),
    )
}
