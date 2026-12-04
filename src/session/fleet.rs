//! The fleet tree's records and pointers in the shared bucket.
//!
//! An anchor's dispatcher record says which session sits above it. It is
//! read from the anchor's own log ([`current`]): the dispatcher its
//! creating `anchor_started` event names, with the workspace prefix that
//! event records beside it. The same read works on a local log and on a
//! state file fetched from the bucket, so a walk on one machine can check
//! a child that lives on another.
//!
//! Each anchor with a dispatcher writes one children pointer under that
//! dispatcher:
//!
//! ```text
//! <D-prefix>/<D>/ctx/koto/dispatched/<C-prefix>/<C>
//! {"v":1,"holder_session_id":"<C's session id>","machine":"<C's machine>","at":"<rfc3339>"}
//! ```
//!
//! The write is a create-only PUT that never overwrites
//! ([`write_pointer`]). A pointer is only a hint: a walk trusts it only
//! when the child's own current dispatcher record names the node the
//! pointer sits under, and the child's header carries the session id the
//! body names. Everything read from a pointer key or body is checked here
//! before any key is built from it ([`parse_pointer_key`],
//! [`parse_pointer_body`]).
//!
//! The pointer is written directly, never through the context store, so no
//! manifest lists it and no push deletes it.

use serde::{Deserialize, Serialize};

use crate::engine::types::{Event, EventPayload};
use crate::session::{Backend, SessionBackend};

/// Where a dispatcher's children pointers sit, under its `ctx/`.
pub const DISPATCHED_AREA: &str = "koto/dispatched";

/// The pointer body's format version.
pub const POINTER_VERSION: u32 = 1;

/// The largest pointer body a reader takes; a larger one is unread.
pub const MAX_POINTER_BYTES: usize = 4 * 1024;

/// The longest machine name or session id a pointer body may carry.
pub const MAX_POINTER_FIELD: usize = 256;

/// The longest session name a pointer key may carry.
pub const MAX_NAME_BYTES: usize = 256;

/// The variable naming the dispatcher's anchor, read by
/// `koto session anchor open` when `--dispatched-by` is not given.
pub const DISPATCHER_ANCHOR_ENV: &str = "KOTO_DISPATCHER_ANCHOR";

/// The variable naming the dispatcher's workspace prefix, read by
/// `koto session anchor open` when `--dispatcher-prefix` is not given.
pub const DISPATCHER_PREFIX_ENV: &str = "KOTO_DISPATCHER_PREFIX";

/// What an unread part names as its machine when no pointer for it was
/// read.
pub const MACHINE_NOT_KNOWN: &str = "machine not known";

/// Whether `prefix` has the shape of a workspace prefix koto derives: 16
/// lowercase hex digits.
pub fn is_workspace_prefix(prefix: &str) -> bool {
    crate::session::cloud::is_workspace_prefix(prefix)
}

/// Whether `name` passes the session-name rule and the length bound, so
/// a key can be built from it.
pub fn is_session_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES && crate::session::validate::validate_session_id(name).is_ok()
}

// ---------------------------------------------------------------------
// The dispatcher record
// ---------------------------------------------------------------------

/// An anchor's current dispatcher: the session above it and that session's
/// workspace prefix, when the record names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatcherRecord {
    pub name: String,
    /// `None` for a record written before koto kept the prefix, or under
    /// a backend with no bucket: the anchor's own prefix stands in
    /// ([`DispatcherRecord::prefix_or`]).
    pub prefix: Option<String>,
}

impl DispatcherRecord {
    /// The dispatcher's prefix, or `own`, the anchor's own prefix, when the
    /// record names none.
    pub fn prefix_or<'a>(&'a self, own: &'a str) -> &'a str {
        self.prefix.as_deref().unwrap_or(own)
    }

    /// Whether this record, read from an anchor whose own prefix is
    /// `own`, names the session `name` under prefix `prefix`.
    pub fn names(&self, prefix: &str, name: &str, own: &str) -> bool {
        self.name == name && self.prefix_or(own) == prefix
    }
}

