//! `koto session replace` under the cloud backend
//! (DESIGN-session-replace.md, Decisions 1 to 4).
//!
//! The source N lives at `(P, N)` in the bucket. By default the successor
//! keeps the name and lives at `(P', N)`, P' being the first 16 hex
//! characters of the SHA-256 of its session id; `--as NEW` puts it at
//! `(P, NEW)` and `--from` at `(this directory's prefix, N)`.
//!
//! The order, and why each step sits where it does:
//!
//! 1. Take the per-name lock `<sessions>/.replace-<N>.lock` (one run per
//!    name on this host), read N's log from the bucket with its ETag E, and
//!    list N's prefix once. The listing holds every attempt record
//!    (`<P>/N/replace/<sid>.json`), the migration marker and the import
//!    back-references, so finding earlier runs costs nothing more.
//! 2. Sweep: an attempt N's fence names is finished (`resumed: true`); one
//!    whose cut is behind N's log is dead, and its place and record are
//!    deleted; one from this machine at the same cut and options is resumed
//!    under its own id.
//! 3. Refuse the states and the ties, all before anything is written.
//! 4. The attempt record, create-only, is the first write. Under `--as` the
//!    claim `<P>/NEW/replace-target.json` follows, create-only too.
//! 5. Every part is read from the bucket (never this host's mirror) into a
//!    scratch copy of N, where step 2's build hashes each against the log,
//!    and the successor is built and checked in staging.
//! 6. The successor goes up at its place: the name index entry first, then
//!    its log, create-only and pending, which takes the place before
//!    anything else is written there. A listing of the place then shows
//!    whether another session has files there with no log yet, the attempt
//!    record notes that it doesn't (`place_clean`), and every part the
//!    listing doesn't already show follows. Until that is noted, only the
//!    log counts as this attempt's there.
//! 7. One listing of N's migration marker, then the floor read, then one read
//!    of each child `--child-gone` named, then one listing of the areas a
//!    replace doesn't carry: the last reads before the seal. A child puts its
//!    decision copy into N with no log line, so the seal's If-Match can't see
//!    one that landed since step 3. The listing narrows that window and
//!    doesn't close it: a copy put between it and the seal, or by a child
//!    that still routes to the sealed source, stays there (koto#1167).
//! 8. The seal: N's log as read plus one `session_superseded` line, PUT
//!    with If-Match E. A 412, or a PUT that failed with no clear answer, is
//!    settled by reading the log again: this run's own fence means the seal
//!    landed and its answer was lost; another fence means another run won;
//!    no fence means nothing was sealed. After a 412 that is N moved on and
//!    the attempt is deleted; after a failed PUT the attempt is kept for
//!    the next run. A 501 refuses; the seal is never PUT without the
//!    condition.
//! 9. After the seal: the packs marker, the late records, a second listing
//!    of the migration marker (an import that landed in between revokes the
//!    seal), the release, this host's mirror, and the record's deletion.
//!
//! A run killed anywhere from step 4 on leaves its record, and running the
//! same command again on the same machine finishes it.
//!
//! A session that isn't the source or this attempt's successor is never
//! written to or deleted. In the bucket the create-only log sees to that. On
//! this host, where a session can exist with no copy in the bucket, the one
//! at the successor's name is checked before the record, before the seal and
//! before the mirror is swapped ([`refuse_taken_here`]), and a run that stopped
//! inside that swap is settled by the next one ([`settle_swaps`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use koto_session_reader::decisions::entry::OwnIds;

use crate::session::object_names;

use super::children::{refused_name, Found, Gone};
use super::copies::{self, Filed, Note, Notes, Recorder};
use super::local::{
    build, busy, io_failed, list_rel, lock_name, now, sealed_refusal, staging_name, write, Attempt,
    BuildFrom, Context,
};
use super::package::{self, Cut};
use super::{
    fault, mint_session_id, pause, progress, ReplaceError, ReplaceErrorCode, ReplaceOutcome,
    ReplaceRequest,
};
use crate::engine::persistence::{superseded_by, SupersedeFence};
use crate::engine::types::{
    AbsorbedSession, Event, EventPayload, NameForwarded, SealRevoked, SessionPlace,
    CURRENT_SCHEMA_VERSION, NAME_FORWARDED, PENDING_SCHEMA_VERSION, SEAL_REVOKED,
};
use crate::session::cloud::{CloudBackend, PulledState, PutIf, REPLACE_RECORD_AREA as RECORD_AREA};
use crate::session::floor::{FloorEffect, FloorUnmet};
use crate::session::state_file_name;

/// The version of an attempt record this build writes.
const RECORD_VERSION: u32 = 1;

/// The `--as` claim, in the new name's prefix.
pub(crate) const CLAIM_OBJECT: &str = "replace-target.json";

/// A copy of the attempt record, kept in the staging directory from just
/// before this host takes the successor until the record is deleted. After a
/// replace that keeps the name, the name leads to the successor, and the copy
/// is what still says where the source and its record are.
pub(crate) const RECORD_COPY: &str = "record.json";

/// The packs marker, under the source's `ctx/`.
fn marker_rel() -> String {
    format!("ctx/{}", koto_session_reader::decisions::REPLACED_MARKER)
}

/// What a cloud replace takes beyond the request.
pub struct CloudOptions {
    /// `--from`: the workspace whose prefix holds the source.
    pub from: Option<PathBuf>,
    /// `--trust-template`: take the compiled template from the bucket.
    pub trust_template: bool,
}

/// An attempt record, `<P>/N/replace/<sid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    v: u32,
    sid: String,
    source: String,
    source_prefix: String,
    source_id: String,
    target: String,
    place: SessionPlace,
    machine: String,
    actor: Value,
    at: String,
    through_seq: u64,
    events_sha256: String,
    options: String,
    restart: bool,
    #[serde(default)]
    claim: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children_gone: Vec<String>,
    /// A listing made after this attempt's log took the place showed no
    /// other session's files there. No part is placed before this is
    /// recorded, and until it is, a run looks again and a removal deletes
    /// only the log.
    #[serde(default)]
    place_clean: bool,
}

impl Record {
    /// Whether nothing but this attempt writes at its place: the prefix is
    /// made from its own id, or a listing has shown no one else's files.
    fn owns_place(&self) -> bool {
        self.place_clean || self.place.prefix == synthetic_prefix(&self.sid)
    }

    fn same_cut(&self, cut: &Cut) -> bool {
        self.through_seq == cut.through_seq
            && self.events_sha256 == crate::session::sync_stamp::sha256_hex(&cut.event_bytes)
            && self.source_id == cut.session_id()
    }

    fn place_prefix(&self) -> String {
        format!("{}/{}/", self.place.prefix, self.place.name)
    }

    /// The `--as` claim, beside the log it holds the name for.
    fn claim_key(&self) -> String {
        format!("{}{CLAIM_OBJECT}", self.place_prefix())
    }

    fn place_json(&self) -> Value {
        json!({"prefix": self.place.prefix, "name": self.place.name})
    }
}

/// The run's fixed facts.
struct Run<'a> {
    cloud: &'a CloudBackend,
    req: &'a ReplaceRequest,
    name: String,
    target: String,
    /// The prefix the source lives under: its workspace's, or one of its
    /// own when a replace placed it.
    src_prefix: String,
    machine: String,
    options: String,
}

impl Run<'_> {
    /// `<P>/N/`.
    fn src(&self) -> String {
        format!("{}/{}/", self.src_prefix, self.name)
    }

    fn src_log_key(&self) -> String {
        format!("{}{}", self.src(), state_file_name(&self.name))
    }

    fn record_key(&self, sid: &str) -> String {
        format!("{}{RECORD_AREA}{sid}.json", self.src())
    }

    /// Where a successor with id `sid` of the session `source_id`, whose
    /// log's header is `header`, lives.
    fn place_for(&self, sid: &str, source_id: &str, header: &Value) -> SessionPlace {
        // A successor that kept its name lives at its own P', so replacing it
        // again keeps the name the same way.
        let kept = self.src_prefix == self.cloud.replace_own_prefix()
            || self.src_prefix == synthetic_prefix(source_id);
        let prefix = if self.req.as_name.is_some() {
            name_workspace(&self.src_prefix, header)
        } else if !kept {
            // --from, or a session that lives in another workspace: the
            // successor is this workspace's.
            self.cloud.replace_own_prefix().to_string()
        } else {
            synthetic_prefix(sid)
        };
        SessionPlace {
            prefix,
            name: self.target.clone(),
        }
    }
}

/// The prefix of the workspace a session at `prefix` belongs to. A replace
/// can leave a session at a prefix of its own, which is no workspace's; the
/// last session it absorbed that lived anywhere else names the workspace.
fn name_workspace(prefix: &str, header: &Value) -> String {
    let own = |prefix: &str, sid: &Value| {
        sid.as_str()
            .is_some_and(|sid| prefix == synthetic_prefix(sid))
    };
    if !own(prefix, &header["session_id"]) {
        return prefix.to_string();
    }
    header["absorbed"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .filter_map(|e| Some((e["store"]["prefix"].as_str()?, &e["session_id"])))
        .find(|(prefix, sid)| !own(prefix, sid))
        .map(|(prefix, _)| prefix)
        .or_else(|| header["root"]["prefix"].as_str())
        .unwrap_or(prefix)
        .to_string()
}

fn machine_id() -> Result<String, ReplaceError> {
    crate::session::version::get_or_create_machine_id().map_err(|e| {
        ReplaceError::failed(
            "checking",
            false,
            format!("this machine's id can't be read: {e:#}"),
        )
    })
}

/// Finish an attempt on `name` that stopped after this host took its
/// successor, from the record copy its staging directory still holds. Its
/// release and the swap are done, and this host's copy of the successor may
/// have been written to since, so all that's left is its claim and record.
fn finish_taken_here(
    cloud: &CloudBackend,
    req: &ReplaceRequest,
    opts: &CloudOptions,
    base: &Path,
    name: &str,
) -> Result<Option<ReplaceOutcome>, ReplaceError> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        let Some(rec) = std::fs::read(entry.path().join(RECORD_COPY))
            .ok()
            .and_then(|b| serde_json::from_slice::<Record>(&b).ok())
        else {
            continue;
        };
        if rec.source != name || entry.file_name().to_str() != Some(&staging_name(name, &rec.sid)) {
            continue;
        }
        let run = Run {
            cloud,
            req,
            name: name.to_string(),
            target: rec.target.clone(),
            src_prefix: rec.source_prefix.clone(),
            machine: machine_id()?,
            options: options_digest(req, opts),
        };
        if !adopted_here(&run, &rec) {
            continue;
        }
        refuse_other_target(&run, &rec)?;
        eprintln!("koto session replace: finishing the replace of '{name}' an earlier run sealed");
        return Ok(Some(ReplaceOutcome {
            resumed: true,
            ..released_here(&run, &rec, &entry.path(), None)
        }));
    }
    Ok(None)
}

/// Release a successor whose log at the name's place reads pending though
/// the name's first log carries the seal that gave the name to it, at that
/// place: a replace that sealed and never released, with no record of its
/// attempt left (or whose header was set back to pending after it). The seal
/// already committed the name to that session, so the one If-Match PUT that
/// releases it is all that is left, and other hosts refuse the session until
/// it runs (`session_replace_pending`). `None` when the log there isn't
/// pending or no seal names it; a run asking for another successor name
/// leaves it for the run that finishes it.
fn release_left_pending(run: &Run<'_>) -> Result<Option<ReplaceOutcome>, ReplaceError> {
    if run.target != run.name {
        return Ok(None);
    }
    let cloud = run.cloud;
    let key = format!("{}{}", run.src(), state_file_name(&run.name));
    let unread_log = |what: &str, e: &anyhow::Error| {
        unread(e, format!("{what} can't be read from the bucket: {e:#}"))
    };
    let Some(header) = cloud
        .replace_get(&key)
        .map_err(|e| unread_log(&format!("'{}''s log", run.name), &e))?
        .and_then(|b| header_of(&b))
    else {
        return Ok(None);
    };
    if header["schema_version"].as_u64() != Some(PENDING_SCHEMA_VERSION as u64) {
        return Ok(None);
    }
    let sid = header["session_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let root = |field: &str| {
        header["root"][field]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let (root_prefix, root_name) = (root("prefix"), root("name"));
    if sid.is_empty() || root_name.is_empty() {
        return Ok(None);
    }
    let root_key = format!("{root_prefix}/{root_name}/{}", state_file_name(&root_name));
    let Some(root_log) = cloud
        .replace_get(&root_key)
        .map_err(|e| unread_log("the log the name began with", &e))?
    else {
        return Ok(None);
    };
    let here = SessionPlace {
        prefix: run.src_prefix.clone(),
        name: run.name.clone(),
    };
    // The seal on the root names the first successor; a later one is named
    // by the root's last forward, or by the seal on the place before it.
    // Either names this session at this place.
    let root_text = String::from_utf8_lossy(&root_log);
    let sealed_for = |fence: &SupersedeFence| {
        fence.is_replace_seal()
            && fence.by == run.name
            && fence.by_session_id == sid
            && fence.place.as_ref() == Some(&here)
    };
    let forwarded = root_text.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"] != NAME_FORWARDED {
            return None;
        }
        serde_json::from_value::<NameForwarded>(v["payload"].clone()).ok()
    });
    let named = crate::engine::persistence::superseded_by_in_log(&root_text)
        .is_some_and(|f| sealed_for(&f))
        || forwarded.is_some_and(|f| f.by_session_id == sid && f.place == here);
    if !named {
        return Ok(None);
    }
    eprintln!(
        "koto session replace: releasing '{}' ({sid}), which the name's seal names and which \
         was left pending",
        run.name
    );
    release(cloud, &key)?;
    let absorbed: Vec<AbsorbedSession> =
        serde_json::from_value(header["absorbed"].clone()).unwrap_or_default();
    eprintln!(
        "koto session replace: successor {} {sid} at {}/{}",
        run.name, here.prefix, here.name
    );
    Ok(Some(ReplaceOutcome {
        successor_name: run.name.clone(),
        successor_id: sid,
        place: json!({"prefix": here.prefix, "name": here.name}),
        source_name: run.name.clone(),
        source_id: absorbed
            .last()
            .map(|a| a.session_id.clone())
            .unwrap_or_default(),
        sealed_at: format!("{root_prefix}/{root_name}"),
        restart: false,
        template: "unchanged".to_string(),
        resumed: true,
        swept: 0,
        winner: false,
        children_gone: Vec::new(),
    }))
}

