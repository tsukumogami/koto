//! `koto decisions record --kind`, `list --format v1`, `show` and
//! `reverse` (DESIGN-decision-record.md, Decision 4).
//!
//! Every form acts on the session named in its arguments and never reads
//! the session from the environment (PRD R46). The forms that existed
//! before, `record <name> --with-data` and `list <name>` with none of the
//! new flags, keep their behaviour and live in `cli/mod.rs`.

use anyhow::Result;
use clap::Args;

use crate::decisions::body::{
    self, BasisRef, Compensating, DecisionBody, Refusal, Request, SessionRef, Target,
};
use crate::decisions::decider::{self, Flags, Observed};
use crate::decisions::read::{Entry, Filters};
use crate::decisions::standing::{self, reasons, Index, QuestionIndex};
use crate::decisions::store::Area;
use crate::decisions::{
    ask, attempts, attest, chain, codes, packets, prompt, store, typed, DecisionError,
    FORMAT_VERSION,
};
use crate::session::fleet::shown;
use crate::session::{Backend, SessionBackend};

use super::{exit_with_error_code, EXIT_CALLER_ERROR, EXIT_INFRASTRUCTURE};

/// The flags `record` takes for a decision of any kind.
#[derive(Args, Debug, Clone, Default)]
pub struct RecordArgs {
    /// Decision kind: accept, merge, gate-pass, escalate,
    /// decline-escalation, judgment, verdict or refused
    #[arg(long)]
    pub kind: Option<String>,
    /// Outcome, one the kind allows
    #[arg(long)]
    pub outcome: Option<String>,
    /// A subject field as field=value (repeatable; `path` may repeat)
    #[arg(long = "subject", value_name = "FIELD=VALUE")]
    pub subject: Vec<String>,
    /// Who decided: session, person:<handle> or check:<name>
    #[arg(long)]
    pub by: Option<String>,
    /// A person decider's surface: terminal, forge or relay
    #[arg(long)]
    pub surface: Option<String>,
    /// A person decider's link to the original
    #[arg(long)]
    pub link: Option<String>,
    /// The agent within the deciding session that decided
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
    /// An earlier decision this one relies on, as <session>:<id> (repeatable)
    #[arg(long)]
    pub basis: Vec<String>,
    /// An evidence pointer (repeatable); event:<session>:<seq> names a koto
    /// session event
    #[arg(long)]
    pub evidence: Vec<String>,
    /// Why
    #[arg(long)]
    pub reason: Option<String>,
    /// The harness's identifier for the tool call that recorded it
    #[arg(long = "tool-call")]
    pub tool_call: Option<String>,
    /// With --kind escalate, a typed need: a JSON file holding
    /// {"need_kind": ask|action|check|review, "options": [{"label",
    /// "meaning", "description"?}]}, or standard input when the path is -.
    /// koto writes the question content from it
    #[arg(long = "need-file", value_name = "PATH")]
    pub need_file: Option<std::path::PathBuf>,
}

impl RecordArgs {
    /// Whether any flag of the new form was given.
    pub fn any(&self) -> bool {
        self.kind.is_some()
            || self.outcome.is_some()
            || !self.subject.is_empty()
            || self.by.is_some()
            || self.surface.is_some()
            || self.link.is_some()
            || self.agent.is_some()
            || self.run_mode.is_some()
            || !self.basis.is_empty()
            || !self.evidence.is_empty()
            || self.reason.is_some()
            || self.tool_call.is_some()
            || self.need_file.is_some()
    }
}

/// The decider flags of a command that records a decision alongside its
/// own event: `koto overrides record`, `koto next --to` and `koto decider
/// answer` (PRD R24).
#[derive(Args, Debug, Clone, Default)]
pub struct DeciderArgs {
    /// Who decided: session, person:<handle> or check:<name>. With none,
    /// a gate pass is the agent session's, marked defaulted
    #[arg(long)]
    pub by: Option<String>,
    /// A person decider's surface: terminal, forge or relay
    #[arg(long)]
    pub surface: Option<String>,
    /// A person decider's link to the original
    #[arg(long)]
    pub link: Option<String>,
    /// The agent within the deciding session that decided
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
}

impl DeciderArgs {
    pub fn flags(&self) -> Flags {
        Flags {
            by: self.by.clone(),
            surface: self.surface.clone(),
            link: self.link.clone(),
            agent: self.agent.clone(),
            run_mode: self.run_mode.clone(),
        }
    }
}

/// The flags `list` takes beyond the session.
#[derive(Args, Debug, Clone, Default)]
pub struct ListArgs {
    /// Output format; `v1` is the decision record's listing
    #[arg(long)]
    pub format: Option<String>,
    /// List the decisions of every session below the named one
    #[arg(long)]
    pub below: bool,
    /// Only this kind
    #[arg(long = "kind")]
    pub kind: Option<String>,
    /// Only this decider kind: session, person or check
    #[arg(long = "decider")]
    pub decider: Option<String>,
    /// Only decisions whose subject field equals the value (repeatable)
    #[arg(long = "subject", value_name = "FIELD=VALUE")]
    pub subject: Vec<String>,
    /// Only decisions at or after this time (RFC 3339 UTC)
    #[arg(long)]
    pub since: Option<String>,
    /// Only decisions before this time (RFC 3339 UTC)
    #[arg(long)]
    pub until: Option<String>,
    /// Only this run mode
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
    /// Only decisions whose decider was (true) or wasn't (false) defaulted
    #[arg(long)]
    pub defaulted: Option<bool>,
    /// Only reversals whose standing path holds a supersede hop from this
    /// fenced session: the reversals that one fence enabled
    #[arg(long, value_name = "SESSION")]
    pub fenced: Option<String>,
}

impl ListArgs {
    /// Whether any flag of the new form was given; with none, `list`
    /// answers as it always has.
    pub fn any(&self) -> bool {
        self.format.is_some()
            || self.below
            || self.kind.is_some()
            || self.decider.is_some()
            || !self.subject.is_empty()
            || self.since.is_some()
            || self.until.is_some()
            || self.run_mode.is_some()
            || self.defaulted.is_some()
            || self.fenced.is_some()
    }
}

/// Print a decision refusal for `command` and exit: 3 for a write that
/// failed, a replacement that can't be read or a session whose place can't
/// be, 2 for anything the caller has to change.
pub(crate) fn refuse(command: &str, err: &DecisionError) -> ! {
    let mut out = serde_json::json!({
        "error": err.message,
        "code": err.code,
        "command": command,
    });
    if let Some(field) = &err.field {
        out["field"] = serde_json::json!(field);
    }
    for (key, value) in &err.details {
        out[*key] = value.clone();
    }
    let code = if matches!(
        err.code,
        "decision_write_failed"
            | codes::STORE_LOCK_HELD
            | codes::REPLACEMENT_UNREADABLE
            | codes::SESSION_PLACE_UNREAD
    ) {
        EXIT_INFRASTRUCTURE
    } else {
        EXIT_CALLER_ERROR
    };
    exit_with_error_code(out, code)
}

fn split_pairs(command: &str, field: &str, pairs: &[String]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|p| match p.split_once('=') {
            Some((f, v)) => (f.trim().to_string(), v.to_string()),
            None => refuse(
                command,
                &DecisionError::invalid(field, format!("--{field} takes FIELD=VALUE")),
            ),
        })
        .collect()
}

/// The limit of twenty, checked by a writer that would leave one more
/// question waiting on a person: an `escalate` to a person, or a pass-up to
/// a person. `raiser` (whose session id is `raiser_id`) is the question's
/// raiser, whoever records the entry. The count is of the open needs, of
/// every need kind, raised in the raiser's run (its own session and the sessions it
/// continues, by session id, so a new session reusing a removed session's
/// name starts at zero) that wait on a person now, across every handle,
/// leaving out the question being passed up, which is already counted
/// when it waits on a person. At twenty the command exits 2 on `field`,
/// naming the limit, and nothing is written.
///
/// The returned lock is the run's limit lock, taken before the count; the
/// caller holds it until its write returns, so writers on this host are
/// serialized and two of them can't both count nineteen. A lock that can't
/// be taken refuses the command rather than writing unserialized.
fn check_person_limit(
    backend: &Backend,
    command: &str,
    field: &str,
    raiser: &str,
    raiser_id: &str,
    except: Option<(&str, &str)>,
    instead: Option<String>,
) -> crate::decisions::questions::LimitLock {
    use crate::decisions::questions;
    let run = questions::run_ids(backend, raiser, raiser_id);
    let lock = crate::koto_home::koto_home()
        .ok_or_else(|| std::io::Error::other("the koto root can't be resolved"))
        .and_then(|home| questions::lock_person_limit(&home, &run.root))
        .unwrap_or_else(|e| {
            refuse(
                command,
                &DecisionError::invalid(
                    field,
                    format!(
                        "koto couldn't take the lock that keeps the run of '{raiser}' within \
                         the limit of twenty open needs waiting on a person, so it can't \
                         count them safely and wrote nothing: {e}"
                    ),
                ),
            )
        });
    let raisers: std::collections::BTreeSet<String> = run.ids.into_iter().collect();
    let index = Index::scan(backend, false);
    let runs = questions::Runs::new(backend);
    let open = questions::open_to_person(&index, &runs, &raisers, except);
    if open >= questions::PERSON_LIMIT {
        let mut message = format!(
            "the run of '{raiser}' holds {open} open needs waiting on a person, and the \
             limit of twenty ({}) is reached: one has to be answered, settled or withdrawn \
             before another waits on a person",
            questions::PERSON_LIMIT
        );
        if let Some(instead) = instead {
            message.push_str(". ");
            message.push_str(&instead);
        }
        refuse(command, &DecisionError::invalid(field, message));
    }
    lock
}

/// Refuse a raise whose `links_to` names no question this machine's store
/// holds and, under the cloud backend, none raised in the raiser's tree on
/// any machine sharing the bucket
/// ([`crate::decisions::fleet::question_in_tree`]): exit 2 naming the
/// identity, and nothing is written.
fn check_link(backend: &Backend, raiser: &str, link: &str, command: &str) {
    let (sid, did) = link.split_once('/').unwrap_or_default();
    let index = Index::scan(backend, false);
    let found = index.sessions().values().flatten().any(|e| {
        matches!(e, Entry::Decision(b)
            if b.session.id == sid && b.id == did
                && crate::decisions::questions::is_question(b))
    });
    if found {
        return;
    }
    // A question raised on another machine sharing the bucket, in the
    // raiser's tree: found through the tree, never a listing of the bucket.
    let mut looked = "this machine's store";
    let mut note = String::new();
    if let Backend::Cloud(cloud) = backend {
        looked = "this machine's store or the raiser's tree";
        match crate::decisions::fleet::question_in_tree(cloud, backend, raiser, sid, did) {
            Ok(lookup) if lookup.found => return,
            Ok(lookup) if !lookup.unread.is_empty() => {
                let parts: Vec<String> = lookup
                    .unread
                    .iter()
                    .map(|u| format!("{} ({})", u.part, u.reason))
                    .collect();
                note = format!(" (parts of the tree not read: {})", parts.join("; "));
            }
            Ok(_) => {}
            Err(e) => note = format!(" (the raiser's tree couldn't be read: {e})"),
        }
    }
    refuse(
        command,
        &DecisionError {
            code: codes::DECISION_NOT_FOUND,
            field: Some("subject.links_to".to_string()),
            message: format!(
                "links_to '{link}' resolves to no question in {looked}{note}; nothing was written"
            ),
            lock_held: None,
            details: Vec::new(),
        },
    );
}

/// Refuse a raise or pass-up recorded in `session` while a children
/// pointer it depends on is owed and the bucket answers
/// ([`crate::session::fleet::owed_by`]): exit 2, naming the pointer and
/// saying the next command repairs it. Nothing is written.
fn refuse_if_pointer_owed(backend: &Backend, session: &str, command: &str) {
    if let Some(owed) = crate::session::fleet::owed_by(backend, session) {
        refuse(
            command,
            &DecisionError::new(codes::POINTER_OWED, owed.message()),
        );
    }
}

/// What routing decided for a raise or pass-up: the recipient to store,
/// and whether the fleet tree judged it.
struct Routed {
    recipient: String,
    on_tree: bool,
}

/// Route a raise or pass-up recorded in `session` ([`crate::decisions::route`]).
///
/// With no `named` recipient the question goes to the live owner of the
/// session's place, stored as `session:<name>`; when none is live the
/// command exits 2 naming the ended sessions climbed through. A named
/// session or anchor recipient is checked against the tree when the
/// session's place is an anchor (the session is one, or an anchor holds
/// it): it must reach the same root, else exit 2 naming it. A person
/// recipient, and any recipient of a session no anchor holds, is taken as
/// it is, under the rules that held before. A read that fails exits 3.
/// Every refusal writes nothing and names `field` and the recipient.
fn route_recipient(
    backend: &Backend,
    session: &str,
    named: Option<&str>,
    command: &str,
    field: &str,
) -> Routed {
    use crate::decisions::body::Recipient;
    use crate::decisions::route::{self, RouteError, StoreReads};
    let reads = StoreReads::new(backend);
    let start = reads.local_place(session);
    let shown = named.unwrap_or("");
    let fail = |code: &'static str, message: String, extra: serde_json::Value| -> ! {
        let mut out = serde_json::json!({
            "error": message,
            "code": code,
            "command": command,
            "field": field,
            "recipient": shown,
        });
        if let (Some(out), Some(extra)) = (out.as_object_mut(), extra.as_object()) {
            out.extend(extra.clone());
        }
        let exit = if code == codes::ROUTING_UNREADABLE {
            super::EXIT_INFRASTRUCTURE
        } else {
            EXIT_CALLER_ERROR
        };
        exit_with_error_code(out, exit)
    };
    let unreadable = |e: String| -> ! {
        fail(
            codes::ROUTING_UNREADABLE,
            format!(
                "the sessions routing '{session}''s question has to read couldn't be read: {e}; \
                 nothing was written"
            ),
            serde_json::Value::Null,
        )
    };
    let (position, seen) = match route::position_of(&reads, &start) {
        Ok(found) => found,
        Err(RouteError::Unreadable(e)) => unreadable(e),
        Err(_) => (start.clone(), route::Seen::default()),
    };
    let Some(named) = named else {
        return match route::live_owner(&reads, &position, &seen) {
            Ok(owner) => Routed {
                recipient: format!("session:{}", owner.name),
                on_tree: true,
            },
            Err(RouteError::Unreadable(e)) => unreadable(e),
            Err(RouteError::NoLiveOwner { climbed }) if climbed.is_empty() => fail(
                codes::NO_LIVE_OWNER,
                format!(
                    "'{position}' has no dispatcher, so a question recorded in '{session}' with \
                     no recipient has no live owner to go to: name one, such as person:owner; \
                     nothing was written"
                ),
                serde_json::json!({"climbed": []}),
            ),
            Err(RouteError::NoLiveOwner { climbed }) => fail(
                codes::NO_LIVE_OWNER,
                format!(
                    "no live session owns '{position}': every dispatcher above it has ended with \
                     no live successor ({}), so a question recorded in '{session}' with no \
                     recipient has nowhere to go: name one, such as person:owner; nothing was \
                     written",
                    climbed.join(", ")
                ),
                serde_json::json!({"climbed": climbed}),
            ),
            Err(_) => fail(
                codes::NO_LIVE_OWNER,
                format!(
                    "'{session}' can't be placed in the tree, so a question recorded there with \
                     no recipient has no live owner to go to: name one, such as person:owner; \
                     nothing was written"
                ),
                serde_json::json!({"climbed": []}),
            ),
        };
    };
    let name = match Recipient::parse(named) {
        Recipient::Session(n) | Recipient::Anchor(n) => n,
        _ => {
            return Routed {
                recipient: named.to_string(),
                on_tree: false,
            }
        }
    };
    if seen.kind != crate::engine::types::SessionKind::Anchor {
        return Routed {
            recipient: named.to_string(),
            on_tree: false,
        };
    }
    match route::check_named(&reads, &position, &name) {
        Ok(_) => Routed {
            recipient: named.to_string(),
            on_tree: true,
        },
        Err(RouteError::Unreadable(e)) => unreadable(e),
        Err(RouteError::OutsideTree) => fail(
            codes::RECIPIENT_OUTSIDE_TREE,
            format!(
                "'{named}' is outside the tree of '{session}': a question goes to a session or \
                 anchor whose dispatcher chain reaches the same root as '{position}', or to \
                 person:owner; nothing was written"
            ),
            serde_json::Value::Null,
        ),
        Err(_) => fail(
            codes::RECIPIENT_UNKNOWN,
            format!(
                "no session or anchor named '{name}' was found for '{named}', in this host's \
                 store or beside the tree of '{session}' in the bucket; nothing was written"
            ),
            serde_json::Value::Null,
        ),
    }
}

/// The person boundary (DESIGN-typed-needs.md, Decision 6): an escalate
/// whose recipient, once routed, is a person, or a pass-up of one to a
/// person, must cite an undecided attempt of the writer's own run (an ask,
/// check or review; see [`ask::needs_attempt`]) and carry the parts a
/// person answers from ([`ask::check_shape`]). Each refusal exits 2 before
/// anything is written: `attempt_required` on field `basis`, then
/// `ask_incomplete` naming the part. A recipient that isn't a person needs
/// neither.
///
/// `subject` is the question's subject: the one being written on a raise,
/// the raised escalate's on a pass-up (`passed_up`, with the question).
/// `content` is the question's content when it is known now: the bytes koto
/// built from a typed need on a raise, or, on a pass-up, an untyped
/// question's stored packet. An untyped ask whose packet isn't stored yet is checked when it is, by
/// `decisions content write`, since shirabe records the escalate first and
/// writes its content right after.
fn check_person_boundary(
    backend: &Backend,
    command: &str,
    writer: &str,
    subject: &std::collections::BTreeMap<String, serde_json::Value>,
    basis: &[BasisRef],
    content: Option<&[u8]>,
    passed_up: Option<&DecisionBody>,
) {
    use crate::decisions::body::Recipient;
    let to_person = subject
        .get("recipient")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|r| matches!(Recipient::parse(r), Recipient::Person(_)));
    if !to_person {
        return;
    }
    // On a pass-up the question's own subject says which parts it needs.
    let question = passed_up.map_or(subject, |q| &q.subject);
    if ask::needs_attempt(question) {
        let index = Index::scan(backend, false);
        let now = crate::engine::types::now_iso8601();
        let tied = match passed_up {
            None => attempts::raise_attempt(backend, &index, writer, basis, &now),
            Some(q) => attempts::readdress_attempt(backend, &index, writer, basis, q, &now),
        };
        if !tied {
            let message = match passed_up {
                None => format!(
                    "an ask reaching a person cites an attempt to decide it first: record a \
                     judgment with --subject result=undecided in '{writer}' (or a session its \
                     run continues) and give it as --basis <session>:<attempt id>. A basis \
                     naming another session's attempt, a decided or reversed one, or one \
                     recorded after the raise doesn't count"
                ),
                Some(q) => format!(
                    "a pass-up to a person cites the passing session's own attempt to decide \
                     the question: record a judgment with --subject result=undecided in \
                     '{writer}' whose --basis names {}:{}, and give it as --basis \
                     <session>:<attempt id>. The raiser's attempt, a decided or reversed one, \
                     or one tied to another question doesn't count",
                    q.session.name, q.id
                ),
            };
            refuse(
                command,
                &DecisionError {
                    code: codes::ATTEMPT_REQUIRED,
                    field: Some("basis".to_string()),
                    message,
                    lock_held: None,
                    details: Vec::new(),
                },
            );
        }
    }
    match content {
        Some(bytes) => ask::check_shape_bytes(bytes).unwrap_or_else(|e| refuse(command, &e)),
        // A typed need's content is always koto's own, and is given.
        None if question.contains_key("need_kind") => {}
        None if !question.contains_key("packet") => refuse(command, &ask::no_packet()),
        // Checked when `decisions content write` stores it.
        None => {}
    }
}

