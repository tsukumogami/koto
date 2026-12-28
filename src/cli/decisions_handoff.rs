//! `koto decisions inherit` and `dismiss`: a parent takes over or closes a
//! child's open question or need (DESIGN-teardown-handoff.md, Decision 2).
//!
//! Both address the original by identity, `<raiser's session id>/<decision
//! id>`, the one address that survives the child. The original is read
//! from the child's store while this host holds it, under whatever name it
//! has now, and otherwise from an accepted copy in the recorder's reserved
//! area. Both close it with a `moot`
//! aimed at it, so every reader already knows how they close a question;
//! the moot carries a `disposition` that makes it final, and the audit
//! fields `responsible` and `released`.
//!
//! Every check runs before anything is written, in this order: the same
//! act already done (print it, exit 0), closed some other way, the
//! responsible session, and not still deciding. Each command judges the
//! question again after writing: a losing inherit withdraws its own new
//! item, and a losing dismiss leaves an inert moot.

use std::collections::BTreeMap;

use anyhow::Result;
use clap::Args;
use serde_json::{json, Value};

use super::decisions::{refuse, require_session};
use super::decisions_lifecycle::WriterArgs;
use crate::decisions::body::{self, DecisionBody, Recipient, Target};
use crate::decisions::children::read as copies;
use crate::decisions::children::settlers::responsible_for_copied;
use crate::decisions::children::whereabouts::{self, PushedRun};
use crate::decisions::decider::{self, Flags, Observed};
use crate::decisions::read::Entry;
use crate::decisions::route::{self, Place, Responsible, StoreReads, TreeReads};
use crate::decisions::standing::{self, Index, QuestionIndex};
use crate::decisions::store::{self, Area, Step};
use crate::decisions::{chain, codes, packets, questions, typed, DecisionError, FORMAT_VERSION};
use crate::session::continues_bucket::BucketReads;
use crate::session::{Backend, SessionBackend};

/// The cap on the history an inherit freezes at `koto/adopted/<id>`.
pub const MAX_ADOPTED_BYTES: usize = 64 * 1024;

/// The context key of an adopted item's frozen history.
pub fn adopted_key(id: &str) -> String {
    format!("koto/adopted/{id}")
}

/// The dispositions `dismiss` takes. `inherited` is written only by
/// `inherit`.
pub const DISPOSITIONS: &[&str] = &["obsolete", "duplicate", "answered_elsewhere", "invalid"];

/// The disposition `inherit` writes.
pub const INHERITED: &str = "inherited";

/// The flags `inherit` takes beyond the identity.
#[derive(Args, Debug, Clone, Default)]
pub struct InheritArgs {
    /// The session that takes the item over
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// The owner ended the child's run: release it while it still runs
    #[arg(long = "owner-ended")]
    pub owner_ended: bool,
    #[command(flatten)]
    pub writer: WriterArgs,
}

/// The flags `dismiss` takes beyond the identity.
#[derive(Args, Debug, Clone, Default)]
pub struct DismissArgs {
    /// The session that closes the item
    #[arg(long = "in", value_name = "SESSION", required = true)]
    pub in_session: String,
    /// Why it needs no answer: obsolete, duplicate, answered_elsewhere or
    /// invalid
    #[arg(long)]
    pub disposition: Option<String>,
    /// What makes it so
    #[arg(long)]
    pub reason: Option<String>,
    /// The owner ended the child's run: release it while it still runs
    #[arg(long = "owner-ended")]
    pub owner_ended: bool,
    #[command(flatten)]
    pub writer: WriterArgs,
}

/// Which act runs.
enum Act {
    Inherit,
    Dismiss { disposition: String, reason: String },
}

impl Act {
    fn command(&self) -> &'static str {
        match self {
            Act::Inherit => "decisions inherit",
            Act::Dismiss { .. } => "decisions dismiss",
        }
    }
}

/// `koto decisions inherit <identity> --in <session> [--owner-ended]`.
pub fn handle_inherit(backend: &Backend, identity: &str, args: InheritArgs) -> Result<()> {
    run(
        backend,
        identity,
        &args.in_session,
        args.owner_ended,
        &args.writer,
        Act::Inherit,
    )
}

/// `koto decisions dismiss <identity> --in <session> --disposition <d>
/// --reason <r> [--owner-ended]`.
pub fn handle_dismiss(backend: &Backend, identity: &str, args: DismissArgs) -> Result<()> {
    const COMMAND: &str = "decisions dismiss";
    let disposition = match args.disposition.as_deref().map(str::trim) {
        Some(d) if DISPOSITIONS.contains(&d) => d.to_string(),
        Some(d) if d == INHERITED => refuse(
            COMMAND,
            &DecisionError::invalid(
                "disposition",
                "'inherited' is written only by `koto decisions inherit`",
            ),
        ),
        Some(d) => refuse(
            COMMAND,
            &DecisionError::invalid(
                "disposition",
                format!(
                    "--disposition takes one of {}; got '{d}'",
                    DISPOSITIONS.join(", ")
                ),
            ),
        ),
        None => refuse(
            COMMAND,
            &DecisionError::invalid(
                "disposition",
                format!(
                    "a dismissal needs --disposition, one of {}",
                    DISPOSITIONS.join(", ")
                ),
            ),
        ),
    };
    let reason = match args.reason.as_deref() {
        Some(r) if !r.trim().is_empty() => r.to_string(),
        _ => refuse(
            COMMAND,
            &DecisionError::invalid("reason", "a dismissal needs --reason saying why"),
        ),
    };
    if reason.len() > body::MAX_REASON_BYTES {
        refuse(
            COMMAND,
            &DecisionError::invalid(
                "reason",
                format!("--reason is larger than {} bytes", body::MAX_REASON_BYTES),
            ),
        );
    }
    run(
        backend,
        identity,
        &args.in_session,
        args.owner_ended,
        &args.writer,
        Act::Dismiss {
            disposition,
            reason,
        },
    )
}

