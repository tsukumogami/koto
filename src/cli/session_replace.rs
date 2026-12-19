//! `koto session replace OLD` (DESIGN-session-replace.md): the command's
//! side of a replace. It finds every tie that keeps OLD from standing alone,
//! which takes reads of the other sessions in the store, and prints the
//! result; [`crate::session::replace::local`] does the replace itself.
//!
//! Every tie found goes into one refusal, `replace_not_alone`, so a single
//! run names them all:
//!
//! - `child`: a session below OLD that is running or waits to promote its
//!   result to a request leg, by move-aside's live-descendant test; under
//!   the cloud backend also one OLD's log registers that the bucket shows
//!   running, on whichever host ([`super::session_replace_children`]);
//! - `dispatched`: a live session whose `dispatched-by` link names OLD;
//! - `parent`: OLD's header names a parent;
//! - `request_leg`: OLD is bound to a request leg still waiting, or opened
//!   a request still open;
//! - `question`: an open question OLD raised or holds something of, or one
//!   addressed to it;
//! - `waiter`: another session's wait in effect names OLD, or OLD's own
//!   wait is in effect;
//! - `background`: a background run is in flight or never settled, or a
//!   pool queue wait is open.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::session_replace_children::{held, Held};
use super::workspace::{DescendantVisitor, LineageTree, WalkLimit};
use crate::session::cloud::CloudBackend;
use crate::session::local::LocalBackend;
use crate::session::replace::cloud::synthetic_prefix;
use crate::session::replace::local::{other_sessions, Context};
use crate::session::replace::package::Cut;
use crate::session::replace::{ReplaceError, ReplaceErrorCode, ReplaceRequest};
use crate::session::{Backend, SessionBackend};

/// The flags `koto session replace` takes.
pub struct Args {
    pub old: String,
    pub as_name: Option<String>,
    pub from: Option<String>,
    pub restart: bool,
    pub template: Option<PathBuf>,
    pub trust_template: bool,
    pub expect_state: Option<String>,
    pub execution_dir: Option<PathBuf>,
    pub wait: u64,
}

/// Run `koto session replace` and exit: 0 with the success object, or the
/// refusal's own code with the refusal object.
pub fn handle(backend: &Backend, args: Args) -> ! {
    match run(backend, args) {
        Ok(out) => {
            println!("{out}");
            crate::exit::exit(0)
        }
        Err(e) => {
            eprintln!("koto session replace: {}", e.message);
            super::exit_with_error_code(e.to_json(), e.code.exit_code())
        }
    }
}

fn unsupported(message: impl Into<String>) -> ReplaceError {
    ReplaceError::new(ReplaceErrorCode::Unsupported, message)
}

fn run(backend: &Backend, args: Args) -> Result<Value, ReplaceError> {
    let (local, cloud) = match backend {
        Backend::Local(l) => (l, None),
        Backend::Cloud(c) => (c.local(), Some(c)),
    };
    if cloud.is_none() && args.from.is_some() {
        return Err(unsupported(
            "--from replaces a session from another workspace's copy in the bucket, which \
             needs the cloud backend",
        ));
    }
    if cloud.is_none() && args.trust_template {
        return Err(unsupported(
            "--trust-template takes the compiled template from the bucket, which needs the \
             cloud backend; a local replace checks this machine's cache",
        ));
    }
    if args.template.is_some() && !args.restart {
        return Err(ReplaceError::new(
            ReplaceErrorCode::Unsupported,
            "--template names the template a restart starts from; pass it with --restart",
        ));
    }
    let invalid = |name: &str, e: String| {
        ReplaceError::new(
            ReplaceErrorCode::NotFound,
            format!("'{name}' isn't a session name: {e}"),
        )
    };
    crate::session::validate::validate_session_id(&args.old)
        .map_err(|e| invalid(&args.old, format!("{e:#}")))?;
    if let Some(new) = &args.as_name {
        crate::session::validate::validate_session_id(new)
            .map_err(|e| invalid(new, format!("{e:#}")))?;
        if new.contains('.') || new.contains('~') {
            return Err(ReplaceError::new(
                ReplaceErrorCode::NameTaken,
                format!("'{new}' names a child or an epoch branch; --as takes a top-level name"),
            ));
        }
    }
    let execution_dir = match args.execution_dir {
        Some(dir) => dir,
        None => std::env::current_dir().map_err(|e| {
            ReplaceError::failed(
                "checking",
                false,
                format!("the current directory can't be read: {e}"),
            )
        })?,
    };
    let req = ReplaceRequest {
        name: args.old.clone(),
        as_name: args.as_name,
        restart: args.restart,
        template: args.template,
        expect_state: args.expect_state,
        execution_dir,
        wait: std::time::Duration::from_secs(args.wait),
    };
    let check = |cut: &Cut, prefix: Option<&str>| -> Result<(), ReplaceError> {
        // Under the cloud backend the engine reads the migration marker
        // and the import back-references from the listing it makes anyway.
        if cloud.is_none() {
            refuse_if_migrated(backend, local, &req.name)?;
        }
        let mut ties = ties(backend, local, &req.name, cut);
        if let (Some(cloud), Some(prefix)) = (cloud, prefix) {
            let children = held(cloud, &child_prefixes(cloud, cut, prefix), &cut.events);
            // With nothing else in the way, a child that can't be read is a
            // check that couldn't be made, not a tie to settle.
            if ties.is_empty()
                && children
                    .iter()
                    .all(|c| matches!(c, Held::Unreadable { .. }))
            {
                if let Some(Held::Unreadable { name, why }) = children.first() {
                    return Err(ReplaceError::new(
                        ReplaceErrorCode::Unreadable,
                        format!(
                            "'{name}' is a child of '{}' and can't be read from the bucket, so \
                             whether it's still running isn't known; nothing was written: {why}",
                            req.name
                        ),
                    ));
                }
            }
            add_children(&mut ties, children, &req.name);
        }
        if ties.is_empty() {
            return Ok(());
        }
        let mut e = ReplaceError::new(
            ReplaceErrorCode::NotAlone,
            format!(
                "'{}' doesn't stand alone, so it can't be replaced; nothing was written. \
                 Settle each tie listed in `ties` and run the replace again",
                req.name
            ),
        );
        e.ties = ties;
        Err(e)
    };
    let ctx = Context {
        actor: super::init_supersede::actor(),
        check: &check,
    };
    let outcome = match cloud {
        None => crate::session::replace::local::replace(local, &req, &ctx)?,
        Some(cloud) => {
            let opts = crate::session::replace::cloud::CloudOptions {
                from: args.from.map(PathBuf::from),
                trust_template: args.trust_template,
            };
            crate::session::replace::cloud::replace(cloud, &req, &opts, &ctx)?
        }
    };
    Ok(outcome.to_json())
}