/// `koto decisions record <session> --kind <k> --outcome <o> ...`.
pub fn handle_record(backend: &Backend, name: &str, args: RecordArgs) -> Result<()> {
    const COMMAND: &str = "decisions record";
    let kind = args.kind.clone().unwrap_or_default();
    if kind.is_empty() {
        refuse(
            COMMAND,
            &DecisionError::invalid("kind", "--kind is required"),
        );
    }
    if kind == "reverse" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "kind",
                "a reversal isn't recorded with `koto decisions record`: it is aimed at the \
                 decision it overrules",
            ),
        );
    }
    if kind == "answer" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "kind",
                "an answer isn't recorded with `koto decisions record`: it is aimed at the \
                 question it answers, with `koto decisions answer`",
            ),
        );
    }
    if kind == "readdress" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "kind",
                "a pass-up isn't recorded with `koto decisions record`: it is aimed at the \
                 question it passes up, with `koto decisions readdress`",
            ),
        );
    }
    if crate::decisions::questions::is_lifecycle(&kind) {
        let verb = match kind.as_str() {
            "carried" => "carry",
            "moot" => "moot",
            _ => "settle-on-intent",
        };
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "kind",
                format!(
                    "a '{kind}' entry isn't recorded with `koto decisions record`: it is aimed \
                     at the question it closes or moves, with `koto decisions {verb}`"
                ),
            ),
        );
    }
    let need = args.need_file.as_deref().map(|path| {
        if kind != "escalate" {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "need_file",
                    format!(
                        "--need-file goes with --kind escalate; a '{kind}' decision takes no need"
                    ),
                ),
            );
        }
        read_need_file(path)
            .and_then(|bytes| body::parse_need(&bytes))
            .unwrap_or_else(|e| refuse(COMMAND, &e))
    });
    let req = Request {
        kind,
        outcome: args.outcome.clone().unwrap_or_default(),
        subject: split_pairs(COMMAND, "subject", &args.subject),
        basis: args.basis.clone(),
        evidence: args.evidence.clone(),
        reason: args.reason.clone(),
        tool_call: args.tool_call.clone(),
        need,
    };
    // A raise with no recipient is routed to the raiser's live owner once
    // the session is known; its other fields are checked now, as with one.
    let unnamed = req.kind == "escalate" && !req.subject.iter().any(|(f, _)| f == "recipient");
    let mut subject = if unnamed {
        let mut probe = req.clone();
        probe
            .subject
            .push(("recipient".to_string(), "person:owner".to_string()));
        let mut subject = body::validate(&probe).unwrap_or_else(|e| refuse(COMMAND, &e));
        subject.remove("recipient");
        subject
    } else {
        body::validate(&req).unwrap_or_else(|e| refuse(COMMAND, &e))
    };
    let basis = body::parse_basis(&req.basis).unwrap_or_else(|e| refuse(COMMAND, &e));
    let evidence = body::parse_evidence(&req.evidence).unwrap_or_else(|e| refuse(COMMAND, &e));

    if !backend.exists(name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": COMMAND
            }),
            EXIT_CALLER_ERROR,
        );
    }
    if let Err(e) = backend.check_not_migrated(name) {
        let code = if e.is::<crate::session::SessionMigrated>() {
            "session_migrated"
        } else {
            "session_unreadable"
        };
        exit_with_error_code(
            serde_json::json!({"error": e.to_string(), "code": code, "command": COMMAND}),
            EXIT_CALLER_ERROR,
        );
    }
    if req.kind == "escalate" {
        if let Some(link) = subject.get("links_to").and_then(serde_json::Value::as_str) {
            check_link(backend, name, link, COMMAND);
        }
        refuse_if_pointer_owed(backend, name, COMMAND);
        let named = subject
            .get("recipient")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let routed = route_recipient(
            backend,
            name,
            named.as_deref(),
            COMMAND,
            "subject.recipient",
        );
        // A need is raised to a person; one routed to a session or an
        // anchor because it named no recipient is refused before anything
        // is written.
        if subject.contains_key("need_kind")
            && !matches!(
                crate::decisions::body::Recipient::parse(&routed.recipient),
                crate::decisions::body::Recipient::Person(_)
            )
        {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "subject.recipient",
                    format!(
                        "a need with a kind and options is raised to a person, and this one \
                         would wait on '{}': name its recipient as person:<handle>",
                        routed.recipient
                    ),
                ),
            );
        }
        subject.insert(
            "recipient".to_string(),
            serde_json::Value::String(routed.recipient),
        );
    }
    // A typed need's question content is written by koto from the need, and
    // the escalate carries its hash, so the existing prompt and typed answer
    // routes check a person's answer against the need's own options and the
    // attested content digest covers every meaning.
    let need_content = match body::need_content(&subject) {
        Some(bytes) if req.kind == "escalate" => {
            if bytes.len() > packets::MAX_PACKET_BYTES {
                refuse(
                    COMMAND,
                    &DecisionError::invalid(
                        "need_file",
                        format!(
                            "the question content built from the need is larger than the 16 \
                             KiB cap ({} bytes)",
                            packets::MAX_PACKET_BYTES
                        ),
                    ),
                );
            }
            subject.insert(
                "packet".to_string(),
                serde_json::Value::String(packets::hash(&bytes)),
            );
            Some(bytes)
        }
        _ => None,
    };
    if req.kind == "escalate" {
        check_person_boundary(
            backend,
            COMMAND,
            name,
            &subject,
            &basis,
            need_content.as_deref(),
            None,
        );
    }

    let flags = Flags {
        by: args.by.clone(),
        surface: args.surface.clone(),
        link: args.link.clone(),
        agent: args.agent.clone(),
        run_mode: args.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let decider = decider::resolve(name, &flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    let authority = decider::authority(
        backend,
        &decider,
        observed.anchor.as_deref(),
        chain::dispatcher(backend, name),
        run_mode,
    );
    let chain = chain::snapshot(backend, name);

    let (header, events) = match backend.read_events(name) {
        Ok(read) => read,
        Err(e) => exit_with_error_code(
            serde_json::json!({"error": e.to_string(), "command": COMMAND}),
            super::exit_code_for_engine_error(&e),
        ),
    };
    let state = crate::engine::persistence::derive_state_from_log(&events).unwrap_or_default();
    let log_seq = events.last().map(|e| e.seq).unwrap_or(0);

    let to_person = req.kind == "escalate"
        && subject
            .get("recipient")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|r| {
                matches!(
                    crate::decisions::body::Recipient::parse(r),
                    crate::decisions::body::Recipient::Person(_)
                )
            });
    // Held until the write returns.
    let _limit = to_person.then(|| {
        check_person_limit(
            backend,
            COMMAND,
            "subject.recipient",
            name,
            &header.session_id,
            None,
            None,
        )
    });

    // A reversal entered through this session may have lost since (R19).
    standing::settle(backend, name);
    let written_by = crate::decisions::route::writer_anchor(backend, name);
    let raised_in = (req.kind == "escalate").then(crate::decisions::questions::raised_in_now);
    let written = store::write_carrying(backend, name, need_content.as_deref(), |id| {
        Ok(DecisionBody {
            v: FORMAT_VERSION,
            id: id.to_string(),
            session: SessionRef {
                name: name.to_string(),
                id: header.session_id.clone(),
            },
            time: crate::engine::types::now_iso8601(),
            state,
            log_seq,
            kind: req.kind.clone(),
            outcome: req.outcome.clone(),
            subject,
            decider,
            authority,
            chain,
            basis,
            evidence,
            reason: req.reason.clone(),
            tool_call: req.tool_call.clone(),
            target: None,
            standing: None,
            path: None,
            compensating: None,
            replacement: None,
            refusal: None,
            prompt: None,
            attestation: None,
            unsigned: None,
            raised_in,
            written_by: Some(written_by.clone()),
        })
    })
    .unwrap_or_else(|e| refuse(COMMAND, &e));

    // The need's question content, written once the escalate holds its
    // hash. A content write that fails leaves the question raised without
    // it: the same bytes can still be written with `decisions content
    // write`, and a person's answer is refused until they are.
    if let Some(bytes) = &need_content {
        let packet = written
            .subject
            .get("packet")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if let Err(e) = packets::write(backend, name, &written.id, packet, bytes) {
            eprintln!(
                "warning: need {} is recorded, but koto couldn't write its question content, \
                 so a person's answer to it is refused until the content is written: {}",
                written.id, e.message
            );
        }
    }

    // A question waits on its recipient now: ring it, after the write.
    if written.kind == "escalate" {
        if let Some(r) = written
            .subject
            .get("recipient")
            .and_then(serde_json::Value::as_str)
        {
            let recipient = crate::decisions::body::Recipient::parse(r);
            ring_addressee(backend, &recipient);
            // A question naming a session waits on it: record that in the
            // path index, best effort, so `needed` keeps the recipient's
            // path while the question is open.
            if let crate::decisions::body::Recipient::Session(to)
            | crate::decisions::body::Recipient::Anchor(to) = &recipient
            {
                crate::session::path_index::record_waits(
                    backend.local_base_dir(),
                    &crate::session::path_index::Wait {
                        raiser: name.to_string(),
                        raiser_id: written.session.id.clone(),
                        decision: written.id.clone(),
                        recipient: to.clone(),
                    },
                );
            }
        }
    }

    super::write_contract::emit_value(&serde_json::json!({
        "v": FORMAT_VERSION,
        "session": name,
        "id": written.id,
        "status": if written.kind == "refused" { "refused" } else { "in-effect" },
        "decision": written,
    }));
    Ok(())
}

/// Record the state choice `koto decisions record <session> --with-data`
/// just appended as a `judgment` (R25): the choice as what was judged, its
/// rationale as the reason, and the session as the decider. The command's
/// output is unchanged: a decision that can't be written is one warning.
pub fn record_choice_judgment(
    backend: &Backend,
    name: &str,
    session_id: &str,
    events: &[crate::engine::types::Event],
    choice: String,
    rationale: Option<String>,
) {
    use crate::decisions::gate_pass;
    let written = (|| {
        let flags = Flags::default();
        let observed = Observed::from_env(backend);
        let decider = gate_pass::judgment_decider(name, &flags, &observed)?;
        let state = crate::engine::persistence::derive_state_from_log(events).unwrap_or_default();
        let at = gate_pass::At {
            session: name,
            session_id,
            state: &state,
            log_seq: events.last().map(|e| e.seq).unwrap_or(0),
        };
        let req = gate_pass::judgment(choice, rationale, vec![]);
        let prepared = gate_pass::Prepared::new(backend, at, req, decider, &flags, &observed)?;
        gate_pass::record(backend, &prepared)
    })();
    if let Err(e) = written {
        eprintln!("{}", e.after_event_warning(name, "choice"));
    }
}

/// The `gate-pass` of a `koto next --to` that moves past `gates` (the
/// overridable gates it skips that haven't passed, joined with `,`), ready
/// to be written with the `directed_transition` event. Refuses the tick in
/// `koto next`'s error shape, with nothing appended, when no decider is
/// established (a `refused` decision is recorded then) or a flag is
/// malformed.
#[allow(clippy::too_many_arguments)]
pub fn directed_gate_pass(
    backend: &Backend,
    name: &str,
    session_id: &str,
    state: &str,
    events: &[crate::engine::types::Event],
    gates: &str,
    rationale: Option<String>,
    args: &DeciderArgs,
) -> crate::decisions::gate_pass::Prepared {
    use super::next_types::{NextError, NextErrorCode};
    use crate::decisions::gate_pass;
    let flags = args.flags();
    let observed = Observed::from_env(backend);
    let at = gate_pass::At {
        session: name,
        session_id,
        state,
        log_seq: events.last().map(|e| e.seq).unwrap_or(0),
    };
    let reason = rationale.filter(|r| !r.trim().is_empty());
    gate_pass::resolve_or_refuse(backend, at, gates, &flags, &observed)
        .and_then(|decider| {
            gate_pass::Prepared::new(
                backend,
                at,
                gate_pass::gate_pass(at, gates, reason),
                decider,
                &flags,
                &observed,
            )
        })
        .unwrap_or_else(|e| {
            let code = match e.code {
                codes::DECIDER_MISSING => NextErrorCode::DeciderMissing,
                // Recording the refusal hit a held lock or a failed write:
                // exit 3, as the tick's own write would.
                codes::STORE_LOCK_HELD | "decision_write_failed" => NextErrorCode::PersistenceError,
                _ => NextErrorCode::InvalidDecision,
            };
            let err = NextError {
                code,
                message: format!("cannot take --to past {gates}: {}", e.message),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code())
        })
}

/// `koto decisions list <session> --format v1 [--below] [filters]`.
pub fn handle_list(backend: &Backend, name: &str, args: &ListArgs) -> Result<()> {
    const COMMAND: &str = "decisions list";
    if args.format.as_deref().is_some_and(|f| f != "v1") {
        refuse(
            COMMAND,
            &DecisionError::invalid("format", "--format takes v1"),
        );
    }
    if let Some(d) = &args.decider {
        if !["session", "person", "check"].contains(&d.as_str()) {
            refuse(
                COMMAND,
                &DecisionError::invalid("decider", "--decider takes session, person or check"),
            );
        }
    }
    if let Some(m) = &args.run_mode {
        if !decider::RUN_MODES.contains(&m.as_str()) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "run_mode",
                    "--run-mode takes attended, unattended or unknown",
                ),
            );
        }
    }
    if let Some(f) = &args.fenced {
        if crate::discover::validate_workflow_name(f).is_err() {
            refuse(
                COMMAND,
                &DecisionError::invalid("fenced", "--fenced takes a session name"),
            );
        }
    }
    if !chain::session_present(backend, name) && !backend_holds_remote(backend, name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": COMMAND
            }),
            EXIT_CALLER_ERROR,
        );
    }
    let filters = Filters {
        kind: args.kind.clone(),
        decider: args.decider.clone(),
        subject: split_pairs(COMMAND, "subject", &args.subject),
        since: args.since.clone(),
        until: args.until.clone(),
        run_mode: args.run_mode.clone(),
        defaulted: args.defaulted,
        fenced: args.fenced.clone(),
    };
    let out = serde_json::to_string(&standing::list(backend, name, args.below, &filters))?;
    crate::read_deadline::settle();
    println!("{out}");
    hint_aimed_backfill();
    Ok(())
}

/// The line on stderr after a read that had to list every local session's
/// aimed area because the bucket's index of aimed records isn't marked
/// complete ([`standing::swept_without_index`]): the answer is complete,
/// but every such read costs one listing per session until the index is
/// built (koto#954).
pub const AIMED_INDEX_MISSING_HINT: &str = "koto: this bucket's index of aimed records isn't \
     marked complete, so this read listed every session's aimed area; run `koto decisions \
     backfill-aimed-index` once to build it";

/// Print [`AIMED_INDEX_MISSING_HINT`] when a read in this process had to
/// sweep for want of the index.
fn hint_aimed_backfill() {
    if standing::swept_without_index() {
        eprintln!("{AIMED_INDEX_MISSING_HINT}");
    }
}

/// `koto decisions show <session> <id>`.
pub fn handle_show(backend: &Backend, name: &str, id: &str) -> Result<()> {
    const COMMAND: &str = "decisions show";
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    if !chain::session_present(backend, name) && !backend_holds_remote(backend, name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": COMMAND
            }),
            EXIT_CALLER_ERROR,
        );
    }
    match standing::show(backend, name, id) {
        Some(out) => {
            let out = serde_json::to_string(&out)?;
            crate::read_deadline::settle();
            println!("{out}");
            hint_aimed_backfill();
        }
        None => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        ),
    }
    Ok(())
}

/// `koto decisions backfill-aimed-index`: give every reversal, answer and
/// pass-up already in the bucket its pointer in the bucket's index of
/// aimed records, then mark the index complete, so `show` and `list` read
/// only the sessions holding records aimed at what they print (koto#841).
/// Prints `{"workspaces", "records", "written"}`. Create-only, so a second
/// run writes nothing new. Under the local backend there is no bucket and
/// nothing to do.
pub fn handle_backfill_aimed_index(backend: &Backend) -> Result<()> {
    const COMMAND: &str = "decisions backfill-aimed-index";
    let Backend::Cloud(cloud) = backend else {
        refuse(
            COMMAND,
            &DecisionError::new(
                "cloud_backend_required",
                "the index of aimed records lives in the bucket; this store has none",
            ),
        );
    };
    match cloud.backfill_aimed_index() {
        Ok(done) => {
            println!("{}", serde_json::to_string(&done)?);
            Ok(())
        }
        Err(e) => refuse(
            COMMAND,
            &DecisionError::new("decision_write_failed", format!("{e:#}")),
        ),
    }
}

/// `koto decisions backfill-copies <session>`: write the copies `session`'s
/// records are missing in the session responsible for it
/// ([`crate::session::ensure::backfill_copies`]), print the run's summary as
/// one JSON object, and exit 0 when every copy landed, 1 otherwise.
pub fn handle_backfill_copies(backend: &Backend, session: &str) -> Result<()> {
    use crate::session::ensure::{self, BackendStore, Deadline, SystemClock, RUN_DEADLINE};
    if !chain::session_present(backend, session) {
        refuse(
            "decisions backfill-copies",
            &DecisionError::new(
                "session_not_found",
                format!("session '{session}' doesn't exist on this host"),
            ),
        );
    }
    let clock = SystemClock;
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let report = ensure::backfill_copies(backend, &BackendStore(backend), session, &deadline);
    report.complain("decisions backfill-copies");
    println!("{}", report.summary());
    crate::exit::exit(report.exit_code());
}

/// `koto decisions chain <name>`: print the chain read
/// ([`chain::read`]), `{"v", "session", "marker", "links", "incomplete"}`,
/// recording nothing. The read reaches only the sessions this host holds a
/// copy of, as the walk standing uses does, so a session this host doesn't
/// hold is refused as `show` refuses it.
pub fn handle_chain(backend: &Backend, name: &str) -> Result<()> {
    if !chain::session_present(backend, name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": "decisions chain"
            }),
            EXIT_CALLER_ERROR,
        );
    }
    println!("{}", serde_json::to_string(&chain::read(backend, name))?);
    Ok(())
}

/// Whether the bucket holds `name` though this host has no copy: a read
/// answers from the bucket's objects then.
fn backend_holds_remote(backend: &Backend, name: &str) -> bool {
    match backend {
        Backend::Cloud(c) => c.remote_header(name).ok().flatten().is_some(),
        Backend::Local(_) => false,
    }
}

/// The flags `reverse` takes beyond the original's session and id.
#[derive(Args, Debug, Clone, Default)]
pub struct ReverseArgs {
    /// The reverser's own session. The reversal is recorded there when it
    /// is on the original's chain, otherwise in its anchor
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// A link to the compensating change (merge, verdict or judgment);
    /// without it the reversal records that none exists yet
    #[arg(long)]
    pub compensating: Option<String>,
    /// The outcome that replaces a reversed verdict or judgment
    #[arg(long)]
    pub replacement: Option<String>,
    /// Who decided: session, person:<handle> or check:<name>
    #[arg(long)]
    pub by: Option<String>,
    /// A person decider's surface: terminal, forge or relay
    #[arg(long)]
    pub surface: Option<String>,
    /// A person decider's link to the original
    #[arg(long)]
    pub link: Option<String>,
    /// The agent within the deciding session that decided
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
    /// An earlier decision this one relies on, as <session>:<id> (repeatable)
    #[arg(long)]
    pub basis: Vec<String>,
    /// An evidence pointer (repeatable); event:<session>:<seq> names a koto
    /// session event
    #[arg(long)]
    pub evidence: Vec<String>,
    /// Why
    #[arg(long)]
    pub reason: Option<String>,
    /// The harness's identifier for the tool call that recorded it
    #[arg(long = "tool-call")]
    pub tool_call: Option<String>,
}

/// The fault-injection seam for the binary's tests, in the pattern of the
/// other `KOTO_TEST_*` hooks: a debug build reads it, a release build never
/// does. `hide_competitors` hides every other reversal of the same decision
/// from `reverse`; `hide_competitors_before_write` hides them only from the
/// check made before the reversal is written. For `inherit` and `dismiss`,
/// `handoff_closed_unseen` hides another close from check 2, and
/// `adopted_cap_small` lowers the frozen-history cap to 1024 bytes.
/// `start_copy_cap_small` lowers a successor's start-copy cap to 2 entries,
/// `start_copy_owed_unwritable` makes its owed signal fail to write, and
/// `start_copy_mark_unwritable` its owed mark.
/// The seam itself lives in the decisions layer ([`crate::decisions::fault`]),
/// which reads it without depending on the CLI.
pub(crate) fn fault(point: &str) -> bool {
    crate::decisions::fault(point)
}

/// Exit unless `name` is a session in the store that hasn't moved.
pub(crate) fn require_session(backend: &Backend, name: &str, command: &str) {
    if !backend.exists(name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": command
            }),
            EXIT_CALLER_ERROR,
        );
    }
    if let Err(e) = backend.check_not_migrated(name) {
        let code = if e.is::<crate::session::SessionMigrated>() {
            "session_migrated"
        } else {
            "session_unreadable"
        };
        exit_with_error_code(
            serde_json::json!({"error": e.to_string(), "code": code, "command": command}),
            EXIT_CALLER_ERROR,
        );
    }
}

/// Print a `reversal_refused` refusal naming the `refused` decision it
/// recorded, and exit.
fn refuse_reversal(
    reason: &str,
    message: &str,
    winner: Option<&BasisRef>,
    recorded: Option<&DecisionBody>,
) -> ! {
    let mut out = serde_json::json!({
        "error": message,
        "code": codes::REVERSAL_REFUSED,
        "reason": reason,
        "command": "decisions reverse",
    });
    if let Some(r) = recorded {
        out["refused"] = serde_json::json!({"session": r.session.name, "id": r.id});
    }
    if let Some(w) = winner {
        out["winner"] = serde_json::json!(w);
    }
    exit_with_error_code(out, EXIT_CALLER_ERROR)
}

