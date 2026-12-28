//! The decision index's maps, its lookups and R19's race over them.
//!
//! [`Maps`] holds every session read, and the readable reversals, answers
//! and pass-ups among them keyed by the decision they are aimed at.
//! [`QuestionIndex`] gives the lookups the question rules read through.
//! koto's `Index` and the reader's lazy index each hold a [`Maps`] and
//! implement [`QuestionIndex`] with their own need-hooks, which note what
//! a lookup asked for beyond what the index holds.

use std::collections::{BTreeMap, BTreeSet};

use super::body::DecisionBody;
use super::decider::Decider;
use super::entry::Entry;

/// R19's order: time, then the reverser's session name, then id, then the
/// holding session so the order is total. The reverser is the session the
/// decider entered through, which differs from the holder when the
/// reversal sits in the reverser's anchor (R4). Times compare as strings,
/// which orders them correctly only because every writer stamps
/// fixed-width RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
fn race_key(b: &DecisionBody) -> (&str, &str, &str, &str) {
    (&b.time, reverser_of(b), &b.id, &b.session.name)
}

/// The reverser's session: the one the decider entered through, or the
/// holding session when the body names none.
fn reverser_of(b: &DecisionBody) -> &str {
    match entered_through(&b.decider) {
        "" => &b.session.name,
        entered => entered,
    }
}

/// Why `lost` lost to `winner`, for the refusal's message.
pub fn lost_message(lost: &DecisionBody, winner: &DecisionBody) -> String {
    let why = if winner.time != lost.time {
        "was recorded earlier"
    } else if reverser_of(winner) != reverser_of(lost) {
        "has the same time and a reverser session name that sorts first"
    } else {
        "has the same time and reverser and an id that sorts first"
    };
    format!(
        "reversal {}:{} lost to {}:{}, which {why}",
        lost.session.name, lost.id, winner.session.name, winner.id
    )
}

/// The reversal that wins R19's race among `reversals`.
pub fn winner<'a>(
    reversals: impl IntoIterator<Item = &'a DecisionBody>,
) -> Option<&'a DecisionBody> {
    reversals
        .into_iter()
        .min_by(|a, b| race_key(a).cmp(&race_key(b)))
}

/// Whether `a` and `b` are one decision. Sessions are told apart by id: one
/// moved aside and the one that took its name both hold decisions recorded
/// under that name, with the same decision ids.
pub fn same(a: &DecisionBody, b: &DecisionBody) -> bool {
    a.session.id == b.session.id && a.id == b.id
}

/// The session a decider entered through: the deciding session for a
/// session, the session that ran a check, a person's entering session.
pub fn entered_through(decider: &Decider) -> &str {
    match decider {
        Decider::Session { session, .. } | Decider::Check { session, .. } => &session.value,
        Decider::Person { entering, .. } => &entering.session.value,
    }
}

/// Whether `body` sits in a fenced session whose marker's
/// `decisions_through` is below its id, or is `null` (R37). Decision ids
/// are fixed-width digits, so their byte order is the order a session
/// recorded them in. `cutoffs` is keyed as [`Maps::cutoffs`] says.
///
/// A body an import or a replace carried in has an older session id, so it
/// finds no cutoff here. It needs none: it was there when the session was
/// fenced, so `decisions_through` covers it, and an import refuses a source
/// that is already fenced. A command that carries decisions out of a fenced
/// session would have to add the cutoff under their id too.
fn past_cutoff(cutoffs: &BTreeMap<String, Option<String>>, body: &DecisionBody) -> bool {
    cutoffs
        .get(&body.session.id)
        .or_else(|| cutoffs.get(&body.session.name))
        .is_some_and(|through| through.as_deref().is_none_or(|t| body.id.as_str() > t))
}

/// The reads a lazy index's lookups asked for and it didn't hold.
#[derive(Debug, Default, Clone)]
pub struct Asked {
    pub sessions: BTreeSet<String>,
    pub targets: BTreeSet<String>,
    pub all: bool,
}

impl Asked {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.targets.is_empty() && !self.all
    }
}

