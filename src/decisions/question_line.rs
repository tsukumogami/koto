//! The home wake file's `question` lines: which stored bytes change a
//! question, and which sessions the line for them names.
//!
//! Every key a change to a question creates goes through one of two routines,
//! and each tells this module once it created the key:
//! [`super::store::publish_both`] for a record and a question's content,
//! [`super::children::put_copy`] for a copy in another session. A key that was
//! already there changed nothing. A pull, an import and `koto session replace`
//! bring keys in another way and leave no line.
//!
//! The line for a change names whose question it is, whoever acted on it: an
//! answer, a withdrawal, a settle and a pass to a person all leave the same
//! line as the raise did. Only a pass between two sessions names more. The
//! line for a copy names the session that got it: the one above whoever
//! recorded the change, or a successor. So two lines together can hint that
//! another session acted. No line says so.
//!
//! A record is written, and an owed copy sent again, while a session's lock
//! is held, and other writers wait only [`store::LOCK_WAIT`] for it. So
//! nothing here asks the bucket: what a line needs beyond the stored bytes is
//! on this host or handed over as [`Known`], or the line is left out.

use koto_session_reader::decisions::entry::Entry;
use koto_session_reader::decisions::questions::{is_lifecycle, is_question, recipient_of};

use super::body::{DecisionBody, Recipient, Target};
use super::children::{parse_bundle, parse_envelope, Kind};
use super::route::Place;
use super::store::{self, Area};
use super::PACKETS_AREA;
use crate::session::ensure::local_of;
use crate::session::{Backend, SessionBackend};

/// What a writer knows of its record that the record doesn't say.
#[derive(Clone, Copy)]
pub(super) enum Known<'a> {
    /// Whom a pass-up took the question from.
    Left(&'a Recipient),
    /// The record a reversal takes back.
    Original(&'a DecisionBody),
}

/// The question a record changes.
struct Changed {
    session: String,
    id: String,
    /// The sessions a pass went from and to, when both ends are sessions.
    passed: Option<(String, String)>,
}

impl Changed {
    fn plain(session: &str, id: &str) -> Self {
        Changed {
            session: session.to_string(),
            id: id.to_string(),
            passed: None,
        }
    }

    fn at(target: &Target) -> Self {
        Self::plain(&target.name, &target.id)
    }
}

/// `bytes` were created at `key` in `session` on this host: a line when that
/// is a question, its content, or a record that changes one.
pub(super) fn stored(
    backend: &Backend,
    session: &str,
    key: &str,
    bytes: &[u8],
    known: Option<Known<'_>>,
) {
    let changed = if let Some(id) = content_of(key) {
        let ctx = local_of(backend).ctx_path(session);
        let path = store::key_path(&ctx, &Area::Decisions.key(id));
        store::read_file(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<DecisionBody>(&raw).ok())
            .filter(is_question)
            .map(|q| Changed::plain(session, &q.session.id))
    } else if Area::of_key(key).is_some() {
        serde_json::from_slice::<DecisionBody>(bytes)
            .ok()
            .and_then(|body| changed_by(backend, &body, known))
    } else {
        None
    };
    if let Some(c) = changed {
        let passed = c.passed.as_ref().map(|(from, to)| (&from[..], &to[..]));
        backend
            .home_wake()
            .question_changed(&c.session, &c.id, passed);
    }
}

/// The question whose content `key` holds.
fn content_of(key: &str) -> Option<&str> {
    key.strip_prefix(PACKETS_AREA)?.strip_prefix('/')
}

/// The copy `bytes` was created in `receiver`: a line naming `receiver`, and
/// for a carried copy the session that handed it on: the one below, or the
/// one `receiver` replaced.
///
/// The copy is sent after the line of the change itself, so a program that
/// reads the receiver on that line can miss it, and only this one says to look
/// again. Under the cloud backend the copy is in the bucket alone, and the
/// line follows it there.
pub(super) fn copied(backend: &Backend, receiver: &Place, kind: Kind, bytes: &[u8]) {
    let (bundle, from) = match kind {
        Kind::Bundle => (parse_bundle(bytes), None),
        Kind::Envelope => match parse_envelope(bytes) {
            Ok(e) => (e.inner(), e.via.first().map(|h| h.name.clone())),
            Err(_) => return,
        },
    };
    let about_a_question = bundle
        .ok()
        .and_then(|b| serde_json::from_str::<DecisionBody>(&b.record.body).ok())
        .is_some_and(|body| changed_by(backend, &body, None).is_some());
    if about_a_question {
        // What this host holds under a cloud receiver's name can be an older
        // session's, so its id isn't known here.
        let here = matches!(backend, Backend::Local(_));
        backend
            .home_wake()
            .question_copied(&receiver.name, here, from.as_deref());
    }
}

/// The question `body` is, or changes; `None` for any other record.
fn changed_by(backend: &Backend, body: &DecisionBody, known: Option<Known<'_>>) -> Option<Changed> {
    if body.kind != "reverse" {
        let left = match known {
            Some(Known::Left(left)) => Some(left),
            _ => None,
        };
        return named_by(body, left);
    }
    // A reversal doesn't say what it reverses, and it changes a question
    // when that is one or closed or moved one. The other line's ends would
    // say nothing true of it. An original neither handed over nor on this
    // host leaves no line: it could be no question at all, and a record that
    // is none must leave none.
    let target = body.target.as_ref()?;
    let changed = match known {
        Some(Known::Original(original)) => named_by(original, None),
        _ => named_by(&held_here(backend, target)?, None),
    }?;
    // A session moved aside by `--replace-terminal` has a new name, and what
    // it stored still holds the one that is now another session's.
    let session = if changed.id == target.id {
        target.name.clone()
    } else {
        changed.session
    };
    Some(Changed {
        session,
        passed: None,
        ..changed
    })
}

/// The record `target` names, read from this host's store alone.
fn held_here(backend: &Backend, target: &Target) -> Option<DecisionBody> {
    super::read::read_session_with(backend, &target.name, false)
        .into_iter()
        .find_map(|e| match e {
            Entry::Decision(b) if b.id == target.decision && b.session.id == target.id => Some(*b),
            _ => None,
        })
}

/// [`changed_by`] for a record that says itself which question it is about.
fn named_by(body: &DecisionBody, left: Option<&Recipient>) -> Option<Changed> {
    if is_question(body) {
        return Some(Changed::plain(&body.session.name, &body.session.id));
    }
    let target = body.target.as_ref()?;
    let recorded = |field: &str| Some(Recipient::parse(body.subject.get(field)?.as_str()?));
    let (from, to) = match body.kind.as_str() {
        // Not the session that recorded it: a raiser may pass its question on
        // from whomever it waits on.
        "readdress" => (left.cloned(), recipient_of(body)),
        "carried" => (recorded("from"), recorded("to")),
        kind if kind == "answer" || is_lifecycle(kind) => (None, None),
        _ => return None,
    };
    // Both or neither: one name alone would say that a person is at the
    // other end.
    let passed = name_of(from).zip(name_of(to));
    Some(Changed {
        passed,
        ..Changed::at(target)
    })
}

/// The session or anchor `end` names; `None` for a person.
fn name_of(end: Option<Recipient>) -> Option<String> {
    match end? {
        Recipient::Session(n) | Recipient::Anchor(n) => Some(n),
        Recipient::Person(_) | Recipient::Untyped(_) => None,
    }
}
