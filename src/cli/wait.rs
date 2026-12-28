//! `koto wait`: declare what a session is waiting for, end it, and read it
//! (DESIGN-declared-waits.md, Decision 4).
//!
//! - `set` records a wait as a `wait_recorded` event on the session's own
//!   log. A wait already in effect is ended first with
//!   `wait_ended{replaced}`, so the log reads in order.
//! - `clear` ends the wait in effect with `wait_ended{cleared}`. With none in
//!   effect it writes the same end only to take back a blocking mark the
//!   session's own wait left on an open need ([`handle_clear`]), and else
//!   nothing; it exits 0 either way.
//! - `show` prints the read, `koto_session_reader::waits::read`, by session
//!   name or, with `--harness-session`, through the pointer on that harness
//!   session's root anchor.
//! - `touch` (hidden) is the tool-call hook's end: it removes the flag
//!   first, before the store guard can refuse it, then follows the pointer
//!   and ends the wait it names as `activity` when that wait is still in
//!   effect and was recorded in the harness session given. With no flag it
//!   does nothing. `plugins/koto-skills/hooks/pre-tool-use-wait.sh` runs it.
//!
//! A wait recorded while `KOTO_ANCHOR` names an anchor carries that harness
//! session's id. Recording then writes, in this order, the record, the
//! pointer `koto/wait/pointer` on the root anchor (`anchor-<id>`, never a
//! successor), and the flag file `<koto home>/waits/<id>` the hook tests
//! (DESIGN-declared-waits.md, Decision 2). An id failing
//! [`anchor::valid_token`] writes neither the pointer nor the flag.
//!
//! `set` and `clear` print the read as it stands after their write. When
//! that read can't be given, the write has still landed: they exit 0 and
//! print `written` (`recorded` or `ended`) beside a `store_unreadable` error
//! object, never `write_failed`, which is kept for a write that didn't
//! land. Neither
//! counts as the session working: the read ends a wait, reason `activity`,
//! at the session's next activity-class event (evidence, a transition, a
//! context write outside `koto/`), and koto writes nothing to record that
//! end.
//!
//! A wait whose items include `session` writes `koto/links/waited-by/<waiter>`
//! on each named session, and that session's terminal tick rings the wake
//! file of each waiter whose wait in effect still names it
//! ([`ring_waiters`]; DESIGN-declared-waits.md, Decision 5). A `need` item's
//! waiter is the need's raiser, which an answer already rings.
//!
//! `set` checks its items before anything is written
//! ([`crate::waits::validate`]): their shape first, then, once the session
//! is known to exist, what they name. A refused `set` exits 2 with
//! `invalid_items` and writes no record, no pointer and no flag.
//!
//! Every read computes `met` for `session`, `need` and `time` items through
//! [`StoreLookups`], koto's answers to the read's questions about the
//! sessions and needs a wait names. A named session the store no longer
//! holds reads met with `note: "gone"`; one whose standing can't be read
//! reads `unknown`.
//!
//! Every read also lists, under `needs`, the open typed needs the session's
//! run raised, each marked `blocking` from the wait that names it until the
//! session takes that back (PRD R12, [`koto_session_reader::waits::Marks`]).
//! `show --dialog-text <text | @file>` adds `dialog_need`: the
//! blocking need whose `[need <identity>]` tag the text carries, or `null`.
//! The text is capped at [`DIALOG_TEXT_CAP`] bytes, searched only for the
//! tags, and neither stored nor echoed. A read on a wait whose
//! `activity_hook` is `unseen` still prints the marks; a reader treats them
//! as "can't tell", as it does `armed`.
//!
//! `set --ended-by-host <program>` is for a host program that starts and
//! resumes a session running no koto hook: the record carries
//! `activity_hook: host` and `ended_by: <program>`, the program's promise to
//! end the wait before it sends the session back to work, and a reader
//! trusts its `armed` and `blocking` as it does a `seen` wait's. It is
//! refused (exit 2, `ended_by_host_under_anchor`, nothing written) whenever
//! `KOTO_ANCHOR` is set, since a session with its own hook records `seen`
//! the normal way.
//!
//! A read that can't answer prints a [`ReadRefusal`] instead of an answer.

use clap::{Subcommand, ValueEnum};
use sha2::{Digest, Sha256};

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::decisions::chain::{session_presence, Presence};
use crate::decisions::decider::AGENT_ENV;
use crate::decisions::questions::{
    members_since_raised, needs_standing, open_typed_needs, NeedStanding,
};
use crate::engine::types::{now_iso8601, Event, EventPayload, WaitEnded, WaitRecorded};
use crate::session::anchor;
use crate::session::context::ContextStore;
use crate::session::context_log::{added_event, append_to_session_best_effort, WRITER_KOTO};
use crate::session::links::{self, LinkHints, LinkKind};
use crate::session::SessionBackend;
use crate::waits::validate;
use koto_session_reader::waits::{
    self, ActivityHook, Lookups, OpenNeed, SessionStanding, WaitEndReason, WaitItem, WaitItemKind,
    WaitSource,
};

use super::read_error::ReadRefusal;
use super::{
    exit_with_error_code, resolve_json_flag_source, EXIT_CALLER_ERROR, EXIT_INFRASTRUCTURE,
};

/// The read's output format. `v1` is the only one, and the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReadFormat {
    V1,
}

#[derive(Subcommand)]
pub enum WaitCommand {
    /// Record what the session is waiting for, replacing any wait in effect
    Set {
        /// Session name
        name: String,

        /// The wait's items: a JSON array of `{kind, <target fields>, signal?}`
        /// objects, inline or as `@<file>`
        #[arg(long)]
        items: String,

        /// Record the wait as ended by this host program
        /// (`activity_hook: host`): the program that starts and resumes a
        /// session running no koto hook promises to end the wait before it
        /// sends the session back to work. Refused when `KOTO_ANCHOR` is set
        #[arg(long = "ended-by-host", value_name = "PROGRAM")]
        ended_by_host: Option<String>,
    },

