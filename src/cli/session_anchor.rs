//! `koto session anchor open|observe|correct|close`, and the held-by links and
//! activity events `koto init` and `koto next` record from `KOTO_ANCHOR`
//! (DESIGN-session-retention.md, Decision 2). The logic lives in
//! [`crate::session::anchor`]; this module parses, prints and exits.
//!
//! The verbs print `key=value` lines on stdout, one per line, so a
//! shell hook can read them without a JSON parser. A refusal prints the
//! usual `{"error", "command"}` object and exits 2; any other failure exits
//! 3. Neither prints an `anchor=` line.

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;

use crate::session::anchor::{self, AnchorRefusal, Observe, OpenRequest, PointerWait, Source};
use crate::session::cloud::CloudBackend;
use crate::session::holds_check::{self, Unsettled};
use crate::session::{fleet, Backend, SessionBackend};

/// The `koto session anchor` verbs.
#[derive(Subcommand)]
pub enum AnchorCommand {
    /// Open or continue the anchor for an agent session.
    ///
    /// The anchor for harness session ID is `anchor-<ID>`. A first open
    /// creates it (`opened=new`); a repeat continues it (`continued`); one
    /// that was removed is created again under the same name (`reopened`).
    /// An anchor that reads closed by an observed close, or that was
    /// migrated, gets a successor `anchor-<ID>-s2`, `-s3` and so on holding
    /// a dispatched-by link to the one before it (`successor`). A `clear`
    /// start finds the anchor its process ran before and links to it; a
    /// `resume` with no anchor of its own does the same through the
    /// transcript path. Every call appends an `anchor_started` event.
    ///
    /// An open that creates an anchor records its origin on that event:
    /// `dispatched` by the name `--dispatched-by` gave, `none` when it gave
    /// none, or `unrecorded` with a fixed reason when the value is
    /// malformed, names this anchor, or its link couldn't be written. The
    /// dispatcher value never refuses the open. With no `--dispatched-by`,
    /// the dispatcher is read from `KOTO_DISPATCHER_ANCHOR`.
    ///
    /// Under the cloud backend, an open that creates an anchor with a
    /// dispatcher writes a children pointer under the dispatcher,
    /// `<prefix>/<dispatcher>/ctx/koto/dispatched/<own prefix>/<anchor>`,
    /// create-only. A pointer that can't be written warns on stderr and
    /// never fails the open. An open, once it has printed, also writes again
    /// the holds pointers the bucket is missing for the sessions the anchor
    /// holds in this home, and those of the anchors before it until all of
    /// them are there. It does so at most every 10 minutes once that was
    /// complete, and not under `--offline`. It takes 5 seconds at most, plus
    /// up to 10 to look up an anchor that records no workspace prefix. One
    /// that fails warns on stderr. The exit code stays 0, unless this is the
    /// first write to learn that the bucket's version floor was raised above
    /// this koto or can't be read: the open then exits 3 with its answer
    /// already printed.
    ///
    /// Runs under the anchor's lock and never reads `KOTO_ANCHOR`. Prints
    /// `anchor=<name>`, `opened=new|continued|reopened|successor` and
    /// `observed=yes|no`, then `origin=dispatched|none|unrecorded` when the
    /// open created the anchor, and after a `clear` that found its
    /// predecessor `previous=<name>` and `inherit_until=<rfc3339>`. Under
    /// the cloud backend it ends with `prefix=<hex>`, the anchor's own
    /// workspace prefix (16 lowercase hex digits), which a worker gets as
    /// `KOTO_DISPATCHER_PREFIX`; the local backend prints no prefix.
    Open {
        /// The harness's session id: letters, digits, `_` and `-`, at most
        /// 128, not ending in `-closed` or `-s<n>`
        #[arg(long = "harness-session", value_name = "ID")]
        harness_session: String,

        /// What started the agent session
        #[arg(long, value_name = "SOURCE", value_parser = ["startup", "resume", "compact", "clear", "other"])]
        source: String,

        /// The agent process's token, `<host>:<pid>:<epoch-start>`; only a
        /// digest of it is stored
        #[arg(long, value_name = "TOKEN")]
        process: Option<String>,

        /// The session that dispatched this agent session, recorded as the
        /// anchor's origin and a dispatched-by link when the anchor is
        /// created; a malformed value is recorded as unrecorded, not refused
        #[arg(long = "dispatched-by", value_name = "NAME")]
        dispatched_by: Option<String>,

        /// The dispatcher's workspace prefix in the shared bucket, recorded
        /// beside the dispatcher when the anchor is created; when not given,
        /// KOTO_DISPATCHER_PREFIX, else the anchor's own prefix. A value
        /// that isn't 16 lowercase hex digits is dropped, not refused
        #[arg(long = "dispatcher-prefix", value_name = "PREFIX")]
        dispatcher_prefix: Option<String>,

        /// The reap key whose close records this anchor, written as its
        /// observed marker when it has none
        #[arg(long = "observed-key", value_name = "KEY")]
        observed_key: Option<String>,

        /// The agent session's workspace directory
        #[arg(long, value_name = "DIR")]
        workspace: Option<PathBuf>,

        /// The harness's transcript path; only a digest of it is stored
        #[arg(long = "transcript-path", value_name = "PATH")]
        transcript_path: Option<String>,

        /// Record the authority this start was handed in KOTO_AUTHORITY in
        /// the anchor, replacing an earlier start's. Hidden, like the pin
        /// verbs whose release it governs, until every pin step lands.
        #[arg(long = "record-authority", hide = true)]
        record_authority: bool,
    },

