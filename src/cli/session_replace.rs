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
//!   running, on whichever host ([`crate::session::replace::children`]);
//! - `child_missing`: under the cloud backend, a child OLD's log registers
//!   that the bucket has no log for, so whether it still runs isn't known;
//!   `--child-gone` says it has stopped;
//! - `dispatched`: a live session whose `dispatched-by` link names OLD;
//! - `parent`: OLD's header names a parent;
//! - `request_leg`: OLD is bound to a request leg still waiting, or opened
//!   a request still open;
//! - `question`: an open question OLD raised or holds something of, or one
//!   addressed to it;
//! - `waiter`: another session's wait in effect names OLD, or OLD's own
//!   wait is in effect;
//! - `background`: a background run is in flight or never settled, or a
//!   pool queue wait is open;
//! - `copies`: OLD holds an owed start-copy signal, a start-copy's
//!   completion marker, or any entry in its children's area, none of which
//!   a replace carries yet.

use std::borrow::Cow;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::workspace::{DescendantVisitor, LineageTree, WalkLimit};
use crate::engine::types::EventPayload;
use crate::session::cloud::CloudBackend;
use crate::session::local::LocalBackend;
use crate::session::replace::children::{refused_name, survey, Found, Gone, Unread};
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
    pub child_gone: Vec<String>,
    pub expect_state: Option<String>,
    pub execution_dir: Option<PathBuf>,
    pub wait: u64,
}

impl Args {
    /// The command line that gives these options, for a shell to read.
    fn command(&self) -> String {
        let mut words = vec![
            "koto session replace".to_string(),
            shell_word(&self.old).into_owned(),
        ];
        let mut value = |flag: &str, value: &str| {
            // A value that looks like a flag is only taken after `=`.
            let sep = if value.starts_with('-') { '=' } else { ' ' };
            words.push(format!("{flag}{sep}{}", shell_word(value)));
        };
        let path = |p: &PathBuf| p.to_string_lossy().into_owned();
        if let Some(new) = &self.as_name {
            value("--as", new);
        }
        if let Some(from) = &self.from {
            value("--from", from);
        }
        if let Some(template) = &self.template {
            value("--template", &path(template));
        }
        for child in &self.child_gone {
            value("--child-gone", child);
        }
        if let Some(state) = &self.expect_state {
            value("--expect-state", state);
        }
        if let Some(dir) = &self.execution_dir {
            value("--execution-dir", &path(dir));
        }
        if self.wait != super::REPLACE_WAIT_SECS {
            value("--wait", &self.wait.to_string());
        }
        for (given, flag) in [
            (self.restart, "--restart"),
            (self.trust_template, "--trust-template"),
        ] {
            if given {
                words.push(flag.to_string());
            }
        }
        words.join(" ")
    }
}

/// `s` as one shell word: bare when nothing in it needs quoting.
fn shell_word(s: &str) -> Cow<'_, str> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@:,".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.into()
    } else {
        super::retry::shell_single_quote(s).into()
    }
}

