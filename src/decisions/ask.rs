//! What an ask must carry before it reaches a person
//! (DESIGN-typed-needs.md, Decision 6).
//!
//! koto refuses, at the person boundary, an ask that skipped the decision or
//! arrived half-formed. Two parts are checked on every write that addresses
//! a question to a `person:*` recipient, `decisions record --kind escalate`
//! and `decisions readdress --to person:*`:
//!
//! - a tied attempt, resolved in [`super::attempts`], needed by an ask, a
//!   check or a review (an escalate with no `need_kind` is an ask) and not
//!   by an `action` need or an untyped escalate whose `need` subject names
//!   something other than `decision` ([`needs_attempt`]);
//! - a shaped content, checked here ([`check_shape`]), needed by all of them.
//!
//! A write to a session or an anchor needs neither: an ask between sessions
//! reaches a person only through a raise or a pass-up this rule checks.
//!
//! The content is what the person answers from. A typed need's is the one
//! koto builds from the need file ([`super::body::need_content`]); an untyped
//! ask's is its `packet`, which shirabe writes with `decisions content write`
//! right after the raise, so the shape is checked where the content
//! arrives: at the raise or pass-up when it is already stored, else at the
//! content write.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{codes, DecisionError};

/// The fewest options an ask offers a person: the recommendation and at
/// least one alternative.
pub const MIN_OPTIONS: usize = 2;

fn incomplete(part: &str, message: impl Into<String>) -> DecisionError {
    DecisionError {
        code: codes::ASK_INCOMPLETE,
        field: Some(part.to_string()),
        message: message.into(),
        lock_held: None,
        details: Vec::new(),
    }
}

/// The refusal for an untyped ask that names no `packet`: koto has no
/// content to check, and a person would have nothing to answer from.
pub fn no_packet() -> DecisionError {
    incomplete(
        "subject.packet",
        "an ask addressed to a person carries the content it is answered from: give the hash of \
         its content as --subject packet=sha256:<hex> (context, problem, question and at least \
         two options, each with a reason) and write the content with `koto decisions content \
         write`, or raise a typed need with --need-file",
    )
}

/// Whether `s` is more than one paragraph: a blank (or whitespace-only)
/// line between two lines of text.
fn has_blank_line(s: &str) -> bool {
    s.trim().lines().any(|l| l.trim().is_empty())
}

/// A paragraph part: a non-empty string with no blank line in it.
fn paragraph(content: &Value, key: &str, part: &str) -> Result<(), DecisionError> {
    match content.get(key) {
        Some(Value::String(s)) if s.trim().is_empty() => Err(incomplete(
            part,
            format!("the ask's '{part}' is empty; it is one paragraph the person reads"),
        )),
        Some(Value::String(s)) if has_blank_line(s) => Err(incomplete(
            part,
            format!(
                "the ask's '{part}' is more than one paragraph (it holds a blank line); it is \
                 one paragraph the person reads"
            ),
        )),
        Some(Value::String(_)) => Ok(()),
        Some(_) => Err(incomplete(
            part,
            format!("the ask's '{part}' is a string, one paragraph the person reads"),
        )),
        None => Err(incomplete(
            part,
            format!(
                "the ask carries no '{part}': an ask reaching a person states its context, its \
                 problem and its question, each one paragraph, and at least two options with a \
                 reason each, the recommendation first"
            ),
        )),
    }
}

/// Check the content a person answers from: `context`, `problem` and the
/// question, each a non-empty single paragraph, and at least
/// [`MIN_OPTIONS`] options, each with a non-empty `reason`. The first
/// option is the recommendation; koto can't check that, only that every
/// option says why. The refusal names the part, such as
/// `options[1].reason`.
///
/// The question part is `ask` when the content has one, else `question`.
/// shirabe's stored content keeps the question proper in `ask` and the
/// three paragraphs joined with blank lines in `question` (the text its
/// prompt shows), so reading `question` there would refuse every ask it
/// raises.
pub fn check_shape(content: &Value) -> Result<(), DecisionError> {
    if !content.is_object() {
        return Err(incomplete(
            "content",
            "the ask's content is a JSON object holding context, problem, question and options",
        ));
    }
    paragraph(content, "context", "context")?;
    paragraph(content, "problem", "problem")?;
    if content.get("ask").is_some() {
        paragraph(content, "ask", "question")?;
    } else {
        paragraph(content, "question", "question")?;
    }
    let options = match content.get("options") {
        Some(Value::Array(o)) => o,
        _ => {
            return Err(incomplete(
                "options",
                format!(
                    "the ask carries no options: it offers at least {MIN_OPTIONS}, the \
                     recommendation first, each with a reason"
                ),
            ))
        }
    };
    if options.len() < MIN_OPTIONS {
        return Err(incomplete(
            "options",
            format!(
                "the ask offers {} option(s); it offers at least {MIN_OPTIONS}, the \
                 recommendation first and its alternatives, each with a reason",
                options.len()
            ),
        ));
    }
    for (i, o) in options.iter().enumerate() {
        let part = format!("options[{i}].reason");
        match o.get("reason") {
            Some(Value::String(r)) if !r.trim().is_empty() => {}
            Some(Value::String(_)) => {
                return Err(incomplete(
                    &part,
                    format!("option {i}'s reason is empty; every option says why it is offered"),
                ))
            }
            _ => {
                return Err(incomplete(
                    &part,
                    format!("option {i} has no reason; every option says why it is offered"),
                ))
            }
        }
    }
    Ok(())
}