/// Every session read, and the readable reversals and answers among them
/// keyed by `(target session id, decision id)`.
pub struct Maps {
    pub sessions: BTreeMap<String, Vec<Entry>>,
    pub reversals: BTreeMap<(String, String), Vec<DecisionBody>>,
    pub answers: BTreeMap<(String, String), Vec<DecisionBody>>,
    pub readdresses: BTreeMap<(String, String), Vec<DecisionBody>>,
    /// The lifecycle entries (`carried`, `moot`, `settled-on-intent`).
    pub lifecycle: BTreeMap<(String, String), Vec<DecisionBody>>,
    /// Each fenced session's `decisions_through` (R37), by session id, or by
    /// name when its id can't be read. A name alone isn't enough: after a
    /// move aside, two sessions hold decisions recorded under one name.
    pub cutoffs: BTreeMap<String, Option<String>>,
    /// Every absorbed session id and who holds it now, under the claim
    /// rules ([`super::claims::resolve`]), so a lookup of an old id needs
    /// no full scan. Empty until the index builder sets it.
    pub claims: BTreeMap<String, super::claims::IdClaim>,
}

impl Maps {
    /// The maps over sessions already read, with the `decisions_through`
    /// of each fenced one. A decision past its session's cutoff is never
    /// counted as a reversal.
    pub fn new(
        sessions: BTreeMap<String, Vec<Entry>>,
        cutoffs: BTreeMap<String, Option<String>>,
    ) -> Self {
        let mut reversals: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        let mut answers: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        let mut readdresses: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        let mut lifecycle: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        for entries in sessions.values() {
            for entry in entries {
                let Entry::Decision(b) = entry else { continue };
                if past_cutoff(&cutoffs, b) {
                    continue;
                }
                let Some(t) = &b.target else { continue };
                let into = match b.kind.as_str() {
                    "reverse" => &mut reversals,
                    "answer" => &mut answers,
                    "readdress" if b.outcome == "passed" => &mut readdresses,
                    "carried" | "moot" | "settled-on-intent" => &mut lifecycle,
                    _ => continue,
                };
                into.entry((t.id.clone(), t.decision.clone()))
                    .or_default()
                    .push((**b).clone());
            }
        }
        Self {
            sessions,
            reversals,
            answers,
            readdresses,
            lifecycle,
            cutoffs,
            claims: BTreeMap::new(),
        }
    }

    /// These maps with the absorbed-id `claims` the builder resolved.
    pub fn with_claims(mut self, claims: BTreeMap<String, super::claims::IdClaim>) -> Self {
        self.claims = claims;
        self
    }
}

/// The lookups over an index's [`Maps`]. Each one notes, through the
/// index's need-hooks, what it asked for, so a lazy index can read that
/// and ask again.
pub trait QuestionIndex {
    fn maps(&self) -> &Maps;

    /// Note that a lookup needed `session` read in full; whether it is
    /// already, so that what the lookup didn't find there isn't there.
    fn need_session(&self, session: &str) -> bool;

    /// Note that a lookup needed every record aimed at `target` (a session
    /// id), wherever it is held; whether they are all read already.
    fn need_target(&self, target: &str) -> bool;

    /// Note that a lookup needed every session read in full.
    fn need_all(&self);

    /// Whether `body` was written in a fenced session after its fence, by
    /// the marker's `decisions_through` (R37).
    fn after_fence(&self, body: &DecisionBody) -> bool {
        past_cutoff(&self.maps().cutoffs, body)
    }

    /// The decision `id` in `session` as the scan read it.
    fn find(&self, session: &str, id: &str) -> Option<&Entry> {
        let entries = self.maps().sessions.get(session)?;
        self.need_session(session);
        entries.iter().find(|e| match e {
            Entry::Decision(b) => b.id == id,
            Entry::Unreadable { id: Some(i), .. } => i == id,
            Entry::Unreadable { id: None, .. } => false,
        })
    }