/// The command that finishes an attempt on `name` into `target`.
fn rerun(name: &str, target: &str) -> String {
    if target == name {
        format!("koto session replace {name}")
    } else {
        format!("koto session replace {name} --as {target}")
    }
}

/// Refuse to finish the earlier attempt `rec` for a run that asked for
/// another successor, so its result is never reported as this run's. A re-run
/// may leave out the `--as` the attempt was given.
fn refuse_other_target(run: &Run<'_>, rec: &Record) -> Result<(), ReplaceError> {
    match &run.req.as_name {
        Some(asked) if *asked != rec.target => Err(ReplaceError::new(
            ReplaceErrorCode::SourceSealed,
            format!(
                "an earlier replace of '{}' into '{}' (session id {}) hasn't finished, and this \
                 run asks for '{asked}'; finish that one first, then run this one again",
                run.name, rec.target, rec.sid
            ),
        )
        .successor(rec.target.clone())
        .sealed()
        .next(rerun(&run.name, &rec.target))),
        _ => Ok(()),
    }
}

/// P': the first 16 hex characters of the SHA-256 of the successor's id.
pub fn synthetic_prefix(sid: &str) -> String {
    crate::session::sync_stamp::sha256_hex(sid.as_bytes())[..16].to_string()
}

fn unreadable(why: impl Into<String>) -> ReplaceError {
    ReplaceError::new(ReplaceErrorCode::Unreadable, why)
}

/// [`unreadable`] for a bucket request that failed with `e`, which says
/// whether a retry can clear it.
fn unread(e: &anyhow::Error, why: impl Into<String>) -> ReplaceError {
    let mut refusal = unreadable(why);
    refusal.network = crate::session::cloud::is_network_failure(e);
    refusal
}

fn bucket_failed(
    stage: &'static str,
    sealed: bool,
    what: &str,
    e: impl std::fmt::Display,
) -> ReplaceError {
    io_failed(stage, sealed, what, e)
}

fn migrated(why: impl Into<String>) -> ReplaceError {
    ReplaceError::new(ReplaceErrorCode::SourceMigrated, why).import_unfinished()
}

/// The digest of the options a resume has to match. `--child-gone` isn't
/// among them: what it names is compared once the children are read, and an
/// attempt told of others is dropped rather than left holding its claim.
fn options_digest(req: &ReplaceRequest, opts: &CloudOptions) -> String {
    let exec = std::fs::canonicalize(&req.execution_dir).unwrap_or(req.execution_dir.clone());
    let v = json!({
        "restart": req.restart,
        "template": req.template,
        "as": req.as_name,
        "from": opts.from,
        "trust_template": opts.trust_template,
        "execution_dir": exec,
    });
    crate::session::sync_stamp::sha256_hex(&serde_json::to_vec(&v).unwrap())
}