/// [`check_shape`] on stored or handed bytes, which must parse as JSON.
pub fn check_shape_bytes(bytes: &[u8]) -> Result<(), DecisionError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| {
        incomplete(
            "content",
            "the ask's content isn't JSON: it is an object holding context, problem, question \
             and options",
        )
    })?;
    check_shape(&v)
}

/// Whether an escalate needs a tied attempt when it reaches a person. A
/// typed need does unless it is an `action`; an untyped escalate does
/// unless its `need` subject names something other than `decision` (shirabe
/// sets `decision` on every question it raises, and a credential or a step
/// only the owner can take on the others). There is nothing to decide in
/// those, so nothing to have attempted; they still need the shape, since
/// the person still picks how it goes.
pub fn needs_attempt(subject: &BTreeMap<String, Value>) -> bool {
    match subject.get("need_kind").and_then(Value::as_str) {
        Some(kind) => kind != "action",
        None => subject
            .get("need")
            .and_then(Value::as_str)
            .is_none_or(|n| n == "decision"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn good() -> Value {
        json!({
            "context": "The cache sits in front of the build store.",
            "problem": "Two stores fit and neither is clearly better.",
            "question": "Which store backs the cache?",
            "options": [
                {"label": "SQLite", "reason": "One file, no server."},
                {"label": "Postgres", "reason": "Already run for the API."}
            ]
        })
    }

    fn part_of(v: Value) -> String {
        let e = check_shape(&v).unwrap_err();
        assert_eq!(e.code, codes::ASK_INCOMPLETE);
        e.field.unwrap()
    }

    #[test]
    fn a_shaped_ask_passes() {
        check_shape(&good()).unwrap();
    }

    #[test]
    fn shirabes_stored_form_reads_its_question_from_ask() {
        let mut v = good();
        v["ask"] = v["question"].clone();
        v["question"] = json!("ctx\n\nproblem\n\nWhich store backs the cache?");
        check_shape(&v).unwrap();
        v["ask"] = json!("a\n\nb");
        assert_eq!(part_of(v), "question");
    }

    #[test]
    fn each_missing_empty_or_multi_paragraph_part_is_named() {
        for key in ["context", "problem", "question"] {
            let mut v = good();
            v.as_object_mut().unwrap().remove(key);
            assert_eq!(part_of(v), key);
            let mut v = good();
            v[key] = json!("  ");
            assert_eq!(part_of(v), key);
            let mut v = good();
            v[key] = json!("one\n\ntwo");
            assert_eq!(part_of(v), key);
            let mut v = good();
            v[key] = json!("one\n  \r\ntwo");
            assert_eq!(part_of(v), key);
        }
        let mut v = good();
        v["context"] = json!("one line\nand the next, still one paragraph\n");
        check_shape(&v).unwrap();
    }

    #[test]
    fn options_need_two_and_a_reason_each() {
        let mut v = good();
        v["options"] = json!([{"label": "a", "reason": "r"}]);
        assert_eq!(part_of(v), "options");
        let mut v = good();
        v.as_object_mut().unwrap().remove("options");
        assert_eq!(part_of(v), "options");
        let mut v = good();
        v["options"][1].as_object_mut().unwrap().remove("reason");
        assert_eq!(part_of(v), "options[1].reason");
        let mut v = good();
        v["options"][0]["reason"] = json!("");
        assert_eq!(part_of(v), "options[0].reason");
    }

    #[test]
    fn content_that_isnt_a_json_object_is_refused() {
        assert_eq!(
            check_shape_bytes(b"not json").unwrap_err().field.as_deref(),
            Some("content")
        );
        assert_eq!(part_of(json!([])), "content");
    }
}