    /// Write an observed marker into one anchor.
    ///
    /// `--key` writes the reap key the caller read; `--inherit` copies the
    /// marker of the predecessor the anchor's own `anchor_started`
    /// recorded. Writes only into ANCHOR, which must be an anchor, and
    /// leaves an anchor that already holds a marker as it is. Prints
    /// `anchor=<name>` and `observed=yes|no`.
    Observe {
        /// The anchor to mark
        #[arg(long, value_name = "NAME")]
        anchor: String,

        /// The reap key
        #[arg(
            long,
            value_name = "KEY",
            conflicts_with = "inherit",
            required_unless_present = "inherit"
        )]
        key: Option<String>,

        /// Copy the predecessor's marker instead
        #[arg(long)]
        inherit: bool,
    },

    /// Correct an anchor's dispatcher from OLD to NEW.
    ///
    /// For a launcher that knows, from its own launch record, which session
    /// dispatched an agent session: when OLD is the
    /// dispatcher ANCHOR's record names now (`koto session origin`
    /// reports it), appends a `dispatcher_corrected` event naming both,
    /// with cause `correction`, and writes ANCHOR's dispatched pointer
    /// under NEW, create-only. An empty OLD (`--old=`) stands for a record
    /// that names no dispatcher. NEW is looked up in this workspace, or in
    /// the one `--new-prefix` names, and must be an anchor.
    ///
    /// Prints `anchor=<name>`, `dispatcher=<name>` and
    /// `corrected=yes|no`; `no` when the record already names NEW, which
    /// writes nothing. Exits 2, writing nothing, when OLD isn't the
    /// recorded dispatcher (the error names the one recorded, also given
    /// as `recorded`), when NEW fails the session-name rule, names ANCHOR
    /// or names no anchor, when the prefix is malformed, and when ANCHOR
    /// isn't an anchor here; 3 when a read or write fails. A pointer that
    /// can't be written warns on stderr and is owed for the next command.
    Correct {
        /// The anchor whose dispatcher to correct
        #[arg(long, value_name = "NAME")]
        anchor: String,

        /// The dispatcher the caller expects the record to name now; empty
        /// for none
        #[arg(long, value_name = "NAME")]
        old: String,

        /// The dispatcher to record
        #[arg(long, value_name = "NAME")]
        new: String,

        /// NEW's workspace prefix in the shared bucket (16 lowercase hex
        /// digits); defaults to ANCHOR's own
        #[arg(long = "new-prefix", value_name = "PREFIX")]
        new_prefix: Option<String>,
    },

    /// Record an agent session's anchors as closed.
    ///
    /// Records `anchor-<ID>`, and the anchors that succeeded it after a
    /// `/clear` or a resume under a new id, each only when its observed
    /// marker is KEY, in a close session of its own, `<anchor>-closed`.
    /// Never writes into an anchor. Prints `closed=<n>`, the number of
    /// anchors this call recorded; a repeat, or a harness session with no
    /// anchor on this host, prints `closed=0` and exits 0. A close that
    /// leaves the harness session's own anchor open because that anchor
    /// was observed with another key (`marker_mismatch`) records nothing
    /// for it and exits 2 with an error naming the anchor and the reason;
    /// an anchor with no marker closes by itself once idle, so a close of
    /// one prints `closed=0` and exits 0. When the store can't be
    /// opened (no cloud credentials, say), a harness session with no anchor
    /// on this host still prints `closed=0` and exits 0, and one whose
    /// anchor is here exits 3, leaving it open. Under the cloud backend it
    /// also publishes each close beside its anchor in the bucket, so other
    /// machines see the anchor ended; a failed publish only warns.
    Close {
        /// The reap key the anchors were observed with
        #[arg(long, value_name = "KEY")]
        key: String,

        /// The harness session id whose anchors to close
        #[arg(long = "harness-session", value_name = "ID")]
        harness_session: String,
    },
}

