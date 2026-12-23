//! Carry-up: a stopped session's decision copies, carried to the session
//! now responsible for it.
//!
//! A session that holds accepted copies of its children's decisions in its
//! reserved area (`ctx/koto/children/`) is the only place they are read
//! from once the children are gone. When it stops, each of those entries is
//! put, create-only, in the session responsible for it, as a carried
//! envelope at `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D>/<record>`
//! ([`Target::carried`]): the original bundle's bytes unchanged, the
//! sessions it passed through nearest first, and the pointer or link body it
//! was accepted under at each. A second hop keeps the same tail under the
//! next holder, so keys stay flat however far an entry travels.
//!
//! What went is recorded in the holder as `koto/children-carried`
//! ([`MARK_KEY`]): the target and how many entries it holds. Every write is
//! the entry first and the mark after, and the mark counts only what the
//! target accepted, so a carry cut short records what it reached and the
//! next writer puts the rest (the ones already there count as written and
//! aren't written again).
//!
//! An envelope is never spooled. The holder's own entry is the durable
//! source of it, and "more entries than the mark counts, or the mark names
//! another target" is what the holder still owes. So an entry the target
//! refuses stays where it is, keeps the holder (the carry-pending keeper,
//! [`pending`]), and never stands in the way of the holder's next record.
//!
//! A session with no reachable responsible session (the top of its line, or
//! one with no position) is never carried: it gets no mark and no envelope,
//! and its area ends with it.

use serde::{Deserialize, Serialize};

use super::read::{self, Accepted, CopyKey, CopySource, PointerRead, Standing};
use super::{
    parse_envelope, reception, Aim, Deliver, Envelope, Holder, Put, Receiving, Reception, Sender,
    Sent, Target,
};
use crate::decisions::route::Place;
use crate::session::context_log::{added_event, append_to_session_best_effort, WRITER_KOTO};
use crate::session::fleet::{parse_pointer_body, shown, PointerBody};
use std::time::{Duration, Instant};

use super::orphaned::holds_child_copies;
use super::Direct;
use crate::session::ensure::local_of;
use crate::session::inventory::{self, SessionStatus, TemplateCache};
use crate::session::{Backend, SessionBackend};

#[cfg(test)]
mod tests;

/// The holder's record of its last carry, under its `ctx/`.
pub const MARK_KEY: &str = "koto/children-carried";

/// The mark format version.
const MARK_VERSION: u32 = 1;

/// What `koto/children-carried` holds: the session the entries went to and
/// how many of them it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub v: u32,
    /// The target's workspace prefix, as the writer resolved it.
    pub target_prefix: String,
    /// The target's session name.
    pub target: String,
    /// The target's session id. A session started again under the same
    /// name has another id and holds none of the entries the old one took,
    /// so a mark is told by name and id together.
    pub target_session_id: String,
    /// How many of the holder's entries the target holds.
    pub count: usize,
}

impl Mark {
    /// Whether the mark names `target`. Told by name and session id, not by
    /// prefix: a reader on another backend resolves the same session under
    /// another prefix form. A target whose id couldn't be read matches no
    /// mark, which keeps the holder rather than taking a stranger's word.
    fn names(&self, target: &Place, sid: Option<&str>) -> bool {
        self.target == target.name && sid == Some(self.target_session_id.as_str())
    }
}

/// The session id of `r`'s receiver: the first holder of its owner chain,
/// which starts at the receiver itself. `None` when its session couldn't be
/// read there.
fn receiver_sid(r: &Receiving) -> Option<String> {
    r.owner_chain
        .first()
        .filter(|h| h.name == r.receiver.name)
        .map(|h| h.session_id.clone())
}

/// Parse a mark's bytes.
pub fn parse_mark(bytes: &[u8]) -> Result<Mark, String> {
    let mark: Mark =
        serde_json::from_slice(bytes).map_err(|e| format!("the carry mark doesn't parse: {e}"))?;
    if mark.v != MARK_VERSION {
        return Err(format!(
            "the carry mark's version {} isn't {MARK_VERSION}",
            mark.v
        ));
    }
    Ok(mark)
}

/// The holder's mark, as `source` reads it: `None` when it has none.
pub(crate) fn read_mark(source: &dyn CopySource) -> Result<Option<Mark>, String> {
    match source.get_mark() {
        PointerRead::Missing => Ok(None),
        PointerRead::Bytes(bytes) => parse_mark(&bytes).map(Some),
        PointerRead::Failed(e) => Err(format!("its carry mark can't be read: {e}")),
    }
}