/// `koto decisions reverse <session> <id> --in <session> ...` (R17 to R21).
pub fn handle_reverse(backend: &Backend, name: &str, id: &str, args: ReverseArgs) -> Result<()> {
    const COMMAND: &str = "decisions reverse";
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("session", "the original's session isn't a session name"),
        );
    }
    let reverser = args.in_session.clone();
    let req = Request {
        kind: "reverse".to_string(),
        outcome: "reversed".to_string(),
        subject: vec![
            ("session".to_string(), name.to_string()),
            ("id".to_string(), id.to_string()),
        ],
        basis: args.basis.clone(),
        evidence: args.evidence.clone(),
        reason: args.reason.clone(),
        tool_call: args.tool_call.clone(),
        need: None,
    };
    let subject = body::validate(&req).unwrap_or_else(|e| refuse(COMMAND, &e));
    let basis = body::parse_basis(&req.basis).unwrap_or_else(|e| refuse(COMMAND, &e));
    let evidence = body::parse_evidence(&req.evidence).unwrap_or_else(|e| refuse(COMMAND, &e));
    if let Some(link) = &args.compensating {
        if link.len() > 2048 || link.chars().any(char::is_control) || url::Url::parse(link).is_err()
        {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "compensating",
                    "--compensating takes a URL of at most 2048 bytes",
                ),
            );
        }
    }
    require_session(backend, &reverser, COMMAND);

    let flags = Flags {
        by: args.by.clone(),
        surface: args.surface.clone(),
        link: args.link.clone(),
        agent: args.agent.clone(),
        run_mode: args.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let decider =
        decider::resolve(&reverser, &flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    let anchor = observed.anchor.as_deref();
    let authority_in = |session: &str| {
        decider::authority(
            backend,
            &decider,
            anchor,
            chain::dispatcher(backend, session),
            run_mode.clone(),
        )
    };

    // A reversal this session recorded earlier may have lost since.
    standing::settle(backend, &reverser);

    let hide_all = fault("hide_competitors");
    let hide_before = hide_all || fault("hide_competitors_before_write");
    let aimed_at = format!("{name}:{id}");

    // Every refusal from here on is recorded in the reverser's session.
    let refuse_recorded = |reason: &'static str,
                           message: String,
                           target: Option<Target>,
                           winner: Option<BasisRef>|
     -> ! {
        let stamp = standing::stamp(backend, &reverser).unwrap_or_else(|e| refuse(COMMAND, &e));
        let recorded = store::write_in(backend, &reverser, &Area::Decisions, |rid| {
            standing::refused_body(
                rid,
                &stamp,
                decider.clone(),
                authority_in(&reverser),
                chain::snapshot(backend, &reverser),
                standing::RefusedReversal {
                    aimed_at: aimed_at.clone(),
                    target: target.clone(),
                    reason: message.clone(),
                    refusal: Refusal {
                        reason: reason.to_string(),
                        winner: winner.clone(),
                        reversal: None,
                    },
                },
            )
        })
        .unwrap_or_else(|e| refuse(COMMAND, &e));
        refuse_reversal(reason, &message, winner.as_ref(), Some(&recorded))
    };

    let index = Index::scan(backend, false);
    let entries = index.entries(backend, name);
    let found = entries.iter().find(|e| match e {
        Entry::Decision(b) => b.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let original = match found {
        None => refuse_recorded(
            reasons::NOT_FOUND,
            format!("'{name}' holds no decision {id}"),
            None,
            None,
        ),
        Some(Entry::Unreadable { reason, .. }) => refuse_recorded(
            reasons::UNREADABLE,
            format!("decision {id} in '{name}' can't be read: {reason}"),
            None,
            None,
        ),
        Some(Entry::Decision(b)) => (**b).clone(),
    };
    let target = Target {
        name: name.to_string(),
        id: original.session.id.clone(),
        decision: id.to_string(),
    };
    match original.kind.as_str() {
        "answer" => refuse_recorded(
            reasons::REVERSES_ANSWER,
            format!("decision {id} in '{name}' is an answer, and an answer isn't reversed"),
            Some(target),
            None,
        ),
        "readdress" => refuse_recorded(
            reasons::REVERSES_READDRESS,
            format!("decision {id} in '{name}' is a pass-up, and a pass-up isn't reversed"),
            Some(target),
            None,
        ),
        "reverse" => refuse_recorded(
            reasons::REVERSES_REVERSAL,
            format!("decision {id} in '{name}' is a reversal, and a reversal isn't reversed"),
            Some(target),
            None,
        ),
        "refused" => refuse_recorded(
            reasons::REVERSES_REFUSAL,
            format!("decision {id} in '{name}' is a refusal, and a refusal isn't reversed"),
            Some(target),
            None,
        ),
        _ => {}
    }
    // What R21 lets a reversal of this kind carry. A flag the kind can't
    // take is the caller's error, refused before anything is recorded.
    let kind = original.kind.as_str();
    if args.compensating.is_some() && !["merge", "verdict", "judgment"].contains(&kind) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "compensating",
                format!("a reversal of a '{kind}' takes no --compensating link"),
            ),
        );
    }
    if let Some(r) = &args.replacement {
        let allowed = ["verdict", "judgment"].contains(&kind)
            && body::outcomes_of(kind).is_some_and(|o| o.contains(&r.as_str()));
        if !allowed {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "replacement",
                    format!("'{r}' can't replace the outcome of a '{kind}'"),
                ),
            );
        }
    }
    let compensating = ["merge", "verdict", "judgment"]
        .contains(&kind)
        .then(|| Compensating {
            link: args.compensating.clone(),
        });

    if !hide_before {
        if let Some(w) = index.winner_of(&target.id, id) {
            let w = BasisRef {
                session: w.session.name.clone(),
                id: w.id.clone(),
            };
            refuse_recorded(
                reasons::ALREADY_REVERSED,
                format!(
                    "decision {id} in '{name}' is already reversed by {}:{}",
                    w.session, w.id
                ),
                Some(target),
                Some(w),
            );
        }
    }

    let placement = match standing::judge(backend, &original, &reverser, &decider, anchor) {
        Ok(p) => p,
        Err(reason) if reason == reasons::SUPERSEDE_UNCONFIRMED => refuse_recorded(
            reason,
            format!(
                "'{reverser}' would have standing to reverse decision {id} in '{name}' only \
                 through a supersede hop koto can't confirm ({reason})"
            ),
            Some(target),
            None,
        ),
        Err(reason) => refuse_recorded(
            reason,
            format!("'{reverser}' has no standing to reverse decision {id} in '{name}' ({reason})"),
            Some(target),
            None,
        ),
    };

    let recorded_in = placement.session.clone();
    let stamp = standing::stamp(backend, &recorded_in).unwrap_or_else(|e| refuse(COMMAND, &e));
    let authority = authority_in(&recorded_in);
    let chain = chain::snapshot(backend, &recorded_in);
    let written = store::write_reversal(
        backend,
        &recorded_in,
        &Area::Aimed(target.id.clone()),
        &original,
        |rid| {
            Ok(DecisionBody {
                v: FORMAT_VERSION,
                id: rid.to_string(),
                session: stamp.session.clone(),
                time: crate::engine::types::now_iso8601(),
                state: stamp.state.clone(),
                log_seq: stamp.log_seq,
                kind: "reverse".to_string(),
                outcome: "reversed".to_string(),
                subject,
                decider: decider.clone(),
                authority,
                chain,
                basis,
                evidence,
                reason: req.reason.clone(),
                tool_call: req.tool_call.clone(),
                target: Some(target.clone()),
                standing: Some(placement.standing.to_string()),
                path: Some(placement.path.clone()),
                compensating,
                replacement: args.replacement.clone(),
                refusal: None,
                prompt: None,
                attestation: None,
                unsigned: None,
                raised_in: None,
                written_by: Some(crate::decisions::route::writer_anchor(
                    backend,
                    &recorded_in,
                )),
            })
        },
    )
    .unwrap_or_else(|e| refuse(COMMAND, &e));

    // R19: read the competing reversals this host can reach now.
    let index = Index::scan(backend, true);
    let is_ours = |b: &DecisionBody| b.session.name == written.session.name && b.id == written.id;
    let competitors = index
        .reversals_of(&target.id, id)
        .iter()
        .filter(|b| !hide_all || is_ours(b));
    if let Some(w) = standing::winner(competitors).filter(|w| !is_ours(w)) {
        let winner = BasisRef {
            session: w.session.name.clone(),
            id: w.id.clone(),
        };
        // The refusal goes in the reverser's own session even when the
        // reversal sits in its anchor (R19).
        let recorded = standing::record_lost(backend, &reverser, &written, w)
            .unwrap_or_else(|e| refuse(COMMAND, &e));
        let message = standing::lost_message(&written, w);
        refuse_reversal(
            reasons::LOST_RACE,
            &message,
            Some(&winner),
            recorded.as_ref(),
        );
    }

    super::write_contract::emit_value(&serde_json::json!({
        "v": FORMAT_VERSION,
        "session": recorded_in,
        "id": written.id,
        "status": "in-effect",
        "decision": written,
    }));
    Ok(())
}

/// The flags `answer` takes beyond the question's session and id.
///
/// `--option` goes with one of the two routes that pick an option for a
/// person, `--typed` or `--program` (one at a time, through the
/// `option_route` group), or with the raiser's own `--outcome settled`;
/// `handle_answer` refuses it anywhere else as a usage error.
#[derive(Args, Debug, Clone, Default)]
#[command(group(
    clap::ArgGroup::new("option_route")
        .args(["typed", "program"])
        .multiple(false)
))]
pub struct AnswerArgs {
    /// The session the answer is given in, where it is recorded. For a
    /// person's answer only, it may name the asking session when it is an anchor;
    /// any other `answered` answer in the question's own session is refused. Not
    /// given with --program, whose answer is recorded in the raiser
    #[arg(
        long = "in",
        value_name = "SESSION",
        required_unless_present = "program"
    )]
    pub in_session: Option<String>,
    /// The program a person used to answer a need by one of its options, with
    /// --by person:<handle> and --option: the person's answer, recorded in
    /// the raiser (or the newest session continuing it). The options are the
    /// need's own or, when it was raised without any, the ones its stored
    /// content offers. Refused for a caller koto reads as an agent session
    #[arg(
        long,
        value_name = "NAME",
        requires = "option",
        conflicts_with_all = [
            "prompt", "typed", "in_session", "text", "outcome", "digest", "words",
            "words_file", "agent", "run_mode", "basis", "evidence", "reason", "tool_call",
        ]
    )]
    pub program: Option<String>,
    /// The answer. A session's answer and a settle need it, except a settle
    /// by --option, whose text is the option's label; a person's answer takes
    /// its text from the question prompt's result and ignores this; a
    /// withdrawal may leave it out
    #[arg(long)]
    pub text: Option<String>,
    /// answered (the default), or, recorded --in the question's raiser or a
    /// session continuing it: withdrawn (needs --reason) or settled (needs
    /// --basis or --evidence the question accepts)
    #[arg(long, default_value = "answered")]
    pub outcome: String,
    /// Who answered: session, or person:<handle> with --prompt, --typed or
    /// --program
    #[arg(long)]
    pub by: Option<String>,
    /// The question prompt a person answered, as <harness session id>/<call
    /// id>/<position>: the question-tool call in this harness session's
    /// record that showed the question at that 1-based position
    #[arg(long, value_name = "HARNESS/CALL/POSITION", conflicts_with = "typed")]
    pub prompt: Option<String>,
    /// The turn a person typed their answer in, as <harness session
    /// id>/<turn id>: the latest turn of this harness session's record,
    /// after its opening turn, typed by a person or, as the program hosting
    /// the session states, sent by one. Goes with --by person:<handle>,
    /// --digest and one of --option or --words, and only for a question open
    /// and waiting on that person
    #[arg(long, value_name = "HARNESS/TURN", conflicts_with = "text")]
    pub typed: Option<String>,
    /// With --typed, the SHA-256 of the turn's typed text, as sha256:<hex>
    #[arg(long, value_name = "sha256:HEX", requires = "typed")]
    pub digest: Option<String>,
    /// With --typed or --program, the question's option the person picks,
    /// exactly as the option is labelled; with --outcome settled, the option
    /// the raiser settles its own need by
    #[arg(long, value_name = "LABEL", conflicts_with_all = ["words", "text"])]
    pub option: Option<String>,
    /// With --typed, the person's own words: the turn's whole typed text,
    /// compared with whitespace normalized
    #[arg(long, value_name = "TEXT", requires = "typed", conflicts_with_all = ["option", "words_file"])]
    pub words: Option<String>,
    /// With --typed, the person's own words read from a file, or from
    /// standard input when the path is -, so they never appear in the
    /// command line
    #[arg(
        long = "words-file",
        value_name = "PATH",
        requires = "typed",
        conflicts_with = "option"
    )]
    pub words_file: Option<std::path::PathBuf>,
    /// The agent within the answering session that answered
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
    /// An earlier decision this one relies on, as <session>:<id> (repeatable)
    #[arg(long)]
    pub basis: Vec<String>,
    /// An evidence pointer (repeatable); event:<session>:<seq> names a koto
    /// session event
    #[arg(long)]
    pub evidence: Vec<String>,
    /// Why
    #[arg(long)]
    pub reason: Option<String>,
    /// The harness's identifier for the tool call that recorded it
    #[arg(long = "tool-call")]
    pub tool_call: Option<String>,
}

/// Refuse a person's answer in `anchor`, which asked, unless the anchor was
/// opened for `harness`, the agent session its evidence is from. `field` is
/// the evidence's flag and `what` names the evidence.
fn check_opened_for(
    backend: &Backend,
    anchor: &str,
    harness: &str,
    field: &str,
    what: &str,
) -> std::result::Result<(), DecisionError> {
    use crate::session::anchor::{opened_for, OpenedFor};
    match opened_for(backend, anchor, harness) {
        OpenedFor::It => Ok(()),
        OpenedFor::Others => Err(DecisionError {
            code: codes::PROMPT_UNVERIFIED,
            field: Some(field.to_string()),
            message: format!(
                "{what} is from an agent session that '{anchor}' wasn't opened for, so the \
                 answer can't be recorded there: record it with `--in` naming that agent \
                 session's own anchor"
            ),
            lock_held: None,
            details: Vec::new(),
        }),
        OpenedFor::Unknown => Err(DecisionError {
            code: codes::AGENT_SESSION_UNKNOWN,
            field: Some("in".to_string()),
            message: format!(
                "koto can't tell from the log of '{anchor}' which agent sessions it was opened \
                 for, so it can't confirm that the answer was given there"
            ),
            lock_held: None,
            details: Vec::new(),
        }),
    }
}