/// Where the original was read from.
enum Source {
    /// The child's own store, under this name.
    Live(String),
    /// An accepted copy in the recorder's reserved area: this host doesn't
    /// hold the child.
    Copy {
        item: Box<copies::Item>,
        /// Where the bucket holds the child; `None` when it's gone.
        child: Option<Place>,
    },
}

/// The reads the original is judged by, taken again after a write.
enum Reads<'a> {
    Live {
        index: Index,
        placed: questions::Placed<'a>,
    },
    Copy(copies::CopyReads<'a>),
}

impl<'a> Reads<'a> {
    fn take(backend: &'a Backend, source: &Source, recorder: &str, sid: &str) -> Self {
        match source {
            Source::Live(name) => Reads::Live {
                index: Index::bounded(
                    backend,
                    &[name.clone(), recorder.to_string()],
                    &[sid.to_string()],
                ),
                placed: questions::Placed {
                    backend,
                    near: questions::chain_places(backend, recorder),
                },
            },
            Source::Copy { item, .. } => {
                Reads::Copy(copies::copy_reads(backend, recorder, &item.copy))
            }
        }
    }

    /// The original's resolution, as owned facts: what is in effect (if
    /// anything) and the recipient it waits on.
    fn judge(&self, question: &DecisionBody) -> Judged {
        let (index, runs) = match self {
            Reads::Live { index, placed } => (index, questions::Runs::new(placed)),
            Reads::Copy(c) => (&c.index, c.runs()),
        };
        let r = questions::resolve(index, &runs, question);
        Judged {
            in_effect: r.in_effect.cloned(),
            kind: questions::standing_kind(&r).to_string(),
            current: r.current().cloned(),
        }
    }
}

/// What a resolution said, owned.
struct Judged {
    in_effect: Option<DecisionBody>,
    kind: String,
    current: Option<Recipient>,
}