/// Replace `req.name` in the bucket `cloud` writes to.
pub fn replace(
    cloud: &CloudBackend,
    req: &ReplaceRequest,
    opts: &CloudOptions,
    ctx: &Context<'_>,
) -> Result<ReplaceOutcome, ReplaceError> {
    let name = req.name.clone();
    progress("checking");
    if name.starts_with(crate::session::anchor::ANCHOR_PREFIX) {
        return Err(ReplaceError::new(
            ReplaceErrorCode::SourceIsAnchor,
            format!("'{name}' is an anchor, which records an agent session and is never replaced"),
        ));
    }
    cloud
        .replace_writable()
        .map_err(|e| ReplaceError::new(ReplaceErrorCode::Unsupported, format!("{e:#}")))?;
    let base = cloud.replace_base().to_path_buf();
    std::fs::create_dir_all(&base)
        .map_err(|e| io_failed("checking", false, "the sessions directory can't be made", e))?;
    let _name_lock = lock_name(&base, &name, req.wait)?;
    // Before anything reads this host's copy of N: it says where N lives.
    settle_swaps(cloud, &base, &name)?;
    if let Some(done) = finish_taken_here(cloud, req, opts, &base, &name)? {
        return Ok(done);
    }

    let src_prefix = match &opts.from {
        Some(dir) => crate::session::local::prefix_for_workspace(dir).map_err(|e| {
            ReplaceError::new(
                ReplaceErrorCode::NotFound,
                format!(
                    "--from {} names no workspace koto can read: {e:#}",
                    dir.display()
                ),
            )
        })?,
        None => cloud
            .home_prefix(&name)
            .map(|h| h.prefix)
            .unwrap_or_else(|_| cloud.replace_own_prefix().to_string()),
    };
    let run = Run {
        cloud,
        req,
        name: name.clone(),
        target: req.target().to_string(),
        src_prefix,
        machine: machine_id()?,
        options: options_digest(req, opts),
    };

    if let Some(done) = release_left_pending(&run)? {
        return Ok(done);
    }

    // ---- the source, read once ----
    let pulled = cloud
        .pull_for_fence(&run.src_prefix, &name)
        .map_err(|e| {
            unread(
                &e,
                format!("'{name}''s log can't be read from the bucket: {e:#}"),
            )
        })?
        .ok_or_else(|| {
            ReplaceError::new(
                ReplaceErrorCode::NotFound,
                format!(
                    "no session named '{name}' at {}/{name} in the bucket",
                    run.src_prefix
                ),
            )
        })?;
    let listing = cloud
        .replace_list(&run.src())
        .map_err(|e| unread(&e, format!("'{name}''s prefix can't be listed: {e:#}")))?;

    pause("cut");

    // ---- earlier attempts ----
    progress("sweeping");
    let fence = superseded_by(&pulled.events);
    // The root a pending successor of this source names in its header.
    let root = root_of(pulled.bytes(), &run.src_prefix, &name);
    let records = read_records(&run, &listing)?;
    let mut swept = 0;
    let mut resume: Option<Record> = None;
    for rec in records {
        if let Some(f) = &fence {
            if f.attempt.as_deref() == Some(rec.sid.as_str()) {
                if rec.machine != run.machine {
                    return Err(ReplaceError::new(
                        ReplaceErrorCode::SourceSealed,
                        format!(
                            "'{name}' was sealed by a replace another machine ({}) started; its \
                             successor is '{}' (session id {}) at {}/{}",
                            rec.machine, f.by, f.by_session_id, rec.place.prefix, rec.place.name
                        ),
                    )
                    .successor(f.by.clone())
                    .sealed());
                }
                refuse_other_target(&run, &rec)?;
                eprintln!(
                    "koto session replace: finishing the replace of '{name}' an earlier run sealed"
                );
                let staging = base.join(staging_name(&name, &rec.sid));
                let outcome = finish(&run, &rec, None, &staging, None, Vec::new())?;
                return Ok(ReplaceOutcome {
                    resumed: true,
                    swept,
                    ..outcome
                });
            }
            continue;
        }
        let last_seq = pulled.events.last().map(|e| e.seq).unwrap_or(0);
        if rec.through_seq < last_seq {
            if remove_attempt(&run, &rec, &root) {
                swept += 1;
            }
            continue;
        }
        if resume.is_none()
            && rec.machine == run.machine
            && rec.options == run.options
            && rec.target == run.target
            && rec.through_seq == last_seq
        {
            resume = Some(rec);
        }
    }

    // ---- the refusals ----
    if let Some(f) = &fence {
        return Err(sealed_refusal(&name, f));
    }
    refuse_migration(&run, &listing, &base)?;

    let staging_root = base.join(format!(".replace-{name}-cut"));
    let _ = std::fs::remove_dir_all(&staging_root);
    let source_dir = staging_root.join("source");
    let log_path = source_dir.join(state_file_name(&name));
    write(&log_path, pulled.bytes(), "checking")?;
    let cut = package::read_cut(&log_path);
    let _ = std::fs::remove_dir_all(&staging_root);
    let cut = cut?;
    if resume.as_ref().is_some_and(|r| !r.same_cut(&cut)) {
        resume = None;
    }

    if let Some(expected) = &req.expect_state {
        let current = crate::engine::persistence::derive_state_from_log(&cut.events);
        if current.as_deref() != Some(expected.as_str()) {
            return Err(ReplaceError::new(
                ReplaceErrorCode::StaleState,
                format!(
                    "'{name}' is at state '{}', not '{expected}'; nothing was written",
                    current.unwrap_or_default()
                ),
            ));
        }
    }
    let gone = (ctx.check)(&cut, Some(&run.src_prefix))?;
    // The kept attempt's log already says which children the caller was told
    // had stopped, so one that says otherwise is built again from the start.
    if let Some(told_of_others) = resume.take_if(|r| r.children_gone != gone.names()) {
        if remove_attempt(&run, &told_of_others, &root) {
            swept += 1;
        }
    }

    let replaceable = replaceable_here(&run, &run.target, None, &cut.header);
    refuse_taken_here(&run, &run.target, &replaceable)?;

    // ---- the record, the first write ----
    let resumed_before_seal = resume.is_some();
    let mut rec = match resume {
        Some(rec) => rec,
        None => {
            let sid = mint_session_id()?;
            let place = run.place_for(&sid, cut.session_id(), &cut.header);
            if place.prefix != synthetic_prefix(&sid) {
                refuse_taken_place(&run, &place)?;
            }
            let rec = Record {
                v: RECORD_VERSION,
                sid: sid.clone(),
                source: name.clone(),
                source_prefix: run.src_prefix.clone(),
                source_id: cut.session_id().to_string(),
                target: run.target.clone(),
                place,
                machine: run.machine.clone(),
                actor: serde_json::to_value(&ctx.actor).unwrap_or(Value::Null),
                at: now(),
                through_seq: cut.through_seq,
                events_sha256: crate::session::sync_stamp::sha256_hex(&cut.event_bytes),
                options: run.options.clone(),
                restart: req.restart,
                claim: req.as_name.is_some(),
                children_gone: gone.names(),
                place_clean: false,
            };
            match cloud.replace_put_if(
                &run.record_key(&sid),
                &serde_json::to_vec(&rec).unwrap(),
                None,
            ) {
                PutIf::Done(_) => {}
                PutIf::Unsupported => return Err(unsupported_conditional()),
                PutIf::Refused => {
                    return Err(ReplaceError::failed(
                        "checking",
                        false,
                        "an attempt record with this run's fresh id is already in the bucket",
                    ))
                }
                PutIf::Failed(e) => {
                    return Err(bucket_failed(
                        "checking",
                        false,
                        "the attempt record can't be written",
                        e,
                    ))
                }
            }
            rec
        }
    };
    eprintln!(
        "koto session replace: successor {} {} at {}/{} ({})",
        rec.target,
        rec.sid,
        rec.place.prefix,
        rec.place.name,
        if resumed_before_seal {
            "resumed"
        } else {
            "new"
        }
    );
    fault("after-record");
    if rec.claim {
        if let Err(e) = claim(&run, &rec) {
            // Another attempt holds the name: this one can never place.
            remove_attempt(&run, &rec, &root);
            return Err(e);
        }
    }

    // ---- the package ----
    progress("copying");
    let staging = base.join(staging_name(&name, &rec.sid));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| io_failed("copying", false, "the staging directory can't be made", e))?;
    let result = place_and_seal(
        &run, &mut rec, &cut, &listing, &pulled, opts, ctx, &gone, &staging,
    );
    match result {
        Ok(Sealed::Ours {
            etag,
            template,
            notes,
        }) => {
            let outcome = finish(
                &run,
                &rec,
                etag.as_deref(),
                &staging,
                Some(&template),
                notes,
            )?;
            Ok(ReplaceOutcome {
                resumed: false,
                swept,
                ..outcome
            })
        }
        Ok(Sealed::Winner(fence)) => {
            remove_attempt(&run, &rec, &root);
            let _ = std::fs::remove_dir_all(&staging);
            Ok(ReplaceOutcome {
                successor_name: fence.by.clone(),
                successor_id: fence.by_session_id.clone(),
                place: fence
                    .place
                    .as_ref()
                    .map(|p| json!({"prefix": p.prefix, "name": p.name}))
                    .unwrap_or(Value::Null),
                source_name: name.clone(),
                source_id: cut.session_id().to_string(),
                sealed_at: format!("{}/{}", run.src_prefix, name),
                restart: req.restart,
                template: "unchanged".to_string(),
                resumed: false,
                swept,
                winner: true,
                children_gone: Vec::new(),
            })
        }
        Err(failed) => {
            let (e, keep) = *failed;
            if !keep {
                remove_attempt(&run, &rec, &root);
            }
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// Record that nothing at `rec`'s place but its log is there, before its
/// first part goes up. On the ETag the record is read at: a sweep on another
/// host may have deleted it, and it isn't brought back.
fn note_place_clean(run: &Run<'_>, rec: &mut Record) -> Result<(), Failed> {
    let key = run.record_key(&rec.sid);
    let cant = |e: String| {
        Box::new((
            bucket_failed(
                "copying",
                false,
                "that the successor's place is free can't be recorded",
                e,
            ),
            true,
        ))
    };
    let Some((_, etag)) = run
        .cloud
        .replace_get_etag(&key)
        .map_err(|e| cant(format!("{e:#}")))?
    else {
        return Err(Box::new((
            ReplaceError::failed(
                "copying",
                false,
                "another replace removed this one's attempt record; run the replace again",
            ),
            false,
        )));
    };
    let noted = Record {
        place_clean: true,
        ..rec.clone()
    };
    match run
        .cloud
        .replace_put_if(&key, &serde_json::to_vec(&noted).unwrap(), Some(&etag))
    {
        PutIf::Done(_) => {
            *rec = noted;
            Ok(())
        }
        PutIf::Refused => Err(cant("it changed while it was being written".to_string())),
        PutIf::Unsupported => Err(Box::new((unsupported_conditional(), true))),
        PutIf::Failed(e) => Err(cant(e)),
    }
}

/// Why an attempt stopped before its seal, and whether it stays for a re-run
/// to finish (`true`) or is removed.
type Failed = Box<(ReplaceError, bool)>;

/// Put the successor's log, pending, at `key`, its place: create-only, or
/// the one an earlier run of this attempt put there. Returns the log the
/// place holds.
///
/// An earlier run's log is kept, so the mirror and the bucket agree byte for
/// byte, unless this run gathered a different package (a record another
/// session aimed at the source in between, say). The seal names the package,
/// so the log has to name the same one.
fn place_log(
    cloud: &CloudBackend,
    rec: &Record,
    key: &str,
    built: &super::local::Built,
) -> Result<Vec<u8>, Failed> {
    let keep = |e: ReplaceError| Box::new((e, true));
    let cant = |e: String| {
        keep(bucket_failed(
            "copying",
            false,
            "the successor's log can't be placed",
            e,
        ))
    };
    match cloud.replace_put_if(key, &built.log_bytes, None) {
        PutIf::Done(_) => return Ok(built.log_bytes.clone()),
        PutIf::Refused => {}
        PutIf::Unsupported => return Err(keep(unsupported_conditional())),
        PutIf::Failed(e) => return Err(cant(e)),
    }
    let (remote, etag) = cloud
        .replace_get_etag(key)
        .map_err(|e| {
            keep(unread(
                &e,
                format!("the successor's log can't be read back: {e:#}"),
            ))
        })?
        .ok_or_else(|| cant("it was refused as already there, and is gone".to_string()))?;
    let header = header_of(&remote).unwrap_or(Value::Null);
    if header["session_id"] != rec.sid.as_str() {
        return Err(Box::new((
            ReplaceError::new(
                ReplaceErrorCode::NameTaken,
                format!(
                    "a session named '{}' is already at {}/{}; pick another name with --as",
                    rec.place.name, rec.place.prefix, rec.place.name
                ),
            ),
            false,
        )));
    }
    let package = header["absorbed"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|a| a["package"].as_str());
    if package == built.fence.package.as_deref() {
        return Ok(remote);
    }
    match cloud.replace_put_if(key, &built.log_bytes, Some(&etag)) {
        PutIf::Done(_) => Ok(built.log_bytes.clone()),
        PutIf::Refused => Err(cant("it changed while it was being written".to_string())),
        PutIf::Unsupported => Err(keep(unsupported_conditional())),
        PutIf::Failed(e) => Err(cant(e)),
    }
}

/// How the seal came out.
enum Sealed {
    /// This run's seal is on N, at the ETag when the bucket gave one.
    Ours {
        etag: Option<String>,
        template: String,
        /// What the build has to say of records the step after the seal
        /// goes through again.
        notes: Vec<Note>,
    },
    /// Another run sealed the same cut with the same package.
    Winner(Box<SupersedeFence>),
}

/// Every attempt record the listing of N's prefix holds, oldest first.
/// One that can't be read or names another source is skipped: it holds
/// nothing a run can finish. One of this source's whose session id or target
/// isn't one koto makes is an error: a run names directories after both.
fn read_records(
    run: &Run<'_>,
    listing: &[crate::session::cloud::ListedObject],
) -> Result<Vec<Record>, ReplaceError> {
    let area = format!("{}{RECORD_AREA}", run.src());
    let mut out: Vec<Record> = listing
        .iter()
        .filter(|o| o.key.starts_with(&area) && o.key.ends_with(".json"))
        .filter_map(|o| run.cloud.replace_get(&o.key).ok().flatten())
        .filter_map(|b| serde_json::from_slice::<Record>(&b).ok())
        .filter(|r| r.source == run.name && r.source_prefix == run.src_prefix)
        .collect();
    if let Some(bad) = out.iter().find(|r| {
        !crate::session::continues_bucket::is_session_id(&r.sid)
            || crate::session::validate::validate_session_id(&r.target).is_err()
    }) {
        return Err(unreadable(format!(
            "'{}' has an attempt record under {area} naming successor {:?} with session id {:?}, \
             which koto can't use as file names; remove that record from the bucket and run the \
             command again",
            run.name, bad.target, bad.sid
        ))
        .stage("sweeping"));
    }
    out.sort_by(|a, b| a.at.cmp(&b.at));
    Ok(out)
}

/// The import refusals: a migration marker, an import back-reference with
/// no marker and no fence, or a takeover directory on this host.
fn refuse_migration(
    run: &Run<'_>,
    listing: &[crate::session::cloud::ListedObject],
    base: &Path,
) -> Result<(), ReplaceError> {
    let name = &run.name;
    let marker = format!("{}{}", run.src(), crate::session::cloud::MIGRATED_MARKER);
    if listing.iter().any(|o| o.key == marker) {
        return Err(migrated(format!(
            "'{name}' was moved to another workspace by an import; replace the imported copy \
             instead"
        )));
    }
    let back = format!(
        "{}ctx/{}",
        run.src(),
        crate::session::continues_bucket::CONTINUED_BY
    );
    if let Some(o) = listing.iter().find(|o| o.key.starts_with(&back)) {
        return Err(migrated(format!(
            "'{name}' has a back-reference from a session that continues it ({}) with no \
             migration marker, as an import leaves it before it copies; finish or undo that \
             import first",
            o.key.strip_prefix(&back).unwrap_or(&o.key)
        )));
    }
    if crate::session::cloud::takeover_dir(base, name).exists() {
        return Err(migrated(format!(
            "an import's takeover of '{name}' is half done on this machine; finish or undo the \
             import first"
        )));
    }
    Ok(())
}

/// Refuse a place another session already holds: under `--as` or
/// `--from`, the successor's natural place.
fn refuse_taken_place(run: &Run<'_>, place: &SessionPlace) -> Result<(), ReplaceError> {
    let at = format!("{}/{}/", place.prefix, place.name);
    let log_key = format!("{at}{}", state_file_name(&place.name));
    let there = run.cloud.replace_list(&at).map_err(|e| {
        unread(
            &e,
            format!(
                "whether {}/{} is free can't be read: {e:#}",
                place.prefix, place.name
            ),
        )
    })?;
    if there.iter().any(|o| o.key == log_key) {
        return Err(ReplaceError::new(
            ReplaceErrorCode::NameTaken,
            format!(
                "a session named '{}' is already at {}/{}; pick another name with --as",
                place.name, place.prefix, place.name
            ),
        ));
    }
    match held_by_another(place, there.iter().map(|o| o.key.as_str())) {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}

/// The refusal for a place where `keys`, its objects other than a log, are
/// another session's, or `None` when they aren't. They are never written
/// over:
///
/// - a migration marker outlives a cleanup, and a session placed beside it
///   would read as moved;
/// - so do the back-references of a session that was continued, and one
///   placed beside them would read as the one continued;
/// - anything else belongs to a session whose log hasn't been uploaded yet.
///
/// Another replace's claim isn't a session's file, and is the claim's to
/// report.
fn held_by_another<'a>(
    place: &SessionPlace,
    keys: impl Iterator<Item = &'a str>,
) -> Option<ReplaceError> {
    let at = format!("{}/{}/", place.prefix, place.name);
    let keys: Vec<&str> = keys.filter(|k| !k.ends_with(CLAIM_OBJECT)).collect();
    if keys.is_empty() {
        return None;
    }
    let marker = format!("{at}{}", crate::session::cloud::MIGRATED_MARKER);
    let (name, prefix) = (&place.name, &place.prefix);
    let why = if keys.contains(&marker.as_str()) {
        format!(
            "a session named '{name}' moved to another workspace from {prefix}/{name}, and the \
             marker that says so is still in the bucket, so a successor there would be taken for \
             the moved session"
        )
    } else if keys
        .iter()
        .all(|k| crate::session::continues_bucket::in_backref_area(&at, k))
    {
        format!(
            "another session continues an earlier one named '{name}' at {prefix}/{name}, and the \
             bucket still holds the record of that, so a successor there would be taken for the \
             earlier one"
        )
    } else {
        format!(
            "the bucket holds files of a session named '{name}' at {prefix}/{name}, with no log \
             yet; they were left as they are"
        )
    };
    Some(ReplaceError::new(
        ReplaceErrorCode::NameTaken,
        format!("{why}. Pick another name with --as"),
    ))
}

/// Settle every swap of this host's copy that an earlier replace of `name`
/// stopped in, before anything reads that copy. Refuses when one can't be
/// undone: the directory it names holds a session's only copy.
fn settle_swaps(cloud: &CloudBackend, base: &Path, name: &str) -> Result<(), ReplaceError> {
    let unlisted =
        |e: std::io::Error| io_failed("checking", false, "the sessions directory can't be read", e);
    let under = format!(".replace-{name}-");
    for entry in std::fs::read_dir(base).map_err(unlisted)? {
        let entry = entry.map_err(unlisted)?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        // `.replace-a-<sid>` isn't an attempt on `a-b`.
        if file_name.strip_prefix(&under).map(str::len) != Some(36) {
            continue;
        }
        let held = cloud.replace_settle_swap(&entry.path()).map_err(|e| {
            io_failed(
                "checking",
                true,
                "an earlier replace stopped while it was swapping this host's copy, and that \
                 can't be settled",
                format!("{e:#}"),
            )
        })?;
        if let Some(held) = held {
            return Err(ReplaceError::new(
                ReplaceErrorCode::NameTaken,
                format!(
                    "an earlier replace of '{name}' stopped while it was swapping this host's \
                     copy, and the only copy of the session that held the name is in {}. The \
                     name has been used since, so it can't go back there by itself: move that \
                     directory somewhere safe, then run the replace again",
                    held.display()
                ),
            )
            .sealed()
            .run_again());
        }
    }
    Ok(())
}

/// The sessions whose copy on this host the successor may take the place
/// of: the source and every session it absorbed, when the successor keeps
/// the name, and the successor `sid` itself.
fn replaceable_here(run: &Run<'_>, target: &str, sid: Option<&str>, header: &Value) -> Vec<String> {
    let mut ids: Vec<String> = sid.map(str::to_string).into_iter().collect();
    if target == run.name {
        ids.extend(header["session_id"].as_str().map(str::to_string));
        ids.extend(
            header["absorbed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["session_id"].as_str().map(str::to_string)),
        );
    }
    ids
}

/// Refuse when this host holds a session at `target` that isn't one of
/// `ids`. The bucket doesn't show it when its upload never landed, and the
/// swap of this host's mirror would delete the only copy.
fn refuse_taken_here(run: &Run<'_>, target: &str, ids: &[String]) -> Result<(), ReplaceError> {
    if run.cloud.replace_mirror_free(target, ids) {
        return Ok(());
    }
    Err(ReplaceError::new(
        ReplaceErrorCode::NameTaken,
        if target == run.name {
            format!(
                "this machine holds another session named '{target}', which isn't the one in \
                 the bucket at {}/{target}; nothing was sealed and it was left as it is. The \
                 replace would take its place here, so finish or remove it first, or pick \
                 another name with --as",
                run.src_prefix
            )
        } else {
            format!(
                "this machine holds a session named '{target}'; nothing was sealed and it was \
                 left as it is. Pick another name with --as"
            )
        },
    ))
}

/// [`refuse_taken_here`] once the source is sealed. The seal names the
/// successor's place, so it can't go elsewhere: the attempt stays, and the
/// same command finishes it once the name is free on this machine.
fn taken_here_after_seal(run: &Run<'_>, rec: &Record) -> ReplaceError {
    let (name, target) = (&run.name, &rec.target);
    ReplaceError::new(
        ReplaceErrorCode::NameTaken,
        format!(
            "'{name}' is sealed, but this machine holds another session named '{target}', the \
             name its successor takes; that session was left as it is, and the successor is \
             kept at {}/{target} in the bucket. Free the name here, then run the replace again \
             to finish. `koto session cleanup {target}` frees it by deleting the session on \
             this machine, so finish or save that one first",
            rec.place.prefix
        ),
    )
    .stage("releasing")
    .sealed()
    .run_again()
}

/// Write the `--as` claim, or find this attempt's own.
fn claim(run: &Run<'_>, rec: &Record) -> Result<(), ReplaceError> {
    let body = serde_json::to_vec(&json!({"v": 1, "sid": rec.sid, "source": run.name})).unwrap();
    let taken = |by: &str| {
        ReplaceError::new(
            ReplaceErrorCode::NameTaken,
            format!(
                "another replace ({by}) has claimed the name '{}'; pick another name for --as",
                run.target
            ),
        )
    };
    match run.cloud.replace_put_if(&rec.claim_key(), &body, None) {
        PutIf::Done(_) => Ok(()),
        PutIf::Refused => {
            let held = run
                .cloud
                .replace_get(&rec.claim_key())
                .ok()
                .flatten()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            match held.as_ref().and_then(|v| v["sid"].as_str()) {
                Some(sid) if sid == rec.sid => Ok(()),
                Some(sid) => Err(taken(sid)),
                None => Err(taken("unreadable")),
            }
        }
        PutIf::Unsupported => Err(unsupported_conditional()),
        PutIf::Failed(e) => Err(bucket_failed(
            "checking",
            false,
            "the --as claim can't be written",
            e,
        )),
    }
}

fn unsupported_conditional() -> ReplaceError {
    ReplaceError::new(
        ReplaceErrorCode::Unsupported,
        "the bucket doesn't support conditional writes, which a cloud replace needs for its \
         records and its seal; nothing was sealed, and nothing is written without the condition",
    )
}

/// Delete an attempt that will never seal, and say whether all of it went.
/// When something couldn't be read or deleted the record stays, and the next
/// replace of the name sweeps the rest.
fn remove_attempt(run: &Run<'_>, rec: &Record, root: &SessionPlace) -> bool {
    let at = Source {
        cloud: run.cloud,
        prefix: &run.src_prefix,
        name: &run.name,
        root,
    };
    at.remove(rec).is_ok()
}

/// A source whose attempt records a sweep reads: the bucket, the source's
/// workspace prefix and name, and the chain's root, which a pending
/// successor's header names.
struct Source<'a> {
    cloud: &'a CloudBackend,
    prefix: &'a str,
    name: &'a str,
    root: &'a SessionPlace,
}

impl Source<'_> {
    /// `<P>/N/`.
    fn src(&self) -> String {
        format!("{}/{}/", self.prefix, self.name)
    }

    fn record_key(&self, sid: &str) -> String {
        format!("{}{RECORD_AREA}{sid}.json", self.src())
    }

    /// Whether `rec`'s place is one koto itself would have chosen for it, so
    /// a record can't steer a removal anywhere else: the prefix made from its
    /// id, the source's own workspace for an `--as` successor, or this
    /// directory's workspace, always under the record's own target name.
    fn place_derived(&self, rec: &Record) -> bool {
        rec.place.name == rec.target
            && crate::session::validate::validate_session_id(&rec.target).is_ok()
            && (rec.place.prefix == synthetic_prefix(&rec.sid)
                || (rec.target != self.name && rec.place.prefix == self.prefix)
                || rec.place.prefix == self.cloud.replace_own_prefix())
    }

    /// Delete an attempt that will never seal. A place koto didn't derive
    /// for it is never touched, and its record stays. At a derived place,
    /// only a pending log with the attempt's id and the source's root makes
    /// the place the attempt's; with no log, only a prefix made from its own
    /// id is. Otherwise the claim and the record go, and the place is left.
    fn remove(&self, rec: &Record) -> Result<(), String> {
        if !self.place_derived(rec) {
            return Err(format!(
                "its record names {}/{}, which isn't a place a replace of '{}' into '{}' \
                 would use, so nothing there was touched",
                rec.place.prefix, rec.place.name, self.name, rec.target
            ));
        }
        let log_key = format!("{}{}", rec.place_prefix(), state_file_name(&rec.place.name));
        // A place another session holds is never touched: only a pending log
        // with this attempt's id makes it this attempt's. The log goes up
        // before any part, so with none there is nothing of this attempt's to
        // delete, except at a prefix made from its own id. Until a listing
        // has shown the place clean, no part of it went up either, and what
        // is beside the log is another session's.
        let ours = match self.cloud.replace_get(&log_key) {
            Ok(Some(bytes)) => header_of(&bytes).is_some_and(|h| {
                h["session_id"] == rec.sid.as_str()
                    && h["schema_version"].as_u64() == Some(PENDING_SCHEMA_VERSION as u64)
                    && h["root"]["prefix"] == self.root.prefix.as_str()
                    && h["root"]["name"] == self.root.name.as_str()
            }),
            Ok(None) => rec.place.prefix == synthetic_prefix(&rec.sid),
            Err(e) => return Err(format!("its place can't be read: {e:#}")),
        };
        self.delete(rec, ours)
            .map_err(|e| format!("it couldn't all be deleted: {e:#}"))
    }

    /// Delete what `rec`'s attempt put in the bucket: with `place`, its
    /// parts, its log and its index entry, then its claim, then its record.
    /// It stops at the first thing that can't be read or deleted, so the
    /// record outlives everything it leads to, and the log, which shows the
    /// place is the attempt's, outlives the parts.
    fn delete(&self, rec: &Record, place: bool) -> anyhow::Result<()> {
        let cloud = self.cloud;
        if place {
            let at = rec.place_prefix();
            let log_key = format!("{at}{}", state_file_name(&rec.place.name));
            if rec.owns_place() {
                let mut keys: Vec<String> = cloud
                    .replace_list(&at)?
                    .into_iter()
                    .map(|o| o.key)
                    .filter(|k| k != &log_key && !k.ends_with(CLAIM_OBJECT))
                    .collect();
                keys.sort();
                for key in keys {
                    cloud.replace_delete(&key)?;
                }
            }
            cloud.replace_delete(&log_key)?;
            if rec.place.prefix == synthetic_prefix(&rec.sid) {
                if let Ok(entry) =
                    crate::session::name_index::entry_key(&rec.place.name, &rec.place.prefix)
                {
                    cloud.replace_delete(&entry)?;
                }
            }
        }
        if rec.claim {
            let key = rec.claim_key();
            let held = cloud
                .replace_get(&key)?
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            if held.as_ref().and_then(|v| v["sid"].as_str()) == Some(rec.sid.as_str()) {
                cloud.replace_delete(&key)?;
            }
        }
        cloud.replace_delete(&self.record_key(&rec.sid))
    }
}

/// Delete what `rec`'s attempt put in the bucket ([`Source::delete`]).
fn delete_attempt(run: &Run<'_>, rec: &Record, place: bool) -> anyhow::Result<()> {
    let root = SessionPlace {
        prefix: run.src_prefix.clone(),
        name: run.name.clone(),
    };
    Source {
        cloud: run.cloud,
        prefix: &run.src_prefix,
        name: &run.name,
        root: &root,
    }
    .delete(rec, place)
}

/// The place a log's header names as its chain's root, or the log's own
/// place when it names none (a session never replaced).
fn root_of(log: &[u8], prefix: &str, name: &str) -> SessionPlace {
    let header = header_of(log).unwrap_or(Value::Null);
    match (
        header["root"]["prefix"].as_str(),
        header["root"]["name"].as_str(),
    ) {
        (Some(p), Some(n)) => SessionPlace {
            prefix: p.to_string(),
            name: n.to_string(),
        },
        _ => SessionPlace {
            prefix: prefix.to_string(),
            name: name.to_string(),
        },
    }
}

/// What a prune or a cleanup may remove of the attempts recorded beside a
/// source (DESIGN-session-replace.md, Decision 3's deletion rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptRule {
    /// The rule's two cases only: a cut strictly behind the last seq of the
    /// source's unsealed log, or an attempt whose own run released.
    Rule,
    /// The source itself is going. Once its log is gone no attempt on it
    /// can seal, so every unsealed one goes too.
    SourceGoing,
}