/// `koto decisions answer <session> <id> --in <session> --text <text>`:
/// record an `answer` to the escalation `id` raised in `name`, in the
/// answering session's `koto/aimed/<raiser's session id>/`. The answering
/// session is another one than `name`, except for a person's answer when
/// `name` is an anchor. Every check runs before anything is written, and a
/// refusal writes nothing in either session.
pub fn handle_answer(backend: &Backend, name: &str, id: &str, args: AnswerArgs) -> Result<()> {
    const COMMAND: &str = "decisions answer";
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("session", "the question's session isn't a session name"),
        );
    }
    // clap requires --in whenever --program is absent, and the program
    // route never reaches this handler (`handle_program_answer`).
    let answerer = args.in_session.clone().unwrap_or_default();
    let outcome = args.outcome.clone();
    let closing_own = outcome == "settled" || outcome == "withdrawn";
    if !closing_own && outcome != "answered" {
        refuse(
            COMMAND,
            &DecisionError::invalid("outcome", "--outcome takes answered, settled or withdrawn"),
        );
    }
    let person = args.by.as_deref().is_some_and(|b| b.starts_with("person:"));
    let in_the_asker = !closing_own && answerer == name;
    // An agent session that drives no workflow has only its anchor, so the
    // person it asked there answers there too.
    if in_the_asker && !(person && crate::session::anchor::is_anchor(backend, name)) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "in",
                "an answer is recorded in the session it is given in, never in the asker's",
            ),
        );
    }
    // `--option` picks an option for a person through `--typed` (the
    // program route never reaches this handler), or is the raiser's own
    // settle by option. Anywhere else it is a usage error, as clap reports
    // one, since clap can't tie a flag to another flag's value.
    if args.option.is_some() && args.typed.is_none() && outcome != "settled" {
        clap::Error::raw(
            clap::error::ErrorKind::MissingRequiredArgument,
            "--option goes with --typed or --program, the routes that pick an option for a \
             person, or with --outcome settled, the raiser's own settle by option\n",
        )
        .exit();
    }
    if closing_own && person {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "by",
                format!(
                    "a question is {outcome} by its raising session, never by a person: pass \
                     --by session"
                ),
            ),
        );
    }
    if outcome == "withdrawn" && args.reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
        refuse(
            COMMAND,
            &DecisionError::invalid("reason", "a withdrawal needs --reason saying why"),
        );
    }
    let typed = match (&args.typed, person) {
        (Some(_), false) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "typed",
                "--typed is a person's typed-turn evidence and goes with --by person:<handle>; \
                 a session's answer never carries it",
            ),
        ),
        (Some(t), true) => {
            let t = typed::Pointer::parse(t)
                .unwrap_or_else(|m| refuse(COMMAND, &DecisionError::invalid("typed", m)));
            let digest_ok = args.digest.as_deref().is_some_and(|d| {
                d.strip_prefix("sha256:").is_some_and(|h| {
                    h.len() == 64
                        && h.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            });
            if !digest_ok {
                refuse(
                    COMMAND,
                    &DecisionError::invalid(
                        "digest",
                        "--typed needs --digest sha256:<64 lowercase hex digits>, the SHA-256 of \
                         the turn's typed text",
                    ),
                );
            }
            if args.option.is_none() && args.words.is_none() && args.words_file.is_none() {
                refuse(
                    COMMAND,
                    &DecisionError::invalid(
                        "typed",
                        "--typed needs one of --option <label> (the option the person's reply \
                         picks), --words-file <path> or --words <text> (the person's own \
                         words, as typed; - reads them from standard input)",
                    ),
                );
            }
            Some(t)
        }
        (None, _) => None,
    };
    let pointer = match (&args.prompt, person) {
        (None, true) if typed.is_some() => None,
        (None, true) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "prompt",
                "a person's answer needs the question-prompt evidence: pass --prompt <harness \
                 session id>/<call id>/<position>, naming the question-tool call that showed \
                 the question, or --typed <harness session id>/<turn id> for a reply the person \
                 typed",
            ),
        ),
        (Some(_), false) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "prompt",
                "--prompt is a person's question-prompt evidence and goes with --by \
                 person:<handle>; a session's answer never carries it",
            ),
        ),
        (Some(p), true) => Some(
            prompt::Pointer::parse(p)
                .unwrap_or_else(|m| refuse(COMMAND, &DecisionError::invalid("prompt", m))),
        ),
        (None, false) => None,
    };
    // A person's answer text comes from the prompt's result, read once the
    // question is known; until then a placeholder passes the shape check.
    let given_text = match (&pointer, &args.text) {
        (Some(_), _) => Some("-".to_string()),
        (None, _) if typed.is_some() => Some("-".to_string()),
        (None, Some(t)) => Some(t.clone()),
        (None, None) if outcome == "withdrawn" => None,
        // A settle by option records the option's label as its text, as
        // every answer that picks an option does.
        (None, None) if outcome == "settled" && args.option.is_some() => args.option.clone(),
        (None, None) if outcome == "settled" => refuse(
            COMMAND,
            &DecisionError::invalid(
                "text",
                "a settle needs --text, or --option on a need with options",
            ),
        ),
        (None, None) => refuse(
            COMMAND,
            &DecisionError::invalid("text", "a session's answer needs --text"),
        ),
    };
    let mut subject_pairs = vec![
        ("session".to_string(), name.to_string()),
        ("id".to_string(), id.to_string()),
    ];
    if let Some(t) = &given_text {
        subject_pairs.push(("text".to_string(), t.clone()));
    }
    let req = Request {
        kind: "answer".to_string(),
        outcome: outcome.clone(),
        subject: subject_pairs,
        basis: args.basis.clone(),
        evidence: args.evidence.clone(),
        reason: args.reason.clone(),
        tool_call: args.tool_call.clone(),
        need: None,
    };
    let mut subject = body::validate(&req).unwrap_or_else(|e| refuse(COMMAND, &e));
    if given_text
        .as_ref()
        .is_some_and(|t| t.len() > body::MAX_REASON_BYTES)
    {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "text",
                format!("the answer is larger than {} bytes", body::MAX_REASON_BYTES),
            ),
        );
    }
    let basis = body::parse_basis(&req.basis).unwrap_or_else(|e| refuse(COMMAND, &e));
    let evidence = body::parse_evidence(&req.evidence).unwrap_or_else(|e| refuse(COMMAND, &e));
    require_session(backend, &answerer, COMMAND);

    let flags = Flags {
        by: args.by.clone(),
        // Where a person answers unless the harness's record, read below,
        // shows a program hosting the session.
        surface: person.then(|| "terminal".to_string()),
        link: None,
        agent: args.agent.clone(),
        run_mode: args.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let mut decider =
        decider::resolve(&answerer, &flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    if matches!(decider, decider::Decider::Check { .. }) {
        refuse(
            COMMAND,
            &DecisionError::invalid("by", "an answer is given by a session or a person"),
        );
    }
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    // In a session that reads as unattended, a reply counts only when the
    // program hosting the session states that a person sent it, which the
    // harness records on a turn it labels `sdk` (`typed::stated`). Any other
    // turn, and one that can't be found or read, gets this refusal, whichever
    // later check it would also fail. A stated turn goes on to those checks.
    // The refusal's text doesn't name the statement: callers know this
    // refusal, and it stays as it was before stated turns counted.
    //
    // A turn labelled `typed`, `queued` or `suggestion_accepted` stays
    // refused even where its `origin` says a person: a prompt another program
    // delivers into such a run (a retask, a resume) carries a typed label
    // too, so reading `origin` alone would take it for the person's reply.
    //
    // `CLAUDE_CODE_SESSION_ATTENDED=0` marks a background session, as shirabe
    // reads it, even where koto's run mode is unset and reads unknown. A
    // caller that says `--run-mode unattended` itself says nobody is there,
    // so no statement counts.
    let harness_unattended = std::env::var("CLAUDE_CODE_SESSION_ATTENDED")
        .ok()
        .as_deref()
        == Some("0");
    let unattended = |t: &typed::Pointer| {
        if args.run_mode.as_deref() == Some("unattended") {
            return true;
        }
        (observed.run_mode.as_deref() == Some("unattended") || harness_unattended)
            && !typed::stated(
                prompt::projects_root().as_deref(),
                observed.harness.as_deref(),
                t,
            )
    };
    if typed.as_ref().is_some_and(unattended) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "typed",
                "koto's run mode or the harness's CLAUDE_CODE_SESSION_ATTENDED reads unattended, \
                 so no person is there to have typed a reply; a typed reply is recorded only in \
                 an attended session",
            ),
        );
    }
    let words = match (&args.words, &args.words_file) {
        (Some(w), _) => Some(w.clone()),
        (None, Some(path)) => Some(
            read_words(path)
                .unwrap_or_else(|m| refuse(COMMAND, &DecisionError::invalid("words", m))),
        ),
        (None, None) => None,
    };

    // The question, read from the asker's own copy with no lock and no
    // pull: reading it touches nothing in the asker's session.
    // An unreadable file whose name isn't a decision id (a stray file in
    // the directory) is no candidate for the id asked for.
    let entries = crate::decisions::read::read_session_with(backend, name, false);
    let found = entries.iter().find(|e| match e {
        Entry::Decision(b) => b.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let question = match found {
        None => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        ),
        Some(Entry::Unreadable { reason, .. }) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!("decision {id} in '{name}' can't be read: {reason}"),
            ),
        ),
        Some(Entry::Decision(b)) => (**b).clone(),
    };
    if question.kind != "escalate" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' is a '{}', and only an 'escalate' is answered",
                    question.kind
                ),
            ),
        );
    }
    if !crate::decisions::questions::is_question(&question) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' has no typed recipient (session:, anchor: or \
                     person:), so it isn't a question koto answers"
                ),
            ),
        );
    }
    // A need with options is settled by option only: free text can't say
    // which meaning was chosen. Refused before any evidence is read, so
    // nothing is written and the need stays open. An option given here (a
    // typed reply's, or the raiser's settle's) is checked and copied onto
    // the answer now.
    let need_options = crate::decisions::questions::options_of(&question);
    match &need_options {
        Some(options) => {
            let free_text = if args.words.is_some() {
                Some("a --words answer")
            } else if args.words_file.is_some() {
                Some("a --words-file answer")
            } else if !person && outcome == "answered" {
                Some("a session's --text answer")
            } else if outcome == "settled" && args.option.is_none() {
                Some("a settle's --text")
            } else {
                None
            };
            if let Some(how) = free_text {
                refuse(
                    COMMAND,
                    &DecisionError::invalid(
                        "option",
                        format!(
                            "decision {id} in '{name}' is a need with options, settled by \
                             option only, so {how} isn't taken: a person picks one of {} through \
                             --prompt or --typed with --option, and its raiser settles it with \
                             --outcome settled --option",
                            option_labels(options.iter().map(|o| o.label.as_str()))
                        ),
                    ),
                );
            }
            if let Some(o) = &args.option {
                choose_option(&mut subject, &question, options, o)
                    .unwrap_or_else(|e| refuse(COMMAND, &e));
            }
        }
        None if outcome == "settled" && args.option.is_some() => refuse(
            COMMAND,
            &DecisionError::invalid(
                "option",
                format!(
                    "decision {id} in '{name}' is a need with no options, so it isn't settled by \
                     option: settle it with --text"
                ),
            ),
        ),
        None => {}
    }
    // The question's label rides on every answer recorded for it, copied
    // from the question and never from the caller, so the precedent read
    // still has it once the raiser is gone. A question with no label adds
    // nothing.
    if let Some(l) = crate::decisions::questions::label_of(&question) {
        subject.insert(
            "label".to_string(),
            serde_json::Value::String(l.to_string()),
        );
    }
    let index = answer_index(backend, name, &question, &answerer, &basis);
    let status = index.status(&question);
    if status != "in-effect" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' reads '{status}', and only a question in effect \
                     is answered"
                ),
            ),
        );
    }
    // One read of the run chains and takeovers serves the checks and the
    // stamp, so an answer for a taken-over anchor lists the store once.
    let runs = crate::decisions::questions::Runs::new(backend);
    let by_person = person.then_some(match typed {
        Some(_) => "a typed reply",
        None => LATER_ANSWER,
    });
    check_closing(
        backend, &runs, &index, &question, &answerer, &outcome, by_person, &basis, &evidence,
    );
    // A session's answer it may give because its run took over the anchor
    // the question waits on says so, so it keeps counting whatever the
    // lane does later (koto#1007).
    if !person && outcome == "answered" {
        if let Some(stood) = stood_for(&runs, &index, &question, &answerer) {
            subject.insert(
                crate::decisions::questions::STOOD_FOR.to_string(),
                serde_json::Value::String(stood),
            );
        }
    }
    if typed.is_some() {
        if let Err(e) = check_person_open(
            backend,
            &index,
            &question,
            args.by.as_deref().unwrap_or_default(),
            "typed",
            "a typed reply",
        ) {
            refuse(COMMAND, &e);
        }
    }
    // A person's answer to a question that already has a verified person
    // answer in effect replaces it, and says so in its `basis`: a person
    // answer cited by another of the question's answers is never the one in
    // effect, so the replaced answer stays replaced for as long as this one
    // is readable, whatever the two answers' times.
    let mut basis = basis;
    if person && outcome == "answered" {
        cite_replaced(backend, &index, &question, &mut basis)
            .unwrap_or_else(|e| refuse(COMMAND, &e));
    }
    let target = Target {
        name: name.to_string(),
        id: question.session.id.clone(),
        decision: id.to_string(),
    };

    // The harness session koto last saw driving the answering session, when
    // it saw one: the command's own must be the same. In the asking anchor
    // the question is which conversation the anchor was opened for, and its
    // log says that. The recorded driver says which harness session koto
    // last saw at work there, and an anchor the start hook opened has none
    // until a later command records one. So the log takes its place there
    // ([`check_opened_for`]); the rest of the check runs unchanged.
    let recorded_driver = || {
        let read = || crate::telemetry::sidecar::read(&backend.session_dir(&answerer));
        (!in_the_asker).then(read).flatten().and_then(|s| s.driver)
    };

    // Whether the harness's record shows a program hosting the session.
    let mut hosted = false;
    // A person's answer: check the prompt against the harness's record and
    // take the answer text from the call's result.
    let verified = pointer.as_ref().map(|pointer| {
        let fail = |c: prompt::Check| -> ! { refuse(COMMAND, &c.error(&pointer.display())) };
        let identity = crate::decisions::questions::identity(&question);
        let expected = question_content(backend, &question, name)
            .and_then(|bytes| prompt::Expected::from_content(&bytes, &identity, &question.time))
            .unwrap_or_else(|c| fail(c));
        let reused = answer_index(backend, name, &question, &answerer, &[])
            .answers_of(&question.session.id, id)
            .iter()
            .any(|a| a.prompt.as_ref().is_some_and(|p| pointer.cites(p)));
        if reused {
            fail(prompt::Check::CallPositionReused);
        }
        let root = prompt::projects_root();
        let recorded = recorded_driver();
        let picked = prompt::verify(
            root.as_deref(),
            observed.harness.as_deref(),
            recorded.as_deref(),
            pointer,
            &expected,
        )
        .unwrap_or_else(|c| fail(c));
        if in_the_asker {
            let what = format!("the question-prompt evidence {}", pointer.display());
            check_opened_for(backend, name, &pointer.harness, "prompt", &what)
                .unwrap_or_else(|e| refuse(COMMAND, &e));
        }
        hosted = picked.hosted;
        let text = picked.text;
        if text.trim().is_empty() || text.len() > body::MAX_REASON_BYTES {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "text",
                    format!(
                        "the reply the question prompt returned is empty or larger than {} bytes",
                        body::MAX_REASON_BYTES
                    ),
                ),
            );
        }
        subject.insert("text".to_string(), serde_json::Value::String(text));
        pointer.verified()
    });
    // A person's typed reply: check the turn against the harness's record
    // and take the words from it, or the option from the question.
    let verified = verified.or_else(|| {
        let t = typed.as_ref()?;
        let fail = |c: typed::Check| -> ! { refuse(COMMAND, &c.error(&t.display())) };
        let reused = answer_index(backend, name, &question, &answerer, &[])
            .answers_of(&question.session.id, id)
            .iter()
            .any(|a| a.prompt.as_ref().is_some_and(|p| t.cites(p)));
        if reused {
            fail(typed::Check::Reused);
        }
        let root = prompt::projects_root();
        let recorded = recorded_driver();
        let identity = crate::decisions::questions::identity(&question);
        let found = typed::verify(
            root.as_deref(),
            observed.harness.as_deref(),
            recorded.as_deref(),
            t,
            args.digest.as_deref().unwrap_or_default(),
            &identity,
            crate::engine::wake::parse_rfc3339_millis(&question.time),
            std::time::SystemTime::now(),
        )
        .unwrap_or_else(|c| fail(c));
        if in_the_asker {
            let what = format!("the typed-turn evidence {}", t.display());
            check_opened_for(backend, name, &t.harness, "typed", &what)
                .unwrap_or_else(|e| refuse(COMMAND, &e));
        }
        hosted = found.hosted;
        if typed::holds_secret(&found.text) {
            fail(typed::Check::Secret);
        }
        let text = match (&args.option, &words) {
            (Some(o), _) => {
                let expected = question_content(backend, &question, name)
                    .and_then(|b| prompt::Expected::from_content(&b, &identity, &question.time))
                    .unwrap_or_else(|_| fail(typed::Check::Content));
                if !expected.labels.iter().any(|l| l == o) {
                    fail(typed::Check::Option);
                }
                // The reply maps to an option only if the message it
                // replied to put that option to the person.
                if !typed::offers(&found.replied, o) {
                    fail(typed::Check::Unoffered);
                }
                o.clone()
            }
            (None, Some(w)) => {
                if typed::normalized(w) != typed::normalized(&found.text) {
                    fail(typed::Check::Words);
                }
                found.text.trim().to_string()
            }
            (None, None) => unreachable!("--typed was checked for --option or words"),
        };
        if text.trim().is_empty()
            || text.len() > body::MAX_REASON_BYTES
            || found.text.len() > body::MAX_REASON_BYTES
        {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "typed",
                    format!(
                        "the typed reply or the answer taken from it is empty or larger than {} \
                         bytes",
                        body::MAX_REASON_BYTES
                    ),
                ),
            );
        }
        subject.insert("text".to_string(), serde_json::Value::String(text));
        Some(t.verified(&found))
    });
    if hosted {
        if let decider::Decider::Person { surface, .. } = &mut decider {
            *surface = koto_session_reader::decisions::decider::HOSTED_SURFACE.to_string();
        }
    }

    // A person's answer to a need with options records the option it chose
    // and the meaning the need gives it, copied from the need: no flag sets
    // the meaning. `text` stays the label, so earlier readers see what they
    // always saw. A prompt answer's option is known only now, from the
    // prompt's result.
    if let (Some(options), Some(_)) = (&need_options, &verified) {
        let chosen = subject
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        choose_option(&mut subject, &question, options, &chosen)
            .unwrap_or_else(|e| refuse(COMMAND, &e));
    }
    standing::settle(backend, &answerer);
    let stamp = standing::stamp(backend, &answerer).unwrap_or_else(|e| refuse(COMMAND, &e));
    let authority = decider::authority(
        backend,
        &decider,
        observed.anchor.as_deref(),
        chain::dispatcher(backend, &answerer),
        run_mode,
    );
    let chain = chain::snapshot(backend, &answerer);
    let koto_home = crate::koto_home::koto_home();
    // One use per call position on this host: a marker under the koto root,
    // locked while this answer is written and freed if the write fails,
    // serializes answers from different answering sessions. A marker left by
    // a process that stopped before publishing is taken over when no stored
    // answer on this host cites the position.
    let mut marker = pointer.as_ref().map(|p| {
        let cited = || {
            answer_index(backend, name, &question, &answerer, &[])
                .answers_of(&question.session.id, id)
                .iter()
                .any(|a| a.prompt.as_ref().is_some_and(|q| p.cites(q)))
        };
        let taken = koto_home
            .as_deref()
            .ok_or_else(|| std::io::Error::other("the koto root can't be resolved"))
            .and_then(|home| prompt::take_use(home, p, cited));
        match taken {
            Ok(Some(m)) => m,
            Ok(None) => refuse(
                COMMAND,
                &prompt::Check::CallPositionReused.error(&p.display()),
            ),
            Err(e) => refuse(
                COMMAND,
                &DecisionError {
                    code: codes::PROMPT_UNVERIFIED,
                    field: Some("prompt".to_string()),
                    message: format!(
                        "koto couldn't record on this host that an answer cites the \
                         question-prompt evidence {}, so it can't rule out a second answer \
                         citing it: {e}",
                        p.display()
                    ),
                    lock_held: None,
                    details: Vec::new(),
                },
            ),
        }
    });
    // One answer per question at a time on this host, whatever session it
    // is recorded in: a typed answer takes the need's `typed-question`
    // marker, waiting for it as the program route and the raiser's settle
    // do, and checks the question open again under it and the answering
    // session's lock. The loser of a race with another typed reply, a
    // settle or a program's answer is then refused as closed, never told
    // that another answer is being recorded. The marker is freed once the
    // write is done.
    //
    // A person's answer to a question that was handed on takes the marker of
    // each question that replaced it too, so an answer to one of them and an
    // answer to an older one are written one after the other.
    let markers = || {
        let line = crate::decisions::replaced::chain(&index, &runs, &question);
        wait_question_markers(COMMAND, &line)
    };
    let typed_marker = typed.as_ref().map(|_| markers());
    // A settle, a withdrawal and a prompt answer take the same marker the
    // same way, so each re-checks the need under the marker and this
    // session's lock, and the loser of a race with the route (or with a
    // typed answer) reads it closed. A typed answer already holds the marker.
    //
    // A prompt answer to a need with no recorded options isn't refused because
    // the need has an answer: it replaces a program's answer. Only the need's
    // withdrawal, or a question that replaced it and that the answer wouldn't
    // count for or koto can't read, keeps it out ([`closed_now`]).
    // Without the marker it could be published between the
    // program route's last open check and its write, and the program's answer,
    // stamped later, would then stand over the person's own. Under it, a
    // program that comes second reads the need closed, and one that came
    // first is the earlier of the two.
    let recheck = match outcome.as_str() {
        "settled" => Some("a settle"),
        "withdrawn" => Some("a withdrawal"),
        "answered" if pointer.is_some() => Some(LATER_ANSWER),
        _ => None,
    };
    let replaces = outcome == "answered" && pointer.is_some() && need_options.is_none();
    let need_marker = recheck.map(|what| {
        if what == LATER_ANSWER {
            markers()
        } else {
            wait_question_markers(COMMAND, &[crate::decisions::questions::identity(&question)])
        }
    });
    // This host checked the prompt: note it outside the synced files,
    // sealed to this host and this answer, so only this host's copy of the
    // session reads the mark verified. The note goes in before the answer is
    // published: a line naming no stored answer reads as nothing, while an
    // answer published without its line would read remote here for good. So
    // an answer whose note fails, or can't be read back as a later read would
    // read it, is refused, unless its signature counts.
    let session_dir = backend.session_dir(&answerer);
    let written_by = crate::decisions::route::writer_anchor(backend, &answerer);
    let mut note = |body: &DecisionBody| -> Result<(), DecisionError> {
        if body.prompt.is_none() {
            return Ok(());
        }
        let failed = std::io::Error::other;
        koto_home
            .as_deref()
            .ok_or_else(|| failed("the koto root can't be resolved"))
            .and_then(|home| {
                prompt::note_verified_here(home, &session_dir, &answerer, body)?;
                prompt::verified_here(Some(home), &session_dir, &answerer, body)
                    .then_some(())
                    .ok_or_else(|| failed("the confirmation couldn't be read back"))
            })
            .or_else(|why| counts_without_note(backend, name, &question, &answerer, body, &why))
    };
    // The machine key that signs a person's answer the prompt check passed.
    // With none, the answer goes unsigned and says why; every other machine
    // then reads it unverified.
    let mut key_unusable = None;
    let signing = verified
        .as_ref()
        .map(|_| match koto_home.as_deref().map(attest::load_key) {
            Some(attest::KeyState::Ready(k)) => Ok(k),
            Some(attest::KeyState::Unusable(why)) => {
                key_unusable = Some(why);
                Err(attest::reasons::KEY_UNUSABLE)
            }
            Some(attest::KeyState::Missing) | None => Err(attest::reasons::NO_KEY),
        });
    let content_digest = question
        .subject
        .get("packet")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let question_identity = crate::decisions::questions::identity(&question);
    let build = |aid: &str| {
        // Under the lock: a racing answer in this session that cites the
        // same call position was published first.
        if let Some(p) = verified.as_ref().filter(|p| p.typed.is_none()) {
            if cites_position(backend, &answerer, p) {
                return Err(prompt::Check::CallPositionReused.error(&p.display()));
            }
        }
        if let Some(t) = &typed {
            let index = answer_index(backend, name, &question, &answerer, &basis);
            let cited = index
                .answers_of(&question.session.id, id)
                .iter()
                .any(|a| a.prompt.as_ref().is_some_and(|p| t.cites(p)));
            if cited {
                return Err(typed::Check::Reused.error(&t.display()));
            }
            check_person_open(
                backend,
                &index,
                &question,
                args.by.as_deref().unwrap_or_default(),
                "typed",
                "a typed reply",
            )?;
        }
        if let Some(what) = recheck {
            let index = answer_index(backend, name, &question, &answerer, &basis);
            if let Some(e) = closed_now(backend, &index, &question, what) {
                return Err(e);
            }
        }
        // On a question with no options on its record, a person's own answer
        // at a prompt replaces one given through a program.
        let mut basis = basis;
        if replaces {
            let index = answer_index(backend, name, &question, &answerer, &basis);
            cite_replaced(backend, &index, &question, &mut basis)?;
        }
        let time = crate::engine::types::now_iso8601();
        let (attestation, unsigned) = match (&signing, &verified) {
            (Some(Ok(key)), Some(p)) => {
                // One more than every answer to the question this machine
                // reads, attested or not, so a later answer outranks each.
                let index = answer_index(backend, name, &question, &answerer, &[]);
                let earlier = index.answers_of(&question.session.id, id);
                let sequence = earlier
                    .iter()
                    .map(|a| crate::decisions::questions::sequence_of(a))
                    .max()
                    .unwrap_or(0)
                    .max(earlier.len() as u64)
                    + 1;
                let signed = attest::Attestation {
                    machine: crate::session::version::machine_name(),
                    harness_session: p.harness.clone(),
                    question: question_identity.clone(),
                    option: subject
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    content_digest: content_digest.clone(),
                    at: time.clone(),
                    sequence,
                    signature: String::new(),
                    typed: attest::AttestedTurn::of(p),
                }
                .sign(key);
                (serde_json::to_value(signed).ok(), None)
            }
            (Some(Err(why)), _) => (None, Some(why.to_string())),
            _ => (None, None),
        };
        Ok(DecisionBody {
            v: FORMAT_VERSION,
            id: aid.to_string(),
            session: stamp.session.clone(),
            time,
            state: stamp.state.clone(),
            log_seq: stamp.log_seq,
            kind: "answer".to_string(),
            outcome: outcome.clone(),
            subject,
            decider: decider.clone(),
            authority,
            chain,
            basis,
            evidence,
            reason: req.reason.clone(),
            tool_call: req.tool_call.clone(),
            target: Some(target.clone()),
            standing: None,
            path: None,
            compensating: None,
            replacement: None,
            refusal: None,
            prompt: verified.clone(),
            attestation,
            unsigned,
            raised_in: None,
            written_by: Some(written_by.clone()),
        })
    };
    let written = match store::write_in_with(
        backend,
        &answerer,
        &Area::Aimed(target.id.clone()),
        build,
        &mut note,
    ) {
        Ok(written) => written,
        Err(e) => {
            // The refusal ends the process, so nothing is dropped after it.
            drop(marker.take());
            drop(typed_marker);
            drop(need_marker);
            refuse(COMMAND, &e)
        }
    };
    if let Some(m) = marker.take() {
        m.keep();
    }
    drop(typed_marker);
    drop(need_marker);
    // Said once the answer is stored: a refusal records none.
    if let Some(why) = key_unusable {
        eprintln!(
            "warning: this machine's signing key can't be used ({why}), so the answer is \
             recorded unsigned and reads unverified on other machines"
        );
    }
    // Only an answer rings the raiser's wake: a settle or a withdrawal is
    // recorded by the raiser (or a session continuing it), which has
    // nothing to be woken for. An answer given in the anchor that asked
    // rings that anchor too: every recorded answer rings, so a caller
    // needs no rule of its own, and a wake that finds nothing new costs
    // one read.
    if outcome == "answered" {
        ring_asker(backend, name);
    }

    let mut out = serde_json::json!({
        "v": FORMAT_VERSION,
        "session": answerer,
        "id": written.id,
        "status": "in-effect",
        "question": crate::decisions::questions::identity(&question),
    });
    // A person's answer says how it reads here, as the program route's
    // output does, so the caller needn't read it back.
    if written.prompt.is_some() {
        let index = answer_index(backend, name, &question, &answerer, &written.basis);
        attest::add_settled(&mut out, &index, backend, &written);
    }
    // A settle by option says which option and meaning it recorded, as the
    // program route's output does.
    if outcome == "settled" {
        for field in ["option", "meaning"] {
            if let Some(v) = written.subject.get(field) {
                out[field] = v.clone();
            }
        }
    }
    out["decision"] = serde_json::to_value(&written)?;
    super::write_contract::emit_value(&out);
    Ok(())
}