fn run(
    backend: &Backend,
    identity: &str,
    recorder: &str,
    owner_ended: bool,
    writer: &WriterArgs,
    act: Act,
) -> Result<()> {
    let command = act.command();
    let Some((sid, did)) = identity
        .split_once('/')
        .filter(|(s, d)| store::is_target_id(s) && crate::decisions::is_decision_id(d))
    else {
        refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "'{identity}' isn't a question's identity: <raiser's session id>/<decision id>"
                ),
            ),
        )
    };
    require_session(backend, recorder, command);

    // The original: from the child's own store while it exists, else from
    // an accepted copy.
    let (source, question) = locate(backend, recorder, sid, did, identity, command);
    if question.kind != "escalate" || !questions::is_question(&question) {
        refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "decision {identity} is a '{}' with no typed recipient, or not an \
                     'escalate', so it isn't a question or a need",
                    question.kind
                ),
            ),
        );
    }
    let child = question.session.name.clone();
    // The name the child has now: a rename leaves the old one in its record.
    let child_now = match &source {
        Source::Live(name) => name.clone(),
        Source::Copy { child: Some(p), .. } => p.name.clone(),
        Source::Copy { child: None, .. } => child.clone(),
    };

    // 1. The same act already done, in the recorder's own store.
    let own = crate::decisions::read::read_session(backend, recorder);
    let earlier = same_act(&own, &act, sid, did, identity);
    if let Some(Earlier::Done(item, moot)) = &earlier {
        let (lost, overtaken) = standing(backend, &source, recorder, sid, &question, moot);
        let standing = Standing {
            lost_to: lost.as_ref(),
            overtaken_by: overtaken.as_ref(),
        };
        print_result(
            recorder,
            identity,
            &act,
            item.as_ref(),
            moot,
            standing,
            true,
        )?;
        return Ok(());
    }
    let repair_item = match earlier {
        Some(Earlier::ItemOnly(item)) => Some(item),
        _ => None,
    };

    // 2. Closed some other way.
    let reads = Reads::take(backend, &source, recorder, sid);
    let judged = reads.judge(&question);
    // A debug build's race tests hide the other close from this check, as a
    // session that judged before the other wrote would have seen it.
    let hidden = super::decisions::fault("handoff_closed_unseen");
    if let Some(c) = judged.in_effect.as_ref().filter(|_| !hidden) {
        let how = questions::subject_str(c, "disposition")
            .map(|d| format!("disposition {d}"))
            .unwrap_or_else(|| format!("kind {}", judged.kind));
        refuse(
            command,
            &DecisionError::new(
                codes::INVALID_DECISION,
                format!(
                    "{identity} is already closed by {}:{} ({how}); nothing was written",
                    c.session.name, c.id
                ),
            ),
        );
    }

    // 3. The responsible session.
    let responsible = check_responsible(backend, &source, &child_now, recorder, identity, command);

    // 4. Not still deciding.
    let released = check_released(backend, &source, &child_now, owner_ended, identity, command);

    // The writes.
    let flags = Flags {
        by: writer.by.clone(),
        surface: None,
        link: None,
        agent: writer.agent.clone(),
        run_mode: writer.run_mode.clone(),
    };
    let observed = Observed::from_env(backend);
    let decider =
        decider::resolve(recorder, &flags, &observed).unwrap_or_else(|e| refuse(command, &e));
    // Taking over or closing a child's item is a session's act: a person's
    // word on the question is an answer, given with `decisions answer`.
    if matches!(decider, decider::Decider::Person { .. }) {
        refuse(
            command,
            &DecisionError::invalid(
                "by",
                "an inherit or a dismissal is a session's: pass --by session, or answer the \
                 question with `koto decisions answer`",
            ),
        );
    }
    let run_mode = decider::run_mode(&flags, &observed).unwrap_or_else(|e| refuse(command, &e));
    standing::settle(backend, recorder);
    let stamp = standing::stamp(backend, recorder).unwrap_or_else(|e| refuse(command, &e));
    let authority = decider::authority(
        backend,
        &decider,
        observed.anchor.as_deref(),
        chain::dispatcher(backend, recorder),
        run_mode,
    );
    let chain = chain::snapshot(backend, recorder);
    let written_by = route::writer_anchor(backend, recorder);
    let (stamp_r, decider_r, authority_r, chain_r, written_by_r) =
        (&stamp, &decider, &authority, &chain, &written_by);
    let skeleton =
        move |kind: &'static str, subject: BTreeMap<String, Value>, target: Option<Target>| {
            move |id: &str| DecisionBody {
                v: FORMAT_VERSION,
                id: id.to_string(),
                session: stamp_r.session.clone(),
                time: crate::engine::types::now_iso8601(),
                state: stamp_r.state.clone(),
                log_seq: stamp_r.log_seq,
                kind: kind.to_string(),
                outcome: outcome_of(kind).to_string(),
                subject,
                decider: decider_r.clone(),
                authority: authority_r.clone(),
                chain: chain_r.clone(),
                basis: Vec::new(),
                evidence: Vec::new(),
                reason: None,
                tool_call: None,
                target,
                standing: None,
                path: None,
                compensating: None,
                replacement: None,
                refusal: None,
                prompt: None,
                attestation: None,
                unsigned: None,
                raised_in: None,
                written_by: Some(written_by_r.clone()),
            }
        };
    let target = Target {
        name: child.clone(),
        id: sid.to_string(),
        decision: did.to_string(),
    };
    let moot_subject = |superseded_by: Option<String>| -> BTreeMap<String, Value> {
        let mut pairs = vec![
            ("session".to_string(), child.clone()),
            ("id".to_string(), did.to_string()),
        ];
        match &act {
            Act::Inherit => {
                let by = superseded_by.expect("an inherit's moot names its new item");
                pairs.push((
                    "reason".to_string(),
                    format!("inherited by {recorder} as {by}"),
                ));
                pairs.push(("superseded_by".to_string(), by));
                pairs.push(("disposition".to_string(), INHERITED.to_string()));
            }
            Act::Dismiss {
                disposition,
                reason,
            } => {
                pairs.push(("reason".to_string(), reason.clone()));
                pairs.push(("disposition".to_string(), disposition.clone()));
            }
        }
        pairs.push(("responsible".to_string(), responsible.clone()));
        pairs.push(("released".to_string(), released.to_string()));
        validate_lifecycle("moot", pairs).unwrap_or_else(|e| refuse(command, &e))
    };
    let recorder_sid = stamp.session.id.clone();

    let item_bytes: Option<Vec<u8>>;
    let history_bytes: Vec<u8>;
    let mut steps: Vec<Step<'_>> = Vec::new();
    match (&act, &repair_item) {
        (Act::Inherit, Some(item)) => {
            // The item is there and its moot isn't: write only the moot.
            let by = format!("{recorder_sid}/{}", item.id);
            let build = skeleton("moot", moot_subject(Some(by)), Some(target.clone()));
            steps.push(Step {
                area: Area::Aimed(sid.to_string()),
                build: Box::new(move |id, _| Ok(build(id))),
                content: None,
                extras: Vec::new(),
            });
        }
        (Act::Inherit, None) => {
            let content = original_content(backend, &source, &question, identity, command);
            history_bytes = frozen_history(backend, &source, sid, did, identity, command);
            let subject = adopted_subject(
                backend,
                &question,
                judged.current.as_ref(),
                &[&child, &child_now],
                recorder,
                identity,
                &history_bytes,
                command,
            );
            if typed::holds_secret(&serde_json::to_string(&subject)?)
                || content
                    .as_deref()
                    .is_some_and(|c| typed::holds_secret(&String::from_utf8_lossy(c)))
            {
                refuse(
                    command,
                    &DecisionError::invalid(
                        "identity",
                        format!(
                            "{identity} holds what looks like a secret, so it can't be raised \
                             again in '{recorder}'; nothing was written"
                        ),
                    ),
                );
            }
            item_bytes = content;
            // A question of its own, raised here and now.
            let raised_in = crate::decisions::questions::raised_in_now();
            let raise = skeleton("escalate", subject, None);
            let item = move |id: &str| DecisionBody {
                raised_in: Some(raised_in),
                ..raise(id)
            };
            let mut extras: Vec<store::Extra> =
                vec![(Box::new(adopted_key), history_bytes.clone())];
            if let Some(c) = &item_bytes {
                extras.push((Box::new(packets::key), c.clone()));
            }
            steps.push(Step {
                area: Area::Decisions,
                build: Box::new(move |id, _| Ok(item(id))),
                content: item_bytes.as_deref(),
                extras,
            });
            let sid_of_recorder = recorder_sid.clone();
            let target = target.clone();
            let subject_for = &moot_subject;
            steps.push(Step {
                area: Area::Aimed(sid.to_string()),
                build: Box::new(move |id, prior| {
                    let by = format!("{sid_of_recorder}/{}", prior[0].id);
                    Ok(skeleton("moot", subject_for(Some(by)), Some(target))(id))
                }),
                content: None,
                extras: Vec::new(),
            });
        }
        (Act::Dismiss { .. }, _) => {
            let build = skeleton("moot", moot_subject(None), Some(target.clone()));
            steps.push(Step {
                area: Area::Aimed(sid.to_string()),
                build: Box::new(move |id, _| Ok(build(id))),
                content: None,
                extras: Vec::new(),
            });
        }
    }

    // Under the lock, the same act is read again, so two runs in one
    // session give one item.
    let written = store::write_sequence(
        backend,
        recorder,
        || {
            let own = crate::decisions::read::read_session(backend, recorder);
            match same_act(&own, &act, sid, did, identity) {
                // Boxed: the pair of bodies is too large to return inline.
                Some(Earlier::Done(item, moot)) => Ok(Some(Box::new((item, moot)))),
                // Another run's item, its moot never written: that run
                // stopped between them. Running again writes the moot.
                Some(Earlier::ItemOnly(item)) if repair_item.is_none() => Err(DecisionError::new(
                    codes::INVALID_DECISION,
                    format!(
                        "an earlier inherit of {identity} wrote item {} in '{recorder}' and not \
                         its moot; run the command again to finish it; nothing was written",
                        item.id
                    ),
                )),
                _ => Ok(None),
            }
        },
        steps,
    )
    .unwrap_or_else(|e| refuse(command, &e));
    let bodies = match written {
        Ok(bodies) => bodies,
        Err(earlier) => {
            let (item, moot) = *earlier;
            let (lost, overtaken) = standing(backend, &source, recorder, sid, &question, &moot);
            let standing = Standing {
                lost_to: lost.as_ref(),
                overtaken_by: overtaken.as_ref(),
            };
            print_result(
                recorder,
                identity,
                &act,
                item.as_ref(),
                &moot,
                standing,
                true,
            )?;
            return Ok(());
        }
    };
    let (item, moot) = match (&act, &repair_item) {
        (Act::Inherit, None) => (Some(bodies[0].clone()), bodies[1].clone()),
        (Act::Inherit, Some(item)) => (Some(item.clone()), bodies[0].clone()),
        (Act::Dismiss { .. }, _) => (None, bodies[0].clone()),
    };
    if let Some(i) = &item {
        if let Some(r) = questions::recipient_of(i) {
            super::decisions::ring_addressee(backend, &r);
        }
    }

    // Judged again, as every read will judge it: another session's close
    // written first wins, and a losing inherit withdraws its own item.
    // A verified person's answer in effect overtakes the act instead: the
    // inherit keeps its item, which reads closed through `adopted_from`.
    let (lost, overtaken) = standing(backend, &source, recorder, sid, &question, &moot);
    if let (Some(winner), Some(i)) = (&lost, &item) {
        withdraw(backend, recorder, &recorder_sid, i, winner, command);
    }
    print_result(
        recorder,
        identity,
        &act,
        item.as_ref(),
        &moot,
        Standing {
            lost_to: lost.as_ref(),
            overtaken_by: overtaken.as_ref(),
        },
        false,
    )?;
    Ok(())
}