/// A source an import moved away, or one an import's takeover has half
/// done, refuses `replace_source_migrated`.
fn refuse_if_migrated(
    backend: &Backend,
    local: &LocalBackend,
    name: &str,
) -> Result<(), ReplaceError> {
    let migrated = |why: String| ReplaceError::new(ReplaceErrorCode::SourceMigrated, why);
    if crate::session::cloud::takeover_dir(local.base_dir(), name).exists() {
        return Err(migrated(format!(
            "an import's takeover of '{name}' is half done; finish or undo the import first"
        )));
    }
    if let Err(e) = backend.check_not_migrated_to_write(name) {
        if e.is::<crate::session::SessionMigrated>() {
            return Err(migrated(e.to_string()));
        }
    }
    Ok(())
}

fn tie(kind: &str, session: Option<&str>, detail: String) -> Value {
    let mut t = json!({"kind": kind, "detail": detail});
    if let Some(s) = session {
        t["session"] = json!(s);
    }
    t
}

/// The workspace prefixes a child of the source can live under. A child is
/// placed under the workspace it was spawned from, which the source's own
/// prefix names until the source is itself a replace's successor, at a prefix
/// nothing else lives under. Then the sessions it absorbed name it.
fn child_prefixes(cloud: &CloudBackend, cut: &Cut, source: &str) -> Vec<String> {
    let mut prefixes = Vec::new();
    let mut add = |prefix: &str| {
        if !prefixes.iter().any(|p| p == prefix) {
            prefixes.push(prefix.to_string());
        }
    };
    if source != synthetic_prefix(cut.session_id()) {
        add(source);
    }
    for earlier in cut.typed.absorbed.iter().rev() {
        let prefix = earlier.store.as_ref().and_then(|s| s.prefix.as_deref());
        if let Some(prefix) = prefix.filter(|p| *p != synthetic_prefix(&earlier.session_id)) {
            add(prefix);
        }
    }
    add(cloud.replace_own_prefix());
    prefixes
}

/// Add the children the bucket shows holding `name` to `ties`, leaving out
/// those this host's mirror already showed.
fn add_children(ties: &mut Vec<Value>, children: Vec<Held>, name: &str) {
    for child in children {
        let (child, detail) = match child {
            Held::Running { name: child, state } => {
                let detail =
                    format!("'{child}' runs below '{name}': the bucket has it at '{state}'");
                (child, detail)
            }
            Held::Unreadable { name: child, why } => {
                let detail = format!("'{child}' is below '{name}' and can't be read: {why}");
                (child, detail)
            }
        };
        if !ties
            .iter()
            .any(|t| t["kind"] == "child" && t["session"] == child.as_str())
        {
            ties.push(tie("child", Some(&child), detail));
        }
    }
}