    /// End the wait in effect, if there is one, and stop its open questions
    /// from reading as blocking
    ///
    /// An open question the session's own wait named reads as blocking after
    /// that wait ends too, until this command or a new `set` without it.
    /// Ending a wait a host program recorded leaves its questions blocking.
    Clear {
        /// Session name
        name: String,
    },

    /// Read the session's wait: whether it is armed, why, and the wait itself
    Show {
        /// Session name
        name: Option<String>,

        /// Read the wait the harness session with this id most recently
        /// recorded, through the pointer on its root anchor
        #[arg(
            long = "harness-session",
            value_name = "ID",
            conflicts_with = "name",
            required_unless_present = "name"
        )]
        harness_session: Option<String>,

        /// Output format
        #[arg(long, value_enum, default_value = "v1")]
        format: ReadFormat,

        /// A dialog's text, inline or as `@<file>` (at most 64 KiB): adds
        /// `dialog_need`, the session's blocking need whose `[need <identity>]`
        /// tag the text carries, or null. The text is not stored or printed
        #[arg(long = "dialog-text", value_name = "TEXT")]
        dialog_text: Option<String>,
    },

    /// End, as activity, the wait the harness session recorded, and remove
    /// its flag file; run by the tool-call hook, always exits 0
    #[command(hide = true)]
    Touch {
        /// The harness session's id
        #[arg(long = "harness-session", value_name = "ID")]
        harness_session: String,
    },
}

pub fn handle(backend: &crate::session::Backend, command: WaitCommand) -> anyhow::Result<()> {
    match command {
        WaitCommand::Set {
            name,
            items,
            ended_by_host,
        } => handle_set(backend, &name, &items, ended_by_host.as_deref()),
        WaitCommand::Clear { name } => handle_clear(backend, &name),
        WaitCommand::Show {
            harness_session: Some(id),
            dialog_text,
            ..
        } => handle_show_harness(backend, &id, dialog_text.as_deref().map(read_dialog_text)),
        WaitCommand::Show {
            name, dialog_text, ..
        } => handle_show(
            backend,
            name.as_deref().unwrap_or(""),
            dialog_text.as_deref().map(read_dialog_text),
        ),
        WaitCommand::Touch { harness_session } => {
            handle_touch(backend, &harness_session);
            Ok(())
        }
    }
}

/// The most bytes of dialog text `show --dialog-text` takes.
const DIALOG_TEXT_CAP: usize = 64 * 1024;

/// A caller error in `--dialog-text`: exit 2. The message never holds the
/// text.
fn refuse_dialog_text(message: &str) -> ! {
    exit_with_error_code(
        serde_json::json!({
            "v": waits::READ_VERSION,
            "error": {"code": "invalid_dialog_text", "message": message},
        }),
        EXIT_CALLER_ERROR,
    );
}

/// `--dialog-text`'s text: the value itself, or the file `@<path>` names,
/// refused over [`DIALOG_TEXT_CAP`] bytes. A file is read no further than
/// one byte past the cap.
fn read_dialog_text(raw: &str) -> String {
    use std::io::Read;
    let bytes = match raw.strip_prefix('@') {
        None => raw.as_bytes().to_vec(),
        Some(path) => {
            let file = std::fs::File::open(path).unwrap_or_else(|e| {
                refuse_dialog_text(&format!("--dialog-text: the file could not be read: {e}"))
            });
            let mut bytes = Vec::new();
            if let Err(e) = file
                .take(DIALOG_TEXT_CAP as u64 + 1)
                .read_to_end(&mut bytes)
            {
                refuse_dialog_text(&format!("--dialog-text: the file could not be read: {e}"));
            }
            bytes
        }
    };
    if bytes.len() > DIALOG_TEXT_CAP {
        refuse_dialog_text(&format!(
            "--dialog-text: the text is over the {DIALOG_TEXT_CAP}-byte cap"
        ));
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The context key on a root anchor naming the wait its harness session
/// most recently recorded.
pub const POINTER_KEY: &str = "koto/wait/pointer";

/// The directory under the koto home holding the flag and stamp files.
const WAITS_DIR: &str = "waits";

/// The suffix of the stamp file the hook writes on a koto shell call.
const STAMP_SUFFIX: &str = ".hook";

/// How recent a stamp must be for a record to read `activity_hook: seen`.
const STAMP_FRESH: Duration = Duration::from_secs(60);

/// The pointer's body: the waiting session and the sequence number of its
/// `wait_recorded` event.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Pointer {
    v: u32,
    session: String,
    seq: u64,
}

/// The harness id `KOTO_ANCHOR` names: the root anchor's name without its
/// `anchor-` prefix, when it passes [`anchor::valid_token`].
fn harness_from_env() -> Option<String> {
    let named = anchor::anchor_from_env()?;
    let id = anchor::family_base(&named).strip_prefix(anchor::ANCHOR_PREFIX)?;
    anchor::valid_token(id).then(|| id.to_string())
}

/// `<koto home>/waits`, when the koto home resolves.
fn waits_dir() -> Option<PathBuf> {
    crate::koto_home::koto_home().map(|home| home.join(WAITS_DIR))
}

/// The flag file for harness id `id`. Only called with a valid id.
fn flag_path(id: &str) -> Option<PathBuf> {
    waits_dir().map(|dir| dir.join(id))
}

/// Whether the hook stamped harness id `id` within [`STAMP_FRESH`].
fn hook_seen(id: &str) -> ActivityHook {
    let fresh = waits_dir()
        .and_then(|dir| std::fs::symlink_metadata(dir.join(format!("{id}{STAMP_SUFFIX}"))).ok())
        .filter(|m| m.is_file())
        .and_then(|m| m.modified().ok())
        .is_some_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .map(|age| age <= STAMP_FRESH)
                .unwrap_or(true)
        });
    if fresh {
        ActivityHook::Seen
    } else {
        ActivityHook::Unseen
    }
}