/// Whether `answer`, a person's answer to `question` about to be written in
/// `holder`, counts here though this host couldn't note that it checked it
/// (`why`). It does when its signature reads verified here: a read goes by
/// the signature alone for a signed answer, and by the note only for an
/// unsigned one ([`attest::person_verified`]). The refusal otherwise, since
/// an answer that never counts would leave the question open while the same
/// evidence can't be given again. It names no field: nothing is wrong with
/// the command.
fn counts_without_note(
    backend: &Backend,
    name: &str,
    question: &DecisionBody,
    holder: &str,
    answer: &DecisionBody,
    why: &std::io::Error,
) -> Result<(), DecisionError> {
    use crate::decisions::questions;
    if attest::verdict(backend, answer, Some(question)).verified() {
        return Ok(());
    }
    // A person's answer is also taken on a question that is closed.
    let index = answer_index(backend, name, question, holder, &answer.basis);
    let still = if questions::is_open(&index, &questions::Runs::new(backend), question) {
        " and the question is still open"
    } else {
        ""
    };
    Err(DecisionError::new(
        "decision_write_failed",
        format!(
            "koto couldn't confirm on this host that it checked the person's answer, so nothing \
             was written{still}: {why}"
        ),
    ))
}

/// `labels`, quoted, for a refusal's message. A character a reader can't
/// see is spelled out (`\u{200b}`): a need's own labels never hold one, but
/// koto stores a question's content without checking its labels.
fn option_labels<'a>(labels: impl Iterator<Item = &'a str>) -> String {
    let shown = |l: &str| {
        l.chars()
            .map(|c| {
                if body::hidden_char(c) {
                    c.escape_unicode().to_string()
                } else {
                    c.to_string()
                }
            })
            .collect::<String>()
    };
    labels
        .map(|l| format!("'{}'", shown(l)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The refusal, on field `option`, of a `label` that isn't one of the
/// `labels` question `question` offers.
fn unoffered<'a>(
    question: &DecisionBody,
    labels: impl Iterator<Item = &'a str>,
    label: &str,
) -> DecisionError {
    DecisionError::invalid(
        "option",
        format!(
            "decision {} in '{}' offers no option '{}'; it offers {}",
            question.id,
            question.session.name,
            label
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>(),
            option_labels(labels)
        ),
    )
}

/// The one check every route runs that picks one of a need's own options: a
/// person's prompt or typed answer, the program route, and the raiser's
/// settle by option. `label` must be one of need `question`'s `options`
/// byte for byte (a label in another case or with a trailing space is not
/// the option the need offers), or the answer is refused on field `option`.
/// The option and the meaning the need gives it are copied onto `subject`:
/// no flag sets the meaning.
fn choose_option(
    subject: &mut std::collections::BTreeMap<String, serde_json::Value>,
    question: &DecisionBody,
    options: &[crate::decisions::questions::NeedOption],
    label: &str,
) -> Result<crate::decisions::questions::NeedOption, DecisionError> {
    let Some(o) = options.iter().find(|o| o.label == label) else {
        return Err(unoffered(
            question,
            options.iter().map(|o| o.label.as_str()),
            label,
        ));
    };
    subject.insert(
        "option".to_string(),
        serde_json::Value::String(o.label.clone()),
    );
    subject.insert(
        "meaning".to_string(),
        serde_json::Value::String(o.meaning.clone()),
    );
    Ok(o.clone())
}

/// The program route's check for a need whose record has no `options`:
/// `label` must be one of the labels its stored content offers, byte for
/// byte, or the answer is refused on field `option`. The option is copied
/// onto `subject` without a meaning, since koto knows none for it.
/// `found_in` is [`stored_content`]'s.
fn choose_content_option(
    backend: &Backend,
    subject: &mut std::collections::BTreeMap<String, serde_json::Value>,
    question: &DecisionBody,
    found_in: &str,
    label: &str,
) -> Result<(), DecisionError> {
    let labels = content_labels(backend, question, found_in).map_err(|fault| {
        DecisionError::invalid(
            "option",
            format!(
                "decision {} in '{}' is a need with no options of its own, and a program answers \
                 a need only by one of its options: {}",
                question.id,
                question.session.name,
                fault.reason()
            ),
        )
    })?;
    if !labels.iter().any(|l| l == label) {
        return Err(unoffered(
            question,
            labels.iter().map(String::as_str),
            label,
        ));
    }
    // koto checks a need's own labels when it is raised, and these never
    // were: the label becomes the answer's text, held to what a typed
    // reply's text is.
    if label.trim().is_empty() || label.len() > body::MAX_REASON_BYTES {
        return Err(DecisionError::invalid(
            "option",
            format!(
                "decision {} in '{}' offers that option, but its label is blank or larger than \
                 {} bytes, so it can't be an answer's text",
                question.id,
                question.session.name,
                body::MAX_REASON_BYTES
            ),
        ));
    }
    subject.insert(
        "option".to_string(),
        serde_json::Value::String(label.to_string()),
    );
    Ok(())
}

/// How long the program route, the raiser's settle and withdrawal, and a
/// person's typed or prompt answer wait for a need's `typed-question` marker
/// that another writer holds.
const MARKER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A debug-build seam naming a directory: a writer about to wait on a
/// need's `typed-question` marker first creates a file there named after
/// its process id. A race test holds the marker itself, starts both
/// writers, and releases it once both files exist, so both are past every
/// check made before the marker and only the re-check under it can refuse
/// the loser. A release build never reads it.
const MARKER_ARRIVED_ENV: &str = "KOTO_TEST_MARKER_ARRIVED";

/// Take the `typed-question <identity>` marker of each question in
/// `identities`, in that order, waiting [`MARKER_WAIT`] in all for those
/// another writer holds ([`prompt::wait_marker`]). A wait that runs out, or a
/// marker that can't be taken, refuses with `decision_write_failed` (exit
/// 3): never as closed, since the need wasn't read under it.
fn wait_question_markers(command: &str, identities: &[String]) -> Vec<prompt::UseMarker> {
    if cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os(MARKER_ARRIVED_ENV) {
            let _ = std::fs::write(
                std::path::Path::new(&dir).join(std::process::id().to_string()),
                b"",
            );
        }
    }
    let deadline = std::time::Instant::now() + MARKER_WAIT;
    identities
        .iter()
        .map(|i| wait_question_marker(command, i, deadline))
        .collect()
}

/// One marker of [`wait_question_markers`], waited for until `deadline`.
fn wait_question_marker(
    command: &str,
    identity: &str,
    deadline: std::time::Instant,
) -> prompt::UseMarker {
    let key = format!("typed-question {identity}");
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    let taken = crate::koto_home::koto_home()
        .ok_or_else(|| std::io::Error::other("the koto root can't be resolved"))
        .and_then(|home| prompt::wait_marker(&home, &key, left));
    let why = match taken {
        Ok(Some(m)) => return m,
        Ok(None) => format!(
            "another answer to the need {identity} was still being recorded on this host after \
             {} seconds; nothing was written, so run the command again",
            MARKER_WAIT.as_secs()
        ),
        Err(e) => format!(
            "koto couldn't hold the need {identity} for one answer on this host, so it can't \
             rule out a second racing it; nothing was written: {e}"
        ),
    };
    refuse(command, &DecisionError::new("decision_write_failed", why))
}

/// The refusal of `--program` for a caller koto reads as an agent session,
/// on field `signal` ([`Observed::agent_signal`]). It names the two routes
/// open to that caller and no environment variable.
fn agent_caller_refusal(signal: &str) -> DecisionError {
    let what = if signal == decider::SIGNAL_HARNESS {
        "this call carries a harness session identifier"
    } else {
        "this call runs under an anchor this store holds"
    };
    DecisionError::invalid(
        signal,
        format!(
            "{what}, so koto reads it as an agent session, and --program is a person's choice \
             entered through a program, never an agent's: an agent records a person's answer \
             through the person-answer route (--by person:<handle> with --prompt or --typed), \
             or, as the need's raiser, its own settle (--in <raiser> --outcome settled)"
        ),
    )
}

/// `koto decisions answer <raiser> <id> --by person:<handle> --program
/// <name> --option <label>`: a person's choice of one of a need's options,
/// entered for them by the program `name` with no agent signal, recorded as
/// an `answered` answer by a person decider with surface `program` in the
/// raiser's aimed area, or its newest successor's when a supersede fence
/// stands in front of the raiser.
///
/// The order is fixed: the agent-caller test first, before anything is
/// read from the store; then the name; then `--by`, the id and the raiser;
/// then the need (open, waiting on that person, its options, the label
/// byte for byte). The options are the record's; only a need whose record
/// has none is answered by the labels of its stored content, which has to
/// match the digest the record carries. The write takes the need's
/// `typed-question` marker, then the holder's lock, re-checks under them
/// that nothing closed the need, and appends this host's note line before
/// it publishes the answer: an unnoted program answer never counts. Nothing
/// is read from the caller's environment past the agent test, so the record
/// is the same whoever raised the need and whatever the program's process
/// carries.
pub fn handle_program_answer(
    backend: &Backend,
    name: &str,
    id: &str,
    args: AnswerArgs,
) -> Result<()> {
    use crate::decisions::questions;
    const COMMAND: &str = "decisions answer";
    let program = args.program.clone().unwrap_or_default();

    // 1. The agent-caller test, before any other check.
    let observed = Observed::from_env(backend);
    if let Some(signal) = observed.agent_signal() {
        refuse(COMMAND, &agent_caller_refusal(signal));
    }
    // 2. The program's name.
    body::check_program_name(&program).unwrap_or_else(|e| refuse(COMMAND, &e));
    // 3. The person.
    let by = args.by.clone().unwrap_or_default();
    let Some(handle) = by.strip_prefix("person:") else {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "by",
                "--program enters a person's answer: pass --by person:<handle>, the person the \
                 need waits on",
            ),
        );
    };
    decider::check_handle("by", handle).unwrap_or_else(|e| refuse(COMMAND, &e));
    let label = args.option.clone().unwrap_or_default();
    // 4. The id and the raiser.
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("session", "the question's session isn't a session name"),
        );
    }
    super::refuse_if_unlocated(backend, name, COMMAND);
    require_session(backend, name, COMMAND);

    // The need.
    let entries = crate::decisions::read::read_session_with(backend, name, false);
    let found = entries.iter().find(|e| match e {
        Entry::Decision(b) => b.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let question = match found {
        None => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        ),
        Some(Entry::Unreadable { reason, .. }) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!("decision {id} in '{name}' can't be read: {reason}"),
            ),
        ),
        Some(Entry::Decision(b)) => (**b).clone(),
    };
    if question.kind != "escalate" || !questions::is_question(&question) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!("decision {id} in '{name}' isn't a need koto answers"),
            ),
        );
    }
    // 5. The holder, and the need open and waiting on this person, the
    // recipient checked before the options: a need waiting on a session
    // (which never carries options) is refused on `by`.
    let holder = crate::engine::supersede_chain::newest_member(backend.local_base_dir(), name)
        .unwrap_or_else(|| name.to_string());
    if holder != name {
        super::refuse_if_unlocated(backend, &holder, COMMAND);
        require_session(backend, &holder, COMMAND);
    }
    super::refuse_if_superseded(backend, &holder, COMMAND);
    let sid = question.session.id.clone();
    let check_open = || -> Result<(), DecisionError> {
        let index = answer_index(backend, name, &question, &holder, &[]);
        let status = index.status(&question);
        if status != "in-effect" {
            return Err(DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' reads '{status}', and only a need in effect is \
                     answered"
                ),
            ));
        }
        check_person_open(backend, &index, &question, &by, "by", "a program's answer")
    };
    check_open().unwrap_or_else(|e| refuse(COMMAND, &e));

    // 6. Its options, and the label among them byte for byte; the option,
    // and the meaning the need gives it, join the answer's subject below.
    // Options in the record are the only ones that count, so options there
    // that this version can't read refuse instead of falling back to the
    // content. The labels can't change before the write: the content has
    // to match the digest in the record, which is written once.
    let mut picked = std::collections::BTreeMap::new();
    let meaning = match questions::options_of(&question) {
        Some(options) => {
            let chosen = choose_option(&mut picked, &question, &options, &label)
                .unwrap_or_else(|e| refuse(COMMAND, &e));
            Some(chosen.meaning)
        }
        None if question.subject.contains_key("options") => refuse(
            COMMAND,
            &DecisionError::invalid(
                "option",
                format!(
                    "decision {id} in '{name}' carries options this version of koto can't read, \
                     and a program answers a need only by one of its options"
                ),
            ),
        ),
        None => {
            choose_content_option(backend, &mut picked, &question, name, &label)
                .unwrap_or_else(|e| refuse(COMMAND, &e));
            None
        }
    };

    // 7. The answer. Its text is the label, as the prompt and typed routes
    // store it, so an older reader sees the label.
    let req = Request {
        kind: "answer".to_string(),
        outcome: "answered".to_string(),
        subject: vec![
            ("session".to_string(), name.to_string()),
            ("id".to_string(), id.to_string()),
            ("text".to_string(), label.clone()),
        ],
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: None,
        tool_call: None,
        need: None,
    };
    let mut subject = body::validate(&req).unwrap_or_else(|e| refuse(COMMAND, &e));
    subject.extend(picked);
    if let Some(l) = questions::label_of(&question) {
        subject.insert(
            "label".to_string(),
            serde_json::Value::String(l.to_string()),
        );
    }
    // The decider and authority come from the arguments alone: no entering
    // session, harness or anchor (none acted), no dispatcher and no run
    // mode the caller's environment could set.
    let decider = decider::Decider::Person {
        handle: decider::Sourced::handed(handle),
        surface: koto_session_reader::decisions::decider::PROGRAM_SURFACE.to_string(),
        link: None,
        entering: decider::Entering {
            session: decider::Sourced::observed(""),
            harness: decider::Sourced::observed(""),
            anchor: decider::Sourced::observed(""),
        },
        program: Some(program.clone()),
    };
    let authority = decider::authority(
        backend,
        &decider,
        None,
        None,
        decider::Sourced::observed("unknown"),
    );
    let chain = chain::snapshot(backend, &holder);
    let written_by = crate::decisions::route::writer_anchor(backend, &holder);
    standing::settle(backend, &holder);
    let stamp = standing::stamp(backend, &holder).unwrap_or_else(|e| refuse(COMMAND, &e));
    let target = Target {
        name: name.to_string(),
        id: sid.clone(),
        decision: id.to_string(),
    };
    let Some(koto_home) = crate::koto_home::koto_home() else {
        refuse(
            COMMAND,
            &DecisionError::new(
                "decision_write_failed",
                "the koto root can't be resolved, so this host can't note the answer",
            ),
        );
    };

    // 8. The marker, then the holder's lock; the need re-checked under
    // both. The note goes in before the answer is published, and a note
    // that fails publishes nothing: an unnoted program answer would never
    // count here, and would stand in the way of the retry. Unlike a person's
    // answer in `handle_answer`, the note isn't read back.
    let marker =
        wait_question_markers(COMMAND, &[crate::decisions::questions::identity(&question)]);
    let holder_dir = backend.session_dir(&holder);
    let mut note = |b: &DecisionBody| -> Result<(), DecisionError> {
        prompt::note_verified_here(&koto_home, &holder_dir, &holder, b).map_err(|e| {
            DecisionError::new(
                "decision_write_failed",
                format!(
                    "this host couldn't note the program's answer, so nothing was written: {e}"
                ),
            )
        })
    };
    let build = |aid: &str| {
        check_open()?;
        Ok(DecisionBody {
            v: FORMAT_VERSION,
            id: aid.to_string(),
            session: stamp.session.clone(),
            time: crate::engine::types::now_iso8601(),
            state: stamp.state.clone(),
            log_seq: stamp.log_seq,
            kind: "answer".to_string(),
            outcome: "answered".to_string(),
            subject,
            decider: decider.clone(),
            authority,
            chain,
            basis: Vec::new(),
            evidence: Vec::new(),
            reason: None,
            tool_call: None,
            target: Some(target.clone()),
            standing: None,
            path: None,
            compensating: None,
            replacement: None,
            refusal: None,
            prompt: None,
            attestation: None,
            unsigned: None,
            raised_in: None,
            written_by: Some(written_by.clone()),
        })
    };
    let written = store::write_in_with(
        backend,
        &holder,
        &Area::Aimed(target.id.clone()),
        build,
        &mut note,
    )
    .unwrap_or_else(|e| refuse(COMMAND, &e));
    drop(marker);

    // 9. Ring the raiser and its newest successor; never fails the command.
    ring_asker(backend, name);

    // 10. The success shape, settled-by from the shared read.
    let index = answer_index(backend, name, &question, &holder, &[]);
    let mut out = serde_json::json!({
        "v": FORMAT_VERSION,
        "session": holder,
        "id": written.id,
        "status": "in-effect",
        "question": questions::identity(&question),
        "option": label,
    });
    if let Some(meaning) = meaning {
        out["meaning"] = serde_json::Value::String(meaning);
    }
    attest::add_settled(&mut out, &index, backend, &written);
    out["decision"] = serde_json::to_value(&written)?;
    super::write_contract::emit_value(&out);
    Ok(())
}

/// The index an answer to `question`, raised in `name`, reads: the raiser,
/// the answerer, the sessions its `basis` cites, and the holders of every
/// record aimed at the raiser or at the raiser of a question a cited answer
/// answers ([`Index::bounded`]); the same again for the raisers of the
/// questions it replaced or was replaced by
/// ([`crate::decisions::replaced::linked`]). It never reads every session's
/// decisions, but finding who holds a linked question raised in another
/// session reads the header of every session in the store.
fn answer_index(
    backend: &Backend,
    name: &str,
    question: &DecisionBody,
    answerer: &str,
    basis: &[BasisRef],
) -> Index {
    let mut sessions = vec![name.to_string(), answerer.to_string()];
    let mut targets = vec![question.session.id.clone()];
    for c in basis {
        if sessions.contains(&c.session) {
            continue;
        }
        sessions.push(c.session.clone());
        for e in crate::decisions::read::read_session_with(backend, &c.session, false) {
            if let Entry::Decision(b) = e {
                if b.id == c.id {
                    if let Some(t) = &b.target {
                        sessions.push(t.name.clone());
                        targets.push(t.id.clone());
                    }
                }
            }
        }
    }
    let mut by_id = None;
    loop {
        let index = Index::bounded(backend, &sessions, &targets);
        let mut unread = crate::decisions::replaced::linked(&index, question);
        unread.retain(|sid| !targets.contains(sid));
        if unread.is_empty() {
            return index;
        }
        let by_id = by_id.get_or_insert_with(|| crate::session::needed::items::by_id(backend));
        for sid in unread {
            sessions.extend(by_id.get(&sid).into_iter().flatten().cloned());
            targets.push(sid);
        }
    }
}

/// Ring the wake file of `asker`, a question's raiser, after an answer to
/// it was recorded, and of the newest session continuing it when it was
/// superseded: `crate::engine::wake_signal::ring` for each, with the
/// successor found by `crate::engine::supersede_chain::newest_member` in
/// the sessions directory this command used. A wake
/// carries no content: the asker's next tick reads the store. Ringing
/// never fails the answer, which is already written: any refusal (no
/// koto root, an unwritable wakes directory, a symlink, a directory or a
/// FIFO at the path) is one warning on stderr, and the path is left as it
/// was.
fn ring_asker(backend: &Backend, asker: &str) {
    ring_with_successor(backend, asker);
}

