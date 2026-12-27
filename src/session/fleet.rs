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
//!
//! A pointer names one session, the first anchor opened under that name, so
//! it can't vouch for a child no anchor opened, one opened again under a
//! name already used, or one whose own dispatcher is gone. A session that
//! delivers a decision copy to a receiver whose pointer doesn't name it
//! writes a delivery link there instead, one object for each child session
//! id and with the pointer's own body shape:
//!
//! ```text
//! <R-prefix>/<R>/ctx/koto/child-links/<C-prefix>/<C>/<C's session id>
//! ```
//!
//! A link is create-only too. It vouches for copies and nothing else: no
//! walk reads it, and it never says who dispatched the child.

use serde::{Deserialize, Serialize};

use crate::engine::types::{Event, EventPayload};
use crate::session::{Backend, SessionBackend};

pub mod record;

/// Where a dispatcher's children pointers sit, under its `ctx/`.
pub const DISPATCHED_AREA: &str = "koto/dispatched";

/// Where the delivery links of a receiving session's children sit, under
/// its `ctx/`: `<child-prefix>/<child>/<child session id>`. The depth is as
/// far as the hierarchy scan descends under `koto/`, so a link's key takes
/// no further level.
pub const CHILD_LINKS_AREA: &str = "koto/child-links";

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
/// Each later `dispatcher_corrected` event (written on a recorded
/// `continues`, a launcher's correction or an owner's adoption, see
/// [`record`]) replaces what came before, in log order, so the latest of
/// the three wins. A correction whose `new` fails the session-name rule is
/// skipped. `None` when nothing names a dispatcher.
pub fn current(events: &[Event]) -> Option<DispatcherRecord> {
    let mut record: Option<DispatcherRecord> = None;
    let mut created = false;
    for event in events {
        match &event.payload {
            EventPayload::AnchorStarted(s) if !created && s.opened != "continued" => {
                created = true;
                record = s
                    .dispatched_by
                    .as_ref()
                    .map(|name| DispatcherRecord {
                        name: name.clone(),
                        prefix: s
                            .dispatcher_prefix
                            .clone()
                            .filter(|p| is_workspace_prefix(p)),
                    })
                    .filter(|r| is_session_name(&r.name));
            }
            EventPayload::DispatcherCorrected(c) if created && is_session_name(&c.new) => {
                record = Some(DispatcherRecord {
                    name: c.new.clone(),
                    prefix: c.new_prefix.clone().filter(|p| is_workspace_prefix(p)),
                });
            }
            _ => {}
        }
    }
    record
}