/// Write `mark` in `holder` as koto's own key, then log it, best-effort.
fn write_mark(backend: &Backend, holder: &str, mark: &Mark) -> Result<(), String> {
    let bytes =
        serde_json::to_vec(mark).map_err(|e| format!("the carry mark can't be written: {e}"))?;
    let store: &dyn crate::session::context::ContextStore = backend;
    store
        .add_with_writer(holder, MARK_KEY, &bytes, WRITER_KOTO)
        .map_err(|e| format!("the carry mark can't be written: {e:#}"))?;
    append_to_session_best_effort(backend, holder, &added_event(MARK_KEY, &bytes, WRITER_KOTO));
    Ok(())
}

/// The entries a carry takes and its mark counts: every accepted copy, and
/// every copy of a record whose accepted copies differ. A copy nothing
/// vouches for is neither; one that couldn't be read keeps the holder on
/// its own ([`super::orphaned`]).
pub(crate) fn carried_entries(copies: &read::Copies) -> Vec<&Accepted> {
    let mut out: Vec<&Accepted> = copies.accepted.iter().map(|i| &i.copy).collect();
    for c in &copies.conflicting {
        out.extend(c.copies.iter());
    }
    out
}

// ===== The keeper =====

/// A carry the holder still owes: its area holds more entries than its mark
/// counts at the session now responsible for it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pending {
    /// The session the entries go to.
    pub target: String,
    /// How many entries the area holds.
    pub count: usize,
    /// How many of them the mark counts at that session.
    pub carried: usize,
}

impl Pending {
    /// `holds <n> decision copies not carried up to <target>`: the clause
    /// every report gives after the holder's name.
    pub fn text(&self) -> String {
        let left = self.count.saturating_sub(self.carried);
        format!(
            "holds {left} decision cop{} not carried up to {}",
            if left == 1 { "y" } else { "ies" },
            shown(&self.target)
        )
    }
}

/// What `holder` still owes upward, given `count` entries in its area as
/// `source` reads it. `Ok(None)` when it owes nothing: no entries, no
/// session responsible for it, or a mark that counts them all at that
/// session. `Err` when it can't be told, which keeps the holder. Reads
/// only, and asks who is responsible only when there are entries.
pub(crate) fn pending(
    host: &Backend,
    source: &dyn CopySource,
    holder: &str,
    count: usize,
) -> Result<Option<Pending>, String> {
    if count == 0 {
        return Ok(None);
    }
    let (target, sid) = match reception(host, holder)
        .map_err(|e| format!("the session responsible for it can't be told: {e}"))?
    {
        Reception::Receiving(r) => {
            let sid = receiver_sid(&r);
            (r.receiver, sid)
        }
        Reception::Unreached { .. } | Reception::Unplaced => return Ok(None),
    };
    if target.name == holder {
        return Ok(None);
    }
    let carried = match read_mark(source)? {
        Some(mark) if mark.names(&target, sid.as_deref()) => mark.count,
        _ => 0,
    };
    Ok((carried < count).then_some(Pending {
        target: target.name,
        count,
        carried,
    }))
}

/// How long a carry made on the way to a terminal or a close may spend
/// before it puts nothing more.
pub(crate) const STOP_BUDGET: Duration = Duration::from_secs(5);

/// Carry `holder` up as it stops (its terminal tick, its anchor's close),
/// within [`STOP_BUDGET`], warning on stderr about each entry left behind.
/// Under the local backend a session with nothing in its area makes no read
/// past one directory listing. Under the cloud backend a child's copy is
/// written to the bucket only, so this host's files can't say the area is
/// empty and the carry always reads it. The budget is checked between
/// entries only: the bucket's own request cut-off would stay set for the
/// rest of the command, so one request may run past it. What isn't carried
/// keeps the session.
pub(crate) fn carry_on_stop(backend: &dyn SessionBackend, holder: &str, command: &str) {
    let Some(backend) = backend.as_backend() else {
        return;
    };
    if matches!(backend, Backend::Local(_))
        && !holds_child_copies(&local_of(backend).ctx_path(holder))
    {
        return;
    }
    let until = Instant::now() + STOP_BUDGET;
    let carried = carry_up(backend, holder, &mut Direct(backend), &|| {
        Instant::now() >= until
    });
    warn_uncarried(command, holder, &carried);
}

