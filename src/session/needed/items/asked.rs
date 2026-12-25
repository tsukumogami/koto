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

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{absent, by_id, leads_nowhere, local_of, Key, Reads, Refused};
use crate::decisions::body::{DecisionBody, Recipient, MAX_BODY_BYTES};
use crate::decisions::children::orphaned::what_of;
use crate::decisions::questions;
use crate::decisions::read::{self, Entry};
use crate::decisions::store::{Found, Listing};
use crate::decisions::{AIMED_AREA, COPIES_AREA, DECISIONS_AREA, FORMAT_VERSION};

/// The questions found, and what kept others from being found.
#[derive(Default)]
pub(super) struct Asked {
    /// Each session or anchor under the path a question names, with the
    /// question's identity, what it is, and a session outside the path that
    /// holds it.
    pub(super) waiting: BTreeSet<(String, String, &'static str, String)>,
    /// The sessions whose records may hide such a question, each with the
    /// line that says so.
    pub(super) doubts: Vec<(String, String)>,
}

/// The sessions in `base` that hold a decision area, or may: one whose areas
/// can't be looked at is listed too, for its read to say why. Nothing is
/// opened here.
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
        // there is told from what a link hides.
        let koto = ctx.join("koto");
        let hidden = match std::fs::symlink_metadata(&koto) {
            Err(e) if absent(&e) => leads_nowhere(&ctx),
            Ok(m) if m.file_type().is_symlink() => leads_nowhere(&koto),
            _ => false,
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
/// id other than its file name, or a record that should name somebody and
/// doesn't. A kind koto doesn't know counts for whoever it names in either
/// field.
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

/// Whether the record in `file` may open again a question that reads closed:
/// a reversal, or an answer later than the one a question was settled on.
fn may_reopen(file: &Found) -> bool {
    let bytes = file.bytes.as_ref().and_then(|b| b.as_ref().ok());
    bytes
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
        .is_none_or(|body| matches!(body["kind"].as_str(), Some("answer" | "reverse") | None))
}

/// Read `outside`, sessions not under the path, for the questions that wait
/// on one of `under`. A question held by a session under the path isn't
/// given: it keeps the path as that session's own.
pub(super) fn look(reads: &mut Reads, under: &BTreeSet<&str>, outside: &BTreeSet<String>) -> Asked {
    let mut asked = Asked::default();
    for s in outside {
        let doubt = match reads.entries(s).map(|_| ()) {
            Ok(()) => reads.hidden_name(s, under),
            Err(_) if reads.read_sealed(s) => reads.hidden_name(s, under),
            Err(_) if reads.sealed.contains_key(s) => reads.not_carried_over(s, under),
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
        } else if let Some(s) = reads.unnamed_with(&key.1) {
            let why = format!(
                "session {s} has no readable log or decision {}, which may be the \
                 question passed on to {to}; restore both",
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

    /// A session here whose id can't be read, holding a record `id` of its
    /// own that koto refuses.
    fn unnamed_with(&self, id: &str) -> Option<String> {
        let refused = |r: &Refused| !r.copied && r.id.as_deref() == Some(id);
        let mut holders = self.refused.iter().filter(|(_, r)| r.iter().any(refused));
        holders
            .find(|(s, _)| read::local_session_id(self.backend, s).is_none())
            .map(|(s, _)| s.clone())
    }

    /// Read what `session` held when `koto session replace` sealed it, once
    /// the replace is finished and only sessions replaced themselves hold its
    /// records: its successor was removed, as a finished run is. What it asked
    /// is then judged like any other session's. False, with nothing read,
    /// otherwise. A finished replace has moved it aside, to `<name>_r<k>`.
    fn read_sealed(&mut self, session: &str) -> bool {
        let Some(found) = self.sealed.get(session).cloned() else {
            return false;
        };
        let aside = crate::session::links::supersede_fence(self.backend, session)
            .and_then(|f| Some(session.strip_prefix(&f.by)?.starts_with("_r")));
        let Some(id) = read::local_session_id(self.backend, session) else {
            return false;
        };
        let backend = self.backend;
        let live = |s: &String| {
            let dir = crate::session::SessionBackend::session_dir(backend, s);
            !crate::session::tombstone::is_replaced(&dir, s)
        };
        if aside != Some(true) || self.holding(&id).iter().any(live) {
            return false;
        }
        let listing = Listing {
            found,
            problem: None,
        };
        let entries = self.read_listed(session, listing);
        self.entries.insert(session.to_string(), Ok(entries));
        self.unsealed.insert(session.to_string());
        true
    }

    /// The line for a record of `session`'s that koto refuses and that may
    /// make a question wait on one of `under`. One from a reserved area,
    /// which is read here only for a session under the path, is about the
    /// question copied there, and the rules in [`super`] judge that. What a
    /// replace copied into `koto/copies/` is a record like any other.
    fn hidden_name(&self, session: &str, under: &BTreeSet<&str>) -> Option<String> {
        let may = |r: &&Refused| !r.copied && names_one(r.names.as_ref(), under);
        let r = self.refused.get(session)?.iter().find(may)?;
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

    /// The line for `session`, which `koto session replace` sealed, unless a
    /// session here that can be read holds every record of it that may make a
    /// question wait on one of `under`, or open one again. A replace carries
    /// the files over as they are, so they are compared byte for byte. When
    /// one that can be read lacks some, the line names the first. With none
    /// here, what may open a question again is [`Reads::damage`]'s to tell.
    fn not_carried_over(&mut self, session: &str, under: &BTreeSet<&str>) -> Option<String> {
        let backend = self.backend;
        let others = read::local_session_id(backend, session)
            .map(|id| self.holding(&id))
            .unwrap_or_default();
        let sealed = self.sealed.get(session)?;
        let names = |f: &Found| names_one(may_name(f).as_ref(), under);
        let mut lacking = None;
        for s in others.iter().filter(|s| *s != session) {
            let listing = crate::decisions::store::list_local(&local_of(backend).ctx_path(s));
            if listing.problem.is_some() {
                continue;
            }
            let held = |f: &Found| {
                let mut there = listing.found.iter();
                matches!(f.bytes, Some(Ok(_)))
                    && there.any(|g| g.name == f.name && g.bytes == f.bytes)
            };
            let matters = |f: &&Found| !held(f) && (names(f) || may_reopen(f));
            let lost = sealed.iter().find(matters)?;
            lacking.get_or_insert((s, &lost.name));
        }
        if lacking.is_none() && !sealed.iter().any(names) {
            return None;
        }
        Some(match lacking {
            Some((s, id)) => format!(
                "session {session} was replaced, and its decision {id} isn't in its successor \
                 {s} as it was; restore it there"
            ),
            None => format!(
                "session {session} was replaced, and no session here is known to hold its \
                 decisions; finish the replace or restore its successor"
            ),
        })
    }
}