/// The `dispatcher_corrected` event that set `events`' current record, when
/// one did: its cause tells a reader how the record got there.
pub fn latest_correction(events: &[Event]) -> Option<&crate::engine::types::DispatcherCorrected> {
    let mut created = false;
    let mut latest = None;
    for event in events {
        match &event.payload {
            EventPayload::AnchorStarted(s) if s.opened != "continued" => created = true,
            EventPayload::DispatcherCorrected(c) if created && is_session_name(&c.new) => {
                latest = Some(c)
            }
            _ => {}
        }
    }
    latest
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

/// The key, relative to the receiving session's `ctx/`, of the delivery
/// link for the child session `session_id` named `child` at `child_prefix`,
/// built from checked parts only.
pub fn child_link_key(child_prefix: &str, child: &str, session_id: &str) -> Option<String> {
    (is_workspace_prefix(child_prefix)
        && is_session_name(child)
        && crate::decisions::store::is_target_id(session_id))
    .then(|| format!("{CHILD_LINKS_AREA}/{child_prefix}/{child}/{session_id}"))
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
    pub const HERE_READ: &str = "this machine's copy couldn't be checked against the bucket";
    pub const PLACE_READ: &str = "the session's place in the bucket couldn't be looked up";
    pub const TWO_PLACES: &str =
        "two places in the bucket hold a copy of it, and koto can't tell which one is the session's";
    pub const CHILD_READ: &str = "the child's state file couldn't be read from the bucket";
    pub const CHILD_PARSE: &str = "the child's state file couldn't be parsed";
    pub const REPLACED_UNREACHED: &str =
        "the child was replaced, and its live session couldn't be reached";
    pub const CHILD_SIZE: &str = "the child's state file is over the size cap";
    pub const DECISIONS_READ: &str = "the session's decisions couldn't be read from the bucket";
    pub const ANSWERS_READ: &str =
        "the records aimed at a question couldn't be read from the bucket";
    pub const AIMED_KIND: &str =
        "a record aimed at the question is of a kind or shape this koto doesn't read";
    pub const NEWER_KOTO: &str =
        "a newer koto may have written it, and upgrading this one would then read it";
    pub const ENTRY_READ: &str = "it's an entry koto can't read";
    pub const RECORD_NAME: &str = "the record's name isn't a decision id";
    pub const HEADER_READ: &str = "the session's header couldn't be read";
    pub const IMPORT_READ: &str = "the session it was imported from couldn't be read";
    pub const INDEX_PARTIAL: &str =
        "the bucket's index of aimed records isn't marked complete, so an older record may \
         exist that it doesn't name (see `koto decisions backfill-aimed-index`)";
    pub const INDEX_STATE: &str =
        "whether the bucket's index of aimed records is complete couldn't be read";
    pub const INDEX_NAME: &str =
        "the bucket's index names a session or record in a form koto can't read";
    pub const NO_LOG: &str =
        "the bucket holds records aimed at a question under it and no session log";
    pub const NO_LOG_HERE: &str =
        "this machine holds records aimed at a question under it and no session log it can read";
    pub const TWO_AREAS: &str = "the id appears in more than one area";
    pub const COPIES_DIFFER: &str = "the copies of it that koto read aren't the same";
    pub const OTHER_SESSION: &str =
        "it is another session of that name: sessions are told apart by their id";
    pub const ANOTHER_COPY: &str =
        "a session of that name was already taken from another place, and this copy may hold \
         records that one lacks";
    pub const SESSION_ID: &str =
        "the id of the session that holds it couldn't be told: sessions are told apart by \
         their id";
    pub const AIMED_LIST: &str = "its records aimed at a question couldn't be listed";
    pub const NOT_ASKED: &str =
        "the store is local here, so the bucket, which may hold more of them, wasn't asked";
    pub const ORIGINAL_QUESTION: &str = "the question it answers isn't held on this machine";
    pub const CLOSED_READ: &str = "whether the anchor closed couldn't be read from the bucket";
    pub const HOLDS_READ: &str = "the workflows the anchor holds couldn't be listed";
    pub const HOLDS_BODY: &str = "the holds pointer body isn't a holds pointer's JSON";
    pub const HELD_LINK_READ: &str =
        "the held workflow's held-by link couldn't be read from the bucket";
}

/// A holds pointer's body, as `koto init` and `koto next` write it under
/// an anchor's `koto/holds` ([`crate::session::anchor::HOLDS_AREA`]).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HoldsBody {
    pub v: u32,
    pub holder_session_id: String,
    pub at: String,
}

/// The prefix every holds pointer under anchor `name` at `prefix` shares:
/// `<prefix>/<name>/ctx/koto/holds/`. A key below it ends
/// `<workflow prefix>/<workflow>`, which [`parse_pointer_key`] checks.
pub fn holds_root(prefix: &str, name: &str) -> String {
    format!(
        "{prefix}/{name}/ctx/{}/",
        crate::session::anchor::HOLDS_AREA
    )
}

/// A holds pointer body read from the bucket, checked as a children
/// pointer's is: within the size cap, the holds shape at version 1, and
/// every field non-empty, bounded and free of control characters.
pub fn parse_holds_body(bytes: &[u8]) -> Result<HoldsBody, &'static str> {
    if bytes.len() > MAX_POINTER_BYTES {
        return Err(reasons::BODY_SIZE);
    }
    let body: HoldsBody = serde_json::from_slice(bytes).map_err(|_| reasons::HOLDS_BODY)?;
    if body.v != 1 {
        return Err(reasons::BODY_VERSION);
    }
    let field_ok =
        |s: &str| !s.is_empty() && s.len() <= MAX_POINTER_FIELD && !s.chars().any(char::is_control);
    if !field_ok(&body.holder_session_id) || !field_ok(&body.at) {
        return Err(reasons::BODY_FIELD);
    }
    Ok(body)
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

/// One object of a [`Page`]: its key, its size and its ETag without quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tagged {
    pub key: String,
    pub size: u64,
    pub etag: Option<String>,
}

/// One page of a listing, and where the next one starts; `next` is `None`
/// on the last page only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub objects: Vec<Tagged>,
    pub next: Option<String>,
}