/// Create the flag file for `id`: its directory 0700, the file 0600, never
/// through a symlink. A symlink planted at the flag's path is removed, not
/// followed. Best effort: a flag that can't be written only means the hook
/// path doesn't fire.
#[cfg(unix)]
fn write_flag(id: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let Some(dir) = waits_dir() else {
        return Ok(());
    };
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => {
            if m.permissions().mode() & 0o777 != 0o700 {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(_) => {
            return Err(std::io::Error::other(
                "the waits directory is not a directory",
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                crate::koto_home::ensure_private_root(parent)?;
            }
            std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        Err(e) => return Err(e),
    }
    let path = dir.join(id);
    let open = |create_new: bool| {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW);
        if create_new {
            o.create_new(true);
        } else {
            o.create(true);
        }
        o.open(&path)
    };
    match std::fs::symlink_metadata(&path) {
        Ok(m) if !m.file_type().is_file() => {
            std::fs::remove_file(&path)?;
            open(true).map(drop)
        }
        _ => open(false).map(drop),
    }
}

#[cfg(not(unix))]
fn write_flag(_id: &str) -> std::io::Result<()> {
    Ok(())
}

/// Remove the flag file for `id`, if there is one.
fn remove_flag(id: &str) {
    if let Some(path) = flag_path(id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Remove the flag file for harness id `id` when it stands for `session`'s
/// wait recorded at `seq`, which has ended.
///
/// The id comes from the session's log, and a log can come from another
/// machine, so it can be a harness session that waits on something else. The
/// pointer on that harness session's anchor, written just before the flag,
/// says whose wait the flag stands for; a flag whose pointer names another
/// session or another wait is left, and so is one with no pointer that can be
/// read. A flag left behind goes with the harness session's next tool call,
/// which takes it whatever it stands for ([`take_touch_flag`]).
pub(crate) fn drop_flag(backend: &dyn SessionBackend, session: &str, id: &str, seq: u64) {
    if anchor::valid_token(id)
        && local_pointer(backend, id).is_some_and(|p| p.session == session && p.seq == seq)
    {
        remove_flag(id);
    }
}

/// The pointer on `anchor-<id>` as this machine's store holds it, with no
/// request sent. `None` when there is none, or it can't be read.
fn local_pointer(backend: &dyn SessionBackend, id: &str) -> Option<Pointer> {
    let root = anchor::anchor_name(id);
    if !anchor::is_anchor(backend, &root) {
        return None;
    }
    let base = backend.session_dir(&root).parent()?.to_path_buf();
    let bytes = crate::session::local::LocalBackend::with_base_dir(base)
        .get(&root, POINTER_KEY)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Write the pointer on `anchor-<id>` naming `session`'s wait record at
/// `seq`, through koto's writer. Nothing is written when the root isn't an
/// anchor in this store.
fn write_pointer(
    backend: &crate::session::Backend,
    id: &str,
    session: &str,
    seq: u64,
) -> anyhow::Result<()> {
    let root = anchor::anchor_name(id);
    anyhow::ensure!(
        anchor::is_anchor(backend, &root),
        "'{root}' is not an anchor in this store"
    );
    let body = serde_json::to_vec(&Pointer {
        v: 1,
        session: session.to_string(),
        seq,
    })?;
    backend.add_with_writer(&root, POINTER_KEY, &body, WRITER_KOTO)?;
    append_to_session_best_effort(
        backend,
        &root,
        &added_event(POINTER_KEY, &body, WRITER_KOTO),
    );
    Ok(())
}

/// What the pointer on `anchor-<id>` says.
enum PointerRead {
    /// The root anchor isn't in the store, or isn't an anchor.
    NoAnchor,
    /// The store couldn't be read to tell.
    Unreadable(String),
    /// The anchor holds no pointer.
    None,
    Found(Pointer),
}

fn read_pointer(backend: &crate::session::Backend, id: &str) -> PointerRead {
    let root = anchor::anchor_name(id);
    match session_presence(backend, &root) {
        Presence::Absent => return PointerRead::NoAnchor,
        Presence::Unreadable => {
            return PointerRead::Unreadable(format!("the store could not be read for '{root}'"))
        }
        Presence::Present => {}
    }
    if !anchor::is_anchor(backend, &root) {
        return PointerRead::NoAnchor;
    }
    if !backend.ctx_exists(&root, POINTER_KEY) {
        return PointerRead::None;
    }
    let bytes = match backend.get(&root, POINTER_KEY) {
        Ok(bytes) => bytes,
        Err(e) => {
            return PointerRead::Unreadable(format!(
                "the pointer on '{root}' could not be read: {e}"
            ))
        }
    };
    match serde_json::from_slice::<Pointer>(&bytes) {
        Ok(p) if crate::discover::validate_workflow_name(&p.session).is_ok() => {
            PointerRead::Found(p)
        }
        _ => PointerRead::Unreadable(format!("the pointer on '{root}' is malformed")),
    }
}

/// The wait record at `seq` in `events`, when it was recorded in harness
/// session `id`.
fn pointed_record<'e>(events: &'e [Event], seq: u64, id: &str) -> Option<&'e WaitRecorded> {
    events
        .iter()
        .find(|e| e.seq == seq)
        .and_then(|e| match &e.payload {
            EventPayload::WaitRecorded(r) if r.harness_session.as_deref() == Some(id) => Some(r),
            _ => None,
        })
}

/// A caller error in `set`'s input: exit 2, nothing written.
fn refuse_items(message: String) -> ! {
    exit_with_error_code(
        serde_json::json!({
            "v": waits::READ_VERSION,
            "error": {"code": "invalid_items", "message": message},
        }),
        EXIT_CALLER_ERROR,
    );
}

/// The session's whole log, or the refusal that says why it can't be read.
fn read_log(backend: &dyn SessionBackend, name: &str) -> Vec<Event> {
    if !backend.exists(name) {
        ReadRefusal::UnknownSession.emit(&format!("no session named '{name}'"));
    }
    match backend.read_events(name) {
        Ok((_, events)) => events,
        Err(e) => {
            ReadRefusal::StoreUnreadable.emit(&format!("the session's log could not be read: {e}"))
        }
    }
}

/// koto's answers to the read's questions: a session's standing from the
/// store and its log and template, a need's standing for the waiting
/// session, read from the local store once for every need the current wait
/// names, and the open typed needs the waiting session's run raised with the
/// earlier logs that can say which of them are blocking.
struct StoreLookups<'b> {
    backend: &'b crate::session::Backend,
    needs: BTreeMap<String, NeedStanding>,
    open: Result<Vec<(String, String)>, String>,
    /// The logs of [`members_since_raised`], from this machine's copies: no
    /// request goes out for them, and none is read while the session itself
    /// raised every open need.
    earlier: Vec<Option<Vec<Event>>>,
}

impl<'b> StoreLookups<'b> {
    fn new(backend: &'b crate::session::Backend, session: &str, events: &[Event]) -> Self {
        let identities: Vec<String> = waits::current_wait(events)
            .map(|c| {
                c.record
                    .items
                    .iter()
                    .filter(|it| it.kind == WaitItemKind::Need)
                    .filter_map(|it| it.target.get("needs").and_then(|v| v.as_array()))
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let needs = if identities.is_empty() {
            BTreeMap::new()
        } else {
            needs_standing(backend, session, &identities)
        };
        let open = open_typed_needs(backend, session);
        let earlier = members_since_raised(backend, session, open.as_deref().unwrap_or_default())
            .iter()
            .map(|member| {
                let read = backend.read_events_local(member);
                read.ok().map(|(_, events)| events)
            })
            .collect();
        StoreLookups {
            backend,
            needs,
            open,
            earlier,
        }
    }

    /// Why the read of `name` gave no answer ([`waits::NeedsUnresolved`]).
    fn unresolved(&self, name: &str) -> String {
        match &self.open {
            Err(why) => format!("the session's open needs could not be listed: {why}"),
            Ok(_) => format!(
                "whether an open need is blocking can't be told, because a wait event or an \
                 earlier log of this run can't be read. The session settles it by declaring its \
                 wait again with `koto wait set {name}`"
            ),
        }
    }
}

impl Lookups for StoreLookups<'_> {
    /// A session the store was read and no longer holds is gone: `set`
    /// recorded the wait only after checking the session existed, and koto
    /// removes only sessions that ended. A store that can't be read, or a
    /// log or template that can't, reads unknown.
    fn session_standing(&self, name: &str) -> SessionStanding {
        if crate::discover::validate_workflow_name(name).is_err() {
            return SessionStanding::Unknown;
        }
        match session_presence(self.backend, name) {
            Presence::Absent => SessionStanding::Gone,
            Presence::Unreadable => SessionStanding::Unknown,
            Presence::Present => match super::workspace::terminal_session(self.backend, name) {
                Some(true) => SessionStanding::Terminal,
                Some(false) => SessionStanding::Live,
                None => SessionStanding::Unknown,
            },
        }
    }

    fn open_needs(&self) -> Option<Vec<OpenNeed>> {
        self.open.as_ref().ok().map(|open| {
            open.iter()
                .map(|(identity, need_kind)| OpenNeed {
                    identity: identity.clone(),
                    need_kind: need_kind.clone(),
                })
                .collect()
        })
    }

    fn earlier_logs(&self) -> &[Option<Vec<Event>>] {
        &self.earlier
    }

    fn need_open(&self, identity: &str) -> Option<bool> {
        match self.needs.get(identity)? {
            NeedStanding::Open => Some(true),
            NeedStanding::Closed(_) => Some(false),
            NeedStanding::Foreign(_) | NeedStanding::Unresolved => None,
        }
    }
}

/// `set`'s view of the store for [`validate::resolve`].
struct StoreTargets<'b> {
    backend: &'b crate::session::Backend,
    session: &'b str,
}

impl validate::Targets for StoreTargets<'_> {
    fn session_exists(&self, name: &str) -> bool {
        self.backend.exists(name)
    }

    fn needs(&self, identities: &[String]) -> BTreeMap<String, NeedStanding> {
        needs_standing(self.backend, self.session, identities)
    }
}

/// What `set` or `clear` wrote before the read it prints.
#[derive(Debug, Clone, Copy)]
enum Written {
    /// `set` appended the wait's record.
    Recorded,
    /// `clear` appended the wait's end.
    Ended,
}

impl Written {
    fn as_str(self) -> &'static str {
        match self {
            Written::Recorded => "recorded",
            Written::Ended => "ended",
        }
    }
}

