//! `koto decisions carry`, `moot` and `settle-on-intent`: the lifecycle
//! entries a question can get besides an answer or a pass-up.
//!
//! Each is aimed at the question as an answer is, by the raiser's session
//! name and the escalation's id, and recorded in the session named by
//! `--in`, in its `koto/aimed/<raiser's session id>/`. koto stamps the
//! writer (`written_by`) from that session's own place on the fleet tree;
//! no argument names it.
//!
//! The shape of each entry is checked here, and a refusal writes nothing.
//! Who may write which kind is checked on read, by the same rule every read
//! applies ([`crate::decisions::questions::lifecycle_rule`]): an entry from
//! a writer the rule doesn't allow is written, then read as an anomaly that
//! leaves the question open. The one tree rule checked here as well is a
//! carry's destination, which must be in the raiser's tree or be the
//! dispatcher the raiser's own link names
//! ([`crate::decisions::route::carry_reach`]): a carry anywhere else would
//! read as an anomaly that moves nothing.
//!
//! The question and what is aimed at it are read with a bounded index
//! ([`Index::bounded`]): the raiser, the writer and the sessions holding a
//! record aimed at the raiser, never every session in the store.

use anyhow::Result;
use clap::Args;

use super::decisions::{refuse, require_session};
use crate::decisions::body::{self, DecisionBody, Recipient, Request, Target};
use crate::decisions::decider::{self, Flags, Observed};
use crate::decisions::read::Entry;
use crate::decisions::standing::{self, Index, QuestionIndex};
use crate::decisions::store::Area;
use crate::decisions::{chain, codes, questions, store, DecisionError, FORMAT_VERSION};
use crate::session::Backend;

/// The flags `carry` takes beyond the question's session and id.
#[derive(Args, Debug, Clone, Default)]
pub struct CarryArgs {
    /// The session the carry is recorded in
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// The new holder: session:<name> or anchor:<name>, in the raiser's
    /// fleet tree
    #[arg(long)]
    pub to: Option<String>,
    /// Why the question moves
    #[arg(long)]
    pub reason: Option<String>,
    #[command(flatten)]
    pub writer: WriterArgs,
}

/// The flags `moot` takes beyond the question's session and id.
#[derive(Args, Debug, Clone, Default)]
pub struct MootArgs {
    /// The session the moot is recorded in
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// Why the question no longer needs an answer
    #[arg(long)]
    pub reason: Option<String>,
    /// The question that replaces it, by identity <raiser's session
    /// id>/<decision id>
    #[arg(long = "superseded-by", value_name = "IDENTITY")]
    pub superseded_by: Option<String>,
    #[command(flatten)]
    pub writer: WriterArgs,
}

/// The flags `settle-on-intent` takes beyond the question's session and id.
#[derive(Args, Debug, Clone, Default)]
pub struct IntentArgs {
    /// The session the settle is recorded in: the root of the question's
    /// fleet tree
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// The owner's words the question is settled on, as relayed
    #[arg(long)]
    pub words: Option<String>,
    /// Where the words can be read: a link to the message or record
    #[arg(long = "source-link", value_name = "LINK")]
    pub source_link: Option<String>,
    #[command(flatten)]
    pub writer: WriterArgs,
}

/// Who wrote a lifecycle entry, as `decisions readdress` takes it. The
/// writer's place on the fleet tree (`written_by`) is never among these:
/// koto resolves it.
#[derive(Args, Debug, Clone, Default)]
pub struct WriterArgs {
    /// Who wrote it: session. A person's word reaches the record through a
    /// session, as `settle-on-intent` relays it
    #[arg(long)]
    pub by: Option<String>,
    /// The agent within the recording session that wrote it
    #[arg(long)]
    pub agent: Option<String>,
    /// The run mode: attended, unattended or unknown
    #[arg(long = "run-mode")]
    pub run_mode: Option<String>,
}

/// What a lifecycle command writes, once its flags are checked.
struct Lifecycle {
    command: &'static str,
    kind: &'static str,
    in_session: String,
    fields: Vec<(String, String)>,
    /// For a carry, its destination.
    to: Option<Recipient>,
    writer: WriterArgs,
}