/// What stands over the recorder's moot once every read judges the
/// question: another session's close written first (`lost_to`), or a
/// verified person's answer, which overtakes it (`overtaken_by`).
struct Standing<'a> {
    lost_to: Option<&'a DecisionBody>,
    overtaken_by: Option<&'a DecisionBody>,
}

fn standing(
    backend: &Backend,
    source: &Source,
    recorder: &str,
    sid: &str,
    question: &DecisionBody,
    moot: &DecisionBody,
) -> (Option<DecisionBody>, Option<DecisionBody>) {
    let after = Reads::take(backend, source, recorder, sid).judge(question);
    match after.in_effect {
        Some(w) if w.session.id == moot.session.id && w.id == moot.id => (None, None),
        Some(w) if w.kind == "answer" && matches!(w.decider, decider::Decider::Person { .. }) => {
            (None, Some(w))
        }
        Some(w) => (Some(w), None),
        None => (None, None),
    }
}

/// The original question and where it was read from.
///
/// Whether the child exists is settled first, by its session id: a child
/// this host holds decides by its own record, never by a copy, and a copy is
/// used only once every read that could have found the child has answered.
fn locate(
    backend: &Backend,
    recorder: &str,
    sid: &str,
    did: &str,
    identity: &str,
    command: &str,
) -> (Source, DecisionBody) {
    let unread = |e: String| -> ! {
        refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "koto can't tell whether the session that raised {identity} still exists: \
                     {e}; --owner-ended doesn't help with that; nothing was written"
                ),
            ),
        )
    };
    let here = whereabouts::here(backend, sid).unwrap_or_else(|e| unread(e));
    let index = Index::scan(backend, false);
    let live = index.sessions().iter().find_map(|(name, entries)| {
        entries.iter().find_map(|e| match e {
            Entry::Decision(b)
                if b.session.id == sid
                    && b.id == did
                    && (here.name.as_ref() == Some(name) || &b.session.name == name) =>
            {
                Some((name.clone(), (**b).clone()))
            }
            _ => None,
        })
    });
    if let Some((name, q)) = live {
        return (Source::Live(name), q);
    }
    if let Some(name) = &here.name {
        refuse(
            command,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!(
                    "'{name}' is the session {identity} names and holds no record of it that \
                     can be read; nothing was written"
                ),
            ),
        );
    }
    match copies::find_copy(backend, recorder, identity) {
        Ok(item) => {
            let decider = &item.copy.bundle.decider;
            if let Err(e) = here.of(&decider.name) {
                unread(e);
            }
            let child = backend.as_cloud().and_then(|cloud| {
                whereabouts::in_bucket(cloud, &decider.prefix, &decider.name, sid)
                    .unwrap_or_else(|e| unread(e))
            });
            let q = item.copy.record.clone();
            let item = Box::new(item);
            (Source::Copy { item, child }, q)
        }
        Err(copies::FindError::NotFound) => refuse(
            command,
            &DecisionError::new(
                codes::DECISION_NOT_FOUND,
                format!(
                    "no session in the local store holds {identity}, and '{recorder}' holds no \
                     copy of it"
                ),
            ),
        ),
        Err(copies::FindError::Refused(r)) => refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "the child of {identity} is gone and its copy in '{recorder}' can't be used: \
                     {}",
                    r.iter()
                        .map(|x| format!("{} ({})", x.key, x.reason))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            ),
        ),
        Err(copies::FindError::Conflicting) => refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!("'{recorder}' holds copies of {identity} that differ"),
            ),
        ),
        Err(copies::FindError::Unreadable(e)) => refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!("'{recorder}''s copies can't be listed: {e}"),
            ),
        ),
    }
}

