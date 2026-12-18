//! Checking a wait's items before koto records them (PRD R4 and R6,
//! DESIGN-declared-waits.md, "Item validation" and the security section).
//!
//! Two passes, so template compile can share the first:
//!
//! - [`check_items`] checks the shape: the kind, each kind's target fields
//!   with no other field allowed, the signal, the caps, control characters
//!   and credentials in a `ref`. It needs nothing but the JSON.
//! - [`resolve`] checks what the targets name against the store, at
//!   record time: each named session exists, and each named need is open
//!   and was raised by the declaring session's run.
//!
//! Every refusal names the item's index and the field. A message never
//! echoes a string carrying a control character, and never echoes a `ref`
//! carrying credentials.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::decisions::questions::NeedStanding;
use koto_session_reader::waits::{parse_rfc3339, WaitItem, WaitItemKind};

/// The most items one wait holds.
pub const MAX_ITEMS: usize = 64;
/// The longest `event`, in characters.
pub const MAX_EVENT: usize = 200;
/// The longest `ref`, in characters.
pub const MAX_REF: usize = 2_000;
/// The longest label (a check name, a task id, a watcher name), in characters.
pub const MAX_LABEL: usize = 200;
/// The most entries in one item's list (`checks`, `sessions`, `needs`).
pub const MAX_LIST: usize = 64;

/// The accepted kinds, in the PRD's order.
pub const KINDS: [&str; 7] = [
    "checks",
    "session",
    "need",
    "event",
    "time",
    "task",
    "next-instruction",
];

/// The target fields each kind takes, besides `kind` and `signal`.
fn target_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "checks" => &["ref", "checks"],
        "session" => &["sessions"],
        "need" => &["needs"],
        "event" => &["event"],
        "time" => &["at"],
        "task" => &["task"],
        _ => &[],
    }
}

/// `s` for a message: at most 50 characters, with anything unprintable
/// escaped.
fn preview(s: &str) -> String {
    let short: String = s.chars().take(50).collect();
    let mut out: String = short.escape_debug().collect();
    if s.chars().count() > 50 {
        out.push_str("...");
    }
    out
}

/// The path of the first string under `value` (keys included) holding a
/// control character, ANSI escapes included, or `None`.
fn control_at(value: &Value, path: &str) -> Option<String> {
    let bad = |s: &str| s.chars().any(char::is_control);
    match value {
        Value::String(s) if bad(s) => Some(path.to_string()),
        Value::Array(values) => values
            .iter()
            .enumerate()
            .find_map(|(j, v)| control_at(v, &format!("{path}[{j}]"))),
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            let field = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            if bad(k) {
                Some(if path.is_empty() {
                    "a field name".to_string()
                } else {
                    format!("a field name in `{path}`")
                })
            } else {
                control_at(v, &field)
            }
        }),
        _ => None,
    }
}

/// Whether a `ref` carries credentials: userinfo in a URL's authority
/// (`https://user:pass@host/...`, a bare token before `@` included), or
/// `user:pass@host` with no scheme.
fn carries_credentials(r: &str) -> bool {
    let (scheme, rest) = match r.find("://") {
        Some(i) => (true, &r[i + 3..]),
        None => (false, r),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    match authority.rfind('@') {
        Some(at) => scheme || authority[..at].contains(':'),
        None => false,
    }
}

/// A required non-empty string field of at most `max` characters.
fn string_field<'v>(
    obj: &'v Map<String, Value>,
    i: usize,
    field: &str,
    max: usize,
) -> Result<&'v str, String> {
    match obj.get(field) {
        None => Err(format!("item {i}: `{field}` is missing")),
        Some(Value::String(s)) if s.is_empty() => Err(format!("item {i}: `{field}` is empty")),
        Some(Value::String(s)) if s.chars().count() > max => Err(format!(
            "item {i}: `{field}` is longer than {max} characters"
        )),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(format!("item {i}: `{field}` must be a string")),
    }
}

