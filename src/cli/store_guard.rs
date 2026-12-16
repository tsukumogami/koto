//! The store guard's CLI pre-check (DESIGN-koto-cloud-write-integrity,
//! Decision 1): before a verb that writes an existing session does anything
//! else, compare the store this process resolves with the one the session's
//! header records, and refuse a mismatch with `store_mismatch`, exit 3.
//!
//! The rule itself lives in the storage layer
//! (`crate::session::store_context`), which refuses every append and every
//! mutating backend call on a mismatched session, so a verb added without a
//! classification here is still refused at its first write. This pre-check is
//! what makes the refusal early and well formed: it runs before gates are
//! evaluated, commands run or a write window opens, and makes no request.
//!
//! [`classify`] names every verb's relation to an existing session. Its match
//! has no catch-all arm, so a new verb doesn't compile until it is classified,
//! and `tests` walks the clap tree against an explicit list of the verbs that
//! read only.

use super::{
    request, review, session_anchor, Command, ContextCommand, DecisionsSubcommand, SessionCommand,
    EXIT_INFRASTRUCTURE,
};
use crate::session::store_context::{self, StoreMismatch, StoreRef};

/// What a verb does to an existing session, as far as the store guard asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Guard {
    /// Reads only: never refused, whatever store the session belongs to.
    ReadOnly,
    /// Writes nothing in an existing session it names (it creates one, writes
    /// configuration, or touches many sessions and checks each itself).
    Unguarded,
    /// Writes the named session: refused on a mismatch.
    Writes(String),
}

/// How `command` relates to an existing session.
pub(super) fn classify(command: &Command) -> Guard {
    use Guard::{ReadOnly, Unguarded, Writes};
    let w = |name: &str| Writes(name.to_string());
    match command {
        Command::RunAction { session, .. } => w(session),
        Command::Version { .. } => ReadOnly,
        // Creating a session writes no existing one; attaching keeps its own
        // `origin_mismatch` check. A child writes into its parent.
        Command::Init { parent, .. } => match parent {
            Some(parent) => w(parent),
            None => Unguarded,
        },
        Command::Next { name, .. } => w(name),
        Command::Cancel { name, .. } => w(name),
        Command::Rewind { name, .. } => w(name),
        Command::Workflows { action, .. } => match action {
            None => ReadOnly,
            Some(super::WorkflowsAction::Publish { .. }) => Unguarded,
        },
        Command::Template { .. } => Unguarded,
        Command::Session { subcommand } => match subcommand {
            SessionCommand::Start { parent, .. } => w(parent),
            SessionCommand::Dir { .. } | SessionCommand::List { .. } => ReadOnly,
            SessionCommand::Cleanup { name, .. } => w(name),
            // Prune judges every session as a set; it refuses a candidate
            // from another store itself, before it stores a plan or removes
            // anything.
            SessionCommand::Prune { .. } => Unguarded,
            SessionCommand::Resolve { name, .. } => w(name),
            SessionCommand::Flush { name } => w(name),
            SessionCommand::Update { name, .. } => w(name),
            SessionCommand::Link { session, .. } => w(session),
            SessionCommand::Pin { name, .. } => w(name),
            SessionCommand::Unpin { name, .. } => w(name),
            SessionCommand::Hierarchy { .. }
            | SessionCommand::Chain { .. }
            | SessionCommand::Identity { .. }
            | SessionCommand::Origin { .. }
            | SessionCommand::Reports { .. }
            | SessionCommand::Workflows { .. }
            | SessionCommand::Needed { .. } => ReadOnly,
            SessionCommand::Anchor { action } => match action {
                session_anchor::AnchorCommand::Open {
                    harness_session, ..
                }
                | session_anchor::AnchorCommand::Close {
                    harness_session, ..
                } => Writes(format!("anchor-{harness_session}")),
                session_anchor::AnchorCommand::Observe { anchor, .. }
                | session_anchor::AnchorCommand::Correct { anchor, .. } => w(anchor),
            },
            SessionCommand::Index { .. } => Unguarded,
            SessionCommand::Rebind { name, .. } => w(name),
            SessionCommand::Replace { old, .. } => w(old),
            SessionCommand::Import { .. } | SessionCommand::Recover { .. } => Unguarded,
        },
        Command::Context { subcommand } => match subcommand {
            ContextCommand::Add { session, .. } | ContextCommand::Remove { session, .. } => {
                w(session)
            }
            ContextCommand::Get { .. }
            | ContextCommand::Exists { .. }
            | ContextCommand::List { .. }
            | ContextCommand::History { .. } => ReadOnly,
        },
        Command::Status { .. } => ReadOnly,
        Command::Decisions { subcommand } => match subcommand {
            DecisionsSubcommand::Record { name, .. }
            | DecisionsSubcommand::Reverse { name, .. }
            | DecisionsSubcommand::Answer { name, .. }
            | DecisionsSubcommand::Readdress { name, .. }
            | DecisionsSubcommand::Carry { name, .. }
            | DecisionsSubcommand::Moot { name, .. }
            | DecisionsSubcommand::SettleOnIntent { name, .. } => w(name),
            DecisionsSubcommand::Content { action } => match action {
                super::decisions::ContentAction::Write { name, .. } => w(name),
                super::decisions::ContentAction::Read { .. } => ReadOnly,
            },
            DecisionsSubcommand::List { .. }
            | DecisionsSubcommand::Show { .. }
            | DecisionsSubcommand::Chain { .. }
            | DecisionsSubcommand::Open { .. }
            | DecisionsSubcommand::Precedent { .. }
            | DecisionsSubcommand::History { .. }
            | DecisionsSubcommand::Attempts { .. } => ReadOnly,
            DecisionsSubcommand::BackfillAimedIndex => Unguarded,
        },
        Command::Overrides { subcommand } => match subcommand {
            super::overrides::OverridesSubcommand::Record { name, .. } => w(name),
            super::overrides::OverridesSubcommand::List { .. } => ReadOnly,
        },
        Command::Owner { .. } => Unguarded,
        Command::Disputes { subcommand } => match subcommand {
            super::disputes::DisputesSubcommand::Record { name, .. } => w(name),
        },
        Command::Review { subcommand } => match subcommand {
            review::ReviewSubcommand::Record { name, .. } => match name {
                Some(name) => w(name),
                None => Unguarded,
            },
        },
        Command::Config { .. } => Unguarded,
        Command::Pool { .. } => ReadOnly,
        Command::Decider { subcommand } => match subcommand {
            super::decider::DeciderCommand::Report(_) => ReadOnly,
            super::decider::DeciderCommand::Answer(args) => w(&args.name),
        },
        Command::Workspace { subcommand } => match subcommand {
            super::WorkspaceCommand::Prune { root, .. } => w(root),
        },
        Command::Request { subcommand, .. } => match subcommand {
            request::RequestCommand::Bind { child, .. } => w(child),
            request::RequestCommand::Attach { session, .. } => w(session),
            request::RequestCommand::Get { .. }
            | request::RequestCommand::Wait { .. }
            | request::RequestCommand::Watch { .. }
            | request::RequestCommand::List { .. } => ReadOnly,
            request::RequestCommand::Create { .. }
            | request::RequestCommand::Progress { .. }
            | request::RequestCommand::Resolve { .. }
            | request::RequestCommand::Abandon { .. }
            | request::RequestCommand::AbandonRequest { .. }
            | request::RequestCommand::Close { .. } => Unguarded,
        },
        Command::Dashboard(_) => ReadOnly,
    }
}