/// An earlier run of the same act, found in the recorder's own entries.
/// Built once per command and matched at once, so its size costs nothing.
#[allow(clippy::large_enum_variant)]
enum Earlier {
    /// Done: the item (for an inherit) and the moot.
    Done(Option<DecisionBody>, DecisionBody),
    /// An inherit's item is there and its moot isn't.
    ItemOnly(DecisionBody),
}

fn same_act(own: &[Entry], act: &Act, sid: &str, did: &str, identity: &str) -> Option<Earlier> {
    let bodies: Vec<&DecisionBody> = own
        .iter()
        .filter_map(|e| match e {
            Entry::Decision(b) => Some(&**b),
            _ => None,
        })
        .collect();
    let aimed_at = |b: &DecisionBody, s: &str, d: &str| {
        b.target
            .as_ref()
            .is_some_and(|t| t.id == s && t.decision == d)
    };
    let moots = |pred: &dyn Fn(&DecisionBody) -> bool| -> Option<DecisionBody> {
        bodies
            .iter()
            .find(|b| b.kind == "moot" && aimed_at(b, sid, did) && pred(b))
            .map(|b| (*b).clone())
    };
    match act {
        Act::Inherit => {
            // An item withdrawn after a lost race doesn't count.
            let item = bodies.iter().find(|b| {
                b.kind == "escalate"
                    && questions::subject_str(b, "adopted_from") == Some(identity)
                    && !bodies.iter().any(|w| {
                        w.kind == "moot"
                            && aimed_at(w, &b.session.id, &b.id)
                            && questions::subject_str(w, "disposition").is_none()
                    })
            })?;
            let by = format!("{}/{}", item.session.id, item.id);
            match moots(&|m| {
                questions::subject_str(m, "superseded_by") == Some(by.as_str())
                    && questions::subject_str(m, "disposition") == Some(INHERITED)
            }) {
                Some(m) => Some(Earlier::Done(Some((*item).clone()), m)),
                None => Some(Earlier::ItemOnly((*item).clone())),
            }
        }
        Act::Dismiss { disposition, .. } => {
            moots(&|m| questions::subject_str(m, "disposition") == Some(disposition.as_str()))
                .map(|m| Earlier::Done(None, m))
        }
    }
}

/// Check 3: the recorder may decide for the child. The session responsible
/// for it may, or a confirmed successor of that one. Once the child is gone,
/// so may any other session holding an accepted copy ([`locate`] found the
/// recorder's), as a session moved aside by `--replace-terminal` does, while
/// the responsible session holds none or none is reachable. Returns the
/// responsible session's name, the recorder's when none is reachable.
fn check_responsible(
    backend: &Backend,
    source: &Source,
    child: &str,
    recorder: &str,
    identity: &str,
    command: &str,
) -> String {
    let no = |why: String| -> ! { refuse(command, &DecisionError::invalid("in", why)) };
    let store_reads = StoreReads::new(backend);
    let me = store_reads.local_place(recorder);
    let stands_in = store_reads.superseded(&me).unwrap_or_default();
    let (answer, gone) = match source {
        Source::Live(_) => (
            route::responsible_for(&store_reads, &store_reads.local_place(child)),
            false,
        ),
        Source::Copy { item, child: at } => (
            responsible_for_copied(backend, &item.copy.bundle.decider, at.as_ref()),
            at.is_none(),
        ),
    };
    match answer {
        Ok(Responsible::Reached(p)) => {
            if p.name == recorder || stands_in.iter().any(|s| s.name == p.name) {
                return p.name;
            }
            if !gone {
                no(format!(
                    "'{}' is responsible for {identity}'s session '{child}', not '{recorder}'; \
                     nothing was written",
                    p.name
                ))
            }
            match copies::holds_copy(backend, &p, identity) {
                Ok(false) => p.name,
                Ok(true) => no(format!(
                    "'{}' also holds a copy of {identity} and is responsible for its removed \
                     session '{child}', so it decides, not '{recorder}': pass --in {}; nothing \
                     was written",
                    p.name, p.name
                )),
                Err(e) => no(format!(
                    "'{}' is responsible for {identity}'s removed session '{child}', and koto \
                     can't tell whether it holds a copy: {e}; nothing was written",
                    p.name
                )),
            }
        }
        Ok(Responsible::Unreached { .. }) if gone => recorder.to_string(),
        Ok(Responsible::Unreached { .. }) => no(format!(
            "no reachable session is responsible for {identity}'s session '{child}', so \
             '{recorder}' can't act for it; nothing was written"
        )),
        Err(e) => no(format!(
            "the session responsible for '{child}' can't be read ({e}); nothing was written"
        )),
    }
}