/// What [`sweep_attempts`] did with the records beside a source.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AttemptSweep {
    /// Each record left in the bucket, by key, with why. The source's own
    /// delete leaves them where they are.
    pub left: Vec<(String, String)>,
    /// Set when an attempt on the source may still seal, or the source's
    /// successor is still pending: the source has to stay as it is.
    pub holds_source: bool,
}

/// Apply the deletion rule to the attempt records `keys` shows beside the
/// source `name` at `prefix`, given the source's log as just read. The
/// sealed seal's own attempt loses only its claim and record, and only once
/// its successor is released; every other attempt on a sealed source can
/// never seal and goes. On an unsealed log an attempt goes when its cut is
/// behind the last seq, or, under [`AttemptRule::SourceGoing`], always.
///
/// A record is read only when its key is `<uuid>.json` in the record area
/// and its body names that id and this source; anything else is left, and
/// nothing it names is touched. Each removal goes as [`Source::remove`]
/// says.
pub(crate) fn sweep_attempts(
    cloud: &CloudBackend,
    prefix: &str,
    name: &str,
    keys: &[&str],
    log: &[u8],
    rule: AttemptRule,
) -> AttemptSweep {
    let root = root_of(log, prefix, name);
    let at = Source {
        cloud,
        prefix,
        name,
        root: &root,
    };
    let area = format!("{}{RECORD_AREA}", at.src());
    let text = String::from_utf8_lossy(log);
    let seal = crate::engine::persistence::superseded_by_in_log(&text)
        .filter(SupersedeFence::is_replace_seal);
    let last_seq = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<Value>(l).ok()?["seq"].as_u64())
        .max()
        .unwrap_or(0);
    let mut out = AttemptSweep::default();
    let records = keys.iter().filter(|k| k.starts_with(&area));
    // A seal whose successor isn't released is a pending pair: every record
    // beside it stays, read or not, until the replace run again releases it.
    if let Some(f) = &seal {
        let pending = match f.attempt.as_deref().map(|sid| released(cloud, f, sid)) {
            Some(Ok(true)) => None,
            Some(Ok(false)) => Some(
                "a replace sealed the session and its successor isn't released yet".to_string(),
            ),
            Some(Err(e)) => Some(format!(
                "the successor a replace sealed the session for can't be read: {e:#}"
            )),
            None => None,
        };
        if let Some(why) = pending {
            out.left = records.map(|k| (k.to_string(), why.clone())).collect();
            out.holds_source = true;
            return out;
        }
    }
    for key in records {
        let mut leave = |why: String, holds: bool| {
            out.left.push((key.to_string(), why));
            out.holds_source |= holds;
        };
        let sid = key[area.len()..].strip_suffix(".json").unwrap_or_default();
        if !crate::session::continues_bucket::is_session_id(sid) {
            leave("it isn't named as an attempt record".to_string(), false);
            continue;
        }
        let rec = match cloud.replace_get(key) {
            Ok(Some(bytes)) => serde_json::from_slice::<Record>(&bytes).ok(),
            Ok(None) => continue,
            Err(e) => {
                leave(format!("it can't be read: {e:#}"), true);
                continue;
            }
        };
        let Some(rec) =
            rec.filter(|r| r.sid == sid && r.source == name && r.source_prefix == prefix)
        else {
            leave(
                "it doesn't read as an attempt on this session".to_string(),
                false,
            );
            continue;
        };
        if let Some(f) = &seal {
            if f.attempt.as_deref() == Some(sid) {
                // The seal's own attempt, released above: its place holds the
                // live successor, so only the claim and the record go.
                if !at.place_derived(&rec) {
                    leave(
                        "its place isn't one this replace would choose".to_string(),
                        false,
                    );
                } else {
                    if let Err(e) = at.delete(&rec, false) {
                        leave(format!("it couldn't be deleted: {e:#}"), false);
                    }
                }
                continue;
            }
        } else if rec.through_seq >= last_seq && rule == AttemptRule::Rule {
            leave(
                format!(
                    "its cut is the session's last event, so it may still seal into '{}'",
                    rec.target
                ),
                true,
            );
            continue;
        }
        if let Err(why) = at.remove(&rec) {
            leave(why, false);
        }
    }
    out
}