/// The bucket operations the fleet tree makes, every key given whole.
/// [`crate::session::cloud::CloudBackend`] implements it, and so does the
/// store `koto decisions open` reads, which takes a session from this
/// host's disk once the bucket confirms the copy; tests can give a store
/// of their own. Errors are messages already stripped of any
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

    /// [`FleetBucket::fleet_list`], waiting at most `wait` for the answer:
    /// past it the read fails and its request is left to end by itself.
    /// A store with no network (a test's) may ignore `wait`.
    fn fleet_list_within(
        &self,
        prefix: &str,
        wait: std::time::Duration,
    ) -> Result<Vec<Listed>, String> {
        let _ = wait;
        self.fleet_list(prefix)
    }

    /// The names of the sessions under workspace prefix `prefix` that start
    /// with `start`, each once, waiting at most `wait` for the answer, as
    /// [`FleetBucket::fleet_list_within`] does. A name is given when any
    /// object is under it, its state file or not.
    fn fleet_names_within(
        &self,
        prefix: &str,
        start: &str,
        wait: std::time::Duration,
    ) -> Result<Vec<String>, String> {
        let listed = self.fleet_list_within(&format!("{prefix}/{start}"), wait)?;
        Ok(names_under(prefix, listed.iter().map(|o| o.key.as_str())))
    }

    /// [`FleetBucket::fleet_get`], waiting at most `wait` for the answer,
    /// as [`FleetBucket::fleet_list_within`] does.
    fn fleet_get_within(
        &self,
        key: &str,
        max: usize,
        wait: std::time::Duration,
    ) -> Result<Option<Vec<u8>>, String> {
        let _ = wait;
        self.fleet_get(key, max)
    }

    /// The page of the listing of `prefix` that starts at `from` (the first
    /// one for `None`), waiting as [`FleetBucket::fleet_list_within`] does.
    /// A page that ends early without saying where the next one starts is
    /// an error. Asked only of a store that answers
    /// [`FleetBucket::held_here`], so the others refuse.
    fn fleet_page_within(
        &self,
        prefix: &str,
        from: Option<&str>,
        wait: std::time::Duration,
    ) -> Result<Page, String> {
        let _ = (prefix, from, wait);
        Err("this store doesn't list by page".to_string())
    }

    /// This machine's name, when this host holds the session the bucket
    /// keeps at `<prefix>/<name>` and reads may use that copy once
    /// [`FleetBucket::confirm_here`] confirms it.
    fn held_here(&self, prefix: &str, name: &str) -> Option<&str> {
        let _ = (prefix, name);
        None
    }

    /// This host's state file of `<prefix>/<name>`, when `listed`, the whole
    /// listing of the session, shows that this host's copy is current; reads
    /// of the session may then be answered from disk. `None` when it
    /// doesn't.
    fn confirm_here(&self, prefix: &str, name: &str, listed: Vec<Tagged>) -> Option<Vec<u8>> {
        let _ = (prefix, name, listed);
        None
    }

    /// Whether the listing [`FleetBucket::confirm_here`] took of
    /// `<prefix>/<name>` shows the version record this host has, or none.
    /// `false` for a session that isn't confirmed.
    fn same_version_here(&self, prefix: &str, name: &str) -> bool {
        let _ = (prefix, name);
        false
    }
}

/// The session names `keys` hold under workspace prefix `prefix`, each
/// once: what sits between the prefix and the next `/`.
pub(crate) fn names_under<'a>(prefix: &str, keys: impl Iterator<Item = &'a str>) -> Vec<String> {
    let names: std::collections::BTreeSet<String> = keys
        .filter_map(|k| k.strip_prefix(prefix)?.strip_prefix('/')?.split_once('/'))
        .map(|(name, _)| name.to_string())
        .collect();
    names.into_iter().collect()
}

/// How a wait shows in a reason: whole seconds as `3 s`, else
/// milliseconds.
pub fn shown_wait(wait: std::time::Duration) -> String {
    let ms = wait.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// What [`write_pointer`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerWrite {
    /// This call created the pointer at `key`.
    Written { key: String },
    /// A pointer was already at `key`; it was left unchanged.
    Present { key: String },
    /// The backend keeps no bucket, so there is no tree to write to. No
    /// backend returns it now: the local backend writes the pointer into the
    /// dispatcher's local `ctx/` ([`local_store_prefix`]).
    NoBucket,
    /// The anchor's record names no dispatcher.
    NoDispatcher,
    /// The write didn't happen. `key` is the pointer it owed, when one
    /// could be built.
    Failed { key: Option<String>, reason: String },
}

