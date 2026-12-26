//! A question that was handed on: the questions that replaced it, and
//! whether a person's answer to it still counts.
//!
//! `koto decisions inherit` raises a question again and closes the original
//! with a `moot` naming the new one; `koto decisions moot --superseded-by`
//! names a replacement too, but nothing in that question points back. So a
//! question can have a line of replacements, each named by the moot that
//! closed the one before it. A person's answer to an older question counts
//! for a replacement only through `adopted_from`, the link back an inherit
//! writes ([`koto_session_reader::decisions::questions::adopted_closed`]).
//!
//! [`refusal`] is the one check a person's prompt or typed answer goes
//! through before it's written.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use super::body::{DecisionBody, Target};
use super::questions::{self, subject_str, Runs};
use super::standing::Index;
use super::{codes, DecisionError};
use koto_session_reader::decisions::index::QuestionIndex;

/// The `reason` a refusal carries beside `invalid_decision`.
pub mod reasons {
    /// A replacement has a person's answer of its own.
    pub const ANSWERED: &str = "replacement_answered";
    /// The question has a replacement an answer to it wouldn't count for:
    /// it asks something else, or it doesn't name the question it replaced.
    pub const REPLACED: &str = "question_replaced";
}

/// An identity's session id and decision id.
fn split(identity: &str) -> Option<(&str, &str)> {
    identity
        .split_once('/')
        .filter(|(sid, id)| !sid.is_empty() && !id.is_empty())
}

/// The question `identity` names, as `index` holds it.
fn held<'i>(index: &'i Index, identity: &str) -> Option<&'i DecisionBody> {
    let (sid, id) = split(identity)?;
    questions::question_of(
        index,
        &Target {
            name: String::new(),
            id: sid.to_string(),
            decision: id.to_string(),
        },
    )
}

/// The replacement named by the moot that closed `question`, if one did.
fn next<'i>(index: &'i Index, runs: &Runs, question: &DecisionBody) -> Option<&'i str> {
    questions::resolve(index, runs, question)
        .first_close
        .filter(|e| e.kind == "moot")
        .and_then(|e| subject_str(e, "superseded_by"))
}

/// The ids of every session whose questions `question` replaced or was
/// replaced by, as far as `index` can follow them. A caller reads those
/// sessions too and asks again until nothing is added.
pub fn linked(index: &Index, question: &DecisionBody) -> BTreeSet<String> {
    let mut sessions = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut follow = vec![questions::identity(question)];
    while let Some(identity) = follow.pop() {
        if !seen.insert(identity.clone()) {
            continue;
        }
        let Some((sid, id)) = split(&identity) else {
            continue;
        };
        sessions.insert(sid.to_string());
        if let Some(from) = held(index, &identity).and_then(|b| subject_str(b, "adopted_from")) {
            follow.push(from.to_string());
        }
        follow.extend(
            index
                .lifecycle_of(sid, id)
                .into_iter()
                .filter_map(|e| subject_str(e, "superseded_by"))
                .map(str::to_string),
        );
    }
    sessions
}

/// The identities of `question` and its replacements, oldest first.
pub fn chain(index: &Index, runs: &Runs, question: &DecisionBody) -> Vec<String> {
    let mut out = vec![questions::identity(question)];
    let mut at = question;
    while let Some(identity) = next(index, runs, at) {
        if out.iter().any(|i| i == identity) {
            break;
        }
        out.push(identity.to_string());
        let Some(body) = held(index, identity) else {
            break;
        };
        at = body;
    }
    out
}

