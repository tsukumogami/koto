//! A copy of koto's question rules: the addressee history, what counts
//! as closing a question, and open.
//!
//! Copied from koto's `src/decisions/questions.rs`, the region between its
//! `koto-session-reader copy` markers, with koto's backend replaced by
//! [`Ctx`] and nothing else changed (koto#877 moves the original here and
//! drops this copy). `tests/session_questions_pin_test.rs` fails when that
//! region changes.

use std::collections::BTreeSet;

use serde_json::Value;

use super::body::{BasisRef, Decider, DecisionBody, Recipient, Target};
use super::standing::{verified_in, Ctx, Index, Runs};
use super::store::Entry;
use crate::decisions::index::QuestionIndex;

pub mod reasons {
    pub const NOT_ADDRESSEE: &str = "not_addressee";
    pub const WAITS_ON_PERSON: &str = "waits_on_person";
    pub const NOT_RAISER: &str = "not_raiser";
    pub const PERSON_DECIDER: &str = "person_decider";
    pub const NO_REASON: &str = "no_reason";
    pub const NEED: &str = "need_not_settleable";
    pub const SETTLE_BASIS: &str = "settle_basis";
    pub const NO_QUESTION: &str = "no_question";
}

pub fn identity(body: &DecisionBody) -> String {
    format!("{}/{}", body.session.id, body.id)
}

pub fn subject_str<'a>(body: &'a DecisionBody, field: &str) -> Option<&'a str> {
    body.subject.get(field).and_then(Value::as_str)
}

pub fn recipient_of(body: &DecisionBody) -> Option<Recipient> {
    subject_str(body, "recipient").map(Recipient::parse)
}

pub fn is_question(body: &DecisionBody) -> bool {
    body.kind == "escalate"
        && matches!(
            recipient_of(body),
            Some(Recipient::Session(_) | Recipient::Anchor(_) | Recipient::Person(_))
        )
}

pub fn need_of(question: &DecisionBody) -> &str {
    subject_str(question, "need").unwrap_or("decision")
}

pub fn unsettleable(question: &DecisionBody) -> bool {
    need_of(question) != "decision"
}

pub fn label_of(question: &DecisionBody) -> Option<&str> {
    subject_str(question, "label")
}

pub fn person_handle(body: &DecisionBody) -> Option<&str> {
    match &body.decider {
        Decider::Person { handle, .. } => Some(handle.value.as_str()),
        _ => None,
    }
}

fn same(a: &DecisionBody, b: &DecisionBody) -> bool {
    a.session.id == b.session.id && a.id == b.id
}

fn order_key(b: &DecisionBody) -> (&str, &str, &str) {
    (&b.time, &b.session.name, &b.id)
}

fn distinct(bodies: Vec<&DecisionBody>) -> Vec<&DecisionBody> {
    let mut seen = BTreeSet::new();
    bodies
        .into_iter()
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .collect()
}

pub fn raised_by(runs: &Runs, question: &DecisionBody, recorder: &str, recorder_id: &str) -> bool {
    recorder_id == question.session.id
        || runs.stands_for(recorder)[1..].contains(&question.session.name)
}

pub fn addressed_to(runs: &Runs, current: &Recipient, recorder: &str) -> bool {
    runs.stands_for(recorder)
        .iter()
        .any(|s| waits_on_session(current, s))
}

pub fn may_pass(
    runs: &Runs,
    question: &DecisionBody,
    current: &Recipient,
    recorder: &str,
    recorder_id: &str,
) -> bool {
    raised_by(runs, question, recorder, recorder_id) || addressed_to(runs, current, recorder)
}

fn recorded_dispatcher(pass: &DecisionBody) -> Option<&str> {
    subject_str(pass, "dispatcher").or_else(|| {
        let d = pass.authority.dispatcher.as_str();
        (!d.is_empty() && d != "none").then_some(d)
    })
}

pub fn destination_ok(to: &Recipient, dispatcher: Option<&str>) -> bool {
    match to {
        Recipient::Person(_) => true,
        Recipient::Session(n) | Recipient::Anchor(n) => dispatcher == Some(n.as_str()),
        Recipient::Untyped(_) => false,
    }
}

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
                !matches!(to, Recipient::Untyped(_))
                    && &to != current
                    && destination_ok(&to, recorded_dispatcher(r))
            }) && may_pass(runs, question, current, &r.session.name, &r.session.id)
        });
        let Some(i) = next else { break };
        let r = pending.remove(i);
        history.push(recipient_of(r).expect("checked above"));
        applied.push(r);
    }
    (history, applied)
}

pub fn waits_on_session(recipient: &Recipient, name: &str) -> bool {
    matches!(recipient, Recipient::Session(n) | Recipient::Anchor(n) if n == name)
}