/// A place a live session absorbed through a replace, old enough for prune
/// to cut to its tombstone ([`absorbed_places`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsorbedPlace {
    /// The live session whose header names the place.
    pub session: String,
    /// The id of the session sealed there.
    pub session_id: String,
    pub prefix: String,
    pub name: String,
    /// The id the seal there must name: the next session in the chain.
    pub successor_id: String,
    /// The prefix of the chain's root, as the live session's header names
    /// it.
    pub root: String,
    /// When the session there was cut, which is when its successor took
    /// over its name.
    pub until: String,
}

impl AbsorbedPlace {
    /// `<prefix>/<name>`, how the place is named in output and in a plan.
    pub fn at(&self) -> String {
        format!("{}/{}", self.prefix, self.name)
    }
}

/// What prune did at one [`AbsorbedPlace`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceStripped {
    pub session: String,
    pub session_id: String,
    pub place: String,
    /// `stripped`, `tombstone` (nothing left to remove), `skipped` or
    /// `failed`.
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The places the session `session`, whose log is at `log`, absorbed
/// through a replace in this backend's bucket and whose cut is more than
/// `keep` before `now`. Reads the local header only, so it makes no
/// request. A session still pending names none: its places stay while it
/// is being built. Each entry's successor is the next replaced entry, or
/// the session itself for the last.
pub fn absorbed_places(
    cloud: &CloudBackend,
    session: &str,
    log: &Path,
    keep: std::time::Duration,
    now: std::time::SystemTime,
) -> Vec<AbsorbedPlace> {
    use std::io::BufRead as _;
    let Ok(file) = std::fs::File::open(log) else {
        return Vec::new();
    };
    let mut line = String::new();
    if std::io::BufReader::new(file).read_line(&mut line).is_err() {
        return Vec::new();
    }
    let Ok(header) = serde_json::from_str::<Value>(&line) else {
        return Vec::new();
    };
    if header["schema_version"].as_u64() == Some(PENDING_SCHEMA_VERSION as u64) {
        return Vec::new();
    }
    let Some(own_id) = header["session_id"].as_str() else {
        return Vec::new();
    };
    let replaced: Vec<AbsorbedSession> = header["absorbed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| serde_json::from_value::<AbsorbedSession>(e.clone()).ok())
        .filter(|e| e.kind == crate::engine::types::ABSORBED_KIND_REPLACED)
        .collect();
    let bucket = cloud.replace_store_at("").and_then(|s| s.bucket);
    let root = header["root"]["prefix"].as_str().unwrap_or_default();
    let mut out = Vec::new();
    for (i, entry) in replaced.iter().enumerate() {
        let successor_id = replaced
            .get(i + 1)
            .map_or(own_id, |next| next.session_id.as_str());
        let Some(store) = &entry.store else { continue };
        let Some(prefix) = &store.prefix else {
            continue;
        };
        if store.kind != "cloud" || (store.bucket.is_some() && store.bucket != bucket) {
            continue;
        }
        let old_enough = crate::engine::wake::parse_rfc3339_millis(&entry.until)
            .is_some_and(|cut| now.duration_since(cut).is_ok_and(|age| age > keep));
        if !old_enough {
            continue;
        }
        out.push(AbsorbedPlace {
            session: session.to_string(),
            session_id: entry.session_id.clone(),
            prefix: prefix.clone(),
            name: entry.name.clone(),
            successor_id: successor_id.to_string(),
            root: root.to_string(),
            until: entry.until.clone(),
        });
    }
    out
}

/// Cut the place `p` to its tombstone: every object but the sealed log,
/// `ctx/koto/packs/replaced`, a migration marker and the back-references
/// beside it, with the attempt records there handled by the deletion rule.
///
/// The place is touched only when its prefix is the one made from the
/// sealed session's id, the chain's root prefix or this directory's
/// workspace prefix, and its log carries that id and a replace seal naming
/// `p`'s successor. A place already cut costs the one listing.
pub fn strip_absorbed(cloud: &CloudBackend, p: &AbsorbedPlace) -> PlaceStripped {
    let done = |outcome: &'static str, reason: Option<String>| PlaceStripped {
        session: p.session.clone(),
        session_id: p.session_id.clone(),
        place: p.at(),
        outcome,
        reason,
    };
    if p.prefix != synthetic_prefix(&p.session_id)
        && p.prefix != p.root
        && p.prefix != cloud.replace_own_prefix()
    {
        return done(
            "skipped",
            Some(format!(
                "the prefix {} isn't one a replace of '{}' would use, so nothing there was touched",
                p.prefix, p.name
            )),
        );
    }
    if crate::session::validate::validate_session_id(&p.name).is_err() {
        return done(
            "skipped",
            Some(format!("'{}' isn't a session name", p.name)),
        );
    }
    let at = format!("{}/{}/", p.prefix, p.name);
    let state = format!("{at}{}", state_file_name(&p.name));
    let listed: Vec<String> = match cloud.replace_list(&at) {
        Ok(listed) => listed.into_iter().map(|o| o.key).collect(),
        Err(e) => return done("failed", Some(format!("{e:#}"))),
    };
    let records = format!("{at}{RECORD_AREA}");
    let has_records = listed.iter().any(|k| k.starts_with(&records));
    let mut bulk: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|k| !crate::session::cloud::kept_on_delete(&at, &state, true, k))
        .collect();
    if bulk.is_empty() && !has_records {
        return done("tombstone", None);
    }
    let log = match cloud.replace_get(&state) {
        Ok(Some(log)) => log,
        Ok(None) => return done("skipped", Some("the place holds no log".to_string())),
        Err(e) => return done("failed", Some(format!("{e:#}"))),
    };
    let carries_id = header_of(&log).is_some_and(|h| h["session_id"] == p.session_id.as_str());
    let seal = crate::engine::persistence::superseded_by_in_log(&String::from_utf8_lossy(&log))
        .filter(|f| f.is_replace_seal() && f.by_session_id == p.successor_id);
    if !carries_id || seal.is_none() {
        return done(
            "skipped",
            Some(format!(
                "its log isn't session {} sealed by a replace into session {}, so nothing \
                 there was touched",
                p.session_id, p.successor_id
            )),
        );
    }
    if has_records {
        let keys: Vec<&str> = listed.iter().map(String::as_str).collect();
        let swept = sweep_attempts(cloud, &p.prefix, &p.name, &keys, &log, AttemptRule::Rule);
        if swept.holds_source {
            return done(
                "skipped",
                Some("a replace that takes it in hasn't finished".to_string()),
            );
        }
    }
    bulk.sort_unstable();
    for key in bulk {
        if let Err(e) = cloud.replace_delete(key) {
            return done("failed", Some(format!("deleting {key}: {e:#}")));
        }
    }
    done("stripped", None)
}

/// Whether the successor the replace seal `f` names, at its place, is
/// released with the id `sid`.
fn released(cloud: &CloudBackend, f: &SupersedeFence, sid: &str) -> anyhow::Result<bool> {
    let Some(place) = &f.place else {
        return Ok(false);
    };
    let key = format!(
        "{}/{}/{}",
        place.prefix,
        place.name,
        state_file_name(&place.name)
    );
    Ok(cloud.replace_get(&key)?.is_some_and(|log| {
        header_of(&log).is_some_and(|h| {
            h["session_id"] == sid
                && h["schema_version"].as_u64() != Some(PENDING_SCHEMA_VERSION as u64)
        })
    }))
}

fn header_of(log: &[u8]) -> Option<Value> {
    let end = log.iter().position(|b| *b == b'\n').unwrap_or(log.len());
    serde_json::from_slice(&log[..end]).ok()
}