/// Check 4: the child is no longer deciding. Returns what released it. A
/// child only the bucket holds is judged by the log there, as one on this
/// host is by its own. `--owner-ended` speaks for a log that was read and
/// doesn't show the child finished, never for one that couldn't be read.
fn check_released(
    backend: &Backend,
    source: &Source,
    child: &str,
    owner_ended: bool,
    identity: &str,
    command: &str,
) -> &'static str {
    use super::workspace::{run_stand, RunStand};
    let unfinished = |place: &Place, stands: String| {
        if anchor_closed(backend, place) {
            "anchor-closed"
        } else if owner_ended {
            "owner-ended"
        } else {
            refuse(
                command,
                &DecisionError::invalid(
                    "identity",
                    format!(
                        "'{child}', which raised {identity}, {stands}; pass --owner-ended if \
                         the owner ended it; nothing was written"
                    ),
                ),
            )
        }
    };
    let name = match source {
        Source::Live(name) => name,
        Source::Copy { child: None, .. } => return "gone",
        Source::Copy {
            child: Some(place), ..
        } => {
            let stands = match backend.as_cloud() {
                Some(cloud) => {
                    whereabouts::pushed_run(cloud, |hash| cloud.cached_template(hash), place)
                }
                None => Err("no bucket to read it from".to_string()),
            };
            return match stands {
                Ok(PushedRun::Terminal) => "terminal",
                Ok(PushedRun::Cancelled) => "cancelled",
                Ok(PushedRun::NotFinished(how)) => unfinished(
                    place,
                    format!("isn't on this host but is in the bucket: {how}"),
                ),
                Err(e) => refuse(
                    command,
                    &DecisionError::invalid(
                        "identity",
                        format!(
                            "'{child}', which raised {identity}, is in the bucket and can't be \
                             read there, so koto can't tell whether it's still deciding: {e}; \
                             --owner-ended doesn't help with that; nothing was written"
                        ),
                    ),
                ),
            };
        }
    };
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    match run_stand(local, name) {
        Ok(RunStand::Terminal) => "terminal",
        Ok(RunStand::Cancelled) => "cancelled",
        Ok(RunStand::Live(state)) => unfinished(
            &StoreReads::new(backend).local_place(name),
            format!("is still running at state '{state}'"),
        ),
        Err(e) => refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "'{child}', which raised {identity}, can't be read, so koto can't tell \
                     whether it's still deciding: {e}; nothing was written"
                ),
            ),
        ),
    }
}

/// Whether every anchor holding the session at `place` has closed (and one
/// does).
fn anchor_closed(backend: &Backend, place: &Place) -> bool {
    let reads = StoreReads::new(backend);
    let Ok(Some(seen)) = reads.read(place) else {
        return false;
    };
    !seen.held_by.is_empty()
        && seen
            .held_by
            .iter()
            .all(|a| matches!(reads.read(a), Ok(Some(s)) if s.ended))
}

/// The original's question content, byte for byte: `None` when it has
/// none. Refused when it names content that can't be read.
fn original_content(
    backend: &Backend,
    source: &Source,
    question: &DecisionBody,
    identity: &str,
    command: &str,
) -> Option<Vec<u8>> {
    let packet = questions::subject_str(question, "packet")?;
    let bytes = match source {
        Source::Live(name) => packets::read(backend, name, &question.id).ok().flatten(),
        Source::Copy { item, .. } => item
            .copy
            .bundle
            .packets
            .get(&question.id)
            .map(|t| t.as_bytes().to_vec()),
    };
    match bytes {
        Some(b) if packets::hash(&b) == packet && b.len() <= packets::MAX_PACKET_BYTES => Some(b),
        _ => refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "{identity} carries question content koto can't read whole, so it can't be \
                     inherited with it; nothing was written"
                ),
            ),
        ),
    }
}

