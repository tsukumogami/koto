//! The start-copy keeper of `koto session needed`: a predecessor P keeps
//! its path while its successor S hasn't the completion marker
//! `koto/children-start-complete/<P-session-id>` and either P holds the
//! owed record `koto/start-copy-owed` or S holds the owed signal
//! `koto/children-start-owed/<P-session-id>`. A predecessor with neither
//! record nor signal, such as one superseded by a koto that had no
//! start-copy or linked by a plain `--continues`, doesn't keep it.
//!
//! `koto init --supersede` writes the owed record in P after P's fence and
//! before P's supersede marker, then creates S, writes the owed signal in
//! S, copies P's reserved area into S and then writes the completion
//! marker. Until that marker lands, P's copies may exist nowhere else, so
//! removing its directory could lose an open item. The order rule makes
//! the record the one to trust: the owed record lands no later than the
//! marker, so anything that sees P superseded also sees its copies owed,
//! even across a crash or a failed write between the marker and the
//! signal.
//!
//! [`look`] reads, for each session under the path, its owed record first,
//! here or else in the bucket (under the cloud backend a session's context
//! lives there). With a record, P is kept until the completion marker is
//! found in the successor the record names, whatever the successor's signal
//! says, and also while that successor doesn't exist yet ([`judge_owed`]):
//! a crash after the record and before the create keeps P until `koto init
//! --supersede` is run again. With no record, its supersede marker is read
//! the same way; when the marker names a successor this host holds under
//! the id it records, the completion marker is looked for in the
//! successor, here first and then in the bucket, and when it is missing,
//! the owed signal the same way.
//!
//! With neither record nor marker, P's log is read for its fence, and a
//! fence with neither is told apart by whether the successor it names
//! exists. This koto creates S only after the marker, so a run that stopped
//! between the fence and the record (a crash, or the `persistence_error`
//! refusal of a record it couldn't write) never made S: its copies are
//! owed and nothing else says so, so P is undecided, and the line says to
//! run the same `koto init <S> --continues <P> --supersede` again, which
//! writes the record and the marker and finishes. A koto from before the
//! marker created S right after the fence, under the session id the fence
//! names, and owed no copy: S exists, and P clears. S exists when this host
//! holds it under that id or, under the cloud backend, when the bucket
//! lists its state at the prefix its `continued-by` back-reference beside P
//! names; no back-reference means no create ran, so it doesn't. What can't
//! be read is undecided. An older line whose successor was since removed
//! now reads undecided too: rare, and it keeps rather than drops. A fence a
//! replace wrote, and no fence at all, clear.
//!
//! Under the cloud backend this host's copy of P can predate its fence: the
//! fence went into the bucket from the host that ran `init --supersede`,
//! and the record and marker live only there. So each session whose log
//! here shows no fence is asked for its owed record in the bucket anyway,
//! all of them together inside the call's limit: one listing of the
//! record's exact key per session, a GET only of one that is there. A
//! session the bucket couldn't answer for is undecided, answered only when
//! nothing else, the open copies included, keeps the path or is undecided.
//! What this doesn't see is a fence on such a host with no record behind it
//! yet, or an older koto's marker with no record: only the bucket's copy of
//! P's log shows the first, and reading every session's log to find it
//! costs more than the one listing.
//!
//! A successor this host doesn't hold is judged by what backend this is.
//! Under the cloud backend it may have been made on another host and never
//! pulled here, its start-copy of P still owed, and nothing may be dropped
//! by default; so its completion marker, then its owed signal, are read
//! from the bucket under the successor's own workspace prefix, and judged
//! as for a held successor. That prefix comes from the successor's
//! `continued-by` back-reference beside P in the bucket
//! (`<P prefix>/<P>/ctx/koto/continued-by/<S prefix>/<S>`), whose body
//! must name the session id P's supersede marker records: the marker names
//! no prefix, and a successor usually lives under the prefix of the host
//! that ran `init --supersede`, not P's. A prefix that can't be read, or
//! more than one back-reference naming it, is undecided. No back-reference
//! naming it keeps the path when P holds the owed record (the create
//! writes the back-reference, so the successor may not exist yet), and is
//! undecided when P doesn't. With no record, under the local backend an
//! unheld successor doesn't keep the path, since a local store can't hold
//! copies made elsewhere, and a held successor under another id than the
//! marker records hands nothing over, as routing reads it: the path isn't
//! kept for it. With the record, both keep it, since the successor the
//! record names hasn't been seen to finish.
//!
//! What can't be read is undecided, never taken as absent: an owed record
//! or a marker that doesn't check out, a successor whose header can't be
//! read, a completion marker the bucket couldn't be asked about, a bucket
//! that can't be read at all.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::asks::{self, Limit, Missed};
use super::copies::AT_ONCE;
use super::{read_header, read_prefix, Answer, Bucket, PathReads};
use crate::decisions::children::start_copy::{
    complete_key, owed_key, read_record, OwedRecord, MAX_RECORD_BYTES, OWED_RECORD_KEY,
};
use crate::decisions::marker;
use crate::decisions::route::{get_if_listed, REQUEST_WAIT};
use crate::engine::persistence::{read_fence, SupersedeFence};
use crate::session::continues_bucket;
use crate::session::fleet::shown;
use crate::session::state_file_name;