/// Run one `koto session anchor` verb.
pub fn handle(backend: &Backend, command: AnchorCommand) -> Result<()> {
    match command {
        AnchorCommand::Open {
            harness_session,
            source,
            process,
            dispatched_by,
            dispatcher_prefix,
            observed_key,
            workspace,
            transcript_path,
            record_authority,
        } => {
            let from_env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
            let dispatched_by = dispatched_by
                .filter(|d| !d.is_empty())
                .or_else(|| from_env(fleet::DISPATCHER_ANCHOR_ENV));
            let dispatcher_prefix = dispatcher_prefix
                .filter(|p| !p.is_empty())
                .or_else(|| from_env(fleet::DISPATCHER_PREFIX_ENV))
                .or_else(|| match backend {
                    Backend::Cloud(c) => Some(c.workspace_prefix().to_string()),
                    Backend::Local(_) => None,
                });
            let source = Source::parse(&source).unwrap_or(Source::Other);
            let workspace = workspace
                .or_else(|| std::env::current_dir().ok())
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
            let req = OpenRequest {
                harness_session,
                source,
                process: process.filter(|p| !p.is_empty()),
                dispatched_by,
                dispatcher_prefix,
                observed_key: observed_key.filter(|k| !k.is_empty()),
                workspace,
                transcript_path: transcript_path.filter(|t| !t.is_empty()),
                // An unset or non-UTF-8 variable hands nothing.
                authority: record_authority
                    .then(|| std::env::var(anchor::AUTHORITY_ENV).unwrap_or_default()),
                pointer_prefix: match backend {
                    Backend::Cloud(c) => Some(c.workspace_prefix().to_string()),
                    Backend::Local(_) => None,
                },
            };
            let outcome = anchor::open(backend, &req).unwrap_or_else(|e| fail("open", e));
            if outcome.origin.is_some() {
                write_pointer(backend, &outcome.anchor);
            }
            println!("anchor={}", outcome.anchor);
            println!("opened={}", outcome.opened.as_str());
            println!("observed={}", yes_no(outcome.observed));
            if let Some(origin) = &outcome.origin {
                println!("origin={}", origin.state());
            }
            if let Some(previous) = &outcome.previous {
                println!("previous={previous}");
            }
            if let Some(until) = &outcome.inherit_until {
                println!("inherit_until={until}");
            }
            // The anchor's own workspace prefix, so a start hook can hand
            // its workers this anchor's prefix beside its name.
            if let Backend::Cloud(c) = backend {
                let prefix = c.home(&outcome.anchor);
                if fleet::is_workspace_prefix(&prefix) {
                    println!("prefix={prefix}");
                }
            }
            // The open is done and printed. Uploads it still owes settle its
            // exit code here, so a repair that fails changes neither, but
            // for a refusal by the bucket's version floor: the check after
            // the command sees one that a repair is the first to meet.
            if let Some(code) = super::write_contract::after_run() {
                crate::exit::exit(code);
            }
            if outcome.opened == anchor::Opened::Continued {
                repair_dispatcher_link(backend, &outcome.anchor);
            }
            if let Backend::Cloud(c) = backend {
                // For a new anchor too: a successor compares what the one
                // before it holds, and one created again after its removal
                // what still links to its name.
                warn_unsettled(holds_check::run(c, &outcome.anchor));
            }
            Ok(())
        }
        AnchorCommand::Observe {
            anchor: name,
            key,
            inherit,
        } => {
            let what = match key {
                Some(key) if !inherit => Observe::Key(key),
                _ => Observe::Inherit,
            };
            let outcome =
                anchor::observe(backend, &name, &what).unwrap_or_else(|e| fail("observe", e));
            println!("anchor={name}");
            println!("observed={}", yes_no(outcome.observed));
            Ok(())
        }
        AnchorCommand::Correct {
            anchor: name,
            old,
            new,
            new_prefix,
        } => {
            use fleet::record::{self, Change, RecordError};
            let prefix = new_prefix.as_deref().filter(|p| !p.is_empty());
            let change = record::correct(backend, &name, &old, &new, prefix).unwrap_or_else(|e| {
                let (code, recorded) = match &e {
                    RecordError::Mismatch { recorded, .. } => {
                        (super::EXIT_CALLER_ERROR, Some(recorded.clone()))
                    }
                    RecordError::Caller(_) => (super::EXIT_CALLER_ERROR, None),
                    RecordError::Infrastructure(_) => (super::EXIT_INFRASTRUCTURE, None),
                };
                let mut body = serde_json::json!({
                    "error": e.to_string(),
                    "command": "session anchor correct",
                });
                if let Some(recorded) = recorded {
                    body["recorded"] = serde_json::json!(recorded);
                }
                super::exit_with_error_code(body, code)
            });
            if let Change::Changed { pointer, .. } = &change {
                if let Some(w) = record::pointer_warning(&name, pointer) {
                    eprintln!("{w}");
                }
            }
            println!("anchor={name}");
            println!("dispatcher={new}");
            println!("corrected={}", yes_no(change.changed()));
            Ok(())
        }
        AnchorCommand::Close {
            key,
            harness_session,
        } => {
            let outcome =
                anchor::close(backend, &key, &harness_session).unwrap_or_else(|e| fail("close", e));
            // The close session stays on this host; the bucket learns of
            // the close from a marker beside the anchor, which a repeat
            // close writes if an earlier one couldn't.
            for closed in outcome.recorded.iter().chain(&outcome.already) {
                if let Err(reason) = fleet::publish_closed(backend, closed) {
                    eprintln!(
                        "warning: the close of '{closed}' wasn't published to the bucket, so \
                         other machines still see it open: {reason}; run the close again to \
                         publish it"
                    );
                }
            }
            // A closed anchor has stopped: the decision copies it holds go
            // up to the session responsible for it. A warning names what
            // didn't go, which keeps the anchor.
            for closed in outcome.recorded.iter().chain(&outcome.already) {
                crate::decisions::children::carry::carry_on_stop(
                    backend,
                    closed,
                    "session anchor close",
                );
            }
            if let Some((open, reason)) = anchor::close_left_open(backend, &key, &harness_session) {
                let why = "was observed with a different reap key";
                super::exit_with_error_code(
                    serde_json::json!({
                        "error": format!(
                            "anchor '{open}' {why}, so this close left it open; close it \
                             with the key it was observed with, or observe it with this key \
                             first"
                        ),
                        "command": "session anchor close",
                        "anchor": open,
                        "reason": reason,
                        "closed": outcome.recorded.len(),
                    }),
                    super::EXIT_CALLER_ERROR,
                );
            }
            println!("closed={}", outcome.recorded.len());
            Ok(())
        }
    }
}

