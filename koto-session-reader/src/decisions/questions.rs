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

    /// Whether the attestation answer `body` carries checks out on this
    /// host: signed by a machine this host's own trust list holds, and
    /// bound to `question` as this host reads it now (`None` when it holds
    /// no copy). Only called for a body that carries an attestation; such
    /// an answer counts as the person's only when this returns true,
    /// whatever any host-local note says. A host that can't check
    /// signatures keeps the default: never verified.
    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        let _ = (body, question);
        false
    }

    /// Where the session `raiser` sits on the fleet tree, for the
    /// lifecycle writer rules, or `None` when this host can't read it. A
    /// host that returns `None` judges every lifecycle entry not written by
    /// the raiser itself out of rule, so the question stays open: the
    /// conservative reading.
    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        let _ = raiser;
        None
    }

    /// Whether the session `name` is in the same tree as `raiser`: they
    /// reach a common session going up.
    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        let _ = (raiser, name);
        false
    }

    /// The anchors superseding runs took over, read once for a whole read
    /// ([`Takeovers`]). A host that can't tell keeps the default, none, so
    /// only an anchor itself acts for it, and a stamped entry counts only
    /// from the anchor or a run continuing the addressee: the conservative
    /// reading.
    fn takeovers(&self) -> Takeovers {
        Takeovers::default()
    }
}

/// Which names stand for an anchor a superseding run took over, as one
/// read of the store gives them (koto#1007).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Takeovers {
    /// Each anchor taken over now, with the names standing for it: every
    /// later member of the run it handed over, from the first hop to the
    /// newest, and the anchor holding each. Such a name may answer, pass up
    /// and carry a question waiting on the anchor, as a run may one waiting
    /// on a run it continues.
    pub now: BTreeMap<String, BTreeSet<String>>,
    /// Each anchor some run of which was ever handed, through confirmed
    /// hops, to a run under another anchor, with the later members of that
    /// run and the anchors holding them. It reads only supersede markers
    /// and links, so unlike `now` it holds through a later hand-over or a
    /// live run opened under the old anchor. It lasts only while the
    /// sessions it reads are in the store: removing the superseded run, or
    /// a later member between it and the writer, ends it, and a question
    /// closed only by a stamped entry then reads open again, as one
    /// answered for a `session:` addressee does when that run is removed.
    /// An explicit removal refuses such a run for that question
    /// (`continued_answer`, koto#1101), unless forced.
    /// A [`STOOD_FOR`] stamp is honoured by it. It is looser than `now`: it
    /// skips the single-newest and no-live-run checks, so a stamp written
    /// by hand would count for either of two runs an anchor's runs were
    /// split between. koto never writes one that way; it stamps only an
    /// entry `now` allowed when it was written.
    pub once: BTreeMap<String, BTreeSet<String>>,
}

/// The subject field koto stamps on an answer, pass-up or carry it
/// accepted because its writer's run took over an anchor
/// ([`Runs::took_over`]): `anchor:<name>`. The entry keeps counting while
/// [`Takeovers::once`] holds for the writer and that anchor: through
/// another hand-over or a live run opened under the old anchor, but not
/// past the superseded run's removal. koto refuses these kinds through `decisions
/// record`, so only its own writers set the field.
pub const STOOD_FOR: &str = "stood_for";

/// A raiser's place on the fleet tree, as the lifecycle writer rules read
/// it. Each is a session or anchor name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RaiserTree {
    /// The raiser's own place: the anchor holding it, or itself.
    pub position: String,
    /// The sessions above the position on its dispatcher chain, nearest
    /// first.
    pub above: Vec<String>,
    /// The roots of the tree: the sessions on the chain with nothing above
    /// them.
    pub roots: Vec<String>,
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
    /// A lifecycle entry (`carried`, `moot`, `settled-on-intent`) written
    /// by a session its kind's writer rule doesn't allow: an anomaly, which
    /// leaves the question as it was.
    pub const WRITER: &str = "writer_not_allowed";
    /// A `carried` entry naming a holder outside the raiser's tree, or one
    /// that isn't a session or anchor.
    pub const OUTSIDE_TREE: &str = "outside_tree";
    /// A need whose stored `need_kind` isn't one this version knows: it
    /// reads as an `ask`.
    pub const NEED_KIND_UNKNOWN: &str = "need_kind_unknown";
    /// A need carrying a `need_kind` while raised to something other than
    /// a person: it reads as an `ask`.
    pub const NEED_KIND_NOT_PERSON: &str = "need_kind_not_person";
    /// A closing entry a session made, ordered after an inherit or a
    /// dismissal already in effect on its question: it counts toward
    /// nothing. A verified person's answer is never late.
    pub const LATE: &str = "late";
}

/// One lifecycle entry its writer rule refused: the question stays as it
/// was, and every read shows the entry as an anomaly naming its writer and
/// kind.
#[derive(Debug, Clone)]
pub struct Anomaly<'i> {
    pub entry: &'i DecisionBody,
    /// The writer the entry names (`written_by`), or the recording
    /// session's name when it names none.
    pub writer: String,
    pub kind: String,
    pub reason: &'static str,
}

impl Anomaly<'_> {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "session": self.entry.session.name,
            "id": self.entry.id,
            "kind": self.kind,
            "writer": self.writer,
            "reason": self.reason,
        })
    }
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

/// One option of a typed need, as its `options` subject field stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedOption {
    pub label: String,
    pub meaning: String,
    pub description: Option<String>,
}

impl NeedOption {
    /// The option as the reads print it: label and meaning, and the
    /// description when it has one.
    pub fn to_json(&self) -> Value {
        let mut o = serde_json::json!({"label": self.label, "meaning": self.meaning});
        if let Some(d) = &self.description {
            o["description"] = Value::String(d.clone());
        }
        o
    }
}

/// The kind of need a question is: its `need_kind` subject field, or `ask`
/// for one raised without it, carrying a kind this version doesn't know, or
/// carrying a kind while addressed to something other than a person (a
/// record no current koto writes), so such a record still counts as a
/// question rather than slipping out of the counts.
pub fn need_kind_of(question: &DecisionBody) -> &str {
    let person = matches!(recipient_of(question), Some(Recipient::Person(_)));
    match subject_str(question, "need_kind") {
        Some(k) if person && super::body::NEED_KINDS.contains(&k) => k,
        _ => "ask",
    }
}

