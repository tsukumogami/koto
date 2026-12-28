//! One question's history, by its identity `<raiser's session id>/<id>`.
//!
//! The read gives the question as raised, where it stands now (the same
//! resolution every other read applies, [`questions::resolve`]), and an
//! ordered list of everything this machine's store holds about it: the
//! raise, every pass-up, every `answer` entry whatever its outcome, each
//! attempt tied to the question by the rule [`attempts`] applies, each
//! decision whose `basis` cites one of the question's answers, and each
//! file that doesn't read in the aimed area, of any session, for the
//! raiser's session id. That area is the raiser's, not the question's, so
//! such a file is listed in the history of every question that raiser
//! asked. An entry that doesn't count is listed and marked, never left out.
//!
//! The order is causal. An attempt the question's escalate names was made
//! before the raise and comes ahead of it; then the raise; the rest sort
//! by time, then the recording session's name, then id, with three
//! corrections a skewed clock can't undo: a pass-up that moved the
//! question never comes before the pass-up it follows (the order of
//! `addressees`), a pass-up never comes before an attempt recorded before
//! it, which its `attempts` names, and a citing decision never comes before
//! the entry it cites. Unreadable files carry
//! no time and come last, by session name, then file name.
//!
//! The read looks at the local store, and under the cloud backend at the
//! records aimed at the question that the bucket's index of aimed records
//! names (a manager's carry or moot, the root's settle on intent), those of
//! a session this host has an older copy of among them: no lock, no pull,
//! no listing beyond those holders, no write. A question whose raiser this
//! host holds with neither a sync stamp nor a version record is read from
//! the local store alone. For an inherited question, the original's records are read too;
//! `entries` lists only what is aimed at the question.
//!
//! `unread` names what the read looked for and couldn't get, in the form
//! `koto decisions open` uses ([`Unread`]). It covers the records aimed at
//! the question; attempts and citing decisions come from the local store
//! alone.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::body::DecisionBody;
use super::fleet::{self, Unread};
use super::questions::{self, Runs};
use super::read::Entry;
use super::standing::{Index, QuestionIndex};
use super::store::{self, Area};
use super::{attempts, chain, packets, FORMAT_VERSION};
use crate::session::fleet::{reasons, shown};
use crate::session::sync_stamp::Stamp;
use crate::session::{Backend, SessionBackend};

/// Why the history can't be read.
pub enum Refusal {
    /// No session in the local store holds a decision with that identity.
    NotFound,
    /// The decision isn't a question: not an `escalate`, or one with no
    /// typed recipient.
    NotQuestion(String),
    /// The raiser's id was absorbed by two or more sessions that can't be
    /// told apart (DESIGN-session-replace.md, Security Considerations):
    /// their names, none of them read.
    Contested(Vec<String>),
}

/// The question with `identity`'s parts, read from the raiser's own
/// directory when the store holds it there, else from any copy.
fn find<'i>(index: &'i Index, sid: &str, id: &str) -> Option<&'i DecisionBody> {
    let mut copies = index
        .sessions()
        .iter()
        .flat_map(|(holder, entries)| entries.iter().map(move |e| (holder, e)))
        .filter_map(|(holder, e)| match e {
            Entry::Decision(b) if b.session.id == sid && b.id == id => Some((holder, &**b)),
            _ => None,
        });
    let first = copies.next()?;
    if first.0 == &first.1.session.name {
        return Some(first.1);
    }
    Some(
        copies
            .find(|(holder, b)| *holder == &b.session.name)
            .map_or(first.1, |(_, b)| b),
    )
}

/// The attestation reading of a person's answer, as `show` gives it.
fn attestation(index: &Index, backend: &Backend, body: &DecisionBody) -> Value {
    super::attest::reading_json(body, &super::attest::verdict_in(index, backend, body))
}

struct Item {
    key: (String, String, String),
    /// Indexes into the item list of the entries this one must follow.
    /// The items for `aimed` are pushed first, one per entry and in its
    /// order, so an index into `aimed` is also an index into the item list;
    /// pass-up and citing constraints rely on that.
    after: Vec<usize>,
    json: Value,
}