/// Print `name`'s read after `set` or `clear` wrote `written`. The write
/// has landed, so a read that can't be given now is no refusal: it prints
/// `{"v":1,"written":"<recorded|ended>","error":{"code":"store_unreadable",...}}`
/// and exits 0, and the message says the write landed. The caller runs
/// `koto wait show` for the read once the store answers.
fn print_read_after_write(
    backend: &crate::session::Backend,
    name: &str,
    written: Written,
) -> anyhow::Result<()> {
    let unreadable = |why: String| -> anyhow::Result<()> {
        let what = match written {
            Written::Recorded => "the wait was recorded",
            Written::Ended => "the wait was ended",
        };
        let out = serde_json::json!({
            "v": waits::READ_VERSION,
            "written": written.as_str(),
            "error": {
                "code": ReadRefusal::StoreUnreadable.code(),
                "message": format!("{what}, but the read after it could not be given: {why}"),
            },
        });
        println!("{}", serde_json::to_string(&out)?);
        Ok(())
    };
    let events = match backend.read_events(name) {
        Ok((_, events)) => events,
        Err(e) => return unreadable(format!("the session's log could not be read: {e}")),
    };
    let lookups = StoreLookups::new(backend, name, &events);
    match waits::read(name, &events, &lookups, SystemTime::now()) {
        Ok(read) => {
            println!("{}", serde_json::to_string(&read)?);
            if matches!(written, Written::Ended) {
                let still = read
                    .needs
                    .iter()
                    .filter(|need| need.blocking)
                    .map(|need| need.identity.as_str())
                    .collect::<Vec<_>>();
                say_still_blocking(name, &still);
            }
            Ok(())
        }
        Err(_) => unreadable(lookups.unresolved(name)),
    }
}

