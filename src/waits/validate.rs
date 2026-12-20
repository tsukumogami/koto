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
//! A third question is which items something will end. [`fill_signals`]
//! gives a `time` or `checks` item with no signal the recorded wake
//! program's, and [`needs_signal`] says what still has none. Shape and
//! signals are kept apart: an item with no signal is well formed, and a
//! template's is recorded without one when no program is there to end it.
//!
//! Every refusal names the item's index and the field. A message never
//! echoes a string carrying a control character, and never echoes a `ref`
//! carrying credentials.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::decisions::questions::NeedStanding;
use koto_session_reader::waits::{parse_rfc3339, WaitItem, WaitItemKind, WaitSignal};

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

/// The form of `ref` a wake program is assumed to look up, as messages and
/// docs write it.
pub const PULL_URL_FORM: &str = "https://github.com/<owner>/<repo>/pull/<n>";
/// The longest pull request URL [`is_pull_url`] takes, in bytes.
const MAX_PULL_URL: usize = 512;
/// The longest owner or repository name in one, in bytes.
const MAX_PULL_NAME: usize = 100;

/// Whether `r` is exactly [`PULL_URL_FORM`]: that scheme and host in lower
/// case with no port or user, an owner and a repository of 1 to 100 ASCII
/// letters, digits, `.`, `_` or `-` that aren't `.` or `..`, a number of 1
/// to 9 digits with no leading zero, nothing after it, and at most 512
/// bytes in all.
///
/// A wake program reads a `checks` item on its own, so koto assumes one can
/// end it only when the ref says which pull request it means in one fixed
/// form. A form koto took and the program refused would be a wait that
/// reads armed and never ends, so this stays as narrow as the program's own
/// read.
pub fn is_pull_url(r: &str) -> bool {
    let name = |s: &str| {
        (1..=MAX_PULL_NAME).contains(&s.len())
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let number = |s: &str| {
        (1..=9).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
    };
    if r.len() > MAX_PULL_URL {
        return false;
    }
    let Some(path) = r.strip_prefix("https://github.com/") else {
        return false;
    };
    let parts: Vec<&str> = path.split('/').collect();
    matches!(parts[..], [owner, repo, "pull", n] if name(owner) && name(repo) && number(n))
}

/// Whether a wake program is assumed to be able to end `item`: a `time`
/// item, or a `checks` item whose `ref` is a pull request's exact URL
/// ([`is_pull_url`]).
fn watchable(item: &WaitItem) -> bool {
    match item.kind {
        WaitItemKind::Time => true,
        WaitItemKind::Checks => item
            .target
            .get("ref")
            .and_then(Value::as_str)
            .is_some_and(is_pull_url),
        _ => false,
    }
}

/// Give each of `items` that has no signal, and that a wake program is
/// assumed to be able to end, the signal `{kind: watcher, name: <program>}`.
/// With no `program` nothing changes, and a signal an item names itself is
/// never replaced.
pub fn fill_signals(items: &mut [WaitItem], program: Option<&str>) {
    let Some(program) = program else {
        return;
    };
    for item in items {
        if item.signal.is_none() && watchable(item) {
            item.signal = Some(WaitSignal::Watcher {
                name: program.to_string(),
            });
        }
    }
}

/// Why the first of `items` that nothing will end has to name a signal, or
/// `None` when every item has something to end it. Called after
/// [`fill_signals`] with the same `program`. A `session`, `need`, `task` or
/// `next-instruction` item needs no signal: its kind says what ends it.
pub fn needs_signal(items: &[WaitItem], program: Option<&str>) -> Option<String> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.signal.is_none())
        .find_map(|(i, item)| match (item.kind, program) {
            (WaitItemKind::Event, _) => Some(event_needs_signal(i)),
            (WaitItemKind::Checks, Some(_)) => Some(format!(
                "item {i} (checks) has no signal, and its `ref` isn't a pull request's exact \
                 URL; write `ref` as {PULL_URL_FORM}, or add a \"signal\" saying what will wake \
                 the session"
            )),
            (WaitItemKind::Checks | WaitItemKind::Time, None) => {
                let kind = if item.kind == WaitItemKind::Time {
                    "time"
                } else {
                    "checks"
                };
                Some(format!(
                    "item {i} ({kind}) has no signal, and no program that wakes stopped sessions \
                     started this one; add a \"signal\" saying what will wake the session"
                ))
            }
            _ => None,
        })
}

