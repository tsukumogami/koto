//! The read-side projection of a request log.
//!
//! Every field a consumer reads about a request is derived here by
//! replaying the log. Nothing in this module writes, and nothing it
//! produces is stored: in particular [`LegDisposition`] is computed at
//! replay time and never serialized into an event, which is what makes
//! "the view cannot disagree with the log" structural rather than a
//! discipline someone has to keep
//! (DESIGN-request-lifecycle.md Decision 2).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::engine::request_store::{RequestHeader, RequestStoreError};
use crate::engine::types::{
    CloseDisposition, Event, EventPayload, LegAttach, LegDeclaration, LegDisposition,
    LegResultSource, LegStamp, RequestState, TemplateIdentity, WorkflowResult,
};

/// One mid-flight progress append on a leg.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgressEntry {
    /// The appending event's own sequence number. This — not the
    /// timestamp — is the ordering key: two appends in the same
    /// millisecond still have distinct sequence numbers.
    pub seq: u64,
    /// RFC 3339 UTC timestamp the append was recorded at.
    pub timestamp: String,
    /// Caller-supplied content, in a [`BTreeMap`] so the serialized
    /// form is byte-stable across reads.
    pub content: BTreeMap<String, serde_json::Value>,
    /// Audit attribution, not authorization: koto has no principal
    /// authentication and this field asserts nothing about identity.
    pub issued_by: Option<String>,
}

/// One leg's projected state.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LegView {
    pub name: String,
    pub declaration: LegDeclaration,
    /// Derived at replay; see the module comment.
    pub disposition: LegDisposition,
    pub bound_child: Option<String>,
    /// The dispatch epoch captured when the leg was bound. The leg's
    /// mutating paths fence against this rather than against the
    /// child's header, which can disappear on the child's terminal tick
    /// while this record outlives it.
    ///
    /// Never serialized. koto compares against it; nobody is handed it.
    /// The leg pointer a delegate reads deliberately omits the epoch so
    /// a displaced agent cannot present the current value — and emitting
    /// it in `koto request get` would hand back exactly what the pointer
    /// withholds, one command later. Same-uid readers can still open the
    /// log, so this is confused-agent hygiene rather than a boundary,
    /// but koto should not do the work for them.
    #[serde(skip_serializing)]
    pub bound_epoch: Option<u32>,
    /// `"self"` when the bound session attached itself through `koto
    /// request attach`, which is what refuses the fenced verbs on this
    /// leg. Omitted for a coordinator's bind and for an unbound leg, so
    /// those legs read exactly as they did before attach existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach: Option<LegAttach>,
    /// The self-attached session's template identity, as the bind event
    /// recorded it. Omitted when absent, like `attach`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_template: Option<TemplateIdentity>,
    /// The process that bound the leg, as koto observed it there: its
    /// harness session id, anchor and the label `observed`, each `unknown`
    /// when koto couldn't read it. Set for a self-attach and for a
    /// coordinator's bind alike, whatever `issued_by` claims. Omitted for
    /// an unbound leg and for a bind written before koto stamped them, so a
    /// missing stamp reads differently from an unknown one. It is the
    /// latest bind's stamp: a coordinator's re-record at a new dispatch
    /// epoch replaces it, while the log keeps every earlier one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_by: Option<LegStamp>,
    /// Whether the bound session was replaced through `koto init
    /// --supersede`, which strands the leg: the successor can't bind it,
    /// so a coordinator waiting on it closes it by abandoning its
    /// request. Replay never sets it, since the request's log holds no
    /// such event: [`super::mark_bound_superseded`] reads it from the
    /// bound session's own supersede fence when the view is rendered.
    /// `None` on an unbound leg, on a view nothing marked, and on one
    /// whose session store couldn't be opened; serialized only when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_superseded: Option<bool>,
    pub result: Option<WorkflowResult>,
    /// Which path recorded the result: promoted from the bound
    /// session's terminal tick, recorded explicitly, or recorded by koto
    /// when it refused the session that was to answer the leg.
    pub result_source: Option<LegResultSource>,
    /// The terminal state a promoted result came from, as the promotion
    /// recorded it. Omitted for explicit and refused results and for
    /// results promoted before koto recorded it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_final_state: Option<String>,
    /// The process that wrote the leg's result, as koto observed it in
    /// that process: its harness session id, anchor and the label
    /// `observed`, each value `unknown` when koto could not read it. Set
    /// for every result path (promoted, explicit, refused), whatever
    /// `issued_by` claims. Omitted when there is no result, and for a
    /// result written before koto stamped them, so a missing stamp reads
    /// differently from an unknown one. The event carries it as
    /// `observed`; the view keeps the name `promoted_by` for every path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promoted_by: Option<LegStamp>,
    /// Whether the result on a self-attached leg was written by a process
    /// other than the one that attached it: `true` when the two harness ids
    /// differ or either is `unknown`, `false` when both are the same known
    /// id. Derived at replay from `bound_by` and `promoted_by`; no event
    /// carries it, and koto refuses nothing on it.
    ///
    /// Omitted when it can't be said or doesn't apply: on a coordinator's
    /// bind (the dispatched child that promotes is a different process by
    /// design), before the leg has a result, and when either stamp is
    /// missing because koto wrote that event before it stamped them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub different_driver: Option<bool>,
    /// The rationale recorded when the leg was abandoned. Read by the
    /// abandonment notice, which needs the verbatim text.
    pub abandoned_rationale: Option<String>,
    pub progress: Vec<ProgressEntry>,
}