/// Print `name`'s read, with `dialog_need` for `dialog` when one is given.
/// A read whose needs can't be listed, or can't be told blocking or not,
/// refuses with `store_unreadable` instead: the read can't be given whole.
fn print_read(
    backend: &crate::session::Backend,
    name: &str,
    events: &[Event],
    dialog: Option<&str>,
) -> anyhow::Result<()> {
    let lookups = StoreLookups::new(backend, name, events);
    let Ok(mut read) = waits::read(name, events, &lookups, SystemTime::now()) else {
        ReadRefusal::StoreUnreadable.emit(&lookups.unresolved(name));
    };
    if let Some(text) = dialog {
        read.dialog_need = Some(waits::dialog_need(&read.needs, text));
    }
    println!("{}", serde_json::to_string(&read)?);
    Ok(())
}

/// Parse `--items` and check its shape ([`validate::check_items`]).
fn parse_items(raw: &str) -> Vec<WaitItem> {
    let text = match resolve_json_flag_source("--items", raw) {
        Ok(text) => text,
        Err(e) => refuse_items(e.message),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => refuse_items(format!("--items must be a JSON array of wait items: {e}")),
    };
    validate::check_items(&value).unwrap_or_else(|e| refuse_items(format!("--items: {e}")))
}

/// A wait id unique within the session: the session's name, its log
/// length, the time and this process, hashed.
fn new_wait_id(name: &str, events: &[Event], now: &str) -> String {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update(events.last().map(|e| e.seq).unwrap_or(0).to_le_bytes());
    h.update(now.as_bytes());
    h.update(std::process::id().to_le_bytes());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.update(nanos.to_le_bytes());
    format!("w-{}", &hex::encode(h.finalize())[..12])
}

/// The most bytes an `--ended-by-host` program name holds.
const ENDED_BY_CAP: usize = 64;

/// A caller error in `--ended-by-host`: exit 2 with `code`, nothing written.
fn refuse_ended_by(code: &str, message: &str) -> ! {
    exit_with_error_code(
        serde_json::json!({
            "v": waits::READ_VERSION,
            "error": {"code": code, "message": message},
        }),
        EXIT_CALLER_ERROR,
    );
}

/// Check `--ended-by-host` before anything is read or written. A session
/// that runs koto's hook records `seen` the normal way, so the flag is
/// refused whenever `KOTO_ANCHOR` is set to anything, valid or not. The
/// name is 1 to [`ENDED_BY_CAP`] ASCII letters, digits, `.`, `_` or `-`, so
/// it prints as itself wherever a reader shows it.
fn check_ended_by(program: &str) {
    let anchored = std::env::var_os(anchor::ANCHOR_ENV)
        .is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    if anchored {
        refuse_ended_by(
            "ended_by_host_under_anchor",
            "--ended-by-host is for a host program recording a wait for a session with no koto \
             hook; KOTO_ANCHOR is set, so record the wait without it",
        );
    }
    let valid = !program.is_empty()
        && program.len() <= ENDED_BY_CAP
        && program
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        refuse_ended_by(
            "invalid_ended_by",
            &format!(
                "--ended-by-host must be 1 to {ENDED_BY_CAP} ASCII letters, digits, '.', '_' or '-'"
            ),
        );
    }
}

fn handle_set(
    backend: &crate::session::Backend,
    name: &str,
    raw_items: &str,
    ended_by_host: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(program) = ended_by_host {
        check_ended_by(program);
    }
    let items = parse_items(raw_items);
    let events = read_log(backend, name);
    let targets = StoreTargets {
        backend,
        session: name,
    };
    if let Err(e) = validate::resolve(&items, &targets) {
        refuse_items(format!("--items: {e}"));
    }
    if let Err(e) = record(
        backend,
        name,
        &events,
        items,
        WaitSource::Declared,
        ended_by_host,
    ) {
        write_failed(&e.to_string());
    }
    print_read_after_write(backend, name, Written::Recorded)
}

/// A write that failed: exit 3 with the store's error.
fn write_failed(message: &str) -> ! {
    exit_with_error_code(
        serde_json::json!({
            "v": waits::READ_VERSION,
            "error": {"code": "write_failed", "message": message},
        }),
        EXIT_INFRASTRUCTURE,
    );
}