/// `koto decisions carry <session> <id> --in <s> --to <holder> --reason <r>`.
pub fn handle_carry(backend: &Backend, name: &str, id: &str, args: CarryArgs) -> Result<()> {
    const COMMAND: &str = "decisions carry";
    let to_text = required(
        COMMAND,
        "to",
        args.to.as_deref(),
        "a carry needs --to naming the new holder",
    );
    let reason = required(
        COMMAND,
        "reason",
        args.reason.as_deref(),
        "a carry needs --reason saying why",
    );
    let to = Recipient::parse(&to_text);
    if !matches!(to, Recipient::Session(_) | Recipient::Anchor(_)) {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "to",
                format!(
                    "--to takes the new holder as session:<name> or anchor:<name>; got '{to_text}'"
                ),
            ),
        );
    }
    write(
        backend,
        name,
        id,
        Lifecycle {
            command: COMMAND,
            kind: "carried",
            in_session: args.in_session,
            fields: vec![("to".to_string(), to_text), ("reason".to_string(), reason)],
            to: Some(to),
            writer: args.writer,
        },
    )
}

/// `koto decisions moot <session> <id> --in <s> --reason <r>
/// [--superseded-by <identity>]`.
pub fn handle_moot(backend: &Backend, name: &str, id: &str, args: MootArgs) -> Result<()> {
    const COMMAND: &str = "decisions moot";
    let reason = required(
        COMMAND,
        "reason",
        args.reason.as_deref(),
        "a moot needs --reason saying why the question no longer needs an answer",
    );
    let mut fields = vec![("reason".to_string(), reason)];
    if let Some(s) = args.superseded_by {
        if !body::is_identity(&s) {
            refuse(
                COMMAND,
                &DecisionError::invalid(
                    "superseded-by",
                    format!(
                        "--superseded-by takes a question's identity, <raiser's session \
                         id>/<decision id>; got '{s}'"
                    ),
                ),
            );
        }
        fields.push(("superseded_by".to_string(), s));
    }
    write(
        backend,
        name,
        id,
        Lifecycle {
            command: COMMAND,
            kind: "moot",
            in_session: args.in_session,
            fields,
            to: None,
            writer: args.writer,
        },
    )
}

/// `koto decisions settle-on-intent <session> <id> --in <s> --words <w>
/// --source-link <link>`.
pub fn handle_settle_on_intent(
    backend: &Backend,
    name: &str,
    id: &str,
    args: IntentArgs,
) -> Result<()> {
    const COMMAND: &str = "decisions settle-on-intent";
    let words = required(
        COMMAND,
        "words",
        args.words.as_deref(),
        "a settle on intent needs --words, the owner's words it rests on",
    );
    let link = required(
        COMMAND,
        "source-link",
        args.source_link.as_deref(),
        "a settle on intent needs --source-link, where the owner's words can be read",
    );
    write(
        backend,
        name,
        id,
        Lifecycle {
            command: COMMAND,
            kind: "settled-on-intent",
            in_session: args.in_session,
            fields: vec![
                ("words".to_string(), words),
                ("source_link".to_string(), link),
            ],
            to: None,
            writer: args.writer,
        },
    )
}

/// The flag's value, or a refusal naming it.
fn required(command: &str, flag: &str, value: Option<&str>, message: &str) -> String {
    match value {
        Some(v) if !v.trim().is_empty() => v.to_string(),
        _ => refuse(command, &DecisionError::invalid(flag, message)),
    }
}