    /// Every reversal aimed at decision `id` of the session whose id is
    /// `session_id`.
    fn reversals_of(&self, session_id: &str, id: &str) -> &[DecisionBody] {
        self.need_target(session_id);
        self.maps()
            .reversals
            .get(&(session_id.to_string(), id.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Every `answer` aimed at decision `id` of the session whose id is
    /// `session_id`, whatever its outcome (`answered`, `settled` or
    /// `withdrawn`) and wherever it was recorded, a copy held in several
    /// sessions once per holder, earliest first by time, then the
    /// recording session's name, then id. Whether each counts, and which
    /// one is in effect, is the question rules' `resolve` to say.
    fn answers_of(&self, session_id: &str, id: &str) -> Vec<&DecisionBody> {
        self.need_target(session_id);
        let mut out: Vec<&DecisionBody> = self
            .maps()
            .answers
            .get(&(session_id.to_string(), id.to_string()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
        });
        out
    }

    /// The sessions whose directories this scan read `body` from: its
    /// recording session, and any copy of it this host holds.
    fn holders(&self, body: &DecisionBody) -> Vec<&str> {
        // A copy of an aimed body sits under `koto/aimed/<target id>/` in
        // every holder, so its target's sweep finds them all; any other
        // body may be held anywhere.
        match &body.target {
            Some(t)
                if matches!(
                    body.kind.as_str(),
                    "reverse" | "answer" | "readdress" | "carried" | "moot" | "settled-on-intent"
                ) =>
            {
                self.need_target(&t.id);
            }
            _ => self.need_all(),
        }
        let maps = self.maps();
        let mut out: Vec<&str> = maps
            .sessions
            .iter()
            .filter_map(|(name, entries)| {
                let held = entries.iter().find_map(|e| match e {
                    Entry::Decision(b) if b.session.id == body.session.id && b.id == body.id => {
                        Some(b)
                    }
                    _ => None,
                })?;
                // A record another session made, aimed at an id the holder
                // absorbed, is a copy a replace filed under the holder's
                // `koto/copies/<recorder id>/`: it stands for its recorder's
                // own record.
                let copied = name != &held.session.name
                    && held.target.as_ref().is_some_and(|t| {
                        matches!(
                            maps.claims.get(&t.id),
                            Some(super::claims::IdClaim::Held(h)) if h == name
                        )
                    });
                Some(if copied {
                    held.session.name.as_str()
                } else {
                    name.as_str()
                })
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Every `passed` pass-up aimed at decision `id` of the session whose
    /// id is `session_id`, wherever it was recorded, earliest first by
    /// time, then the recording session's name, then id: the order the
    /// addressee history is built in.
    fn readdresses_of(&self, session_id: &str, id: &str) -> Vec<&DecisionBody> {
        self.need_target(session_id);
        let mut out: Vec<&DecisionBody> = self
            .maps()
            .readdresses
            .get(&(session_id.to_string(), id.to_string()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
        });
        out
    }

    /// Every lifecycle entry (`carried`, `moot`, `settled-on-intent`) aimed
    /// at decision `id` of the session whose id is `session_id`, wherever it
    /// was recorded, earliest first by time, then the recording session's
    /// name, then id. Whether each counts is the question rules' to say.
    fn lifecycle_of(&self, session_id: &str, id: &str) -> Vec<&DecisionBody> {
        self.need_target(session_id);
        let mut out: Vec<&DecisionBody> = self
            .maps()
            .lifecycle
            .get(&(session_id.to_string(), id.to_string()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
        });
        out
    }

    /// The entries the scan read from local session directory `session`;
    /// on a lazy index, what it has read so far, that session read in
    /// full on its next pass.
    fn session_entries(&self, session: &str) -> Option<&Vec<Entry>> {
        self.need_session(session);
        self.maps().sessions.get(session)
    }

    /// Every session the scan read, with its entries; on a lazy index,
    /// what it has read so far, all of it read in full on its next pass.
    fn sessions(&self) -> &BTreeMap<String, Vec<Entry>> {
        self.need_all();
        &self.maps().sessions
    }

    /// The reversal of `session_id`'s decision `id` that wins R19's race.
    fn winner_of(&self, session_id: &str, id: &str) -> Option<&DecisionBody> {
        winner(self.reversals_of(session_id, id))
    }

    /// A readable decision's status (PRD Terms).
    fn status(&self, body: &DecisionBody) -> &'static str {
        if self.after_fence(body) {
            return "refused";
        }
        match body.kind.as_str() {
            "refused" => "refused",
            "reverse" => {
                let won = body
                    .target
                    .as_ref()
                    .and_then(|t| self.winner_of(&t.id, &t.decision))
                    .is_none_or(|w| same(w, body));
                if won {
                    "in-effect"
                } else {
                    "refused"
                }
            }
            _ if self.winner_of(&body.session.id, &body.id).is_some() => "reversed",
            _ => "in-effect",
        }
    }
}