/// The dispatcher record `events`, one anchor's log in order, holds now.
///
/// The record starts as the dispatcher the creating `anchor_started` names
/// (the first one whose `opened` isn't `continued`), with the prefix that
/// event records beside it. A continue never changes it, nor does a
/// dispatched-by link written later: a link isn't the record.
///
/// Later events that correct the record are read here too, in log order,
/// each replacing what came before; the first such event is added beside
/// the creating one in the loop below. `None` when no creating event names
/// a dispatcher.
pub fn current(events: &[Event]) -> Option<DispatcherRecord> {
    let mut record: Option<DispatcherRecord> = None;
    let mut created = false;
    for event in events {
        match &event.payload {
            EventPayload::AnchorStarted(s) if !created && s.opened != "continued" => {
                created = true;
                record = s.dispatched_by.as_ref().map(|name| DispatcherRecord {
                    name: name.clone(),
                    prefix: s
                        .dispatcher_prefix
                        .clone()
                        .filter(|p| is_workspace_prefix(p)),
                });
            }
            // A correction of the record, once koto writes one, replaces
            // `record` here: it is later than the creating event in the
            // log, so it wins.
            _ => {}
        }
    }
    record.filter(|r| is_session_name(&r.name))
}

// ---------------------------------------------------------------------
// Pointer keys and bodies
// ---------------------------------------------------------------------

/// A children pointer's body. The field order is the one the design
/// states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerBody {
    pub v: u32,
    pub holder_session_id: String,
    pub machine: String,
    pub at: String,
}

/// The prefix every pointer under dispatcher `name` at `prefix` shares:
/// `<prefix>/<name>/ctx/koto/dispatched/`.
pub fn dispatched_root(prefix: &str, name: &str) -> String {
    format!("{prefix}/{name}/ctx/{DISPATCHED_AREA}/")
}

/// The pointer key for child `child` at `child_prefix` under dispatcher
/// `dispatcher` at `dispatcher_prefix`, built from checked parts only.
pub fn pointer_key(
    dispatcher_prefix: &str,
    dispatcher: &str,
    child_prefix: &str,
    child: &str,
) -> Option<String> {
    (is_workspace_prefix(dispatcher_prefix)
        && is_workspace_prefix(child_prefix)
        && is_session_name(dispatcher)
        && is_session_name(child))
    .then(|| {
        format!(
            "{}{child_prefix}/{child}",
            dispatched_root(dispatcher_prefix, dispatcher)
        )
    })
}

/// Why a pointer's key or body wasn't taken. Each is a fixed text.
pub mod reasons {
    pub const KEY_SHAPE: &str = "the pointer key isn't <prefix>/<session>";
    pub const KEY_PREFIX: &str = "the pointer key's prefix isn't 16 lowercase hex digits";
    pub const KEY_NAME: &str = "the pointer key's session name fails the session-name rule";
    pub const KEY_CONTROL: &str = "the pointer key holds a control character";
    pub const BODY_SIZE: &str = "the pointer body is over the size cap";
    pub const BODY_JSON: &str = "the pointer body isn't a pointer's JSON";
    pub const BODY_VERSION: &str = "the pointer body's version isn't one koto reads";
    pub const BODY_FIELD: &str =
        "the pointer body holds an empty, oversized or control-character field";
    pub const BODY_MISSING: &str = "the pointer was listed and then couldn't be found";
    pub const POINTER_READ: &str = "the pointer couldn't be read from the bucket";
    pub const CHILDREN_READ: &str = "the dispatched pointers couldn't be listed";
    pub const CHILD_READ: &str = "the child's state file couldn't be read from the bucket";
    pub const CHILD_PARSE: &str = "the child's state file couldn't be parsed";
    pub const CHILD_SIZE: &str = "the child's state file is over the size cap";
    pub const DECISIONS_READ: &str = "the session's decisions couldn't be read from the bucket";
    pub const ANSWERS_READ: &str =
        "the records aimed at a question couldn't be read from the bucket";
}

/// The child a pointer key names, `(prefix, name)`, from the part of the
/// key after its dispatcher's [`dispatched_root`]; or the reason it isn't
/// one.
pub fn parse_pointer_key(rest: &str) -> Result<(String, String), &'static str> {
    if rest.chars().any(char::is_control) {
        return Err(reasons::KEY_CONTROL);
    }
    let mut parts = rest.split('/');
    let (Some(prefix), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(reasons::KEY_SHAPE);
    };
    if !is_workspace_prefix(prefix) {
        return Err(reasons::KEY_PREFIX);
    }
    if !is_session_name(name) {
        return Err(reasons::KEY_NAME);
    }
    Ok((prefix.to_string(), name.to_string()))
}