pub fn verified_person(index: &Index, ctx: &Ctx, answer: &DecisionBody) -> bool {
    answer.kind == "answer"
        && answer.outcome == "answered"
        && answer.prompt.is_some()
        && person_handle(answer).is_some()
        && index
            .holders(answer)
            .iter()
            .any(|h| verified_in(ctx, h, answer))
}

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

pub fn person_in_effect<'i>(
    index: &'i Index,
    ctx: &Ctx,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    let persons: Vec<&DecisionBody> = distinct(index.answers_of(session_id, id))
        .into_iter()
        .filter(|a| verified_person(index, ctx, a))
        .collect();
    person_winner(&persons)
}

pub fn gone_question_answer<'i>(
    index: &'i Index,
    ctx: &Ctx,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    if index.winner_of(session_id, id).is_some() {
        return None;
    }
    person_in_effect(index, ctx, session_id, id)
}

fn cites(by: &DecisionBody, p: &DecisionBody) -> bool {
    by.basis
        .iter()
        .any(|c| c.id == p.id && c.session == p.session.name)
}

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

/// koto's `settle_basis`, whose messages the read doesn't print: only
/// whether the settle stands is used.
pub fn settle_basis(
    index: &Index,
    ctx: &Ctx,
    question: &DecisionBody,
    current: &Recipient,
    basis: &[BasisRef],
    evidence: &[Value],
    at: &str,
) -> Result<(), ()> {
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
        let about_question = |b: &DecisionBody| {
            same(b, question)
                || b.target
                    .as_ref()
                    .is_some_and(|t| t.id == question.session.id && t.decision == question.id)
        };
        for c in basis {
            match cited(c) {
                Some(b) if !about_question(b) => return Ok(()),
                _ => {}
            }
        }
        return Err(());
    };
    let Some(own_label) = label_of(question) else {
        return Err(());
    };
    for c in basis {
        let Some(a) = cited(c) else { continue };
        if a.kind != "answer" || a.outcome != "answered" || a.prompt.is_none() {
            continue;
        }
        if person_handle(a) != Some(handle.as_str()) {
            continue;
        }
        if !verified_in(ctx, &c.session, a) {
            continue;
        }
        let Some(t) = &a.target else { continue };
        let held = question_of(index, t);
        let in_effect = match held {
            Some(_) => person_in_effect(index, ctx, &t.id, &t.decision),
            None => gone_question_answer(index, ctx, &t.id, &t.decision),
        };
        if in_effect.is_none_or(|w| !same(w, a)) {
            continue;
        }
        let answered_label = match held {
            Some(answered) => {
                if index.status(answered) != "in-effect" {
                    continue;
                }
                label_of(answered)
            }
            None => subject_str(a, "label"),
        };
        if answered_label == Some(own_label) {
            return Ok(());
        }
    }
    Err(())
}

/// One closing entry, judged. koto's also carries why one doesn't count,
/// which the read doesn't report.
struct Judged<'i> {
    entry: &'i DecisionBody,
    counted: bool,
    person: bool,
}

/// What [`resolve`] works out for one question. koto's also keeps every
/// judged closing entry, which the read doesn't report.
pub struct Resolution<'i> {
    pub history: Vec<Recipient>,
    pub applied: Vec<&'i DecisionBody>,
    pub in_effect: Option<&'i DecisionBody>,
}

fn judge_closing(
    index: &Index,
    runs: &Runs,
    question: &DecisionBody,
    current: &Recipient,
    e: &DecisionBody,
) -> (bool, Option<&'static str>, bool) {
    let ctx = runs.backend();
    let holders = index.holders(e);
    match e.outcome.as_str() {
        "answered" => {
            if verified_person(index, ctx, e) {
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
                ctx,
                question,
                current,
                &e.basis,
                &e.evidence,
                &e.time,
            ) {
                Ok(()) => (true, None, false),
                Err(()) => (false, Some(reasons::SETTLE_BASIS), false),
            }
        }
        _ => (false, Some(reasons::NO_QUESTION), false),
    }
}

pub fn resolve<'i>(index: &'i Index, runs: &Runs, question: &DecisionBody) -> Resolution<'i> {
    let (history, applied) = walk(index, runs, question);
    let Some(current) = history.last().cloned() else {
        return Resolution {
            history,
            applied,
            in_effect: None,
        };
    };
    let closing: Vec<Judged> = distinct(index.answers_of(&question.session.id, &question.id))
        .into_iter()
        .map(|e| {
            let (counted, _reason, person) = judge_closing(index, runs, question, &current, e);
            Judged {
                entry: e,
                counted,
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
        in_effect,
    }
}
