//! The check of the session names a command takes, before it asks the bucket
//! or writes anything (koto#1092).
//!
//! A name no session can have (empty, `.`, one holding a `/`) used to reach
//! the cloud backend, which listed the bucket for it. Every such command is
//! refused here, in the error shape the verb's other errors have.
//!
//! [`names`] has no catch-all arm, so a new verb doesn't compile until the
//! names it takes are listed. A new flag on an existing verb does compile, so
//! add one that takes a session name here by hand. The storage layer has its own guard for names
//! that come from anywhere else: `LocalBackend` resolves no invalid name to
//! the sessions directory.

use super::read_error::ReadRefusal;
use super::{
    decider, decisions, decisions_handoff, disputes, exit_with_error_code, init_entry, overrides,
    request, review, session_anchor, wait, workflows_host_session, Command, ContextCommand,
    DecisionsSubcommand, SessionCommand, WorkflowsAction, WorkspaceCommand, EXIT_CALLER_ERROR,
};
use crate::discover::validate_workflow_name;
use koto_session_reader::decisions::MAX_NAME_LENGTH;

/// Refuse `command` when a session name it takes can't be a session's.
/// Called before the version floor's listing and the store guard.
pub(super) fn refuse_invalid_names(command: &Command) {
    let (verb, names) = names(command);
    // A new session's name follows `koto init`'s own rule, which leaves out
    // the `~` of an epoch branch, and its refusal is recorded on the leg
    // `--koto-leg` names.
    if let Command::Init {
        name,
        koto_leg,
        supersede,
        ..
    } = command
    {
        if let Err(message) = validate_workflow_name(name) {
            let leg = koto_leg
                .as_deref()
                .and_then(|raw| request::InitLegTarget::parse(raw).ok());
            init_entry::refuse_name(leg.as_ref(), supersede.then_some("invalid_usage"), message);
        }
    }
    // These two name the raiser's session inside a question's identity.
    if let Command::Decisions {
        subcommand:
            DecisionsSubcommand::Inherit { identity, .. }
            | DecisionsSubcommand::Dismiss { identity, .. },
    } = command
    {
        decisions_handoff::parse_identity(identity, verb);
    }
    let from_environment = host_session(command);
    let mut names = names.into_iter().chain(from_environment.as_deref());
    let Some(message) = names.find_map(problem) else {
        return;
    };
    let message = match command {
        Command::Workspace { .. } => format!("invalid --root: {message}"),
        _ => format!("invalid session name: {message}"),
    };
    let nested = |code: &str| serde_json::json!({"error": {"code": code, "message": message, "details": []}});
    let body = match command {
        Command::Wait { .. } => ReadRefusal::UnknownSession.emit(&message),
        Command::Next { .. } => nested("workflow_not_initialized"),
        Command::Request { .. } => nested("invalid_identifier"),
        Command::Session {
            subcommand:
                SessionCommand::Pin { .. }
                | SessionCommand::Unpin { .. }
                | SessionCommand::Import { .. }
                | SessionCommand::Replace { .. },
        } => nested("invalid_session"),
        _ => serde_json::json!({
            "error": message,
            "code": "invalid_session",
            "command": verb,
        }),
    };
    exit_with_error_code(body, EXIT_CALLER_ERROR)
}

/// The session `koto workflows publish` takes from the environment when
/// `--session` isn't given.
fn host_session(command: &Command) -> Option<String> {
    match command {
        Command::Workflows {
            action: Some(WorkflowsAction::Publish { session: None, .. }),
            ..
        } => workflows_host_session(),
        _ => None,
    }
}

/// Why `name` can't be a session's, `None` when it can. A name with the `~`
/// of an epoch branch (`parent~1.task`) is a session's.
fn problem(name: &str) -> Option<String> {
    let message = validate_workflow_name(name).err()?;
    if name.len() <= MAX_NAME_LENGTH && crate::session::validate::validate_session_id(name).is_ok()
    {
        return None;
    }
    Some(message)
}