/// One stderr line per entry `carried` left behind, or one saying why the
/// carry couldn't start; nothing when everything went up.
pub(crate) fn warn_uncarried(command: &str, holder: &str, carried: &Result<Carry, String>) {
    match carried {
        Err(why) => eprintln!(
            "koto: warning: {command}: session {}'s decision copies weren't carried up: {why}; \
             they keep the session until a carry puts them",
            shown(holder)
        ),
        Ok(Carry::Carried(report)) => {
            for (key, why) in &report.failed {
                eprintln!(
                    "koto: warning: {command}: session {}'s entry {key} wasn't carried up to \
                     '{}': {why}; it keeps the session until a carry puts it",
                    shown(holder),
                    shown(&report.target.name)
                );
            }
        }
        Ok(_) => {}
    }
}

/// Whether `holder` has stopped, so what it holds goes up now: its run
/// reached a terminal state, was cancelled or replaced, or it is an anchor
/// a recorded close ended. A session that can't be read counts as still
/// running.
pub(crate) fn stopped(backend: &Backend, holder: &str) -> bool {
    let local = local_of(backend);
    if crate::session::anchor::close_check(local, holder).is_closed() {
        return true;
    }
    let mut templates = TemplateCache::new();
    matches!(
        inventory::inspect(local.base_dir(), holder, &mut templates).status,
        SessionStatus::Terminal | SessionStatus::Cancelled | SessionStatus::Replaced
    )
}

// ===== The writer =====

/// What a carry did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Carry {
    /// No session above the holder is reachable, or it has no position:
    /// nothing is carried and no mark written.
    TopLevel,
    /// The area holds no entry to carry.
    Empty,
    /// The mark already counts every entry at the target: nothing was put.
    UpToDate { target: Place, count: usize },
    /// Entries were put.
    Carried(Report),
}

impl Carry {
    /// The entries that weren't carried, each with why.
    pub(crate) fn failed(&self) -> &[(String, String)] {
        match self {
            Carry::Carried(r) => &r.failed,
            _ => &[],
        }
    }
}

/// What a carry that put entries reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    pub target: Place,
    /// How many entries the area holds.
    pub count: usize,
    /// The keys written in the target (a key already holding the same
    /// bytes isn't one).
    pub written: Vec<String>,
    /// How many entries the target holds now, of this run's: written or
    /// already there.
    pub delivered: usize,
    /// What the mark counts once the run is over.
    pub marked: usize,
    /// Each entry not carried (its key in the holder) with why, the mark's
    /// own write among them under [`MARK_KEY`].
    pub failed: Vec<(String, String)>,
}

/// Carry `holder`'s entries up to the session responsible for it, through
/// `by`, and advance its mark to what the target holds. `late` is asked
/// before each entry; once it answers true nothing more is put, and the
/// entries left are reported as failed. `Err` when the holder's place or
/// area couldn't be read, so nothing was decided.
pub(crate) fn carry_up(
    backend: &Backend,
    holder: &str,
    by: &mut dyn Deliver,
    late: &dyn Fn() -> bool,
) -> Result<Carry, String> {
    let receiving = match reception(backend, holder)? {
        Reception::Receiving(r) => r,
        Reception::Unreached { .. } | Reception::Unplaced => return Ok(Carry::TopLevel),
    };
    if receiving.receiver.name == holder {
        return Ok(Carry::TopLevel);
    }
    let target = receiving.receiver.clone();
    let target_sid = receiver_sid(&receiving);
    let source = read::source_for(backend, holder)?;
    let standing = Standing {
        receiver: holder.to_string(),
        own: crate::decisions::read::read_session(backend, holder),
        host: backend,
    };
    let copies = read::enumerate(source.as_ref(), None, &standing)?;
    let entries = carried_entries(&copies);
    if entries.is_empty() {
        return Ok(Carry::Empty);
    }
    let mark = read_mark(source.as_ref())?;
    let before = mark
        .as_ref()
        .filter(|m| m.names(&target, target_sid.as_deref()))
        .map_or(0, |m| m.count);
    if before >= entries.len() {
        return Ok(Carry::UpToDate {
            target,
            count: entries.len(),
        });
    }

    let aim = Aim {
        receiver: target.clone(),
        position: Some(receiving.position.clone()),
    };
    let mut sender = Sender::new(by);
    let mut report = Report {
        target: target.clone(),
        count: entries.len(),
        written: Vec::new(),
        delivered: 0,
        marked: before,
        failed: Vec::new(),
    };
    for entry in entries {
        if late() {
            report.failed.push((
                entry.key.clone(),
                "the carry's deadline passed before it was put".to_string(),
            ));
            continue;
        }
        let built = CopyKey::parse(&entry.key)
            .map_err(str::to_string)
            .and_then(|key| {
                let bytes = envelope_of(source.as_ref(), &key, entry, &receiving.position)?;
                let t = Target::carried(
                    target.clone(),
                    &receiving.position,
                    &key.decider_session_id,
                    &key.record_id,
                )
                .ok_or_else(|| "its carried key can't be built".to_string())?;
                Ok((t, bytes))
            });
        let (t, bytes) = match built {
            Ok(built) => built,
            Err(why) => {
                report.failed.push((entry.key.clone(), why));
                continue;
            }
        };
        match sender.send(Some(&aim), &t, &bytes) {
            Ok(Sent::Delivered(put)) => {
                report.delivered += 1;
                match put {
                    Put::Written { key } | Put::Suffixed { key } => report.written.push(key),
                    Put::Present { .. } => {}
                }
            }
            Ok(Sent::Refused(why)) => report.failed.push((
                entry.key.clone(),
                format!(
                    "the session it goes to, '{}', doesn't accept it: {why}",
                    shown(&target.name)
                ),
            )),
            Err(why) => report.failed.push((entry.key.clone(), why)),
        }
    }

    // Entries the target took earlier are still there (puts are
    // create-only), so a run that reached fewer never lowers the mark.
    let marked = report.delivered.max(before);
    let unchanged = mark
        .as_ref()
        .is_some_and(|m| m.names(&target, target_sid.as_deref()) && m.count == marked);
    // A target whose session id couldn't be read gets no mark: one without
    // an id would match no reader, and the entries stay owed until a carry
    // that can read it.
    if let (true, false, Some(sid)) = (marked > 0, unchanged, target_sid.as_ref()) {
        let new = Mark {
            v: MARK_VERSION,
            target_prefix: target.prefix.clone(),
            target: target.name.clone(),
            target_session_id: sid.clone(),
            count: marked,
        };
        match write_mark(backend, holder, &new) {
            Ok(()) => report.marked = marked,
            Err(why) => report.failed.push((MARK_KEY.to_string(), why)),
        }
    }
    Ok(Carry::Carried(report))
}