/// The store this process resolves from its configuration, `None` when the
/// configuration can't be loaded or is refused: the verb then meets that
/// error itself, as it did before the guard.
pub(super) fn resolved_store() -> Option<StoreRef> {
    let config = crate::config::resolve::load_config().ok()?;
    crate::config::session_env::check(&config).ok()?;
    Some(StoreRef::of_config(&config))
}

/// The directory this host keeps session `name` in under `store`, `None`
/// for a name that isn't a valid session name or a store with no root.
fn local_session_dir(store: &StoreRef, name: &str) -> Option<std::path::PathBuf> {
    crate::discover::validate_workflow_name(name).ok()?;
    use koto_session_reader::source::{sessions_dir, BackendKind};
    let kind = if store.kind == "cloud" {
        BackendKind::Cloud
    } else {
        BackendKind::Local
    };
    sessions_dir(Some(kind)).ok().map(|dir| dir.join(name))
}

/// The mismatch between `resolved` and the store session `name`'s header
/// records on this host, if there is one. Reads one local file; no request.
pub(super) fn mismatch_for(resolved: &StoreRef, name: &str) -> Option<StoreMismatch> {
    let dir = local_session_dir(resolved, name)?;
    let line = store_context::local_header_line(&dir, name)?;
    let recorded = store_context::recorded_in_header_line(&line);
    store_context::compare(name, recorded.as_ref(), resolved).err()
}

/// Print `refused` as the one JSON object on stdout and exit 3.
pub(super) fn exit_with_store_mismatch(refused: &StoreMismatch) -> ! {
    super::exit_with_error_code(refused.to_json(), EXIT_INFRASTRUCTURE);
}