/// Ring `session`'s wake file and, when it was superseded, the newest
/// session continuing it. Best-effort: each failure is one warning on
/// stderr.
fn ring_with_successor(backend: &Backend, session: &str) {
    use crate::engine::wake_signal::ring;
    let Some(root) = crate::koto_home::koto_home() else {
        eprintln!("warning: no wake delivered to {session:?}: the koto root can't be resolved");
        return;
    };
    // The succession is read from the sessions directory this command
    // used, wherever it sits, so a moved sessions base still reaches the
    // newest session continuing it.
    let newest = crate::engine::supersede_chain::newest_member(backend.local_base_dir(), session);
    for name in std::iter::once(session.to_string()).chain(newest) {
        if let Err(e) = ring(&root, &name) {
            eprintln!("warning: could not deliver a wake to {name:?}: {e}");
        }
    }
}

/// Ring the wake file of the session a question now waits on, after the
/// entry that put it there (an escalation, a pass-up or a carry) was
/// written, so a session waiting on its wake file hears a question
/// addressed to it. A wake carries no content: the addressee's next read
/// of the store finds the question.
///
/// A `session:` recipient rings that session, and the newest session
/// continuing it when it was superseded, as [`ring_asker`] rings a raiser.
/// An `anchor:` recipient rings the anchor's live session
/// ([`live_anchor`]); an anchor with none rings nothing. A person rings
/// nothing. Ringing never fails the command, whose entry is already
/// written: any refusal is one warning on stderr.
pub(super) fn ring_addressee(backend: &Backend, recipient: &crate::decisions::body::Recipient) {
    use crate::decisions::body::Recipient;
    match recipient {
        Recipient::Session(name) => ring_with_successor(backend, name),
        Recipient::Anchor(name) => {
            if let Some(live) = live_anchor(backend, name) {
                ring_with_successor(backend, &live);
            }
        }
        _ => {}
    }
}

/// The live session of the anchor `name` in this host's store: the anchor
/// itself while it doesn't read closed; once it reads closed, its
/// family's current anchor when that is a later one that doesn't read
/// closed. `None` when `name` isn't an anchor here or none of its family
/// is still open.
fn live_anchor(backend: &Backend, name: &str) -> Option<String> {
    use crate::session::anchor;
    if !anchor::is_anchor(backend, name) {
        return None;
    }
    if !anchor::close_check(backend, name).is_closed() {
        return Some(name.to_string());
    }
    let current = anchor::current_of_family(backend, anchor::family_base(name));
    (current != name && !anchor::close_check(backend, &current).is_closed()).then_some(current)
}

/// `anchor:<name>` when `answerer` is the question's addressee only
/// because its run took over the anchor the question waits on now
/// ([`crate::decisions::questions::Runs::took_over`]), for the answer's
/// `stood_for` field.
fn stood_for(
    runs: &crate::decisions::questions::Runs,
    index: &Index,
    question: &DecisionBody,
    answerer: &str,
) -> Option<String> {
    use crate::decisions::body::Recipient;
    use crate::decisions::questions;
    let current = questions::resolve(index, runs, question)
        .current()
        .cloned()?;
    let Recipient::Anchor(a) = &current else {
        return None;
    };
    let own = runs
        .stands_for(answerer)
        .iter()
        .any(|s| questions::waits_on_session(&current, s));
    (!own && runs.took_over(answerer, a)).then(|| format!("anchor:{a}"))
}

/// The checks `answer` makes against the question's resolution before
/// anything is written: the same rule every read applies, so nothing is
/// written that would read as not counted. A person's `answered` answer is
/// taken unless [`closed_now`] refuses it (`by_person` is its name for the
/// answer, `None` for a session's), since it outranks every
/// session's entry; a session's needs the question open, waiting on a
/// session or anchor, and the answerer to be that addressee or continue
/// it; a settle or a withdrawal needs the question open and the answerer
/// to be the raiser or continue it, and a settle the evidence its question
/// accepts.
#[allow(clippy::too_many_arguments)]
fn check_closing(
    backend: &Backend,
    runs: &crate::decisions::questions::Runs,
    index: &Index,
    question: &DecisionBody,
    answerer: &str,
    outcome: &str,
    by_person: Option<&str>,
    basis: &[crate::decisions::body::BasisRef],
    evidence: &[serde_json::Value],
) {
    use crate::decisions::body::Recipient;
    use crate::decisions::questions;
    const COMMAND: &str = "decisions answer";
    let (name, id) = (&question.session.name, &question.id);
    let closing_own = outcome != "answered";
    if let Some(what) = by_person.filter(|_| !closing_own) {
        if let Some(e) = closed_now(backend, index, question, what) {
            refuse(COMMAND, &e);
        }
        return;
    }
    let resolution = questions::resolve(index, runs, question);
    let current = resolution
        .current()
        .cloned()
        .expect("a question has a typed recipient");
    let history = || questions::history_labels(index, runs, question).join(" -> ");
    if let Some(c) = resolution.in_effect {
        let what = if closing_own {
            format!("it isn't {outcome}")
        } else {
            "a session's answer to it closes nothing".to_string()
        };
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' is already closed ({}): entry in effect {}:{}, \
                     so {what}",
                    c.outcome, c.session.name, c.id
                ),
            ),
        );
    }
    if !closing_own {
        if let Recipient::Person(h) = &current {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "by",
                    format!(
                        "decision {id} in '{name}' waits on person:{h}, and only a person's \
                         answer closes it, never a session's ({})",
                        history()
                    ),
                ),
            );
        }
        if !questions::addressed_to(runs, &current, answerer) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "in",
                    format!(
                        "'{answerer}' isn't the question's addressee: a session's answer is \
                         recorded by the session or anchor it waits on now, or a session \
                         continuing it ({})",
                        history()
                    ),
                ),
            );
        }
        return;
    }
    let answerer_id = standing::stamp(backend, answerer)
        .unwrap_or_else(|e| refuse(COMMAND, &e))
        .session
        .id;
    if !questions::raised_by(runs, question, answerer, &answerer_id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "in",
                format!(
                    "a question is {outcome} only in the session that raised it or a session \
                     continuing it; '{answerer}' is neither"
                ),
            ),
        );
    }
    if outcome == "settled" {
        if questions::unsettleable(question) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "outcome",
                    format!(
                        "decision {id} in '{name}' is a {} need, which its raiser can't settle; \
                         it can be answered, passed up or withdrawn",
                        questions::need_of(question)
                    ),
                ),
            );
        }
        let now = crate::engine::types::now_iso8601();
        if let Err(m) =
            questions::settle_basis(index, backend, question, &current, basis, evidence, &now)
        {
            refuse(COMMAND, &DecisionError::invalid("basis", m));
        }
    }
}

/// Add to `basis` the person answer in effect on `question` as `index` reads
/// it, which the answer being written replaces: its own, or else the one that
/// closes it through a question it was adopted from. Nothing to add when there
/// is none or `basis` already names it; refused when `basis` has no room for
/// it.
fn cite_replaced(
    backend: &Backend,
    index: &Index,
    question: &DecisionBody,
    basis: &mut Vec<BasisRef>,
) -> Result<(), DecisionError> {
    use crate::decisions::questions;
    let own = questions::person_in_effect(index, backend, &question.session.id, &question.id);
    let Some(prev) = own.or_else(|| questions::adopted_closed(index, backend, question)) else {
        return Ok(());
    };
    if basis
        .iter()
        .any(|c| c.session == prev.session.name && c.id == prev.id)
    {
        return Ok(());
    }
    if basis.len() >= body::MAX_LIST_ENTRIES {
        return Err(DecisionError::invalid(
            "basis",
            format!(
                "this answer replaces {}:{} and cites it, so it takes at most {} more --basis \
                 entries",
                prev.session.name,
                prev.id,
                body::MAX_LIST_ENTRIES - 1
            ),
        ));
    }
    basis.push(BasisRef {
        session: prev.session.name.clone(),
        id: prev.id.clone(),
    });
    Ok(())
}

/// What [`closed_now`] calls a person's answer read from a question prompt.
const LATER_ANSWER: &str = "a person's later answer";

/// Why `what` can't answer or close `question` as `index` reads it, or
/// `None` when it can. A closed need is refused on field `id`.
///
/// `what` goes into the message and also picks the rules. For a person's own
/// answer ("a typed reply" or [`LATER_ANSWER`]) a question that replaced this
/// one can be the reason, with the refusals of
/// [`crate::decisions::replaced::refusal`] (`replacement_unreadable` exits 3
/// and names no field), while a session's moot alone is none. For
/// [`LATER_ANSWER`] a need with no recorded options is closed only by its
/// withdrawal.
///
/// Its one owner: [`check_person_open`], the re-checks made under a need's
/// marker and the later-answer check all refuse a closed need through it.
fn closed_now(
    backend: &Backend,
    index: &Index,
    question: &DecisionBody,
    what: &str,
) -> Option<DecisionError> {
    use crate::decisions::questions;
    let runs = questions::Runs::new(backend);
    let resolution = questions::resolve(index, &runs, question);
    let c = resolution.in_effect?;
    // A verified person's answer counts wherever it falls in order: a
    // session's moot (an inherit, a dismissal or a plain moot) doesn't keep
    // the person's prompt or typed answer out, and reads as overtaken by
    // it, unless a question that replaced this one keeps it out. A
    // program's answer isn't a verified one, and gets no such pass.
    if matches!(what, "a typed reply" | LATER_ANSWER) {
        let typed = what != LATER_ANSWER;
        let replaced = crate::decisions::replaced::refusal(index, &runs, question, what, typed);
        if replaced.is_some() || c.kind == "moot" {
            return replaced;
        }
    }
    // A withdrawal closes the question also where a person's answer reads in
    // effect on it, such as one given to the question it was adopted from.
    let withdrawal = resolution.first_close.filter(|e| e.outcome == "withdrawn");
    let c = withdrawal.unwrap_or(c);
    // One settlement per need with options: once one counts here, a person's
    // later prompt answer is refused as closed. A plain question keeps the
    // replacement rule (`person_in_effect`), so only a withdrawal closes it.
    if what == LATER_ANSWER && questions::options_of(question).is_none() && c.outcome != "withdrawn"
    {
        return None;
    }
    Some(DecisionError::invalid(
        "id",
        format!(
            "decision {} in '{}' is already closed ({}): entry in effect {}:{}, so {what} can't \
             answer it",
            question.id, question.session.name, c.outcome, c.session.name, c.id
        ),
    ))
}

/// Refuse a person's answer (`what`, for the message) unless the question
/// is open now and waits on the person `by` names: a typed reply or a
/// program's answer answers the question put to that person, never one
/// already closed or passed to someone else. A closed question is refused
/// on field `id`; one waiting on anyone else on `field`.
fn check_person_open(
    backend: &Backend,
    index: &Index,
    question: &DecisionBody,
    by: &str,
    field: &str,
    what: &str,
) -> Result<(), DecisionError> {
    use crate::decisions::body::Recipient;
    use crate::decisions::questions;
    let (name, id) = (&question.session.name, &question.id);
    if let Some(e) = closed_now(backend, index, question, what) {
        return Err(e);
    }
    let runs = questions::Runs::new(backend);
    let resolution = questions::resolve(index, &runs, question);
    let waits_on_by = matches!(
        resolution.current(),
        Some(Recipient::Person(h)) if by.strip_prefix("person:") == Some(h.as_str())
    );
    if !waits_on_by {
        let whose = if field == "typed" {
            format!("a reply {by} typed")
        } else {
            format!("{what} for {by}")
        };
        return Err(DecisionError::invalid(
            field,
            format!(
                "decision {id} in '{name}' doesn't wait on {by} now ({}), so {whose} can't \
                 answer it",
                questions::history_labels(index, &runs, question).join(" -> ")
            ),
        ));
    }
    Ok(())
}

/// A need file's bytes from `path`, or from standard input when it is `-`:
/// only a regular file (a device or a FIFO could stall or exhaust the
/// raise), and at most [`body::MAX_NEED_FILE_BYTES`] bytes, read with a hard
/// cap one byte past it.
fn read_need_file(path: &std::path::Path) -> Result<Vec<u8>, DecisionError> {
    use std::io::Read;
    let limit = body::MAX_NEED_FILE_BYTES as u64 + 1;
    let fail = |m: String| DecisionError::invalid("need_file", m);
    let mut bytes = Vec::new();
    if path == std::path::Path::new("-") {
        std::io::stdin()
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| fail(format!("--need-file couldn't be read: {e}")))?;
    } else {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options
            .open(path)
            .map_err(|e| fail(format!("--need-file couldn't be read: {e}")))?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(fail(
                "--need-file reads a regular file, or standard input when the path is -"
                    .to_string(),
            ));
        }
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| fail(format!("--need-file couldn't be read: {e}")))?;
    }
    if bytes.len() as u64 >= limit {
        return Err(fail(format!(
            "--need-file holds more than {} bytes",
            body::MAX_NEED_FILE_BYTES
        )));
    }
    Ok(bytes)
}

/// The person's words from `path`, or from standard input when it is `-`:
/// at most [`body::MAX_REASON_BYTES`] bytes of UTF-8.
fn read_words(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read;
    let limit = body::MAX_REASON_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    let read = if path == std::path::Path::new("-") {
        std::io::stdin().take(limit).read_to_end(&mut bytes)
    } else {
        std::fs::File::open(path).and_then(|f| f.take(limit).read_to_end(&mut bytes))
    };
    read.map_err(|e| format!("--words-file couldn't be read: {e}"))?;
    if bytes.len() as u64 >= limit {
        return Err(format!(
            "--words-file holds more than {} bytes",
            body::MAX_REASON_BYTES
        ));
    }
    String::from_utf8(bytes).map_err(|_| "--words-file isn't UTF-8 text".to_string())
}

/// The flags `readdress` takes beyond the question's session and id.
#[derive(Args, Debug, Clone, Default)]
pub struct ReaddressArgs {
    /// The session the pass-up is recorded in: the question's raiser or
    /// the session or anchor it waits on now
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// The new recipient: session:<name>, anchor:<name> or person:<handle>.
    /// Without it the question goes to the recording session's live owner
    /// in the fleet tree
    #[arg(long)]
    pub to: Option<String>,
    /// Who passed it up: session. A person's pass-up can't be recorded yet
    #[arg(long)]
    pub by: Option<String>,
    /// The agent within the recording session that passed it up
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
    /// An earlier decision this one relies on, as <session>:<id> (repeatable)
    #[arg(long)]
    pub basis: Vec<String>,
    /// An evidence pointer (repeatable); event:<session>:<seq> names a koto
    /// session event
    #[arg(long)]
    pub evidence: Vec<String>,
    /// Why
    #[arg(long)]
    pub reason: Option<String>,
    /// The harness's identifier for the tool call that recorded it
    #[arg(long = "tool-call")]
    pub tool_call: Option<String>,
}

/// `koto decisions readdress <session> <id> --in <session> --to <recipient>`:
/// record a `readdress` that passes the question `id` raised in `name` to a
/// new typed recipient, in the recording session's
/// `koto/aimed/<raiser's session id>/`. The recording session is the raiser
/// or the session or anchor the question waits on now. The question keeps
/// its identity; every check runs before anything is written, and a refusal
/// writes nothing anywhere.
pub fn handle_readdress(
    backend: &Backend,
    name: &str,
    id: &str,
    args: ReaddressArgs,
) -> Result<()> {
    use crate::decisions::body::Recipient;
    use crate::decisions::questions;
    const COMMAND: &str = "decisions readdress";
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("session", "the question's session isn't a session name"),
        );
    }
    let recorder = args.in_session.clone();
    let person_refusal = || {
        DecisionError::invalid(
            "by",
            "a person's pass-up can't be recorded yet: koto doesn't verify that the person \
             made it",
        )
    };
    if args.by.as_deref().is_some_and(|b| b.starts_with("person:")) {
        refuse(COMMAND, &person_refusal());
    }
    let named_to = args.to.clone();
    if let Some(named) = named_to
        .as_deref()
        .filter(|t| matches!(Recipient::parse(t), Recipient::Untyped(_)))
    {
        let has_kind = named
            .split_once(':')
            .is_some_and(|(k, _)| body::RECIPIENT_KINDS.contains(&k));
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "to",
                if has_kind {
                    "--to needs a session name or a handle after its prefix".to_string()
                } else {
                    "--to takes a typed recipient: session:<name>, anchor:<name> or \
                     person:<handle>"
                        .to_string()
                },
            ),
        );
    }
    let req = Request {
        kind: "readdress".to_string(),
        outcome: "passed".to_string(),
        subject: vec![
            ("session".to_string(), name.to_string()),
            ("id".to_string(), id.to_string()),
            // With no --to the recipient is routed once the recording
            // session is known; the other fields are checked now.
            (
                "recipient".to_string(),
                named_to
                    .clone()
                    .unwrap_or_else(|| "person:owner".to_string()),
            ),
        ],
        basis: args.basis.clone(),
        evidence: args.evidence.clone(),
        reason: args.reason.clone(),
        tool_call: args.tool_call.clone(),
        need: None,
    };
    let mut subject = body::validate(&req).unwrap_or_else(|e| refuse(COMMAND, &e));
    let basis = body::parse_basis(&req.basis).unwrap_or_else(|e| refuse(COMMAND, &e));
    let evidence = body::parse_evidence(&req.evidence).unwrap_or_else(|e| refuse(COMMAND, &e));
    require_session(backend, &recorder, COMMAND);
    refuse_if_pointer_owed(backend, &recorder, COMMAND);

    let flags = Flags {
        by: args.by.clone(),
        surface: None,
        link: None,
        agent: args.agent.clone(),
        run_mode: args.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let decider =
        decider::resolve(&recorder, &flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));
    if !matches!(decider, decider::Decider::Session { .. }) {
        refuse(COMMAND, &person_refusal());
    }
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(COMMAND, &e));

    // The question, read from the raiser's own copy with no lock and no
    // pull: nothing in the raiser's session is touched.
    let entries = crate::decisions::read::read_session_with(backend, name, false);
    let found = entries.iter().find(|e| match e {
        Entry::Decision(b) => b.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let question = match found {
        None => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        ),
        Some(Entry::Unreadable { reason, .. }) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!("decision {id} in '{name}' can't be read: {reason}"),
            ),
        ),
        Some(Entry::Decision(b)) => (**b).clone(),
    };
    if question.kind != "escalate" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' is a '{}', and only an 'escalate' is passed up",
                    question.kind
                ),
            ),
        );
    }
    if !questions::is_question(&question) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' has no typed recipient (session:, anchor: or \
                     person:), so it isn't a question koto passes up"
                ),
            ),
        );
    }
    // One listing of the store serves the index and, should a rule need
    // them, the takeovers (koto#1007).
    let listed = crate::decisions::read::local_sessions(backend);
    let index = Index::scan_listed(backend, false, listed.clone());
    let status = index.status(&question);
    if status != "in-effect" {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' reads '{status}', and only a question in effect \
                     is passed up"
                ),
            ),
        );
    }
    let listed_host = questions::Listed {
        backend,
        sessions: &listed,
    };
    let runs = questions::Runs::new(&listed_host);
    let resolution = questions::resolve(&index, &runs, &question);
    if let Some(closing) = resolution.in_effect {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' is already closed ({}): entry in effect {}:{}, \
                     and a closed question isn't passed up",
                    closing.outcome, closing.session.name, closing.id
                ),
            ),
        );
    }
    let history = resolution.history.clone();
    let current = history
        .last()
        .cloned()
        .expect("a question has a typed recipient");
    let stamp = standing::stamp(backend, &recorder).unwrap_or_else(|e| refuse(COMMAND, &e));
    if !questions::may_pass(&runs, &question, &current, &recorder, &stamp.session.id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "in",
                format!(
                    "a pass-up is recorded by the question's raiser or by the session or anchor \
                     it waits on now; '{recorder}' is neither ({})",
                    questions::history_labels(&index, &runs, &question).join(" -> ")
                ),
            ),
        );
    }
    let routed = route_recipient(backend, &recorder, named_to.as_deref(), COMMAND, "to");
    let to_text = routed.recipient.clone();
    let to = Recipient::parse(&to_text);
    subject.insert(
        "recipient".to_string(),
        serde_json::Value::String(to_text.clone()),
    );
    if to == current {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "to",
                format!("decision {id} in '{name}' already waits on '{to_text}'"),
            ),
        );
    }
    // A typed need waits on a person: only a person settles it by option,
    // so passing it to a session or an anchor would leave it unsettleable.
    if question.subject.contains_key("need_kind") && !matches!(to, Recipient::Person(_)) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "to",
                format!(
                    "decision {id} in '{name}' is a need with a kind and options, which waits \
                     on a person: pass it to person:<handle>, not '{to_text}'"
                ),
            ),
        );
    }
    let dispatcher = questions::dispatcher_for(backend, &recorder);
    // A destination routed on the fleet tree is recorded as such, so a
    // later read applies it from what the entry says.
    if routed.on_tree && !matches!(to, Recipient::Person(_)) {
        subject.insert(
            "route".to_string(),
            serde_json::Value::String(questions::ROUTED_ON_TREE.to_string()),
        );
    } else if !questions::destination_ok(&to, dispatcher.as_deref()) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "to",
                match &dispatcher {
                    Some(d) => format!(
                        "a pass-up goes to a person or to the recording session's dispatcher: \
                         '{recorder}' may pass a question to person:<handle> or session:{d}, \
                         not '{to_text}'"
                    ),
                    None => format!(
                        "a pass-up goes to a person or to the recording session's dispatcher: \
                         '{recorder}' has no recorded dispatcher, so it may pass a question \
                         only to person:<handle>, not '{to_text}'; while the run of '{name}' \
                         holds twenty open needs waiting on a person, '{recorder}' can only \
                         answer it itself, or leave it waiting until that run closes one"
                    ),
                },
            ),
        );
    }
    // A pass-up to a person meets the person boundary, with the recording
    // session's own attempt. The content is the question's: built from a
    // typed need's subject, else the packet stored for it, which a question
    // raised to a session may not have yet; its content write checks it.
    let content = body::need_content(&question.subject).or_else(|| {
        packets::read(backend, name, id).unwrap_or_else(|e| {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "id",
                    format!("the content of decision {id} in '{name}' can't be read: {e}"),
                ),
            )
        })
    });
    check_person_boundary(
        backend,
        COMMAND,
        &recorder,
        &subject,
        &basis,
        content.as_deref(),
        Some(&question),
    );

    let target = Target {
        name: name.to_string(),
        id: question.session.id.clone(),
        decision: id.to_string(),
    };

    // A pass-up its recorder may make because its run took over the anchor
    // the question waits on says so (koto#1007).
    if let Recipient::Anchor(a) = &current {
        if !questions::raised_by(&runs, &question, &recorder, &stamp.session.id)
            && !runs
                .stands_for(&recorder)
                .iter()
                .any(|s| questions::waits_on_session(&current, s))
            && runs.took_over(&recorder, a)
        {
            subject.insert(
                questions::STOOD_FOR.to_string(),
                serde_json::Value::String(format!("anchor:{a}")),
            );
        }
    }
    // The dispatcher the destination was judged against, so a later read
    // judges the entry from what it recorded.
    if let Some(d) = &dispatcher {
        subject.insert(
            "dispatcher".to_string(),
            serde_json::Value::String(d.clone()),
        );
    }

    // A pass-up to a person is held to the raiser's limit of twenty,
    // whoever records it; one to a session or anchor never is. The lock is
    // held until the write returns.
    let _limit = matches!(to, Recipient::Person(_)).then(|| {
        check_person_limit(
            backend,
            COMMAND,
            "to",
            name,
            &question.session.id,
            Some((question.session.id.as_str(), id)),
            // Said to an addressee, which can't close the raiser's questions.
            (recorder != name
                && !chain::run_predecessors(backend, &recorder)
                    .iter()
                    .any(|p| p == name))
            .then(|| match &dispatcher {
                Some(d) => format!(
                    "'{recorder}' can answer the question itself, or pass it to its dispatcher \
                     as session:{d}"
                ),
                None => format!(
                    "'{recorder}' has no recorded dispatcher, so it can answer the question \
                     itself if it can; otherwise the question waits on '{recorder}' until the \
                     run of '{name}' closes one of its twenty"
                ),
            }),
        )
    });

    standing::settle(backend, &recorder);
    let stamp = standing::stamp(backend, &recorder).unwrap_or_else(|e| refuse(COMMAND, &e));
    let authority = decider::authority(
        backend,
        &decider,
        observed.anchor.as_deref(),
        chain::dispatcher(backend, &recorder),
        run_mode,
    );
    let chain = chain::snapshot(backend, &recorder);
    let written_by = crate::decisions::route::writer_anchor(backend, &recorder);
    let area = Area::Aimed(target.id.clone());
    let written = store::write_pass(backend, &recorder, &area, &current, |aid| {
        Ok(DecisionBody {
            v: FORMAT_VERSION,
            id: aid.to_string(),
            session: stamp.session.clone(),
            time: crate::engine::types::now_iso8601(),
            state: stamp.state.clone(),
            log_seq: stamp.log_seq,
            kind: "readdress".to_string(),
            outcome: "passed".to_string(),
            subject,
            decider: decider.clone(),
            authority,
            chain,
            basis,
            evidence,
            reason: req.reason.clone(),
            tool_call: req.tool_call.clone(),
            target: Some(target.clone()),
            standing: None,
            path: None,
            compensating: None,
            replacement: None,
            refusal: None,
            prompt: None,
            attestation: None,
            unsigned: None,
            raised_in: None,
            written_by: Some(written_by.clone()),
        })
    })
    .unwrap_or_else(|e| refuse(COMMAND, &e));

    // The question waits on its new addressee now; the previous one isn't
    // rung.
    ring_addressee(backend, &to);

    let mut addressees: Vec<serde_json::Value> = history.iter().map(Recipient::to_json).collect();
    addressees.push(to.to_json());
    super::write_contract::emit_value(&serde_json::json!({
        "v": FORMAT_VERSION,
        "session": recorder,
        "id": written.id,
        "status": "in-effect",
        "question": questions::identity(&question),
        "addressee": to.to_json(),
        "addressees": addressees,
        "decision": written,
    }));
    Ok(())
}

