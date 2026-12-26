//! The decision body: kinds and outcomes (PRD R1), subjects (R2), the fields
//! every decision carries (R3), the harness pointers (R30) and the size caps.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{is_decision_id, DecisionError};

use koto_session_reader::decisions::body::meanings_for;
pub use koto_session_reader::decisions::body::{
    outcomes_of, BasisRef, Compensating, DecisionBody, PathStep, RaisedIn, Recipient, Refusal,
    SessionRef, Target, KINDS, MAX_BODY_BYTES, MAX_LABEL_BYTES, MAX_LIST_ENTRIES, MAX_REASON_BYTES,
    MEANINGS, NEEDS, NEED_KINDS,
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
    /// A typed need, as `--need-file` holds it: `need_kind` and `options`.
    /// Only an `escalate` takes one; [`validate`] checks it and stores both
    /// fields in the subject.
    pub need: Option<Value>,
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
        optional: &[
            "packet",
            "label",
            "need",
            "state",
            "key",
            "links_to",
            "adopted_from",
            "adopted_history",
        ],
    }];
    // The lifecycle kinds, aimed at a question by its raiser's session name
    // and the escalation's id, as an answer is.
    const CARRIED: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "from", "to", "reason"],
        // `stood_for`: the anchor koto judged the writer to stand for
        // because its run took that anchor over (koto#1007).
        optional: &["stood_for"],
    }];
    const MOOT: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id", "reason"],
        optional: &["superseded_by", "disposition", "responsible", "released"],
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
    // `option` and `meaning` are written by koto on an answer to a need
    // with options, copied from the need, never taken from the caller.
    const ANSWER: &[SubjectShape] = &[SubjectShape {
        required: &["session", "id"],
        optional: &["text", "option", "meaning"],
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

    // A need's kind and options are a structured list, read from
    // `--need-file`; a `--subject` string can't carry them.
    if req.kind == "escalate" {
        if let Some(f) = NEED_FIELDS.iter().find(|f| given.contains_key(**f)) {
            return Err(DecisionError::invalid(
                &format!("subject.{f}"),
                format!(
                    "a need's '{f}' isn't a --subject field: pass the need's kind, context, \
                     problem and options in --need-file <path|->, as {{\"need_kind\": ..., \
                     \"context\": ..., \"problem\": ..., \"options\": [...]}}"
                ),
            ));
        }
    } else if req.need.is_some() {
        return Err(DecisionError::invalid(
            "need_file",
            format!(
                "--need-file goes with --kind escalate; a '{}' decision takes no need",
                req.kind
            ),
        ));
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
    let need = match &req.need {
        Some(need) => {
            if given.contains_key("packet") {
                return Err(DecisionError::invalid(
                    "subject.packet",
                    "a need takes no 'packet': koto writes the question content from the need's \
                     options, so the content a person answers from is always the need's",
                ));
            }
            if let Some(r) = given.get("recipient").and_then(|v| v.first()) {
                if !matches!(Recipient::parse(r), Recipient::Person(_)) {
                    return Err(DecisionError::invalid(
                        "subject.recipient",
                        "a need with a kind and options is raised to a person: its recipient \
                         is person:<handle>",
                    ));
                }
            }
            Some(check_need(need)?)
        }
        None => None,
    };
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
    if let Some(need) = need {
        subject.insert("need_kind".to_string(), Value::String(need.kind));
        subject.insert("options".to_string(), Value::Array(need.options));
        for (field, value) in [("context", need.context), ("problem", need.problem)] {
            if let Some(v) = value {
                subject.insert(field.to_string(), Value::String(v));
            }
        }
    }
    Ok(subject)
}

/// The most options one need offers.
pub const MAX_OPTIONS: usize = MAX_LIST_ENTRIES;

/// The fields a need file holds, each stored in the escalate's subject.
/// `context` and `problem` are the paragraphs a person reads before the
/// question; with each option's `reason` they are the parts the person
/// boundary asks of an ask (`super::ask`), and koto writes them into the
/// content it builds from the need ([`need_content`]).
pub const NEED_FIELDS: [&str; 4] = ["need_kind", "options", "context", "problem"];

/// A need as [`check_need`] accepts it, in the form the subject stores.
struct CheckedNeed {
    kind: String,
    options: Vec<Value>,
    context: Option<String>,
    problem: Option<String>,
}

/// Whether `c` may not appear in a need's label or description: a control
/// character (C0 or C1), a bidirectional mark, embedding, override or
/// isolate, or a zero-width character. The question content built from them
/// is what an agent shows a person, and two labels must not differ only by
/// something the person can't see.
pub(crate) fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// The most bytes a program's name (`--program`) may take.
pub const MAX_PROGRAM_BYTES: usize = 128;

/// Check the name of the program a person settled a need through
/// (`koto decisions answer --program`), refusing on field `program`: 1 to
/// [`MAX_PROGRAM_BYTES`] bytes, not all whitespace, with no character
/// [`hidden_char`] refuses, no line or paragraph separator, and no tag
/// character. Readers print the name beside the person's choice, so it
/// must not hide or reorder text a person reads.
pub(crate) fn check_program_name(name: &str) -> Result<(), DecisionError> {
    let refuse = |why: &str| {
        Err(DecisionError::invalid(
            "program",
            format!("--program {why}: it takes 1 to {MAX_PROGRAM_BYTES} bytes of visible text"),
        ))
    };
    if name.is_empty() || name.len() > MAX_PROGRAM_BYTES {
        return refuse("is empty or too long");
    }
    if name.trim().is_empty() {
        return refuse("is all whitespace");
    }
    let unseen = |c: char| {
        hidden_char(c)
            || matches!(c, '\u{2028}' | '\u{2029}')
            || ('\u{E0000}'..='\u{E007F}').contains(&c)
    };
    if name.chars().any(unseen) {
        return refuse("holds a control, bidirectional, zero-width, separator or tag character");
    }
    Ok(())
}

/// Check a need as `--need-file` holds it, returning its kind and its
/// options as the subject stores them. Every refusal names the field, such
/// as `subject.options[1].meaning`.
fn check_need(need: &Value) -> Result<CheckedNeed, DecisionError> {
    let obj = need.as_object().ok_or_else(|| {
        DecisionError::invalid(
            "need_file",
            "the need file holds a JSON object: {\"need_kind\": ..., \"options\": [...]}",
        )
    })?;
    if let Some(k) = obj.keys().find(|k| !NEED_FIELDS.contains(&k.as_str())) {
        return Err(DecisionError::invalid(
            "need_file",
            format!(
                "the need file holds an unknown field '{}': it takes need_kind, context, problem \
                 and options",
                preview(k)
            ),
        ));
    }
    // Whether each paragraph is there and is one paragraph is the person
    // boundary's check (`super::ask`), which refuses with its own code;
    // here a given one must be a string.
    let mut paragraphs = [None, None];
    for (slot, field) in paragraphs.iter_mut().zip(["context", "problem"]) {
        match obj.get(field) {
            None => {}
            Some(Value::String(v)) => *slot = Some(v.clone()),
            Some(_) => {
                return Err(DecisionError::invalid(
                    &format!("subject.{field}"),
                    format!("a need's '{field}' is a string, one paragraph"),
                ))
            }
        }
    }
    let [context, problem] = paragraphs;
    let kind = match obj.get("need_kind") {
        Some(Value::String(k)) if NEED_KINDS.contains(&k.as_str()) => k.clone(),
        Some(Value::String(k)) => {
            return Err(DecisionError::invalid(
                "subject.need_kind",
                format!(
                    "need kind '{}' isn't one of {}",
                    preview(k),
                    NEED_KINDS.join(", ")
                ),
            ))
        }
        _ => {
            return Err(DecisionError::invalid(
                "subject.need_kind",
                format!(
                    "a need names its need_kind, one of {}",
                    NEED_KINDS.join(", ")
                ),
            ))
        }
    };
    let allowed = meanings_for(&kind).unwrap_or_default();
    let options = match obj.get("options") {
        Some(Value::Array(o)) if !o.is_empty() => o,
        _ => {
            return Err(DecisionError::invalid(
                "subject.options",
                "a need offers 1 to 64 options, each {\"label\": ..., \"meaning\": ...}",
            ))
        }
    };
    if options.len() > MAX_OPTIONS {
        return Err(DecisionError::invalid(
            "subject.options",
            format!("a need offers at most {MAX_OPTIONS} options"),
        ));
    }
    let mut labels: Vec<&str> = Vec::new();
    let mut stored = Vec::with_capacity(options.len());
    for (i, o) in options.iter().enumerate() {
        let at = |f: &str| format!("subject.options[{i}].{f}");
        let o = o.as_object().ok_or_else(|| {
            DecisionError::invalid(
                &format!("subject.options[{i}]"),
                "an option is an object with a label and a meaning",
            )
        })?;
        if let Some(k) = o
            .keys()
            .find(|k| !matches!(k.as_str(), "label" | "meaning" | "description" | "reason"))
        {
            return Err(DecisionError::invalid(
                &at(k),
                format!(
                    "an option holds label, meaning, description and reason; '{}' isn't one of \
                     them",
                    preview(k)
                ),
            ));
        }
        let label = match o.get("label") {
            Some(Value::String(l)) if !l.trim().is_empty() => l.as_str(),
            _ => {
                return Err(DecisionError::invalid(
                    &at("label"),
                    "an option needs a label, a non-empty string",
                ))
            }
        };
        if label.len() > MAX_LABEL_BYTES {
            return Err(DecisionError::invalid(
                &at("label"),
                format!("an option's label is longer than {MAX_LABEL_BYTES} bytes"),
            ));
        }
        if label.chars().any(hidden_char) {
            return Err(DecisionError::invalid(
                &at("label"),
                "an option's label holds a control, bidirectional or zero-width character",
            ));
        }
        if labels.contains(&label) {
            return Err(DecisionError::invalid(
                &at("label"),
                format!("two options carry the label '{}'", preview(label)),
            ));
        }
        labels.push(label);
        let meaning = match o.get("meaning") {
            Some(Value::String(m)) => m.as_str(),
            _ => {
                return Err(DecisionError::invalid(
                    &at("meaning"),
                    format!("an option needs a meaning, one of {}", allowed.join(", ")),
                ))
            }
        };
        if !MEANINGS.contains(&meaning) {
            return Err(DecisionError::invalid(
                &at("meaning"),
                format!(
                    "meaning '{}' isn't one of {}",
                    preview(meaning),
                    MEANINGS.join(", ")
                ),
            ));
        }
        if !allowed.contains(&meaning) {
            return Err(DecisionError::invalid(
                &at("meaning"),
                format!(
                    "an '{kind}' need's options mean {}; '{meaning}' isn't one of them",
                    allowed.join(", ")
                ),
            ));
        }
        let mut option = serde_json::json!({"label": label, "meaning": meaning});
        match o.get("description") {
            None => {}
            Some(Value::String(d)) if !d.chars().any(hidden_char) => {
                option["description"] = Value::String(d.clone());
            }
            Some(Value::String(_)) => {
                return Err(DecisionError::invalid(
                    &at("description"),
                    "an option's description holds a control, bidirectional or zero-width \
                     character",
                ))
            }
            Some(_) => {
                return Err(DecisionError::invalid(
                    &at("description"),
                    "an option's description is a string",
                ))
            }
        }
        // An empty or missing reason is the person boundary's refusal
        // (`super::ask`); a given one is a string a person can read whole.
        match o.get("reason") {
            None => {}
            Some(Value::String(r)) if !r.chars().any(hidden_char) => {
                option["reason"] = Value::String(r.clone());
            }
            Some(Value::String(_)) => {
                return Err(DecisionError::invalid(
                    &at("reason"),
                    "an option's reason holds a control, bidirectional or zero-width character",
                ))
            }
            Some(_) => {
                return Err(DecisionError::invalid(
                    &at("reason"),
                    "an option's reason is a string",
                ))
            }
        }
        stored.push(option);
    }
    Ok(CheckedNeed {
        kind,
        options: stored,
        context,
        problem,
    })
}

/// The most bytes a need file holds: the 16 KiB a decision body may hold.
pub const MAX_NEED_FILE_BYTES: usize = MAX_BODY_BYTES;

/// Parse a need file's bytes as JSON, refusing an object that carries one
/// key twice anywhere in it: serde_json would keep the last, another parser
/// the first, and koto and the reader crate must never read one need two
/// ways.
pub fn parse_need(bytes: &[u8]) -> Result<Value, DecisionError> {
    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

    struct Strict(Value);

    impl<'de> Deserialize<'de> for Strict {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Strict;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a JSON value")
                }
                fn visit_bool<E>(self, v: bool) -> Result<Strict, E> {
                    Ok(Strict(Value::Bool(v)))
                }
                fn visit_i64<E>(self, v: i64) -> Result<Strict, E> {
                    Ok(Strict(Value::from(v)))
                }
                fn visit_u64<E>(self, v: u64) -> Result<Strict, E> {
                    Ok(Strict(Value::from(v)))
                }
                fn visit_f64<E>(self, v: f64) -> Result<Strict, E> {
                    Ok(Strict(Value::from(v)))
                }
                fn visit_str<E>(self, v: &str) -> Result<Strict, E> {
                    Ok(Strict(Value::String(v.to_string())))
                }
                fn visit_string<E>(self, v: String) -> Result<Strict, E> {
                    Ok(Strict(Value::String(v)))
                }
                fn visit_unit<E>(self) -> Result<Strict, E> {
                    Ok(Strict(Value::Null))
                }
                fn visit_none<E>(self) -> Result<Strict, E> {
                    Ok(Strict(Value::Null))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
                    let mut out = Vec::new();
                    while let Some(Strict(v)) = seq.next_element()? {
                        out.push(v);
                    }
                    Ok(Strict(Value::Array(out)))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Strict, A::Error> {
                    let mut out = serde_json::Map::new();
                    while let Some(k) = map.next_key::<String>()? {
                        let Strict(v) = map.next_value()?;
                        if out.insert(k.clone(), v).is_some() {
                            return Err(serde::de::Error::custom(format!(
                                "the key '{}' appears twice in one object",
                                preview(&k)
                            )));
                        }
                    }
                    Ok(Strict(Value::Object(out)))
                }
            }
            d.deserialize_any(V)
        }
    }

    serde_json::from_slice::<Strict>(bytes)
        .map(|Strict(v)| v)
        .map_err(|e| {
            DecisionError::invalid("need_file", format!("the need file isn't usable JSON: {e}"))
        })
}