/// Refuse `command`, before it does anything else, when it writes an
/// existing session that belongs to a store other than the one this process
/// resolves.
pub(super) fn refuse_if_store_mismatch(command: &Command) {
    let Guard::Writes(name) = classify(command) else {
        return;
    };
    let Some(resolved) = resolved_store() else {
        return;
    };
    if let Some(refused) = mismatch_for(&resolved, &name) {
        exit_with_store_mismatch(&refused);
    }
}

/// The `store` object `koto status` adds when this process resolved a store
/// other than the one `header` records: the copy it read is this host's
/// alone. `None` on a matching store, a `local` header, or a header with no
/// origin.
pub(super) fn status_store_field(
    header: &crate::engine::types::StateFileHeader,
) -> Option<serde_json::Value> {
    let recorded = header
        .origin
        .as_ref()
        .map(|o| StoreRef::of_identity(&o.store))?;
    let resolved = store_context::resolved().cloned().or_else(resolved_store)?;
    if store_context::allowed(&recorded, &resolved) {
        return None;
    }
    Some(serde_json::json!({
        "local_only": true,
        "recorded": recorded.to_json(),
        "resolved": resolved.to_json(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::verb_walk::{find, parse_filling_in, required_args, verbs};
    use crate::cli::App;
    use clap::CommandFactory;

    /// Every verb that only reads. Every other verb is classified as writing
    /// the session it names, or as naming no existing session it writes
    /// ([`UNGUARDED`]).
    const READ_ONLY: &[&str] = &[
        "version",
        "workflows",
        "session dir",
        "session list",
        "session hierarchy",
        "session chain",
        "session identity",
        "session origin",
        "session reports",
        "session workflows",
        "session needed",
        "context get",
        "context exists",
        "context list",
        "context history",
        "status",
        "decisions list",
        "decisions show",
        "decisions chain",
        "decisions open",
        "decisions precedent",
        "decisions history",
        "decisions attempts",
        "decisions content read",
        "overrides list",
        "pool status",
        "decider report",
        "request get",
        "request wait",
        "request watch",
        "request list",
        "dashboard",
    ];

    /// Verbs that write but name no existing session to guard: they create
    /// one, write configuration or a request record, or check each session
    /// they touch themselves.
    const UNGUARDED: &[&str] = &[
        "init",
        "workflows publish",
        "template compile",
        "template validate",
        "template validate-feed",
        "template export",
        "session prune",
        "session index audit",
        "session index declare",
        "session index revoke",
        "session import",
        "session recover",
        "decisions backfill-aimed-index",
        "owner trust",
        "config get",
        "config set",
        "config unset",
        "config list",
        "config trust",
        "config untrust",
        "config sink",
        "request create",
        "request progress",
        "request resolve",
        "request abandon",
        "request abandon-request",
        "request close",
    ];

    /// Every verb of the CLI is classified, and a verb is classified as
    /// reading only exactly when [`READ_ONLY`] names it. A verb added later
    /// fails here until it is put on one side or the other.
    #[test]
    fn every_verb_is_classified_against_the_read_only_list() {
        // Built, so each group lists the arguments that joined it.
        let mut root = App::command();
        root.build();
        let mut all = Vec::new();
        verbs(&root, &[], &mut all);
        let mut problems = Vec::new();
        for words in &all {
            let verb = words.join(" ");
            if verb == "__run-action" {
                continue;
            }
            let cmd = find(&root, words);
            let mut argv = vec!["koto".to_string()];
            argv.extend(words.iter().cloned());
            // `review record` takes its session ahead of its event.
            if words.len() > 2 && words[0] == "review" && words[1] == "record" {
                argv.insert(3, "s1".to_string());
            }
            argv.extend(required_args(cmd));
            let app = parse_filling_in(cmd, argv);
            let got = classify(&app.command);
            let listed_read = READ_ONLY.contains(&verb.as_str());
            let listed_unguarded = UNGUARDED.contains(&verb.as_str());
            let ok = match &got {
                Guard::ReadOnly => listed_read,
                Guard::Unguarded => listed_unguarded,
                Guard::Writes(_) => !listed_read && !listed_unguarded,
            };
            if !ok {
                problems.push(format!(
                    "{verb}: classified {got:?}, listed read-only {listed_read}, \
                     unguarded {listed_unguarded}"
                ));
            }
        }
        for listed in READ_ONLY.iter().chain(UNGUARDED) {
            if !all.iter().any(|w| w.join(" ") == *listed) {
                problems.push(format!("{listed}: listed but not a verb"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