/// A required non-empty list of strings, at most [`MAX_LIST`] long.
fn list_field<'v>(
    obj: &'v Map<String, Value>,
    i: usize,
    field: &str,
) -> Result<Vec<&'v str>, String> {
    let values = match obj.get(field) {
        None => return Err(format!("item {i}: `{field}` is missing")),
        Some(Value::Array(values)) => values,
        Some(_) => return Err(format!("item {i}: `{field}` must be a list of strings")),
    };
    if values.is_empty() {
        return Err(format!("item {i}: `{field}` is empty"));
    }
    if values.len() > MAX_LIST {
        return Err(format!(
            "item {i}: `{field}` names more than {MAX_LIST} entries"
        ));
    }
    values
        .iter()
        .enumerate()
        .map(|(j, v)| match v {
            Value::String(s) if !s.is_empty() => Ok(s.as_str()),
            Value::String(_) => Err(format!("item {i}: `{field}[{j}]` is empty")),
            _ => Err(format!("item {i}: `{field}[{j}]` must be a string")),
        })
        .collect()
}

/// Check the target fields of item `i` of kind `kind`.
fn check_target(obj: &Map<String, Value>, i: usize, kind: &str) -> Result<(), String> {
    match kind {
        "checks" => {
            let r = string_field(obj, i, "ref", MAX_REF)?;
            if carries_credentials(r) {
                return Err(format!(
                    "item {i}: `ref` carries credentials in its URL; give the URL without them"
                ));
            }
            for (j, name) in list_field(obj, i, "checks")?.into_iter().enumerate() {
                if name.chars().count() > MAX_LABEL {
                    return Err(format!(
                        "item {i}: `checks[{j}]` is longer than {MAX_LABEL} characters"
                    ));
                }
            }
        }
        "session" => {
            for (j, name) in list_field(obj, i, "sessions")?.into_iter().enumerate() {
                if let Err(e) = crate::discover::validate_workflow_name(name) {
                    return Err(format!("item {i}: `sessions[{j}]`: {e}"));
                }
            }
        }
        "need" => {
            for (j, id) in list_field(obj, i, "needs")?.into_iter().enumerate() {
                if !crate::decisions::body::is_identity(id) {
                    return Err(format!(
                        "item {i}: `needs[{j}]` is not a need identity \
                         (`<session id>/<decision id>`): '{}'",
                        preview(id)
                    ));
                }
            }
        }
        "event" => {
            string_field(obj, i, "event", MAX_EVENT)?;
        }
        "time" => {
            let at = string_field(obj, i, "at", MAX_LABEL)?;
            if parse_rfc3339(at).is_none() {
                return Err(format!(
                    "item {i}: `at` is not an RFC 3339 timestamp: '{}'",
                    preview(at)
                ));
            }
        }
        "task" => {
            string_field(obj, i, "task", MAX_LABEL)?;
        }
        _ => {}
    }
    Ok(())
}

/// Check item `i`'s `signal`, when it has one: `{kind: task, id}`,
/// `{kind: schedule}` or `{kind: watcher, name}`, nothing else. A task id
/// and a watcher name are labels: checked for length only (control
/// characters are refused for every string).
fn check_signal(obj: &Map<String, Value>, i: usize) -> Result<(), String> {
    let Some(signal) = obj.get("signal") else {
        return Ok(());
    };
    let Value::Object(signal) = signal else {
        return Err(format!("item {i}: `signal` must be an object"));
    };
    let kind = match signal.get("kind") {
        Some(Value::String(k)) => k.as_str(),
        Some(_) => return Err(format!("item {i}: `signal.kind` must be a string")),
        None => return Err(format!("item {i}: `signal.kind` is missing")),
    };
    let label = match kind {
        "task" => Some("id"),
        "schedule" => None,
        "watcher" => Some("name"),
        other => {
            return Err(format!(
                "item {i}: unknown signal kind '{}'; accepted signals: task, schedule, watcher",
                preview(other)
            ))
        }
    };
    if let Some(extra) = signal
        .keys()
        .find(|k| k.as_str() != "kind" && Some(k.as_str()) != label)
    {
        return Err(format!(
            "item {i}: `signal.{}` is not a field of a `{kind}` signal",
            preview(extra)
        ));
    }
    if let Some(field) = label {
        string_field(signal, i, field, MAX_LABEL)
            .map_err(|e| e.replace(&format!("`{field}`"), &format!("`signal.{field}`")))?;
    }
    Ok(())
}