/// The most bytes of a completion marker read from the bucket.
const MAX_COMPLETE_BYTES: usize = 4096;

/// The most bytes of a `continued-by` back-reference read from the bucket:
/// its body is only a version and a session id.
const MAX_POINTER_BYTES: usize = 1024;

/// Whether the session whose header this is is the one `id` names: its own
/// id, or one it took over through `koto session replace`, which gives the
/// new session its own id and lists every earlier id in `absorbed`. The
/// callers look the header up by the recorded name, so this follows a
/// replace only where the successor kept that name. After `--as NEW` the
/// recorded name still holds the sealed source, which matches by its own id,
/// and the successor under NEW is never looked at. A replace doesn't carry a completion marker or an owed
/// signal yet, so it refuses a session holding either: what this matches
/// through a replace is a successor holding neither, such as one replaced
/// before its start-copy began or one on a line an older koto made.
fn is_or_absorbed(header: &serde_json::Value, id: &str) -> bool {
    header["session_id"].as_str() == Some(id)
        || header["absorbed"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|e| e["session_id"].as_str() == Some(id)))
}

/// What one session under the path says.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// Nothing to keep the path for.
    Clear,
    /// Its successor hasn't the copies yet.
    Owed { succ: String },
    /// Whether it is owed can't be told: why.
    Unread(String),
    /// Its log holds a supersede fence naming `succ`, with neither the owed
    /// record nor the supersede marker the same run writes after it: that
    /// run stopped before its marker ([`unmarked`]).
    Stopped { succ: String },
    /// Its log here shows no fence, and the bucket couldn't be asked whether
    /// it holds an owed record ([`asked_records`]): why.
    Unchecked(String),
}

/// What [`look`] found.
pub(super) struct Handover {
    /// `Needed` for the first session under the path whose successor hasn't
    /// copied its decision copies yet, else `Undecided` for the first that
    /// couldn't be judged.
    pub(super) answer: Option<Answer>,
    /// `Undecided` when the only thing not known is whether the bucket holds
    /// an owed record for a session whose log here shows no fence. The
    /// caller answers it last, once nothing else (the open copies included)
    /// keeps the path or is undecided: those reads share the call's limit,
    /// and the line about them says more than one about a listing that ran
    /// out of time with them.
    pub(super) unchecked: Option<Answer>,
}

/// What session `pred`'s log here says of a supersede fence: `Ok(None)`
/// when it holds none or there is no log.
type FenceRead = Result<Option<SupersedeFence>, String>;

/// Each session's owed record as the bucket answered, by name: asked of the
/// sessions whose log here shows no fence ([`asked_records`]).
type Asked = BTreeMap<String, Result<Option<Vec<u8>>, String>>;

/// The successors' handover for the sessions under the path ([`Handover`]).
/// Every read is local or a bucket read inside the call's shared limit
/// ([`get_within`]); nothing is written.
pub(super) fn look(base: &Path, under: &[String], bucket: &Bucket) -> Handover {
    // Under the cloud backend each log here is read once for its fence,
    // which says whether to ask the bucket for the session's owed record
    // all together up front, or one at a time as the fenced path does.
    let fences: Vec<Option<FenceRead>> = under
        .iter()
        .map(|pred| match bucket {
            Bucket::None => None,
            _ => Some(fence_here(base, pred)),
        })
        .collect();
    let asked = asked_records(base, under, &fences, bucket);
    let mut unread: Option<String> = None;
    let mut unchecked: Option<String> = None;
    for (pred, fence) in under.iter().zip(&fences) {
        match judge(base, pred, bucket, fence.as_ref(), &asked) {
            Seen::Clear => {}
            Seen::Owed { succ } => {
                return Handover {
                    answer: Some(Answer::Needed(format!(
                        "needed: session {}'s decision copies aren't copied into its successor \
                         {} yet",
                        shown(pred),
                        shown(&succ)
                    ))),
                    unchecked: None,
                };
            }
            Seen::Unread(why) => {
                unread.get_or_insert(format!(
                    "can't decide: whether session {}'s decision copies are in its successor \
                     isn't known: {why}",
                    shown(pred)
                ));
            }
            // The command comes before anything a cut could drop it for.
            Seen::Stopped { succ } => {
                unread.get_or_insert(format!(
                    "can't decide: session {pred}'s supersede stopped before its marker; run koto \
                     init {succ} --continues {pred} --supersede again to finish it",
                    pred = shown(pred),
                    succ = shown(&succ)
                ));
            }
            Seen::Unchecked(why) => {
                unchecked.get_or_insert(format!(
                    "can't decide: whether session {} holds a start-copy owed record in the \
                     bucket isn't known: {why}",
                    shown(pred)
                ));
            }
        }
    }
    Handover {
        answer: unread.map(Answer::Undecided),
        unchecked: unchecked.map(Answer::Undecided),
    }
}