/// Write the children pointer `anchor`'s current dispatcher record owes,
/// under the dispatcher, as a create-only PUT that never overwrites, and
/// keep the anchor's owed mark in step with the outcome.
///
/// The one write every change to an anchor's dispatcher record goes
/// through: creation, the store migration, the ensure step's repair, and
/// any later correction of the record. Each call reads the record afresh
/// from the anchor's local log, so the pointer written is always the one
/// the current record calls for.
///
/// It never fails its caller. A failed write that names a key leaves an
/// owed mark naming it ([`owed::mark`]), which the ensure step at the
/// start of the next cloud command repairs ([`ensure`]); a write that
/// created the pointer or found it there, or an anchor with no dispatcher,
/// clears the mark. A failure is still returned as [`PointerWrite::Failed`]
/// for the caller to report.
pub fn write_pointer(backend: &Backend, anchor: &str) -> PointerWrite {
    let outcome = try_write_pointer(backend, anchor);
    match &outcome {
        PointerWrite::Written { .. }
        | PointerWrite::Present { .. }
        | PointerWrite::NoDispatcher => {
            owed::clear(anchor);
        }
        PointerWrite::Failed { key: Some(key), .. } => {
            if let Err(e) = owed::mark(anchor, key) {
                eprintln!(
                    "warning: could not record that the dispatched pointer {key} for anchor \
                     '{anchor}' is owed: {e}"
                );
            }
        }
        PointerWrite::Failed { key: None, .. } | PointerWrite::NoBucket => {}
    }
    outcome
}

/// The workspace prefix every key of a session in the local store `local`
/// is built under: the prefix of the store's sessions directory
/// ([`crate::session::local::prefix_for_workspace`]), 16 lowercase hex.
///
/// Under the local backend every session lives in one store, so one prefix
/// names them all. The children pointer and a child's decision copy are
/// built with it, so a reader rebuilds the pointer key from a copy key's own
/// segments. `None` when the directory's path isn't absolute.
pub fn local_store_prefix(local: &crate::session::local::LocalBackend) -> Option<String> {
    crate::session::local::prefix_for_workspace(local.base_dir())
        .ok()
        .filter(|p| is_workspace_prefix(p))
}

/// The children pointer body for the anchor whose session id is `sid`.
pub(crate) fn pointer_bytes(sid: &str) -> Result<Vec<u8>, String> {
    let body = PointerBody {
        v: POINTER_VERSION,
        holder_session_id: sid.to_string(),
        machine: crate::session::version::machine_name(),
        at: crate::engine::types::now_iso8601(),
    };
    serde_json::to_vec(&body).map_err(|e| e.to_string())
}

/// [`write_pointer`] under the local backend: the pointer goes into the
/// dispatcher's own `ctx/` on this host, at the key the bucket would hold
/// it under (`koto/dispatched/<prefix>/<anchor>`), create-only. Both
/// prefixes are the store's ([`local_store_prefix`]).
fn try_write_local_pointer(
    local: &crate::session::local::LocalBackend,
    anchor: &str,
) -> PointerWrite {
    let failed = |key: Option<String>, reason: String| PointerWrite::Failed { key, reason };
    let (header, events) = match local.read_events_local(anchor) {
        Ok(read) => read,
        Err(e) => return failed(None, format!("reading '{anchor}' failed: {e:#}")),
    };
    let Some(record) = current(&events) else {
        return PointerWrite::NoDispatcher;
    };
    let Some(own) = local_store_prefix(local) else {
        return failed(
            None,
            "the pointer can't be built: the local store's prefix doesn't check out".to_string(),
        );
    };
    let Some(key) = pointer_key(&own, &record.name, &own, anchor) else {
        return failed(
            None,
            format!(
                "the pointer for '{anchor}' can't be built: a prefix or a name doesn't check out"
            ),
        );
    };
    if !local.exists(&record.name) {
        return failed(
            Some(key),
            format!(
                "the dispatcher '{}' isn't in this host's store",
                shown(&record.name)
            ),
        );
    }
    let bytes = match pointer_bytes(&header.session_id) {
        Ok(b) => b,
        Err(e) => return failed(Some(key), e),
    };
    let relative = format!("{DISPATCHED_AREA}/{own}/{anchor}");
    let session_dir = SessionBackend::session_dir(local, &record.name);
    let ctx = local.ctx_path(&record.name);
    if let Err(e) = std::fs::create_dir(&ctx) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return failed(
                Some(key),
                format!("creating the dispatcher's context failed: {e}"),
            );
        }
    }
    match crate::decisions::store::publish_create_only(&session_dir, &ctx, &relative, &bytes) {
        Ok(true) => PointerWrite::Written { key },
        Ok(false) => PointerWrite::Present { key },
        Err(e) => failed(Some(key), format!("{e:#}")),
    }
}