/// The original's history as printed now, capped.
fn frozen_history(
    backend: &Backend,
    source: &Source,
    sid: &str,
    did: &str,
    identity: &str,
    command: &str,
) -> Vec<u8> {
    // The history of a child on this host is the one `koto decisions
    // history` prints. Any other child's has none to print it, so the copy's
    // record and aimed entries are frozen as the copy holds them.
    let doc = match source {
        Source::Live(_) => match crate::decisions::history::history(backend, sid, did) {
            Ok(doc) => doc,
            Err(e) => {
                let why = match e {
                    crate::decisions::history::Refusal::NotFound => {
                        "no session holds it".to_string()
                    }
                    crate::decisions::history::Refusal::NotQuestion(k) => {
                        format!("it reads as a '{k}', not a question")
                    }
                    crate::decisions::history::Refusal::Contested(names) => format!(
                        "more than one session claims it ({}), and koto can't tell which \
                         holds it",
                        names.join(", ")
                    ),
                };
                refuse(
                    command,
                    &DecisionError::invalid(
                        "identity",
                        format!(
                            "{identity}'s history can't be read ({why}), so it can't be \
                             frozen for the new item; nothing was written"
                        ),
                    ),
                )
            }
        },
        Source::Copy { item, .. } => json!({
            "v": FORMAT_VERSION,
            "identity": identity,
            "from_copy": item.copy.key,
            "question": item.copy.record,
            "entries": item.copy.bundle.aimed,
        }),
    };
    // A debug build's tests shrink the cap to reach it without 64 KiB of
    // entries; a release build never reads the seam.
    let cap = if super::decisions::fault("adopted_cap_small") {
        1024
    } else {
        MAX_ADOPTED_BYTES
    };
    let bytes = frozen_within(doc, cap);
    if bytes.len() > cap {
        refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!(
                    "{identity}'s history is {} bytes, past the 64 KiB cap on an adopted \
                     history ({MAX_ADOPTED_BYTES} bytes); nothing was written",
                    bytes.len()
                ),
            ),
        );
    }
    bytes
}

/// `doc` as an inherit stores it. When it is past `cap` bytes and names
/// parts that couldn't be read, those become one entry that says how many
/// there were, so they alone never refuse an inherit. An index that isn't
/// marked complete keeps its own entry beside the count, unless that doesn't
/// fit either. Nothing else is ever left out: the caller refuses what is
/// still past the cap.
fn frozen_within(mut doc: Value, cap: usize) -> Vec<u8> {
    use crate::decisions::fleet::{Unread, MARK_PART};
    let bytes = serde_json::to_vec(&doc).unwrap_or_default();
    let parts = doc["unread"].as_array().cloned().unwrap_or_default();
    if bytes.len() <= cap || parts.is_empty() {
        return bytes;
    }
    let counted = |parts: usize| {
        json!(Unread::new(
            "",
            format!("{parts} parts of this history"),
            "they couldn't be read when the question was inherited, and naming each would pass \
             the cap on an adopted history",
        ))
    };
    let (mark, others): (Vec<Value>, Vec<Value>) =
        (parts.iter().cloned()).partition(|u| u["part"] == MARK_PART);
    // With no others, the mark's entry alone is the list that didn't fit.
    if !mark.is_empty() && !others.is_empty() {
        doc["unread"] = Value::Array([mark, vec![counted(others.len())]].concat());
        let bytes = serde_json::to_vec(&doc).unwrap_or_default();
        if bytes.len() <= cap {
            return bytes;
        }
    }
    doc["unread"] = json!([counted(parts.len())]);
    serde_json::to_vec(&doc).unwrap_or_default()
}

/// The new item's subject: the original's, waiting on its current
/// addressee (or the recorder, when that is the child or under it), with
/// `adopted_from` and `adopted_history`.
#[allow(clippy::too_many_arguments)]
fn adopted_subject(
    backend: &Backend,
    question: &DecisionBody,
    current: Option<&Recipient>,
    child: &[&str],
    recorder: &str,
    identity: &str,
    history: &[u8],
    command: &str,
) -> BTreeMap<String, Value> {
    let mut subject = question.subject.clone();
    let recipient = match current {
        Some(Recipient::Session(n) | Recipient::Anchor(n)) if under_child(backend, n, child) => {
            format!("session:{recorder}")
        }
        Some(r) => questions::label(r),
        None => format!("session:{recorder}"),
    };
    subject.insert("recipient".to_string(), Value::String(recipient));
    subject.insert(
        "adopted_from".to_string(),
        Value::String(identity.to_string()),
    );
    subject.insert(
        "adopted_history".to_string(),
        Value::String(packets::hash(history)),
    );
    let bytes = serde_json::to_vec(&subject).unwrap_or_default();
    if bytes.len() > body::MAX_BODY_BYTES {
        refuse(
            command,
            &DecisionError::invalid(
                "identity",
                format!("{identity} is too large to raise again; nothing was written"),
            ),
        );
    }
    subject
}

/// Whether `holder` is the child or a session under it: the child, by the
/// name it raised the item under or the one it has now, is on the holder's
/// chain upward.
fn under_child(backend: &Backend, holder: &str, child: &[&str]) -> bool {
    if child.contains(&holder) {
        return true;
    }
    let reads = StoreReads::new(backend);
    route::chain_up(&reads, &reads.local_place(holder))
        .map(|up| up.iter().any(|p| child.contains(&p.name.as_str())))
        .unwrap_or(false)
}

/// The outcome a record of `kind` carries: a raise is `escalated`, and a
/// moot is `moot`.
fn outcome_of(kind: &str) -> &str {
    match kind {
        "escalate" => "escalated",
        other => other,
    }
}

/// A lifecycle subject checked as `body::validate` checks one.
fn validate_lifecycle(
    kind: &str,
    pairs: Vec<(String, String)>,
) -> Result<BTreeMap<String, Value>, DecisionError> {
    body::validate(&body::Request {
        kind: kind.to_string(),
        outcome: outcome_of(kind).to_string(),
        subject: pairs,
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: None,
        tool_call: None,
        need: None,
    })
}