impl LegView {
    /// Whether a root session bound this leg to itself.
    pub fn is_self_attached(&self) -> bool {
        self.attach == Some(LegAttach::SelfAttached)
    }

    /// `different_driver` as the leg's fields now stand; see that field.
    /// Replay calls it after every event that sets `attach`, `bound_by` or
    /// the result, so an arm that changes one of them must call it too.
    fn derive_different_driver(&self) -> Option<bool> {
        if !self.is_self_attached() || self.result.is_none() {
            return None;
        }
        let (bound, promoted) = (self.bound_by.as_ref()?, self.promoted_by.as_ref()?);
        let unknown = |s: &LegStamp| s.harness_id == LegStamp::UNKNOWN;
        Some(unknown(bound) || unknown(promoted) || bound.harness_id != promoted.harness_id)
    }

    fn new(name: String, declaration: LegDeclaration) -> Self {
        Self {
            name,
            declaration,
            disposition: LegDisposition::Open,
            bound_child: None,
            bound_epoch: None,
            attach: None,
            bound_template: None,
            bound_by: None,
            bound_superseded: None,
            result: None,
            result_source: None,
            result_final_state: None,
            promoted_by: None,
            different_driver: None,
            abandoned_rationale: None,
            progress: Vec::new(),
        }
    }
}

/// How many legs sit in each disposition.
///
/// Every surface that reports on a request reports these four numbers,
/// so they are derived once here rather than recounted per caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LegCounts {
    pub total: usize,
    pub open: usize,
    pub resolved: usize,
    pub abandoned: usize,
}

/// A request log replayed into readable state.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestView {
    pub header: RequestHeader,
    pub request_state: RequestState,
    pub close_disposition: Option<CloseDisposition>,
    /// The request-level shared context recorded at creation. Present
    /// here because the creation path accepts shared inputs, and
    /// accepting something that can never be read back would make it
    /// write-only.
    pub inputs: Option<serde_json::Value>,
    /// Legs in canonical (name) order, so two reads of an unchanged
    /// request serialize byte-identically.
    pub legs: BTreeMap<String, LegView>,
    /// The sequence number of the last event on the log. Derived
    /// rather than counted: a count can decrease if history is ever
    /// compacted, and monotonicity is already enforced by the reader's
    /// sequence-gap check (DESIGN-request-lifecycle.md Decision 2).
    pub revision: u64,
}

impl RequestView {
    /// Count legs by disposition.
    pub fn leg_counts(&self) -> LegCounts {
        let mut counts = LegCounts {
            total: self.legs.len(),
            open: 0,
            resolved: 0,
            abandoned: 0,
        };
        for leg in self.legs.values() {
            match leg.disposition {
                LegDisposition::Open => counts.open += 1,
                LegDisposition::Resolved => counts.resolved += 1,
                LegDisposition::Abandoned => counts.abandoned += 1,
            }
        }
        counts
    }

    /// Borrow one leg, or report it missing.
    pub fn leg(&self, leg_name: &str) -> Result<&LegView, RequestStoreError> {
        self.legs
            .get(leg_name)
            .ok_or_else(|| RequestStoreError::LegNotFound {
                request_id: self.header.request_id.clone(),
                leg_name: leg_name.to_string(),
            })
    }
}