/// [`write_pointer`] without the owed mark.
fn try_write_pointer(backend: &Backend, anchor: &str) -> PointerWrite {
    let cloud = match backend {
        Backend::Cloud(cloud) => cloud,
        Backend::Local(local) => return try_write_local_pointer(local, anchor),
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
    let bytes = match pointer_bytes(&header.session_id) {
        Ok(b) => b,
        Err(e) => return failed(Some(key), e),
    };
    match cloud.fleet_create_checked(&key, &bytes) {
        Ok(true) => PointerWrite::Written { key },
        Ok(false) => PointerWrite::Present { key },
        Err(reason) => failed(Some(key), reason),
    }
}

// ---------------------------------------------------------------------
// The close marker
// ---------------------------------------------------------------------

/// Where an anchor's close is published beside it, under its `ctx/`.
///
/// A close session lives in the closing host's store only, so a host
/// reading the tree from elsewhere learns that an anchor ended from this
/// marker: `<prefix>/<anchor>/ctx/koto/closed`, body [`ClosedBody`].
pub const CLOSED_AREA: &str = "koto/closed";

/// The largest close marker body a reader takes.
pub const MAX_CLOSED_BYTES: usize = 4 * 1024;

/// A close marker's body: the closed anchor's session id, so a later
/// anchor of the same name isn't taken for closed, and where and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedBody {
    pub v: u32,
    pub anchor_session_id: String,
    pub machine: String,
    pub at: String,
}

/// The close marker key of anchor `name` at `prefix`.
pub fn closed_key(prefix: &str, name: &str) -> String {
    format!("{prefix}/{name}/ctx/{CLOSED_AREA}")
}

/// Whether close marker `bytes` records the close of the anchor whose
/// session id is `session_id`.
pub fn closes_session(bytes: &[u8], session_id: &str) -> bool {
    bytes.len() <= MAX_CLOSED_BYTES
        && serde_json::from_slice::<ClosedBody>(bytes)
            .is_ok_and(|b| b.v == POINTER_VERSION && b.anchor_session_id == session_id)
}

/// Publish that `anchor`, closed in this host's store, has ended: a
/// create-only PUT of its close marker that leaves one already there as it
/// is. Nothing to do without a bucket. A failure returns its reason for the
/// caller to report; running the close again writes it then.
pub fn publish_closed(backend: &Backend, anchor: &str) -> Result<(), String> {
    let Backend::Cloud(cloud) = backend else {
        return Ok(());
    };
    let (header, _) = backend
        .read_events_local(anchor)
        .map_err(|e| format!("reading '{anchor}' failed: {e:#}"))?;
    let prefix = cloud.home(anchor);
    if !is_workspace_prefix(&prefix) || !is_session_name(anchor) {
        return Err(format!(
            "the close marker for '{anchor}' can't be built: a prefix or a name doesn't check out"
        ));
    }
    let body = ClosedBody {
        v: POINTER_VERSION,
        anchor_session_id: header.session_id,
        machine: crate::session::version::machine_name(),
        at: crate::engine::types::now_iso8601(),
    };
    let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    cloud
        .fleet_create_checked(&closed_key(&prefix, anchor), &bytes)
        .map(|_| ())
}

// ---------------------------------------------------------------------
// Owed pointers, the ensure step and the store migration
// ---------------------------------------------------------------------

/// The longest a request the ensure step's probe makes may wait.
pub const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The owed marks: one small file per anchor whose pointer write failed,
/// under `<koto root>/fleet/owed/<anchor>`, holding
/// `{"v":1,"anchor":"<anchor>","key":"<pointer key>"}`.
///
/// A mark only says a write is owed; the repair rebuilds the pointer from
/// the anchor's current record ([`write_pointer`]), so a record corrected
/// since the mark was left is written as it stands now.
pub mod owed {
    use std::path::PathBuf;