/// The owed record of each session under the path whose log here shows no
/// fence, asked of the bucket under the cloud backend, at most [`AT_ONCE`]
/// at a time inside the call's shared limit: one listing of the record's
/// exact key per session, and a GET only of a record the listing shows
/// ([`get_if_listed`]).
///
/// This host's copy of a session can predate its fence: the fence went into
/// the bucket from the host that ran `koto init --supersede`, and this one
/// hasn't pulled since. Its owed record and marker live only in the bucket,
/// so asking only once the log here shows the fence would never see them,
/// and a cleanup here would delete copies the successor never got. The
/// record is the one to ask for: it lands no later than the marker, so a
/// fence whose run got as far as the marker has one, and the listing that
/// finds none costs one request. A session whose log here shows the fence
/// is asked for its record one at a time, as before, along with its
/// marker; one whose own prefix isn't recorded here can't be asked about,
/// and one whose local copy holds the record needs no asking.
fn asked_records(
    base: &Path,
    under: &[String],
    fences: &[Option<FenceRead>],
    bucket: &Bucket,
) -> Asked {
    let Bucket::Reads(reads, limit) = bucket else {
        return Asked::new();
    };
    let tasks: Vec<(String, String)> = under
        .iter()
        .zip(fences)
        .filter(|(_, fence)| !matches!(fence, Some(Ok(Some(_)))))
        .filter(|(pred, _)| matches!(read_record(&base.join(pred).join("ctx")), Ok(None)))
        .filter_map(|(pred, _)| {
            read_prefix(base, pred).map(|prefix| {
                (
                    pred.clone(),
                    format!("{prefix}/{pred}/ctx/{OWED_RECORD_KEY}"),
                )
            })
        })
        .collect();
    let reads = Arc::clone(reads);
    let got = asks::run(
        tasks.clone(),
        AT_ONCE,
        *limit,
        move |(_, key): &(String, String)| get_if_listed(reads.as_ref(), key, MAX_RECORD_BYTES),
    );
    tasks
        .into_iter()
        .zip(got)
        .map(|((pred, _), got)| {
            let answer = match got {
                Ok(answer) => answer,
                Err(Missed::Ended) => Err("the bucket read ended without an answer".to_string()),
                Err(Missed::Late) => Err(format!(
                    "the bucket didn't answer within the {}s limit",
                    limit.whole().as_secs_f64()
                )),
            };
            (pred, answer)
        })
        .collect()
}

