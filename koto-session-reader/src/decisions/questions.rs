//! The question rules: the addressee history, which entries aimed at a
//! question count, and which one is in effect ([`resolve`]).
//!
//! The rules read the store through two traits. [`QuestionIndex`] gives
//! the decision lookups; [`QuestionHost`] gives the two host reads they
//! need beyond it: the earlier members of a session's run, and whether
//! this host verified a person's answer. koto implements both over its
//! index and backend; the reader implements them over its lazy index and
//! its own local reads.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::body::{BasisRef, DecisionBody, Recipient, Target};
use super::decider::Decider;
use super::entry::Entry;
use super::index::QuestionIndex;

/// The host reads the question rules make beyond the index.
pub trait QuestionHost {
    /// The earlier members of `session`'s run: the sessions it continues
    /// through a confirmed succession, nearest first.
    fn run_predecessors(&self, session: &str) -> Vec<String>;

    /// Whether this host checked the prompt of answer `body`, as held in
    /// session `holder`'s directory.
    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool;
}

/// The index the rules read through.
pub type Index = dyn QuestionIndex;

/// The host the rules read through.
pub type Backend = dyn QuestionHost;

/// Why an entry aimed at a question doesn't count.
pub mod reasons {
    /// A session's answer from a session that isn't, and doesn't
    /// continue, the session or anchor the question waits on now.
    pub const NOT_ADDRESSEE: &str = "not_addressee";
    /// A session's answer to a question that waits on a person now.
    pub const WAITS_ON_PERSON: &str = "waits_on_person";
    /// A settle or a withdrawal recorded outside the raiser and the
    /// sessions continuing it.
    pub const NOT_RAISER: &str = "not_raiser";
    /// A settle or a withdrawal by a person decider.
    pub const PERSON_DECIDER: &str = "person_decider";
    /// A withdrawal with no reason.
    pub const NO_REASON: &str = "no_reason";
    /// A settle of a `credential` or `reserved-step` need.
    pub const NEED: &str = "need_not_settleable";
    /// A settle without the evidence its question needs.
    pub const SETTLE_BASIS: &str = "settle_basis";
    /// An entry whose question isn't in the local store, or isn't a
    /// question.
    pub const NO_QUESTION: &str = "no_question";
    /// A verified person answer the store reads as in effect on a question
    /// it no longer holds ([`super::gone_question_answer`]). It is the one
    /// reason an entry carries while it counts: it says the question it
    /// counts toward is gone.
    pub const QUESTION_GONE: &str = "question_gone";
    /// An entry written in a fenced session after its fence: it reads
    /// `refused` and counts toward nothing.
    pub const AFTER_FENCE: &str = "after_fence";
    /// A pass-up to a session or anchor other than the dispatcher it
    /// recorded.
    pub const DESTINATION: &str = "destination";
    /// A pass-up the history's ordering leaves out: one recorded by a
    /// session that was neither the raiser nor the addressee at that
    /// point, one naming the addressee the question already had, or the
    /// later of two written against the same addressee.
    pub const SKIPPED: &str = "skipped";
}

/// A question's identity: `<raiser's session id>/<decision id>`.
pub fn identity(body: &DecisionBody) -> String {
    format!("{}/{}", body.session.id, body.id)
}

pub fn subject_str<'a>(body: &'a DecisionBody, field: &str) -> Option<&'a str> {
    body.subject.get(field).and_then(Value::as_str)
}

/// The typed recipient `body` names: an escalation's, or the one a
/// pass-up moves its question to.
pub fn recipient_of(body: &DecisionBody) -> Option<Recipient> {
    subject_str(body, "recipient").map(Recipient::parse)
}

/// Whether `body` is a question this version answers: an `escalate` with a
/// typed recipient. An escalation recorded before recipients were typed
/// isn't one, so a run holding only those reads nothing more.
pub fn is_question(body: &DecisionBody) -> bool {
    body.kind == "escalate"
        && matches!(
            recipient_of(body),
            Some(Recipient::Session(_) | Recipient::Anchor(_) | Recipient::Person(_))
        )
}

/// What a question asks for: its `need` subject field, or `decision` for
/// one raised without it.
pub fn need_of(question: &DecisionBody) -> &str {
    subject_str(question, "need").unwrap_or("decision")
}