/// Check one item's JSON and parse it.
fn check_item(value: &Value, i: usize) -> Result<WaitItem, String> {
    let Value::Object(obj) = value else {
        return Err(format!("item {i}: must be a JSON object"));
    };
    if let Some(field) = control_at(value, "") {
        return Err(format!("item {i}: `{field}` contains a control character"));
    }
    let kind = match obj.get("kind") {
        Some(Value::String(k)) => k.as_str(),
        Some(_) => return Err(format!("item {i}: `kind` must be a string")),
        None => return Err(format!("item {i}: `kind` is missing")),
    };
    if !KINDS.contains(&kind) {
        return Err(format!(
            "item {i}: unknown kind '{}'; accepted kinds: {}",
            preview(kind),
            KINDS.join(", ")
        ));
    }
    let fields = target_fields(kind);
    if let Some(extra) = obj
        .keys()
        .find(|k| !matches!(k.as_str(), "kind" | "signal") && !fields.contains(&k.as_str()))
    {
        return Err(format!(
            "item {i}: `{}` is not a field of a `{kind}` item",
            preview(extra)
        ));
    }
    check_target(obj, i, kind)?;
    check_signal(obj, i)?;
    serde_json::from_value(value.clone()).map_err(|e| format!("item {i}: {e}"))
}

/// Check a wait's items, as JSON, before anything is recorded: a non-empty
/// list of at most [`MAX_ITEMS`] items, each of a known kind with its
/// target fields well formed and no others, its signal one of the three,
/// no control character in any string, and `next-instruction` alone.
pub fn check_items(value: &Value) -> Result<Vec<WaitItem>, String> {
    let Value::Array(raw) = value else {
        return Err("the wait's items must be a JSON array".to_string());
    };
    if raw.is_empty() {
        return Err("the wait must name at least one item".to_string());
    }
    if raw.len() > MAX_ITEMS {
        return Err(format!(
            "the wait names {} items; at most {MAX_ITEMS} are allowed",
            raw.len()
        ));
    }
    let items = raw
        .iter()
        .enumerate()
        .map(|(i, v)| check_item(v, i))
        .collect::<Result<Vec<_>, _>>()?;
    if items.len() > 1 {
        if let Some(i) = items
            .iter()
            .position(|it| it.kind == WaitItemKind::NextInstruction)
        {
            return Err(format!(
                "item {i}: a `next-instruction` item can't be combined with other items"
            ));
        }
    }
    Ok(items)
}

/// The prefix of a template target string that koto reads from a context
/// key when it records the wait.
pub const CONTEXT_REF_PREFIX: &str = "context:";

/// Whether a template target string is only known at record time: it holds
/// a `{{VAR}}` reference or is a whole-string `context:<key>`.
pub fn is_deferred(s: &str) -> bool {
    s.contains("{{") || s.starts_with(CONTEXT_REF_PREFIX)
}

/// A stand-in that passes `field`'s format check, for a deferred string.
fn stand_in(field: &str) -> &'static str {
    match field {
        "at" => "2000-01-01T00:00:00Z",
        "needs" => "a1b2/000000000001",
        _ => "stand-in",
    }
}

/// Replace every deferred string under `value` (a target field's value) with
/// `field`'s stand-in.
fn swap_deferred(value: &mut Value, field: &str) {
    match value {
        Value::String(s) if is_deferred(s) => *s = stand_in(field).to_string(),
        Value::Array(values) => values.iter_mut().for_each(|v| swap_deferred(v, field)),
        _ => {}
    }
}

