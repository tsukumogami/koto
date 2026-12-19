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
//! - A child that is anywhere else is running.
//! - A child that can't be read is reported as such: whether it runs isn't
//!   known, so the replace refuses.
//! - A child with no log in the bucket, or whose name another session holds,
//!   is gone: it was removed, or its spawn never landed. The parent's own
//!   reads treat it the same way.

use std::collections::HashSet;

use serde_json::Value;

use crate::engine::persistence::derive_state_from_log;
use crate::engine::terminal_result::recorded_result_for_current_arrival;
use crate::engine::types::{Event, EventPayload, StateFileHeader};
use crate::session::cloud::{CloudBackend, TEMPLATE_OBJECT};

/// A registered child that keeps its parent from being replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Held {
    /// It is at `state`, which isn't terminal.
    Running { name: String, state: String },
    /// Its log, or the template that says whether it finished, can't be read.
    Unreadable { name: String, why: String },
}

/// Every child registered in `events`, at any depth and in any epoch, that
/// the bucket shows running or can't answer for. `prefixes` are the
/// workspace prefixes a child can live under, the likeliest first.
pub(super) fn held(cloud: &CloudBackend, prefixes: &[String], events: &[Event]) -> Vec<Held> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = registered(events);
    while !todo.is_empty() {
        let mut below = Vec::new();
        for (name, id) in todo {
            if !seen.insert(id.clone()) {
                continue;
            }
            match read(cloud, prefixes, &name, &id) {
                Ok(None) => {}
                Ok(Some(child)) => {
                    below.extend(registered(&child.events));
                    match child.running(cloud) {
                        Ok(None) => {}
                        Ok(Some(state)) => out.push(Held::Running { name, state }),
                        Err(why) => out.push(Held::Unreadable { name, why }),
                    }
                }
                Err(why) => out.push(Held::Unreadable { name, why }),
            }
        }
        todo = below;
    }
    out
}

/// The name and session id of each child `events` registers, in log order.
fn registered(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ChildRegistered(r) => Some((r.name.clone(), r.session_id.clone())),
            _ => None,
        })
        .collect()
}

/// A child's log as the bucket holds it.
struct Child {
    /// `<prefix>/<name>/`.
    place: String,
    header: StateFileHeader,
    events: Vec<Event>,
}

/// The registered child `name` with session id `id`, from the first of
/// `prefixes` that holds it, or `None` when none does.
fn read(
    cloud: &CloudBackend,
    prefixes: &[String],
    name: &str,
    id: &str,
) -> Result<Option<Child>, String> {
    let mut failed = None;
    for prefix in prefixes {
        let pulled = match cloud.pull_for_fence(prefix, name) {
            Ok(None) => continue,
            Ok(Some(pulled)) => pulled,
            Err(e) => {
                failed.get_or_insert_with(|| format!("{e:#}"));
                continue;
            }
        };
        let line = pulled.bytes().split(|b| *b == b'\n').next();
        let header: StateFileHeader = match serde_json::from_slice(line.unwrap_or_default()) {
            Ok(header) => header,
            Err(e) => {
                failed.get_or_insert_with(|| format!("its header doesn't parse: {e}"));
                continue;
            }
        };
        if header.session_id == id {
            return Ok(Some(Child {
                place: format!("{prefix}/{name}/"),
                header,
                events: pulled.events,
            }));
        }
    }
    match failed {
        Some(why) => Err(why),
        None => Ok(None),
    }
}

impl Child {
    /// The state the child is at, or `None` when its run has ended.
    ///
    /// A cancel and a recorded result say so in the log itself. A terminal
    /// state with neither (a child created already skipped) is known only
    /// from the compiled template, read from the bucket beside the log.
    fn running(&self, cloud: &CloudBackend) -> Result<Option<String>, String> {
        let ended = self
            .events
            .iter()
            .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
            || recorded_result_for_current_arrival(&self.events).is_some();
        if ended {
            return Ok(None);
        }
        let Some(state) = derive_state_from_log(&self.events) else {
            return Err("its log shows no state".to_string());
        };
        let key = format!("{}{TEMPLATE_OBJECT}", self.place);
        let bytes = cloud
            .replace_get(&key)
            .map_err(|e| format!("its compiled template can't be read: {e:#}"))?
            .ok_or_else(|| {
                format!("it is at '{state}', and the bucket holds no compiled template for it")
            })?;
        if crate::session::sync_stamp::sha256_hex(&bytes) != self.header.template_hash {
            return Err(format!(
                "it is at '{state}', and the bucket's compiled template isn't the one it runs"
            ));
        }
        let template: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("its compiled template doesn't parse: {e}"))?;
        let terminal = template["states"][state.as_str()]["terminal"] == Value::Bool(true);
        Ok((!terminal).then_some(state))
    }
}