/// Whether `question` is a need its raiser can't settle for itself.
pub fn unsettleable(question: &DecisionBody) -> bool {
    need_of(question) != "decision"
}

/// A question's `label` subject field, when it has one.
pub fn label_of(question: &DecisionBody) -> Option<&str> {
    subject_str(question, "label")
}

/// The handle of a person decider.
pub fn person_handle(body: &DecisionBody) -> Option<&str> {
    match &body.decider {
        Decider::Person { handle, .. } => Some(handle.value.as_str()),
        _ => None,
    }
}

pub fn same(a: &DecisionBody, b: &DecisionBody) -> bool {
    a.session.id == b.session.id && a.id == b.id
}

pub fn order_key(b: &DecisionBody) -> (&str, &str, &str) {
    (&b.time, &b.session.name, &b.id)
}

/// `bodies` with each decision once, by identity: a copy held in a second
/// session is the same entry.
fn distinct(bodies: Vec<&DecisionBody>) -> Vec<&DecisionBody> {
    let mut seen = BTreeSet::new();
    bodies
        .into_iter()
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .collect()
}

/// The names each session stands for: itself and the earlier members of
/// its run (the sessions it continues through a confirmed succession),
/// looked up once per session and kept for the rest of the read.
pub struct Runs<'a> {
    backend: &'a Backend,
    cache: RefCell<BTreeMap<String, Vec<String>>>,
}

impl<'a> Runs<'a> {
    pub fn new(backend: &'a Backend) -> Self {
        Runs {
            backend,
            cache: RefCell::new(BTreeMap::new()),
        }
    }

    /// The backend the runs are read from.
    pub fn backend(&self) -> &'a Backend {
        self.backend
    }

    /// `name` and every session it continues.
    pub fn stands_for(&self, name: &str) -> Vec<String> {
        if let Some(hit) = self.cache.borrow().get(name) {
            return hit.clone();
        }
        let mut out = vec![name.to_string()];
        out.extend(self.backend.run_predecessors(name));
        self.cache
            .borrow_mut()
            .insert(name.to_string(), out.clone());
        out
    }
}

/// Whether the session `recorder` (whose header id is `recorder_id`) is
/// `question`'s raiser, by session id, or continues it.
pub fn raised_by(runs: &Runs, question: &DecisionBody, recorder: &str, recorder_id: &str) -> bool {
    // The question is read from the raiser's own directory, so the session
    // now holding the raiser's name is the raiser.
    recorder_id == question.session.id
        || runs.stands_for(recorder)[1..].contains(&question.session.name)
}

/// Whether the session `recorder` is, or continues, the session or anchor
/// `current` names.
pub fn addressed_to(runs: &Runs, current: &Recipient, recorder: &str) -> bool {
    runs.stands_for(recorder)
        .iter()
        .any(|s| waits_on_session(current, s))
}

/// Whether the session `recorder` (whose header id is `recorder_id`) may
/// pass `question` up while it waits on `current`: the recorder is the
/// raiser (by session id) or continues it, or it is, or continues, the
/// session or anchor `current` names.
pub fn may_pass(
    runs: &Runs,
    question: &DecisionBody,
    current: &Recipient,
    recorder: &str,
    recorder_id: &str,
) -> bool {
    raised_by(runs, question, recorder, recorder_id) || addressed_to(runs, current, recorder)
}

/// The dispatcher a stored pass-up was judged against when it was
/// written: its `dispatcher` subject field, or, for a pass-up written
/// before koto recorded one, the dispatcher its authority names.
pub fn recorded_dispatcher(pass: &DecisionBody) -> Option<&str> {
    subject_str(pass, "dispatcher").or_else(|| {
        let d = pass.authority.dispatcher.as_str();
        (!d.is_empty() && d != "none").then_some(d)
    })
}

/// Whether a pass-up's destination keeps the rule: a person, or the
/// session or anchor its recorded dispatcher names. Judged from what the
/// entry recorded, so a later change to the recorder's links moves no
/// question.
pub fn destination_ok(to: &Recipient, dispatcher: Option<&str>) -> bool {
    match to {
        Recipient::Person(_) => true,
        Recipient::Session(n) | Recipient::Anchor(n) => dispatcher == Some(n.as_str()),
        Recipient::Untyped(_) => false,
    }
}