/// Why `question`'s stored `need_kind` reads as `ask` instead of what it
/// says, as an entry for a read's `anomalies`: a kind this version doesn't
/// know, or a kind on a question raised to something other than a person.
/// `None` for a question with no `need_kind` (an older question, an `ask`
/// by default) or with one that reads as stored.
pub fn need_kind_anomaly(question: &DecisionBody) -> Option<Value> {
    let stored = question.subject.get("need_kind")?;
    let known = stored
        .as_str()
        .is_some_and(|k| super::body::NEED_KINDS.contains(&k));
    let reason = if !known {
        reasons::NEED_KIND_UNKNOWN
    } else if !matches!(recipient_of(question), Some(Recipient::Person(_))) {
        reasons::NEED_KIND_NOT_PERSON
    } else {
        return None;
    };
    Some(serde_json::json!({
        "session": question.session.name,
        "id": question.id,
        "kind": question.kind,
        "writer": writer_of(question),
        "reason": reason,
        "need_kind": stored,
    }))
}

/// A need's options as its subject stores them, or `None` when it has no
/// `options` field or one this version can't read (an element that isn't
/// an object with a string `label` and `meaning`).
pub fn options_of(question: &DecisionBody) -> Option<Vec<NeedOption>> {
    let list = question.subject.get("options")?.as_array()?;
    list.iter()
        .map(|o| {
            Some(NeedOption {
                label: o.get("label")?.as_str()?.to_string(),
                meaning: o.get("meaning")?.as_str()?.to_string(),
                description: o
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

/// The meaning `need` gives the option labelled `label`, compared byte for
/// byte, or `None` when the need offers no such option. Readers report this
/// meaning rather than the one an answer stores.
pub fn meaning_of(need: &DecisionBody, label: &str) -> Option<String> {
    options_of(need)?
        .into_iter()
        .find(|o| o.label == label)
        .map(|o| o.meaning)
}

/// Whether an escalation counts as a question for the open-question hold
/// and the owner gate: one with no `need_kind`, or with `need_kind: ask`
/// (an unknown kind reads as `ask`).
pub fn counts_as_question(body: &DecisionBody) -> bool {
    body.kind == "escalate" && need_kind_of(body) == "ask"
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
    backend: &'a dyn QuestionHost,
    cache: RefCell<BTreeMap<String, Vec<String>>>,
    trees: RefCell<BTreeMap<String, Option<RaiserTree>>>,
    in_tree: RefCell<BTreeMap<(String, String), bool>>,
    takeovers: RefCell<Option<Takeovers>>,
}

impl<'a> Runs<'a> {
    pub fn new(backend: &'a dyn QuestionHost) -> Self {
        Runs {
            backend,
            cache: RefCell::new(BTreeMap::new()),
            trees: RefCell::new(BTreeMap::new()),
            in_tree: RefCell::new(BTreeMap::new()),
            takeovers: RefCell::new(None),
        }
    }

    /// [`Runs::new`], with the takeovers a caller already read from its own
    /// listing of the store, so the read doesn't list it again.
    pub fn with_takeovers(backend: &'a dyn QuestionHost, takeovers: Takeovers) -> Self {
        let runs = Runs::new(backend);
        *runs.takeovers.borrow_mut() = Some(takeovers);
        runs
    }

    /// Whether `anchor`'s names in `pick` of the takeovers include `name`.
    /// The host's takeovers are read once, the first time a read needs
    /// them, unless the caller handed them in.
    fn in_takeovers(
        &self,
        pick: fn(&Takeovers) -> &BTreeMap<String, BTreeSet<String>>,
        name: &str,
        anchor: &str,
    ) -> bool {
        if self.takeovers.borrow().is_none() {
            let t = self.backend.takeovers();
            *self.takeovers.borrow_mut() = Some(t);
        }
        self.takeovers
            .borrow()
            .as_ref()
            .and_then(|t| pick(t).get(anchor))
            .is_some_and(|names| names.contains(name))
    }

    /// The raiser's place on the tree ([`QuestionHost::raiser_tree`]),
    /// read once per raiser for the rest of the read.
    pub fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        if let Some(hit) = self.trees.borrow().get(raiser) {
            return hit.clone();
        }
        let tree = self.backend.raiser_tree(raiser);
        self.trees
            .borrow_mut()
            .insert(raiser.to_string(), tree.clone());
        tree
    }

    /// [`QuestionHost::in_raiser_tree`], read once per pair.
    pub fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        let key = (raiser.to_string(), name.to_string());
        if let Some(hit) = self.in_tree.borrow().get(&key) {
            return *hit;
        }
        let found = self.backend.in_raiser_tree(raiser, name);
        self.in_tree.borrow_mut().insert(key, found);
        found
    }

    /// The backend the runs are read from.
    pub fn backend(&self) -> &'a dyn QuestionHost {
        self.backend
    }

    /// Whether `name` stands for `anchor` because its run took the anchor
    /// over ([`Takeovers::now`]).
    pub fn took_over(&self, name: &str, anchor: &str) -> bool {
        self.in_takeovers(|t| &t.now, name, anchor)
    }

    /// Whether entry `e`, recorded or written by `name`, carries koto's
    /// [`STOOD_FOR`] stamp for `anchor` and `name` once took that anchor
    /// over ([`Takeovers::once`]).
    pub fn stood_for(&self, e: &DecisionBody, name: &str, anchor: &str) -> bool {
        subject_str(e, STOOD_FOR) == Some(format!("anchor:{anchor}").as_str())
            && self.in_takeovers(|t| &t.once, name, anchor)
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
/// `current` names, or stands for an anchor `current` names because its
/// run took that anchor over ([`Runs::took_over`]).
pub fn addressed_to(runs: &Runs, current: &Recipient, recorder: &str) -> bool {
    runs.stands_for(recorder)
        .iter()
        .any(|s| waits_on_session(current, s))
        || matches!(current, Recipient::Anchor(a) if runs.took_over(recorder, a))
}

/// [`addressed_to`] for a stored entry `e` recorded in `recorder`: also
/// true when koto stamped `e` as written for the anchor `current` names
/// and the recorder once took that anchor over ([`Runs::stood_for`]), so
/// an answer or pass-up that counted when written keeps counting.
pub fn addressed_entry(runs: &Runs, current: &Recipient, recorder: &str, e: &DecisionBody) -> bool {
    addressed_to(runs, current, recorder)
        || matches!(current, Recipient::Anchor(a) if runs.stood_for(e, recorder, a))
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

/// The writer a lifecycle entry names: its `written_by`, or the recording
/// session's name for a body that names none.
pub fn writer_of(e: &DecisionBody) -> &str {
    e.written_by.as_deref().unwrap_or(&e.session.name)
}

/// Whether `kind` is a lifecycle kind.
pub fn is_lifecycle(kind: &str) -> bool {
    super::body::LIFECYCLE_KINDS.contains(&kind)
}

/// Judge lifecycle entry `e` of `question` against its kind's writer
/// rule: `None` when it stands, else why it doesn't.
///
/// - `carried` from the raiser (or a session continuing it, which is how a
///   replacement run's open step writes), a session at the raiser's place,
///   one above it on its dispatcher chain, or one standing for an anchor
///   at that place or on that chain because its run took the anchor over
///   ([`Runs::took_over`]), and only to a session or anchor in the
///   raiser's tree.
/// - `moot` from the raiser, a session continuing it, or its dispatcher
///   chain.
/// - `settled-on-intent` only from a root of the question's own tree.
///
/// The writer is the anchor koto stamped in `written_by` when it wrote the
/// entry, never one the caller named. It stands for itself and the
/// sessions it continues through a confirmed succession
/// ([`Runs::stands_for`]): a session that superseded one at the raiser's
/// place or on its chain holds that place, and one that superseded a root
/// is the root.
pub fn lifecycle_rule(
    index: &Index,
    runs: &Runs,
    question: &DecisionBody,
    e: &DecisionBody,
) -> Option<&'static str> {
    let writer = writer_of(e);
    let raiser = question.session.name.as_str();
    let by_raiser = index
        .holders(e)
        .iter()
        .any(|h| raised_by(runs, question, h, &e.session.id));
    let tree = runs.raiser_tree(raiser);
    // A writer stands for itself and every session it superseded: a run
    // that replaced a session on the chain, or a root, holds its place.
    let stands = runs.stands_for(writer);
    let on_chain = tree.as_ref().is_some_and(|t| {
        stands
            .iter()
            .any(|w| &t.position == w || t.above.contains(w))
    });
    // A writer standing for an anchor on the chain because its run took
    // that anchor over holds the anchor's place for a carry (koto#1007).
    // So does one whose carry koto stamped as written for such an anchor
    // when it took it over, whatever the lane did since. Read only when
    // nothing else lets the writer carry, since it reads the whole store.
    let took_over_chain = || {
        tree.as_ref().is_some_and(|t| {
            std::iter::once(&t.position)
                .chain(t.above.iter())
                .any(|p| runs.took_over(writer, p) || runs.stood_for(e, writer, p))
        })
    };
    match e.kind.as_str() {
        "carried" => {
            if !(by_raiser || on_chain || took_over_chain()) {
                return Some(reasons::WRITER);
            }
            match subject_str(e, "to").map(Recipient::parse) {
                Some(Recipient::Session(n) | Recipient::Anchor(n))
                    if runs.in_raiser_tree(raiser, &n) =>
                {
                    None
                }
                _ => Some(reasons::OUTSIDE_TREE),
            }
        }
        "moot" => (!(by_raiser || on_chain)).then_some(reasons::WRITER),
        "settled-on-intent" => {
            let root = tree.is_some_and(|t| stands.iter().any(|w| t.roots.contains(w)));
            (!root).then_some(reasons::WRITER)
        }
        _ => Some(reasons::WRITER),
    }
}

/// The addressee history and the pass-ups (and carries) that built it;
/// see [`addressees`].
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
    // A `carried` that keeps its writer rule moves the question as a
    // pass-up does, in the same causal order; one that doesn't is an
    // anomaly and moves nothing.
    let carries: Vec<&DecisionBody> =
        distinct(index.lifecycle_of(&question.session.id, &question.id))
            .into_iter()
            .filter(|e| e.kind == "carried" && lifecycle_rule(index, runs, question, e).is_none())
            .collect();
    if !carries.is_empty() {
        pending.extend(carries);
        pending.sort_by(|a, b| order_key(a).cmp(&order_key(b)));
    }
    loop {
        let current = history
            .last()
            .expect("the history starts with one recipient");
        let next = pending.iter().position(|r| {
            if r.kind == "carried" {
                return subject_str(r, "to")
                    .map(Recipient::parse)
                    .is_some_and(|to| {
                        matches!(to, Recipient::Session(_) | Recipient::Anchor(_)) && &to != current
                    });
            }
            recipient_of(r).is_some_and(|to| {
                !matches!(to, Recipient::Untyped(_)) && &to != current && destination_kept(r, &to)
            }) && (may_pass(runs, question, current, &r.session.name, &r.session.id)
                || addressed_entry(runs, current, &r.session.name, r))
        });
        let Some(i) = next else { break };
        let r = pending.remove(i);
        let to = if r.kind == "carried" {
            subject_str(r, "to").map(Recipient::parse)
        } else {
            recipient_of(r)
        };
        history.push(to.expect("checked above"));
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

/// The values [`settled_by`] reports.
pub mod settled {
    /// A person, at a prompt or in a typed turn.
    pub const PERSON: &str = "person";
    /// A person, through a program acting for them.
    pub const PERSON_PROGRAM: &str = "person-program";
    /// A session.
    pub const SESSION: &str = "session";
    /// The reading of a person's answer entered through a program.
    pub const PROGRAM_READING: &str = "program";
    /// The reading of a person's prompt or typed answer.
    pub const VERIFIED_READING: &str = super::super::prompt::VERIFIED;
}

/// Whether `entry` was entered for a person by a program: a person decider
/// with surface [`super::decider::PROGRAM_SURFACE`]. Its shape only; whether
/// it counts is [`counts_as_person`]'s to say.
pub fn is_program_answer(entry: &DecisionBody) -> bool {
    matches!(
        &entry.decider,
        Decider::Person { surface, .. } if surface == super::decider::PROGRAM_SURFACE
    )
}

/// What a read reports as having settled an entry ([`settled_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettledBy<'a> {
    /// [`settled::PERSON`], [`settled::PERSON_PROGRAM`], or the decider's
    /// kind otherwise ([`settled::SESSION`] for a session's answer or
    /// settle).
    pub settled_by: &'static str,
    /// [`settled::VERIFIED_READING`] for a person's prompt or typed answer
    /// (what it claims: a read that can't confirm it on this host prints the
    /// remote reading instead), [`settled::PROGRAM_READING`] for a program
    /// answer, and `None` for a session's entry.
    pub reading: Option<&'static str>,
    /// The program's name, for a program answer only.
    pub program: Option<&'a str>,
}

/// Who a read reports as having settled `entry`, from the entry alone. A
/// program answer always reads [`settled::PERSON_PROGRAM`] with reading
/// [`settled::PROGRAM_READING`], whatever its program's name and whether or
/// not it counts here: never `person` and never a verified reading.
pub fn settled_by(entry: &DecisionBody) -> SettledBy<'_> {
    match &entry.decider {
        Decider::Person { program, .. } if is_program_answer(entry) => SettledBy {
            settled_by: settled::PERSON_PROGRAM,
            reading: Some(settled::PROGRAM_READING),
            program: program.as_deref(),
        },
        Decider::Person { .. } => SettledBy {
            settled_by: settled::PERSON,
            reading: Some(settled::VERIFIED_READING),
            program: None,
        },
        d => SettledBy {
            settled_by: d.kind(),
            reading: None,
            program: None,
        },
    }
}

/// Whether `answer` has the shape of a program answer that can count: an
/// `answered` answer by a person through a program, choosing an option,
/// with no prompt and no attestation.
fn program_shaped(answer: &DecisionBody) -> bool {
    is_program_answer(answer)
        && answer.kind == "answer"
        && answer.outcome == "answered"
        && answer.prompt.is_none()
        && answer.attestation.is_none()
        && person_handle(answer).is_some()
        && subject_str(answer, "option").is_some()
}

/// Whether `answer` counts as the person's on this host: a person's prompt
/// or typed answer this host verified ([`verified_person`]), or a program
/// answer ([`is_program_answer`]) that chose an option, carries no prompt,
/// and that this host's note in one of its holders' directories lists. A
/// program answer never counts by the prompt rule, and one this host's note
/// doesn't list (a copy synced from another machine) never counts.
pub fn counts_as_person(index: &Index, backend: &dyn QuestionHost, answer: &DecisionBody) -> bool {
    if is_program_answer(answer) {
        return program_shaped(answer)
            && index
                .holders(answer)
                .iter()
                .any(|h| backend.verified_in(h, answer));
    }
    verified_person(index, backend, answer)
}

/// [`counts_as_person`] for the copy of `answer` read from session
/// directory `holder`: a program answer by this host's note there; any other
/// answer by its attestation when it carries one (checked against the
/// question `index` holds, or with no question when there is no index),
/// else by this host's note there. The caller has checked the rest of a
/// person's answer's shape.
pub fn counts_as_person_in(
    index: Option<&Index>,
    backend: &dyn QuestionHost,
    holder: &str,
    answer: &DecisionBody,
) -> bool {
    if is_program_answer(answer) {
        return program_shaped(answer) && backend.verified_in(holder, answer);
    }
    match (&answer.attestation, index) {
        (Some(_), Some(index)) => attested(index, backend, answer),
        (Some(_), None) => backend.attestation_verified(answer, None),
        (None, _) => backend.verified_in(holder, answer),
    }
}

/// Whether `answer` is a person's answer this host verified: an
/// `answered` answer by a person decider carrying a prompt that the
/// host-local note of one of its holders lists. A copy that arrived by
/// import or by a pull reads as a remote session's answer instead, and is
/// judged as an answer of the session holding it. Counting sites use
/// [`counts_as_person`], which adds program answers.
pub fn verified_person(index: &Index, backend: &dyn QuestionHost, answer: &DecisionBody) -> bool {
    answer.kind == "answer"
        && answer.outcome == "answered"
        && answer.prompt.is_some()
        && person_handle(answer).is_some()
        && match &answer.attestation {
            Some(_) => attested(index, backend, answer),
            None => index
                .holders(answer)
                .iter()
                .any(|h| backend.verified_in(h, answer)),
        }
}

/// Whether `answer`'s attestation checks out on this host, against the
/// question it answers as this host's index reads it.
fn attested(index: &Index, backend: &dyn QuestionHost, answer: &DecisionBody) -> bool {
    let question = answer.target.as_ref().and_then(|t| question_of(index, t));
    backend.attestation_verified(answer, question)
}

/// The `sequence` an answer's attestation carries: its position among the
/// answers to its question when it was signed. 0 for an answer with none.
pub fn sequence_of(answer: &DecisionBody) -> u64 {
    answer
        .attestation
        .as_ref()
        .and_then(|a| a.get("sequence"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The person answer in effect among `persons`: among those no other of
/// them cites in its basis (all of them when every one is cited), the one
/// with the highest attested [`sequence_of`], then the later by time (then
/// session name, then id). The sequence is signed and the time isn't, so an
/// older signed answer copied with a newer time never displaces a newer
/// one.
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
        .max_by(|a, b| (sequence_of(a), order_key(a)).cmp(&(sequence_of(b), order_key(b))))
}

/// The verified person answer in effect on the question whose identity is
/// `(raiser's session id, question id)`, if any.
pub fn person_in_effect<'i>(
    index: &'i Index,
    backend: &dyn QuestionHost,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    person_in_effect_by(index, backend, session_id, id, |_| true)
}

/// [`person_in_effect`] among the answers `keep` admits.
fn person_in_effect_by<'i>(
    index: &'i Index,
    backend: &dyn QuestionHost,
    session_id: &str,
    id: &str,
    keep: impl Fn(&DecisionBody) -> bool,
) -> Option<&'i DecisionBody> {
    let persons: Vec<&DecisionBody> = distinct(index.answers_of(session_id, id))
        .into_iter()
        .filter(|a| keep(a))
        .filter(|a| counts_as_person(index, backend, a))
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
/// An answer recorded in the raiser itself (its session id is the
/// question's), through a program or given in the anchor that asked, went
/// with the raiser, as the raiser's settles do, so no copy
/// of one that survives (an imported or hand-copied directory) stands for
/// the gone question. One recorded in a session continuing the raiser has
/// another session id and still counts.
///
/// What this can't see: a reversal recorded in the raiser itself went with
/// the raiser, and a replacing answer whose session was forced out (retention
/// keeps a session holding a verified person answer otherwise) leaves the
/// one it replaced looking in effect.
pub fn gone_question_answer<'i>(
    index: &'i Index,
    backend: &dyn QuestionHost,
    session_id: &str,
    id: &str,
) -> Option<&'i DecisionBody> {
    if index.winner_of(session_id, id).is_some() {
        return None;
    }
    person_in_effect_by(index, backend, session_id, id, |a| {
        a.session.id != session_id
    })
}

/// The original an adopted item was inherited from: its `adopted_from`
/// identity, `<decider session id>/<record id>`, split.
pub fn adopted_from(item: &DecisionBody) -> Option<(&str, &str)> {
    subject_str(item, "adopted_from")?
        .split_once('/')
        .filter(|(sid, id)| !sid.is_empty() && !id.is_empty())
}

/// The verified person's answer that closes an adopted item through its
/// original or an older question: the person answer in effect on the
/// `adopted_from` question, wherever this store holds it and whatever that
/// question asks, else on the question that one was adopted from, and so on
/// back while each asks the same as the item ([`same_ask`]).
/// An owner who answers the child's question
/// from the prompt they already had has answered the item the parent
/// inherited, so a reader treats the adopted item as answered and
/// nobody asks the owner again. `None` for an item not adopted, or when the
/// walk back ends with no such answer: at a question that was adopted from
/// none, asks something else, or isn't found (`held_question` says when
/// that happens to a read of only some of the sessions), or when the links
/// lead back to one another.
pub fn adopted_closed<'i>(
    index: &'i Index,
    backend: &dyn QuestionHost,
    item: &DecisionBody,
) -> Option<&'i DecisionBody> {
    let mut from = adopted_from(item)?;
    if let Some(answer) = person_in_effect(index, backend, from.0, from.1) {
        return Some(answer);
    }
    let mut seen = BTreeSet::new();
    while seen.insert(from) {
        let older = held_question(index, from.0, from.1).filter(|q| same_ask(item, q))?;
        if let Some(answer) = person_in_effect(index, backend, from.0, from.1) {
            return Some(answer);
        }
        from = adopted_from(older)?;
    }
    None
}

