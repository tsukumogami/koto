//! The children of a session being replaced, read from the bucket.
//!
//! Under the cloud backend a child can run on another host, with no copy
//! or an old one in this host's mirror, so the mirror alone can't show that
//! a session stands alone. The parent's own log can: every child is
//! registered there, by name and session id, before it is created
//! (DESIGN-parent-child-list.md). This module reads each registered child's
//! log at its key in the bucket, and the children that child registered in
//! turn, with one GET each and no listing.
//!
//! - A child whose log shows it finished or cancelled is no tie.
//! - A child that is anywhere else is running, even one whose result its
//!   parent collected: it may have been taken back out of its end since.
//! - A child that can't be read is reported as such: whether it runs isn't
//!   known, so the replace refuses.
//! - A child with no log in the bucket under its registered id is missing.
//!   It may have been removed, its spawn may have failed, or it may be
//!   running on a host whose uploads fail: the parent's log reads the same
//!   for all three, so the replace refuses unless the caller says with
//!   `--child-gone` that it has stopped. One whose result its parent
//!   collected did finish, and is no tie; the children it registered can't
//!   be listed then, so a missing one among them goes unreported.
//!
//! A name can have several session ids, and each one is looked for. A name
//! is given out again when neither the host that does it nor the bucket has
//! a session there, which doesn't show that the earlier one stopped: it may
//! be running on a host that couldn't upload it.
//!
//! A parent moved aside by a later run of its name (`run` to `run_r1`) takes
//! its children with it, and its log still registers them under the names
//! they had. A child whose registered name doesn't hold its id is looked
//! for at the name the move gave it, and reported under that one.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::engine::persistence::derive_state_from_log;
use crate::engine::terminal_result::recorded_result_for_current_arrival;
use crate::engine::types::{Event, EventPayload, StateFileHeader};
use crate::session::cloud::{is_network_failure, CloudBackend, TEMPLATE_OBJECT};

/// What the bucket says about a registered child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// It is at `state`, which isn't terminal.
    Running { state: String },
    /// Its run has ended, or its parent collected its result.
    Finished,
    /// Its log, or the template that says whether it finished, can't be read.
    Unreadable(Unread),
    /// The bucket holds no log with its registered session id.
    Missing { id: String },
}

/// Why a child can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub why: String,
    /// Whether the network is the cause, so a retry can clear it.
    pub network: bool,
}

impl Unread {
    fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            network: false,
        }
    }

    fn request(e: &anyhow::Error, why: String) -> Self {
        Self {
            why,
            network: is_network_failure(e),
        }
    }
}

/// The missing children the caller says have stopped, which the replace
/// reads once more before it seals.
#[derive(Debug, Clone, Default)]
pub struct Gone {
    /// The session being replaced.
    pub source: String,
    /// The workspace prefixes they were looked for under.
    pub prefixes: Vec<String>,
    /// Each one's registered name and session id.
    pub children: Vec<(String, String)>,
}

impl Gone {
    /// Their names, each once however many of its sessions are missing.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.children.iter().map(|(name, _)| name.clone()).collect();
        names.dedup();
        names
    }

    /// The first of these children that isn't missing any more, with what
    /// the bucket says about it now.
    pub(super) fn back(&self, cloud: &CloudBackend) -> Option<(String, Found)> {
        self.children.iter().find_map(|(name, id)| {
            match read(cloud, &self.prefixes, &self.source, name, id) {
                Ok(None) => None,
                Ok(Some(child)) => Some((name.clone(), child.found(cloud))),
                Err(e) => Some((name.clone(), Found::Unreadable(e))),
            }
        })
    }
}

/// The entry of a `replace_child_not_missing` refusal for `name`, which is
/// `found` rather than missing, or registered nowhere below the source.
pub fn refused_name(name: &str, found: Option<&Found>) -> Value {
    let (status, detail) = match found {
        Some(Found::Running { state }) => ("running", format!("the bucket has it at '{state}'")),
        Some(Found::Finished) => (
            "finished",
            "its run has ended, so it's no tie and needs no flag".to_string(),
        ),
        Some(Found::Unreadable(e)) => ("unreadable", e.why.clone()),
        Some(Found::Missing { .. }) => ("missing", "the bucket has no log for it".to_string()),
        None => (
            "not_registered",
            "no log below the session being replaced registers a child of that name".to_string(),
        ),
    };
    json!({"name": name, "status": status, "detail": detail})
}