/// The question content koto writes for a typed need: the need's
/// `context` and `problem`, the question, and each option's label,
/// description, meaning and reason, in the need's order (the first option
/// is the recommendation), so the digest a person's answer is attested
/// against covers every meaning and every part a person reads. Compact
/// JSON; serde_json's map sorts its keys, so the bytes are fixed. A part
/// the need doesn't carry is left out, so a need stored before the parts
/// existed builds the bytes it was raised with. `None` for a subject that
/// isn't a typed need's.
pub fn need_content(subject: &BTreeMap<String, Value>) -> Option<Vec<u8>> {
    let question = subject.get("question")?.as_str()?;
    let options = subject.get("options")?.as_array()?;
    let options: Vec<Value> = options
        .iter()
        .map(|o| {
            let mut out = serde_json::Map::new();
            out.insert("label".to_string(), o["label"].clone());
            for f in ["description", "reason"] {
                if let Some(v) = o.get(f) {
                    out.insert(f.to_string(), v.clone());
                }
            }
            out.insert("meaning".to_string(), o["meaning"].clone());
            Value::Object(out)
        })
        .collect();
    let mut content = serde_json::Map::new();
    content.insert("question".to_string(), Value::from(question));
    content.insert("options".to_string(), Value::Array(options));
    for f in ["context", "problem"] {
        if let Some(v) = subject.get(f) {
            content.insert(f.to_string(), v.clone());
        }
    }
    serde_json::to_vec(&Value::Object(content)).ok()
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
    // A typed need's kind and options came from `--need-file`, and go back
    // through the same check.
    let need = (parsed.kind == "escalate"
        && (parsed.subject.contains_key("need_kind") || parsed.subject.contains_key("options")))
    .then(|| {
        let mut n = serde_json::Map::new();
        for f in NEED_FIELDS {
            if let Some(v) = parsed.subject.get(f) {
                n.insert(f.to_string(), v.clone());
            }
        }
        Value::Object(n)
    });
    for (field, value) in &parsed.subject {
        if need.is_some() && (NEED_FIELDS.contains(&field.as_str()) || field == "packet") {
            continue;
        }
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
        need,
    };
    let mut fresh = validate(&req)?;
    // koto set a typed need's packet to the hash of the content it built
    // from the need; a fresh record stores that hash and no other.
    if let Some(bytes) = need_content(&fresh) {
        let packet = super::packets::hash(&bytes);
        fresh.insert("packet".to_string(), Value::String(packet));
    }
    if fresh != parsed.subject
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
mod program_name_tests {
    use super::*;

    #[test]
    fn a_bad_program_name_is_refused_on_program() {
        let long = "a".repeat(MAX_PROGRAM_BYTES + 1);
        for bad in [
            long.as_str(),
            "",
            "a\nb",
            "a\u{7F}b",
            "a\u{202E}b",
            "a\u{2066}b",
            "a\u{200B}b",
            "a\u{200E}b",
            "a\u{2060}b",
            "a\u{FEFF}b",
            "a\u{2028}b",
            "a\u{E0041}b",
            " \t ",
        ] {
            let err = check_program_name(bad).unwrap_err();
            assert_eq!(err.field.as_deref(), Some("program"), "{bad:?}");
        }
    }

    #[test]
    fn a_name_of_exactly_the_limit_is_taken() {
        assert!(check_program_name(&"a".repeat(MAX_PROGRAM_BYTES)).is_ok());
        // 64 two-byte characters: 128 bytes.
        assert!(check_program_name(&"\u{e9}".repeat(64)).is_ok());
        assert!(check_program_name(&"\u{e9}".repeat(65)).is_err());
        assert!(check_program_name("owner app").is_ok());
    }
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

    fn need_req(need: Value) -> Request {
        let mut r = req(
            "escalate",
            "escalated",
            &[
                ("question", "q"),
                ("text", "t"),
                ("recipient", "person:owner"),
            ],
        );
        r.need = Some(need);
        r
    }

    fn need_field(need: Value) -> String {
        validate(&need_req(need))
            .unwrap_err()
            .field
            .unwrap_or_default()
    }

    fn opts(pairs: &[(&str, &str)]) -> Value {
        Value::Array(
            pairs
                .iter()
                .map(|(l, m)| serde_json::json!({"label": l, "meaning": m}))
                .collect(),
        )
    }

    #[test]
    fn each_need_kind_admits_its_row_of_meanings_and_no_other() {
        let rows: [(&str, &[&str]); 4] = [
            ("ask", &["confirmed", "declined", "overturned"]),
            ("action", &["done", "declined"]),
            ("check", &["confirmed", "overturned"]),
            ("review", &["confirmed", "declined", "overturned"]),
        ];
        for (kind, row) in rows {
            for meaning in MEANINGS {
                let need =
                    serde_json::json!({"need_kind": kind, "options": opts(&[("a", meaning)])});
                let got = validate(&need_req(need));
                if row.contains(&meaning) {
                    let subject = got.unwrap_or_else(|e| panic!("{kind}/{meaning}: {e}"));
                    assert_eq!(subject["need_kind"], kind);
                    assert_eq!(subject["options"][0]["meaning"], meaning);
                } else {
                    assert_eq!(
                        got.unwrap_err().field.as_deref(),
                        Some("subject.options[0].meaning"),
                        "{kind}/{meaning}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_malformed_need_is_refused_on_the_field_at_fault() {
        let ok = |o: Value| serde_json::json!({"need_kind": "ask", "options": o});
        assert_eq!(
            need_field(
                serde_json::json!({"need_kind": "wish", "options": opts(&[("a", "confirmed")])})
            ),
            "subject.need_kind"
        );
        assert_eq!(
            need_field(serde_json::json!({"options": opts(&[("a", "confirmed")])})),
            "subject.need_kind"
        );
        assert_eq!(need_field(ok(Value::Array(vec![]))), "subject.options");
        assert_eq!(
            need_field(serde_json::json!({"need_kind": "ask"})),
            "subject.options"
        );
        let many: Vec<(String, &str)> = (0..=MAX_OPTIONS)
            .map(|i| (format!("o{i}"), "confirmed"))
            .collect();
        let many: Vec<(&str, &str)> = many.iter().map(|(l, m)| (l.as_str(), *m)).collect();
        assert_eq!(need_field(ok(opts(&many))), "subject.options");
        assert_eq!(
            need_field(ok(serde_json::json!([{"meaning": "confirmed"}]))),
            "subject.options[0].label"
        );
        assert_eq!(
            need_field(ok(serde_json::json!([{"label": "a"}]))),
            "subject.options[0].meaning"
        );
        assert_eq!(
            need_field(ok(opts(&[("a", "confirmed"), ("b", "elsewhere")]))),
            "subject.options[1].meaning"
        );
        assert_eq!(
            need_field(ok(opts(&[("a", "confirmed"), ("a", "declined")]))),
            "subject.options[1].label"
        );
        let long = "x".repeat(MAX_LABEL_BYTES + 1);
        assert_eq!(
            need_field(ok(opts(&[(long.as_str(), "confirmed")]))),
            "subject.options[0].label"
        );
        for hidden in ["a\u{7}", "a\u{85}", "a\u{202E}b", "a\u{200B}", "a\u{2066}"] {
            assert_eq!(
                need_field(ok(opts(&[(hidden, "confirmed")]))),
                "subject.options[0].label",
                "{hidden:?}"
            );
            assert_eq!(
                need_field(ok(serde_json::json!([
                    {"label": "a", "meaning": "confirmed", "description": hidden}
                ]))),
                "subject.options[0].description",
                "{hidden:?}"
            );
        }
        assert_eq!(
            need_field(ok(
                serde_json::json!([{"label": "a", "meaning": "confirmed", "why": "x"}])
            )),
            "subject.options[0].why"
        );
        assert_eq!(
            need_field(
                serde_json::json!({"need_kind": "ask", "options": opts(&[("a", "confirmed")]), "extra": 1})
            ),
            "need_file"
        );
        assert_eq!(need_field(serde_json::json!([1])), "need_file");
    }

    #[test]
    fn a_need_goes_only_on_an_escalate_to_a_person_and_carries_no_packet() {
        let need = serde_json::json!({"need_kind": "ask", "options": opts(&[("a", "confirmed")])});
        let mut to_session = need_req(need.clone());
        to_session.subject[2].1 = "session:boss".to_string();
        assert_eq!(
            validate(&to_session).unwrap_err().field.as_deref(),
            Some("subject.recipient")
        );
        let mut with_packet = need_req(need.clone());
        with_packet
            .subject
            .push(("packet".to_string(), format!("sha256:{}", "0".repeat(64))));
        assert_eq!(
            validate(&with_packet).unwrap_err().field.as_deref(),
            Some("subject.packet")
        );
        let mut judgment = req("judgment", "settled", &[("what", "x")]);
        judgment.need = Some(need);
        assert_eq!(
            validate(&judgment).unwrap_err().field.as_deref(),
            Some("need_file")
        );
        for f in ["need_kind", "options"] {
            let mut r = req(
                "escalate",
                "escalated",
                &[
                    ("question", "q"),
                    ("text", "t"),
                    ("recipient", "person:owner"),
                ],
            );
            r.subject.push((f.to_string(), "ask".to_string()));
            let e = validate(&r).unwrap_err();
            assert_eq!(e.field.as_deref(), Some(format!("subject.{f}").as_str()));
            assert!(e.message.contains("--need-file"), "{}", e.message);
        }
    }

    #[test]
    fn a_need_file_with_a_key_given_twice_is_refused() {
        let e =
            parse_need(br#"{"need_kind":"ask","need_kind":"action","options":[]}"#).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("need_file"));
        let e = parse_need(
            br#"{"need_kind":"ask","options":[{"label":"a","label":"b","meaning":"confirmed"}]}"#,
        )
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("need_file"));
        let v =
            parse_need(br#"{"need_kind":"ask","options":[{"label":"a","meaning":"confirmed"}]}"#)
                .unwrap();
        assert_eq!(v["options"][0]["label"], "a");
    }

    #[test]
    fn the_content_built_from_a_need_carries_each_meaning() {
        let subject = validate(&need_req(
            serde_json::json!({"need_kind": "ask", "options": [
                {"label": "yes", "meaning": "confirmed", "description": "ship it"},
                {"label": "no", "meaning": "declined"},
            ]}),
        ))
        .unwrap();
        let mut subject = subject;
        subject.insert("question".to_string(), Value::from("q"));
        let bytes = need_content(&subject).unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["question"], "q");
        assert_eq!(v["options"][0]["meaning"], "confirmed");
        assert_eq!(v["options"][0]["description"], "ship it");
        assert_eq!(v["options"][1]["label"], "no");
        assert_eq!(v["options"][1]["meaning"], "declined");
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