    use serde::{Deserialize, Serialize};

    /// The owed marks' directory under the koto root.
    pub const DIR: &str = "fleet/owed";

    /// The largest mark file read; a larger one is ignored.
    const MAX_MARK_BYTES: u64 = 4 * 1024;

    /// One owed mark.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Mark {
        pub v: u32,
        pub anchor: String,
        pub key: String,
    }

    /// The marks' directory, when the koto root resolves.
    pub fn dir() -> Option<PathBuf> {
        crate::koto_home::koto_home().map(|root| root.join(DIR))
    }

    fn path(anchor: &str) -> Option<PathBuf> {
        super::is_session_name(anchor)
            .then(dir)
            .flatten()
            .map(|d| d.join(anchor))
    }

    /// Record that `anchor` owes the pointer at `key`.
    pub fn mark(anchor: &str, key: &str) -> std::io::Result<()> {
        let path = path(anchor).ok_or_else(|| {
            std::io::Error::other("the koto root can't be resolved or the anchor name is invalid")
        })?;
        let dir = path.parent().expect("a mark has a directory");
        if let Some(root) = dir.parent() {
            crate::koto_home::ensure_private_root(root)?;
        }
        crate::koto_home::ensure_private_root(dir)?;
        let body = serde_json::to_vec(&Mark {
            v: 1,
            anchor: anchor.to_string(),
            key: key.to_string(),
        })?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut tmp, &body)?;
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Clear `anchor`'s mark, if it has one.
    pub fn clear(anchor: &str) {
        if let Some(path) = path(anchor) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// `anchor`'s mark, when it has a readable one.
    pub fn get(anchor: &str) -> Option<Mark> {
        let path = path(anchor)?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_MARK_BYTES {
            return None;
        }
        let mark: Mark = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        (mark.anchor == anchor).then_some(mark)
    }

    /// How long after its write a mark whose anchor doesn't exist is left
    /// alone. An open with a recorded dispatcher writes the anchor's mark
    /// before it creates the anchor, with only local steps between the two,
    /// and the koto-skills start hook cuts an open off after 20 seconds, so
    /// a mark this young with no anchor may be one an open is still making;
    /// an older one is an orphan.
    pub const CREATE_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

    /// Whether `anchor`'s mark was written less than [`CREATE_GRACE`] ago.
    /// A mark dated ahead of the clock by no more than [`CREATE_GRACE`]
    /// counts as fresh; one further ahead is taken as stale, so a mark with
    /// a bad time can't be kept indefinitely.
    pub fn is_fresh(anchor: &str) -> bool {
        let Some(modified) = path(anchor)
            .and_then(|p| std::fs::symlink_metadata(p).ok())
            .and_then(|m| m.modified().ok())
        else {
            return false;
        };
        match std::time::SystemTime::now().duration_since(modified) {
            Ok(age) => age < CREATE_GRACE,
            Err(ahead) => ahead.duration() <= CREATE_GRACE,
        }
    }

    /// Every anchor with a mark on this host, sorted. Costs one directory
    /// read, and nothing when the directory isn't there.
    pub fn anchors() -> Vec<String> {
        let Some(dir) = dir() else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| super::is_session_name(n))
            .collect();
        out.sort();
        out
    }
}

/// The directory under the koto root holding one marker per workspace
/// prefix, `<dir>/<prefix>`, each saying that workspace's store migration
/// ran ([`migrate`]).
pub const MIGRATED_MARKER: &str = "fleet/migrated-v1";

/// The marker [`migrate`] leaves for the workspace at `prefix`.
pub fn migrated_marker(prefix: &str) -> Option<std::path::PathBuf> {
    if !is_workspace_prefix(prefix) {
        return None;
    }
    crate::koto_home::koto_home().map(|root| root.join(MIGRATED_MARKER).join(prefix))
}

