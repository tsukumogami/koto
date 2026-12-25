//! The questions of other sessions that wait on a session under the path:
//! first addressed to it, passed up to it or carried to it.
//!
//! Only the raiser's own records say who a question was first addressed to,
//! and only the records of whoever moved it say where it went, in
//! `koto/aimed/<raiser's session id>/` of any session. Nothing else says so
//! for sure: the path index has a row for the first address alone, and can
//! miss that one, and a session may ask one it has no other tie to. So every
//! session holding decision areas is read, by either route.
//!
//! What a record says is taken as written. Whether a pass-up still stands,
//! or the question is still open, is for the rules in [`super`], which read
//! every session holding a later record about it.
//!
//! When a session's records can't be read, what they would have said isn't
//! known, so the path isn't released on them. The line for that starts with
//! the session's name: `Answer::line` cuts a long line at its end, and the
//! name is what somebody needs to find the damage.
//!
//! `koto session replace` seals a session and copies its records to a
//! successor. A record of the sealed one is left out only when a successor
//! here holds the same bytes; every other one is read like any session's. And
//! a log that is gone, or gives another id, hides no record: who recorded one
//! is taken from the record too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{absent, by_id, leads_nowhere, local_of, Key, Reads, Refused};
use crate::decisions::body::{DecisionBody, Recipient, MAX_BODY_BYTES};
use crate::decisions::children::orphaned::what_of;
use crate::decisions::questions;
use crate::decisions::read::{self, Entry};
use crate::decisions::store::{Area, Found, Listing};
use crate::decisions::{AIMED_AREA, COPIES_AREA, DECISIONS_AREA, FORMAT_VERSION};

/// A session or anchor under the path, the identity of a question that keeps
/// it, what the question is, and a session outside the path that holds it.
type Waiting = (String, String, &'static str, String);

/// The questions found, and what kept others from being found.
#[derive(Default)]
pub(super) struct Asked {
    /// The questions that wait on somebody under the path, and those a
    /// session there asked that only the one it replaced still holds.
    pub(super) waiting: BTreeSet<Waiting>,
    /// The sessions whose records may hide such a question, each with the
    /// line that says so.
    pub(super) doubts: Vec<(String, String)>,
}

/// The sessions in `base` that hold a decision area, or may: one whose areas
/// can't be looked at is listed too, for its read to say why. Both routes
/// take this list, so neither misses records the other reads. With the index
/// `judge_items` adds the raisers in its rows: one that lost its areas since
/// can only make the answer more careful. A session with `koto/packs/` alone
/// isn't in the list: no question is kept there. Nothing is opened here.
pub(super) fn holding_records(base: &Path) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(base)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // koto's staging directories have names no session can.
        if crate::session::validate::validate_session_id(&name).is_err() || entry.path().is_file() {
            continue;
        }
        let ctx = entry.path().join("ctx");
        // Through a link to nothing every area is "not found", so what isn't
        // there is told from what a link hides. koto takes no link for
        // `koto`, and one to a folder without areas, such as the mount point
        // of a disk that isn't mounted, hides as much.
        let hidden = match std::fs::symlink_metadata(ctx.join("koto")) {
            Err(e) if absent(&e) => leads_nowhere(&ctx),
            Ok(m) => m.file_type().is_symlink(),
            Err(_) => false,
        };
        let holds = hidden
            || [DECISIONS_AREA, AIMED_AREA, COPIES_AREA].iter().any(
                |area| !matches!(std::fs::symlink_metadata(ctx.join(area)), Err(e) if absent(&e)),
            );
        if holds {
            out.push(name);
        }
    }
    Ok(out)
}

/// The session or anchor a typed recipient names.
fn name_in(recipient: &str) -> Option<String> {
    match Recipient::parse(recipient) {
        Recipient::Session(n) | Recipient::Anchor(n) => Some(n),
        _ => None,
    }
}