/// A pointer body read from the bucket, checked: within the size cap,
/// JSON of the pointer's shape at a version koto reads, and every field
/// non-empty, bounded and free of control characters.
pub fn parse_pointer_body(bytes: &[u8]) -> Result<PointerBody, &'static str> {
    if bytes.len() > MAX_POINTER_BYTES {
        return Err(reasons::BODY_SIZE);
    }
    let body: PointerBody = serde_json::from_slice(bytes).map_err(|_| reasons::BODY_JSON)?;
    if body.v != POINTER_VERSION {
        return Err(reasons::BODY_VERSION);
    }
    let field_ok =
        |s: &str| !s.is_empty() && s.len() <= MAX_POINTER_FIELD && !s.chars().any(char::is_control);
    if !field_ok(&body.holder_session_id) || !field_ok(&body.machine) || !field_ok(&body.at) {
        return Err(reasons::BODY_FIELD);
    }
    Ok(body)
}

/// `s` as an unread part or a machine prints it: control characters
/// escaped and cut to [`MAX_POINTER_FIELD`] characters, so nothing read
/// from the bucket reaches a terminal raw.
pub fn shown(s: &str) -> String {
    let escaped: String = s.chars().flat_map(char::escape_debug).collect();
    escaped.chars().take(MAX_POINTER_FIELD).collect()
}

// ---------------------------------------------------------------------
// The bucket reads and the write
// ---------------------------------------------------------------------

/// One listed object: its key and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub size: u64,
}

/// The bucket operations the fleet tree makes, every key given whole.
/// [`crate::session::cloud::CloudBackend`] implements it; tests can give
/// a store of their own. Errors are messages already stripped of any
/// endpoint credentials.
pub trait FleetBucket: Sync {
    /// Every object under `prefix`.
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String>;
    /// GET `key`, reading at most `max` bytes plus one; `Ok(None)` when it
    /// is absent.
    fn fleet_get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, String>;
    /// PUT `bytes` at `key` only where no object is: `Ok(true)` when this
    /// put created it, `Ok(false)` when one was already there, which is
    /// left as it is.
    fn fleet_create(&self, key: &str, bytes: &[u8]) -> Result<bool, String>;
}

/// What [`write_pointer`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerWrite {
    /// This call created the pointer at `key`.
    Written { key: String },
    /// A pointer was already at `key`; it was left unchanged.
    Present { key: String },
    /// The backend keeps no bucket, so there is no tree to write to.
    NoBucket,
    /// The anchor's record names no dispatcher.
    NoDispatcher,
    /// The write didn't happen. `key` is the pointer it owed, when one
    /// could be built.
    Failed { key: Option<String>, reason: String },
}

/// Write the children pointer `anchor`'s current dispatcher record owes,
/// under the dispatcher, as a create-only PUT that never overwrites.
///
/// The one write every change to an anchor's dispatcher record goes
/// through. It never fails its caller: a failed write is returned as
/// [`PointerWrite::Failed`], naming the key it owed, for the caller to
/// record or report. The record is read from the anchor's local log.
pub fn write_pointer(backend: &Backend, anchor: &str) -> PointerWrite {
    let Backend::Cloud(cloud) = backend else {
        return PointerWrite::NoBucket;
    };
    let failed = |key: Option<String>, reason: String| PointerWrite::Failed { key, reason };
    let (header, events) = match backend.read_events_local(anchor) {
        Ok(read) => read,
        Err(e) => return failed(None, format!("reading '{anchor}' failed: {e:#}")),
    };
    let Some(record) = current(&events) else {
        return PointerWrite::NoDispatcher;
    };
    let own = cloud.home(anchor);
    let Some(key) = pointer_key(record.prefix_or(&own), &record.name, &own, anchor) else {
        return failed(
            None,
            format!(
                "the pointer for '{anchor}' can't be built: a prefix or a name doesn't check out"
            ),
        );
    };
    let body = PointerBody {
        v: POINTER_VERSION,
        holder_session_id: header.session_id.clone(),
        machine: crate::session::version::machine_name(),
        at: crate::engine::types::now_iso8601(),
    };
    let bytes = match serde_json::to_vec(&body) {
        Ok(b) => b,
        Err(e) => return failed(Some(key), e.to_string()),
    };
    match cloud.fleet_create_checked(&key, &bytes) {
        Ok(true) => PointerWrite::Written { key },
        Ok(false) => PointerWrite::Present { key },
        Err(reason) => failed(Some(key), reason),
    }
}

#[cfg(test)]
mod tests;