/// Record checked `items` as `name`'s wait from `source`: the one record
/// path, shared by `koto wait set` and the engine's `wait:` marker
/// ([`crate::engine::wait_on_entry`]). `events` is the session's log as the
/// caller read it.
///
/// A wait in effect is ended first with `wait_ended{replaced}`, so the log
/// never holds two waits in effect at once. The record carries the harness
/// session `KOTO_ANCHOR` names, and `activity_hook: seen` when that
/// session's hook stamp is fresh. With `ended_by_host` (only `koto wait set
/// --ended-by-host`, which has already refused it under `KOTO_ANCHOR`) it
/// carries `activity_hook: host` and the program's name in `ended_by`
/// instead. Then, with a harness session, the pointer
/// on its root anchor and the flag file, in that order: a flag never points
/// the hook at a wait the pointer doesn't name. A pointer or flag that
/// can't be written is a warning; an append that fails is the error, with
/// nothing after it written.
///
/// Every session a `session` item names gets `koto/links/waited-by/<name>`
/// right after the record ([`write_waited_by`]), so its terminal tick can
/// ring this session ([`ring_waiters`]). The names are checked against the
/// session-name rule before anything at all is written.
///
/// A wait a subagent records ([`from_subagent`]) names no harness session:
/// the tool-call hook leaves a subagent's calls alone, and the pointer and
/// the flag belong to the wait of the session that started it. A need this
/// wait newly marks blocking is named on stderr ([`say_newly_blocking`]).
pub(crate) fn record(
    backend: &crate::session::Backend,
    name: &str,
    events: &[Event],
    items: Vec<WaitItem>,
    source: WaitSource,
    ended_by_host: Option<&str>,
) -> anyhow::Result<()> {
    let named = named_sessions(&items);
    check_link_names(name, &named)?;
    let current = waits::current_wait(events).filter(|c| c.in_effect());
    if let Some(current) = &current {
        backend.append_event(
            name,
            &EventPayload::WaitEnded(WaitEnded {
                wait_id: current.record.wait_id.clone(),
                reason: WaitEndReason::Replaced,
            }),
            &now_iso8601(),
        )?;
    }
    let harness = harness_from_env().filter(|_| !from_subagent());
    let newly = newly_blocking(backend, name, events, &items);
    let previous = current.and_then(|c| Some((c.record.harness_session.clone()?, c.seq)));
    let now = now_iso8601();
    let wait_id = new_wait_id(name, events, &now);
    let record = WaitRecorded {
        wait_id: wait_id.clone(),
        source,
        items,
        harness_session: harness.clone(),
        activity_hook: match (ended_by_host, harness.as_deref()) {
            (Some(_), _) => ActivityHook::Host,
            (None, Some(id)) => hook_seen(id),
            (None, None) => ActivityHook::Unseen,
        },
        ended_by: ended_by_host.map(str::to_string),
    };
    backend.append_event(name, &EventPayload::WaitRecorded(record), &now)?;
    say_newly_blocking(name, &newly, ended_by_host.is_some());
    write_waited_by(backend, name, &named);
    // A replaced wait recorded in another harness session no longer has
    // anything for that session's hook to end.
    if let Some((old, seq)) = previous.filter(|(old, _)| Some(old) != harness.as_ref()) {
        drop_flag(backend, name, &old, seq);
    }
    let Some(id) = harness else {
        return Ok(());
    };
    let seq = backend.read_events(name).ok().and_then(|(_, events)| {
        events.iter().rev().find_map(|e| match &e.payload {
            EventPayload::WaitRecorded(r) if r.wait_id == wait_id => Some(e.seq),
            _ => None,
        })
    });
    match seq.map(|seq| write_pointer(backend, &id, name, seq)) {
        Some(Ok(())) => {
            if let Err(e) = write_flag(&id) {
                eprintln!("warning: the wait's flag file was not written: {e}");
            }
        }
        Some(Err(e)) => eprintln!("warning: the wait's pointer was not written: {e}"),
        None => {}
    }
    Ok(())
}

/// Whether this command comes from a subagent of the session rather than
/// from the session itself, by the agent the shipped hook
/// `plugins/koto-skills/hooks/pre-tool-use-agent.sh` puts in the command's
/// environment: `main` for the session's own calls, the subagent's id
/// otherwise. Without the variable the command counts as the session's.
fn from_subagent() -> bool {
    std::env::var(AGENT_ENV).is_ok_and(|agent| !agent.is_empty() && agent != "main")
}

/// The open needs of `name` that `items` name and that aren't known to be
/// blocking in `events` yet, each once. None when the open needs can't be
/// listed: the read says so, and the wait is recorded all the same.
fn newly_blocking(
    backend: &crate::session::Backend,
    name: &str,
    events: &[Event],
    items: &[WaitItem],
) -> Vec<String> {
    let named = waits::named_needs(items);
    if named.is_empty() {
        return Vec::new();
    }
    let lookups = StoreLookups::new(backend, name, events);
    let marks = waits::run_marks(events, &lookups);
    let open = lookups.open_needs().unwrap_or_default();
    open.into_iter()
        .map(|need| need.identity)
        .filter(|id| named.contains(&id.as_str()) && marks.blocking(id) != Some(true))
        .collect()
}

/// Say on stderr, in one line, that `needs` now read blocking and how the
/// session takes that back. The mark outlives the wait, so the session that
/// declared it has to know the way.
fn say_newly_blocking(name: &str, needs: &[String], by_host: bool) {
    if needs.is_empty() {
        return;
    }
    let way_back = if by_host {
        format!(
            "the session itself declares a wait without it with `koto wait set {name}`; ending \
             the host's wait doesn't do it"
        )
    } else {
        format!("run `koto wait clear {name}`, or declare a wait without it")
    };
    eprintln!(
        "note: blocking until answered or withdrawn: {}. If one stops holding up the work, {way_back}.",
        needs.join(", ")
    );
}

/// Say on stderr, in one line, that `needs` read blocking after a `clear`,
/// and what takes that back. A host program's wait named them, or was
/// recorded after the session's own, and ending it takes no mark back.
fn say_still_blocking(name: &str, needs: &[&str]) {
    if needs.is_empty() {
        return;
    }
    eprintln!(
        "note: still blocking after the clear, because of a host program's wait: {}. If one \
         stops holding up the work, the session itself declares a wait without it with \
         `koto wait set {name}`.",
        needs.join(", ")
    );
}

/// The sessions `items`' `session` items name, each once, in the order
/// they first appear.
fn named_sessions(items: &[WaitItem]) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    let listed = items
        .iter()
        .filter(|it| it.kind == WaitItemKind::Session)
        .filter_map(|it| it.target.get("sessions").and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|v| v.as_str());
    for session in listed {
        if !named.iter().any(|n| n == session) {
            named.push(session.to_string());
        }
    }
    named
}

/// Refuse, before any link key is built, a named session that fails koto's
/// session-name rule, and a waiter whose name can't be a link's peer. Both
/// end up in a context key: the link `koto/links/waited-by/<waiter>` on
/// each named session.
fn check_link_names(waiter: &str, named: &[String]) -> anyhow::Result<()> {
    if named.is_empty() {
        return Ok(());
    }
    for session in named {
        crate::discover::validate_workflow_name(session).map_err(|e| {
            anyhow::anyhow!(
                "a `session` item names '{}', which is not a session name: {e}",
                anchor::named_preview(session)
            )
        })?;
    }
    links::validate_peer(LinkKind::WaitedBy, waiter)?;
    Ok(())
}

