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
//!    every part a listing of the place doesn't already show, then its log,
//!    create-only and pending.
//! 7. One listing of N's migration marker, then the floor read, then one read
//!    of each child `--child-gone` named, the last reads before the seal.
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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::children::{refused_name, Found, Gone};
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
use crate::session::cloud::{CloudBackend, PulledState, PutIf};
use crate::session::floor::{FloorEffect, FloorUnmet};
use crate::session::state_file_name;

/// The version of an attempt record this build writes.
const RECORD_VERSION: u32 = 1;

/// The `--as` claim, in the new name's prefix.
const CLAIM_OBJECT: &str = "replace-target.json";

/// Where an attempt record sits under the source's prefix.
const RECORD_AREA: &str = "replace/";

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
}

impl Record {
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

    /// Where a successor with id `sid` of the source with `header` lives.
    /// `from` is whether `--from` brings the source here from its workspace.
    fn place_for(&self, sid: &str, header: &Value, from: bool) -> SessionPlace {
        let prefix = if self.req.as_name.is_some() {
            name_workspace(&self.src_prefix, header)
        } else if from {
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
    let machine = crate::session::version::get_or_create_machine_id().map_err(|e| {
        ReplaceError::failed(
            "checking",
            false,
            format!("this machine's id can't be read: {e:#}"),
        )
    })?;
    let run = Run {
        cloud,
        req,
        name: name.clone(),
        target: req.target().to_string(),
        src_prefix,
        machine,
        options: options_digest(req, opts),
    };
    let base = cloud.replace_base().to_path_buf();
    std::fs::create_dir_all(&base)
        .map_err(|e| io_failed("checking", false, "the sessions directory can't be made", e))?;
    let _name_lock = lock_name(&base, &name, req.wait)?;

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
    let records = read_records(&run, &listing);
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
                eprintln!(
                    "koto session replace: finishing the replace of '{name}' an earlier run sealed"
                );
                let staging = base.join(staging_name(&name, &rec.sid));
                let outcome = finish(&run, &rec, None, &staging, None)?;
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
            remove_attempt(&run, &rec);
            swept += 1;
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
        remove_attempt(&run, &told_of_others);
        swept += 1;
    }

    // ---- the record, the first write ----
    let resumed_before_seal = resume.is_some();
    let rec = match resume {
        Some(rec) => rec,
        None => {
            let sid = mint_session_id()?;
            let place = run.place_for(&sid, &cut.header, opts.from.is_some());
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
            remove_attempt(&run, &rec);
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
        &run, &rec, &cut, &listing, &pulled, opts, ctx, &gone, &staging,
    );
    match result {
        Ok(Sealed::Ours { etag, template }) => {
            let outcome = finish(&run, &rec, etag.as_deref(), &staging, Some(&template))?;
            Ok(ReplaceOutcome {
                resumed: false,
                swept,
                ..outcome
            })
        }
        Ok(Sealed::Winner(fence)) => {
            remove_attempt(&run, &rec);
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
                remove_attempt(&run, &rec);
            }
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// How the seal came out.
enum Sealed {
    /// This run's seal is on N, at the ETag when the bucket gave one.
    Ours {
        etag: Option<String>,
        template: String,
    },
    /// Another run sealed the same cut with the same package.
    Winner(Box<SupersedeFence>),
}

/// Every attempt record the listing of N's prefix holds, oldest first.
/// One that can't be read or names another source is skipped: it holds
/// nothing a run can finish.
fn read_records(run: &Run<'_>, listing: &[crate::session::cloud::ListedObject]) -> Vec<Record> {
    let area = format!("{}{RECORD_AREA}", run.src());
    let mut out: Vec<Record> = listing
        .iter()
        .filter(|o| o.key.starts_with(&area) && o.key.ends_with(".json"))
        .filter_map(|o| run.cloud.replace_get(&o.key).ok().flatten())
        .filter_map(|b| serde_json::from_slice::<Record>(&b).ok())
        .filter(|r| r.source == run.name && r.source_prefix == run.src_prefix)
        .collect();
    out.sort_by(|a, b| a.at.cmp(&b.at));
    out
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
    let key = format!(
        "{}/{}/{}",
        place.prefix,
        place.name,
        state_file_name(&place.name)
    );
    match run.cloud.replace_listed(&key) {
        Ok(false) => Ok(()),
        Ok(true) => Err(ReplaceError::new(
            ReplaceErrorCode::NameTaken,
            format!(
                "a session named '{}' is already at {}/{}; pick another name with --as",
                place.name, place.prefix, place.name
            ),
        )),
        Err(e) => Err(unread(
            &e,
            format!(
                "whether {}/{} is free can't be read: {e:#}",
                place.prefix, place.name
            ),
        )),
    }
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

/// Delete an attempt that will never seal: its place, its claim, its index
/// entry, then its record. Best effort; an object left behind is swept by
/// a later run.
fn remove_attempt(run: &Run<'_>, rec: &Record) {
    let cloud = run.cloud;
    let place = rec.place_prefix();
    let log_key = format!("{place}{}", state_file_name(&rec.place.name));
    // A place another session holds is never touched: only a pending log
    // with this attempt's id, or no log at all, is this attempt's.
    let ours = match cloud.replace_get(&log_key) {
        Ok(Some(bytes)) => header_of(&bytes).is_some_and(|h| {
            h["session_id"] == rec.sid.as_str()
                && h["schema_version"].as_u64() == Some(PENDING_SCHEMA_VERSION as u64)
        }),
        Ok(None) => true,
        Err(_) => false,
    };
    if ours {
        let mut keys: Vec<String> = cloud
            .replace_list(&place)
            .unwrap_or_default()
            .into_iter()
            .map(|o| o.key)
            .filter(|k| k != &log_key && !k.ends_with(CLAIM_OBJECT))
            .collect();
        keys.sort();
        for key in keys {
            let _ = cloud.replace_delete(&key);
        }
        let _ = cloud.replace_delete(&log_key);
        if rec.place.prefix == synthetic_prefix(&rec.sid) {
            if let Ok(entry) =
                crate::session::name_index::entry_key(&rec.place.name, &rec.place.prefix)
            {
                let _ = cloud.replace_delete(&entry);
            }
        }
    }
    if rec.claim {
        let held = cloud
            .replace_get(&rec.claim_key())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if held.as_ref().and_then(|v| v["sid"].as_str()) == Some(rec.sid.as_str()) {
            let _ = cloud.replace_delete(&rec.claim_key());
        }
    }
    let _ = cloud.replace_delete(&run.record_key(&rec.sid));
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
    rec: &Record,
    cut: &Cut,
    listing: &[crate::session::cloud::ListedObject],
    pulled: &crate::session::cloud::PulledState,
    opts: &CloudOptions,
    ctx: &Context<'_>,
    gone: &Gone,
    staging: &Path,
) -> Result<Sealed, Box<(ReplaceError, bool)>> {
    let cloud = run.cloud;
    let keep = |e: ReplaceError| Box::new((e, true));
    let dead = |e: ReplaceError| Box::new((e, false));

    // The source's parts, from the bucket, into a scratch copy of N.
    let source_dir = staging.join(".source");
    let src = run.src();
    write(
        &source_dir.join(state_file_name(&run.name)),
        pulled.bytes(),
        "copying",
    )
    .map_err(dead)?;
    for (key, _) in package::fold_keys(&cut.events) {
        if !package::carries_key(&key) && key != crate::session::import_links::IMPORTED_FROM_KEY {
            continue;
        }
        let object = format!("{src}ctx/{key}");
        match cloud.replace_get(&object) {
            Ok(Some(bytes)) => {
                write(&source_dir.join("ctx").join(&key), &bytes, "copying").map_err(dead)?
            }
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
    for area in package::DECISION_AREAS {
        let under = format!("{src}ctx/{area}/");
        for o in listing.iter().filter(|o| o.key.starts_with(&under)) {
            let rel = &o.key[src.len()..];
            let bytes = cloud
                .replace_get(&o.key)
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
            write(&source_dir.join(rel), &bytes, "copying").map_err(dead)?;
        }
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
    let others = aimed_copies(run, cut, staging);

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
    let log_rel = state_file_name(&rec.target);
    let log_key = format!("{place}{log_rel}");
    let mut log_bytes = built.log_bytes.clone();
    let mut log_placed = false;
    if there.contains_key(&log_key) {
        let remote = cloud
            .replace_get(&log_key)
            .map_err(|e| {
                keep(unread(
                    &e,
                    format!("the successor's log can't be read back: {e:#}"),
                ))
            })?
            .unwrap_or_default();
        let ours = header_of(&remote).is_some_and(|h| h["session_id"] == rec.sid.as_str());
        if !ours {
            return Err(keep(ReplaceError::new(
                ReplaceErrorCode::NameTaken,
                format!(
                    "a session named '{}' is already at {}/{}; pick another name with --as",
                    rec.place.name, rec.place.prefix, rec.place.name
                ),
            )));
        }
        // An earlier run of this attempt placed its log: keep it, so the
        // mirror and the bucket agree byte for byte.
        write(&succ.join(&log_rel), &remote, "copying").map_err(keep)?;
        log_bytes = remote;
        log_placed = true;
    }
    let mut rels = Vec::new();
    list_rel(&succ, &succ, &mut rels);
    rels.retain(|r| r != &log_rel);
    rels.sort();
    let half = rels.len() / 2;
    for (i, rel) in rels.iter().enumerate() {
        if i == half {
            fault("during-copy");
        }
        let path = succ.join(rel);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let key = format!("{place}{rel}");
        if there.get(&key) == Some(&size) {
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
        if let Some(bytes) = std::fs::read(template_path_of(&log_bytes))
            .ok()
            .or_else(|| {
                let hash = header_of(&log_bytes)?["template_hash"]
                    .as_str()?
                    .to_string();
                std::fs::read(crate::cache::cache_dir().join(format!("{hash}.json"))).ok()
            })
        {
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
    if !log_placed {
        match cloud.replace_put_if(&log_key, &log_bytes, None) {
            PutIf::Done(_) => {}
            PutIf::Refused => {
                return Err(keep(ReplaceError::new(
                    ReplaceErrorCode::NameTaken,
                    format!(
                        "a session took {}/{} while the successor was being placed",
                        rec.place.prefix, rec.place.name
                    ),
                )))
            }
            PutIf::Unsupported => return Err(keep(unsupported_conditional())),
            PutIf::Failed(e) => {
                return Err(keep(bucket_failed(
                    "copying",
                    false,
                    "the successor's log can't be placed",
                    e,
                )))
            }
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
    let failed = match cloud.replace_put_if(&run.src_log_key(), &sealed, Some(pulled.etag())) {
        PutIf::Done(etag) => {
            cloud.replace_adopt_sealed(&run.name, &run.src_prefix, &sealed, etag.as_deref());
            return Ok(Sealed::Ours {
                etag,
                template: built.template,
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
            let now = now.expect("a fence was read from it");
            cloud.replace_adopt_sealed(&run.name, &run.src_prefix, now.bytes(), Some(now.etag()));
            Ok(Sealed::Ours {
                etag: Some(now.etag().to_string()),
                template: built.template,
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

/// The path the first `workflow_initialized` of a log names.
fn template_path_of(log: &[u8]) -> PathBuf {
    let text = String::from_utf8_lossy(log);
    for line in text.lines().skip(1) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if v["type"] == "workflow_initialized" {
                if let Some(p) = v["payload"]["template_path"].as_str() {
                    return PathBuf::from(p);
                }
            }
        }
    }
    PathBuf::new()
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
    package::checked_template(cut).map_err(|e| {
        let mut e = e;
        e.message = format!(
            "{}; or pass --trust-template to take the compiled template from the bucket",
            e.message
        );
        e
    })
}

/// Copies of the entries other sessions recorded aimed at any of the
/// source's ids, found through the bucket's index of aimed records
/// (one listing per id) and pulled into scratch directories shaped as
/// sessions, for the build to gather. Best effort: a holder that can't be
/// read adds nothing.
fn aimed_copies(run: &Run<'_>, cut: &Cut, staging: &Path) -> Vec<(PathBuf, String)> {
    let mut ids = vec![cut.session_id().to_string()];
    if let Some(a) = cut.header["absorbed"].as_array() {
        ids.extend(
            a.iter()
                .filter_map(|e| e["session_id"].as_str().map(str::to_string)),
        );
    }
    let mut out = Vec::new();
    for id in &ids {
        for (recorder_id, records) in aimed_records(run, id) {
            let dir = staging.join(".others").join(out.len().to_string());
            let mut wrote = false;
            for (record, bytes) in records {
                let path = dir.join("ctx/koto/aimed").join(id).join(&record);
                if write(&path, &bytes, "copying").is_ok() {
                    wrote = true;
                }
            }
            if wrote {
                out.push((dir, recorder_id));
            }
        }
    }
    out
}

/// One decision record's id and bytes.
type AimedRecord = (String, Vec<u8>);

/// For each session the index names as holding records aimed at `id`
/// (other than the source): its session id, and each record's id and
/// bytes.
fn aimed_records(run: &Run<'_>, id: &str) -> Vec<(String, Vec<AimedRecord>)> {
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
        let Some(recorder_id) = run
            .cloud
            .replace_get(&log_key)
            .ok()
            .flatten()
            .and_then(|b| header_of(&b))
            .and_then(|h| h["session_id"].as_str().map(str::to_string))
        else {
            continue;
        };
        let records = listed
            .iter()
            .filter_map(|o| {
                let record = o.key.strip_prefix(&area)?;
                if record.is_empty() || record.contains('/') {
                    return None;
                }
                let bytes = run.cloud.replace_get(&o.key).ok().flatten()?;
                Some((record.to_string(), bytes))
            })
            .collect();
        out.push((recorder_id, records));
    }
    out
}

/// Step 9: everything after the seal. Each step checks what is already
/// done, so a re-run after a kill anywhere here finishes the rest.
fn finish(
    run: &Run<'_>,
    rec: &Record,
    sealed_etag: Option<&str>,
    staging: &Path,
    template: Option<&str>,
) -> Result<ReplaceOutcome, ReplaceError> {
    let cloud = run.cloud;
    let sealed_err = |e: ReplaceError| e.sealed().run_again();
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
    for (recorder_id, records) in aimed_records(run, &rec.source_id) {
        for (record, bytes) in records {
            let rel = format!("ctx/koto/copies/{recorder_id}/{record}");
            if !there.contains(&rel) {
                carried.push((rel, bytes));
            }
        }
    }
    for (rel, bytes) in &carried {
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
            let _ = write(&succ.join(rel), bytes, "carrying");
        }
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

    let log_key = format!("{place}{}", state_file_name(&rec.target));
    forward(run, rec, &log_key).map_err(sealed_err)?;
    fault("after-forward");

    // ---- the release ----
    progress("releasing");
    let (released, etag) = release(cloud, &log_key).map_err(sealed_err)?;

    // ---- this host's mirror ----
    let mirror_ready = succ.join(state_file_name(&rec.target)).is_file();
    if !mirror_ready {
        let _ = std::fs::remove_dir_all(&succ);
        download(cloud, &place, &succ).map_err(sealed_err)?;
    }
    write(
        &succ.join(state_file_name(&rec.target)),
        &released,
        "releasing",
    )
    .map_err(sealed_err)?;
    cloud
        .replace_adopt_mirror(&rec.target, &succ, &released, etag.as_deref())
        .map_err(|e| {
            sealed_err(io_failed(
                "releasing",
                true,
                "this host's copy can't be swapped",
                format!("{e:#}"),
            ))
        })?;

    if rec.claim {
        let _ = cloud.replace_delete(&rec.claim_key());
    }
    let _ = cloud.replace_delete(&run.record_key(&rec.sid));
    let _ = std::fs::remove_dir_all(staging);

    eprintln!(
        "koto session replace: successor {} {} at {}/{}",
        rec.target, rec.sid, rec.place.prefix, rec.place.name
    );
    Ok(ReplaceOutcome {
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
    })
}

/// An import committed between the seal and the release: withdraw the
/// seal with a `seal_revoked` line, PUT on the sealed log's ETag, delete
/// the successor, and refuse. The bytes at E are never put back: that
/// would bring ETag E back and let another attempt cut at E seal again.
fn revoke(run: &Run<'_>, rec: &Record, sealed_etag: Option<&str>) -> ReplaceError {
    let cloud = run.cloud;
    let refused = |extra: &str| {
        migrated(format!(
            "an import moved '{}' to another workspace after this replace sealed it{extra}; the \
             successor was deleted and the imported copy is the live one",
            run.name
        ))
    };
    let Ok(Some(now)) = cloud.pull_for_fence(&run.src_prefix, &run.name) else {
        return refused(", and the seal couldn't be withdrawn because the log can't be read");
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
    let place = rec.place_prefix();
    let log_key = format!("{place}{}", state_file_name(&rec.place.name));
    let mut keys: Vec<String> = cloud
        .replace_list(&place)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.key)
        .filter(|k| k != &log_key)
        .collect();
    keys.sort();
    for key in keys {
        let _ = cloud.replace_delete(&key);
    }
    let _ = cloud.replace_delete(&log_key);
    if rec.place.prefix == synthetic_prefix(&rec.sid) {
        if let Ok(entry) = crate::session::name_index::entry_key(&rec.place.name, &rec.place.prefix)
        {
            let _ = cloud.replace_delete(&entry);
        }
    }
    if rec.claim {
        let _ = cloud.replace_delete(&rec.claim_key());
    }
    let _ = cloud.replace_delete(&run.record_key(&rec.sid));
    refused(note)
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
/// the prefix: this host's copy of a successor an earlier run placed.
fn download(cloud: &CloudBackend, prefix: &str, dir: &Path) -> Result<(), ReplaceError> {
    let listed = cloud
        .replace_list(prefix)
        .map_err(|e| unread(&e, format!("the successor's place can't be listed: {e:#}")))?;
    for o in listed {
        let rel = &o.key[prefix.len()..];
        if rel == crate::session::cloud::TEMPLATE_OBJECT || rel.ends_with(CLAIM_OBJECT) {
            continue;
        }
        let bytes = cloud
            .replace_get(&o.key)
            .map_err(|e| unread(&e, format!("{rel} can't be read: {e:#}")))?
            .ok_or_else(|| unreadable(format!("{rel} was listed and is gone")))?;
        write(&dir.join(rel), &bytes, "releasing")?;
    }
    Ok(())
}