/// Check a template state's `wait:` items, as JSON, at compile time: the
/// checks [`check_items`] makes, with two differences for what only the
/// record can know. A target string holding a `{{VAR}}` reference, or a
/// whole-string `context:<key>`, has only its shape checked (a string where
/// a string goes, inside the caps, no control character); its format is
/// checked again once it is resolved. And a `session` item may say
/// `children: true` in place of `sessions`, standing for the session's
/// children when the wait is recorded.
pub fn check_template_items(value: &Value) -> Result<(), String> {
    let Value::Array(raw) = value else {
        return Err("the wait's items must be a list".to_string());
    };
    let mut swapped = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let mut item = item.clone();
        // An item of an unknown kind keeps its `children`, so the refusal
        // names the kind rather than the field.
        let kind = item.get("kind").and_then(Value::as_str).map(str::to_string);
        let known = kind.as_deref().is_some_and(|k| KINDS.contains(&k));
        if let (true, Value::Object(obj)) = (known, &mut item) {
            if let Some(children) = obj.remove("children") {
                if kind.as_deref() != Some("session") {
                    return Err(format!(
                        "item {i}: `children` is a field of a `session` item only"
                    ));
                }
                if children != Value::Bool(true) {
                    return Err(format!(
                        "item {i}: `children` must be `true`; to name sessions, use `sessions`"
                    ));
                }
                if obj.contains_key("sessions") {
                    return Err(format!(
                        "item {i}: a `session` item takes `children: true` or `sessions`, not both"
                    ));
                }
                obj.insert("sessions".to_string(), serde_json::json!(["stand-in"]));
            }
            for (field, v) in obj.iter_mut() {
                if field != "kind" && field != "signal" {
                    swap_deferred(v, field);
                }
            }
        }
        swapped.push(item);
    }
    check_items(&Value::Array(swapped)).map(drop)
}

/// What [`resolve`] asks of the store.
pub trait Targets {
    /// Whether a session named `name` exists.
    fn session_exists(&self, name: &str) -> bool;
    /// The standing of each of `identities` for the declaring session.
    fn needs(&self, identities: &[String]) -> BTreeMap<String, NeedStanding>;
}

/// The strings of an item's list field, as [`check_items`] accepted them.
fn listed<'i>(item: &'i WaitItem, field: &str) -> impl Iterator<Item = (usize, &'i str)> {
    item.target
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .enumerate()
}