/// Steps 5 to 8: read the parts, build and check the successor in staging,
/// place it, read the marker and the floor, and seal. An error says
/// whether the attempt is kept for a re-run (`true`) or is dead.
#[allow(clippy::too_many_arguments)]
fn place_and_seal(
    run: &Run<'_>,
    rec: &mut Record,
    cut: &Cut,
    listing: &[crate::session::cloud::ListedObject],
    pulled: &crate::session::cloud::PulledState,
    opts: &CloudOptions,
    ctx: &Context<'_>,
    gone: &Gone,
    staging: &Path,
) -> Result<Sealed, Failed> {
    let cloud = run.cloud;
    let keep = |e: ReplaceError| Box::new((e, true));
    let dead = |e: ReplaceError| Box::new((e, false));

    // The source's parts, from the bucket, into a scratch copy of N.
    let source_dir = staging.join(".source");
    let src = run.src();
    let unusable = |e: object_names::UnusableObjectName| unreadable(e.to_string()).stage("copying");
    let source_ctx = source_dir.join("ctx");
    let keys: Vec<(String, PathBuf)> = package::fold_keys(&cut.events)
        .into_keys()
        .filter(|key| {
            package::carries_key(key) || *key == crate::session::import_links::IMPORTED_FROM_KEY
        })
        .map(|key| {
            let path = object_names::context_path(&run.name, &source_ctx, &key)?;
            Ok((key, path))
        })
        .collect::<Result<_, _>>()
        .map_err(|e| dead(unusable(e)))?;
    let mut records: Vec<(&str, &str, PathBuf)> = Vec::new();
    for area in package::DECISION_AREAS {
        let under = format!("{src}ctx/{area}/");
        for o in listing.iter().filter(|o| o.key.starts_with(&under)) {
            let rel = &o.key[src.len()..];
            let path = object_names::object_path(&run.name, &source_dir, rel)
                .map_err(|e| dead(unusable(e)))?;
            records.push((&o.key, rel, path));
        }
    }
    write(
        &source_dir.join(state_file_name(&run.name)),
        pulled.bytes(),
        "copying",
    )
    .map_err(dead)?;
    for (key, path) in keys {
        let object = format!("{src}ctx/{key}");
        match cloud.replace_get(&object) {
            Ok(Some(bytes)) => write(&path, &bytes, "copying").map_err(dead)?,
            Ok(None) if !package::carries_key(&key) => {}
            Ok(None) => {
                return Err(dead(
                    unreadable(format!(
                        "key '{key}' is in the log but the bucket holds no object for it; \
                         nothing was sealed. Add the value again with `koto context add` and \
                         run the replace again"
                    ))
                    .stage("copying"),
                ))
            }
            Err(e) => {
                return Err(dead(
                    unread(
                        &e,
                        format!("key '{key}' can't be read from the bucket: {e:#}"),
                    )
                    .stage("copying"),
                ))
            }
        }
    }
    for (key, rel, path) in records {
        let bytes = cloud
            .replace_get(key)
            .map_err(|e| {
                dead(
                    unread(&e, format!("{rel} can't be read from the bucket: {e:#}"))
                        .stage("copying"),
                )
            })?
            .ok_or_else(|| {
                dead(
                    unreadable(format!("{rel} left the bucket while it was being read"))
                        .stage("copying"),
                )
            })?;
        write(&path, &bytes, "copying").map_err(dead)?;
    }
    let manifest = match cloud.replace_get(&format!("{src}ctx/manifest.json")) {
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Ok(None) => Default::default(),
        Err(e) => {
            return Err(dead(
                unread(
                    &e,
                    format!(
                        "'{}''s manifest can't be read from the bucket: {e:#}",
                        run.name
                    ),
                )
                .stage("copying"),
            ))
        }
    };
    let template = template_for(run, cut, opts).map_err(dead)?;
    let others = aimed_copies(run, cut, staging).map_err(|e| dead(unusable(e)))?;

    let attempt = Attempt {
        source: run.name.clone(),
        target: rec.target.clone(),
        sid: rec.sid.clone(),
        source_id: rec.source_id.clone(),
        restart: rec.restart,
    };
    let from = BuildFrom {
        source_dir: source_dir.clone(),
        others,
        template: Some(template),
        manifest,
        source_store: cloud.replace_store_at(&run.src_prefix),
        store: cloud.replace_store_at(&rec.place.prefix),
        place: rec.place.clone(),
        root: json!({"prefix": run.src_prefix, "name": run.name}),
        copy_fault: false,
        children_gone: rec.children_gone.clone(),
    };
    let built = build(run.req, cut, &attempt, staging, ctx, &from).map_err(dead)?;
    let _ = std::fs::remove_dir_all(&source_dir);
    let _ = std::fs::remove_dir_all(staging.join(".others"));

    // ---- placing ----
    let succ = staging.join(&rec.target);
    let place = rec.place_prefix();
    cloud
        .replace_index(&rec.place.name, &rec.place.prefix)
        .map_err(|e| {
            keep(bucket_failed(
                "copying",
                false,
                "the bucket refused the name index entry for the successor's place",
                format!("{e:#}"),
            ))
        })?;
    pause("placing");
    // The log first, create-only: from here the place is this attempt's, and
    // a session that got there before it keeps everything it has.
    let log_rel = state_file_name(&rec.target);
    let log_key = format!("{place}{log_rel}");
    let log_bytes = place_log(cloud, rec, &log_key, &built)?;
    write(&succ.join(&log_rel), &log_bytes, "copying").map_err(keep)?;
    let there: BTreeMap<String, u64> = cloud
        .replace_list(&place)
        .map_err(|e| {
            keep(unread(
                &e,
                format!("the successor's place can't be listed: {e:#}"),
            ))
        })?
        .into_iter()
        .map(|o| (o.key, o.size))
        .collect();
    // Files beside the log, before this attempt has put any there, are a
    // session's whose own log hasn't landed. The place goes back to it: only
    // the log is this attempt's.
    if !rec.owns_place() {
        let beside = there.keys().map(String::as_str).filter(|k| *k != log_key);
        if let Some(mut refusal) = held_by_another(&rec.place, beside) {
            return match cloud.replace_delete(&log_key) {
                Ok(()) => Err(dead(refusal)),
                Err(e) => {
                    refusal.message = format!(
                        "{}. This replace's own log is still there, because deleting it failed \
                         ({e:#}); run the same replace again to delete it",
                        refusal.message
                    );
                    Err(keep(refusal))
                }
            };
        }
        note_place_clean(run, rec)?;
    }
    let mut rels = Vec::new();
    list_rel(&succ, &succ, &mut rels);
    rels.retain(|r| r != &log_rel);
    rels.sort();
    let half = rels.len() / 2;
    // Parts this run didn't write: a line about one claims nothing.
    let mut unwritten = BTreeSet::new();
    for (i, rel) in rels.iter().enumerate() {
        if i == half {
            fault("during-copy");
        }
        let path = succ.join(rel);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let key = format!("{place}{rel}");
        if there.get(&key) == Some(&size) {
            unwritten.insert(rel.as_str());
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            keep(io_failed(
                "copying",
                false,
                "a staged part can't be read",
                e,
            ))
        })?;
        cloud.replace_put(&key, &bytes).map_err(|e| {
            keep(bucket_failed(
                "copying",
                false,
                &format!("{rel} can't be placed"),
                format!("{e:#}"),
            ))
        })?;
    }
    if rels.is_empty() {
        fault("during-copy");
    }
    // The compiled template the successor runs under, beside its log as
    // every cloud session keeps it.
    let template_key = format!("{place}{}", crate::session::cloud::TEMPLATE_OBJECT);
    if !there.contains_key(&template_key) {
        // The successor's template is placed only when its bytes hash to the
        // log's `template_hash` and parse as a compiled template, from the
        // recorded path or this host's cache. Both checks are needed because
        // the log supplies the path and the hash together. A recorded file
        // that is present but doesn't match the record is reported and
        // skipped; one that is simply absent is not. With no usable copy
        // nothing is placed here.
        let usable = header_of(&log_bytes)
            .and_then(|h| h["template_hash"].as_str().map(str::to_string))
            .and_then(|hash| {
                let from_path = template_path_of(&log_bytes).and_then(|path| {
                    let bytes = std::fs::read(path).ok()?;
                    match crate::session::cloud::template_bytes_usable(&bytes, &hash) {
                        Ok(()) => Some(bytes),
                        Err(why) => {
                            eprintln!(
                                "koto session replace: session '{}': the compiled template \
                                 named in its log can't be placed because {why}; this host's \
                                 cached template is used if it has one. Check who can write to \
                                 the store",
                                run.name
                            );
                            None
                        }
                    }
                });
                from_path.or_else(|| {
                    std::fs::read(crate::cache::cache_dir().join(format!("{hash}.json")))
                        .ok()
                        .filter(|b| crate::session::cloud::template_bytes_usable(b, &hash).is_ok())
                })
            });
        if let Some(bytes) = usable {
            cloud.replace_put(&template_key, &bytes).map_err(|e| {
                keep(bucket_failed(
                    "copying",
                    false,
                    "the template can't be placed",
                    format!("{e:#}"),
                ))
            })?;
        }
    }
    fault("after-pending");

    // ---- the last reads, then the seal ----
    progress("sealing");
    let marker = format!("{}{}", run.src(), crate::session::cloud::MIGRATED_MARKER);
    match cloud.replace_listed(&marker) {
        Ok(false) => {}
        Ok(true) => {
            return Err(dead(migrated(format!(
                "'{}' was moved to another workspace by an import while it was being copied; \
                 nothing was sealed",
                run.name
            ))))
        }
        Err(e) => {
            return Err(keep(unread(
                &e,
                format!(
                    "whether an import moved '{}' can't be read: {e:#}; nothing was sealed",
                    run.name
                ),
            )))
        }
    }
    let required = super::required_floor();
    match cloud.replace_floor(&required) {
        Ok(FloorEffect::InEffect { .. }) => {}
        Ok(FloorEffect::Pending { floor, wait, .. }) => {
            return Err(keep(floor_unmet(
                run,
                format!(
                    "the bucket's version floor {floor} isn't in effect yet (in {} seconds)",
                    wait.as_secs()
                ),
            )))
        }
        Err(unmet) => {
            let why = match unmet {
                FloorUnmet::Missing => "the bucket has no version floor".to_string(),
                FloorUnmet::TooLow { floor, required } => {
                    format!("the bucket's version floor {floor} is below {required}")
                }
                FloorUnmet::Unreadable { key } => {
                    format!("the bucket's version floor {key} can't be read")
                }
                FloorUnmet::NoAnswer(e) => {
                    format!("the bucket's version floor can't be read: {e:#}")
                }
            };
            return Err(keep(floor_unmet(run, why)));
        }
    }

    pause("seal");
    still_gone(run, gone)?;
    let replaceable = replaceable_here(run, &rec.target, None, &cut.header);
    refuse_taken_here(run, &rec.target, &replaceable).map_err(|e| dead(e.stage("sealing")))?;
    still_uncopied(run)?;
    let mut sealed = pulled.bytes().to_vec();
    if !sealed.ends_with(b"\n") {
        sealed.push(b'\n');
    }
    let payload = built.fence.to_payload();
    let event = Event {
        seq: pulled.last_seq() + 1,
        timestamp: built.fence.at.clone(),
        event_type: payload.type_name().to_string(),
        payload,
        idempotency_hash: None,
    };
    let line = serde_json::to_string(&event).map_err(|e| {
        keep(ReplaceError::failed(
            "sealing",
            false,
            format!("the seal doesn't serialize: {e}"),
        ))
    })?;
    sealed.extend_from_slice(line.as_bytes());
    sealed.push(b'\n');
    let known = |notes: Vec<Note>| -> Vec<Note> {
        let known = notes.into_iter();
        known
            .map(|n| n.unless(|rel| unwritten.contains(rel)))
            .collect()
    };
    let Notes { earlier, present } = built.notes;
    let (earlier, notes) = (known(earlier), known(present));
    let say_notes = || {
        for note in &earlier {
            note.say_in_bucket(place.trim_end_matches('/'));
        }
    };
    let failed = match cloud.replace_put_if(&run.src_log_key(), &sealed, Some(pulled.etag())) {
        PutIf::Done(etag) => {
            say_notes();
            cloud.replace_adopt_sealed(&run.name, &run.src_prefix, &sealed, etag.as_deref());
            return Ok(Sealed::Ours {
                etag,
                template: built.template,
                notes,
            });
        }
        PutIf::Unsupported => return Err(keep(unsupported_conditional().stage("sealing"))),
        PutIf::Refused => None,
        PutIf::Failed(e) => Some(e),
    };
    // Refused, or no answer: what the bucket holds now says which. A
    // failed PUT whose write landed (its answer lost) shows this run's own
    // fence, and the run goes on from it.
    let now = cloud
        .pull_for_fence(&run.src_prefix, &run.name)
        .map_err(|e| {
            keep(unread(
                &e,
                format!(
                    "'{}''s log can't be read again after its seal got no clear answer: {e:#}",
                    run.name
                ),
            ))
        })?;
    let fence = now.as_ref().and_then(|p| superseded_by(&p.events));
    match (fence, failed) {
        (Some(f), _) if f.attempt.as_deref() == Some(rec.sid.as_str()) => {
            say_notes();
            let now = now.expect("a fence was read from it");
            cloud.replace_adopt_sealed(&run.name, &run.src_prefix, now.bytes(), Some(now.etag()));
            Ok(Sealed::Ours {
                etag: Some(now.etag().to_string()),
                template: built.template,
                notes,
            })
        }
        (Some(f), _) if f.is_replace_seal() => {
            if f.package == built.fence.package && f.by == rec.target {
                Ok(Sealed::Winner(Box::new(f)))
            } else {
                Err(dead(sealed_refusal(&run.name, &f)))
            }
        }
        (Some(f), _) => Err(dead(sealed_refusal(&run.name, &f))),
        (None, Some(e)) => Err(keep(
            bucket_failed("sealing", false, "the seal's conditional PUT failed", e).run_again(),
        )),
        (None, None) => Err(dead(
            busy(format!(
                "'{}' moved on while it was being copied (its log changed in the bucket \
                     after the cut); nothing was sealed. Run the replace again",
                run.name
            ))
            .stage("sealing"),
        )),
    }
}

/// Read the children the caller said have stopped once more, so one that
/// uploaded its log since the check refuses. An upload another host still
/// owes can't be seen, so this narrows the window and doesn't close it.
fn still_gone(run: &Run<'_>, gone: &Gone) -> Result<(), Box<(ReplaceError, bool)>> {
    let Some((name, found)) = gone.back(run.cloud) else {
        return Ok(());
    };
    if let Found::Unreadable(e) = found {
        let mut refusal = unreadable(format!(
            "'{name}', which --child-gone names, can't be read from the bucket again, so \
             whether it's still missing isn't known: {}; nothing was sealed",
            e.why
        ))
        .stage("sealing");
        refusal.network = e.network;
        return Err(Box::new((refusal, true)));
    }
    let mut refusal = ReplaceError::new(
        ReplaceErrorCode::ChildNotMissing,
        format!(
            "'{name}', which --child-gone names, reached the bucket while '{}' was being \
             copied; nothing was sealed",
            run.name
        ),
    )
    .stage("sealing");
    refusal.listed = vec![refused_name(&name, Some(&found))];
    Err(Box::new((refusal, false)))
}

/// List the areas a replace doesn't carry once more, so a decision copy
/// that landed since the check refuses. The attempt is dropped then, since a
/// copy doesn't go away by waiting, and kept when the listing failed.
fn still_uncopied(run: &Run<'_>) -> Result<(), Box<(ReplaceError, bool)>> {
    match package::uncarried_in_bucket(run.cloud, &run.src_prefix, &run.name, "sealed") {
        Ok(ties) if ties.is_empty() => Ok(()),
        Ok(ties) => Err(Box::new((
            package::not_alone(&run.name, ties, "sealed").stage("sealing"),
            false,
        ))),
        Err(e) => Err(Box::new((e.stage("sealing"), true))),
    }
}

fn floor_unmet(run: &Run<'_>, why: String) -> ReplaceError {
    ReplaceError::new(
        ReplaceErrorCode::FloorUnmet,
        format!(
            "{why}; a replace seals only once every writer to the bucket reads a replace, so \
             '{}' was not sealed. Raise the floor with `koto session floor raise` and run the \
             replace again once it is in effect",
            run.name
        ),
    )
    .stage("sealing")
    .run_again()
}

/// The path the first `workflow_initialized` of a log names, when it is one
/// koto reads a template from
/// ([`crate::engine::persistence::usable_template_path`]).
fn template_path_of(log: &[u8]) -> Option<PathBuf> {
    let text = String::from_utf8_lossy(log);
    for line in text.lines().skip(1) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if v["type"] == "workflow_initialized" {
                if let Some(p) = v["payload"]["template_path"].as_str() {
                    return crate::engine::persistence::usable_template_path(p).map(PathBuf::from);
                }
            }
        }
    }
    None
}