/// The first copy in `held` of question `id`, raised in session `sid`.
fn held_question<'h>(
    held: &'h BTreeMap<String, Vec<Entry>>,
    sid: &str,
    id: &str,
) -> Option<&'h DecisionBody> {
    held.values().flatten().find_map(|e| match e {
        Entry::Decision(b) if b.session.id == sid && b.id == id => Some(&**b),
        _ => None,
    })
}

/// Whether the bucket may hold records aimed at `q`, a question this host
/// holds a copy of, judged from this host's files with no request: its
/// raiser, told by its id, isn't held here, or its copy holds a sync stamp,
/// one that can't be read included, or a version record. Other machines find
/// a raiser through the bucket, so without either nothing there is aimed at
/// it. A session the bucket doesn't know may hold a version record too; the
/// bucket then has nothing to say.
///
/// A session that took over another's id always asks: others may still use
/// the old id.
fn bucket_may_hold(
    backend: &Backend,
    held: &BTreeMap<String, Vec<Entry>>,
    q: &DecisionBody,
) -> bool {
    let name = super::read::holder_now(backend, &q.session.name, &q.session.id);
    let dir = backend.session_dir(&name);
    // A session is told by its id, not by its name.
    let raiser = super::read::local_session_id(backend, &name).as_ref() == Some(&q.session.id)
        || super::read::absorbed_pairs(backend, &name)
            .iter()
            .any(|(_, id)| *id == q.session.id);
    if !held.contains_key(&name) || !raiser || synced(&dir) {
        return true;
    }
    let log = dir.join(crate::session::state_file_name(&name));
    crate::engine::persistence::read_header(&log).is_ok_and(|h| {
        h.absorbed.iter().any(|a| {
            matches!(backend, Backend::Cloud(_))
                || a.store.as_ref().is_some_and(|s| s.kind == "cloud")
        })
    })
}

/// Whether the session directory `dir` holds a sync stamp or a version record,
/// one that can't be looked at included. The stamp is saved best-effort, so a
/// version record without one may still be of a copy that met the bucket.
fn synced(dir: &std::path::Path) -> bool {
    let record = std::fs::symlink_metadata(dir.join("version.json"));
    let none = record.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    Stamp::is_there(dir) || !none
}

/// The questions whose aimed records the history of `q` reads, each its
/// raiser's session id and its own id, and whether the bucket may hold any.
/// For an inherited question, the original's records are read too: an answer
/// to the original closes the inherited question too, so one koto can't read
/// could leave `open` wrong.
fn rests_on(
    backend: &Backend,
    held: &BTreeMap<String, Vec<Entry>>,
    q: &DecisionBody,
) -> Vec<((String, String), bool)> {
    let own = (q.session.id.clone(), q.id.clone());
    let ask = bucket_may_hold(backend, held, q);
    let mut out = vec![(own.clone(), ask)];
    if let Some((sid, id)) = questions::adopted_from(q) {
        let from = (sid.to_string(), id.to_string());
        if from != own && store::is_target_id(sid) && super::is_decision_id(id) {
            let ask = match held_question(held, sid, id) {
                Some(original) => bucket_may_hold(backend, held, original),
                // Under the local store, an original that isn't here is no
                // sign of a bucket.
                None => ask || matches!(backend, Backend::Cloud(_)),
            };
            out.push((from, ask));
        }
    }
    out
}

/// The signed answers [`rests_on`] reads for `q` whose question isn't held
/// here. Only signed ones are named: a signature can be judged only beside
/// the question it answers.
fn unjudged(index: &Index, q: &DecisionBody) -> Vec<Unread> {
    let Some((sid, id)) = questions::adopted_from(q) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in index.answers_of(sid, id) {
        let Some(target) = a.target.as_ref().filter(|_| a.attestation.is_some()) else {
            continue;
        };
        if questions::question_of(index, target).is_none() {
            let part = format!(
                "decision {} of {} aimed at question {}/{}",
                shown(&a.id),
                shown(&a.session.name),
                shown(sid),
                shown(id)
            );
            fleet::note(&mut out, Unread::new("", part, reasons::ORIGINAL_QUESTION));
        }
    }
    out
}