/// Every child registered in `events`, the log of `source`, at any depth and
/// in any epoch, with what the bucket says about it. `prefixes` are the
/// workspace prefixes a child can live under, the likeliest first.
pub fn survey(
    cloud: &CloudBackend,
    prefixes: &[String],
    source: &str,
    events: &[Event],
) -> Vec<(String, Found)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = registered(events);
    while !todo.is_empty() {
        let mut below = Vec::new();
        for child in todo {
            if !seen.insert(child.id.clone()) {
                continue;
            }
            let mut name = child.name;
            let found = match read(cloud, prefixes, source, &name, &child.id) {
                Ok(None) if child.collected => Found::Finished,
                Ok(None) => Found::Missing { id: child.id },
                Ok(Some(log)) => {
                    below.extend(registered(&log.events));
                    let found = log.found(cloud);
                    name = log.name;
                    found
                }
                Err(e) => Found::Unreadable(e),
            };
            out.push((name, found));
        }
        todo = below;
    }
    out
}

/// A child as its parent's log has it.
struct Registered {
    name: String,
    id: String,
    /// The parent recorded its result after it last registered it.
    collected: bool,
}

/// Each child `events` registers, once per session id, in log order.
fn registered(events: &[Event]) -> Vec<Registered> {
    let mut out: Vec<Registered> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for e in events {
        match &e.payload {
            EventPayload::ChildRegistered(r) => {
                // A retry in place registers the same id again, which puts
                // the child back among the uncollected.
                if let Some(&i) = at.get(&r.session_id) {
                    out[i].collected = false;
                    continue;
                }
                at.insert(r.session_id.clone(), out.len());
                out.push(Registered {
                    name: r.name.clone(),
                    id: r.session_id.clone(),
                    collected: false,
                });
            }
            EventPayload::ChildCompleted {
                session_id: Some(id),
                ..
            } => {
                if let Some(&i) = at.get(id) {
                    out[i].collected = true;
                }
            }
            _ => {}
        }
    }
    out
}

/// A child's log as the bucket holds it.
struct Child {
    /// The name it was found under.
    name: String,
    /// `<prefix>/<name>/`.
    place: String,
    header: StateFileHeader,
    events: Vec<Event>,
}

/// The name a child registered as `name` has once the session above it is
/// called `source`: a move renames the part before the first `.` and nothing
/// else, so only `source`'s own first part counts. `None` when that is the
/// name it already has.
fn moved_name(source: &str, name: &str) -> Option<String> {
    let moved_top = source.split('.').next().unwrap_or(source);
    let (top, rest) = name.split_once('.')?;
    (top != moved_top).then(|| format!("{moved_top}.{rest}"))
}

/// The child registered as `name` with session id `id` below `source`: under
/// that name or, when no prefix holds the id there, under the name a move of
/// `source` gave it. `None` when neither does. A read that failed counts
/// only when the child wasn't found.
fn read(
    cloud: &CloudBackend,
    prefixes: &[String],
    source: &str,
    name: &str,
    id: &str,
) -> Result<Option<Child>, Unread> {
    let registered = read_at(cloud, prefixes, name, id);
    if matches!(registered, Ok(Some(_))) {
        return registered;
    }
    let Some(moved) = moved_name(source, name) else {
        return registered;
    };
    match read_at(cloud, prefixes, &moved, id) {
        Ok(None) => registered,
        found => found,
    }
}

