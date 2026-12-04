//! The decision body: kinds and outcomes (PRD R1), subjects (R2), the fields
//! every decision carries (R3), the harness pointers (R30) and the size caps.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{is_decision_id, DecisionError};

pub use koto_session_reader::decisions::body::{
    outcomes_of, BasisRef, Compensating, DecisionBody, PathStep, Recipient, Refusal, SessionRef,
    Target, KINDS, MAX_BODY_BYTES, MAX_LABEL_BYTES, MAX_LIST_ENTRIES, MAX_REASON_BYTES, NEEDS,
};

/// What a caller asked to record, before koto adds what it stamps itself.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub kind: String,
    pub outcome: String,
    /// `field=value` pairs from `--subject`, in the order given.
    pub subject: Vec<(String, String)>,
    pub basis: Vec<String>,
    pub evidence: Vec<String>,
    pub reason: Option<String>,
    pub tool_call: Option<String>,
}

/// The subject fields a kind takes: the ones it requires, and the optional
/// ones. `path` may repeat and is stored as the list `paths`.
struct SubjectShape {
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

/// The subject shapes each kind accepts (R2). `accept` has three, and a
/// subject must match one of them exactly; every other kind has one.
fn shapes(kind: &str) -> &'static [SubjectShape] {
    const ACCEPT: &[SubjectShape] = &[
        // A document, plan, test change, or policy or configuration change.
        SubjectShape {
            required: &["repository", "path", "commit"],
            optional: &[],
        },
        // One step of a plan.
        SubjectShape {
            required: &["repository", "plan", "step", "commit"],
            optional: &[],
        },
        // An intent or a staged draft: a koto request id, a repository path
        // or a forge issue, and optionally the ticket or alert it came from.
        SubjectShape {
            required: &["location"],
            optional: &["link"],
        },
    ];
    const MERGE: &[SubjectShape] = &[SubjectShape {
        required: &["repository", "pr", "commit"],
        optional: &[],
    }];
    const GATE_PASS: &[SubjectShape] = &[SubjectShape {
        required: &["workflow", "state", "gate"],
        optional: &[],
    }];
    // `key` names the work the question is about, so a caller can refuse a
    // second raise of the same key; `links_to` names another question, by
    // identity, that this one relates to.
    const ESCALATE: &[SubjectShape] = &[SubjectShape {
        required: &["question", "text", "recipient"],
        optional: &["packet", "label", "need", "state", "key", "links_to"],
    }];
    // The lifecycle kinds, aimed at a question by its raiser's session name
    // and the escalation's id, as an answer is.
    const CARRIED: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "from", "to", "reason"],
        optional: &[],
    }];
    const MOOT: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "reason"],
        optional: &["superseded_by"],
    }];
    const INTENT: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "words", "at", "relayed_by", "source_link"],
        optional: &[],
    }];
    const DECLINE: &[SubjectShape] = &[SubjectShape {
        required: &["question", "text"],
        optional: &[],
    }];
    // `state` and `result` make a judgment an attempt to decide
    // (super::attempts).
    const JUDGMENT: &[SubjectShape] = &[SubjectShape {
        required: &["what"],
        optional: &["pointer", "state", "result"],
    }];
    const VERDICT: &[SubjectShape] = &[
        SubjectShape {
            required: &["what"],
            optional: &[],
        },
        // A change or a release: the repository and commit judged.
        SubjectShape {
            required: &["what", "repository", "commit"],
            optional: &[],
        },
    ];
    const REVERSE: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id"],
        optional: &[],
    }];
    const REFUSED: &[SubjectShape] = &[SubjectShape {
        required: &["kind", "subject"],
        optional: &[],
    }];
    // The question answered, by its raising session's name and the
    // escalation's id, and the answer's text. A withdrawal carries a reason
    // and may carry no text; `validate` asks for the text otherwise.
    const ANSWER: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id"],
        optional: &["text"],
    }];
    // The question passed up, by its raising session's name and the
    // escalation's id, and the typed recipient it now waits on, with the
    // dispatcher the destination rule was judged against, when there was one,
    // and `route: tree` when koto judged the destination on the fleet tree.
    const READDRESS: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "recipient"],
        optional: &["dispatcher", "route"],
    }];
    match kind {
        "accept" => ACCEPT,
        "merge" => MERGE,
        "gate-pass" => GATE_PASS,
        "escalate" => ESCALATE,
        "decline-escalation" => DECLINE,
        "judgment" => JUDGMENT,
        "verdict" => VERDICT,
        "reverse" => REVERSE,
        "refused" => REFUSED,
        "answer" => ANSWER,
        "readdress" => READDRESS,
        "carried" => CARRIED,
        "moot" => MOOT,
        "settled-on-intent" => INTENT,
        _ => &[],
    }
}