/// The subject field in which a record of `kind` names who a question waits
/// on, for the kinds that do.
fn names_in(kind: &str) -> Option<&'static str> {
    match kind {
        "escalate" | "readdress" => Some("recipient"),
        "carried" => Some("to"),
        _ => None,
    }
}

/// The session or anchor `body` makes a question wait on, and the question.
fn waits_on(body: &DecisionBody) -> Option<(String, Key)> {
    let to = name_in(questions::subject_str(body, names_in(&body.kind)?)?)?;
    let question = if body.kind == "escalate" {
        (body.session.id.clone(), body.id.clone())
    } else {
        let t = body.target.as_ref()?;
        (t.id.clone(), t.decision.clone())
    };
    Some((to, question))
}

/// The sessions and anchors the refused record in `file` may make a question
/// wait on, or `None` when it can't be taken at its word: bytes that aren't
/// JSON, a format version koto doesn't know, a body over the size limit, an
/// id other than its file name, no kind, or a record that should name
/// somebody and doesn't. A kind koto doesn't know counts for whoever it names
/// in either field.
pub(super) fn may_name(file: &Found) -> Option<BTreeSet<String>> {
    let bytes = file.bytes.as_ref()?.as_ref().ok()?;
    if bytes.len() > MAX_BODY_BYTES {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if body["v"].as_u64() != Some(u64::from(FORMAT_VERSION))
        || body["id"].as_str() != Some(file.name.as_str())
    {
        return None;
    }
    if let Some(field) = names_in(body["kind"].as_str()?) {
        body["subject"][field].as_str()?;
    }
    let fields = ["recipient", "to"].into_iter();
    let named = fields.filter_map(|f| body["subject"][f].as_str());
    Some(named.filter_map(name_in).collect())
}

/// Whether a record that may name `names` may name one of `under`: one that
/// can't be taken at its word may name anybody.
fn names_one(names: Option<&BTreeSet<String>>, under: &BTreeSet<&str>) -> bool {
    names.is_none_or(|names| names.iter().any(|n| under.contains(n.as_str())))
}

/// The session id the record in `file` gives for the session that recorded
/// it, whether or not koto takes the record.
pub(super) fn recorder_of(file: &Found) -> Option<String> {
    let bytes = file.bytes.as_ref()?.as_ref().ok()?;
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    body["session"]["id"].as_str().map(str::to_string)
}

/// Read `outside`, sessions not under the path, for the questions that wait
/// on one of `under`. A question held by a session under the path isn't
/// given: it keeps the path as that session's own. `keeps` gives, for each
/// session whose own questions keep the path, the sessions there they keep:
/// itself, or later members of its run.
pub(super) fn look(
    reads: &mut Reads,
    under: &BTreeSet<&str>,
    keeps: &BTreeMap<String, BTreeSet<String>>,
    outside: &BTreeSet<String>,
) -> Asked {
    let mut asked = Asked::default();
    for s in outside {
        let doubt = match reads.entries(s).map(|_| ()) {
            Ok(()) => reads.hidden_name(s, under),
            Err(_) if reads.sealed.contains_key(s) => {
                // A successor goes on with what the sealed session asked, so a
                // question it lost keeps its directory as one it holds would.
                let heirs = reads.read_replaced(s);
                let kept = heirs.iter().filter_map(|h| keeps.get(h)).flatten();
                let kept: BTreeSet<&String> = kept.collect();
                for to in &kept {
                    asked.waiting.extend(reads.questions_of(s, to));
                }
                if kept.is_empty() {
                    reads.hidden_name(s, under)
                } else {
                    // Any record the successor lacks may be its question.
                    reads.refused_line(s, |_| true)
                }
            }
            Err(why) => Some(why),
        };
        asked.doubts.extend(doubt.map(|why| (s.clone(), why)));
    }
    // A session under the path may have passed a question on to another one
    // there. Such a record is about a question nothing else ties to the path.
    for s in under {
        let doubt = reads.hidden_name(s, under);
        asked.doubts.extend(doubt.map(|why| (s.to_string(), why)));
    }

    let mut held: BTreeMap<Key, Vec<(&'static str, &String)>> = BTreeMap::new();
    let mut known: BTreeSet<Key> = BTreeSet::new();
    let mut moved: BTreeSet<(String, Key)> = BTreeSet::new();
    for (holder, entries) in &reads.entries {
        for e in entries.iter().flatten() {
            let Entry::Decision(b) = e else { continue };
            let key = (b.session.id.clone(), b.id.clone());
            if questions::is_question(b) {
                held.entry(key.clone())
                    .or_default()
                    .push((what_of(b), holder));
            }
            known.insert(key);
            moved.extend(waits_on(b).filter(|(to, _)| under.contains(to.as_str())));
        }
    }
    let mut missing: Vec<(String, Key)> = Vec::new();
    for (to, key) in moved {
        match held.get(&key) {
            Some(holders) => {
                let outside = holders.iter().filter(|(_, h)| !under.contains(h.as_str()));
                asked.waiting.extend(outside.map(|(what, h)| {
                    let identity = format!("{}/{}", key.0, key.1);
                    (to.clone(), identity, *what, (*h).clone())
                }));
            }
            // A decision that isn't a question waits on nobody.
            None if known.contains(&key) => {}
            None => missing.push((to, key)),
        }
    }
    // The session that asked is here, but not what it asked. One that isn't
    // here at all is as gone as a question addressed to the session directly
    // would be; the copy its removal left counts where that is held.
    for (to, key) in missing {
        if let Some(s) = reads.holding(&key.0).into_iter().next() {
            let why = format!(
                "session {s} has no readable question {}, which was passed on to {to}; restore it",
                key.1
            );
            asked.doubts.push((s, why));
        } else if let Some(s) = reads.astray(&key) {
            let why = format!(
                "session {s} may hold decision {}, a question passed on to {to}, but koto \
                 can't take it as its own; restore its log and that decision",
                key.1
            );
            asked.doubts.push((s, why));
        }
    }
    asked
}

impl Reads<'_> {
    /// The sessions here that hold the records of session id `id`, under
    /// whatever name.
    fn holding(&mut self, id: &str) -> Vec<String> {
        let backend = self.backend;
        let holders = self.holders.get_or_insert_with(|| by_id(backend));
        holders.get(id).cloned().unwrap_or_default()
    }

    /// A session here that may hold the decision `key`, though koto refuses
    /// the record there. The record names the session id it was made under,
    /// so a log that is gone, or a header that gives another id, hides
    /// nothing. In a session whose own id can't be read, a refused record of
    /// that number counts when it gives no id either.
    fn astray(&self, key: &Key) -> Option<String> {
        let mut holders = self.refused.iter().filter(|(s, records)| {
            let mut own = records
                .iter()
                .filter(|r| !r.copied && r.id.as_ref() == Some(&key.1));
            own.any(|r| {
                let gives_none = r.recorders.is_empty() || r.recorders.contains(&None);
                r.recorders.contains(&Some(key.0.clone()))
                    || gives_none && read::local_session_id(self.backend, s).is_none()
            })
        });
        holders.next().map(|(s, _)| s.clone())
    }

    /// Read those records of `session`, which `koto session replace` sealed,
    /// that no successor here holds as they were, like the records of any
    /// other session. Those are all of them once the successor is gone, and
    /// when the replace was stopped before there was one. Gives the
    /// successors.
    fn read_replaced(&mut self, session: &str) -> Vec<String> {
        let mut found = self.sealed.get(session).cloned().unwrap_or_default();
        let heirs = self.heirs(session);
        for heir in &heirs {
            let ctx = local_of(self.backend).ctx_path(heir);
            let there = crate::decisions::store::list_local(&ctx).found;
            // A replace carries the files over as they are.
            let held = |f: &Found| {
                matches!(f.bytes, Some(Ok(_)))
                    && there.iter().any(|g| g.name == f.name && g.bytes == f.bytes)
            };
            found.retain(|f| !held(f));
        }
        let listing = Listing {
            found,
            problem: None,
        };
        let entries = self.read_listed(session, listing);
        self.entries.insert(session.to_string(), Ok(entries));
        heirs
    }

    /// The sessions here that took over the records of `session`, which was
    /// sealed: those that say they hold its id, and whose own records can be
    /// listed. Its records give that id too, so its log isn't needed. A
    /// session that was itself replaced since is none.
    pub(super) fn heirs(&mut self, session: &str) -> Vec<String> {
        let backend = self.backend;
        let mut ids: BTreeSet<String> = read::local_session_id(backend, session)
            .into_iter()
            .collect();
        let sealed = self.sealed.get(session).into_iter().flatten();
        // One in `koto/copies/` was recorded by somebody else.
        let recorded = sealed.filter(|f| !matches!(f.area, Area::Copies(_)));
        ids.extend(recorded.filter_map(recorder_of));
        let mut heirs: BTreeSet<String> = BTreeSet::new();
        for id in &ids {
            heirs.extend(self.holding(id));
        }
        heirs.retain(|s| {
            let ctx = local_of(backend).ctx_path(s);
            s != session && crate::decisions::store::list_local(&ctx).problem.is_none()
        });
        heirs.into_iter().collect()
    }

    /// The questions read in `session` as ones that keep `to`: a successor of
    /// `session` that asked for `to` lacks them.
    fn questions_of(&self, session: &str, to: &str) -> Vec<Waiting> {
        let read = self.entries.get(session).into_iter().flatten().flatten();
        read.filter_map(|e| match e {
            Entry::Decision(b) if questions::is_question(b) => Some((
                to.to_string(),
                questions::identity(b),
                what_of(b),
                session.to_string(),
            )),
            _ => None,
        })
        .collect()
    }

    /// The sessions holding a record koto refuses that the session with id
    /// `id` made, by what the record says.
    pub(super) fn refused_from(&self, id: &str) -> Vec<String> {
        let id = Some(id.to_string());
        let holds = |records: &[Refused]| {
            let mut own = records.iter().filter(|r| !r.copied);
            own.any(|r| r.recorders.contains(&id))
        };
        let holders = self.refused.iter().filter(|(_, records)| holds(records));
        holders.map(|(s, _)| s.clone()).collect()
    }

    /// The line for a record of `session`'s that koto refuses and that may
    /// make a question wait on one of `under`. One from a reserved area,
    /// which is read here only for a session under the path, is about the
    /// question copied there, and the rules in [`super`] judge that. What a
    /// replace copied into `koto/copies/` is a record like any other.
    fn hidden_name(&self, session: &str, under: &BTreeSet<&str>) -> Option<String> {
        self.refused_line(session, |r| names_one(r.names.as_ref(), under))
    }

    /// The line for the first record of `session`'s own that koto refuses and
    /// that `counts`.
    fn refused_line(&self, session: &str, counts: impl Fn(&Refused) -> bool) -> Option<String> {
        let mut records = self.refused.get(session)?.iter();
        let r = records.find(|r| !r.copied && counts(r))?;
        // A file whose name isn't a decision id: the reason starts with it.
        let Some(which) = r.id.as_deref() else {
            return Some(format!(
                "session {session} holds a file koto can't take for a decision; move it away: {}",
                r.reason
            ));
        };
        let helps = if r.newer {
            "a newer koto may read it"
        } else {
            "restore it"
        };
        Some(format!(
            "session {session}'s decision {which} can't be read, so who it asks isn't known; \
             {helps}: {}",
            r.reason
        ))
    }
}