/// `command`'s verb and the session names it takes.
///
/// Left out are the values a verb checks itself before any request: a
/// decision filter, a harness session's id, the dispatcher `anchor correct`
/// expects (`--old`, empty for none), and the names of the reads that already
/// refuse an invalid one in their own words (`session chain`, `decisions
/// raised` and the like).
fn names(command: &Command) -> (&'static str, Vec<&str>) {
    fn opt(name: &Option<String>) -> Vec<&str> {
        name.as_deref().into_iter().collect()
    }
    fn with<'a>(name: &'a str, more: &'a Option<String>) -> Vec<&'a str> {
        std::iter::once(name).chain(more.as_deref()).collect()
    }
    match command {
        Command::Init {
            name,
            parent,
            continues,
            ..
        } => (
            "init",
            with(name, parent)
                .into_iter()
                .chain(opt(continues))
                .collect(),
        ),
        Command::Next { name, .. } => ("next", vec![name]),
        Command::Cancel { name, .. } => ("cancel", vec![name]),
        Command::Rewind { name, .. } => ("rewind", vec![name]),
        Command::Status { name, .. } => ("status", vec![name]),
        Command::RunAction { session, .. } => ("__run-action", vec![session]),
        Command::Workflows {
            action: Some(WorkflowsAction::Publish { session, .. }),
            ..
        } => ("workflows publish", opt(session)),
        Command::Workflows {
            children,
            action: None,
            ..
        } => ("workflows", opt(children)),
        Command::Dashboard(args) => ("dashboard", opt(&args.name)),
        Command::Session { subcommand } => match subcommand {
            SessionCommand::Start { name, parent, .. } => ("session start", vec![name, parent]),
            SessionCommand::Dir { name, .. } => ("session dir", opt(name)),
            SessionCommand::Cleanup { name, .. } => ("session cleanup", vec![name]),
            SessionCommand::Resolve { name, .. } => ("session resolve", vec![name]),
            SessionCommand::Flush { name } => ("session flush", vec![name]),
            SessionCommand::Update { name, .. } => ("session update", vec![name]),
            SessionCommand::Rebind { name, .. } => ("session rebind", vec![name]),
            SessionCommand::Link {
                session,
                dispatched_by,
                adopted_by,
            } => (
                "session link",
                with(session, dispatched_by)
                    .into_iter()
                    .chain(opt(adopted_by))
                    .collect(),
            ),
            SessionCommand::Pin { name, .. } => ("session pin", vec![name]),
            SessionCommand::Unpin { name, .. } => ("session unpin", vec![name]),
            SessionCommand::Import { name, as_name, .. } => ("session import", with(name, as_name)),
            SessionCommand::Replace { old, as_name, .. } => ("session replace", with(old, as_name)),
            SessionCommand::Anchor { action } => match action {
                session_anchor::AnchorCommand::Observe { anchor, .. } => {
                    ("session anchor observe", vec![anchor])
                }
                session_anchor::AnchorCommand::Correct { anchor, new, .. } => {
                    ("session anchor correct", vec![anchor, new])
                }
                session_anchor::AnchorCommand::Open { .. }
                | session_anchor::AnchorCommand::Close { .. } => ("session anchor", vec![]),
            },
            SessionCommand::List { .. }
            | SessionCommand::Prune { .. }
            | SessionCommand::Ensure { .. }
            | SessionCommand::Hierarchy { .. }
            | SessionCommand::Chain { .. }
            | SessionCommand::Origin { .. }
            | SessionCommand::Reports { .. }
            | SessionCommand::Workflows { .. }
            | SessionCommand::Needed { .. }
            | SessionCommand::Mode { .. }
            | SessionCommand::Index { .. }
            | SessionCommand::Floor { .. }
            | SessionCommand::PathIndex { .. }
            | SessionCommand::Recover { .. } => ("session", vec![]),
        },
        Command::Context { subcommand } => match subcommand {
            ContextCommand::Add { session, .. } => ("context add", vec![session]),
            ContextCommand::Remove { session, .. } => ("context remove", vec![session]),
            ContextCommand::Get { session, .. } => ("context get", vec![session]),
            ContextCommand::Exists { session, .. } => ("context exists", vec![session]),
            ContextCommand::List { session, .. } => ("context list", vec![session]),
            ContextCommand::History { session, .. } => ("context history", vec![session]),
        },
        Command::Decisions { subcommand } => match subcommand {
            DecisionsSubcommand::Record { name, .. } => ("decisions record", vec![name]),
            DecisionsSubcommand::List { name, .. } => ("decisions list", vec![name]),
            DecisionsSubcommand::Show { name, .. } => ("decisions show", vec![name]),
            DecisionsSubcommand::Chain { name } => ("decisions chain", vec![name]),
            DecisionsSubcommand::BackfillCopies { session } => {
                ("decisions backfill-copies", vec![session])
            }
            DecisionsSubcommand::Reverse { name, reversal, .. } => {
                ("decisions reverse", vec![name, &reversal.in_session])
            }
            DecisionsSubcommand::Answer { name, answer, .. } => {
                ("decisions answer", with(name, &answer.in_session))
            }
            DecisionsSubcommand::Readdress {
                name, readdress, ..
            } => ("decisions readdress", vec![name, &readdress.in_session]),
            DecisionsSubcommand::Carry { name, carry, .. } => {
                ("decisions carry", vec![name, &carry.in_session])
            }
            DecisionsSubcommand::Moot { name, moot, .. } => {
                ("decisions moot", vec![name, &moot.in_session])
            }
            DecisionsSubcommand::SettleOnIntent { name, intent, .. } => {
                ("decisions settle-on-intent", vec![name, &intent.in_session])
            }
            DecisionsSubcommand::Inherit { inherit, .. } => {
                ("decisions inherit", vec![&inherit.in_session])
            }
            DecisionsSubcommand::Dismiss { dismiss, .. } => {
                ("decisions dismiss", vec![&dismiss.in_session])
            }
            DecisionsSubcommand::Content { action } => match action {
                decisions::ContentAction::Write { name, .. } => {
                    ("decisions content write", vec![name])
                }
                decisions::ContentAction::Read { .. } => ("decisions content read", vec![]),
            },
            DecisionsSubcommand::Open { .. }
            | DecisionsSubcommand::Precedent { .. }
            | DecisionsSubcommand::History { .. }
            | DecisionsSubcommand::Raised { .. }
            | DecisionsSubcommand::Attempts { .. }
            | DecisionsSubcommand::Copies { .. }
            | DecisionsSubcommand::BackfillAimedIndex => ("decisions", vec![]),
        },
        Command::Overrides { subcommand } => match subcommand {
            overrides::OverridesSubcommand::Record { name, .. } => ("overrides record", vec![name]),
            overrides::OverridesSubcommand::List { name, .. } => ("overrides list", vec![name]),
        },
        Command::Disputes { subcommand } => match subcommand {
            disputes::DisputesSubcommand::Record { name, .. } => ("disputes record", vec![name]),
        },
        Command::Wait { subcommand } => match subcommand {
            wait::WaitCommand::Set { name, .. } => ("wait set", vec![name]),
            wait::WaitCommand::Clear { name } => ("wait clear", vec![name]),
            wait::WaitCommand::Show { name, .. } => ("wait show", opt(name)),
            wait::WaitCommand::Touch { .. } => ("wait touch", vec![]),
        },
        Command::Review { subcommand } => match subcommand {
            review::ReviewSubcommand::Record { name, .. } => ("review record", opt(name)),
        },
        Command::Decider { subcommand } => match subcommand {
            decider::DeciderCommand::Report(_) => ("decider report", vec![]),
            decider::DeciderCommand::Answer(args) => ("decider answer", vec![&args.name]),
        },
        Command::Workspace { subcommand } => match subcommand {
            WorkspaceCommand::Prune { root, .. } => ("workspace prune", vec![root]),
        },
        Command::Request { subcommand, .. } => match subcommand {
            request::RequestCommand::Bind { child, .. } => ("request bind", vec![child]),
            request::RequestCommand::Attach { session, .. } => ("request attach", vec![session]),
            request::RequestCommand::Watch { session, .. } => ("request watch", vec![session]),
            request::RequestCommand::Create { .. }
            | request::RequestCommand::Get { .. }
            | request::RequestCommand::Wait { .. }
            | request::RequestCommand::List { .. }
            | request::RequestCommand::Progress { .. }
            | request::RequestCommand::Resolve { .. }
            | request::RequestCommand::Abandon { .. }
            | request::RequestCommand::AbandonRequest { .. }
            | request::RequestCommand::Close { .. } => ("request", vec![]),
        },
        Command::Version { .. }
        | Command::OldForms { .. }
        | Command::Template { .. }
        | Command::Owner { .. }
        | Command::Config { .. }
        | Command::Pool { .. } => ("", vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::problem;

    #[test]
    fn only_a_name_a_session_can_have_passes() {
        for name in ["wf", "parent.task-a", "parent~1.task-a", "1st", "anchor-x"] {
            assert_eq!(problem(name), None, "{name}");
        }
        let long = "a".repeat(256);
        for name in [
            "", ".", "..", "a/..", "a/b", "/abs", "Bad Name", "a\n", &long,
        ] {
            assert!(problem(name).is_some(), "{name:?}");
        }
    }

    /// The guard shuts out no session that exists: whatever it refuses, every
    /// check a name passes on its way into the store refuses too.
    #[test]
    fn no_session_can_be_made_under_a_name_the_guard_refuses() {
        use crate::engine::types::{StateFileHeader, ValidatedSessionId};
        use crate::session::{local::LocalBackend, SessionBackend};

        let tmp = tempfile::TempDir::new().unwrap();
        let store = LocalBackend::with_base_dir(tmp.path().join("sessions"));
        let header = |name: &str| -> StateFileHeader {
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "workflow": name,
                "template_hash": "0",
                "created_at": "2026-01-01T00:00:00Z",
            }))
            .unwrap()
        };

        // A run `relocate` can move, so only the target's name can stop it.
        store
            .init_state_file("from", header("from"), vec![])
            .unwrap();
        store.relocate("from", "to").unwrap();
        store.relocate("to", "from").unwrap();

        // A few names in full, then every pair of ASCII characters.
        let mut names: Vec<String> = ["", "_copy", "1x~1", "~x", "a/..", "-x"]
            .map(String::from)
            .to_vec();
        names.push("a".repeat(256));
        let ascii = || (0u8..128).map(char::from);
        names.extend(ascii().flat_map(|a| ascii().map(move |b| format!("{a}{b}"))));

        let mut refused = 0;
        for name in names.iter().filter(|name| problem(name).is_some()) {
            refused += 1;
            // `koto init` and `koto session import --as`.
            assert!(super::validate_workflow_name(name).is_err(), "{name:?}");
            assert!(ValidatedSessionId::new(name.as_str()).is_err(), "{name:?}");
            // The three writes that put a session in the store.
            assert!(store.create(name).is_err(), "{name:?}");
            assert!(
                store.init_state_file(name, header(name), vec![]).is_err(),
                "{name:?}"
            );
            assert!(store.relocate("from", name).is_err(), "{name:?}");
        }
        assert!(refused > 10_000, "{refused}");
        let left: Vec<_> = std::fs::read_dir(tmp.path().join("sessions"))
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_dir())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, ["from"]);
    }
}