/// Whether `value` is a question identity, `<raiser's session id>/<decision
/// id>`.
pub fn is_identity(value: &str) -> bool {
    value.split_once('/').is_some_and(|(sid, id)| {
        koto_session_reader::decisions::entry::is_target_id(sid) && super::is_decision_id(id)
    })
}

/// Check `req`'s kind, outcome and subject against R1 and R2, and its
/// lists and reason against the caps, returning the subject as stored.
/// Every refusal names the field.
pub fn validate(req: &Request) -> Result<BTreeMap<String, Value>, DecisionError> {
    let outcomes = outcomes_of(&req.kind).ok_or_else(|| {
        DecisionError::invalid(
            "kind",
            format!(
                "unknown decision kind '{}': expected one of {}",
                preview(&req.kind),
                KINDS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
            ),
        )
    })?;
    if !outcomes.contains(&req.outcome.as_str()) {
        return Err(DecisionError::invalid(
            "outcome",
            format!(
                "outcome '{}' isn't allowed for kind '{}': expected one of {}",
                preview(&req.outcome),
                req.kind,
                outcomes.join(", ")
            ),
        ));
    }

    let mut given: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (field, value) in &req.subject {
        if field.is_empty() || !field.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return Err(DecisionError::invalid(
                "subject",
                format!("subject field '{}' isn't a field name", preview(field)),
            ));
        }
        if value.trim().is_empty() {
            return Err(DecisionError::invalid(
                &format!("subject.{field}"),
                format!("subject field '{field}' is empty"),
            ));
        }
        let values = given.entry(field.clone()).or_default();
        if !values.is_empty() && field != "path" {
            return Err(DecisionError::invalid(
                &format!("subject.{field}"),
                format!("subject field '{field}' is given more than once"),
            ));
        }
        values.push(value.clone());
    }

    let kind_shapes = shapes(&req.kind);
    let fits = |shape: &SubjectShape| {
        shape.required.iter().all(|f| given.contains_key(*f))
            && given.keys().all(|f| {
                shape.required.contains(&f.as_str()) || shape.optional.contains(&f.as_str())
            })
    };
    if !kind_shapes.iter().any(fits) {
        // Name the first field that keeps the closest shape from fitting:
        // a missing required field, else one the kind doesn't take.
        let field = kind_shapes
            .iter()
            .flat_map(|s| s.required.iter())
            .find(|f| !given.contains_key(**f))
            .map(|f| format!("subject.{f}"))
            .or_else(|| {
                given
                    .keys()
                    .find(|f| {
                        !kind_shapes.iter().any(|s| {
                            s.required.contains(&f.as_str()) || s.optional.contains(&f.as_str())
                        })
                    })
                    .map(|f| format!("subject.{f}"))
            })
            .unwrap_or_else(|| "subject".to_string());
        let wanted = kind_shapes
            .iter()
            .map(|s| s.required.join("+"))
            .collect::<Vec<_>>()
            .join(" or ");
        return Err(DecisionError::invalid(
            &field,
            format!(
                "the subject of a '{}' decision needs {}; '{}' is missing or not allowed",
                req.kind, wanted, field
            ),
        ));
    }

    if req.kind == "escalate" {
        if let Some(r) = given.get("recipient").and_then(|v| v.first()) {
            check_recipient(r)?;
        }
        if let Some(n) = given.get("need").and_then(|v| v.first()) {
            if !NEEDS.contains(&n.as_str()) {
                return Err(DecisionError::invalid(
                    "subject.need",
                    format!("need '{}' isn't one of {}", preview(n), NEEDS.join(", ")),
                ));
            }
        }
        if let Some(l) = given.get("label").and_then(|v| v.first()) {
            if l.len() > MAX_LABEL_BYTES {
                return Err(DecisionError::invalid(
                    "subject.label",
                    format!("subject field 'label' is longer than {MAX_LABEL_BYTES} bytes"),
                ));
            }
        }
        if let Some(k) = given.get("key").and_then(|v| v.first()) {
            if k.len() > MAX_LABEL_BYTES {
                return Err(DecisionError::invalid(
                    "subject.key",
                    format!("subject field 'key' is longer than {MAX_LABEL_BYTES} bytes"),
                ));
            }
        }
        if let Some(l) = given.get("links_to").and_then(|v| v.first()) {
            if !is_identity(l) {
                return Err(DecisionError::invalid(
                    "subject.links_to",
                    format!(
                        "subject field 'links_to' is a question's identity, <raiser's session \
                         id>/<decision id>; got '{}'",
                        preview(l)
                    ),
                ));
            }
        }
        if let Some(p) = given.get("packet").and_then(|v| v.first()) {
            if !super::packets::is_hash(p) {
                return Err(DecisionError::invalid(
                    "subject.packet",
                    "subject field 'packet' is the question content's hash, sha256: and 64 \
                     lowercase hex characters",
                ));
            }
        }
    }
    if req.kind == "judgment" || req.kind == "escalate" {
        if let Some(v) = given.get("state").and_then(|v| v.first()) {
            if !super::attempts::is_state_visit(v) {
                return Err(DecisionError::invalid(
                    "subject.state",
                    "subject field 'state' is a state name, ':' and a visit number of 1 or more, \
                     such as implement:1",
                ));
            }
        }
    }
    if req.kind == "judgment" {
        if let Some(v) = given.get("result").and_then(|v| v.first()) {
            if !super::attempts::RESULTS.contains(&v.as_str()) {
                return Err(DecisionError::invalid(
                    "subject.result",
                    format!(
                        "subject field 'result' is one of {}; got '{}'",
                        super::attempts::RESULTS.join(", "),
                        preview(v)
                    ),
                ));
            }
        }
    }
    if req.kind == "answer" && req.outcome != "withdrawn" && !given.contains_key("text") {
        return Err(DecisionError::invalid(
            "subject.text",
            format!("an '{}' answer needs its text", req.outcome),
        ));
    }
    if req.kind == "verdict" && req.evidence.is_empty() {
        return Err(DecisionError::invalid(
            "evidence",
            "a 'verdict' decision needs at least one --evidence pointer",
        ));
    }
    if req.kind == "refused" && req.reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
        return Err(DecisionError::invalid(
            "reason",
            "a 'refused' decision needs a --reason",
        ));
    }
    if req.kind == "refused" {
        let attempted = given
            .get("kind")
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default();
        if outcomes_of(&attempted).is_none() {
            return Err(DecisionError::invalid(
                "subject.kind",
                format!(
                    "attempted kind '{}' isn't a decision kind",
                    preview(&attempted)
                ),
            ));
        }
    }
    if let Some(reason) = &req.reason {
        if reason.len() > MAX_REASON_BYTES {
            return Err(DecisionError::invalid(
                "reason",
                format!("reason is larger than {MAX_REASON_BYTES} bytes"),
            ));
        }
    }
    if req.basis.len() > MAX_LIST_ENTRIES {
        return Err(DecisionError::invalid(
            "basis",
            format!("more than {MAX_LIST_ENTRIES} --basis entries"),
        ));
    }
    if req.evidence.len() > MAX_LIST_ENTRIES {
        return Err(DecisionError::invalid(
            "evidence",
            format!("more than {MAX_LIST_ENTRIES} --evidence entries"),
        ));
    }
    if let Some(tool_call) = &req.tool_call {
        if !crate::names::is_id(tool_call) {
            return Err(DecisionError::invalid(
                "tool_call",
                "the tool-call identifier must be 1 to 128 characters from A-Z a-z 0-9 . _ : -",
            ));
        }
    }

    let mut subject = BTreeMap::new();
    for (field, mut values) in given {
        if field == "path" {
            subject.insert(
                "paths".to_string(),
                Value::Array(values.into_iter().map(Value::String).collect()),
            );
        } else {
            subject.insert(field, Value::String(values.remove(0)));
        }
    }
    Ok(subject)
}