/// Check what checked `items` name against the store (R6): every session a
/// `session` item names exists, and every need a `need` item names is open
/// and was raised by the declaring session's run. A terminal session and a
/// past time are accepted; a task id isn't checked.
pub fn resolve(items: &[WaitItem], targets: &dyn Targets) -> Result<(), String> {
    for (i, item) in items.iter().enumerate() {
        if item.kind != WaitItemKind::Session {
            continue;
        }
        for (j, name) in listed(item, "sessions") {
            if !targets.session_exists(name) {
                return Err(format!(
                    "item {i}: `sessions[{j}]` names '{name}', which koto can't find"
                ));
            }
        }
    }
    let identities: Vec<String> = items
        .iter()
        .filter(|it| it.kind == WaitItemKind::Need)
        .flat_map(|it| listed(it, "needs").map(|(_, id)| id.to_string()))
        .collect();
    if identities.is_empty() {
        return Ok(());
    }
    let standing = targets.needs(&identities);
    for (i, item) in items.iter().enumerate() {
        if item.kind != WaitItemKind::Need {
            continue;
        }
        for (j, id) in listed(item, "needs") {
            let why = match standing.get(id).unwrap_or(&NeedStanding::Unresolved) {
                NeedStanding::Open => continue,
                NeedStanding::Unresolved => "which koto can't resolve".to_string(),
                NeedStanding::Closed(state) => format!("which is already {state}"),
                NeedStanding::Foreign(raiser) => format!(
                    "which session '{raiser}' raised; a wait names only needs its own session raised"
                ),
            };
            return Err(format!("item {i}: `needs[{j}]` names '{id}', {why}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn refused(v: Value) -> String {
        check_items(&v).expect_err(&format!("accepted {v}"))
    }

    #[test]
    fn each_kind_with_a_well_formed_target_is_accepted() {
        for item in [
            json!({"kind": "checks", "ref": "https://github.com/o/r/pull/1", "checks": ["build"]}),
            json!({"kind": "session", "sessions": ["work-a"]}),
            json!({"kind": "need", "needs": ["a1b2/000000000007"]}),
            json!({"kind": "event", "event": "the release ships"}),
            json!({"kind": "time", "at": "2026-12-17T20:40:00Z"}),
            json!({"kind": "task", "task": "b7"}),
            json!({"kind": "next-instruction"}),
        ] {
            let v = json!([item]);
            assert!(check_items(&v).is_ok(), "{v}: {:?}", check_items(&v));
        }
    }

    #[test]
    fn credentials_in_a_ref_are_found_and_not_echoed() {
        assert!(carries_credentials("https://u:secret@github.com/o/r"));
        assert!(carries_credentials("https://token@github.com/o/r"));
        assert!(carries_credentials("u:secret@host/o/r"));
        assert!(!carries_credentials("https://github.com/o/r/pull/1"));
        assert!(!carries_credentials("https://github.com/o/r?by=a@b"));
        assert!(!carries_credentials("0123abc"));
        let msg =
            refused(json!([{"kind": "checks", "ref": "https://u:secret@h/x", "checks": ["b"]}]));
        assert!(msg.contains("item 0") && msg.contains("`ref`"), "{msg}");
        assert!(!msg.contains("secret"), "{msg}");
    }

    #[test]
    fn template_items_defer_references_and_take_children() {
        for item in [
            json!({"kind": "checks", "ref": "{{PR_URL}}", "checks": ["build"]}),
            json!({"kind": "checks", "ref": "context:pr.url", "checks": ["{{CHECK}}"]}),
            json!({"kind": "session", "children": true}),
            json!({"kind": "session", "sessions": ["{{CHILD}}", "context:child"]}),
            json!({"kind": "need", "needs": ["{{NEED}}"]}),
            json!({"kind": "time", "at": "{{DEADLINE}}"}),
            json!({"kind": "task", "task": "context:task.id",
                   "signal": {"kind": "watcher", "name": "{{WATCHER}}"}}),
        ] {
            let v = json!([item]);
            assert!(
                check_template_items(&v).is_ok(),
                "{v}: {:?}",
                check_template_items(&v)
            );
        }
    }

    #[test]
    fn template_items_refuse_what_no_record_could_fix() {
        let refused = |v: Value| check_template_items(&v).expect_err(&format!("accepted {v}"));
        let msg = refused(json!([{"kind": "checks", "children": true}]));
        assert!(msg.contains("`children`"), "{msg}");
        let msg = refused(json!([{"kind": "session", "children": false}]));
        assert!(msg.contains("must be `true`"), "{msg}");
        let msg = refused(json!([{"kind": "session", "children": true, "sessions": ["a"]}]));
        assert!(msg.contains("not both"), "{msg}");
        let msg = refused(json!([{"kind": "time", "at": "tomorrow"}]));
        assert!(msg.contains("`at`"), "{msg}");
        let msg = refused(json!([{"kind": "checks", "ref": "{{PR}}"}]));
        assert!(msg.contains("`checks` is missing"), "{msg}");
        let msg = refused(json!([{"kind": "session", "sessions": ["{{A}}"], "extra": 1}]));
        assert!(msg.contains("`extra`"), "{msg}");
    }

    #[test]
    fn a_control_character_is_refused_without_echoing_it() {
        let msg = refused(json!([{"kind": "event", "event": "red \u{1b}[31m"}]));
        assert!(msg.contains("`event`") && !msg.contains('\u{1b}'), "{msg}");
        let msg = refused(
            json!([{"kind": "event", "event": "e", "signal": {"kind": "task", "id": "a\nb"}}]),
        );
        assert!(msg.contains("`signal.id`"), "{msg}");
    }
}