/// Every tie this host can see that keeps `name` from standing alone.
fn ties(backend: &Backend, local: &LocalBackend, name: &str, cut: &Cut) -> Vec<Value> {
    let mut ties = Vec::new();
    let sessions = local.list().unwrap_or_default();
    let base = local.base_dir();

    // Children, by move-aside's live-descendant test.
    struct Collect(Vec<String>);
    impl DescendantVisitor for Collect {
        fn enter(&mut self, child: &str, _parent: &str) -> bool {
            self.0.push(child.to_string());
            true
        }
        fn limit(&mut self, _at: &str, _why: WalkLimit) {}
    }
    let mut below = Collect(Vec::new());
    LineageTree::from_sessions(&sessions).walk(name, &mut below);
    for child in &below.0 {
        if super::move_aside::holds_the_move(local, child) {
            ties.push(tie(
                "child",
                Some(child),
                format!("'{child}' runs below '{name}' (or waits to promote its result)"),
            ));
        }
    }

    // Sessions OLD dispatched, by their `dispatched-by` links.
    let dispatched_key =
        crate::session::links::link_key(crate::session::links::LinkKind::DispatchedBy, name);
    for s in &sessions {
        if s.id == name || below.0.contains(&s.id) {
            continue;
        }
        if base.join(&s.id).join("ctx").join(&dispatched_key).exists()
            && super::move_aside::holds_the_move(local, &s.id)
        {
            ties.push(tie(
                "dispatched",
                Some(&s.id),
                format!("'{}' was dispatched by '{name}' and is still running", s.id),
            ));
        }
    }

    // A parent.
    if let Some(parent) = &cut.typed.parent_workflow {
        ties.push(tie(
            "parent",
            Some(parent),
            format!("'{name}' is a child of '{parent}'"),
        ));
    }

    // Request legs.
    let dir = base.join(name);
    if let Some(why) = super::session_prune::leg_keeps(&dir) {
        ties.push(tie("request_leg", None, why));
    }
    if let Some(root) = crate::koto_home::koto_home() {
        use crate::engine::request_store::{list_requests, ListFilter};
        use crate::engine::types::RequestState;
        for by in [true, false] {
            let filter = ListFilter {
                requested_by: by.then(|| name.to_string()),
                coordinator_of_record: (!by).then(|| name.to_string()),
                state: Some(RequestState::Open),
                ..Default::default()
            };
            for r in list_requests(&root, &filter).unwrap_or_default() {
                if ties.iter().any(|t| t["request"] == r.request_id.as_str()) {
                    continue;
                }
                let mut t = tie(
                    "request_leg",
                    None,
                    format!(
                        "request '{}', which '{name}' opened, is still open",
                        r.request_id
                    ),
                );
                t["request"] = json!(r.request_id);
                ties.push(t);
            }
        }
    }

    // Questions it raised or holds something of, and questions addressed
    // to it.
    let holds = super::session::question_holds(backend, base, name);
    if holds.refuses() {
        ties.push(tie("question", None, super::session::holds_reasons(&holds)));
    }
    let open = crate::decisions::questions::open_at(backend, name);
    for q in open["questions"].as_array().into_iter().flatten() {
        if matches!(q["relation"].as_str(), Some("addressee")) {
            ties.push(tie(
                "question",
                q["session"].as_str(),
                format!(
                    "open question {} waits on '{name}'",
                    q["identity"].as_str().unwrap_or_default()
                ),
            ));
        }
    }

    // Waits: OLD's own, and every other session's naming it.
    if koto_session_reader::waits::current_wait(&cut.events).is_some_and(|w| w.in_effect()) {
        ties.push(tie(
            "waiter",
            Some(name),
            format!("'{name}' has a wait in effect"),
        ));
    }
    for (other_dir, _) in other_sessions(local, &[name]) {
        let other = other_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Ok((_, events)) = local.read_events(&other) else {
            continue;
        };
        let Some(wait) = koto_session_reader::waits::current_wait(&events) else {
            continue;
        };
        if !wait.in_effect() {
            continue;
        }
        let names_it = wait.record.items.iter().any(|item| {
            item.target
                .get("sessions")
                .and_then(Value::as_array)
                .is_some_and(|s| s.iter().any(|n| n == name))
        });
        if names_it {
            ties.push(tie(
                "waiter",
                Some(&other),
                format!("'{other}' waits on '{name}'"),
            ));
        }
    }

    // Background runs and pool waits.
    if let Some(run) = crate::engine::types::unsettled_background_run(&cut.events) {
        ties.push(tie(
            "background",
            None,
            format!("background run {run} never settled"),
        ));
    } else if let Some(run) = crate::engine::background::run_in_flight(&dir) {
        ties.push(tie(
            "background",
            None,
            format!("background run {run} is in flight"),
        ));
    }
    for q in crate::pool::guard::open_waits(&cut.events) {
        ties.push(tie(
            "background",
            None,
            format!(
                "'{name}' is queued on pool '{}' at state '{}'",
                q.pool, q.state
            ),
        ));
    }
    ties
}