/// Whether this process skips the ensure step: set for raise and pass-up,
/// which refuse on an owed pointer instead of repairing it
/// ([`owed_by`]), and for the reads, which write no pointer and nothing to
/// the session they read, and which a caller may stop at a time cap before
/// the migration's marker is written, and for the `session anchor` verbs,
/// which hooks run on a time budget the migration can exceed.
static SKIP_ENSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep [`ensure`] from running in this process.
pub fn skip_ensure() {
    SKIP_ENSURE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The ensure step, run once per process at the start of every command
/// under the cloud backend, except raise, pass-up, the reads and the
/// `session anchor` verbs ([`skip_ensure`]):
/// the store migration when this workspace hasn't run it ([`migrate`]),
/// then a repair of every owed pointer of an anchor in this workspace
/// ([`write_pointer`] for each anchor with a mark whose key ends in this
/// workspace's prefix; another workspace's marks wait for a command run
/// there). A mark whose anchor doesn't exist is cleared, unless it is
/// younger than [`owed::CREATE_GRACE`]: an open may be between writing it
/// and creating the anchor. A write that fails again stays owed and prints
/// nothing; the next command tries again. With nothing owed and the
/// migration done, it makes no request.
pub fn ensure(backend: &Backend) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if SKIP_ENSURE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Backend::Cloud(cloud) = backend else {
        return;
    };
    ONCE.call_once(|| {
        // Pointers of anchors opened before, whatever command runs now.
        let _older = crate::session::store_context::push_older_writes();
        migrate(backend);
        let prefix = cloud.workspace_prefix();
        for anchor in owed::anchors() {
            let Some(mark) = owed::get(&anchor) else {
                owed::clear(&anchor);
                continue;
            };
            if !mark.key.ends_with(&format!("/{prefix}/{anchor}")) {
                continue;
            }
            if !backend.exists(&anchor) {
                // An open writes the mark before it creates the anchor, so
                // a fresh mark may belong to an anchor still being made:
                // leave it to that open. Past the grace the anchor is gone
                // from this host and nothing owes the pointer any more.
                if owed::is_fresh(&anchor) {
                    continue;
                }
                owed::clear(&anchor);
                continue;
            }
            let _ = write_pointer(backend, &anchor);
        }
    });
}

/// What [`migrate`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migration {
    /// Whether the migration ran in this call; false when the marker was
    /// there.
    pub ran: bool,
    /// The anchors it wrote a pointer for.
    pub written: Vec<String>,
    /// The anchors whose pointer was already there.
    pub present: Vec<String>,
    /// The anchors whose write failed, each left owed.
    pub failed: Vec<String>,
}