/// Parse `--basis <session>:<id>` entries.
pub fn parse_basis(entries: &[String]) -> Result<Vec<BasisRef>, DecisionError> {
    entries
        .iter()
        .map(|entry| {
            let (session, id) = entry.rsplit_once(':').ok_or_else(|| {
                DecisionError::invalid("basis", "a --basis entry is <session>:<id>")
            })?;
            if crate::discover::validate_workflow_name(session).is_err() || !is_decision_id(id) {
                return Err(DecisionError::invalid(
                    "basis",
                    format!(
                        "--basis '{}' needs a session name and a {}-digit id",
                        preview(entry),
                        super::ID_WIDTH
                    ),
                ));
            }
            Ok(BasisRef {
                session: session.to_string(),
                id: id.to_string(),
            })
        })
        .collect()
}

/// Parse `--evidence` entries: `event:<session>:<seq>` points at a koto
/// session event; anything else is stored as an opaque pointer.
pub fn parse_evidence(entries: &[String]) -> Result<Vec<Value>, DecisionError> {
    entries
        .iter()
        .map(|entry| {
            if let Some(rest) = entry.strip_prefix("event:") {
                let (session, seq) = rest.rsplit_once(':').ok_or_else(|| {
                    DecisionError::invalid("evidence", "an event pointer is event:<session>:<seq>")
                })?;
                let seq: u64 = seq.parse().map_err(|_| {
                    DecisionError::invalid("evidence", "an event pointer's seq is a number")
                })?;
                if crate::discover::validate_workflow_name(session).is_err() {
                    return Err(DecisionError::invalid(
                        "evidence",
                        "an event pointer names a session",
                    ));
                }
                return Ok(serde_json::json!({"kind": "event", "session": session, "seq": seq}));
            }
            if entry.trim().is_empty() {
                return Err(DecisionError::invalid(
                    "evidence",
                    "an --evidence entry is empty",
                ));
            }
            Ok(serde_json::json!({"kind": "pointer", "value": entry}))
        })
        .collect()
}