/// Refuse a `decisions open --format` other than `v1`.
pub fn check_open_format(format: Option<&str>) {
    if format.is_some_and(|f| f != "v1") {
        refuse(
            "decisions open",
            &DecisionError::invalid("format", "--format takes v1"),
        );
    }
}

/// `koto decisions open --person <handle> --at <session-or-anchor>`: the
/// questions waiting on the person that were raised at or below the
/// position in the fleet tree, with every part of it the read couldn't
/// take. An anchor position is read with its whole family
/// ([`crate::decisions::fleet::open_family`]); `--gate` still reads the
/// position alone.
///
/// With `--format v1` a position the read can't take refuses in the v1
/// read-error shape ([`super::read_error::ReadRefusal`]): exit 1 when the
/// store holds no such session or anchor, exit 3 when it couldn't be read.
pub fn handle_open_fleet(
    backend: &Backend,
    person: &str,
    at: &str,
    v1: bool,
    deadline: &crate::read_deadline::DeadlineArgs,
) -> Result<()> {
    check_person(person);
    if v1 {
        check_position_v1(backend, at);
    }
    check_position(backend, at);
    let out = serde_json::to_string(
        &crate::decisions::fleet::open_family(backend, person, at, tree_deadlines(deadline))
            .to_json(),
    )?;
    crate::read_deadline::settle();
    println!("{out}");
    Ok(())
}

/// `koto decisions open --person <person> --at <position> --gate`: the
/// owner gate over the combined read ([`crate::decisions::fleet::Combined::gate_json`]).
/// Exits 0 only when it passes, 1 when a question still waits, a part
/// went unread, or a listed question predates the version it needs.
pub fn handle_owner_gate(
    backend: &Backend,
    person: &str,
    at: &str,
    deadline: &crate::read_deadline::DeadlineArgs,
) -> Result<()> {
    check_person(person);
    check_position(backend, at);
    let verdict =
        crate::decisions::fleet::open_fleet(backend, person, at, tree_deadlines(deadline))
            .gate_json();
    let out = serde_json::to_string(&verdict)?;
    crate::read_deadline::settle();
    println!("{out}");
    if verdict["pass"] != true {
        if let Some(message) = verdict["refused"]["message"].as_str() {
            eprintln!("koto: decisions open --gate: {message}");
        }
        crate::exit::exit(1);
    }
    Ok(())
}

/// The tree read's deadlines under `deadline`: the defaults, unless the
/// caller said how long it will wait.
fn tree_deadlines(
    deadline: &crate::read_deadline::DeadlineArgs,
) -> crate::decisions::fleet::Deadlines {
    use crate::decisions::fleet::{Deadlines, DEADLINES};
    deadline.left().map_or(DEADLINES, Deadlines::within)
}

/// Refuse a `decisions open --person` that isn't a handle.
fn check_person(person: &str) {
    if decider::check_handle("person", person).is_err() {
        refuse(
            "decisions open",
            &DecisionError::invalid(
                "person",
                format!(
                    "--person takes a handle of 1 to {} bytes with no control characters",
                    decider::MAX_HANDLE_BYTES
                ),
            ),
        );
    }
}

/// Refuse a `decisions open --at` that names no session or anchor in the
/// local store.
fn check_position(backend: &Backend, at: &str) {
    const COMMAND: &str = "decisions open";
    if crate::discover::validate_workflow_name(at).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("at", "--at takes a session or anchor name"),
        );
    }
    if !chain::session_present(backend, at) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "at",
                format!("no session or anchor named '{at}' in the local store"),
            ),
        );
    }
}

/// Refuse a `decisions open --at` whose position the store doesn't hold,
/// or can't be read for, in the v1 read-error shape. A name that isn't a
/// session name is left to [`check_position`].
fn check_position_v1(backend: &Backend, at: &str) {
    use super::read_error::ReadRefusal;
    if crate::discover::validate_workflow_name(at).is_err() {
        return;
    }
    match chain::session_presence(backend, at) {
        chain::Presence::Present => {}
        chain::Presence::Absent if at.starts_with("anchor-") => {
            ReadRefusal::NoAnchor.emit(&format!("no anchor named '{at}' in the local store"))
        }
        chain::Presence::Absent => {
            ReadRefusal::UnknownSession.emit(&format!("no session named '{at}' in the local store"))
        }
        chain::Presence::Unreadable => ReadRefusal::StoreUnreadable
            .emit(&format!("the local store couldn't be read to find '{at}'")),
    }
}

/// `koto decisions open --at <session-or-anchor>`: the questions open at a
/// position, across every session in the local store.
pub fn handle_open_at(backend: &Backend, at: &str) -> Result<()> {
    const COMMAND: &str = "decisions open";
    if crate::discover::validate_workflow_name(at).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("at", "--at takes a session or anchor name"),
        );
    }
    if !chain::session_present(backend, at) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "at",
                format!("no session or anchor named '{at}' in the local store"),
            ),
        );
    }
    let out = serde_json::to_string(&crate::decisions::questions::open_at(backend, at))?;
    crate::read_deadline::settle();
    println!("{out}");
    Ok(())
}

/// `koto decisions raised <session>`: every need raised in the session's
/// run and what became of it ([`crate::decisions::questions::raised`]).
pub fn handle_raised(backend: &Backend, name: &str, format: Option<&str>) -> Result<()> {
    const COMMAND: &str = "decisions raised";
    if format.is_some_and(|f| f != "v1") {
        refuse(
            COMMAND,
            &DecisionError::invalid("format", "--format takes v1"),
        );
    }
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("name", "the session name isn't a valid session name"),
        );
    }
    if !chain::session_present(backend, name) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "name",
                format!("no session named '{name}' in the local store"),
            ),
        );
    }
    let out = serde_json::to_string(&crate::decisions::questions::raised(backend, name))?;
    println!("{out}");
    Ok(())
}

/// Why a question's stored content gives a program no option to answer by.
#[derive(Debug)]
enum ContentFault {
    /// None is stored on this host, or the question was raised without any.
    Missing,
    /// It is there but can't be read, or not as a question with options.
    Unreadable(String),
    /// Its bytes don't hash to the digest the question's record carries.
    Mismatch,
    /// It reads as a question, and offers no options.
    NoOptions,
}

impl ContentFault {
    fn reason(&self) -> String {
        match self {
            ContentFault::Missing => "no content is stored for it on this host".to_string(),
            ContentFault::Unreadable(why) => format!("its stored content can't be read: {why}"),
            ContentFault::Mismatch => {
                "its stored content doesn't match the digest it was raised with".to_string()
            }
            ContentFault::NoOptions => "its stored content offers no options either".to_string(),
        }
    }
}

/// The content stored for `question`: its `packet` subject's bytes from
/// the raiser's `koto/packets/`, which must hash to that subject. The
/// raiser is found by session id, since it may have been moved aside. When it
/// holds none here, `found_in` may, the session koto found the question in:
/// a replacement under another name took the content over with the question.
fn stored_content(
    backend: &Backend,
    question: &DecisionBody,
    found_in: &str,
) -> Result<Vec<u8>, ContentFault> {
    let packet = question
        .subject
        .get("packet")
        .and_then(serde_json::Value::as_str)
        .ok_or(ContentFault::Missing)?;
    let raiser =
        crate::decisions::read::holder_now(backend, &question.session.name, &question.session.id);
    let read = |session: &str| {
        packets::read(backend, session, &question.id).map_err(ContentFault::Unreadable)
    };
    let bytes = match read(&raiser)? {
        Some(bytes) => bytes,
        None => read(found_in)?.ok_or(ContentFault::Missing)?,
    };
    if packets::hash(&bytes) != packet {
        return Err(ContentFault::Mismatch);
    }
    Ok(bytes)
}

/// [`stored_content`] for a check of a prompt or a typed reply, whose one
/// refusal covers every fault.
fn question_content(
    backend: &Backend,
    question: &DecisionBody,
    found_in: &str,
) -> Result<Vec<u8>, prompt::Check> {
    stored_content(backend, question, found_in).map_err(|_| prompt::Check::Content)
}

/// The option labels `question`'s stored content offers, at least one,
/// read as the prompt check reads them ([`prompt::Expected::from_content`]).
fn content_labels(
    backend: &Backend,
    question: &DecisionBody,
    found_in: &str,
) -> Result<Vec<String>, ContentFault> {
    let bytes = stored_content(backend, question, found_in)?;
    let identity = crate::decisions::questions::identity(question);
    match prompt::Expected::from_content(&bytes, &identity, &question.time) {
        Ok(e) if e.labels.is_empty() => Err(ContentFault::NoOptions),
        Ok(e) => Ok(e.labels),
        // That read has one refusal; content that is a question and only
        // lacks its options is told apart here.
        Err(_) => {
            let no_options = serde_json::from_slice::<serde_json::Value>(&bytes)
                .is_ok_and(|v| v["question"].is_string() && v.get("options").is_none());
            Err(if no_options {
                ContentFault::NoOptions
            } else {
                ContentFault::Unreadable(
                    "it isn't a JSON object with a 'question' string and an 'options' array \
                     whose every element has a 'label' string"
                        .to_string(),
                )
            })
        }
    }
}

/// Whether `session` already holds an answer citing `prompt`'s call
/// position, read from its own areas.
fn cites_position(backend: &Backend, session: &str, prompt: &prompt::Prompt) -> bool {
    store::list_with(backend, session, false)
        .found
        .iter()
        .filter_map(|f| f.bytes.as_ref().and_then(|b| b.as_ref().ok()))
        .filter_map(|b| DecisionBody::parse(b).ok())
        .any(|b| b.prompt.as_ref().is_some_and(|p| p.same_position(prompt)))
}

/// `koto decisions open --person <handle>`: the questions open for a
/// person, across every session in the local store. Takes no session.
pub fn handle_open(backend: &Backend, person: &str) -> Result<()> {
    const COMMAND: &str = "decisions open";
    if decider::check_handle("person", person).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "person",
                format!(
                    "--person takes a handle of 1 to {} bytes with no control characters",
                    decider::MAX_HANDLE_BYTES
                ),
            ),
        );
    }
    let out = serde_json::to_string(&crate::decisions::questions::open(backend, person))?;
    crate::read_deadline::settle();
    println!("{out}");
    Ok(())
}

/// `koto decisions precedent --person <handle> --chain <session-or-anchor>
/// [--label <text>]`: the verified person answers in effect in a chain.
pub fn handle_precedent(
    backend: &Backend,
    person: &str,
    at: &str,
    label: Option<&str>,
) -> Result<()> {
    const COMMAND: &str = "decisions precedent";
    if decider::check_handle("person", person).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "person",
                format!(
                    "--person takes a handle of 1 to {} bytes with no control characters",
                    decider::MAX_HANDLE_BYTES
                ),
            ),
        );
    }
    if crate::discover::validate_workflow_name(at).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("chain", "--chain takes a session or anchor name"),
        );
    }
    if !chain::session_present(backend, at) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "chain",
                format!("no session or anchor named '{at}' in the local store"),
            ),
        );
    }
    if let Some(l) = label {
        if l.is_empty() || l.len() > body::MAX_LABEL_BYTES {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "label",
                    format!(
                        "--label takes a question label of 1 to {} bytes",
                        body::MAX_LABEL_BYTES
                    ),
                ),
            );
        }
    }
    println!(
        "{}",
        serde_json::to_string(&crate::decisions::precedent::precedent(
            backend, person, at, label
        ))?
    );
    Ok(())
}

/// `koto decisions history <session id>/<decision id>`: one question's
/// history, by its identity.
pub fn handle_history(backend: &Backend, identity: &str) -> Result<()> {
    use crate::decisions::history::{self, Refusal};
    const COMMAND: &str = "decisions history";
    let shape = || -> ! {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "identity",
                "a question's identity is <raiser's session id>/<decision id>",
            ),
        )
    };
    let Some((sid, did)) = identity.split_once('/') else {
        shape()
    };
    if !store::is_target_id(sid) || !crate::decisions::is_decision_id(did) {
        shape();
    }
    match history::history(backend, sid, did) {
        Ok(doc) => println!("{}", serde_json::to_string(&doc)?),
        Err(Refusal::NotFound) => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("no session in the local store holds question {identity}"),
            ),
        ),
        Err(Refusal::NotQuestion(kind)) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "identity",
                format!(
                    "decision {identity} is a '{kind}' with no typed recipient, or not an \
                     'escalate', so it isn't a question"
                ),
            ),
        ),
        Err(Refusal::Contested(names)) => refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!(
                    "question {identity} is claimed by more than one session ({}), and koto \
                     can't tell which holds it, so it reads it from none",
                    names.join(", ")
                ),
            ),
        ),
    }
    Ok(())
}

/// `koto decisions content`'s actions.
#[derive(clap::Subcommand, Debug, Clone)]
pub enum ContentAction {
    /// Write a question's content once into its session's `koto/packets/`:
    /// at most 16 KiB, hashing to the escalate's `packet` subject
    Write {
        /// The question's session name
        name: String,
        /// The escalate's decision id
        id: String,
        /// The file holding the content
        #[arg(long, value_name = "PATH", required = true)]
        file: std::path::PathBuf,
    },
    /// Print a question's content, byte for byte, by its identity
    /// `<raiser's session id>/<decision id>`, from any session in the local
    /// store. Records nothing
    Read {
        /// The question's identity
        identity: String,
        #[command(flatten)]
        deadline: crate::read_deadline::DeadlineArgs,
    },
}

/// `koto decisions content write <session> <id> --file <path>`.
pub fn handle_content_write(
    backend: &Backend,
    name: &str,
    id: &str,
    file: &std::path::Path,
) -> Result<()> {
    use std::io::Read;
    const COMMAND: &str = "decisions content write";
    if !crate::decisions::is_decision_id(id) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "'{id}' isn't a decision id: {} digits",
                    crate::decisions::ID_WIDTH
                ),
            ),
        );
    }
    require_session(backend, name, COMMAND);
    let unreadable = |e: std::io::Error| -> ! {
        refuse(
            COMMAND,
            &DecisionError::invalid("file", format!("the content file can't be read: {e}")),
        )
    };
    let f = std::fs::File::open(file).unwrap_or_else(|e| unreadable(e));
    let mut bytes = Vec::new();
    f.take(packets::MAX_PACKET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap_or_else(|e| unreadable(e));
    if bytes.len() > packets::MAX_PACKET_BYTES {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "content",
                format!(
                    "the question content is larger than the 16 KiB cap ({} bytes)",
                    packets::MAX_PACKET_BYTES
                ),
            ),
        );
    }
    let entries = crate::decisions::read::read_session_with(backend, name, false);
    let question = entries.iter().find_map(|e| match e {
        Entry::Decision(b) if b.id == id => Some(b),
        _ => None,
    });
    let Some(question) = question else {
        refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        );
    };
    let packet = match question
        .subject
        .get("packet")
        .and_then(serde_json::Value::as_str)
    {
        Some(p) if question.kind == "escalate" => p.to_string(),
        _ => refuse(
            COMMAND,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' isn't an 'escalate' carrying a 'packet', so it \
                     takes no content"
                ),
            ),
        ),
    };
    // Content for a question raised or passed to a person is what the
    // person answers from, so it meets the person boundary's shape here,
    // where it arrives: shirabe records the escalate first and writes its
    // content right after (DESIGN-typed-needs.md, Decision 6). Bytes that
    // aren't the question's are left to the write's own refusal.
    if packets::hash(&bytes) == packet {
        use crate::decisions::body::Recipient;
        use crate::decisions::questions;
        let index = Index::scan(backend, false);
        let runs = questions::Runs::new(backend);
        let to_person = questions::resolve(&index, &runs, question)
            .history
            .iter()
            .any(|r| matches!(r, Recipient::Person(_)));
        if to_person {
            ask::check_shape_bytes(&bytes).unwrap_or_else(|e| refuse(COMMAND, &e));
        }
    }
    packets::write(backend, name, id, &packet, &bytes).unwrap_or_else(|e| refuse(COMMAND, &e));
    let identity = crate::decisions::questions::identity(question);
    super::write_contract::emit_value(&serde_json::json!({
        "v": FORMAT_VERSION,
        "session": name,
        "id": id,
        "question": identity,
        "packet": packet,
        "bytes": bytes.len(),
        "prompt_header": prompt::tag(&identity),
    }));
    Ok(())
}

