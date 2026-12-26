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
    request, review, session_anchor, session_floor, session_mode,
    session_path_index::PathIndexCommand, Command, ContextCommand, DecisionsSubcommand,
    SessionCommand, EXIT_INFRASTRUCTURE,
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
    /// [`Guard::Unguarded`] for the store guard, and outside the bucket's
    /// version floor: it writes only host-local files (configuration,
    /// templates, the mode file, the path index, the home's id), or it is
    /// `koto session floor lower`, which has to work from a host a mistaken
    /// floor locked out.
    Unfloored,
}

/// How `command` relates to an existing session.
pub(super) fn classify(command: &Command) -> Guard {
    use Guard::{ReadOnly, Unfloored, Unguarded, Writes};
    let w = |name: &str| Writes(name.to_string());
    match command {
        Command::RunAction { session, .. } => w(session),
        Command::Version { .. } => ReadOnly,
        Command::OldForms { .. } => ReadOnly,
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
        Command::Template { .. } => Unfloored,
        Command::Session { subcommand } => match subcommand {
            SessionCommand::Start { parent, .. } => w(parent),
            SessionCommand::Dir { .. } | SessionCommand::List { .. } => ReadOnly,
            SessionCommand::NewHomeId { .. } => Unfloored,
            SessionCommand::Cleanup { name, .. } => w(name),
            // Prune judges every session as a set; it refuses a candidate
            // from another store itself, before it stores a plan or removes
            // anything.
            SessionCommand::Prune { .. } => Unguarded,
            // Writes copies for every session under a path, so there is no
            // one session to guard: when any of them records another store,
            // `handle_ensure` marks this store's sessions unchecked and
            // refuses the run. The walk skips a receiver that does, as prune
            // checks each candidate itself.
            SessionCommand::Ensure { .. } => Unguarded,
            SessionCommand::Resolve { name, .. } => w(name),
            SessionCommand::Flush { name } => w(name),
            SessionCommand::Update { name, .. } => w(name),
            SessionCommand::Rebind { name, .. } => w(name),
            SessionCommand::Link { session, .. } => w(session),
            SessionCommand::Pin { name, .. } => w(name),
            SessionCommand::Unpin { name, .. } => w(name),
            SessionCommand::Hierarchy { .. }
            | SessionCommand::Chain { .. }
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
            // The mode file is a bare host-local file beside the store's
            // records, never a write the store makes.
            SessionCommand::Mode { action } => match action {
                session_mode::ModeCommand::Get { .. } => ReadOnly,
                session_mode::ModeCommand::Set { .. }
                | session_mode::ModeCommand::Launch { .. }
                | session_mode::ModeCommand::Lease { .. }
                | session_mode::ModeCommand::Activity { .. } => Unfloored,
            },
            SessionCommand::Index { .. } => Unguarded,
            SessionCommand::Floor { action } => match action {
                session_floor::FloorCommand::Show { .. } => ReadOnly,
                session_floor::FloorCommand::Raise { .. } => Unguarded,
                session_floor::FloorCommand::Lower { .. } => Unfloored,
            },
            SessionCommand::PathIndex { action } => match action {
                PathIndexCommand::Status { .. } => ReadOnly,
                PathIndexCommand::Rebuild => Unfloored,
            },
            SessionCommand::Import { .. } | SessionCommand::Recover { .. } => Unguarded,
            SessionCommand::Replace { old, .. } => w(old),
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
            DecisionsSubcommand::BackfillCopies { session } => w(session),
            DecisionsSubcommand::Inherit { inherit, .. } => w(&inherit.in_session),
            DecisionsSubcommand::Dismiss { dismiss, .. } => w(&dismiss.in_session),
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
            | DecisionsSubcommand::Raised { .. }
            | DecisionsSubcommand::Attempts { .. }
            | DecisionsSubcommand::Copies { .. } => ReadOnly,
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
        Command::Wait { subcommand } => match subcommand {
            super::wait::WaitCommand::Set { name, .. }
            | super::wait::WaitCommand::Clear { name } => w(name),
            super::wait::WaitCommand::Show { .. } => ReadOnly,
            // The session `touch` ends is named by the pointer on the root
            // anchor, so the guard checks that anchor.
            super::wait::WaitCommand::Touch { harness_session } => {
                Writes(crate::session::anchor::anchor_name(harness_session))
            }
        },
        Command::Review { subcommand } => match subcommand {
            review::ReviewSubcommand::Record { name, .. } => match name {
                Some(name) => w(name),
                None => Unguarded,
            },
        },
        Command::Config { .. } => Unfloored,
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

/// Which of the two exception flags (`--offline`, `--allow-store-mismatch`)
/// a verb accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExceptionFlags {
    /// Neither: the verb reads only, removes a session, settles what is owed
    /// itself, or writes no session it names.
    None,
    /// Both: the verb writes an existing session, or creates one.
    Both,
    /// `--allow-store-mismatch` alone: `koto session prune`, which judges a
    /// candidate on another store by its retention rule under it, and
    /// whose removals can't be made without the bucket.
    AllowMismatchOnly,
}

/// The exception flags `command` accepts. A writing verb that settles what
/// is owed itself (`koto session flush`, `koto session resolve`), removes a
/// session (`koto session cleanup`, `koto workspace prune`) or seals one
/// (`koto session replace`) accepts neither: each needs the bucket to do its
/// work, so a flag that keeps it away would leave the work half done.
///
/// `koto session prune` accepts `--allow-store-mismatch` and refuses
/// `--offline`: its removal of a session on another store touches this
/// host's copy only, while one on its own store needs the bucket.
pub(super) fn exception_flags(command: &Command) -> ExceptionFlags {
    match command {
        Command::Init { parent: None, .. } => ExceptionFlags::Both,
        Command::Session {
            subcommand: SessionCommand::Prune { .. },
        } => ExceptionFlags::AllowMismatchOnly,
        Command::Session {
            subcommand:
                SessionCommand::Cleanup { .. }
                | SessionCommand::Flush { .. }
                | SessionCommand::Replace { .. }
                | SessionCommand::Resolve { .. },
        }
        | Command::Workspace { .. }
        | Command::RunAction { .. } => ExceptionFlags::None,
        other => match classify(other) {
            Guard::Writes(_) => ExceptionFlags::Both,
            Guard::ReadOnly | Guard::Unguarded | Guard::Unfloored => ExceptionFlags::None,
        },
    }
}

/// The usage error for `--offline` / `--allow-store-mismatch` on `command`,
/// `None` when it accepts the flags given.
pub(super) fn exception_flags_usage(
    command: &Command,
    offline: bool,
    allow_store_mismatch: bool,
) -> Option<String> {
    let accepts = exception_flags(command);
    let refused: Vec<&str> = [
        (offline, "--offline"),
        (allow_store_mismatch, "--allow-store-mismatch"),
    ]
    .into_iter()
    .filter(|(given, flag)| {
        *given
            && match accepts {
                ExceptionFlags::Both => false,
                ExceptionFlags::None => true,
                ExceptionFlags::AllowMismatchOnly => *flag == "--offline",
            }
    })
    .map(|(_, flag)| flag)
    .collect();
    if refused.is_empty() {
        return None;
    }
    Some(format!(
        "{} applies only to a verb that writes an existing session, or to `koto init`; this \
         verb reads only, removes or moves a session, or settles what is owed itself, so it \
         refuses it and nothing was changed",
        refused.join(" and ")
    ))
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

/// The store session `name`'s header on this host records, `None` when it
/// has no log here or records none. Reads one local file; no request.
pub(super) fn recorded_store(resolved: &StoreRef, name: &str) -> Option<StoreRef> {
    let dir = local_session_dir(resolved, name)?;
    let line = store_context::local_header_line(&dir, name)?;
    store_context::recorded_in_header_line(&line)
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
        "old-forms",
        "workflows",
        "session dir",
        "session list",
        "session hierarchy",
        "session chain",
        "session origin",
        "session reports",
        "session workflows",
        "session needed",
        "session floor show",
        "session path-index status",
        "session mode get",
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
        "decisions raised",
        "decisions attempts",
        "decisions copies",
        "decisions content read",
        "overrides list",
        "wait show",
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
        "session ensure",
        "session index audit",
        "session index declare",
        "session index revoke",
        "session floor raise",
        "session floor lower",
        "session path-index rebuild",
        "session import",
        "session new-home-id",
        "session recover",
        "session mode set",
        "session mode launch",
        "session mode lease",
        "session mode activity",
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

    /// The unguarded verbs outside the bucket's version floor
    /// ([`Guard::Unfloored`]).
    const UNFLOORED: &[&str] = &[
        "template compile",
        "template validate",
        "template validate-feed",
        "template export",
        "session new-home-id",
        "session floor lower",
        "session path-index rebuild",
        "session mode set",
        "session mode launch",
        "session mode lease",
        "session mode activity",
        "config get",
        "config set",
        "config unset",
        "config list",
        "config trust",
        "config untrust",
        "config sink",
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
                Guard::Unguarded => listed_unguarded && !UNFLOORED.contains(&verb.as_str()),
                Guard::Unfloored => listed_unguarded && UNFLOORED.contains(&verb.as_str()),
                Guard::Writes(_) => !listed_read && !listed_unguarded,
            };
            if !ok {
                problems.push(format!(
                    "{verb}: classified {got:?}, listed read-only {listed_read}, \
                     unguarded {listed_unguarded}"
                ));
            }
        }
        for listed in READ_ONLY.iter().chain(UNGUARDED).chain(UNFLOORED) {
            if !all.iter().any(|w| w.join(" ") == *listed) {
                problems.push(format!("{listed}: listed but not a verb"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// `inherit` and `dismiss` write the session named by `--in`, the
    /// recorder, and never the raiser named in the identity.
    #[test]
    fn inherit_and_dismiss_guard_the_recorder() {
        use clap::Parser;
        for argv in [
            vec![
                "koto",
                "decisions",
                "inherit",
                "sid/000000000001",
                "--in",
                "cp",
            ],
            vec![
                "koto",
                "decisions",
                "dismiss",
                "sid/000000000001",
                "--in",
                "cp",
                "--disposition",
                "obsolete",
                "--reason",
                "stale",
            ],
        ] {
            let app = App::try_parse_from(&argv).unwrap();
            assert_eq!(
                classify(&app.command),
                Guard::Writes("cp".into()),
                "{argv:?}"
            );
        }
    }

    /// Verbs that write the session they name and still refuse both
    /// exception flags: each needs the bucket to do its work.
    const WRITES_WITHOUT_FLAGS: &[&str] = &[
        "session cleanup",
        "session flush",
        "session replace",
        "session resolve",
        "workspace prune",
    ];

    /// Every verb takes both flags exactly when it writes an existing
    /// session it names and isn't listed in [`WRITES_WITHOUT_FLAGS`], or is
    /// `init`; `session prune` takes `--allow-store-mismatch` alone; every
    /// other verb takes neither, and a flag it refuses is a usage error.
    #[test]
    fn every_verb_takes_the_exception_flags_by_the_table() {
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
            if words.len() > 2 && words[0] == "review" && words[1] == "record" {
                argv.insert(3, "s1".to_string());
            }
            argv.extend(required_args(cmd));
            let app = parse_filling_in(cmd, argv);
            let want = if verb == "session prune" {
                ExceptionFlags::AllowMismatchOnly
            } else if verb == "init"
                || (matches!(classify(&app.command), Guard::Writes(_))
                    && !WRITES_WITHOUT_FLAGS.contains(&verb.as_str()))
            {
                ExceptionFlags::Both
            } else {
                ExceptionFlags::None
            };
            let got = exception_flags(&app.command);
            if got != want {
                problems.push(format!("{verb}: takes {got:?}, the table says {want:?}"));
            }
            for (offline, allow) in [(true, false), (false, true), (true, true)] {
                let refused = exception_flags_usage(&app.command, offline, allow).is_some();
                let accepted = match want {
                    ExceptionFlags::Both => true,
                    ExceptionFlags::None => false,
                    ExceptionFlags::AllowMismatchOnly => !offline,
                };
                if refused == accepted {
                    problems.push(format!(
                        "{verb}: --offline {offline}, --allow-store-mismatch {allow}: \
                         refused {refused}"
                    ));
                }
            }
        }
        for listed in WRITES_WITHOUT_FLAGS {
            if !all.iter().any(|w| w.join(" ") == *listed) {
                problems.push(format!("{listed}: listed but not a verb"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