/// `koto session anchor close` when the configured store can't be opened,
/// as when a reap passes the cloud backend's bucket but not its key pair
/// (koto#985). A malformed key or id is refused as usual. A harness session
/// with no anchor on this host has nothing to close: `closed=0`, exit 0,
/// with no request made, the answer the store would give. When the anchor
/// is on this host, closing it needs the store, so the close fails with
/// exit 3 and `why` in its error, and the anchor stays open for a close
/// that can open the store.
pub fn close_without_store(key: &str, harness: &str, why: anyhow::Error) -> Result<()> {
    if let Err(e) = anchor::check_close_args(key, harness) {
        fail("close", e);
    }
    let root = anchor::anchor_name(harness);
    let held = crate::config::resolve::load_config()
        .ok()
        .and_then(|config| {
            let kind = if config.session.backend == "cloud" {
                koto_session_reader::source::BackendKind::Cloud
            } else {
                koto_session_reader::source::BackendKind::Local
            };
            koto_session_reader::source::sessions_dir(Some(kind)).ok()
        })
        .map(|dir| match std::fs::symlink_metadata(dir.join(&root)) {
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            Ok(_) => true,
        });
    if held == Some(false) {
        println!("closed=0");
        return Ok(());
    }
    fail(
        "close",
        why.context(format!(
            "the session store can't be opened, so anchor '{root}' on this host can't be \
             closed; run the close again where the store's configuration, credentials \
             included, is available"
        )),
    )
}