/// Why event item `i`, which has no signal, is refused.
fn event_needs_signal(i: usize) -> String {
    format!("item {i} (event) has no signal; an event item must say what will wake the session")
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
///
/// An `event` item with no signal is refused here too, since no run of the
/// template could end it. A `time` or `checks` item with none passes:
/// whether a wake program will end it depends on the session that reaches
/// the state.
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
    let items = check_items(&Value::Array(swapped))?;
    match items
        .iter()
        .position(|it| it.kind == WaitItemKind::Event && it.signal.is_none())
    {
        Some(i) => Err(event_needs_signal(i)),
        None => Ok(()),
    }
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
                NeedStanding::Closed { state, .. } => format!("which is already {state}"),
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

    /// The refs a wake program reads as a pull request, and near misses it
    /// refuses. A wake program tests its own parser on the same list, so a
    /// change here that the program doesn't make too is a wait that reads
    /// armed and never ends.
    #[test]
    fn only_a_pull_requests_exact_url_is_taken() {
        let name = "a".repeat(100);
        for r in [
            "https://github.com/acme/app/pull/7".to_string(),
            "https://github.com/acme/my.app_x-1/pull/123456789".to_string(),
            format!("https://github.com/{name}/{name}/pull/1"),
        ] {
            assert!(is_pull_url(&r), "refused {r:?}");
        }
        let long = "a".repeat(101);
        let mut refs: Vec<String> = [
            "",
            "0123456789abcdef0123456789abcdef01234567",
            "acme/app#7",
            "https://github.com/acme/app/pull/",
            "https://github.com/acme/app/pull",
            "https://github.com/acme/app/pulls/7",
            "https://github.com/acme/app/issues/7",
            "https://github.com/acme/app/PULL/7",
            "https://gitlab.com/acme/app/pull/7",
            "https://GitHub.com/acme/app/pull/7",
            "HTTPS://github.com/acme/app/pull/7",
            "https://www.github.com/acme/app/pull/7",
            "https://github.com.evil.example/acme/app/pull/7",
            "http://github.com/acme/app/pull/7",
            "https://github.com:443/acme/app/pull/7",
            "https://user@github.com/acme/app/pull/7",
            "https://github.com/../app/pull/7",
            "https://github.com/./app/pull/7",
            "https://github.com/acme/../pull/7",
            "https://github.com/acme%2Fapp/x/pull/7",
            "https://github.com/ac me/app/pull/7",
            "https://github.com/acm\u{e9}/app/pull/7",
            "https://github.com/acme\\app/pull/7",
            "https://github.com//app/pull/7",
            "https://github.com/acme//pull/7",
            " https://github.com/acme/app/pull/7",
        ]
        .map(str::to_string)
        .to_vec();
        for n in [
            "7?x=1",
            "7#discussion",
            "7/",
            "7/files",
            "0",
            "07",
            "1234567890",
            "-1",
            "+1",
            "x",
            "7\n",
            "7 ",
            "\u{667}",
        ] {
            refs.push(format!("https://github.com/acme/app/pull/{n}"));
        }
        refs.push(format!("https://github.com/{long}/app/pull/7"));
        refs.push(format!("https://github.com/acme/{long}/pull/7"));
        refs.push(format!(
            "https://github.com/acme/app/pull/{}",
            "7".repeat(500)
        ));
        for r in refs {
            assert!(!is_pull_url(&r), "accepted {r:?}");
        }
    }

    const PR: &str = "https://github.com/acme/app/pull/7";

    #[test]
    fn a_wake_program_signals_only_the_items_it_can_end() {
        let own = json!({"kind": "schedule"});
        let raw = json!([
            {"kind": "time", "at": "2026-12-17T20:40:00Z"},
            {"kind": "checks", "ref": PR, "checks": ["build"]},
            {"kind": "checks", "ref": "acme/app#7", "checks": ["build"]},
            {"kind": "time", "at": "2026-12-17T20:40:00Z", "signal": own},
            {"kind": "event", "event": "e"},
            {"kind": "session", "sessions": ["a"]},
            {"kind": "need", "needs": ["a1b2/000000000007"]},
            {"kind": "task", "task": "b7"},
        ]);
        let plain = check_items(&raw).unwrap();
        let mut items = plain.clone();
        fill_signals(&mut items, None);
        assert_eq!(items, plain, "no program, no change");
        fill_signals(&mut items, Some("waker"));
        let watcher = Some(WaitSignal::Watcher {
            name: "waker".to_string(),
        });
        for (i, item) in items.iter().enumerate() {
            let want = if i < 2 {
                watcher.clone()
            } else {
                plain[i].signal.clone()
            };
            assert_eq!(item.signal, want, "item {i}");
        }
    }

    #[test]
    fn an_item_nothing_will_end_is_named() {
        let why = |v: Value, program: Option<&str>| {
            let mut items = check_items(&v).unwrap();
            fill_signals(&mut items, program);
            needs_signal(&items, program)
        };
        let task = json!({"kind": "task", "task": "b7"});
        let time = json!({"kind": "time", "at": "2026-12-17T20:40:00Z"});
        let event = json!({"kind": "event", "event": "e"});
        for program in [None, Some("waker")] {
            assert_eq!(
                why(json!([task, event]), program).as_deref(),
                Some(
                    "item 1 (event) has no signal; an event item must say what will wake the \
                     session"
                )
            );
            for v in [
                json!([task]),
                json!([{"kind": "session", "sessions": ["a"]}]),
                json!([{"kind": "need", "needs": ["a1b2/000000000007"]}]),
                json!([{"kind": "next-instruction"}]),
                json!([{"kind": "event", "event": "e", "signal": {"kind": "schedule"}}]),
            ] {
                assert_eq!(why(v.clone(), program), None, "{v}");
            }
        }
        assert_eq!(
            why(json!([task, task, time]), None).as_deref(),
            Some(
                "item 2 (time) has no signal, and no program that wakes stopped sessions started \
                 this one; add a \"signal\" saying what will wake the session"
            )
        );
        assert_eq!(why(json!([time]), Some("waker")), None);
        let checks = |r: &str| json!([{"kind": "checks", "ref": r, "checks": ["build"]}]);
        assert_eq!(why(checks(PR), Some("waker")), None);
        let msg = why(checks(PR), None).unwrap();
        assert!(
            msg.contains("item 0 (checks)") && msg.contains("no program"),
            "{msg}"
        );
        let msg = why(checks("acme/app#7"), Some("waker")).unwrap();
        assert!(
            msg.contains("item 0 (checks)")
                && msg.contains(PULL_URL_FORM)
                && msg.contains("signal"),
            "{msg}"
        );
    }

    #[test]
    fn a_template_event_with_no_signal_is_refused_and_time_and_checks_are_not() {
        let event = json!({"kind": "event", "event": "{{WHAT}}"});
        let time = json!({"kind": "time", "at": "{{DEADLINE}}"});
        let checks = json!({"kind": "checks", "ref": "{{PR}}", "checks": ["build"]});
        assert_eq!(check_template_items(&json!([time, checks])), Ok(()));
        let msg = check_template_items(&json!([time, event])).unwrap_err();
        assert!(msg.contains("item 1 (event) has no signal"), "{msg}");
        let signaled =
            json!([{"kind": "event", "event": "e", "signal": {"kind": "watcher", "name": "w"}}]);
        assert_eq!(check_template_items(&signaled), Ok(()));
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