/// How long the migration waits for one dispatcher's listing before it
/// leaves that dispatcher's pointers to the create-only PUT.
const MIGRATION_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The store migration: once per workspace, write the children pointer
/// for every anchor in this workspace's local store whose record names a
/// dispatcher, so anchors created before koto wrote pointers are in the
/// tree without running anything themselves.
///
/// It first lists, once per dispatcher, the pointers already in the
/// bucket, and puts none of those, so a run cut off before its marker
/// resumes with only the pointers still missing and pays no refused
/// create-only PUT for the rest. Every write is the create-only
/// [`write_pointer`], so a pointer already there is left as it is and a
/// second run writes nothing new; a write that fails is left owed for the
/// ensure step. The workspace's marker
/// ([`migrated_marker`]) is written once every anchor has been tried, and
/// a run with the marker there does nothing. Anchors with no dispatcher
/// get no pointer. With no koto root and no anchor taken, nothing is
/// written: a read never creates the root.
pub fn migrate(backend: &Backend) -> Migration {
    let mut out = Migration::default();
    let Backend::Cloud(cloud) = backend else {
        return out;
    };
    let Some(root) = crate::koto_home::koto_home() else {
        return out;
    };
    let Some(marker) = migrated_marker(cloud.workspace_prefix()) else {
        return out;
    };
    if marker.exists() {
        return out;
    }
    out.ran = true;
    let root_was_there = root.is_dir();
    let base = cloud.local().base_dir().to_path_buf();
    let mut names: Vec<String> = std::fs::read_dir(&base)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| is_session_name(n))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let prefix = cloud.workspace_prefix().to_string();
    let mut taken: Vec<(String, Option<String>)> = Vec::new();
    for name in names {
        let Ok((header, events)) = backend.read_events_local(&name) else {
            continue;
        };
        if header.session_kind() != crate::engine::types::SessionKind::Anchor {
            continue;
        }
        let Some(record) = current(&events) else {
            continue;
        };
        // The local store holds every workspace's sessions; this run takes
        // only the anchors whose home is this workspace's prefix. The
        // local check comes first: settling another workspace's anchor
        // through `home` costs a listing each.
        if !cloud.may_be_home_here(&name) || cloud.home(&name) != prefix {
            continue;
        }
        let key = pointer_key(record.prefix_or(&prefix), &record.name, &prefix, &name);
        taken.push((name, key));
    }
    // The pointers already in the bucket, read with one listing per
    // dispatcher this workspace's anchors name, so a pointer an earlier
    // run (one cut off before it left the marker, say) or the anchor's own
    // open wrote costs no create-only PUT and its refusal (koto#985). A
    // listing that fails leaves its pointers to the PUT, as before.
    let mut there: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut listed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for key in taken.iter().filter_map(|(_, k)| k.as_deref()) {
        let Some((dir, _)) = key.rsplit_once('/') else {
            continue;
        };
        let dir = format!("{dir}/");
        if !listed.insert(dir.clone()) {
            continue;
        }
        if let Ok(found) = cloud.fleet_list_within(&dir, MIGRATION_LIST_WAIT) {
            there.extend(found.into_iter().map(|l| l.key));
        }
    }
    for (name, key) in taken {
        if key.as_ref().is_some_and(|k| there.contains(k)) {
            owed::clear(&name);
            out.present.push(name);
            continue;
        }
        match write_pointer(backend, &name) {
            PointerWrite::Written { .. } => out.written.push(name),
            PointerWrite::Present { .. } => out.present.push(name),
            PointerWrite::Failed { .. } => out.failed.push(name),
            PointerWrite::NoBucket | PointerWrite::NoDispatcher => {}
        }
    }
    // A command that only reads never creates the koto root: with no root
    // and no anchor taken, the marker isn't written, and the next run costs
    // one directory read and no request. A run that took an anchor records
    // the marker, root and all, so its create-only writes aren't repeated.
    let took = !(out.written.is_empty() && out.present.is_empty() && out.failed.is_empty());
    if !root_was_there && !took {
        return out;
    }
    // A host-wide marker file an earlier build left where the directory
    // goes is dropped: each workspace is migrated on its own now.
    if let Some(dir) = marker.parent().filter(|d| d.is_file()) {
        let _ = std::fs::remove_file(dir);
    }
    let written = marker
        .parent()
        .map_or(Ok(()), |dir| {
            crate::koto_home::ensure_private_root(&root)
                .and_then(|_| crate::koto_home::ensure_private_root(&root.join("fleet")))
                .and_then(|_| crate::koto_home::ensure_private_root(dir))
        })
        .and_then(|_| std::fs::write(&marker, b"1\n"));
    if let Err(e) = written {
        eprintln!("warning: could not record that this workspace's fleet migration ran: {e}");
    }
    out
}

/// An owed pointer that keeps a raise or pass-up from being recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    pub anchor: String,
    pub key: String,
}

impl Owed {
    /// The refusal's message.
    pub fn message(&self) -> String {
        format!(
            "the dispatched pointer {} for anchor '{}' is owed: its write to the bucket failed, \
             so the fleet tree can't reach this session's questions yet. The next koto command \
             run in this session writes it, unless it only reads (such as `koto decisions \
             list`); then run this one again",
            self.key, self.anchor
        )
    }
}

/// The owed pointer that refuses a raise or pass-up recorded in `session`,
/// if any: a mark held by `session` itself, by the anchor `KOTO_ANCHOR`
/// names, or by an anchor `session` holds a held-by link to on this host,
/// but only while the bucket answers a probe (a GET of the owed key, at
/// most [`PROBE_WAIT`]). With the bucket unreachable the write stays owed
/// and the command goes on. Never under the local backend.
pub fn owed_by(backend: &Backend, session: &str) -> Option<Owed> {
    let Backend::Cloud(cloud) = backend else {
        return None;
    };
    let mut anchors = vec![session.to_string()];
    anchors.extend(crate::session::anchor::anchor_from_env());
    let held = backend
        .session_dir(session)
        .join("ctx")
        .join(crate::session::links::link_key(
            crate::session::links::LinkKind::HeldBy,
            "",
        ));
    if let Ok(entries) = std::fs::read_dir(held) {
        anchors.extend(
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_string)),
        );
    }
    anchors.sort();
    anchors.dedup();
    let mark = anchors.iter().find_map(|a| owed::get(a))?;
    // The probe: does the bucket answer at all? Any answer, the object
    // there or not, means the write could be repaired now.
    cloud.fleet_get_within(&mark.key, 1, PROBE_WAIT).ok()?;
    Some(Owed {
        anchor: mark.anchor,
        key: mark.key,
    })
}

#[cfg(test)]
mod tests;