/// `koto decisions history <session id>/<decision id>`.
pub fn history(backend: &Backend, sid: &str, id: &str) -> Result<Value, Refusal> {
    let mut unread: Vec<Unread> = Vec::new();
    let mut on: Vec<(String, String)> = Vec::new();
    // With no copy of the question held, the read refuses it below, and
    // asks the bucket nothing.
    let index = Index::scan_then(backend, |held| {
        let Some(q) = held_question(held, sid, id) else {
            return Vec::new();
        };
        let rests = rests_on(backend, held, q);
        let ask: Vec<_> = (rests.iter().filter(|(_, ask)| *ask))
            .map(|(question, _)| question.clone())
            .collect();
        on = rests.into_iter().map(|(question, _)| question).collect();
        match backend {
            Backend::Cloud(cloud) => {
                let beyond = fleet::aimed_beyond(cloud, backend, &ask, held);
                unread = beyond.unread;
                beyond.found
            }
            Backend::Local(_) => {
                for (sid, _) in &ask {
                    fleet::note(&mut unread, fleet::not_asked(sid));
                }
                Vec::new()
            }
        }
    });
    if let Some(koto_session_reader::decisions::claims::IdClaim::Ambiguous(names)) =
        index.maps().claims.get(sid)
    {
        return Err(Refusal::Contested(names.clone()));
    }
    let runs = Runs::new(backend);
    let Some(q) = find(&index, sid, id) else {
        return Err(Refusal::NotFound);
    };
    if !questions::is_question(q) {
        return Err(Refusal::NotQuestion(q.kind.clone()));
    }
    for u in fleet::aimed_here(backend, &on)
        .into_iter()
        .chain(unjudged(&index, q))
    {
        fleet::note(&mut unread, u);
    }
    let resolution = questions::resolve(&index, &runs, q);
    let identity = questions::identity(q);
    let aimed_at = |b: &DecisionBody| {
        b.target
            .as_ref()
            .is_some_and(|t| t.id == q.session.id && t.decision == q.id)
    };

    // Everything aimed at the question, once each, fenced entries included
    // so they are listed as not counting.
    let mut seen = BTreeSet::new();
    let aimed: Vec<&DecisionBody> = questions::decisions(&index)
        .filter(|b| {
            (b.kind == "answer" || b.kind == "readdress" || questions::is_lifecycle(&b.kind))
                && aimed_at(b)
        })
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .collect();

    let mut items: Vec<Item> = Vec::new();
    for b in &aimed {
        let judged = questions::judge_resolved(&index, b, &resolution);
        let mut e = json!({
            "entry": match b.kind.as_str() {
                "answer" => "answer",
                "readdress" => "pass-up",
                other => other,
            },
            "session": b.session.name,
            "session_id": b.session.id,
            "id": b.id,
            "time": b.time,
            "kind": b.kind,
            "outcome": b.outcome,
            "decider": b.decider,
            "written_by": questions::writer_of(b),
            "counted": judged.counted,
        });
        if questions::is_lifecycle(&b.kind) {
            // `reason` is the entry's own; why it doesn't count is
            // `anomaly` for a writer the rule refuses, else `not_counted`.
            if let Some(r) = judged.reason {
                e["not_counted"] = json!(r);
            }
            for field in [
                "from",
                "to",
                "reason",
                "superseded_by",
                "words",
                "at",
                "relayed_by",
                "source_link",
                "disposition",
                "responsible",
                "released",
            ] {
                if let Some(v) = questions::subject_str(b, field) {
                    e[field] = json!(v);
                }
            }
            if let Some(a) = resolution
                .anomalies
                .iter()
                .find(|a| questions::same(a.entry, b))
            {
                e["anomaly"] = json!(a.reason);
                if let Some(m) = e.as_object_mut() {
                    m.remove("not_counted");
                }
            }
        } else if let Some(r) = judged.reason {
            e["reason"] = json!(r);
        }
        // A session's close ordered after an inherit or dismissal in effect
        // is late: it names what closed the question first.
        if judged.reason == Some(questions::reasons::LATE) {
            e["late"] = json!(true);
            if let Some(f) = resolution.final_close {
                match questions::subject_str(f, "superseded_by") {
                    Some(s) => e["late_after"] = json!({"successor": s}),
                    None => {
                        e["late_after"] =
                            json!({"disposition": questions::subject_str(f, "disposition")})
                    }
                }
            }
        }
        if resolution
            .first_close
            .is_some_and(|f| questions::same(f, b))
        {
            if let Some(a) = resolution.overtaken_by() {
                e["overtaken_by"] = json!({"session": a.session.name, "id": a.id});
            }
        }
        if b.kind == "answer" {
            e["text"] = json!(questions::subject_str(b, "text"));
            add_choice(&mut e, b);
            e["governs"] = json!(judged.governs.unwrap_or(false));
            super::attest::add_settled(&mut e, &index, backend, b);
            if b.prompt.is_some() && !questions::is_program_answer(b) {
                e["attestation"] = attestation(&index, backend, b);
            }
        } else if b.kind == "readdress" {
            e["recipient"] = json!(questions::recipient_of(b).map(|r| r.to_json()));
        }
        items.push(Item {
            key: (b.time.clone(), b.session.name.clone(), b.id.clone()),
            after: Vec::new(),
            json: e,
        });
    }
    // A pass-up that moved the question follows the one before it. Every
    // applied pass-up comes from the same index and is aimed at the
    // question, so it is in `aimed`; one that somehow isn't only loses its
    // ordering constraint rather than failing the read.
    let position = |b: &DecisionBody| aimed.iter().position(|a| questions::same(a, b));
    for pair in resolution.applied.windows(2) {
        if let (Some(before), Some(next)) = (position(pair[0]), position(pair[1])) {
            items[next].after.push(before);
        }
    }

    // The attempts tied to the question. One its escalate names was made
    // before the raise and is listed ahead of it; the others are ordered
    // with the rest, each pass-up after the attempts recorded before it,
    // which it names.
    let tied = attempts::tied_to(backend, &index, q);
    let named_by_raise = |a: &DecisionBody| {
        q.basis
            .iter()
            .any(|c| c.session == a.session.name && c.id == a.id)
    };
    let attempt_json = |a: &DecisionBody| {
        json!({
            "entry": "attempt",
            "session": a.session.name,
            "session_id": a.session.id,
            "id": a.id,
            "time": a.time,
            "kind": a.kind,
            "what": questions::subject_str(a, "what"),
            "state": questions::subject_str(a, "state"),
            "result": questions::subject_str(a, "result"),
            "decider": a.decider,
            "status": index.status(a),
        })
    };
    let before_raise: Vec<Value> = tied
        .iter()
        .filter(|a| named_by_raise(a))
        .map(|a| attempt_json(a))
        .collect();
    let mut attempt_items: Vec<usize> = Vec::new();
    for a in tied.iter().filter(|a| !named_by_raise(a)) {
        attempt_items.push(items.len());
        items.push(Item {
            key: (a.time.clone(), a.session.name.clone(), a.id.clone()),
            after: Vec::new(),
            json: attempt_json(a),
        });
    }
    for (i, b) in aimed.iter().enumerate() {
        if b.kind != "readdress" {
            continue;
        }
        let mut names = Vec::new();
        let mut k = 0;
        for a in &tied {
            let unnamed = !named_by_raise(a);
            if a.time <= b.time {
                names.push(json!({"session": a.session.name, "id": a.id}));
                if unnamed {
                    items[i].after.push(attempt_items[k]);
                }
            }
            if unnamed {
                k += 1;
            }
        }
        items[i].json["attempts"] = Value::Array(names);
    }
    let listed: BTreeSet<(&str, &str)> = tied
        .iter()
        .map(|a| (a.session.id.as_str(), a.id.as_str()))
        .collect();

    // Decisions citing one of the question's answers.
    let answers: std::collections::BTreeMap<(&str, &str), usize> = (0..aimed.len())
        .filter(|&i| aimed[i].kind == "answer")
        .map(|i| ((aimed[i].session.id.as_str(), aimed[i].id.as_str()), i))
        .collect();
    let mut seen_citing = BTreeSet::new();
    for d in questions::decisions(&index) {
        if aimed_at(d) && (d.kind == "answer" || d.kind == "readdress") {
            continue;
        }
        if listed.contains(&(d.session.id.as_str(), d.id.as_str())) {
            continue;
        }
        let mut cites: Vec<usize> = Vec::new();
        for c in &d.basis {
            if let Some(Entry::Decision(a)) = index.find(&c.session, &c.id) {
                if a.time <= d.time {
                    if let Some(&i) = answers.get(&(a.session.id.as_str(), a.id.as_str())) {
                        if !cites.contains(&i) {
                            cites.push(i);
                        }
                    }
                }
            }
        }
        if cites.is_empty() || !seen_citing.insert((d.session.id.clone(), d.id.clone())) {
            continue;
        }
        let named: Vec<Value> = cites
            .iter()
            .map(|&i| json!({"session": aimed[i].session.name, "id": aimed[i].id}))
            .collect();
        items.push(Item {
            key: (d.time.clone(), d.session.name.clone(), d.id.clone()),
            after: cites,
            json: json!({
                "entry": "citing",
                "session": d.session.name,
                "session_id": d.session.id,
                "id": d.id,
                "time": d.time,
                "kind": d.kind,
                "outcome": d.outcome,
                "decider": d.decider,
                "cites": named,
            }),
        });
    }

    let mut entries = before_raise;
    let mut raise = json!({
        "entry": "raise",
        "session": q.session.name,
        "session_id": q.session.id,
        "id": q.id,
        "time": q.time,
        "kind": q.kind,
        "decider": q.decider,
        "written_by": questions::writer_of(q),
        "recipient": questions::recipient_of(q).map(|r| r.to_json()),
    });
    questions::add_need_fields(&mut raise, q);
    entries.push(raise);
    entries.extend(causal(items));
    entries.extend(unreadable(&index, backend, &q.session.id));

    // A `moot` or `settled-on-intent` in effect closes the question by its
    // own kind, and is never shown as an answer.
    let standing = questions::standing_kind(&resolution);
    let closed_by = resolution
        .in_effect
        .filter(|a| questions::is_lifecycle(&a.kind))
        .map(|a| {
            let mut out = json!({
                "kind": a.kind,
                "session": a.session.name,
                "id": a.id,
                "written_by": questions::writer_of(a),
                "time": a.time,
            });
            for field in [
                "reason",
                "superseded_by",
                "words",
                "at",
                "relayed_by",
                "source_link",
                "disposition",
                "responsible",
                "released",
            ] {
                if let Some(v) = questions::subject_str(a, field) {
                    out[field] = json!(v);
                }
            }
            out
        });
    let anomalies: Vec<Value> = resolution.anomalies.iter().map(|a| a.to_json()).collect();
    let in_effect = resolution
        .in_effect
        .filter(|a| !questions::is_lifecycle(&a.kind))
        .map(|a| {
            let mut out = json!({
                "session": a.session.name,
                "id": a.id,
                "outcome": a.outcome,
                "text": questions::subject_str(a, "text"),
                "decider": a.decider,
                "run_mode": a.authority.run_mode,
                "time": a.time,
            });
            add_choice(&mut out, a);
            super::attest::add_settled(&mut out, &index, backend, a);
            if a.prompt.is_some() && !questions::is_program_answer(a) {
                out["attestation"] = attestation(&index, backend, a);
            }
            out
        });
    let packet = questions::subject_str(q, "packet");
    let raiser = super::read::holder_now(backend, &q.session.name, &q.session.id);
    let content_stored =
        packet.is_some() && matches!(packets::read(backend, &raiser, &q.id), Ok(Some(_)));
    let status = index.status(q);
    let open = status == "in-effect" && resolution.in_effect.is_none();
    let mut question = json!({
        "id": q.id,
        "question": questions::subject_str(q, "question"),
        "text": questions::subject_str(q, "text"),
        "label": questions::label_of(q),
        "need": questions::need_of(q),
        "state": questions::subject_str(q, "state"),
        "packet": packet,
        "content_stored": content_stored,
        "recipient": questions::recipient_of(q).map(|r| r.to_json()),
        "key": questions::subject_str(q, "key"),
        "links_to": questions::subject_str(q, "links_to"),
        "time": q.time,
    });
    questions::add_need_fields(&mut question, q);
    questions::add_raised_in(&mut question, q);
    if let Some(from) = questions::subject_str(q, "adopted_from") {
        question["adopted_from"] = json!(from);
        question["adopted_history"] = json!(questions::subject_str(q, "adopted_history"));
    }
    // A session's close (an inherit, a dismissal or a plain moot) that a
    // verified person's answer overtook: the answer is in effect, and this
    // names what it overtook.
    let overtaken = resolution.overtaken_by().and_then(|by| {
        let f = resolution.first_close?;
        Some(json!({
            "entry": {"session": f.session.name, "id": f.id, "disposition": questions::subject_str(f, "disposition")},
            "by": {"session": by.session.name, "id": by.id},
        }))
    });
    let through_original = resolution
        .through_original
        .map(|a| json!({"session": a.session.name, "id": a.id, "original": a.target.as_ref().map(|t| format!("{}/{}", t.id, t.decision))}));
    Ok(json!({
        "overtaken": overtaken,
        "through_original": through_original,
        "v": FORMAT_VERSION,
        "identity": identity,
        "question": question,
        "raiser": {"name": q.session.name, "id": q.session.id},
        "run_mode": q.authority.run_mode,
        "successor": chain::run_successors(backend, &q.session.name).into_iter().next(),
        "status": status,
        "open": open,
        "addressee": resolution.current().map(|r| r.to_json()),
        "addressees": resolution.history.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
        "standing": standing,
        "answer": in_effect,
        "closed_by": closed_by,
        "anomalies": anomalies,
        "entries": entries,
        "unread": unread,
    }))
}