/// The compiled template the source runs under, checked against its
/// `template_hash`: from this machine's cache, or under `--trust-template`
/// from the source's `template.json` in the bucket, which is then cached
/// here so the successor runs.
fn template_for(
    run: &Run<'_>,
    cut: &Cut,
    opts: &CloudOptions,
) -> Result<(PathBuf, Vec<u8>), ReplaceError> {
    let hash = cut.typed.template_hash.clone();
    let cached = crate::cache::cache_dir().join(format!("{hash}.json"));
    let matches = |b: &[u8]| crate::session::sync_stamp::sha256_hex(b) == hash;
    if opts.trust_template {
        let key = format!("{}{}", run.src(), crate::session::cloud::TEMPLATE_OBJECT);
        let bytes = run
            .cloud
            .replace_get(&key)
            .map_err(|e| unread(&e, format!("{key} can't be read: {e:#}")).stage("copying"))?
            .ok_or_else(|| {
                unreadable(format!(
                    "the source has no compiled template in the bucket at {key}"
                ))
                .stage("copying")
            })?;
        if !matches(&bytes) {
            return Err(unreadable(format!(
                "the bucket's compiled template at {key} doesn't hash to the session's \
                 template_hash {hash}"
            ))
            .stage("copying"));
        }
        write(&cached, &bytes, "copying")?;
        return Ok((cached, bytes));
    }
    if let Ok(bytes) = std::fs::read(&cached) {
        if matches(&bytes) {
            return Ok((cached, bytes));
        }
    }
    package::checked_template(cut).map_err(|mut e| {
        // The cache is asked first, by hash, so compiling the same template
        // helps whatever was wrong with the recorded one.
        if !e.message.contains("koto template compile") {
            e.message.push_str(
                ". If this machine never compiled the template, `koto template compile` on the \
                 one you started the session from puts it in the cache",
            );
        }
        e.message.push_str(
            ". --trust-template takes it from the bucket, if you trust everyone who can write \
             there",
        );
        e
    })
}