/// The envelope `entry` is carried in from the holder at `via`: the copy's
/// own bytes wrapped, or an envelope's rewrapped, with the body of the link
/// or pointer the holder vouches for its sender by.
pub(super) fn envelope_of(
    source: &dyn CopySource,
    key: &CopyKey,
    entry: &Accepted,
    via: &Holder,
) -> Result<Vec<u8>, String> {
    let raw = source
        .get_copy(key)?
        .ok_or_else(|| "it was listed and then couldn't be found".to_string())?;
    envelope_from(source, key, &raw, &entry.child, via)
}

/// [`envelope_of`] for the copy `raw` already read from `key`, sent by
/// `sender`: the successor's start-copy and the writer's fence re-check
/// both build their envelope here, so the two build the same bytes for one
/// copy.
pub(super) fn envelope_from(
    source: &dyn CopySource,
    key: &CopyKey,
    raw: &[u8],
    sender: &Holder,
    via: &Holder,
) -> Result<Vec<u8>, String> {
    let vouched = voucher_body(source, sender)?;
    let envelope = match key.carrier_session_id {
        None => Envelope::wrap(raw, via.clone(), vouched)?,
        Some(_) => parse_envelope(raw)?.rewrap(via.clone(), vouched)?,
    };
    envelope.to_bytes()
}

/// The body the holder vouches for `sender` by: its delivery link when one
/// names it, else its children pointer. Always in that order, since a link
/// is never rewritten while a pointer may be written later, so a carry run
/// again builds the same bytes and adds no second copy.
fn voucher_body(source: &dyn CopySource, sender: &Holder) -> Result<PointerBody, String> {
    let (prefix, name, sid) = (&sender.prefix, &sender.name, &sender.session_id);
    let naming = |read: PointerRead| match read {
        PointerRead::Bytes(bytes) => match parse_pointer_body(&bytes) {
            Ok(body) if &body.holder_session_id == sid => Ok(Some(body)),
            Ok(_) => Ok(None),
            Err(e) => Err(format!("its voucher can't be used: {e}")),
        },
        PointerRead::Missing => Ok(None),
        PointerRead::Failed(e) => Err(format!("its voucher can't be read: {e}")),
    };
    if let Some(body) = naming(source.get_link(prefix, name, sid))? {
        return Ok(body);
    }
    naming(source.get_pointer(prefix, name))?
        .ok_or_else(|| "nothing it is held by vouches for its sender any more".to_string())
}