/// Add an answer's `option` and `meaning`, as recorded on it, to its
/// entry, only when the answer carries them: an answer recorded without an
/// option prints as it did before typed needs.
fn add_choice(e: &mut Value, answer: &DecisionBody) {
    for field in ["option", "meaning"] {
        if let Some(v) = questions::subject_str(answer, field) {
            e[field] = json!(v);
        }
    }
}

/// `items` sorted by key, each held back until every entry it must follow
/// is out.
fn causal(mut items: Vec<Item>) -> Vec<Value> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].key.cmp(&items[b].key));
    let mut out_done = vec![false; items.len()];
    let mut out = Vec::with_capacity(items.len());
    let mut pending: Vec<usize> = Vec::new();
    let ready = |i: usize, done: &[bool], items: &[Item]| items[i].after.iter().all(|&d| done[d]);
    for i in order {
        pending.push(i);
        while let Some(pos) = pending.iter().position(|&p| ready(p, &out_done, &items)) {
            let p = pending.remove(pos);
            out_done[p] = true;
            out.push(p);
        }
    }
    // A dependency the list doesn't hold can't be waited on.
    out.extend(pending);
    out.into_iter()
        .map(|i| std::mem::take(&mut items[i].json))
        .collect()
}

/// The files in any session's aimed area for the raiser's session id that
/// don't read, each with its session.
fn unreadable(index: &Index, backend: &Backend, raiser_id: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for (holder, entries) in index.sessions() {
        let bad: Vec<(&str, &str)> = entries
            .iter()
            .filter_map(|e| match e {
                Entry::Unreadable {
                    id: Some(i),
                    reason,
                    ..
                } => Some((i.as_str(), reason.as_str())),
                _ => None,
            })
            .collect();
        if bad.is_empty() {
            continue;
        }
        let listing = store::list_with(backend, holder, false);
        for (id, reason) in bad {
            let here = listing
                .found
                .iter()
                .any(|f| f.name == id && f.area == Area::Aimed(raiser_id.to_string()));
            if here {
                out.push(json!({
                    "entry": "unreadable",
                    "session": holder,
                    "id": id,
                    "counted": false,
                    "reason": "unreadable",
                    "detail": reason,
                }));
            }
        }
    }
    out
}