/// Write the dispatched-by link an earlier open of `anchor` left missing,
/// cut off before writing it or recording its write as failed
/// ([`anchor::repair_dispatcher_link`]), then the children
/// pointer that open may not have reached either, and print the origin that
/// leaves. A failure warns on stderr and never fails the open: the next
/// open tries again.
fn repair_dispatcher_link(backend: &Backend, anchor: &str) {
    match anchor::repair_dispatcher_link(backend, anchor) {
        Ok(None) => {}
        Ok(Some(_)) => {
            println!("origin=dispatched");
            write_pointer(backend, anchor);
        }
        Err(e) => eprintln!(
            "warning: could not check or write anchor '{anchor}'s dispatched-by link; the next \
             open of the anchor tries again: {e:#}"
        ),
    }
}

/// Write the children pointer a newly created anchor owes its dispatcher
/// ([`fleet::write_pointer`]). A failure warns on stderr and never fails
/// the open: the anchor exists, its record still names its dispatcher, and
/// the pointer is left owed for the next command's ensure step to write.
fn write_pointer(backend: &Backend, anchor: &str) {
    if let fleet::PointerWrite::Failed { key, reason } = fleet::write_pointer(backend, anchor) {
        let owed = if key.is_some() {
            "; it is owed, and the next koto command writes it"
        } else {
            ""
        };
        let key = key.map(|k| format!(" {k}")).unwrap_or_default();
        eprintln!(
            "warning: could not write the dispatched pointer{key} for anchor '{anchor}': \
             {reason}{owed}"
        );
    }
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

/// Print a failed verb's error and exit: 2 for a refusal, 3 otherwise.
fn fail(verb: &str, e: anyhow::Error) -> ! {
    let code = if e.downcast_ref::<AnchorRefusal>().is_some() {
        super::EXIT_CALLER_ERROR
    } else {
        super::EXIT_INFRASTRUCTURE
    };
    super::exit_with_error_code(
        serde_json::json!({
            "error": format!("{e:#}"),
            "command": format!("session anchor {verb}"),
        }),
        code,
    )
}

/// Record that the running agent session opened or ticked `session`:
/// read `KOTO_ANCHOR` (never `KOTO_DISPATCHER_ANCHOR`) and, when it names
/// an anchor, write the held-by links and the throttled activity event
/// [`anchor::hold`] writes. A variable that is unset or names no anchor
/// does nothing and prints nothing; a write that fails warns on stderr and
/// never fails the command.
///
/// `koto init` calls this once it has printed its answer about a session it
/// created ([`hold_after_attach`] is for one it attached to). On the cloud
/// backend that answer spoke of the holds pointer already
/// ([`point_from_env`]), and this uploads the links that one left on this
/// host's disk; on the local one links and pointer are written here.
pub(crate) fn hold_after_init(backend: &Backend, session: &str) {
    let Some(name) = holding_anchor(backend, session) else {
        return;
    };
    // It answers for the link written into the session, not for what else
    // this pushes.
    let _older = crate::session::store_context::push_older_writes();
    let held = match backend.as_cloud() {
        Some(_) => anchor::hold_but_point(backend, session, &name, "init"),
        None => anchor::hold(backend, session, &name, "init"),
    };
    if let Err(e) = held {
        warn_unheld(session, &name, &e);
    }
}

/// [`hold_after_init`] for a session that was there before the command: one
/// `koto init --attach-live` joined, or the successor an earlier run of the
/// same `koto init --supersede` created. Link and pointer are both written
/// after the answer, which names neither.
/// Another home may be working on that session, so nothing goes into this
/// home's copy of it that isn't pushed at once: written ahead of its push,
/// the link would leave the two copies in conflict. The bucket has the time
/// of any other request to take the pointer, since the answer is out and no
/// tick may follow soon. A pointer it refused is a warning, and the anchor's
/// next comparison writes it.
pub(crate) fn hold_after_attach(backend: &Backend, session: &str) {
    hold_and_point(backend, session, "init", PointerWait::Full);
}

/// [`hold_and_point`] for a tick, and then the comparison of what the live
/// anchor holds here with its pointers in the bucket, when one is due
/// ([`holds_check`]). A tick whose own pointer the bucket refused leaves the
/// comparison to the next one. One whose pointer failed for another reason
/// says nothing, as before, and still compares. The tick's answer comes after
/// this, so the bucket has only [`anchor::POINTER_WAIT`] to take the pointer.
pub(crate) fn hold_from_tick(backend: &Backend, session: &str) {
    if let Some((cloud, live)) = hold_and_point(backend, session, "next", PointerWait::Short) {
        warn_unsettled(holds_check::run(cloud, &live));
    }
}

/// Hold `session` with its links first and its holds pointer after them, and
/// say on stderr when the bucket refused the pointer or didn't take it within
/// `wait`. Returns the live anchor
/// a comparison can follow for, on the cloud backend: none after a refusal,
/// which leaves one due instead.
fn hold_and_point<'a>(
    backend: &'a Backend,
    session: &str,
    command: &str,
    wait: PointerWait,
) -> Option<(&'a CloudBackend, String)> {
    let name = holding_anchor(backend, session)?;
    let held = {
        // The command doesn't answer for the pointer this pushes to the
        // bucket. It does for the link written into the session.
        let _older = crate::session::store_context::push_older_writes();
        anchor::hold_waiting(backend, session, &name, command, wait)
    };
    let held = match held {
        Ok(held) => held,
        Err(e) => {
            warn_unheld(session, &name, &e);
            return None;
        }
    };
    let cloud = backend.as_cloud()?;
    let (live, _) = anchor::holder(backend, session, &name)?;
    match held.pointer_owed {
        Some(reason) => {
            holds_check::make_due(cloud, &live);
            // Whoever asked for no request knows that nothing went up.
            if !crate::session::store_context::offline() {
                warn_pointer_owed(session, &live, &reason);
            }
            None
        }
        None => Some((cloud, live)),
    }
}