/// The session named `name` with session id `id`, from the first of
/// `prefixes` that holds it, or `None` when none does.
fn read_at(
    cloud: &CloudBackend,
    prefixes: &[String],
    name: &str,
    id: &str,
) -> Result<Option<Child>, Unread> {
    let mut failed = None;
    for prefix in prefixes {
        let pulled = match cloud.pull_for_fence(prefix, name) {
            Ok(None) => continue,
            Ok(Some(pulled)) => pulled,
            Err(e) => {
                failed.get_or_insert_with(|| Unread::request(&e, format!("{e:#}")));
                continue;
            }
        };
        let line = pulled.bytes().split(|b| *b == b'\n').next();
        let header: StateFileHeader = match serde_json::from_slice(line.unwrap_or_default()) {
            Ok(header) => header,
            Err(e) => {
                failed.get_or_insert_with(|| Unread::new(format!("its header doesn't parse: {e}")));
                continue;
            }
        };
        if header.session_id == id {
            return Ok(Some(Child {
                name: name.to_string(),
                place: format!("{prefix}/{name}/"),
                header,
                events: pulled.events,
            }));
        }
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

impl Child {
    fn found(&self, cloud: &CloudBackend) -> Found {
        match self.running(cloud) {
            Ok(None) => Found::Finished,
            Ok(Some(state)) => Found::Running { state },
            Err(e) => Found::Unreadable(e),
        }
    }

    /// The state the child is at, or `None` when its run has ended.
    ///
    /// A cancel and a recorded result say so in the log itself. A terminal
    /// state with neither (a child created already skipped) is known only
    /// from the compiled template, read from the bucket beside the log.
    fn running(&self, cloud: &CloudBackend) -> Result<Option<String>, Unread> {
        let ended = self
            .events
            .iter()
            .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
            || recorded_result_for_current_arrival(&self.events).is_some();
        if ended {
            return Ok(None);
        }
        let Some(state) = derive_state_from_log(&self.events) else {
            return Err(Unread::new("its log shows no state"));
        };
        let key = format!("{}{TEMPLATE_OBJECT}", self.place);
        let bytes = cloud
            .replace_get(&key)
            .map_err(|e| {
                Unread::request(&e, format!("its compiled template can't be read: {e:#}"))
            })?
            .ok_or_else(|| {
                Unread::new(format!(
                    "it is at '{state}', and the bucket holds no compiled template for it"
                ))
            })?;
        if crate::session::sync_stamp::sha256_hex(&bytes) != self.header.template_hash {
            return Err(Unread::new(format!(
                "it is at '{state}', and the bucket's compiled template isn't the one it runs"
            )));
        }
        let template: Value = serde_json::from_slice(&bytes)
            .map_err(|e| Unread::new(format!("its compiled template doesn't parse: {e}")))?;
        let terminal = template["states"][state.as_str()]["terminal"] == Value::Bool(true);
        Ok((!terminal).then_some(state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log of a parent that registered and collected the children in
    /// `lines`: `+name/id` registers one, `-name/id` collects it.
    fn log(lines: &[&str]) -> Vec<Event> {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let (name, id) = line[1..].split_once('/').unwrap();
                let (kind, payload) = match &line[..1] {
                    "+" => (
                        "child_registered",
                        json!({"session_id": id, "name": name, "task_name": name, "epoch": 0}),
                    ),
                    _ => (
                        "child_completed",
                        json!({"child_name": name, "task_name": name, "outcome": "success",
                               "final_state": "done", "session_id": id}),
                    ),
                };
                serde_json::from_value(json!({
                    "seq": i + 1,
                    "timestamp": "2026-01-01T00:00:00Z",
                    "type": kind,
                    "payload": payload,
                }))
                .unwrap()
            })
            .collect()
    }

    /// `(id, collected)` of each child.
    fn read_back(lines: &[&str]) -> Vec<(String, bool)> {
        registered(&log(lines))
            .into_iter()
            .map(|c| (c.id, c.collected))
            .collect()
    }

    #[test]
    fn a_move_renames_only_the_top_of_a_childs_name() {
        assert_eq!(moved_name("run", "run.a"), None);
        assert_eq!(moved_name("run.a", "run.a.b"), None);
        assert_eq!(
            moved_name("run_r1.a", "run.a.b").as_deref(),
            Some("run_r1.a.b")
        );
        assert_eq!(moved_name("run_r1", "run.a").as_deref(), Some("run_r1.a"));
        assert_eq!(
            moved_name("run_r1", "run.a.b").as_deref(),
            Some("run_r1.a.b")
        );
    }

    #[test]
    fn every_session_registered_at_a_name_is_looked_for() {
        assert_eq!(
            read_back(&["+p.a/1", "+p.b/2", "+p.a/3"]),
            [
                ("1".to_string(), false),
                ("2".to_string(), false),
                ("3".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_child_is_collected_until_its_registered_again() {
        assert_eq!(read_back(&["+p.a/1", "-p.a/1"]), [("1".to_string(), true)]);
        assert_eq!(
            read_back(&["+p.a/1", "-p.a/1", "+p.a/1"]),
            [("1".to_string(), false)],
            "a retry in place runs the same session again"
        );
        assert_eq!(
            read_back(&["+p.a/1", "+p.a/2", "-p.a/1"]),
            [("1".to_string(), true), ("2".to_string(), false)],
            "a result for the session before it says nothing about this one"
        );
    }
}