/// Run `koto session replace` and exit: 0 with the success object, or the
/// refusal's own code with the refusal object.
pub fn handle(backend: &Backend, args: Args) -> ! {
    let command = args.command();
    match run(backend, args) {
        Ok(out) => {
            println!("{out}");
            crate::exit::exit(0)
        }
        Err(e) => {
            eprintln!("koto session replace: {}", e.message);
            super::exit_with_error_code(e.to_json(&command), e.exit_code())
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
    if cloud.is_none() && !args.child_gone.is_empty() {
        return Err(unsupported(
            "--child-gone is about a child the bucket has no log for, which needs the cloud \
             backend; a local replace sees every child in this machine's store",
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
    let mut child_gone = args.child_gone;
    child_gone.sort();
    child_gone.dedup();
    let check = |cut: &Cut, prefix: Option<&str>| -> Result<Gone, ReplaceError> {
        // Under the cloud backend the engine reads the migration marker
        // and the import back-references from the listing it makes anyway.
        if cloud.is_none() {
            refuse_if_migrated(backend, local, &req.name)?;
        }
        let mut ties = ties(backend, local, &req.name, cut);
        ties.extend(uncarried(local, cloud.zip(prefix), &req.name)?);
        let mut gone = Gone::default();
        if let (Some(cloud), Some(prefix)) = (cloud, prefix) {
            gone.prefixes = child_prefixes(cloud, cut, prefix);
            let found = survey(cloud, &gone.prefixes, &req.name, &cut.events);
            gone.source = req.name.clone();
            gone.children = accept_gone(&child_gone, &found, &ties, &req.name)?;
            let open: Vec<&(String, Found)> = found
                .iter()
                .filter(|(_, found)| match found {
                    Found::Finished => false,
                    Found::Missing { id } => !gone.children.iter().any(|(_, gone)| gone == id),
                    _ => true,
                })
                .collect();
            // With nothing else in the way, a child that can't be read is a
            // check that couldn't be made, not a tie to settle.
            if ties.is_empty() {
                refuse_unread(&open, &req.name)?;
            }
            add_children(&mut ties, &open, &found, &gone.prefixes, &req.name);
        }
        if ties.is_empty() {
            return Ok(gone);
        }
        let mut e = ReplaceError::new(
            ReplaceErrorCode::NotAlone,
            format!(
                "'{}' doesn't stand alone, so it can't be replaced; nothing was written. \
                 Settle each tie listed in `ties` and run the replace again",
                req.name
            ),
        );
        e.listed = ties;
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

/// The `copies` ties: what `name` holds in the areas a replace doesn't carry
/// (an owed start-copy signal, a start-copy's completion marker, the
/// children's area). Both backends run this before anything is written. A
/// local store is read from disk. Under the cloud backend the copies land in
/// the bucket first, so `bucket`'s copy of `name`, at the prefix the replace
/// read it from, is listed once under the areas' shared prefix; a listing
/// that fails refuses rather than reading as empty.
fn uncarried(
    local: &LocalBackend,
    bucket: Option<(&CloudBackend, &str)>,
    name: &str,
) -> Result<Vec<Value>, ReplaceError> {
    use crate::session::replace::package::{uncarried_local, uncarried_ties, UNCARRIED_PREFIX};
    let Some((cloud, prefix)) = bucket else {
        let held = uncarried_local(&local.ctx_path(name));
        return Ok(uncarried_ties(name, held.iter().map(String::as_str)));
    };
    let ctx = format!("{prefix}/{name}/ctx/");
    let listed = cloud
        .replace_list(&format!("{ctx}{UNCARRIED_PREFIX}"))
        .map_err(|e| {
            let mut refusal = ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!(
                    "whether '{name}' holds decision copies a replace doesn't carry can't be \
                     read from the bucket: {e:#}; nothing was written"
                ),
            );
            refusal.network = crate::session::cloud::is_network_failure(&e);
            refusal
        })?;
    Ok(uncarried_ties(
        name,
        listed.iter().filter_map(|o| o.key.strip_prefix(&ctx)),
    ))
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
/// nothing else lives under. Then the sessions it absorbed name it. An import
/// moves a session without its children, so each one the log records names the
/// workspace the children before it were left under.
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
    for e in cut.events.iter().rev() {
        if let EventPayload::SessionImported { from_workspace, .. } = &e.payload {
            // The import recorded the path its prefix was hashed from, which
            // may not exist, or may lead elsewhere, on this host.
            let hash = crate::session::sync_stamp::sha256_hex(from_workspace.as_bytes());
            add(&hash[..16]);
        }
    }
    add(cloud.replace_own_prefix());
    prefixes
}

/// Every missing session of each name `--child-gone` gave, as `(name, id)`,
/// or the refusal when any name isn't missing from the bucket. A name with a
/// session that runs or can't be read isn't, whatever its others are. `ties`
/// are the ones this host sees, so a child its own store shows running counts
/// as running.
fn accept_gone(
    names: &[String],
    found: &[(String, Found)],
    ties: &[Value],
    source: &str,
) -> Result<Vec<(String, String)>, ReplaceError> {
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    let mut unread = Vec::new();
    for name in names {
        if let Some(tie) = ties
            .iter()
            .find(|t| t["kind"] == "child" && t["session"] == name.as_str())
        {
            refused.push(json!({"name": name, "status": "running", "detail": tie["detail"]}));
            continue;
        }
        let sessions = || found.iter().filter(|(n, _)| n == name).map(|(_, f)| f);
        let what = sessions().min_by_key(|f| match f {
            Found::Running { .. } => 0,
            Found::Unreadable(_) => 1,
            Found::Missing { .. } => 2,
            Found::Finished => 3,
        });
        if let Some(Found::Missing { .. }) = what {
            accepted.extend(sessions().filter_map(|f| match f {
                Found::Missing { id } => Some((name.clone(), id.clone())),
                _ => None,
            }));
            continue;
        }
        if let Some(Found::Unreadable(e)) = what {
            unread.push(e);
        }
        refused.push(refused_name(name, what));
    }
    if refused.is_empty() {
        return Ok(accepted);
    }
    let listed: Vec<String> = refused
        .iter()
        .map(|r| {
            format!(
                "'{}' is {}",
                r["name"].as_str().unwrap_or_default(),
                r["status"].as_str().unwrap_or_default().replace('_', " ")
            )
        })
        .collect();
    // Names that only couldn't be read may yet turn out to be missing.
    let code = if unread.len() == refused.len() {
        ReplaceErrorCode::Unreadable
    } else {
        ReplaceErrorCode::ChildNotMissing
    };
    let mut e = ReplaceError::new(
        code,
        format!(
            "--child-gone takes a child of '{source}' that the bucket has no log for; {}; \
             nothing was written",
            listed.join(", ")
        ),
    );
    e.network = unread.iter().all(|u| u.network);
    e.listed = refused;
    Err(e)
}

/// Refuse `replace_unreadable` when every child in `found` is one that can't
/// be read.
fn refuse_unread(found: &[&(String, Found)], source: &str) -> Result<(), ReplaceError> {
    let unread: Option<Vec<(&str, &Unread)>> = found
        .iter()
        .map(|(name, f)| match f {
            Found::Unreadable(e) => Some((name.as_str(), e)),
            _ => None,
        })
        .collect();
    let Some(unread) = unread.filter(|u| !u.is_empty()) else {
        return Ok(());
    };
    let each: Vec<String> = unread
        .iter()
        .map(|(name, e)| format!("'{name}': {}", e.why))
        .collect();
    let mut e = ReplaceError::new(
        ReplaceErrorCode::Unreadable,
        format!(
            "'{source}' has children that can't be read from the bucket, so whether they're \
             still running isn't known; nothing was written: {}",
            each.join("; ")
        ),
    );
    e.network = unread.iter().all(|(_, u)| u.network);
    Err(e)
}

/// Add the children in `open` that hold `name` to `ties`, leaving out those
/// this host's mirror already showed. A name's missing sessions make one tie,
/// which says how many of those in `found` the name has.
fn add_children(
    ties: &mut Vec<Value>,
    open: &[&(String, Found)],
    found: &[(String, Found)],
    prefixes: &[String],
    name: &str,
) {
    let shown: Vec<String> = ties
        .iter()
        .filter(|t| t["kind"] == "child")
        .filter_map(|t| t["session"].as_str().map(str::to_string))
        .collect();
    let mut missing: Vec<(&str, Vec<&str>)> = Vec::new();
    for (child, found) in open {
        let detail = match found {
            Found::Finished => continue,
            Found::Missing { id } => {
                match missing.iter_mut().find(|(n, _)| n == child) {
                    Some((_, ids)) => ids.push(id),
                    None => missing.push((child, vec![id])),
                }
                continue;
            }
            Found::Running { state } => {
                format!("'{child}' runs below '{name}': the bucket has it at '{state}'")
            }
            Found::Unreadable(e) => {
                format!("'{child}' is below '{name}' and can't be read: {}", e.why)
            }
        };
        if !shown.contains(child) {
            ties.push(tie("child", Some(child), detail));
        }
    }
    for (child, ids) in missing {
        let has = found.iter().filter(|(n, _)| n == child).count();
        // The one session of that name is the one the mirror showed.
        if has == 1 && shown.iter().any(|s| s == child) {
            continue;
        }
        let registered = if has == 1 {
            format!("'{child}' is registered below '{name}' and the bucket has no log for it")
        } else {
            format!(
                "'{child}' is registered below '{name}' under {has} session ids, and the bucket \
                 has no log for {} of them ({})",
                ids.len(),
                ids.join(", ")
            )
        };
        ties.push(tie(
            "child_missing",
            Some(child),
            format!(
                "{registered} (looked under {}): it may have been removed, or may still be \
                 running on a host that couldn't upload it. Check the host that ran it, and \
                 anything it started, first; only once it's known to have stopped, name it with \
                 --child-gone",
                prefixes.join(", ")
            ),
        ));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Args {
        Args {
            old: "n".into(),
            as_name: None,
            from: None,
            restart: false,
            template: None,
            trust_template: false,
            child_gone: Vec::new(),
            expect_state: None,
            execution_dir: None,
            wait: crate::cli::REPLACE_WAIT_SECS,
        }
    }

    #[test]
    fn the_command_gives_back_every_option() {
        assert_eq!(args().command(), "koto session replace n");
        let all = Args {
            as_name: Some("m".into()),
            from: Some("/w/it's".into()),
            restart: true,
            template: Some("-t.md".into()),
            trust_template: true,
            child_gone: vec!["n.b".into(), "n.a c".into()],
            expect_state: Some("s".into()),
            execution_dir: Some("/d".into()),
            wait: 0,
            ..args()
        };
        assert_eq!(
            all.command(),
            "koto session replace n --as m --from '/w/it'\\''s' --template=-t.md \
             --child-gone n.b --child-gone 'n.a c' --expect-state s --execution-dir /d \
             --wait 0 --restart --trust-template"
        );
    }
}