/// Check a body that reached the store some other way than a fresh record,
/// such as one repaired from the event it was embedded in, with the checks
/// a fresh record gets: it parses as a body, it names `session_name` and
/// `session_id`, it isn't a reversal (those are aimed, never repaired into
/// `koto/decisions/`), and its kind, outcome, subject, basis, evidence,
/// reason and tool-call identifier pass [`validate`], [`parse_basis`] and
/// [`parse_evidence`] and come back as the body holds them.
pub fn validate_stored(
    body: &DecisionBody,
    session_name: &str,
    session_id: &str,
) -> Result<(), DecisionError> {
    let invalid = |m: String| DecisionError::invalid("body", m);
    let bytes = body
        .to_bytes()
        .map_err(|e| invalid(format!("body doesn't serialize: {e}")))?;
    let parsed = DecisionBody::parse(&bytes).map_err(invalid)?;
    if parsed.session.name != session_name || parsed.session.id != session_id {
        return Err(invalid(format!(
            "body names session '{}' ({}), not '{session_name}' ({session_id})",
            parsed.session.name, parsed.session.id
        )));
    }
    if parsed.kind == "reverse" {
        return Err(invalid(
            "a reversal isn't stored in koto/decisions/".to_string(),
        ));
    }
    if parsed.kind == "answer" {
        return Err(invalid(
            "an answer isn't stored in koto/decisions/".to_string(),
        ));
    }
    if parsed.kind == "readdress" {
        return Err(invalid(
            "a pass-up isn't stored in koto/decisions/".to_string(),
        ));
    }
    let mut subject = Vec::new();
    for (field, value) in &parsed.subject {
        match (field.as_str(), value) {
            ("paths", Value::Array(paths)) => {
                for p in paths {
                    let p = p
                        .as_str()
                        .ok_or_else(|| invalid("subject.paths holds a non-string".to_string()))?;
                    subject.push(("path".to_string(), p.to_string()));
                }
            }
            (_, Value::String(v)) => subject.push((field.clone(), v.clone())),
            _ => return Err(invalid(format!("subject.{field} isn't a string"))),
        }
    }
    let basis: Vec<String> = parsed
        .basis
        .iter()
        .map(|b| format!("{}:{}", b.session, b.id))
        .collect();
    let evidence = parsed
        .evidence
        .iter()
        .map(|e| match (e["kind"].as_str(), e["value"].as_str()) {
            (Some("event"), _) => Ok(format!(
                "event:{}:{}",
                e["session"].as_str().unwrap_or_default(),
                e["seq"].as_u64().unwrap_or_default()
            )),
            (Some("pointer"), Some(v)) => Ok(v.to_string()),
            _ => Err(invalid(
                "an evidence entry is neither an event nor a pointer".to_string(),
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let req = Request {
        kind: parsed.kind.clone(),
        outcome: parsed.outcome.clone(),
        subject,
        basis,
        evidence,
        reason: parsed.reason.clone(),
        tool_call: parsed.tool_call.clone(),
    };
    if validate(&req)? != parsed.subject
        || parse_basis(&req.basis)? != parsed.basis
        || parse_evidence(&req.evidence)? != parsed.evidence
    {
        return Err(invalid(
            "body's subject, basis or evidence isn't as a fresh record stores it".to_string(),
        ));
    }
    Ok(())
}

/// The prefixes that type an escalation's recipient.
pub const RECIPIENT_KINDS: [&str; 3] = ["session", "anchor", "person"];

/// Refuse a recipient that names a type but whose name or handle koto
/// doesn't accept, so a typed recipient is never stored as untyped by
/// mistake. A value with no type prefix is accepted as it always was.
fn check_recipient(value: &str) -> Result<(), DecisionError> {
    let Some((kind, _)) = value.split_once(':') else {
        return Ok(());
    };
    if !RECIPIENT_KINDS.contains(&kind) || !matches!(Recipient::parse(value), Recipient::Untyped(_))
    {
        return Ok(());
    }
    let wants = if kind == "person" {
        "a handle of 1 to 256 bytes with no control characters"
    } else {
        "a session name"
    };
    Err(DecisionError::invalid(
        "subject.recipient",
        format!("a '{kind}:' recipient needs {wants} after the prefix"),
    ))
}

/// A short, printable preview of caller input for an error message.
fn preview(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: &str, outcome: &str, subject: &[(&str, &str)]) -> Request {
        Request {
            kind: kind.to_string(),
            outcome: outcome.to_string(),
            subject: subject
                .iter()
                .map(|(f, v)| (f.to_string(), v.to_string()))
                .collect(),
            ..Request::default()
        }
    }

    #[test]
    fn every_kind_but_the_unknown_one_validates_with_its_subject() {
        let ok = [
            req(
                "accept",
                "accepted",
                &[
                    ("repository", "r"),
                    ("path", "a"),
                    ("path", "b"),
                    ("commit", "c"),
                ],
            ),
            req(
                "accept",
                "rejected",
                &[
                    ("repository", "r"),
                    ("plan", "p"),
                    ("step", "1"),
                    ("commit", "c"),
                ],
            ),
            req(
                "accept",
                "accepted",
                &[("location", "req-1"), ("link", "https://x/1")],
            ),
            req(
                "merge",
                "merged",
                &[("repository", "r"), ("pr", "12"), ("commit", "c")],
            ),
            req(
                "gate-pass",
                "passed",
                &[("workflow", "w"), ("state", "s"), ("gate", "g")],
            ),
            req(
                "escalate",
                "escalated",
                &[("question", "q1"), ("text", "t"), ("recipient", "coord")],
            ),
            req(
                "decline-escalation",
                "kept",
                &[("question", "q1"), ("text", "t")],
            ),
            req("judgment", "settled", &[("what", "a finding")]),
        ];
        for r in ok {
            validate(&r).unwrap_or_else(|e| panic!("{}: {e}", r.kind));
        }
        let paths = validate(&req(
            "accept",
            "accepted",
            &[
                ("repository", "r"),
                ("path", "a"),
                ("path", "b"),
                ("commit", "c"),
            ],
        ))
        .unwrap();
        assert_eq!(paths["paths"], serde_json::json!(["a", "b"]));
    }

    #[test]
    fn a_refusal_names_the_field() {
        assert_eq!(
            validate(&req("nope", "x", &[]))
                .unwrap_err()
                .field
                .as_deref(),
            Some("kind")
        );
        assert_eq!(
            validate(&req("merge", "accepted", &[]))
                .unwrap_err()
                .field
                .as_deref(),
            Some("outcome")
        );
        assert_eq!(
            validate(&req(
                "merge",
                "merged",
                &[("repository", "r"), ("commit", "c")]
            ))
            .unwrap_err()
            .field
            .as_deref(),
            Some("subject.pr")
        );
        assert_eq!(
            validate(&req("judgment", "settled", &[("what", "x"), ("gate", "g")]))
                .unwrap_err()
                .field
                .as_deref(),
            Some("subject.gate")
        );
        let mut verdict = req("verdict", "pass", &[("what", "x")]);
        assert_eq!(
            validate(&verdict).unwrap_err().field.as_deref(),
            Some("evidence")
        );
        verdict.evidence.push("event:w:3".to_string());
        validate(&verdict).unwrap();
    }

    #[test]
    fn the_reason_cap_is_four_kib() {
        let mut r = req("judgment", "settled", &[("what", "x")]);
        r.reason = Some("a".repeat(MAX_REASON_BYTES));
        validate(&r).unwrap();
        r.reason = Some("a".repeat(MAX_REASON_BYTES + 1));
        assert_eq!(validate(&r).unwrap_err().field.as_deref(), Some("reason"));
    }

    #[test]
    fn evidence_and_basis_parse() {
        let ev = parse_evidence(&["event:w-1:7".to_string(), "https://x/y".to_string()]).unwrap();
        assert_eq!(
            ev[0],
            serde_json::json!({"kind": "event", "session": "w-1", "seq": 7})
        );
        assert_eq!(ev[1]["kind"], "pointer");
        let b = parse_basis(&["w-1:000000000003".to_string()]).unwrap();
        assert_eq!(b[0].id, "000000000003");
        assert!(parse_basis(&["w-1:3".to_string()]).is_err());
    }
}