/// Write the holds pointer of the session `koto init` just created, before
/// the command prints `out`, and name it there as `pointer_owed` (`anchor`,
/// `reason`) when the bucket didn't take it: until it is written, a read in
/// another home doesn't find the session. A pointer that failed for another
/// reason isn't named: no later answer of the bucket brings it, only a repair
/// of this home's holds folder, if anything. It waits at most
/// [`anchor::POINTER_WAIT`] for the bucket to take the pointer, after the
/// lookup of an anchor whose header records no prefix (up to 10 seconds),
/// and never fails the command.
///
/// The session's held-by link is put on this host's disk before the pointer
/// goes up, and [`hold_after_init`] uploads it after the answer. So the
/// answer's own check, whether the bucket has what the command wrote
/// ([`super::write_contract`]), is made here, before the link is owed. A
/// command that fails it ends here, as it would at the answer.
/// `answered_at_exit` is for one whose check comes at its end, `koto init
/// --supersede`.
///
/// The bucket's version floor can be raised between those writes and the
/// pointer. A refusal only the pointer met leaves it owed like any other, and
/// neither takes the answer's place nor ends the command with exit 3. One that
/// the command's own writes met before stays.
pub(crate) fn point_from_env<S: SessionBackend + ?Sized>(
    store: &S,
    session: &str,
    out: &mut serde_json::Value,
    answered_at_exit: bool,
) {
    let (Some(cloud), Some(name)) = (store.as_cloud(), anchor::anchor_from_env()) else {
        return;
    };
    if anchor::outside_workspace(cloud, session, &name).is_some() {
        return;
    }
    if !answered_at_exit {
        super::write_contract::finish_quiet();
    }
    let _older = crate::session::store_context::push_older_writes();
    let refused_before = crate::session::floor::refusal_noted();
    let Some((live, Err(e))) = anchor::point(cloud, session, &name) else {
        return;
    };
    if !anchor::bucket_refused(&e) {
        return;
    }
    if !refused_before {
        cloud.drop_floor_refusal();
    }
    let reason = format!("{e:#}");
    holds_check::make_due(cloud, &live);
    warn_pointer_owed(session, &live, &reason);
    out["pointer_owed"] = serde_json::json!({"anchor": live, "reason": reason});
}