/// Write `koto/links/waited-by/<waiter>` on each of `named`, through koto's
/// writer: the key is under `koto/`, so it is no activity of the named
/// session's, and nothing is written to the waiter's own log. The waiter
/// itself is skipped (a session never links to itself), and a link that
/// can't be written, as for a session the store no longer holds, is a
/// warning: the wait is already recorded, and a missing link costs only the
/// ring. Links are never removed when the wait ends.
fn write_waited_by(backend: &crate::session::Backend, waiter: &str, named: &[String]) {
    if named.is_empty() {
        return;
    }
    let hints = LinkHints::for_peer(backend, waiter);
    for session in named.iter().filter(|s| s.as_str() != waiter) {
        if let Err(e) = links::write_link(backend, session, LinkKind::WaitedBy, waiter, &hints) {
            eprintln!("warning: the wait on '{session}' has no waited-by link, so its end won't ring this session: {e}");
        }
    }
}

/// Ring the wake file of every session that recorded a wait naming
/// `name`, read from `name`'s `waited-by` links: for its terminal tick
/// (DESIGN-declared-waits.md, Decision 5).
///
/// A waiter is rung when its wait in effect still names `name` in a
/// `session` item, or when its log can't be read, since a ring only means
/// "look again". A waiter whose wait ended, was replaced by one that no
/// longer names `name`, or that the store no longer holds, is not, and
/// neither is a link naming no valid session. Never fails the caller: a
/// links read, root or ring that fails is one warning on stderr.
///
/// A process that sends no request for `name` (`--offline`, or
/// `--allow-store-mismatch` on a session of another store) rings nothing:
/// a cloud store's link listing asks the bucket, and such a tick must send
/// nothing. The waiter's read still finds the session ended.
pub(crate) fn ring_waiters(backend: &dyn SessionBackend, store: &dyn ContextStore, name: &str) {
    if crate::session::store_context::offline_for(name) {
        return;
    }
    let waiters: Vec<String> = match links::read_links(store, name) {
        Ok(found) => found
            .into_iter()
            .filter(|l| l.kind == LinkKind::WaitedBy)
            .map(|l| l.peer)
            .collect(),
        Err(e) => {
            eprintln!("warning: no waiter of '{name}' was rung: its links could not be read: {e}");
            return;
        }
    };
    if waiters.is_empty() {
        return;
    }
    let Some(root) = crate::koto_home::koto_home() else {
        eprintln!("warning: no waiter of '{name}' was rung: the koto root can't be resolved");
        return;
    };
    for waiter in waiters {
        if crate::discover::validate_workflow_name(&waiter).is_err() || !backend.exists(&waiter) {
            continue;
        }
        let still_waiting = match backend.read_events(&waiter) {
            Ok((_, events)) => names_session(&events, name),
            Err(_) => true,
        };
        if !still_waiting {
            continue;
        }
        if let Err(e) = crate::engine::wake_signal::ring(&root, &waiter) {
            eprintln!("warning: could not deliver a wake to {waiter:?}: {e}");
        }
    }
}

/// Whether the wait in effect in `events` names `session` in a `session`
/// item.
fn names_session(events: &[Event], session: &str) -> bool {
    waits::current_wait(events)
        .filter(|c| c.in_effect())
        .is_some_and(|c| named_sessions(&c.record.items).iter().any(|n| n == session))
}

/// End `name`'s wait `wait_id` with `reason`: append `wait_ended` and remove
/// the wait's flag file ([`drop_flag`]). `recorded` is the harness session it
/// was recorded in and the sequence number of its record. Shared by `koto wait
/// clear` and the engine's transition and terminal ends.
pub(crate) fn end(
    backend: &dyn SessionBackend,
    name: &str,
    wait_id: &str,
    recorded: (Option<&str>, u64),
    reason: WaitEndReason,
) -> anyhow::Result<()> {
    backend.append_event(
        name,
        &EventPayload::WaitEnded(WaitEnded {
            wait_id: wait_id.to_string(),
            reason,
        }),
        &now_iso8601(),
    )?;
    if let (Some(id), seq) = recorded {
        drop_flag(backend, name, id, seq);
    }
    Ok(())
}

/// `clear`: end the wait in effect as `cleared`, which also takes back the
/// blocking marks of the session's own waits ([`waits::Marks`]). With the
/// wait over already, the same end is appended for the marks alone, and only
/// when it would take one back from a need still open; the wait's own end
/// stays the first one. Otherwise nothing is written. A need that reads
/// blocking all the same is named on stderr ([`say_still_blocking`]).
fn handle_clear(backend: &crate::session::Backend, name: &str) -> anyhow::Result<()> {
    let events = read_log(backend, name);
    let Some(current) = waits::current_wait(&events).filter(|c| c.in_effect()) else {
        let lookups = StoreLookups::new(backend, name, &events);
        let marks = waits::run_marks(&events, &lookups);
        let open = lookups.open_needs().unwrap_or_default();
        let marked = open
            .iter()
            .any(|need| marks.blocking(&need.identity) != Some(false));
        let Some(wait_id) = marks.clearable().filter(|_| marked) else {
            let still = open
                .iter()
                .map(|need| need.identity.as_str())
                .filter(|id| marks.blocking(id) == Some(true))
                .collect::<Vec<_>>();
            say_still_blocking(name, &still);
            return print_read(backend, name, &events, None);
        };
        // The wait ended before this, and its flag with it.
        if let Err(e) = end(backend, name, wait_id, (None, 0), WaitEndReason::Cleared) {
            write_failed(&e.to_string());
        }
        return print_read_after_write(backend, name, Written::Ended);
    };
    if let Err(e) = end(
        backend,
        name,
        &current.record.wait_id,
        (current.record.harness_session.as_deref(), current.seq),
        WaitEndReason::Cleared,
    ) {
        write_failed(&e.to_string());
    }
    print_read_after_write(backend, name, Written::Ended)
}