/// The `route` subject value of a pass-up whose session or anchor
/// destination koto judged on the fleet tree when it wrote it: the
/// recording session's live owner, or a named recipient in its tree.
pub const ROUTED_ON_TREE: &str = "tree";

/// Whether a stored pass-up's destination keeps the rule: judged against
/// its recorded dispatcher ([`destination_ok`]), as every pass-up was
/// before the fleet tree, or routed on the tree when it was written
/// (`route: tree`). A pass-up with no `route` field reads exactly as it did.
pub fn destination_kept(pass: &DecisionBody, to: &Recipient) -> bool {
    destination_ok(to, recorded_dispatcher(pass))
        || (subject_str(pass, "route") == Some(ROUTED_ON_TREE)
            && matches!(to, Recipient::Session(_) | Recipient::Anchor(_)))
}

/// The addressee history and the pass-ups that built it; see
/// [`addressees`].
fn walk<'i>(
    index: &'i Index,
    runs: &Runs,
    question: &DecisionBody,
) -> (Vec<Recipient>, Vec<&'i DecisionBody>) {
    let Some(first) = recipient_of(question) else {
        return (Vec::new(), Vec::new());
    };
    let mut history = vec![first];
    let mut applied = Vec::new();
    let mut pending = distinct(index.readdresses_of(&question.session.id, &question.id));
    loop {
        let current = history
            .last()
            .expect("the history starts with one recipient");
        let next = pending.iter().position(|r| {
            recipient_of(r).is_some_and(|to| {
                !matches!(to, Recipient::Untyped(_)) && &to != current && destination_kept(r, &to)
            }) && may_pass(runs, question, current, &r.session.name, &r.session.id)
        });
        let Some(i) = next else { break };
        let r = pending.remove(i);
        history.push(recipient_of(r).expect("checked above"));
        applied.push(r);
    }
    (history, applied)
}

/// The recipients `question` has had, in order: the one it was raised
/// with, then one per pass-up that moved it. The last is the one it waits
/// on now. Computed every time it is read; nothing stores it.
///
/// The history is built by causality, not by clock: it repeatedly applies
/// the earliest (time, then the recording session's name, then id) pass-up
/// not yet applied that [`may_pass`] accepts against the current addressee,
/// that names a typed recipient other than it, and whose destination keeps
/// the rule ([`destination_kept`]), until none applies. A pass-up whose
/// recorded time sorts before the one it depends on is still applied once
/// that one is. The tie-break only decides between two pass-ups that are
/// both valid against the same addressee, which can only happen when they
/// were written at once; the later one is then skipped, so the history
/// stays a single line.
pub fn addressees(index: &Index, runs: &Runs, question: &DecisionBody) -> Vec<Recipient> {
    walk(index, runs, question).0
}

/// The addressee history as `<kind>:<name>` strings, for an error message.
pub fn history_labels(index: &Index, runs: &Runs, question: &DecisionBody) -> Vec<String> {
    addressees(index, runs, question)
        .iter()
        .map(label)
        .collect()
}

/// A recipient as `<kind>:<name>`.
pub fn label(r: &Recipient) -> String {
    match r {
        Recipient::Session(n) => format!("session:{n}"),
        Recipient::Anchor(n) => format!("anchor:{n}"),
        Recipient::Person(h) => format!("person:{h}"),
        Recipient::Untyped(v) => v.clone(),
    }
}

/// Whether `recipient` names the session or anchor called `name`.
pub fn waits_on_session(recipient: &Recipient, name: &str) -> bool {
    matches!(recipient, Recipient::Session(n) | Recipient::Anchor(n) if n == name)
}

/// Whether `answer` is a person's answer this host verified: an
/// `answered` answer by a person decider carrying a prompt that the
/// host-local note of one of its holders lists. A copy that arrived by
/// import or by a pull reads as a remote session's answer instead, and is
/// judged as an answer of the session holding it.
pub fn verified_person(index: &Index, backend: &Backend, answer: &DecisionBody) -> bool {
    answer.kind == "answer"
        && answer.outcome == "answered"
        && answer.prompt.is_some()
        && person_handle(answer).is_some()
        && index
            .holders(answer)
            .iter()
            .any(|h| backend.verified_in(h, answer))
}