/// A losing inherit closes its own new item: a plain moot aimed at it.
fn withdraw(
    backend: &Backend,
    recorder: &str,
    recorder_sid: &str,
    item: &DecisionBody,
    winner: &DecisionBody,
    command: &str,
) {
    let subject = validate_lifecycle(
        "moot",
        vec![
            ("session".to_string(), recorder.to_string()),
            ("id".to_string(), item.id.clone()),
            (
                "reason".to_string(),
                format!(
                    "withdrawn: {}:{} closed the original first",
                    winner.session.name, winner.id
                ),
            ),
        ],
    )
    .unwrap_or_else(|e| refuse(command, &e));
    let target = Target {
        name: recorder.to_string(),
        id: recorder_sid.to_string(),
        decision: item.id.clone(),
    };
    let written = store::write_in(
        backend,
        recorder,
        &Area::Aimed(recorder_sid.to_string()),
        |id| {
            let mut b = item.clone();
            b.id = id.to_string();
            b.time = crate::engine::types::now_iso8601();
            b.kind = "moot".to_string();
            b.outcome = "moot".to_string();
            b.subject = subject;
            b.target = Some(target);
            Ok(b)
        },
    );
    if let Err(e) = written {
        eprintln!(
            "warning: {}:{} closed the original first, and koto couldn't withdraw item {} \
             ({}); moot it by hand",
            winner.session.name, winner.id, item.id, e.message
        );
    }
}

fn print_result(
    recorder: &str,
    identity: &str,
    act: &Act,
    item: Option<&DecisionBody>,
    moot: &DecisionBody,
    standing: Standing<'_>,
    earlier: bool,
) -> Result<()> {
    let mut out = json!({
        "v": FORMAT_VERSION,
        "session": recorder,
        "question": identity,
        "act": match act { Act::Inherit => "inherit", Act::Dismiss { .. } => "dismiss" },
        "earlier": earlier,
        "counts": standing.lost_to.is_none() && standing.overtaken_by.is_none(),
        "moot": moot,
    });
    if let Some(i) = item {
        out["item"] = json!(i);
        out["item_identity"] = json!(format!("{}/{}", i.session.id, i.id));
    }
    if let Some(w) = standing.lost_to {
        out["lost_to"] = json!({"session": w.session.name, "id": w.id});
        out["withdrawn"] = json!(item.is_some());
    }
    if let Some(w) = standing.overtaken_by {
        out["overtaken_by"] = json!({"session": w.session.name, "id": w.id, "kind": w.kind});
    }
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unread(parts: usize) -> Value {
        let part = |i| json!({"machine": "m", "part": format!("part {i}"), "reason": "r"});
        Value::Array((0..parts).map(part).collect())
    }

    /// A list of unread parts that alone passes the cap is stored as one
    /// entry, with every entry of the history kept.
    #[test]
    fn unread_parts_past_the_cap_are_stored_as_one_entry() {
        let doc = json!({"entries": ["raise", "answer"], "unread": unread(100)});
        let stored = frozen_within(doc, 400);
        assert!(stored.len() <= 400, "{} bytes", stored.len());
        let stored: Value = serde_json::from_slice(&stored).unwrap();
        assert_eq!(stored["entries"], json!(["raise", "answer"]));
        let left = stored["unread"].as_array().unwrap();
        assert_eq!(left.len(), 1, "{stored}");
        assert_eq!(left[0]["part"], "100 parts of this history");
    }

    /// An index that isn't marked complete keeps its own entry beside the
    /// count of the others, unless that is past the cap too: then it is
    /// counted with them.
    #[test]
    fn an_index_not_marked_complete_stays_beside_the_count_when_it_fits() {
        let mark = json!({
            "machine": "machine not known",
            "part": "completion mark of the index of aimed records",
            "reason": "r".repeat(100),
        });
        let mut parts = unread(100).as_array().unwrap().clone();
        parts.insert(0, mark.clone());
        let doc = json!({"entries": ["raise", "answer"], "unread": parts});
        let stored = |cap: usize| -> Value {
            let stored = frozen_within(doc.clone(), cap);
            assert!(stored.len() <= cap, "{} bytes, cap {cap}", stored.len());
            serde_json::from_slice(&stored).unwrap()
        };

        let both = stored(600);
        assert_eq!(both["entries"], json!(["raise", "answer"]));
        let left = both["unread"].as_array().unwrap();
        assert_eq!(left.len(), 2, "{both}");
        assert_eq!(left[0], mark);
        assert_eq!(left[1]["part"], "100 parts of this history");

        // One byte less than both entries need.
        let one = stored(serde_json::to_vec(&both).unwrap().len() - 1);
        let left = one["unread"].as_array().unwrap();
        assert_eq!(left.len(), 1, "{one}");
        assert_eq!(left[0]["part"], "101 parts of this history");
    }

    /// A history too long without its unread parts stays past the cap, so
    /// the inherit is refused as before; one within the cap is untouched.
    #[test]
    fn a_history_past_the_cap_without_its_unread_parts_stays_past_it() {
        let long = json!({"entries": ["x".repeat(500)], "unread": unread(3)});
        assert!(frozen_within(long, 400).len() > 400);
        let short = json!({"entries": [], "unread": unread(3)});
        let stored: Value = serde_json::from_slice(&frozen_within(short.clone(), 400)).unwrap();
        assert_eq!(stored, short);
    }
}