fn handle_show(
    backend: &crate::session::Backend,
    name: &str,
    dialog: Option<String>,
) -> anyhow::Result<()> {
    print_read(backend, name, &read_log(backend, name), dialog.as_deref())
}

/// `show --harness-session <id>`: the read of the session the pointer on
/// `anchor-<id>` names, checked against the record it points at.
fn handle_show_harness(
    backend: &crate::session::Backend,
    id: &str,
    dialog: Option<String>,
) -> anyhow::Result<()> {
    if !anchor::valid_token(id) {
        ReadRefusal::NoAnchor.emit(&format!(
            "no anchor for harness session '{}': the id must match ^[A-Za-z0-9_-]{{1,128}}$",
            anchor::named_preview(id)
        ));
    }
    let pointer = match read_pointer(backend, id) {
        PointerRead::NoAnchor => ReadRefusal::NoAnchor.emit(&format!(
            "no anchor for harness session '{id}' ('{}')",
            anchor::anchor_name(id)
        )),
        PointerRead::Unreadable(message) => ReadRefusal::StoreUnreadable.emit(&message),
        PointerRead::None => {
            let mut none = waits::read("", &[], &waits::NoLookups, SystemTime::now())
                .expect("NoLookups lists its needs");
            if let Some(text) = dialog.as_deref() {
                none.dialog_need = Some(waits::dialog_need(&none.needs, text));
            }
            let mut read = serde_json::to_value(none)?;
            read["session"] = serde_json::Value::Null;
            println!("{}", serde_json::to_string(&read)?);
            return Ok(());
        }
        PointerRead::Found(p) => p,
    };
    let events = match backend.read_events(&pointer.session) {
        Ok((_, events)) => events,
        Err(e) => ReadRefusal::StoreUnreadable.emit(&format!(
            "the pointer for harness session '{id}' names '{}', whose log could not be read: {e}",
            pointer.session
        )),
    };
    if pointed_record(&events, pointer.seq, id).is_none() {
        ReadRefusal::StoreUnreadable.emit(&format!(
            "the pointer for harness session '{id}' names event {} of '{}', which is not a wait \
             recorded in that harness session",
            pointer.seq, pointer.session
        ));
    }
    print_read(backend, &pointer.session, &events, dialog.as_deref())
}

/// Whether `touch` found its flag, as [`take_touch_flag`] recorded it.
static TOUCH_FLAG_TAKEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Remove `touch`'s flag for harness id `id` before anything can refuse the
/// command, and remember whether it was there. The store guard refuses a
/// `touch` whose anchor belongs to another store (exit 3) before
/// [`handle_touch`] runs; taking the flag first means a refused `touch`
/// leaves no flag behind, so a broken or foreign store can't make every
/// later tool call start koto. `run_command` calls this first for `touch`,
/// and returns at once when it answers `false`.
pub(super) fn take_touch_flag(id: &str) -> bool {
    let taken = anchor::valid_token(id)
        && flag_path(id).is_some_and(|flag| {
            std::fs::symlink_metadata(&flag).is_ok() && std::fs::remove_file(&flag).is_ok()
        });
    *TOUCH_FLAG_TAKEN.get_or_init(|| taken)
}

/// `touch --harness-session <id>`: when the flag was there, end the pointed
/// wait as `activity` if it is the session's wait in effect and was
/// recorded in harness session `id`. The flag is already gone
/// ([`take_touch_flag`]). Prints nothing and never fails: the hook runs it
/// on tool calls while the flag is there, so the flag goes on every exit
/// and a broken store can't keep the hook calling koto.
fn handle_touch(backend: &crate::session::Backend, id: &str) {
    if !anchor::valid_token(id) {
        return;
    }
    let taken = match TOUCH_FLAG_TAKEN.get() {
        Some(taken) => *taken,
        None => take_touch_flag(id),
    };
    if taken {
        end_pointed_wait(backend, id);
    }
}

fn end_pointed_wait(backend: &crate::session::Backend, id: &str) {
    let PointerRead::Found(pointer) = read_pointer(backend, id) else {
        return;
    };
    let Ok((_, events)) = backend.read_events(&pointer.session) else {
        return;
    };
    let Some(current) = waits::current_wait(&events) else {
        return;
    };
    if current.seq != pointer.seq
        || !current.in_effect()
        || current.record.harness_session.as_deref() != Some(id)
    {
        return;
    }
    let _ = backend.append_event(
        &pointer.session,
        &EventPayload::WaitEnded(WaitEnded {
            wait_id: current.record.wait_id.clone(),
            reason: WaitEndReason::Activity,
        }),
        &now_iso8601(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_item(names: &[&str]) -> WaitItem {
        validate::check_items(&serde_json::json!([{"kind": "session", "sessions": names}]))
            .unwrap()
            .remove(0)
    }

    #[test]
    fn named_sessions_lists_each_session_item_name_once() {
        let mut items = vec![session_item(&["a", "b"]), session_item(&["b", "c"])];
        items.extend(
            validate::check_items(
                &serde_json::json!([{"kind": "time", "at": "2999-01-01T00:00:00Z"}]),
            )
            .unwrap(),
        );
        assert_eq!(named_sessions(&items), ["a", "b", "c"]);
    }

    #[test]
    fn a_name_failing_the_session_name_rule_is_refused_before_any_link() {
        let named = vec!["a".to_string(), "../x".to_string()];
        let err = check_link_names("wf", &named).unwrap_err().to_string();
        assert!(err.contains("not a session name"), "{err}");
        assert!(check_link_names("../wf", &["a".to_string()]).is_err());
        assert!(check_link_names("wf", &["a".to_string()]).is_ok());
        assert!(check_link_names("../wf", &[]).is_ok());
    }
}