/// Say on stderr what a comparison left unsettled.
fn warn_unsettled(unsettled: Option<Unsettled>) {
    if let Some(unsettled) = unsettled {
        eprintln!("warning: {unsettled}");
    }
}

fn warn_unheld(session: &str, anchor: &str, e: &anyhow::Error) {
    eprintln!("warning: could not record that '{session}' is held by anchor '{anchor}': {e:#}");
}

fn warn_pointer_owed(session: &str, anchor: &str, reason: &str) {
    eprintln!(
        "warning: could not write the pointer that lets a read on another machine find \
         '{session}' under anchor '{anchor}': {reason}; koto writes it at the next `koto next` \
         under the anchor, or when the anchor is opened"
    );
}

/// The anchor `KOTO_ANCHOR` names, when there is one and `session` is a
/// session here. One that runs outside the anchor's workspace isn't held by
/// it: that prints a warning and is `None`.
fn holding_anchor(backend: &Backend, session: &str) -> Option<String> {
    let name = anchor::anchor_from_env()?;
    if !backend.exists(session) {
        return None;
    }
    if anchor::is_anchor(backend, &name) && name != session {
        if let Some((workspace, dir)) = anchor::outside_workspace(backend, session, &name) {
            eprintln!(
                "warning: '{session}' runs in {}, outside the workspace {} that anchor \
                 '{name}' was opened in, so it was not linked as held by that anchor and \
                 its questions won't reach that agent's tree; to link it, run it from \
                 inside the workspace, or name its dispatcher with --dispatched-by",
                dir.display(),
                workspace.display()
            );
            return None;
        }
    }
    Some(name)
}