/// The person answer in effect among `persons`: the one no other of them
/// cites in its basis, the later by time (then session name, then id) when
/// several are uncited, and the later of all of them when every one is
/// cited.
fn person_winner<'i>(persons: &[&'i DecisionBody]) -> Option<&'i DecisionBody> {
    let uncited: Vec<&'i DecisionBody> = persons
        .iter()
        .copied()
        .filter(|p| !persons.iter().any(|o| !same(o, p) && cites(o, p)))
        .collect();
    let pool = if uncited.is_empty() {
        persons.to_vec()
    } else {
        uncited
    };
    pool.into_iter()
        .max_by(|a, b| order_key(a).cmp(&order_key(b)))
}

/// The verified person answer in effect on the question whose identity is
/// `(raiser's session id, question id)`, if any.
pub fn person_in_effect<'i>(
    index: &'i Index,
    backend: &Backend,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    let persons: Vec<&DecisionBody> = distinct(index.answers_of(session_id, id))
        .into_iter()
        .filter(|a| verified_person(index, backend, a))
        .collect();
    person_winner(&persons)
}

/// The verified person answer in effect on the question whose identity is
/// `(raiser's session id, question id)`, read for a question the local
/// store no longer holds because its raiser was removed.
///
/// A raiser's settles and withdrawals sat in the raiser's own area and went
/// with it, and a verified person answer wins over any session's answer, so
/// the person answer in effect ([`person_in_effect`]) is the answer in
/// effect, the same one the raiser's presence would give, unless a
/// reversal of the question is stored anywhere this store reads (one
/// recorded `--in` another session), which withdraws every answer to it.
///
/// Replacement is decided by [`person_in_effect`] on both paths: an answer
/// is replaced only by a later `answered` person answer to the same
/// question that reads verified here and cites it. A citing entry of any
/// other kind, a session's answer, or a person answer that reads as a
/// remote session's changes nothing.
///
/// What this can't see: a reversal recorded in the raiser itself went with
/// the raiser, and a replacing answer whose session was forced out (retention
/// keeps a session holding a verified person answer otherwise) leaves the
/// one it replaced looking in effect.
pub fn gone_question_answer<'i>(
    index: &'i Index,
    backend: &Backend,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    if index.winner_of(session_id, id).is_some() {
        return None;
    }
    person_in_effect(index, backend, session_id, id)
}

/// Whether `by` names `p` in its `basis`.
fn cites(by: &DecisionBody, p: &DecisionBody) -> bool {
    by.basis
        .iter()
        .any(|c| c.id == p.id && c.session == p.session.name)
}

/// The question `target` names, as the local store holds it: read from
/// the raiser's directory when its session id matches, else from any copy
/// carrying that identity.
pub fn question_of<'i>(index: &'i Index, target: &Target) -> Option<&'i DecisionBody> {
    let matches = |b: &DecisionBody| b.session.id == target.id && b.id == target.decision;
    if let Some(Entry::Decision(b)) = index.find(&target.name, &target.decision) {
        if matches(b) {
            return Some(b);
        }
    }
    index.sessions().values().flatten().find_map(|e| match e {
        Entry::Decision(b) if matches(b) => Some(&**b),
        _ => None,
    })
}