fn write(backend: &Backend, name: &str, id: &str, l: Lifecycle) -> Result<()> {
    let command = l.command;
    if !crate::decisions::is_decision_id(id) {
        refuse(
            command,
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
            command,
            &DecisionError::invalid("session", "the question's session isn't a session name"),
        );
    }
    for (field, value) in &l.fields {
        if value.len() > body::MAX_REASON_BYTES {
            refuse(
                command,
                &DecisionError::invalid(
                    &field.replace('_', "-"),
                    format!(
                        "--{} is larger than {} bytes",
                        field.replace('_', "-"),
                        body::MAX_REASON_BYTES
                    ),
                ),
            );
        }
    }
    if l.writer
        .by
        .as_deref()
        .is_some_and(|b| b.starts_with("person:"))
    {
        refuse(
            command,
            &DecisionError::invalid(
                "by",
                format!(
                    "a '{}' entry is written by a session, never by a person: pass --by session",
                    l.kind
                ),
            ),
        );
    }
    let recorder = l.in_session.clone();
    require_session(backend, &recorder, command);

    // Where the raiser is: this host's store, else the bucket, under the
    // prefixes of the writer's chain or down the tree below its places.
    let near = questions::chain_places(backend, &recorder);
    let remote_place = match backend {
        Backend::Cloud(cloud) if !crate::session::SessionBackend::exists(cloud.local(), name) => {
            crate::decisions::route::StoreReads::new(backend)
                .locate_below(name, &near)
                .ok()
                .flatten()
        }
        _ => None,
    };
    let remote_read = || {
        let place = remote_place.as_ref()?;
        Some(remote_index(backend, place, &recorder).unwrap_or_else(|e| {
            refuse(
                command,
                &DecisionError::new(
                    codes::DECISION_NOT_FOUND,
                    format!("'{name}' couldn't be read from the bucket: {e}"),
                ),
            )
        }))
    };
    let first = remote_read();

    // The question, from the raiser's local copy, else the bucket's.
    let entries = match &first {
        Some((_, raiser_entries)) => raiser_entries.clone(),
        None => {
            let mut entries = crate::decisions::read::read_session_with(backend, name, false);
            if !entries
                .iter()
                .any(|e| matches!(e, Entry::Decision(b) if b.id == id))
            {
                entries = crate::decisions::read::read_session_with(backend, name, true);
            }
            entries
        }
    };
    let found = entries.iter().find(|e| match e {
        Entry::Decision(b) => b.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let question = match found {
        None => refuse(
            command,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!("'{name}' holds no decision {id}"),
            ),
        ),
        Some(Entry::Unreadable { reason, .. }) => refuse(
            command,
            &DecisionError::invalid(
                "id",
                format!("decision {id} in '{name}' can't be read: {reason}"),
            ),
        ),
        Some(Entry::Decision(b)) => (**b).clone(),
    };
    if question.kind != "escalate" || !questions::is_question(&question) {
        refuse(
            command,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' isn't a question: only an 'escalate' with a typed \
                     recipient takes a '{}' entry",
                    l.kind
                ),
            ),
        );
    }
    let sid = question.session.id.clone();
    let bounded = || {
        Index::bounded(
            backend,
            &[name.to_string(), recorder.clone()],
            std::slice::from_ref(&sid),
        )
    };
    let index = match first {
        Some((index, _)) => index,
        None => bounded(),
    };
    let status = index.status(&question);
    if status != "in-effect" {
        refuse(
            command,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' reads '{status}', and only a question in effect \
                     takes a '{}' entry",
                    l.kind
                ),
            ),
        );
    }
    let placed = questions::Placed {
        backend,
        near: near.iter().cloned().chain(remote_place.clone()).collect(),
    };
    let runs = questions::Runs::new(&placed);
    let resolution = questions::resolve(&index, &runs, &question);
    if let Some(c) = resolution.in_effect {
        refuse(
            command,
            &DecisionError::invalid(
                "id",
                format!(
                    "decision {id} in '{name}' is already closed ({}): entry in effect {}:{}",
                    questions::standing_kind(&resolution),
                    c.session.name,
                    c.id
                ),
            ),
        );
    }
    let current = resolution
        .current()
        .cloned()
        .expect("a question has a typed recipient");

    let mut fields = l.fields.clone();
    if let Some(to) = &l.to {
        if to == &current {
            refuse(
                command,
                &DecisionError::invalid(
                    "to",
                    format!(
                        "decision {id} in '{name}' already waits on '{}'",
                        questions::label(to)
                    ),
                ),
            );
        }
        let (Recipient::Session(holder) | Recipient::Anchor(holder)) = to else {
            unreachable!("checked when the flags were read")
        };
        match runs.carry_reach(name, holder) {
            questions::CarryReach::Accepted => {}
            questions::CarryReach::Outside => refuse(
                command,
                &DecisionError::new(
                    codes::RECIPIENT_OUTSIDE_TREE,
                    format!(
                        "'{holder}' is outside the fleet tree of '{name}', which raised the \
                         question, and isn't the dispatcher its own link records, so the \
                         question can't be carried there; nothing was written"
                    ),
                ),
            ),
            // A raise whose lookup fails is refused with the same code and
            // exit.
            questions::CarryReach::Unreadable(why) => super::exit_with_error_code(
                serde_json::json!({
                    "error": format!(
                        "whether a question '{name}' raised can be carried to '{holder}' \
                         couldn't be read: {why}; nothing was written"
                    ),
                    "code": codes::ROUTING_UNREADABLE,
                    "command": command,
                    "field": "to",
                }),
                super::EXIT_INFRASTRUCTURE,
            ),
        }
        fields.push(("from".to_string(), questions::label(&current)));
    }

    let written_by = crate::decisions::route::writer_anchor(backend, &recorder);
    // A carry its writer may make because its run took over an anchor on
    // the raiser's chain says so, so it keeps counting whatever the lane
    // does later (koto#1007).
    // Looked for only when neither the recorder nor the writer is the
    // raiser, continues it, or holds a place on its chain: the takeover
    // read lists the whole store.
    let standing_already = || {
        let mut stands = runs.stands_for(&recorder);
        stands.extend(runs.stands_for(&written_by));
        let tree = runs.raiser_tree(name);
        stands.iter().any(|w| {
            w == name
                || tree
                    .as_ref()
                    .is_some_and(|t| &t.position == w || t.above.contains(w))
        })
    };
    if l.kind == "carried" && !standing_already() {
        let took = runs.raiser_tree(name).and_then(|t| {
            std::iter::once(t.position.clone())
                .chain(t.above.iter().cloned())
                .find(|p| runs.took_over(&written_by, p))
        });
        if let Some(anchor) = took {
            fields.push((questions::STOOD_FOR.to_string(), format!("anchor:{anchor}")));
        }
    }
    if l.kind == "settled-on-intent" {
        fields.push(("at".to_string(), crate::engine::types::now_iso8601()));
        fields.push(("relayed_by".to_string(), written_by.clone()));
    }
    let mut subject_pairs = vec![
        ("session".to_string(), name.to_string()),
        ("id".to_string(), id.to_string()),
    ];
    subject_pairs.extend(fields);
    let req = Request {
        kind: l.kind.to_string(),
        outcome: l.kind.to_string(),
        subject: subject_pairs,
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: None,
        tool_call: None,
        need: None,
    };
    let subject = body::validate(&req).unwrap_or_else(|e| refuse(command, &e));

    let flags = Flags {
        by: l.writer.by.clone(),
        surface: None,
        link: None,
        agent: l.writer.agent.clone(),
        run_mode: l.writer.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let decider =
        decider::resolve(&recorder, &flags, &observed).unwrap_or_else(|e| refuse(command, &e));
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(command, &e));
    let target = Target {
        name: name.to_string(),
        id: sid.clone(),
        decision: id.to_string(),
    };
    standing::settle(backend, &recorder);
    let stamp = standing::stamp(backend, &recorder).unwrap_or_else(|e| refuse(command, &e));
    let authority = decider::authority(
        backend,
        &decider,
        observed.anchor.as_deref(),
        chain::dispatcher(backend, &recorder),
        run_mode,
    );
    let chain = chain::snapshot(backend, &recorder);
    let written = store::write_in(backend, &recorder, &Area::Aimed(sid.clone()), |aid| {
        Ok(DecisionBody {
            v: FORMAT_VERSION,
            id: aid.to_string(),
            session: stamp.session.clone(),
            time: crate::engine::types::now_iso8601(),
            state: stamp.state.clone(),
            log_seq: stamp.log_seq,
            kind: l.kind.to_string(),
            outcome: l.kind.to_string(),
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
            written_by: Some(written_by.clone()),
        })
    })
    .unwrap_or_else(|e| refuse(command, &e));

    // A carried question waits on its new holder now: ring it, after the
    // write. The previous holder isn't rung.
    if let Some(to) = &l.to {
        super::decisions::ring_addressee(backend, to);
    }

    // Judged as every read will judge it, from the same bounded reads,
    // which now hold the entry.
    let index = match remote_read() {
        Some((index, _)) => index,
        None => bounded(),
    };
    let anomaly = questions::lifecycle_rule(&index, &runs, &question, &written);
    let mut out = serde_json::json!({
        "v": FORMAT_VERSION,
        "session": recorder,
        "id": written.id,
        "status": "in-effect",
        "question": questions::identity(&question),
        "counts": anomaly.is_none(),
        "decision": written,
    });
    if let Some(reason) = anomaly {
        out["anomaly"] = serde_json::json!({
            "writer": written_by,
            "kind": l.kind,
            "reason": reason,
        });
    }
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

/// The index a write reads when the question's raiser is on another
/// machine, at `place` in the bucket
/// ([`crate::decisions::fleet::remote_question_sessions`]), with the
/// raiser's entries.
fn remote_index(
    backend: &Backend,
    place: &crate::decisions::route::Place,
    recorder: &str,
) -> std::result::Result<(Index, Vec<Entry>), String> {
    let Backend::Cloud(cloud) = backend else {
        return Err("this store has no bucket".to_string());
    };
    let (sessions, _) = crate::decisions::fleet::remote_question_sessions(
        cloud,
        backend,
        place,
        &[recorder.to_string()],
    )?;
    let raiser = sessions.get(&place.name).cloned().unwrap_or_default();
    let mut cutoffs = std::collections::BTreeMap::new();
    for s in sessions.keys() {
        let ctx = crate::session::SessionBackend::session_dir(backend, s).join("ctx");
        if let Ok(Some(m)) = crate::decisions::marker::read(&ctx) {
            cutoffs.insert(
                crate::decisions::read::fence_key(backend, s),
                m.decisions_through,
            );
        }
    }
    Ok((Index::from_sessions_cut(sessions, cutoffs), raiser))
}