/// Replay `events` onto `header`.
///
/// Unrecognized payloads — including the `Unknown` fallthrough a newer
/// koto's events land in — are skipped rather than rejected, which is
/// what keeps an older build's read of a newer log a graceful
/// degradation instead of a hard error.
pub fn project(header: RequestHeader, events: &[Event]) -> Result<RequestView, RequestStoreError> {
    let request_id = header.request_id.clone();
    let mut view = RequestView {
        header,
        request_state: RequestState::Open,
        close_disposition: None,
        inputs: None,
        legs: BTreeMap::new(),
        revision: 0,
    };
    let mut seen_created = false;

    for event in events {
        view.revision = event.seq;

        // Guard against two logs having been interleaved into one
        // file — a case flock cannot prevent over a network
        // filesystem, and one that would otherwise project as a
        // plausible-looking request built from another's events.
        if let Some(event_request_id) = payload_request_id(&event.payload) {
            if event_request_id != request_id {
                return Err(RequestStoreError::Corrupt {
                    request_id: request_id.clone(),
                    reason: format!(
                        "event at seq {} belongs to request '{}'",
                        event.seq, event_request_id
                    ),
                });
            }
        }

        match &event.payload {
            EventPayload::RequestCreated { legs, inputs, .. } => {
                if seen_created {
                    return Err(RequestStoreError::Corrupt {
                        request_id: request_id.clone(),
                        reason: format!("a second request.created event at seq {}", event.seq),
                    });
                }
                seen_created = true;
                view.inputs = inputs.clone();
                for (name, declaration) in legs {
                    view.legs.insert(
                        name.clone(),
                        LegView::new(name.clone(), declaration.clone()),
                    );
                }
            }
            EventPayload::RequestLegBound {
                leg_name,
                child_session_id,
                dispatch_epoch,
                attach,
                template,
                observed,
                ..
            } => {
                let leg = leg_mut(&mut view.legs, &request_id, leg_name, event.seq)?;
                leg.bound_child = Some(child_session_id.clone());
                leg.bound_epoch = *dispatch_epoch;
                leg.attach = *attach;
                leg.bound_template = template.clone();
                leg.bound_by = observed.clone();
                leg.different_driver = leg.derive_different_driver();
            }
            EventPayload::RequestLegProgress {
                leg_name,
                content,
                issued_by,
                ..
            } => {
                let leg = leg_mut(&mut view.legs, &request_id, leg_name, event.seq)?;
                leg.progress.push(ProgressEntry {
                    seq: event.seq,
                    timestamp: event.timestamp.clone(),
                    content: content.clone(),
                    issued_by: issued_by.clone(),
                });
            }
            EventPayload::RequestLegResult {
                leg_name,
                result,
                source,
                final_state,
                observed,
                ..
            } => {
                let leg = leg_mut(&mut view.legs, &request_id, leg_name, event.seq)?;
                leg.result = Some(result.clone());
                leg.result_source = Some(*source);
                leg.result_final_state = final_state.clone();
                leg.promoted_by = observed.clone();
                leg.different_driver = leg.derive_different_driver();
                // Abandonment wins if it got there first: the write
                // path rejects a result on an abandoned leg, so a log
                // carrying both can only be one written by a build
                // whose rules differed.
                if leg.disposition == LegDisposition::Open {
                    leg.disposition = LegDisposition::Resolved;
                }
            }
            EventPayload::RequestLegAbandoned {
                leg_name,
                rationale,
                ..
            } => {
                let leg = leg_mut(&mut view.legs, &request_id, leg_name, event.seq)?;
                leg.abandoned_rationale = Some(rationale.clone());
                leg.disposition = LegDisposition::Abandoned;
            }
            EventPayload::RequestClosed { disposition, .. } => {
                view.request_state = RequestState::Closed;
                view.close_disposition = Some(*disposition);
            }
            // Any other payload on a request log is either a newer
            // koto's event landing in `Unknown` or a session-family
            // event that has no business here. Both are skipped.
            _ => {}
        }
    }

    if !seen_created {
        return Err(RequestStoreError::Corrupt {
            request_id,
            reason: "no request.created event on the log".to_string(),
        });
    }

    Ok(view)
}

/// Borrow a declared leg for mutation, or report the log inconsistent.
///
/// A leg event naming a leg the creation event never declared means
/// the log disagrees with itself; there is no sensible projection, so
/// it is corruption rather than something to skip.
fn leg_mut<'a>(
    legs: &'a mut BTreeMap<String, LegView>,
    request_id: &str,
    leg_name: &str,
    seq: u64,
) -> Result<&'a mut LegView, RequestStoreError> {
    legs.get_mut(leg_name)
        .ok_or_else(|| RequestStoreError::Corrupt {
            request_id: request_id.to_string(),
            reason: format!("event at seq {seq} names undeclared leg '{leg_name}'"),
        })
}

/// The `request_id` carried by any of the six request payloads.
fn payload_request_id(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::RequestCreated { request_id, .. }
        | EventPayload::RequestLegBound { request_id, .. }
        | EventPayload::RequestLegProgress { request_id, .. }
        | EventPayload::RequestLegResult { request_id, .. }
        | EventPayload::RequestLegAbandoned { request_id, .. }
        | EventPayload::RequestClosed { request_id, .. } => Some(request_id),
        _ => None,
    }
}