/// Why a settle of `question` doesn't stand, or `Ok` when it does.
///
/// A question that waits on `person:<h>` now is settled only from a basis
/// naming a verified answer of `<h>`'s that is in effect on another
/// question carrying the same `label`; when the store no longer holds that
/// question (its raiser was removed), the label koto copied onto the
/// answer stands in for the question's. One that waits on a session or
/// anchor is settled from a basis naming a decision that reads back and
/// is neither the question itself nor an entry aimed at it, or an `event`
/// evidence pointer. A cited person answer stands only while the question
/// it answers reads in effect, so reversing that question withdraws the
/// basis. A cited decision recorded after `at` (the
/// settle's time) is never taken for the one cited, so a later session
/// reusing a removed session's name, and an id, stands in for nothing.
pub fn settle_basis(
    index: &Index,
    backend: &Backend,
    question: &DecisionBody,
    current: &Recipient,
    basis: &[BasisRef],
    evidence: &[Value],
    at: &str,
) -> Result<(), String> {
    let cited = |c: &BasisRef| match index.find(&c.session, &c.id) {
        Some(Entry::Decision(b)) if b.time.as_str() <= at => Some(&**b),
        _ => None,
    };
    let Recipient::Person(handle) = current else {
        let event = evidence
            .iter()
            .any(|e| e.get("kind").and_then(Value::as_str) == Some("event"));
        if event {
            return Ok(());
        }
        // The question itself, and an entry aimed at it (an answer, a
        // settle, a withdrawal, a pass-up or a reversal of it), are about
        // the question, not evidence for its answer.
        let about_question = |b: &DecisionBody| {
            same(b, question)
                || b.target
                    .as_ref()
                    .is_some_and(|t| t.id == question.session.id && t.decision == question.id)
        };
        let mut why = Vec::new();
        for c in basis {
            let named = format!("{}:{}", c.session, c.id);
            match cited(c) {
                None => why.push(format!("{named} doesn't read back")),
                Some(b) if same(b, question) => why.push(format!("{named} is the question itself")),
                Some(b) if about_question(b) => {
                    why.push(format!("{named} is an entry aimed at the question"))
                }
                Some(_) => return Ok(()),
            }
        }
        let tail = if why.is_empty() {
            String::new()
        } else {
            format!(": {}", why.join("; "))
        };
        return Err(format!(
            "a settle of a question waiting on {} needs a --basis naming a decision that reads \
             back and isn't the question or an entry aimed at it, or an --evidence \
             event:<session>:<seq> pointer{tail}",
            label(current)
        ));
    };
    let Some(own_label) = label_of(question) else {
        return Err(format!(
            "the question waits on person:{handle} and has no label, so no answer to another \
             question settles it"
        ));
    };
    if basis.is_empty() {
        return Err(format!(
            "a settle of a question waiting on person:{handle} needs a --basis naming an answer \
             of person:{handle}'s that is in effect on a question labelled '{own_label}'"
        ));
    }
    let mut why = Vec::new();
    for c in basis {
        let named = format!("{}:{}", c.session, c.id);
        let Some(a) = cited(c) else {
            why.push(format!("{named} doesn't read back"));
            continue;
        };
        if a.kind != "answer" || a.outcome != "answered" || a.prompt.is_none() {
            why.push(format!("{named} isn't a person's answer"));
            continue;
        }
        match person_handle(a) {
            Some(h) if h == handle => {}
            Some(h) => {
                why.push(format!(
                    "{named} is an answer of person:{h}, not person:{handle}"
                ));
                continue;
            }
            None => {
                why.push(format!("{named} isn't a person's answer"));
                continue;
            }
        }
        if !backend.verified_in(&c.session, a) {
            why.push(format!("{named} reads as a remote session's answer"));
            continue;
        }
        let Some(t) = &a.target else {
            why.push(format!("{named} answers no question"));
            continue;
        };
        let held = question_of(index, t);
        let in_effect = match held {
            Some(_) => person_in_effect(index, backend, &t.id, &t.decision),
            None => gone_question_answer(index, backend, &t.id, &t.decision),
        };
        if in_effect.is_none_or(|w| !same(w, a)) {
            why.push(format!(
                "{named} isn't the answer in effect on its own question"
            ));
            continue;
        }
        // A question removed with its raiser stands on the label koto
        // copied onto its answer. A reversal of it recorded in another
        // session, or an answer citing this one as replaced, still
        // withdraws it (`gone_question_answer`); one recorded in the raiser
        // went with the raiser.
        let answered_label = match held {
            Some(answered) => {
                let status = index.status(answered);
                if status != "in-effect" {
                    why.push(format!(
                        "{named} answers a question that reads '{status}', not in effect"
                    ));
                    continue;
                }
                label_of(answered)
            }
            None => subject_str(a, "label"),
        };
        match answered_label {
            Some(l) if l == own_label => return Ok(()),
            Some(l) => why.push(format!(
                "{named} answers a question labelled '{l}', not '{own_label}'"
            )),
            None => why.push(format!("{named} answers a question with no label")),
        }
    }
    Err(format!(
        "no --basis settles a question waiting on person:{handle}: {}",
        why.join("; ")
    ))
}