/// Copies of the entries other sessions recorded aimed at any of the
/// source's ids, found through the bucket's index of aimed records
/// (one listing per id) and pulled into scratch directories shaped as
/// sessions, for the build to gather. Best effort: a holder that can't be
/// read adds nothing. A name that can't be a file name is an error, met
/// before any of them is written.
fn aimed_copies(
    run: &Run<'_>,
    cut: &Cut,
    staging: &Path,
) -> Result<Vec<Recorder>, object_names::UnusableObjectName> {
    let mut ids = vec![cut.session_id().to_string()];
    if let Some(a) = cut.header["absorbed"].as_array() {
        ids.extend(
            a.iter()
                .filter_map(|e| e["session_id"].as_str().map(str::to_string)),
        );
    }
    for id in &ids {
        object_names::context_path(&run.name, Path::new(""), &format!("koto/aimed/{id}"))?;
    }
    let mut placed = Vec::new();
    for id in &ids {
        for holder in aimed_records(run, id) {
            // Where the successor keeps them, which the build writes.
            object_names::context_path(
                &run.name,
                Path::new(""),
                &format!("koto/copies/{}", holder.id),
            )?;
            let dir = staging.join(".others").join(placed.len().to_string());
            let files = holder
                .records
                .into_iter()
                .map(|(record, bytes)| {
                    let key = format!("koto/aimed/{id}/{record}");
                    let path = object_names::context_path(&run.name, &dir.join("ctx"), &key)?;
                    Ok((path, bytes))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let recorder = Recorder {
                dir,
                name: holder.name,
                id: holder.id,
                own: Some(holder.own),
                missed: holder
                    .missed
                    .into_iter()
                    .map(|at| (id.clone(), at))
                    .collect(),
            };
            placed.push((recorder, files));
        }
    }
    let mut out = Vec::new();
    for (recorder, files) in placed {
        let mut wrote = false;
        for (path, bytes) in files {
            wrote |= write(&path, &bytes, "copying").is_ok();
        }
        if wrote || !recorder.missed.is_empty() {
            out.push(recorder);
        }
    }
    Ok(out)
}

/// One decision record's id and bytes.
type AimedRecord = (String, Vec<u8>);

/// A session in the bucket holding records aimed at one of the source's
/// ids.
struct Holder {
    name: String,
    /// Its header's session id.
    id: String,
    own: OwnIds,
    records: Vec<AimedRecord>,
    /// The ones that couldn't be read, by path under its directory.
    missed: Vec<String>,
}

/// Each session the index names as holding records aimed at `id`, other
/// than the source.
fn aimed_records(run: &Run<'_>, id: &str) -> Vec<Holder> {
    let Ok(holders) = run.cloud.aimed_holders(id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (prefix, holder) in holders {
        if prefix == run.src_prefix && holder == run.name {
            continue;
        }
        let area = format!("{prefix}/{holder}/ctx/koto/aimed/{id}/");
        let Ok(listed) = run.cloud.replace_list(&area) else {
            continue;
        };
        if listed.is_empty() {
            continue;
        }
        let log_key = format!("{prefix}/{holder}/{}", state_file_name(&holder));
        let Some(log) = run.cloud.replace_get(&log_key).ok().flatten() else {
            continue;
        };
        let Some(recorder_id) =
            header_of(&log).and_then(|h| h["session_id"].as_str().map(str::to_string))
        else {
            continue;
        };
        let mut records = Vec::new();
        let own = copies::own_ids_of(&log);
        let mut missed = Vec::new();
        for o in &listed {
            let Some(record) = o.key.strip_prefix(&area) else {
                continue;
            };
            if record.is_empty() || record.contains('/') {
                continue;
            }
            match run.cloud.replace_get(&o.key) {
                Ok(Some(bytes)) => records.push((record.to_string(), bytes)),
                Ok(None) | Err(_) => missed.push(format!("ctx/koto/aimed/{id}/{record}")),
            }
        }
        out.push(Holder {
            name: holder,
            id: recorder_id,
            own,
            records,
            missed,
        });
    }
    out
}

/// Step 9: everything after the seal. Each step checks what is already
/// done, so a re-run after a kill anywhere here finishes the rest. `notes`
/// is what the build had to say of the records gone through again here.
fn finish(
    run: &Run<'_>,
    rec: &Record,
    sealed_etag: Option<&str>,
    staging: &Path,
    template: Option<&str>,
    mut notes: Vec<Note>,
) -> Result<ReplaceOutcome, ReplaceError> {
    let cloud = run.cloud;
    let sealed_err = |e: ReplaceError| e.sealed().run_again();
    // A run stopped after this host took the successor and before its record
    // went had done everything up to and including the release. Fetching the
    // successor again would drop what this host has written to it since,
    // uploads it still owes among them, so only the claim and record go.
    if adopted_here(run, rec) {
        return Ok(released_here(run, rec, staging, template));
    }
    let src = run.src();
    let place = rec.place_prefix();

    // The packs marker: decision verbs meet it through listings they
    // already make.
    match cloud.replace_put_if(&format!("{src}{}", marker_rel()), b"{}", None) {
        PutIf::Done(_) | PutIf::Refused => {}
        PutIf::Unsupported => return Err(sealed_err(unsupported_conditional().stage("sealing"))),
        PutIf::Failed(e) => {
            return Err(sealed_err(bucket_failed(
                "sealing",
                true,
                "the packs marker can't be written",
                e,
            )))
        }
    }
    fault("after-seal");

    // ---- late records ----
    progress("carrying");
    let succ = staging.join(&rec.target);
    let mut carried: Vec<(String, Vec<u8>)> = Vec::new();
    let there: std::collections::BTreeSet<String> = cloud
        .replace_list(&format!("{place}ctx/koto/"))
        .map_err(|e| {
            sealed_err(
                unread(
                    &e,
                    format!("the successor's decision areas can't be listed: {e:#}"),
                )
                .stage("carrying"),
            )
        })?
        .into_iter()
        .map(|o| o.key[place.len()..].to_string())
        .collect();
    let late = cloud
        .replace_list(&format!("{src}ctx/koto/"))
        .map_err(|e| {
            sealed_err(
                unread(
                    &e,
                    format!("'{}''s decision areas can't be listed: {e:#}", run.name),
                )
                .stage("carrying"),
            )
        })?;
    for o in late {
        let rel = o.key[src.len()..].to_string();
        let in_area = package::DECISION_AREAS
            .iter()
            .any(|a| rel.starts_with(&format!("ctx/{a}/")));
        if !in_area || rel == marker_rel() || there.contains(&rel) {
            continue;
        }
        // Its name is checked before it is asked for: no request is sent for
        // one that can't be an object's name, which would read as a failure.
        object_names::object_path(&run.name, &succ, &rel)
            .map_err(|e| sealed_err(unreadable(e.to_string()).stage("carrying")))?;
        // A record left behind would be lost without a word, since nothing
        // reads the source's areas for the successor. The attempt stays,
        // so the next run lists and carries again.
        let bytes = cloud
            .replace_get(&o.key)
            .map_err(|e| unread(&e, format!("'{}''s {rel} can't be read: {e:#}", run.name)))
            .and_then(|b| {
                b.ok_or_else(|| {
                    unreadable(format!("'{}''s {rel} was listed and is gone", run.name))
                })
            })
            .map_err(|e| sealed_err(e.stage("carrying")))?;
        carried.push((rel, bytes));
    }
    let aimed = aimed_records(run, &rec.source_id);
    let held = if aimed.is_empty() {
        Vec::new()
    } else {
        let log_rel = state_file_name(&rec.target);
        let log = std::fs::read(succ.join(&log_rel)).ok().or_else(|| {
            cloud
                .replace_get(&format!("{place}{log_rel}"))
                .ok()
                .flatten()
        });
        copies::held_ids(&log.unwrap_or_default())
    };
    for holder in aimed {
        for at in &holder.missed {
            copies::looked_at(&mut notes, &holder.name, at);
            notes.push(Note::unchecked(&holder.name, at));
        }
        for (record, bytes) in holder.records {
            let at = copies::place(
                &holder.id,
                &holder.own,
                &rec.source_id,
                &record,
                &bytes,
                &held,
            );
            // What the successor holds at a path: what this step is about to
            // write there, else the bucket's object. One that can't be
            // read stops the step, since writing over it could lose it.
            let held_at = |rel: &str| -> Result<Option<Vec<u8>>, ReplaceError> {
                if let Some((_, b)) = carried.iter().rev().find(|(r, _)| r == rel) {
                    return Ok(Some(b.clone()));
                }
                if !there.contains(rel) {
                    return Ok(None);
                }
                cloud
                    .replace_get(&format!("{place}{rel}"))
                    .map_err(|e| unread(&e, format!("the successor's {rel} can't be read: {e:#}")))
            };
            let from = format!("ctx/koto/aimed/{}/{record}", rec.source_id);
            let (filed, note) = copies::file(&holder.name, &from, &at, &bytes, &held, held_at)
                .map_err(|e| sealed_err(e.stage("carrying")))?;
            copies::looked_at(&mut notes, &holder.name, &from);
            copies::moved(&mut notes, &at.rel(), &filed);
            notes.extend(note);
            match filed {
                Filed::Held => {}
                Filed::At(rel) => carried.push((rel, bytes)),
                Filed::Swap(to) => {
                    if let Some(old) =
                        held_at(&at.rel()).map_err(|e| sealed_err(e.stage("carrying")))?
                    {
                        carried.push((to, old));
                    }
                    carried.push((at.rel(), bytes));
                }
            }
        }
    }
    let mut placed = Vec::with_capacity(carried.len());
    for (rel, bytes) in carried {
        let path = object_names::object_path(&run.name, &succ, &rel)
            .map_err(|e| sealed_err(unreadable(e.to_string()).stage("carrying")))?;
        placed.push((rel, path, bytes));
    }
    for (rel, path, bytes) in &placed {
        cloud
            .replace_put(&format!("{place}{rel}"), bytes)
            .map_err(|e| {
                sealed_err(bucket_failed(
                    "carrying",
                    true,
                    &format!("{rel} can't be carried"),
                    format!("{e:#}"),
                ))
            })?;
        if succ.is_dir() {
            let _ = write(path, bytes, "carrying");
        }
    }
    for note in notes {
        note.say_in_bucket(place.trim_end_matches('/'));
    }
    fault("after-carry");

    // ---- an import that landed after the seal ----
    let marker = format!("{src}{}", crate::session::cloud::MIGRATED_MARKER);
    match cloud.replace_listed(&marker) {
        Ok(false) => {}
        Ok(true) => return Err(revoke(run, rec, sealed_etag)),
        Err(e) => {
            return Err(sealed_err(unread(
                &e,
                format!(
                    "whether an import moved '{}' after the seal can't be read: {e:#}",
                    run.name
                ),
            )))
        }
    }

    // ---- this host's name, then the release ----
    progress("releasing");
    let log_rel = state_file_name(&rec.target);
    if !succ.join(&log_rel).is_file() {
        let _ = std::fs::remove_dir_all(&succ);
        download(cloud, &rec.target, &place, &succ).map_err(sealed_err)?;
    }
    let header = std::fs::read(succ.join(&log_rel))
        .ok()
        .and_then(|b| header_of(&b))
        .unwrap_or(Value::Null);
    let replaceable = replaceable_here(run, &rec.target, Some(&rec.sid), &header);
    if !cloud.replace_mirror_free(&rec.target, &replaceable) {
        return Err(taken_here_after_seal(run, rec));
    }
    let log_key = format!("{place}{log_rel}");
    forward(run, rec, &log_key).map_err(sealed_err)?;
    fault("after-forward");
    let (released, etag) = release(cloud, &log_key).map_err(sealed_err)?;

    // ---- this host's mirror ----
    write(&succ.join(&log_rel), &released, "releasing").map_err(sealed_err)?;
    let copy = serde_json::to_vec(rec).unwrap_or_default();
    write(&staging.join(RECORD_COPY), &copy, "releasing").map_err(sealed_err)?;
    pause("mirror");
    let adopted = cloud
        .replace_adopt_mirror(&rec.target, &succ, &released, etag.as_deref(), &replaceable)
        .map_err(|e| {
            sealed_err(io_failed(
                "releasing",
                true,
                "this host's copy can't be swapped",
                format!("{e:#}"),
            ))
        })?;
    if !adopted {
        return Err(taken_here_after_seal(run, rec));
    }
    fault("after-mirror");
    Ok(released_here(run, rec, staging, template))
}

/// Whether this host already holds `rec`'s successor, released, at its name:
/// what a run stopped after it swapped this host's copy leaves.
fn adopted_here(run: &Run<'_>, rec: &Record) -> bool {
    let log = run
        .cloud
        .replace_base()
        .join(&rec.target)
        .join(state_file_name(&rec.target));
    std::fs::read(log)
        .ok()
        .and_then(|b| header_of(&b))
        .is_some_and(|h| {
            h["session_id"] == rec.sid.as_str()
                && h["schema_version"].as_u64() != Some(PENDING_SCHEMA_VERSION as u64)
        })
}

/// The end of a replace whose successor is released and is this host's copy
/// of its name: the claim, the record and the staging directory go. The
/// staging directory holds the record's copy, which after a kept name is the
/// only way back to the record, so it goes only once the claim and the record
/// have; otherwise the next replace of the name finishes from it.
fn released_here(
    run: &Run<'_>,
    rec: &Record,
    staging: &Path,
    template: Option<&str>,
) -> ReplaceOutcome {
    let claim_gone = !rec.claim || run.cloud.replace_delete(&rec.claim_key()).is_ok();
    let record_gone = run.cloud.replace_delete(&run.record_key(&rec.sid)).is_ok();
    if claim_gone && record_gone {
        let _ = std::fs::remove_dir_all(staging);
    } else {
        eprintln!(
            "koto session replace: the attempt's record couldn't be deleted from the bucket; \
             run `{}` again to delete it",
            rerun(&run.name, &rec.target)
        );
    }

    eprintln!(
        "koto session replace: successor {} {} at {}/{}",
        rec.target, rec.sid, rec.place.prefix, rec.place.name
    );
    ReplaceOutcome {
        successor_name: rec.target.clone(),
        successor_id: rec.sid.clone(),
        place: rec.place_json(),
        source_name: run.name.clone(),
        source_id: rec.source_id.clone(),
        sealed_at: format!("{}/{}", run.src_prefix, run.name),
        restart: rec.restart,
        template: template.unwrap_or("unchanged").to_string(),
        resumed: false,
        swept: 0,
        winner: false,
        children_gone: rec.children_gone.clone(),
    }
}

/// An import committed between the seal and the release: withdraw the
/// seal with a `seal_revoked` line, PUT on the sealed log's ETag, delete
/// the successor, and refuse. The bytes at E are never put back: that
/// would bring ETag E back and let another attempt cut at E seal again.
fn revoke(run: &Run<'_>, rec: &Record, sealed_etag: Option<&str>) -> ReplaceError {
    let cloud = run.cloud;
    let refused = |extra: &str, deleted: bool| {
        let successor = if deleted {
            "the successor was deleted and the imported copy is the live one"
        } else {
            "the imported copy is the live one, and the successor couldn't all be deleted, so \
             run the same replace again to delete the rest"
        };
        migrated(format!(
            "an import moved '{}' to another workspace after this replace sealed it{extra}; \
             {successor}",
            run.name
        ))
    };
    let Ok(Some(now)) = cloud.pull_for_fence(&run.src_prefix, &run.name) else {
        return refused(
            ", and the seal couldn't be withdrawn because the log can't be read",
            false,
        );
    };
    let ours =
        superseded_by(&now.events).is_some_and(|f| f.attempt.as_deref() == Some(rec.sid.as_str()));
    let already = now
        .events
        .iter()
        .any(|e| matches!(&e.payload, EventPayload::SealRevoked(r) if r.by_session_id == rec.sid));
    let mut note = "";
    if ours && !already {
        let bytes = with_event(
            &now,
            SEAL_REVOKED,
            EventPayload::SealRevoked(SealRevoked {
                by_session_id: rec.sid.clone(),
                reason: format!(
                    "attempt {} found the source migrated after its seal",
                    rec.sid
                ),
                at: now_at(),
            }),
        );
        let etag = sealed_etag.unwrap_or(now.etag());
        if matches!(
            cloud.replace_put_if(&run.src_log_key(), &bytes, Some(etag)),
            PutIf::Done(_)
        ) {
            // With the seal withdrawn, nothing the source's decisions were
            // packed into is left for the marker to send readers to.
            let _ = cloud.replace_delete(&format!("{}{}", run.src(), marker_rel()));
        } else {
            note = ", and the seal couldn't be withdrawn";
        }
    }
    refused(note, delete_attempt(run, rec, true).is_ok())
}

fn now_at() -> String {
    now()
}

/// From a name's second replace on, append a `name_forwarded` line to the
/// name's root log, so a host that meets the root's seal goes straight to
/// the newest place instead of through every seal between. The PUT is on the
/// ETag the root was read at, and a root that moved is read again.
///
/// The line goes up while the successor is still pending, so a successor
/// already released has had its own, and an attempt finished late never
/// points the name back past a later replace. The forward is a shortcut over
/// the seals: a root that is gone, or that no longer holds the sealed
/// session this name began with, gets none.
fn forward(run: &Run<'_>, rec: &Record, log_key: &str) -> Result<(), ReplaceError> {
    let cloud = run.cloud;
    let unread = |what: &str, e: &anyhow::Error| {
        unread(e, format!("{what} can't be read: {e:#}")).stage("releasing")
    };
    let header = cloud
        .replace_get(log_key)
        .map_err(|e| unread("the successor's log", &e))?
        .and_then(|b| header_of(&b))
        .unwrap_or_default();
    let root = |field: &str| header["root"][field].as_str().unwrap_or_default();
    let (prefix, name) = (root("prefix"), root("name"));
    let pending = header["schema_version"].as_u64() == Some(PENDING_SCHEMA_VERSION as u64);
    if !pending || name.is_empty() || (prefix == run.src_prefix && name == run.name) {
        return Ok(());
    }
    let absorbed: Vec<AbsorbedSession> =
        serde_json::from_value(header["absorbed"].clone()).unwrap_or_default();
    let package = absorbed.last().and_then(|a| a.package.clone());

    let key = format!("{prefix}/{name}/{}", state_file_name(name));
    for _ in 0..3 {
        let Some(now) = cloud
            .pull_for_fence(prefix, name)
            .map_err(|e| unread("the log the name began with", &e))?
        else {
            return Ok(());
        };
        let root_id = header_of(now.bytes())
            .and_then(|h| h["session_id"].as_str().map(str::to_string))
            .unwrap_or_default();
        let sealed = superseded_by(&now.events).is_some_and(|f| f.is_replace_seal());
        let ours = absorbed.iter().any(|a| a.session_id == root_id);
        let already = now.events.iter().any(
            |e| matches!(&e.payload, EventPayload::NameForwarded(f) if f.by_session_id == rec.sid),
        );
        if !sealed || !ours || already {
            return Ok(());
        }
        let bytes = with_event(
            &now,
            NAME_FORWARDED,
            EventPayload::NameForwarded(NameForwarded {
                place: rec.place.clone(),
                by_session_id: rec.sid.clone(),
                package: package.clone(),
                at: now_at(),
            }),
        );
        match cloud.replace_put_if(&key, &bytes, Some(now.etag())) {
            PutIf::Done(_) => return Ok(()),
            PutIf::Refused => continue,
            PutIf::Unsupported => return Err(unsupported_conditional().stage("releasing")),
            PutIf::Failed(e) => {
                return Err(bucket_failed(
                    "releasing",
                    true,
                    "the name's first log can't be pointed at the successor",
                    e,
                ))
            }
        }
    }
    Err(bucket_failed(
        "releasing",
        true,
        "the name's first log can't be pointed at the successor",
        "it kept changing under the write".to_string(),
    ))
}

/// The bytes of `now` with one more event line of `event_type`.
fn with_event(now: &PulledState, event_type: &str, payload: EventPayload) -> Vec<u8> {
    let event = Event {
        seq: now.last_seq() + 1,
        timestamp: now_at(),
        event_type: event_type.to_string(),
        payload,
        idempotency_hash: None,
    };
    let mut bytes = now.bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(serde_json::to_string(&event).unwrap_or_default().as_bytes());
    bytes.push(b'\n');
    bytes
}

/// Set the successor's header from pending to the current schema version
/// with one If-Match PUT, and return the released log and its ETag. A log
/// already released is returned as it is.
fn release(cloud: &CloudBackend, key: &str) -> Result<(Vec<u8>, Option<String>), ReplaceError> {
    let failed = |e: String| io_failed("releasing", true, "the successor can't be released", e);
    for _ in 0..3 {
        let (bytes, etag) = cloud
            .replace_get_etag(key)
            .map_err(|e| failed(format!("{e:#}")))?
            .ok_or_else(|| failed("its log isn't in the bucket".to_string()))?;
        let newline = bytes
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| failed("its log has no header line".to_string()))?;
        let mut header: Value =
            serde_json::from_slice(&bytes[..newline]).map_err(|e| failed(e.to_string()))?;
        if header["schema_version"].as_u64() != Some(PENDING_SCHEMA_VERSION as u64) {
            return Ok((bytes, Some(etag)));
        }
        header["schema_version"] = json!(CURRENT_SCHEMA_VERSION);
        let mut out = serde_json::to_vec(&header).unwrap();
        out.extend_from_slice(&bytes[newline..]);
        match cloud.replace_put_if(key, &out, Some(&etag)) {
            PutIf::Done(etag) => return Ok((out, etag)),
            PutIf::Refused => continue,
            PutIf::Unsupported => return Err(unsupported_conditional().stage("releasing")),
            PutIf::Failed(e) => return Err(failed(e)),
        }
    }
    Err(failed(
        "its log kept changing under the release".to_string(),
    ))
}

/// Pull every object under `prefix` into `dir`, keyed by its path below
/// the prefix: this host's copy of a successor an earlier run placed. Only
/// the names koto uploads are taken ([`object_names::fetched_object`]), and
/// every one is checked before the first file is written.
fn download(
    cloud: &CloudBackend,
    name: &str,
    prefix: &str,
    dir: &Path,
) -> Result<(), ReplaceError> {
    let listed = cloud
        .replace_list(prefix)
        .map_err(|e| unread(&e, format!("the successor's place can't be listed: {e:#}")))?;
    let refused =
        |e: object_names::UnusableObjectName| unreadable(e.to_string()).stage("releasing");
    let mut wanted = Vec::new();
    for o in &listed {
        let rel = &o.key[prefix.len()..];
        match object_names::fetched_object(name, dir, rel).map_err(refused)? {
            object_names::Fetched::File(path) => wanted.push((o, rel, path)),
            object_names::Fetched::BucketOnly => {}
        }
    }
    object_names::refuse_case_pairs(name, wanted.iter().map(|w| w.1)).map_err(refused)?;
    // The manifest first, since it names keys too.
    wanted.sort_by_key(|w| w.1 != "ctx/manifest.json");
    for (o, rel, path) in wanted {
        let bytes = cloud
            .replace_get(&o.key)
            .map_err(|e| unread(&e, format!("{rel} can't be read: {e:#}")))?
            .ok_or_else(|| unreadable(format!("{rel} was listed and is gone")))?;
        if rel == "ctx/manifest.json" {
            object_names::refuse_host_local_entries(name, &bytes).map_err(refused)?;
        }
        write(&path, &bytes, "releasing")?;
    }
    Ok(())
}