/// `koto decisions content read <identity>`: the content's bytes on
/// stdout, nothing added.
pub fn handle_content_read(backend: &Backend, identity: &str) -> Result<()> {
    use std::io::Write;
    const COMMAND: &str = "decisions content read";
    let shape = || -> ! {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "identity",
                "a question's identity is <raiser's session id>/<decision id>",
            ),
        )
    };
    let Some((sid, did)) = identity.split_once('/') else {
        shape()
    };
    if !store::is_target_id(sid) || !crate::decisions::is_decision_id(did) {
        shape();
    }
    let index = Index::scan(backend, false);
    let name = index.sessions().iter().find_map(|(name, entries)| {
        entries.iter().find_map(|e| match e {
            Entry::Decision(b) if b.session.id == sid && b.id == did => Some(name.clone()),
            _ => None,
        })
    });
    let not_found = || -> ! {
        refuse(
            COMMAND,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("no session in the local store holds content for question {identity}"),
            ),
        )
    };
    let Some(name) = name else { not_found() };
    let bytes = match packets::read(backend, &name, did) {
        Ok(Some(b)) => b,
        Ok(None) => not_found(),
        Err(reason) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "identity",
                format!("the content of question {identity} {reason}"),
            ),
        ),
    };
    crate::read_deadline::settle();
    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

/// The flags `koto decisions attempts` takes.
#[derive(Args, Debug, Clone, Default)]
pub struct AttemptsArgs {
    /// The session whose run to read: it and the sessions it continues
    #[arg(long = "in", id = "in_session", value_name = "SESSION")]
    pub in_session: Option<String>,
    /// The session or anchor whose position to read: it, the sessions it
    /// continues and every session below it
    #[arg(long, value_name = "SESSION_OR_ANCHOR")]
    pub at: Option<String>,
    /// Only attempts with this result: decided, undecided or provisional
    #[arg(long)]
    pub result: Option<String>,
    /// Only attempts recorded with this state, as <state name>:<visit>
    #[arg(long)]
    pub state: Option<String>,
    /// Only attempts tied to this question, by its identity
    /// <raiser's session id>/<decision id>
    #[arg(long)]
    pub question: Option<String>,
    /// Only provisional judgments still awaiting a person's review
    #[arg(long = "awaiting-review")]
    pub awaiting_review: bool,
}

/// `koto decisions attempts --in <session> | --at <session-or-anchor>`.
pub fn handle_attempts(backend: &Backend, args: &AttemptsArgs) -> Result<()> {
    use crate::decisions::attempts::{self, Position};
    const COMMAND: &str = "decisions attempts";
    let (field, name) = match (&args.in_session, &args.at) {
        (Some(s), None) => ("in", s.as_str()),
        (None, Some(a)) => ("at", a.as_str()),
        _ => unreachable!("clap requires exactly one of --in and --at"),
    };
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid(field, format!("--{field} takes a session or anchor name")),
        );
    }
    if !chain::session_present(backend, name) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                field,
                format!("no session or anchor named '{name}' in the local store"),
            ),
        );
    }
    if let Some(r) = &args.result {
        if !attempts::RESULTS.contains(&r.as_str()) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "result",
                    format!("--result is one of {}", attempts::RESULTS.join(", ")),
                ),
            );
        }
    }
    if let Some(s) = &args.state {
        if !attempts::is_state_visit(s) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "state",
                    "--state is a state name, ':' and a visit number of 1 or more",
                ),
            );
        }
    }
    if let Some(q) = &args.question {
        let shaped = q.split_once('/').is_some_and(|(sid, did)| {
            store::is_target_id(sid) && crate::decisions::is_decision_id(did)
        });
        if !shaped {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "question",
                    "a question's identity is <raiser's session id>/<decision id>",
                ),
            );
        }
    }
    let position = if field == "in" {
        Position::In(name)
    } else {
        Position::At(name)
    };
    let filters = attempts::Filters {
        result: args.result.clone(),
        state: args.state.clone(),
        question: args.question.clone(),
        awaiting_review: args.awaiting_review,
    };
    println!(
        "{}",
        serde_json::to_string(&attempts::attempts(backend, &position, &filters))?
    );
    Ok(())
}

/// The flags `koto decisions copies` takes.
#[derive(Args, Debug, Clone, Default)]
pub struct CopiesArgs {
    /// The receiving session whose reserved area to read
    #[arg(long = "in", id = "in_session", value_name = "SESSION")]
    pub in_session: String,
    /// Only the child with this name or session id: the name is matched
    /// against the keys, reading no copy
    #[arg(long, value_name = "NAME_OR_ID")]
    pub child: Option<String>,
    /// Only records with this name (their question, label, what or key, or
    /// their record id), and the entries aimed at them
    #[arg(long, value_name = "NAME")]
    pub decision: Option<String>,
    /// Only records whose text, question content or aimed entries hold
    /// this text
    #[arg(long, value_name = "TEXT")]
    pub grep: Option<String>,
    /// Only records written at or after this time
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,
    /// Only records written before this time
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,
    /// Only records whose deciding session has this name or session id
    #[arg(long, value_name = "NAME_OR_ID")]
    pub decider: Option<String>,
    /// Only questions and needs still open, each with its inherit and
    /// dismiss command
    #[arg(long)]
    pub open: bool,
    /// Print the one copy at this key in full: record, question content,
    /// aimed entries and cited events
    #[arg(long, value_name = "KEY")]
    pub show: Option<String>,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

/// What a copy's inner levels say when it is carried.
const VOUCHED_NOTE: &str =
    "the levels inside this envelope are vouched for by the carrier, not checked by this reader";

fn holder_json(h: &crate::decisions::children::Holder) -> serde_json::Value {
    serde_json::json!({
        "prefix": h.prefix,
        "name": h.name,
        "session_id": h.session_id,
    })
}

/// What a mark capped at attested says in place of the reading it held.
/// The reading itself isn't named, so no part of a copy shows one stronger
/// than attested.
const CAPPED_NOTE: &str = "shown as attested: read through a copy";

/// What a part of a copy that isn't JSON says in its place.
const WITHHELD_NOTE: &str =
    "this part isn't JSON, so its marks can't be capped at attested; it isn't shown";

/// Cap one prompt mark at attested, with `provenance` ("original" or
/// "copy") as its source. A mark that held another reading gets the capped
/// note; whether it did is returned. A missing or null mark is left alone.
fn cap_mark(mark: &mut serde_json::Value, provenance: &str) -> bool {
    let held = match mark {
        serde_json::Value::Object(m) => m.get("value").and_then(|v| v.as_str()).map(str::to_string),
        serde_json::Value::String(s) => Some(s.clone()),
        _ => return false,
    };
    let stronger = held.as_deref() != Some("attested");
    let mut capped = serde_json::json!({"value": "attested", "source": provenance});
    if stronger {
        capped["capped"] = serde_json::json!(true);
        capped["note"] = serde_json::json!(CAPPED_NOTE);
    }
    *mark = capped;
    stronger
}

/// Cap every prompt mark in `part`, at any depth, at attested. A mark is
/// the writing host's own reading of a harness record this reader can't
/// check, so a person's answer read through `decisions copies` shows as
/// attested, never verified: in the record, the child's original, the
/// aimed entries and the cited events alike. Whether any mark was capped.
fn cap_marks(part: &mut serde_json::Value, provenance: &str) -> bool {
    let mut capped = false;
    match part {
        serde_json::Value::Object(o) => {
            if let Some(mark) = o.get_mut("prompt").and_then(|p| p.get_mut("mark")) {
                capped |= cap_mark(mark, provenance);
            }
            for v in o.values_mut() {
                capped |= cap_marks(v, provenance);
            }
        }
        serde_json::Value::Array(a) => {
            for v in a {
                capped |= cap_marks(v, provenance);
            }
        }
        _ => {}
    }
    capped
}

/// A part of a copy as shown: its stored text parsed back to JSON with
/// every mark capped, and whether one was. Text that isn't JSON is
/// withheld, since a mark inside it couldn't be capped.
fn shown_part(text: &str, provenance: &str) -> (serde_json::Value, bool) {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(mut v) => {
            let capped = cap_marks(&mut v, provenance);
            (v, capped)
        }
        Err(_) => (
            serde_json::json!({"withheld": true, "bytes": text.len(), "note": WITHHELD_NOTE}),
            false,
        ),
    }
}

/// The record a copy shows: the child's original while the child exists
/// and its original is JSON, the copy's record otherwise. Its source, the
/// record with its marks capped, and whether one was.
fn shown_record(
    backend: &Backend,
    b: &crate::decisions::children::Bundle,
) -> (&'static str, serde_json::Value, bool) {
    if let Some(text) = crate::decisions::children::original_in(backend, b) {
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) {
            let capped = cap_marks(&mut v, "original");
            return ("original", v, capped);
        }
    }
    let (v, capped) = shown_part(&b.record.body, "copy");
    ("copy", v, capped)
}

/// Which level the membership check covered: the child itself for a
/// direct copy, only the carrier for a carried envelope.
fn membership_of(a: &crate::decisions::children::Accepted) -> &'static str {
    match a.carried {
        None => "direct",
        Some(_) => "carrier",
    }
}

/// One accepted copy as `koto decisions copies` prints it. The child's
/// original is shown in place of the copy's record while the child exists.
fn copy_json(
    backend: &Backend,
    a: &crate::decisions::children::Accepted,
    item: Option<&crate::decisions::children::Item>,
    full: bool,
) -> serde_json::Value {
    use crate::decisions::children::{self, read::is_person_answer};
    let b = &a.bundle;
    let (source, record, _) = shown_record(backend, b);
    let mut out = serde_json::json!({
        "key": a.key,
        "kind": a.kind,
        "identity": a.identity,
        "child": holder_json(&a.child),
        "label": children::render_label(b),
        "decider": {
            "prefix": b.decider.prefix,
            "name": b.decider.name,
            "session_id": b.decider.session_id,
        },
        "record_id": b.record.id,
        "area": b.record.area,
        "koto_version": b.koto_version,
        "written_at": b.written_at,
        "first_copy_at": b.first_copy_at,
        "source": source,
        "record": record,
        "membership": membership_of(a),
    });
    if let Some(i) = item {
        if let Some(s) = i.standing {
            out["standing"] = serde_json::json!(s);
            out["open"] = serde_json::json!(i.open);
        }
    }
    if is_person_answer(&a.record) {
        out["person_answer"] = serde_json::json!("attested");
    }
    if let Some(c) = &a.carried {
        out["carried"] = serde_json::json!({
            "carrier": holder_json(&c.carrier),
            "vouched": c.vouched.iter().map(holder_json).collect::<Vec<_>>(),
            "note": VOUCHED_NOTE,
        });
    }
    if full {
        out["packets"] = serde_json::json!(b.packets);
        out["aimed"] = serde_json::Value::Array(
            b.aimed
                .iter()
                .map(|x| {
                    let (body, _) = shown_part(&x.body, "copy");
                    serde_json::json!({"area": x.area, "id": x.id, "body": body})
                })
                .collect(),
        );
        let mut events = serde_json::Value::Array(b.events.clone());
        cap_marks(&mut events, "copy");
        out["events"] = events;
    }
    out
}

fn refused_json(r: &crate::decisions::children::Refused) -> serde_json::Value {
    serde_json::json!({
        "key": r.key,
        "child": r.child.as_ref().map(|(p, n)| serde_json::json!({"prefix": p, "name": n})),
        "reason": r.reason,
    })
}

/// A record's one-line summary: kind, outcome, time and its question or
/// text, escaped.
fn copy_summary(body: &DecisionBody) -> String {
    let what = ["question", "what", "text", "reason"]
        .iter()
        .find_map(|f| body.subject.get(*f).and_then(|v| v.as_str()))
        .unwrap_or("");
    format!(
        "{} {} at {}: {}",
        shown(&body.kind),
        shown(&body.outcome),
        shown(&body.time),
        shown(what)
    )
}

fn print_copy_text(backend: &Backend, item: &crate::decisions::children::Item) {
    use crate::decisions::children::{self, read::is_person_answer};
    let a = &item.copy;
    let b = &a.bundle;
    let (from, _, capped) = shown_record(backend, b);
    let source = if from == "original" {
        "from the child's original"
    } else {
        "from the copy"
    };
    println!("  {}", a.key);
    println!("    {}", shown(&children::render_label(b)));
    println!(
        "    decider {} ({}), record {}, koto {}, {source}",
        shown(&b.decider.name),
        shown(&b.decider.session_id),
        b.record.id,
        shown(&b.koto_version)
    );
    let state = match item.standing {
        Some(s) if item.open && s != "open" => format!(" [{s}, open]"),
        Some(s) => format!(" [{s}]"),
        None => String::new(),
    };
    println!("    {}{state}", copy_summary(&a.record));
    if is_person_answer(&a.record) {
        println!("    person answer: attested");
    }
    if capped {
        println!("    {CAPPED_NOTE}");
    }
    match &a.carried {
        None => println!(
            "    membership: checked against this session's pointer to {}",
            shown(&a.child.name)
        ),
        Some(c) => {
            println!(
                "    membership: checked at the carrier {} ({}) only",
                shown(&c.carrier.name),
                shown(&c.carrier.session_id)
            );
            let levels: Vec<String> = c
                .vouched
                .iter()
                .map(|h| format!("{} ({})", shown(&h.name), shown(&h.session_id)))
                .collect();
            println!(
                "    vouched for by the carrier: {}; {VOUCHED_NOTE}",
                levels.join(", ")
            );
        }
    }
}

fn print_refused_text(title: &str, list: &[crate::decisions::children::Refused]) {
    println!("{title} ({}):", list.len());
    for r in list {
        println!("  {}: {}", r.key, r.reason);
    }
}

/// Refuse `decisions copies` with `code` at exit 3: the area or a pointer
/// couldn't be read, so nothing is shown as empty.
fn refuse_unread(message: String) -> ! {
    use crate::decisions::children::codes;
    exit_with_error_code(
        serde_json::json!({
            "error": message,
            "code": codes::COPIES_UNREAD,
            "command": "decisions copies",
        }),
        EXIT_INFRASTRUCTURE,
    )
}

/// `koto decisions copies --in <session>`: the copies the session's
/// children wrote into its reserved area, through the membership check.
/// Writes nothing.
pub fn handle_copies(backend: &Backend, args: &CopiesArgs) -> Result<()> {
    use crate::decisions::children::{self, codes as copy_codes, Filters, Refusal};
    const COMMAND: &str = "decisions copies";
    let name = args.in_session.as_str();
    if crate::discover::validate_workflow_name(name).is_err() {
        refuse(
            COMMAND,
            &DecisionError::invalid("in", "--in takes a session name"),
        );
    }
    if !chain::session_present(backend, name) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "in",
                format!("no session named '{name}' in the local store"),
            ),
        );
    }

    if let Some(key) = &args.show {
        let why = match children::read_copy_in(backend, name, key) {
            Ok(a) => Ok(a),
            Err(Refusal::Unread(e)) => {
                refuse_unread(format!("the copy at {} can't be checked: {e}", shown(key)))
            }
            Err(Refusal::Invalid(e)) => Err(e.to_string()),
            Err(Refusal::Unreadable(e) | Refusal::Unlinked(e)) => Err(e),
        };
        let a = match why {
            Ok(a) => a,
            Err(e) => refuse(
                COMMAND,
                &DecisionError::new(
                    copy_codes::COPY_NOT_ACCEPTED,
                    format!("the copy at {} isn't accepted: {e}", shown(key)),
                ),
            ),
        };
        let doc = copy_json(backend, &a, None, true);
        if args.json {
            println!("{}", serde_json::to_string(&doc)?);
        } else {
            print_copy_text(
                backend,
                &children::Item {
                    copy: a,
                    standing: None,
                    open: false,
                },
            );
            println!("{}", serde_json::to_string_pretty(&doc)?);
        }
        return Ok(());
    }

    let mut copies = match children::enumerate_in(backend, name, args.child.as_deref()) {
        Ok(c) => c,
        Err(e) => refuse_unread(format!("the reserved area of '{name}' can't be read: {e}")),
    };
    Filters {
        decision: args.decision.clone(),
        decider: args.decider.clone(),
        grep: args.grep.clone(),
        since: args.since.clone(),
        until: args.until.clone(),
    }
    .apply(&mut copies);

    if args.open {
        let mut items = Vec::new();
        for i in copies.accepted.iter().filter(|i| i.open) {
            items.push((
                i.copy.identity.clone(),
                &i.copy.child,
                &i.copy.record,
                false,
                vec![i.copy.key.clone()],
            ));
        }
        for c in copies.conflicting.iter().filter(|c| c.question) {
            items.push((
                c.identity.clone(),
                &c.child,
                &c.copies[0].record,
                true,
                c.copies.iter().map(|a| a.key.clone()).collect(),
            ));
        }
        if args.json {
            let list: Vec<serde_json::Value> = items
                .iter()
                .map(|(identity, child, record, conflicting, keys)| {
                    let (inherit, dismiss) =
                        crate::decisions::children::orphaned::settle_commands(identity, name);
                    serde_json::json!({
                        "identity": identity,
                        "child": holder_json(child),
                        "decider": record.session.name,
                        "question": record.subject.get("question"),
                        "conflicting": conflicting,
                        "keys": keys,
                        "inherit": inherit,
                        "dismiss": dismiss,
                    })
                })
                .collect();
            let doc = serde_json::json!({
                "v": 1,
                "session": name,
                "items": list,
                "unread": copies.unread.iter().map(refused_json).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string(&doc)?);
        } else {
            println!("open items in '{name}' ({}):", items.len());
            for (identity, child, record, conflicting, _) in &items {
                let mark = if *conflicting { ", conflicting" } else { "" };
                println!(
                    "  {identity}  child {}{mark}: {}",
                    shown(&child.name),
                    copy_summary(record)
                );
                let (inherit, dismiss) =
                    crate::decisions::children::orphaned::settle_commands(identity, name);
                println!("    {inherit}");
                println!("    {dismiss}");
            }
            print_refused_text("unread", &copies.unread);
        }
        return Ok(());
    }

    let missing = copies.may_be_missing();
    if args.json {
        let doc = serde_json::json!({
            "v": 1,
            "session": name,
            "accepted": copies
                .accepted
                .iter()
                .map(|i| copy_json(backend, &i.copy, Some(i), false))
                .collect::<Vec<_>>(),
            "conflicting": copies
                .conflicting
                .iter()
                .map(|c| serde_json::json!({
                    "identity": c.identity,
                    "child": holder_json(&c.child),
                    "question": c.question,
                    "open": c.question,
                    "keys": c.copies.iter().map(|a| a.key.clone()).collect::<Vec<_>>(),
                    "copies": c
                        .copies
                        .iter()
                        .map(|a| copy_json(backend, a, None, false))
                        .collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
            "unlinked": copies.unlinked.iter().map(refused_json).collect::<Vec<_>>(),
            "unread": copies.unread.iter().map(refused_json).collect::<Vec<_>>(),
            "unreadable": copies.unreadable.iter().map(refused_json).collect::<Vec<_>>(),
            "invalid": copies.invalid.iter().map(refused_json).collect::<Vec<_>>(),
            "missing": missing
                .iter()
                .map(|m| serde_json::json!({
                    "child": {"prefix": m.child.0, "name": m.child.1},
                    "decider": m.decider,
                    "decider_session_id": m.decider_session_id,
                    "first_copy_at": m.first_copy_at,
                    "earliest_record": m.earliest,
                    "line": m.line(),
                }))
                .collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&doc)?);
        return Ok(());
    }

    println!("copies in '{name}'");
    println!("accepted ({}):", copies.accepted.len());
    for item in &copies.accepted {
        print_copy_text(backend, item);
    }
    for m in &missing {
        println!(
            "child {} (decider {}): {}",
            shown(&m.child.1),
            shown(&m.decider),
            shown(&m.line())
        );
    }
    println!("conflicting ({}):", copies.conflicting.len());
    for c in &copies.conflicting {
        let open = if c.question { " [open]" } else { "" };
        println!("  {}  child {}{open}", c.identity, shown(&c.child.name));
        for a in &c.copies {
            println!("    {}", a.key);
            println!("      {}", shown(&children::render_label(&a.bundle)));
        }
    }
    print_refused_text("unlinked", &copies.unlinked);
    print_refused_text("unread", &copies.unread);
    print_refused_text("unreadable", &copies.unreadable);
    print_refused_text("invalid", &copies.invalid);
    Ok(())
}