fn judge(
    base: &Path,
    pred: &str,
    bucket: &Bucket,
    fence: Option<&FenceRead>,
    asked: &Asked,
) -> Seen {
    let ctx = base.join(pred).join("ctx");
    let fenced = matches!(fence, Some(Ok(Some(_))));
    // The owed record first: it lands no later than the marker, so a
    // predecessor it keeps is kept whatever its marker says or whether it
    // has one yet.
    match owed_record(base, pred, bucket, fenced, asked) {
        Ok(Some(record)) => return judge_owed(base, pred, &record.successor, bucket),
        Ok(None) => {}
        Err(seen) => return seen,
    }
    let found = match marker::read(&ctx) {
        Ok(Some(found)) => found,
        Ok(None) => match bucket_marker(base, pred, bucket, fenced) {
            Ok(Some(found)) => found,
            Ok(None) => return unmarked(base, pred, fence, bucket),
            Err(why) => return Seen::Unread(why),
        },
        Err(why) => return Seen::Unread(why),
    };
    let succ = found.successor.name.clone();
    if !base.join(&succ).exists() {
        return unheld(base, pred, &found, bucket);
    }
    let succ_header = match read_header(base, &succ) {
        Ok(h) => h,
        Err(why) => return Seen::Unread(format!("its successor {} {why}", shown(&succ))),
    };
    if !is_or_absorbed(&succ_header, &found.successor.id) {
        return Seen::Clear;
    }
    let pred_sid = match read_header(base, pred) {
        Ok(h) => match h["session_id"].as_str() {
            Some(sid) => sid.to_string(),
            None => return Seen::Unread("its header names no session id".to_string()),
        },
        Err(why) => return Seen::Unread(why),
    };
    let Some(key) = complete_key(&pred_sid) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let local = crate::decisions::store::key_path(&base.join(&succ).join("ctx"), &key);
    match std::fs::symlink_metadata(&local) {
        Ok(meta) if meta.is_file() => return Seen::Clear,
        Ok(_) => {
            return Seen::Unread(format!(
                "the completion marker in {} isn't a regular file",
                shown(&succ)
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Seen::Unread(format!("the completion marker can't be read: {e}")),
    }
    // A missing completion marker keeps the path only when the successor's
    // start-copy was owed: its owed signal is there. A successor made by a
    // koto with no start-copy writes neither, and keeping its predecessor on
    // a marker that never comes would keep it forever.
    let Some(owed) = owed_key(&pred_sid) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let owed_here = crate::decisions::store::key_path(&base.join(&succ).join("ctx"), &owed);
    let owed_here = match std::fs::symlink_metadata(&owed_here) {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => {
            return Seen::Unread(format!(
                "the owed signal in {} isn't a regular file",
                shown(&succ)
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Seen::Unread(format!("the owed signal can't be read: {e}")),
    };
    let owed_or_clear = |owed: bool| {
        if owed {
            Seen::Owed { succ: succ.clone() }
        } else {
            Seen::Clear
        }
    };
    // The local copies are published best-effort under the cloud backend,
    // so only the bucket's answer settles that either is missing.
    match bucket {
        Bucket::None => owed_or_clear(owed_here),
        Bucket::Unavailable => Seen::Unread("the bucket can't be read".to_string()),
        Bucket::Reads(reads, limit) => {
            let Some(prefix) = read_prefix(base, &succ) else {
                return owed_or_clear(owed_here);
            };
            let object = format!("{prefix}/{succ}/ctx/{key}");
            match get_within(reads, *limit, object, MAX_COMPLETE_BYTES) {
                Ok(Some(_)) => return Seen::Clear,
                Ok(None) => {}
                Err(why) => return Seen::Unread(why),
            }
            if owed_here {
                return owed_or_clear(true);
            }
            let object = format!("{prefix}/{succ}/ctx/{owed}");
            match get_within(reads, *limit, object, MAX_COMPLETE_BYTES) {
                Ok(found) => owed_or_clear(found.is_some()),
                Err(why) => Seen::Unread(why),
            }
        }
    }
}

/// `pred`, superseded by `found`'s successor, which this host doesn't hold.
///
/// Under the local backend a store can't hold copies made elsewhere, so
/// there is nothing to wait for: the path isn't kept. Under the cloud
/// backend the successor may have been made on another host and never
/// pulled here, with its start-copy of `pred` still owed; releasing `pred`
/// then would let a cleanup delete copies the successor never got. So its
/// completion marker and owed signal are read from the bucket, at the
/// prefix its `continued-by` back-reference beside `pred` names
/// ([`successor_prefix`]): the marker clears it, the signal with no marker
/// keeps the path, and neither (a successor made by a koto with no
/// start-copy) clears it, as for a successor held here. A prefix that
/// can't be found or read, or a bucket that can't be read, is undecided.
fn unheld(base: &Path, pred: &str, found: &marker::SupersedeMarker, bucket: &Bucket) -> Seen {
    let succ = &found.successor.name;
    let (reads, limit) = match bucket {
        Bucket::None => return Seen::Clear,
        Bucket::Unavailable => return Seen::Unread("the bucket can't be read".to_string()),
        Bucket::Reads(reads, limit) => (reads, *limit),
    };
    let pred_sid = match read_header(base, pred) {
        Ok(h) => match h["session_id"].as_str() {
            Some(sid) => sid.to_string(),
            None => return Seen::Unread("its header names no session id".to_string()),
        },
        Err(why) => return Seen::Unread(why),
    };
    let (Some(key), Some(owed)) = (complete_key(&pred_sid), owed_key(&pred_sid)) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let prefix = match successor_prefix(base, pred, &found.successor, reads, limit)
        .and_then(|p| p.ok_or_else(|| no_backref(succ)))
    {
        Ok(prefix) => prefix,
        Err(why) => {
            return Seen::Unread(format!(
                "its successor {} isn't on this host, and {why}",
                shown(succ)
            ))
        }
    };
    let object = format!("{prefix}/{succ}/ctx/{key}");
    match get_within(reads, limit, object, MAX_COMPLETE_BYTES) {
        Ok(Some(_)) => return Seen::Clear,
        Ok(None) => {}
        Err(why) => return Seen::Unread(why),
    }
    let object = format!("{prefix}/{succ}/ctx/{owed}");
    match get_within(reads, limit, object, MAX_COMPLETE_BYTES) {
        Ok(Some(_)) => Seen::Owed { succ: succ.clone() },
        Ok(None) => Seen::Clear,
        Err(why) => Seen::Unread(why),
    }
}

/// The workspace prefix of `found`'s successor, from the back-reference it
/// keeps beside `pred` in the bucket, `<pred prefix>/<pred>/ctx/koto/
/// continued-by/<succ prefix>/<succ>` ([`continues_bucket::pointer_key`]).
/// The supersede marker names the successor by name and id only, and a
/// successor usually lives under the workspace prefix of the host that ran
/// `init --supersede`, not `pred`'s, so the back-reference is the one
/// record that says where it is. The pointer's body names the successor's
/// session id, which must be the marker's, so a same-named session under
/// another prefix isn't taken for it. One listing of `pred`'s back-reference
/// area, then one GET per pointer naming the successor, all inside `limit`.
/// `Ok(None)` when the listing holds no pointer naming the successor under
/// its id: the successor's create writes the pointer, so it may not exist
/// yet. `Err` when `pred`'s own prefix isn't known here, the reads fail, or
/// more than one pointer names the successor under its id.
fn successor_prefix(
    base: &Path,
    pred: &str,
    successor: &marker::Successor,
    reads: &Arc<dyn PathReads>,
    limit: Limit,
) -> Result<Option<String>, String> {
    let succ = &successor.name;
    let pred_prefix = read_prefix(base, pred)
        .ok_or_else(|| "its own workspace prefix can't be read here".to_string())?;
    let session = format!("{pred_prefix}/{pred}/");
    let area = format!("{session}ctx/{}", continues_bucket::CONTINUED_BY);
    let listed = ask_within(reads, limit, move |r| {
        r.fleet_list_within(&area, REQUEST_WAIT)
            .map_err(|e| format!("listing {area} in the bucket failed: {e}"))
    })?;
    let mut prefixes = Vec::new();
    for l in listed {
        let Some(pointer) = continues_bucket::is_backref_key(&session, &l.key) else {
            continue;
        };
        if &pointer.name != succ {
            continue;
        }
        let body = get_within(reads, limit, l.key.clone(), MAX_POINTER_BYTES)?;
        let names = body
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v["holder_session_id"].as_str().map(str::to_string));
        if names.as_deref() == Some(successor.id.as_str()) {
            prefixes.push(pointer.prefix);
        }
    }
    match prefixes.as_slice() {
        [one] => Ok(Some(one.clone())),
        [] => Ok(None),
        _ => Err(format!(
            "more than one back-reference beside it names {} under the same session id",
            shown(succ)
        )),
    }
}

/// Why an unheld successor with no back-reference beside its predecessor
/// can't be judged when nothing records its start-copy as owed.
fn no_backref(succ: &str) -> String {
    format!(
        "no back-reference beside it in the bucket names {} under the session id its supersede \
         marker records, so where to read its start-copy isn't known",
        shown(succ)
    )
}

/// `pred`, whose owed record names `successor`: its start-copy was owed,
/// so `pred` is kept until the successor's completion marker is found,
/// whatever else the successor holds (its owed signal, which a failed write
/// may have left out, isn't asked about).
///
/// A successor held here under the id the record names is looked for as
/// [`judge`] looks: its completion marker here, then in the bucket under
/// its prefix. Otherwise (not held here, or another session holds its name)
/// it is looked for as [`unheld`] does, from its back-reference beside
/// `pred`, with one difference: no back-reference naming it keeps `pred`.
/// The create of the successor writes that back-reference, so with none the
/// successor may not exist yet, as after a crash between the record and
/// the create; its copy can't have landed, and a re-run of `koto init
/// --supersede` creates it and finishes. Under the local backend a
/// successor not held here keeps `pred` for the same reason. What can't be
/// read (a held successor's header, the bucket, `pred`'s own prefix, more
/// than one back-reference) is undecided. Nothing here clears `pred` but
/// the completion marker.
fn judge_owed(base: &Path, pred: &str, successor: &marker::Successor, bucket: &Bucket) -> Seen {
    let succ = &successor.name;
    let owed = || Seen::Owed { succ: succ.clone() };
    let pred_sid = match read_header(base, pred) {
        Ok(h) => match h["session_id"].as_str() {
            Some(sid) => sid.to_string(),
            None => return Seen::Unread("its header names no session id".to_string()),
        },
        Err(why) => return Seen::Unread(why),
    };
    let Some(key) = complete_key(&pred_sid) else {
        return Seen::Unread("its session id can't name a key".to_string());
    };
    let held = if base.join(succ).exists() {
        match read_header(base, succ) {
            Ok(h) => is_or_absorbed(&h, &successor.id),
            Err(why) => return Seen::Unread(format!("its successor {} {why}", shown(succ))),
        }
    } else {
        false
    };
    if held {
        let local = crate::decisions::store::key_path(&base.join(succ).join("ctx"), &key);
        match std::fs::symlink_metadata(&local) {
            Ok(meta) if meta.is_file() => return Seen::Clear,
            Ok(_) => {
                return Seen::Unread(format!(
                    "the completion marker in {} isn't a regular file",
                    shown(succ)
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Seen::Unread(format!("the completion marker can't be read: {e}")),
        }
    }
    let (reads, limit) = match bucket {
        Bucket::None => return owed(),
        Bucket::Unavailable => return Seen::Unread("the bucket can't be read".to_string()),
        Bucket::Reads(reads, limit) => (reads, *limit),
    };
    let prefix = if held {
        // A held successor whose prefix isn't recorded here can't be asked
        // about in the bucket; its copy wasn't seen to land, so it stays
        // owed.
        read_prefix(base, succ)
    } else {
        match successor_prefix(base, pred, successor, reads, limit) {
            Ok(prefix) => prefix,
            Err(why) => {
                return Seen::Unread(format!(
                    "its successor {} isn't on this host, and {why}",
                    shown(succ)
                ))
            }
        }
    };
    let Some(prefix) = prefix else {
        return owed();
    };
    match get_within(
        reads,
        limit,
        format!("{prefix}/{succ}/ctx/{key}"),
        MAX_COMPLETE_BYTES,
    ) {
        Ok(Some(_)) => Seen::Clear,
        Ok(None) => owed(),
        Err(why) => Seen::Unread(why),
    }
}

/// The supersede fence `pred`'s log here holds ([`FenceRead`]). A log that
/// can't be read is `Err`.
fn fence_here(base: &Path, pred: &str) -> FenceRead {
    read_fence(&base.join(pred).join(state_file_name(pred)))
        .map_err(|e| format!("its log can't be read for a supersede fence: {e:#}"))
}

/// `pred`, with neither an owed record nor a supersede marker, here or in
/// the bucket. A fence with neither is one of two things, told apart by
/// whether the successor it names exists:
///
/// - A run of this koto that stopped between the fence and the record (a
///   crash, or the `persistence_error` refusal of a record it couldn't
///   write). It creates the successor only after the marker, so here the
///   successor doesn't exist yet. Its start-copy is owed and nothing says
///   so: undecided, and the same command run again writes the record and
///   the marker, creates the successor and finishes.
/// - A run of a koto from before the marker (2026-10-27 to 2026-11-23),
///   which created the successor right after the fence, under the session
///   id the fence names, and had no start-copy to owe. Its successor
///   exists: clear, as before.
///
/// The successor exists when this host holds it under the fence's session
/// id ([`successor_listed`] otherwise). A fence a replace wrote
/// (`replaced`) hands no copies over and isn't followed by a marker, and
/// with no fence nothing was superseded: both clear. What can't be read
/// (the log, the successor's header, the bucket) is undecided, and so is a
/// fence whose successor's name isn't one koto gives a session: nothing is
/// looked up under it.
///
/// `fence` is what [`look`] already read under the cloud backend; under the
/// local backend the log is read here, only for a session that reaches this
/// point.
fn unmarked(base: &Path, pred: &str, fence: Option<&FenceRead>, bucket: &Bucket) -> Seen {
    let read = match fence {
        Some(read) => read.clone(),
        None => fence_here(base, pred),
    };
    let fence = match read {
        Ok(Some(fence)) if !fence.replaced => fence,
        Ok(_) => return Seen::Clear,
        Err(why) => return Seen::Unread(why),
    };
    let succ = &fence.by;
    if crate::session::validate::check_session_name(succ).is_err() {
        return Seen::Unread(format!(
            "its supersede fence names {}, which isn't a name koto gives a session",
            shown(succ)
        ));
    }
    if base.join(succ).exists() {
        match read_header(base, succ) {
            Ok(h) if is_or_absorbed(&h, &fence.by_session_id) => return Seen::Clear,
            // Another session under the successor's name: the one the fence
            // names may still exist elsewhere, as one this host doesn't hold.
            Ok(_) => {}
            Err(why) => return Seen::Unread(format!("its successor {} {why}", shown(succ))),
        }
    }
    let successor = marker::Successor {
        name: fence.by.clone(),
        id: fence.by_session_id.clone(),
    };
    match successor_listed(base, pred, &successor, bucket) {
        Ok(true) => Seen::Clear,
        Ok(false) => Seen::Stopped { succ: fence.by },
        Err(why) => Seen::Unread(format!(
            "its successor {} isn't on this host, and {why}",
            shown(succ)
        )),
    }
}

/// Whether the bucket lists the state of `successor`, a session this host
/// doesn't hold, at the prefix its `continued-by` back-reference beside
/// `pred` names ([`successor_prefix`]): the back-reference's listing and
/// GET, then one listing of the successor's state key, all inside the
/// call's shared limit. With no back-reference naming it, `false`: the
/// successor's create writes it, so a run that stopped before the create
/// left none, and an older koto's create wrote one too. Under the local
/// backend a successor not held here doesn't exist. A bucket that can't be
/// read, or an ambiguous back-reference, is `Err`.
fn successor_listed(
    base: &Path,
    pred: &str,
    successor: &marker::Successor,
    bucket: &Bucket,
) -> Result<bool, String> {
    let (reads, limit) = match bucket {
        Bucket::None => return Ok(false),
        Bucket::Unavailable => return Err("the bucket can't be read".to_string()),
        Bucket::Reads(reads, limit) => (reads, *limit),
    };
    let Some(prefix) = successor_prefix(base, pred, successor, reads, limit)? else {
        return Ok(false);
    };
    let succ = &successor.name;
    let state = format!("{prefix}/{succ}/{}", state_file_name(succ));
    let listed = ask_within(reads, limit, {
        let state = state.clone();
        move |r| {
            r.fleet_list_within(&state, REQUEST_WAIT)
                .map_err(|e| format!("listing {state} in the bucket failed: {e}"))
        }
    })?;
    Ok(listed.iter().any(|l| l.key == state))
}

/// `pred`'s start-copy owed record: this host's copy first, then, when that
/// has none, the bucket's (under the cloud backend a session's context
/// lives there). A session whose log here shows the fence is asked one at a
/// time, by listing the exact key first, as [`bucket_marker`] asks; for one
/// whose log here shows none, [`look`] already asked ([`asked_records`]).
/// `Ok(None)` when there is none; a record that is there and doesn't check
/// is undecided, and so is one the bucket couldn't be asked about.
fn owed_record(
    base: &Path,
    pred: &str,
    bucket: &Bucket,
    fenced: bool,
    asked: &Asked,
) -> Result<Option<OwedRecord>, Seen> {
    if let Some(record) = read_record(&base.join(pred).join("ctx")).map_err(Seen::Unread)? {
        return Ok(Some(record));
    }
    let parse = |bytes: &[u8]| {
        OwedRecord::parse(bytes)
            .map(Some)
            .map_err(|e| Seen::Unread(format!("its start-copy owed record in the bucket {e}")))
    };
    if !fenced {
        return match (bucket, asked.get(pred)) {
            (Bucket::None, _) => Ok(None),
            (Bucket::Unavailable, _) => {
                Err(Seen::Unchecked("the bucket can't be read".to_string()))
            }
            (_, Some(Ok(Some(bytes)))) => parse(bytes),
            (_, Some(Ok(None))) => Ok(None),
            (_, Some(Err(why))) => Err(Seen::Unchecked(why.clone())),
            // Its own prefix isn't recorded here, so it wasn't asked about.
            (_, None) => Ok(None),
        };
    }
    let (reads, limit) = match bucket {
        Bucket::None => return Ok(None),
        Bucket::Unavailable => return Err(Seen::Unread("the bucket can't be read".to_string())),
        Bucket::Reads(reads, limit) => (reads, *limit),
    };
    let Some(prefix) = read_prefix(base, pred) else {
        return Ok(None);
    };
    let object = format!("{prefix}/{pred}/ctx/{OWED_RECORD_KEY}");
    match get_within(reads, limit, object, MAX_RECORD_BYTES).map_err(Seen::Unread)? {
        None => Ok(None),
        Some(bytes) => parse(&bytes),
    }
}

/// `pred`'s supersede marker as the bucket holds it, when this host's copy
/// has none. Under the cloud backend a session's context lives in the
/// bucket, so the local copy usually holds no marker even once it is
/// fenced. Asked by listing the exact key first, so a session with no
/// marker (the usual case) costs one listing. With no bucket there is
/// nothing more to ask; with one that can't be read, nothing is known.
fn bucket_marker(
    base: &Path,
    pred: &str,
    bucket: &Bucket,
    fenced: bool,
) -> Result<Option<marker::SupersedeMarker>, String> {
    if matches!(bucket, Bucket::None) {
        return Ok(None);
    }
    // Only a session whose log here holds the supersede fence is asked
    // about. One whose copy here predates its fence was asked for its owed
    // record ([`asked_records`]), which every marker this koto writes has
    // beside it.
    if !fenced {
        return Ok(None);
    }
    let (reads, limit) = match bucket {
        Bucket::Reads(reads, limit) => (reads, *limit),
        _ => return Err("the bucket can't be read".to_string()),
    };
    let Some(prefix) = read_prefix(base, pred) else {
        return Ok(None);
    };
    let object = format!("{prefix}/{pred}/ctx/{}", marker::SUPERSEDED_BY_KEY);
    match get_within(reads, limit, object, marker::MAX_MARKER_BYTES)? {
        None => Ok(None),
        Some(bytes) => marker::SupersedeMarker::parse(&bytes)
            .map(Some)
            .map_err(|e| format!("its supersede marker in the bucket {e}")),
    }
}

/// `key` read from the bucket ([`get_if_listed`]) inside the call's shared
/// `limit`, the one the copies look spends the rest of: the caller waits a
/// fixed time for the whole answer, so these reads may not add to it. The
/// read runs on a thread [`asks::run`] leaves behind once the limit passes;
/// a read cut off by the limit, or never started because the limit had
/// already passed, is unchecked, which the caller takes as undecided.
fn get_within(
    reads: &Arc<dyn PathReads>,
    limit: Limit,
    key: String,
    max: usize,
) -> Result<Option<Vec<u8>>, String> {
    ask_within(reads, limit, move |r| get_if_listed(r, &key, max))
}

/// One bucket request, `ask`, inside the call's shared `limit`, as
/// [`get_within`] runs its read.
fn ask_within<R: Send + 'static>(
    reads: &Arc<dyn PathReads>,
    limit: Limit,
    ask: impl Fn(&dyn PathReads) -> Result<R, String> + Send + Sync + 'static,
) -> Result<R, String> {
    let reads = Arc::clone(reads);
    let got = asks::run(vec![()], 1, limit, move |_: &()| ask(reads.as_ref()));
    match got.into_iter().next() {
        Some(Ok(answer)) => answer,
        Some(Err(Missed::Ended)) => Err("the bucket read ended without an answer".to_string()),
        Some(Err(Missed::Late)) | None => Err(format!(
            "the bucket didn't answer within the {}s limit",
            limit.whole().as_secs_f64()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::continues_bucket::{BucketReads, Listed};
    use crate::session::fleet::FleetBucket;
    use crate::session::hierarchy::UncheckedError;
    use std::time::{Duration, Instant};

    /// A bucket whose listings take `delay` and then show `key`, whose
    /// object is `b"x"`.
    struct Slow {
        delay: Duration,
        key: String,
    }

    impl BucketReads for Slow {
        fn list(&self, _prefix: &str) -> Result<Listed, UncheckedError> {
            unreachable!("only the marker reads are asked")
        }
        fn get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, UncheckedError> {
            unreachable!("only the marker reads are asked")
        }
        fn cached_template(&self, _hash: &str) -> Option<Vec<u8>> {
            None
        }
    }

    impl FleetBucket for Slow {
        fn fleet_list(&self, _prefix: &str) -> Result<Vec<crate::session::fleet::Listed>, String> {
            std::thread::sleep(self.delay);
            Ok(vec![crate::session::fleet::Listed {
                key: self.key.clone(),
                size: 1,
            }])
        }
        fn fleet_get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
            Ok(Some(b"x".to_vec()))
        }
        fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
            unreachable!("needed writes nothing")
        }
    }

    fn reads(delay: Duration) -> Arc<dyn PathReads> {
        Arc::new(Slow {
            delay,
            key: "p/s/ctx/k".to_string(),
        })
    }

    #[test]
    fn a_read_inside_the_limit_answers() {
        let got = get_within(
            &reads(Duration::ZERO),
            Limit::from_now(Duration::from_secs(30)),
            "p/s/ctx/k".to_string(),
            16,
        );
        assert_eq!(got, Ok(Some(b"x".to_vec())));
    }

    #[test]
    fn a_read_after_the_limit_passed_is_unchecked_and_never_asked() {
        let limit = Limit::from_now(Duration::ZERO);
        let got = get_within(&reads(Duration::ZERO), limit, "p/s/ctx/k".to_string(), 16);
        assert!(got.unwrap_err().contains("limit"));
    }

    #[test]
    fn a_read_the_limit_cuts_off_is_unchecked_once_it_passes() {
        let started = Instant::now();
        let got = get_within(
            &reads(Duration::from_secs(3)),
            Limit::from_now(Duration::from_millis(200)),
            "p/s/ctx/k".to_string(),
            16,
        );
        assert!(got.unwrap_err().contains("limit"));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }
}