/// One closing entry, judged.
#[derive(Debug, Clone)]
pub struct Judged<'i> {
    pub entry: &'i DecisionBody,
    pub counted: bool,
    pub reason: Option<&'static str>,
    /// A verified person answer.
    pub person: bool,
}

/// What [`resolve`] works out for one question.
#[derive(Debug, Clone)]
pub struct Resolution<'i> {
    /// The recipients the question has had; the last is the one it waits
    /// on now.
    pub history: Vec<Recipient>,
    /// The pass-ups that built the history.
    pub applied: Vec<&'i DecisionBody>,
    /// Every answer aimed at the question, once each, judged.
    pub closing: Vec<Judged<'i>>,
    /// The closing entry in effect: `None` while the question is open.
    pub in_effect: Option<&'i DecisionBody>,
}

impl Resolution<'_> {
    /// The recipient the question waits on now.
    pub fn current(&self) -> Option<&Recipient> {
        self.history.last()
    }
}

/// Judge one closing entry of `question`, whose current addressee is
/// `current`: whether it counts, why not, and whether it is a verified
/// person answer.
fn judge_closing(
    index: &Index,
    runs: &Runs,
    question: &DecisionBody,
    current: &Recipient,
    e: &DecisionBody,
) -> (bool, Option<&'static str>, bool) {
    let backend = runs.backend();
    let holders = index.holders(e);
    match e.outcome.as_str() {
        "answered" => {
            if verified_person(index, backend, e) {
                return (true, None, true);
            }
            if matches!(current, Recipient::Person(_)) {
                return (false, Some(reasons::WAITS_ON_PERSON), false);
            }
            if holders.iter().any(|h| addressed_to(runs, current, h)) {
                (true, None, false)
            } else {
                (false, Some(reasons::NOT_ADDRESSEE), false)
            }
        }
        "withdrawn" | "settled" => {
            if !holders
                .iter()
                .any(|h| raised_by(runs, question, h, &e.session.id))
            {
                return (false, Some(reasons::NOT_RAISER), false);
            }
            if person_handle(e).is_some() {
                return (false, Some(reasons::PERSON_DECIDER), false);
            }
            if e.outcome == "withdrawn" {
                return if e.reason.as_deref().is_some_and(|r| !r.trim().is_empty()) {
                    (true, None, false)
                } else {
                    (false, Some(reasons::NO_REASON), false)
                };
            }
            if unsettleable(question) {
                return (false, Some(reasons::NEED), false);
            }
            match settle_basis(
                index,
                backend,
                question,
                current,
                &e.basis,
                &e.evidence,
                &e.time,
            ) {
                Ok(()) => (true, None, false),
                Err(_) => (false, Some(reasons::SETTLE_BASIS), false),
            }
        }
        _ => (false, Some(reasons::NO_QUESTION), false),
    }
}

/// Work out `question`'s addressee history, which entries aimed at it
/// count, and which one is in effect. This is koto's one computation of
/// what closes a question: every open read, the `koto next` report, the
/// `counted` and `governs` fields of a listing and every writer's check
/// apply it.
pub fn resolve<'i>(index: &'i Index, runs: &Runs, question: &DecisionBody) -> Resolution<'i> {
    let (history, applied) = walk(index, runs, question);
    let Some(current) = history.last().cloned() else {
        return Resolution {
            history,
            applied,
            closing: Vec::new(),
            in_effect: None,
        };
    };
    let closing: Vec<Judged> = distinct(index.answers_of(&question.session.id, &question.id))
        .into_iter()
        .map(|e| {
            let (counted, reason, person) = judge_closing(index, runs, question, &current, e);
            Judged {
                entry: e,
                counted,
                reason,
                person,
            }
        })
        .collect();
    let persons: Vec<&DecisionBody> = closing
        .iter()
        .filter(|j| j.counted && j.person)
        .map(|j| j.entry)
        .collect();
    let in_effect = person_winner(&persons).or_else(|| {
        closing
            .iter()
            .filter(|j| j.counted)
            .map(|j| j.entry)
            .min_by(|a, b| order_key(a).cmp(&order_key(b)))
    });
    Resolution {
        history,
        applied,
        closing,
        in_effect,
    }
}