/// Why a person's answer (`what`, for the message) to `question` is refused
/// because of a replacement, or `None` when it has none or the answer counts
/// for the last one too. `typed` is whether the answer is a typed reply.
///
/// The line is followed from the oldest replacement to the newest, and the
/// first of these it meets is the refusal:
///
/// - a replacement can't be read, or the line leads back into itself:
///   [`codes::REPLACEMENT_UNREADABLE`], since nothing says whether it is
///   answered;
/// - a replacement has a person's own answer: [`reasons::ANSWERED`].
///
/// With neither anywhere in the line:
///
/// 1. a replacement was withdrawn or reversed, or a session's answer closed
///    it and it would refuse this one itself (it has options on its record,
///    or this is a typed reply): refused as a closed question is, with no
///    `reason`, since there is no question left to answer;
/// 2. the answer wouldn't count for the last one: [`reasons::REPLACED`].
pub fn refusal(
    index: &Index,
    runs: &Runs,
    question: &DecisionBody,
    what: &str,
    typed: bool,
) -> Option<DecisionError> {
    let backend = runs.backend();
    let own = questions::identity(question);
    let subject = format!("decision {} in '{}'", question.id, question.session.name);
    let unreadable = |identity: &str, why: &str| {
        let mut e = DecisionError::new(
            codes::REPLACEMENT_UNREADABLE,
            format!(
                "{subject} was replaced by {identity}, and {why}, so koto can't tell whether \
                 {what} still counts; nothing was written"
            ),
        );
        e.details = vec![("question", json!(own)), ("replacement", json!(identity))];
        Some(e)
    };
    let refused = |identity: &str, reason: &str, message: String| {
        let mut e = DecisionError::invalid("id", message);
        e.details = vec![
            ("reason", json!(reason)),
            ("question", json!(own)),
            ("replacement", json!(identity)),
        ];
        e
    };
    let mut seen = BTreeSet::from([own.clone()]);
    let mut at = question;
    let mut closed = None;
    let mut counts = true;
    let mut last = None;
    while let Some(identity) = next(index, runs, at) {
        if !seen.insert(identity.to_string()) {
            return unreadable(identity, "its replacements lead back to one of them");
        }
        let Some(body) = held(index, identity) else {
            return unreadable(identity, "this host can't read that question");
        };
        if let Some(a) = questions::person_in_effect(index, backend, &body.session.id, &body.id) {
            let mut e = refused(
                identity,
                reasons::ANSWERED,
                format!(
                    "{subject} was replaced by {identity}, which has a person's answer \
                     ({}:{}), so {what} can't answer it",
                    a.session.name, a.id
                ),
            );
            let answer: Value = json!({"session": a.session.name, "id": a.id});
            e.details.push(("answer", answer));
            return Some(e);
        }
        let r = questions::resolve(index, runs, body);
        // Not `counted`: such an answer counts as its holder session's own
        // when the replacement waits on that session.
        if r.closing.iter().any(|j| {
            !j.person
                && j.entry.outcome == "answered"
                && questions::person_handle(j.entry).is_some()
        }) {
            return unreadable(
                identity,
                "it holds a person's answer this host can't verify",
            );
        }
        let status = index.status(body);
        let gone = if status != "in-effect" {
            Some(format!("reads '{status}'"))
        } else {
            let final_once_closed = typed || questions::options_of(body).is_some();
            let closes = |e: &&DecisionBody| {
                e.kind == "answer" && (e.outcome == "withdrawn" || final_once_closed)
            };
            r.first_close.filter(closes).map(|e| {
                format!(
                    "is already closed ({}): entry in effect {}:{}",
                    e.outcome, e.session.name, e.id
                )
            })
        };
        if let (None, Some(how)) = (&closed, gone) {
            closed = Some(DecisionError::invalid(
                "id",
                format!(
                    "{subject} was replaced by {identity}, which {how}, so {what} can't answer it"
                ),
            ));
        }
        counts &= subject_str(body, "adopted_from") == Some(questions::identity(at).as_str())
            && questions::same_ask(question, body);
        last = Some(identity);
        at = body;
    }
    closed.or_else(|| {
        let identity = last.filter(|_| !counts)?;
        Some(refused(
            identity,
            reasons::REPLACED,
            format!(
                "{subject} was replaced by {identity}, and {what} here wouldn't count for it: \
                 answer {identity} instead"
            ),
        ))
    })
}