/// The fields a need file holds, each stored in the escalate's subject.
/// `context` and `problem` are the paragraphs a person reads before the
/// question; with each option's `reason` they are the parts the person
/// boundary asks of an ask, and koto writes them into the content it builds
/// from the need.
pub const NEED_FIELDS: [&str; 4] = ["need_kind", "options", "context", "problem"];

/// Whether `a` and `b` put the same thing to the person: the question, its
/// text, a need's fields (its options with their descriptions among them)
/// and the stored content, by its digest. Who it waits on, when it was
/// raised and what it links to may differ.
pub fn same_ask(a: &DecisionBody, b: &DecisionBody) -> bool {
    ["question", "text", "packet"]
        .iter()
        .chain(NEED_FIELDS.iter())
        .all(|f| a.subject.get(*f) == b.subject.get(*f))
}

/// The question `id` of session id `sid`; `None` when it isn't in the store
/// or two claims to the session id can't be told apart.
///
/// A lazy index is asked for the session the question was raised in, by the
/// names on record for it: the session its id is claimed by, and the name each
/// lifecycle entry aimed at the question gives ([`QuestionIndex::lifecycle_of`];
/// an answer or a pass-up isn't looked at). One no longer in the store under
/// such a name isn't searched for under another. Every session is asked for
/// only when there is no name, or when a session read under one holds no such
/// question.
fn held_question<'i>(index: &'i Index, sid: &str, id: &str) -> Option<&'i DecisionBody> {
    use super::claims::IdClaim;
    let maps = index.maps();
    let holder = match maps.claims.get(sid) {
        Some(IdClaim::Ambiguous(_)) => return None,
        Some(IdClaim::Held(holder)) => Some(holder.as_str()),
        None => None,
    };
    let held = maps.sessions.values().flatten().find_map(|e| match e {
        Entry::Decision(b) if b.session.id == sid && b.id == id => Some(&**b),
        _ => None,
    });
    // Until every entry aimed at it is read, one may still name its session.
    if held.is_some() || !index.need_target(sid) {
        return held;
    }
    let named = index.lifecycle_of(sid, id).into_iter();
    let named = named.filter_map(|e| Some(e.target.as_ref()?.name.as_str()));
    let names: BTreeSet<&str> = holder.into_iter().chain(named).collect();
    let mut read = names.iter().filter(|n| index.need_session(n));
    if names.is_empty() || read.any(|n| maps.sessions.contains_key(*n)) {
        index.need_all();
    }
    None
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
    // An id a replace absorbed is read from the session holding it now,
    // and from nowhere when two claims to it can't be told apart.
    match index.maps().claims.get(&target.id) {
        Some(super::claims::IdClaim::Held(holder)) => {
            return match index.find(holder, &target.decision) {
                Some(Entry::Decision(b)) if matches(b) => Some(&**b),
                _ => None,
            };
        }
        Some(super::claims::IdClaim::Ambiguous(_)) => return None,
        None => {}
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
    backend: &dyn QuestionHost,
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
        let program = is_program_answer(a);
        if a.kind != "answer" || a.outcome != "answered" || (a.prompt.is_none() && !program) {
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
        if !counts_as_person_in(Some(index), backend, &c.session, a) {
            why.push(if program {
                format!("{named} is a program's answer this host's note doesn't list")
            } else {
                format!("{named} reads as a remote session's answer")
            });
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
    /// An answer that counts as the person's ([`counts_as_person`]).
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
    /// The closing entry in effect: `None` while the question is open. A
    /// `moot` or `settled-on-intent` entry closes a question too; its kind
    /// says which it is, and it is never an answer.
    pub in_effect: Option<&'i DecisionBody>,
    /// The lifecycle entries their writer rule refused.
    pub anomalies: Vec<Anomaly<'i>>,
    /// The earliest counted inherit or dismissal (a `moot` carrying a
    /// `disposition`). Session-made closing entries ordered after it are
    /// late ([`reasons::LATE`]). When a verified person's answer is in
    /// effect instead, this entry was overtaken by it.
    pub final_close: Option<&'i DecisionBody>,
    /// The earliest counted close a session made, of any kind: an inherit,
    /// a dismissal or a plain moot. When a verified person's answer is in
    /// effect instead, this entry was overtaken by it.
    pub first_close: Option<&'i DecisionBody>,
    /// For an adopted item: the verified person answer to its original or
    /// an older question ([`adopted_closed`]), when that is what is in
    /// effect. It is aimed at that question, not at this item.
    pub through_original: Option<&'i DecisionBody>,
}

impl Resolution<'_> {
    /// The verified person's answer that overtook a session's close: in
    /// effect while [`Resolution::first_close`] counted too.
    pub fn overtaken_by(&self) -> Option<&DecisionBody> {
        let close = self.first_close?;
        self.in_effect.filter(|e| !same(e, close))
    }
}

/// Whether `e` is an inherit or a dismissal: a `moot` carrying a
/// `disposition`. A plain `koto decisions moot` writes none.
pub fn is_disposition_moot(e: &DecisionBody) -> bool {
    e.kind == "moot" && subject_str(e, "disposition").is_some_and(|d| !d.trim().is_empty())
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
            if counts_as_person(index, backend, e) {
                return (true, None, true);
            }
            if matches!(current, Recipient::Person(_)) {
                return (false, Some(reasons::WAITS_ON_PERSON), false);
            }
            // A program answer this host doesn't count is the person's or
            // nothing: it never counts as its holder session's answer.
            if is_program_answer(e) {
                return (false, Some(reasons::NOT_ADDRESSEE), false);
            }
            if holders.iter().any(|h| addressed_entry(runs, current, h, e)) {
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
            anomalies: Vec::new(),
            final_close: None,
            first_close: None,
            through_original: None,
        };
    };
    let mut closing: Vec<Judged> = distinct(index.answers_of(&question.session.id, &question.id))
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
    let mut anomalies = Vec::new();
    for e in distinct(index.lifecycle_of(&question.session.id, &question.id)) {
        let verdict = lifecycle_rule(index, runs, question, e);
        if let Some(reason) = verdict {
            anomalies.push(Anomaly {
                entry: e,
                writer: writer_of(e).to_string(),
                kind: e.kind.clone(),
                reason,
            });
        }
        if e.kind != "carried" {
            closing.push(Judged {
                entry: e,
                counted: verdict.is_none(),
                reason: verdict,
                person: false,
            });
        }
    }
    // An inherit or a dismissal in effect closes the question against every
    // closing entry a session makes after it. It never closes it against a
    // verified person's answer: the owner's word counts wherever it falls in
    // order, and overtakes the inherit or dismissal. It is final only when
    // it is the first session-made close: one ordered after an earlier
    // counted close (a race the writers' checks lose) closes nothing.
    let first_close = closing
        .iter()
        .filter(|j| j.counted && !j.person)
        .map(|j| j.entry)
        .min_by(|a, b| order_key(a).cmp(&order_key(b)));
    let final_close = closing
        .iter()
        .filter(|j| j.counted && !j.person)
        .map(|j| j.entry)
        .min_by(|a, b| order_key(a).cmp(&order_key(b)))
        .filter(|e| is_disposition_moot(e));
    if let Some(f) = final_close {
        for j in closing.iter_mut() {
            if j.counted && !j.person && !same(j.entry, f) && order_key(j.entry) > order_key(f) {
                j.counted = false;
                j.reason = Some(reasons::LATE);
            }
        }
    }
    let persons: Vec<&DecisionBody> = closing
        .iter()
        .filter(|j| j.counted && j.person)
        .map(|j| j.entry)
        .collect();
    // An adopted item is answered when a verified person answered its
    // original: that answer stands over any session's close of the item,
    // as it would on the original itself.
    let through_original = adopted_closed(index, runs.backend(), question);
    let in_effect = person_winner(&persons).or(through_original).or_else(|| {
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
        anomalies,
        final_close,
        first_close,
        through_original: through_original.filter(|t| in_effect.is_some_and(|e| same(e, t))),
    }
}

/// How a question stands, by the kind of what closed it: `open`, still
/// waiting; `carried`, still waiting, on a holder a `carried` entry moved it
/// to; `answered`, `settled` or `withdrawn` for an answer in effect; `moot`
/// or `settled-on-intent` for a lifecycle entry in effect.
pub fn standing_kind(r: &Resolution) -> &'static str {
    match r.in_effect {
        Some(e) if e.kind == "moot" => "moot",
        Some(e) if e.kind == "settled-on-intent" => "settled-on-intent",
        Some(e) => match e.outcome.as_str() {
            "settled" => "settled",
            "withdrawn" => "withdrawn",
            _ => "answered",
        },
        None if r.applied.last().is_some_and(|a| a.kind == "carried") => "carried",
        None => "open",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A typed need as koto stores it.
    const NEED: &str = r#"{"v":1,"id":"000000000001","session":{"name":"raiser","id":"ec7edc9b-977e-4de4-8350-4be248384024"},"time":"2026-12-17T04:09:33.427Z","state":"work","log_seq":3,"kind":"escalate","outcome":"escalated","subject":{"need_kind":"ask","options":[{"label":"yes","meaning":"confirmed"},{"label":"no","meaning":"declined","description":"keep the old default"}],"packet":"sha256:112952fa3d4c7991bc3322d10d8c6edc647c701d8844a15f472b1973553007c5","question":"Ship the default?","recipient":"person:owner","text":"ship it"},"decider":{"kind":"session","session":{"value":"raiser","source":"observed"},"harness":{"value":"","source":"observed"},"anchor":{"value":"","source":"observed"},"agent":{"value":"unknown","source":"observed"},"defaulted":false},"authority":{"kind":"dispatch","level":null,"grants":[],"source":"handed","dispatcher":"none","run_mode":{"value":"unknown","source":"observed"}},"chain":{"links":[],"incomplete":false},"basis":[],"evidence":[],"written_by":"raiser"}"#;

    /// An answer to it carrying the option and meaning, and a field a later
    /// koto might add, which this reader must tolerate.
    const ANSWER: &str = r#"{"v":1,"id":"000000000001","session":{"name":"answerer","id":"0e0fd616-b639-42bb-8bba-2dc0379dffbe"},"time":"2026-12-17T04:10:00.000Z","state":"work","log_seq":3,"kind":"answer","outcome":"answered","subject":{"id":"000000000001","meaning":"declined","option":"no","session":"raiser","settled_by":"later-field","text":"no"},"decider":{"kind":"session","session":{"value":"answerer","source":"observed"},"harness":{"value":"","source":"observed"},"anchor":{"value":"","source":"observed"},"agent":{"value":"unknown","source":"observed"},"defaulted":false},"authority":{"kind":"dispatch","level":null,"grants":[],"source":"handed","dispatcher":"none","run_mode":{"value":"unknown","source":"observed"}},"chain":{"links":[],"incomplete":false},"basis":[],"evidence":[],"target":{"name":"raiser","id":"ec7edc9b-977e-4de4-8350-4be248384024","decision":"000000000001"},"written_by":"answerer"}"#;

    /// A host whose note lists every answer: the most generous reading.
    struct NotesEverything;

    impl QuestionHost for NotesEverything {
        fn run_predecessors(&self, _: &str) -> Vec<String> {
            Vec::new()
        }

        fn verified_in(&self, _: &str, _: &DecisionBody) -> bool {
            true
        }
    }

    struct Held(super::super::index::Maps);

    impl QuestionIndex for Held {
        fn maps(&self) -> &super::super::index::Maps {
            &self.0
        }
        fn need_session(&self, _: &str) -> bool {
            true
        }
        fn need_target(&self, _: &str) -> bool {
            true
        }
        fn need_all(&self) {}
    }

    /// [`ANSWER`] entered by a person through a program: surface
    /// `program`, a program name, an option and no prompt.
    fn program_answer() -> DecisionBody {
        let mut v: Value = serde_json::from_str(ANSWER).unwrap();
        v["decider"] = serde_json::json!({
            "kind": "person",
            "handle": {"value": "owner", "source": "handed"},
            "surface": super::super::decider::PROGRAM_SURFACE,
            "entering": {
                "session": {"value": "answerer", "source": "observed"},
                "harness": {"value": "", "source": "observed"},
                "anchor": {"value": "", "source": "observed"}
            },
            "program": "owner-app"
        });
        DecisionBody::parse(v.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn a_program_answer_is_no_verified_person_answer() {
        let answer = program_answer();
        assert_eq!(person_handle(&answer), Some("owner"));
        let mut sessions = BTreeMap::new();
        sessions.insert(
            "answerer".to_string(),
            vec![Entry::Decision(Box::new(answer.clone()))],
        );
        let index = Held(super::super::index::Maps::new(sessions, BTreeMap::new()));
        assert!(!verified_person(&index, &NotesEverything, &answer));
    }

    const HOST: [u8; 32] = [7; 32];
    const OTHER_HOST: [u8; 32] = [9; 32];

    /// A host whose note lines are `lines`, matched the way koto matches
    /// its `koto-verified-here` note: the line koto would write for this
    /// host ([`HOST`]), the holder's directory name and the stored body.
    struct NoteHost {
        lines: Vec<(String, String)>,
    }

    impl NoteHost {
        /// A host whose note in `holder`'s directory holds `line`.
        fn with(holder: &str, line: String) -> Self {
            NoteHost {
                lines: vec![(holder.to_string(), line)],
            }
        }

        fn empty() -> Self {
            NoteHost { lines: Vec::new() }
        }
    }

    impl QuestionHost for NoteHost {
        fn run_predecessors(&self, _: &str) -> Vec<String> {
            Vec::new()
        }

        fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
            let want = super::super::prompt::note_line(&HOST, holder, body);
            self.lines.iter().any(|(h, l)| h == holder && *l == want)
        }
    }

    fn index_of(answer: &DecisionBody) -> Held {
        let mut sessions = BTreeMap::new();
        sessions.insert(
            "answerer".to_string(),
            vec![Entry::Decision(Box::new(answer.clone()))],
        );
        Held(super::super::index::Maps::new(sessions, BTreeMap::new()))
    }

    /// Whether `answer`, held in `answerer`, counts on `host`, judged both
    /// over the index and for the one holder; the two must agree.
    fn counts(answer: &DecisionBody, host: &NoteHost) -> bool {
        let index = index_of(answer);
        let all = counts_as_person(&index, host, answer);
        let held = counts_as_person_in(Some(&index), host, "answerer", answer);
        assert_eq!(all, held, "{answer:?}");
        all
    }

    fn noted(answer: &DecisionBody) -> NoteHost {
        NoteHost::with(
            "answerer",
            super::super::prompt::note_line(&HOST, "answerer", answer),
        )
    }

    fn a_prompt() -> super::super::prompt::Prompt {
        super::super::prompt::Prompt {
            harness: "h".into(),
            call: "c".into(),
            position: 1,
            mark: super::super::decider::Sourced::observed(super::super::prompt::VERIFIED),
            typed: None,
        }
    }

    /// [`program_answer`] given to a question prompt instead.
    fn prompt_answer() -> DecisionBody {
        let mut answer = program_answer();
        let Decider::Person {
            surface, program, ..
        } = &mut answer.decider
        else {
            panic!("a person's answer");
        };
        *surface = "prompt".into();
        *program = None;
        answer.prompt = Some(a_prompt());
        answer
    }

    /// `answer`, to the gone raiser's need, held in `holder` with
    /// session id `holder_id`, noted there, read with no raiser in the
    /// store: whether it stands for the gone question.
    fn stands_for_gone(mut answer: DecisionBody, holder: &str, holder_id: &str) -> bool {
        answer.session.name = holder.to_string();
        answer.session.id = holder_id.to_string();
        let target = answer.target.clone().unwrap();
        let mut sessions = BTreeMap::new();
        sessions.insert(
            holder.to_string(),
            vec![Entry::Decision(Box::new(answer.clone()))],
        );
        let index = Held(super::super::index::Maps::new(sessions, BTreeMap::new()));
        let host = NoteHost::with(
            holder,
            super::super::prompt::note_line(&HOST, holder, &answer),
        );
        assert!(counts_as_person_in(Some(&index), &host, holder, &answer));
        gone_question_answer(&index, &host, &target.id, &target.decision).is_some()
    }

    #[test]
    fn a_program_answer_recorded_in_the_gone_raiser_does_not_stand_for_it() {
        // A copy of the raiser's own directory survives under its name: the
        // answer's session id is the question's, so it went with the raiser.
        assert!(!stands_for_gone(
            program_answer(),
            "raiser",
            "ec7edc9b-977e-4de4-8350-4be248384024"
        ));
        // Recorded in a session continuing the raiser: another session id,
        // and it still stands.
        assert!(stands_for_gone(
            program_answer(),
            "successor",
            "5b0f4c55-3c4e-4d5b-9b5e-6a3e0c7f9a21"
        ));
    }

    #[test]
    fn a_prompt_answer_recorded_in_the_gone_raiser_does_not_stand_for_it() {
        // Given in the anchor that asked: it went with the anchor.
        let gone = "ec7edc9b-977e-4de4-8350-4be248384024";
        assert!(!stands_for_gone(prompt_answer(), "raiser", gone));
        // Given in any other session, it still stands.
        let other = "5b0f4c55-3c4e-4d5b-9b5e-6a3e0c7f9a21";
        assert!(stands_for_gone(prompt_answer(), "answerer", other));
    }

    #[test]
    fn a_program_answer_counts_only_with_this_hosts_note_line() {
        let answer = program_answer();
        assert!(counts(&answer, &noted(&answer)));
        assert!(!counts(&answer, &NoteHost::empty()));
    }

    #[test]
    fn a_note_line_sealed_for_another_host_or_directory_does_not_count() {
        let answer = program_answer();
        let other_host = super::super::prompt::note_line(&OTHER_HOST, "answerer", &answer);
        assert!(!counts(&answer, &NoteHost::with("answerer", other_host)));
        // The line written for another session directory, copied here.
        let copied = super::super::prompt::note_line(&HOST, "elsewhere", &answer);
        assert!(!counts(&answer, &NoteHost::with("answerer", copied)));
    }

    #[test]
    fn a_program_answer_of_the_wrong_shape_does_not_count_even_noted() {
        let base = program_answer();

        let mut with_prompt = base.clone();
        with_prompt.prompt = Some(a_prompt());
        assert!(!counts(&with_prompt, &noted(&with_prompt)));

        let mut settled = base.clone();
        settled.outcome = "settled".into();
        assert!(!counts(&settled, &noted(&settled)));

        let mut no_option = base.clone();
        no_option.subject.remove("option");
        assert!(!counts(&no_option, &noted(&no_option)));

        // A session's answer is no person's, noted or not. (The holder test
        // leaves the shape to its caller, so only the whole test applies.)
        let session = DecisionBody::parse(ANSWER.as_bytes()).unwrap();
        assert!(!counts_as_person(
            &index_of(&session),
            &noted(&session),
            &session
        ));
    }

    #[test]
    fn a_prompt_answer_counts_exactly_as_a_verified_person_answer() {
        let mut answer = program_answer();
        if let Decider::Person {
            surface, program, ..
        } = &mut answer.decider
        {
            *surface = "terminal".into();
            *program = None;
        }
        answer.prompt = Some(a_prompt());
        let index = index_of(&answer);
        for host in [noted(&answer), NoteHost::empty()] {
            assert_eq!(
                counts_as_person(&index, &host, &answer),
                verified_person(&index, &host, &answer)
            );
        }
        assert!(counts(&answer, &noted(&answer)));
        assert!(!counts(&answer, &NoteHost::empty()));
    }

    #[test]
    fn settled_by_reports_who_settled_from_the_entry() {
        let program = program_answer();
        assert_eq!(
            settled_by(&program),
            SettledBy {
                settled_by: "person-program",
                reading: Some("program"),
                program: Some("owner-app"),
            }
        );

        // Whatever the program calls itself, it reads as a program.
        let mut terminal = program_answer();
        if let Decider::Person { program, .. } = &mut terminal.decider {
            *program = Some("terminal".into());
        }
        let by = settled_by(&terminal);
        assert_eq!(by.settled_by, "person-program");
        assert_eq!(by.reading, Some("program"));
        assert_eq!(by.program, Some("terminal"));

        // Even one carrying a prompt never reads as a person's.
        let mut prompted = program_answer();
        prompted.prompt = Some(a_prompt());
        assert_eq!(settled_by(&prompted).settled_by, "person-program");

        let mut person = program_answer();
        if let Decider::Person {
            surface, program, ..
        } = &mut person.decider
        {
            *surface = "terminal".into();
            *program = None;
        }
        person.prompt = Some(a_prompt());
        let by = settled_by(&person);
        assert_eq!(by.settled_by, "person");
        assert_eq!(by.reading, Some("verified"));
        assert_eq!(by.program, None);
        let mut typed = person.clone();
        if let Some(p) = typed.prompt.as_mut() {
            p.typed = Some(super::super::prompt::TypedTurn {
                at: "t".into(),
                digest: "sha256:0".into(),
                text: "no".into(),
            });
        }
        assert_eq!(settled_by(&typed).settled_by, "person");
        assert_eq!(settled_by(&typed).reading, Some("verified"));

        let session = DecisionBody::parse(ANSWER.as_bytes()).unwrap();
        let by = settled_by(&session);
        assert_eq!(by.settled_by, "session");
        assert_eq!(by.reading, None);
        let mut settle = session.clone();
        settle.outcome = "settled".into();
        assert_eq!(settled_by(&settle).settled_by, "session");
        assert_eq!(settled_by(&settle).reading, None);
    }

    #[test]
    fn a_stored_need_reads_its_kind_options_and_meanings() {
        let need = DecisionBody::parse(NEED.as_bytes()).unwrap();
        assert!(is_question(&need));
        assert_eq!(need_kind_of(&need), "ask");
        assert!(counts_as_question(&need));
        let options = options_of(&need).unwrap();
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].label, "yes");
        assert_eq!(options[0].meaning, "confirmed");
        assert_eq!(options[0].description, None);
        assert_eq!(
            options[1].description.as_deref(),
            Some("keep the old default")
        );
        assert_eq!(meaning_of(&need, "no").as_deref(), Some("declined"));
        assert_eq!(meaning_of(&need, "maybe"), None);
    }

    #[test]
    fn a_stored_answer_reads_its_option_and_meaning_past_an_unknown_field() {
        let answer = DecisionBody::parse(ANSWER.as_bytes()).unwrap();
        assert_eq!(subject_str(&answer, "option"), Some("no"));
        assert_eq!(subject_str(&answer, "meaning"), Some("declined"));
        assert_eq!(subject_str(&answer, "text"), Some("no"));
    }

    /// A question inherited in another koto home asks the same as the one it
    /// replaced, so an answer to the older one still counts for it.
    #[test]
    fn two_questions_raised_in_different_homes_can_be_the_same_ask() {
        let need = |home: Option<&str>| {
            let mut v: Value = serde_json::from_str(NEED).unwrap();
            if let Some(home) = home {
                v["raised_in"] = serde_json::json!({"home_id": home, "machine": "box"});
            }
            DecisionBody::parse(v.to_string().as_bytes()).unwrap()
        };
        let (one, other, none) = (need(Some("11")), need(Some("22")), need(None));
        assert_ne!(one.raised_in, other.raised_in);
        assert!(same_ask(&one, &other));
        assert!(same_ask(&one, &none));

        let mut reworded = other;
        let question = Value::String("Ship it today?".to_string());
        reworded.subject.insert("question".to_string(), question);
        assert!(!same_ask(&one, &reworded));
    }

    /// A later koto might store `raised_in` in another shape. The question
    /// stays whole, and the field is kept as it was stored.
    #[test]
    fn a_question_survives_a_raised_in_of_another_shape() {
        for later in [
            serde_json::json!({"home_id": "11"}),
            serde_json::json!({"home_id": {"id": "11"}, "machine": "box"}),
            serde_json::json!("11"),
        ] {
            let mut v: Value = serde_json::from_str(NEED).unwrap();
            v["raised_in"] = later.clone();
            let question = DecisionBody::parse(v.to_string().as_bytes())
                .unwrap_or_else(|e| panic!("{later}: {e}"));
            assert_eq!(subject_str(&question, "text"), Some("ship it"));
            assert_eq!(question.raised_in(), None);
            let again: Value = serde_json::from_slice(&question.to_bytes().unwrap()).unwrap();
            assert_eq!(again["raised_in"], later);
        }
    }

    #[test]
    fn an_old_question_and_a_misplaced_kind_read_as_an_ask() {
        let mut v: Value = serde_json::from_str(NEED).unwrap();
        let subject = v["subject"].as_object_mut().unwrap();
        subject.remove("need_kind");
        subject.remove("options");
        let old = DecisionBody::parse(v.to_string().as_bytes()).unwrap();
        assert_eq!(need_kind_of(&old), "ask");
        assert!(options_of(&old).is_none());
        assert_eq!(need_kind_anomaly(&old), None);
        let need = DecisionBody::parse(NEED.as_bytes()).unwrap();
        assert_eq!(need_kind_anomaly(&need), None);

        let mut v: Value = serde_json::from_str(NEED).unwrap();
        v["subject"]["need_kind"] = Value::String("action".to_string());
        let action = DecisionBody::parse(v.to_string().as_bytes()).unwrap();
        assert_eq!(need_kind_of(&action), "action");
        assert!(!counts_as_question(&action));
        v["subject"]["recipient"] = Value::String("session:boss".to_string());
        let to_session = DecisionBody::parse(v.to_string().as_bytes()).unwrap();
        assert_eq!(need_kind_of(&to_session), "ask");
        assert!(counts_as_question(&to_session));
        let anomaly = need_kind_anomaly(&to_session).unwrap();
        assert_eq!(anomaly["reason"], reasons::NEED_KIND_NOT_PERSON);
        assert_eq!(anomaly["need_kind"], "action");
        v["subject"]["need_kind"] = Value::String("wish".to_string());
        v["subject"]["recipient"] = Value::String("person:owner".to_string());
        let unknown = DecisionBody::parse(v.to_string().as_bytes()).unwrap();
        assert_eq!(need_kind_of(&unknown), "ask");
        assert!(counts_as_question(&unknown));
        let anomaly = need_kind_anomaly(&unknown).unwrap();
        assert_eq!(anomaly["reason"], reasons::NEED_KIND_UNKNOWN);
        assert_eq!(anomaly["need_kind"], "wish");
        assert_eq!(anomaly["id"], "000000000001");
    }
}
