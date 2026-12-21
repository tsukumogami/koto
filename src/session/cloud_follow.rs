//! Following a replaced name to its live session
//! (DESIGN-session-replace.md, Decision 1, "Resolving the name").
//!
//! A command that names a session marks the name when its locate check runs
//! ([`note_named`]), and the first pull of that name takes the mark
//! ([`take_named`]). When the log that pull leaves here holds a replace seal
//! that kept the name, the pull goes on to the live session: it reads the
//! seal's `place`, or the newest `name_forwarded` line on the name's first
//! log, checks the place ([`check_place`]) and swaps the live log in for this
//! host's copy. A seal met by any other pull, or by a read of a session
//! nobody named, is left as it is, so koto's own reads of other sessions and
//! a command that already read the name half-way see the seal.

use std::collections::{BTreeSet, HashSet};
use std::sync::Mutex;

use serde_json::Value;

use super::CloudBackend;
use crate::engine::persistence::{superseded_by_in_log, HeldLogLock, SupersedeFence};
use crate::engine::types::{NameForwarded, SessionPlace, NAME_FORWARDED, PENDING_SCHEMA_VERSION};
use crate::session::links::MAX_SUPERSEDE_HOPS;
use crate::session::replace::cloud::synthetic_prefix;
use crate::session::{state_file_name, SessionBackend};

/// The names commands in this process named and whose first pull hasn't
/// run yet.
static NAMED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Mark `id` as named by the running command: its next pull may follow a
/// replace seal.
pub fn note_named(id: &str) {
    NAMED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string());
}

/// Take the mark [`note_named`] left on `id`, if any.
pub(super) fn take_named(id: &str) -> bool {
    NAMED.lock().unwrap_or_else(|e| e.into_inner()).remove(id)
}

/// A command that names a replaced session couldn't be brought to the live
/// one. Nothing on this host was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowRefused {
    /// The name the command was given.
    pub session: String,
    /// The place the walk stopped at, when there is one.
    pub place: Option<SessionPlace>,
    /// The command that finishes a replace still in progress there: set only
    /// when the place holds a pending successor.
    pub next: Option<String>,
    /// What went wrong.
    pub message: String,
}

impl FollowRefused {
    /// The refusal's code: `session_replace_pending` for a successor a
    /// replace hasn't released, `session_follow_refused` otherwise.
    pub fn code(&self) -> &'static str {
        if self.next.is_some() {
            "session_replace_pending"
        } else {
            "session_follow_refused"
        }
    }

    /// The JSON fields a refusal prints beside `error` and `command`.
    pub fn fields(&self) -> Value {
        let mut fields = serde_json::json!({
            "code": self.code(),
            "session": self.session,
        });
        if let Some(place) = &self.place {
            fields["place"] = serde_json::json!({"prefix": place.prefix, "name": place.name});
        }
        if let Some(next) = &self.next {
            fields["next"] = next.clone().into();
        }
        fields
    }
}

impl std::fmt::Display for FollowRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message)
    }
}

impl std::error::Error for FollowRefused {}

/// The [`FollowRefused`] in `e`'s chain of causes, if there is one.
pub fn follow_refused(e: &anyhow::Error) -> Option<&FollowRefused> {
    e.chain().find_map(|c| c.downcast_ref::<FollowRefused>())
}

/// The refusal this process met, kept for a command that prints its error
/// as text of its own ([`refusal_in`]).
static MET: Mutex<Option<FollowRefused>> = Mutex::new(None);

fn met(refused: FollowRefused) -> anyhow::Error {
    *MET.lock().unwrap_or_else(|e| e.into_inner()) = Some(refused.clone());
    anyhow::Error::new(refused)
}

/// The refusal this process met, when the error text `printed` carries it:
/// a command that turned the error into its own JSON still exits with the
/// refusal's code and fields.
pub fn refusal_in(printed: &str) -> Option<FollowRefused> {
    MET.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|r| printed.contains(&r.message))
}

/// One step of a walk: the place a seal or a forward names, and what the
/// session there has to show for it.
#[derive(Debug, Clone)]
struct Hop {
    place: SessionPlace,
    /// The session id the seal or forward names.
    sid: String,
    /// The package digest it carries.
    package: Option<String>,
    /// The session the seal was read from; for a forward, the root's.
    from: String,
    /// Whether the hop came from a forward on the root.
    forward: bool,
}

/// What a place holds once it checks out.
#[derive(Debug)]
enum Checked {
    /// The live session.
    Live,
    /// A successor replaced since, with its own seal.
    Sealed(Box<SupersedeFence>),
    /// A successor its replace hasn't released.
    Pending,
}

/// The header line of a log.
fn header_of(log: &[u8]) -> Option<Value> {
    let end = log.iter().position(|b| *b == b'\n').unwrap_or(log.len());
    serde_json::from_slice(&log[..end]).ok()
}

fn place_of(v: &Value) -> Option<SessionPlace> {
    serde_json::from_value(v.clone()).ok()
}

/// The newest `name_forwarded` line of a log.
fn last_forward(log: &[u8]) -> Option<NameForwarded> {
    String::from_utf8_lossy(log)
        .lines()
        .skip(1)
        .filter(|line| line.contains(NAME_FORWARDED))
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|e| e["type"] == NAME_FORWARDED)
        .filter_map(|e| serde_json::from_value::<NameForwarded>(e["payload"].clone()).ok())
        .last()
}

fn shown(place: &SessionPlace) -> String {
    format!("{}/{}", place.prefix, place.name)
}

/// Check the log `log` read at `hop`'s place before it's taken: the prefix
/// is the hash of the session id the hop names, or this workspace's own
/// prefix `own`; the header carries that id and `root` as its root; its last
/// absorbed entry carries the hop's package digest and names the session the
/// hop was read from (for a forward, `root_sid` anywhere in `absorbed`). The
/// error says which of these failed. A place that passes is live, sealed
/// again, or pending.
fn check_place(
    own: &str,
    root: &SessionPlace,
    root_sid: Option<&str>,
    hop: &Hop,
    log: &[u8],
) -> Result<Checked, String> {
    if hop.place.prefix != synthetic_prefix(&hop.sid) && hop.place.prefix != own {
        return Err(format!(
            "its prefix is neither the hash of session id {} nor this workspace's",
            hop.sid
        ));
    }
    let Some(header) = header_of(log) else {
        return Err("its log has no header koto can read".to_string());
    };
    let found = header["session_id"].as_str().unwrap_or_default();
    if found != hop.sid {
        return Err(format!(
            "its log holds session id '{found}', not {}",
            hop.sid
        ));
    }
    if place_of(&header["root"]).as_ref() != Some(root) {
        return Err(format!(
            "its log doesn't name {} as the name's first place",
            shown(root)
        ));
    }
    let absorbed = header["absorbed"].as_array().cloned().unwrap_or_default();
    let Some(last) = absorbed.last() else {
        return Err("its log names no session it was replaced from".to_string());
    };
    if hop.package.is_none() || last["package"].as_str() != hop.package.as_deref() {
        return Err("its package isn't the one the seal names".to_string());
    }
    let from_ok = if hop.forward {
        root_sid.is_some_and(|sid| absorbed.iter().any(|e| e["session_id"] == sid))
    } else {
        last["session_id"] == hop.from.as_str()
    };
    if !from_ok {
        return Err(format!(
            "it wasn't replaced from session {}",
            if hop.forward {
                root_sid.unwrap_or("the name's first")
            } else {
                hop.from.as_str()
            }
        ));
    }
    if header["schema_version"].as_u64() == Some(u64::from(PENDING_SCHEMA_VERSION)) {
        return Ok(Checked::Pending);
    }
    Ok(match superseded_by_in_log(&String::from_utf8_lossy(log)) {
        Some(fence) => Checked::Sealed(Box::new(fence)),
        None => Checked::Live,
    })
}

/// Read the log at a place: its bytes and ETag, or `None` when it holds
/// none.
type Fetch<'a> = &'a mut dyn FnMut(&SessionPlace) -> anyhow::Result<Option<(Vec<u8>, String)>>;

/// The live session a walk reached.
#[derive(Debug)]
struct Live {
    place: SessionPlace,
    bytes: Vec<u8>,
    etag: String,
}

/// Why a walk stopped short of a live session.
#[derive(Debug)]
enum Stop {
    /// A place didn't check out.
    Broken(SessionPlace, String),
    /// A place a seal names holds no log.
    Gone(SessionPlace),
    /// A place came round again.
    Loop(SessionPlace),
    /// More than [`MAX_SUPERSEDE_HOPS`] hops.
    TooLong(SessionPlace),
    /// A successor its replace hasn't released, with the seal that names it.
    Pending(SessionPlace, Box<SupersedeFence>),
    /// A log couldn't be read.
    Unread(SessionPlace, anyhow::Error),
}

/// Walk from the sealed log `start`, read at `at`, to the live session that
/// holds `name` now. `None` when there is nothing to follow: `start` holds no
/// replace seal, or one that gave the name to another session name.
///
/// Each seal's `place` is the next hop. The name's first log is read once a
/// place turns out sealed again (or at once, when `start` is it), and its
/// newest forward taken when it leads somewhere not seen yet; a forward to a
/// place that's gone falls back to the seals.
fn walk(
    name: &str,
    own: &str,
    at: &SessionPlace,
    start: &[u8],
    fetch: Fetch<'_>,
) -> Result<Option<Live>, Stop> {
    let Some(header) = header_of(start) else {
        return Ok(None);
    };
    let Some(mut fence) = superseded_by_in_log(&String::from_utf8_lossy(start))
        .filter(|f| f.is_replace_seal() && f.by == name)
        .map(Box::new)
    else {
        return Ok(None);
    };
    let root = place_of(&header["root"]).unwrap_or_else(|| at.clone());
    let mut from = header["session_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut root_sid = (*at == root).then(|| from.clone());
    let mut forward = (*at == root).then(|| last_forward(start)).flatten();
    let mut root_read = *at == root;
    let mut seen = HashSet::from([at.clone()]);
    let mut hops = 0;
    loop {
        // The root's newest forward, when it leads somewhere new.
        if let Some(fw) = forward.take().filter(|fw| !seen.contains(&fw.place)) {
            let hop = Hop {
                place: fw.place.clone(),
                sid: fw.by_session_id.clone(),
                package: fw.package.clone(),
                from: root_sid.clone().unwrap_or_default(),
                forward: true,
            };
            seen.insert(hop.place.clone());
            match try_hop(
                fetch,
                name,
                own,
                &root,
                root_sid.as_deref(),
                &hop,
                &mut hops,
            )? {
                None => {}
                Some((Checked::Live, bytes, etag)) => {
                    return Ok(Some(Live {
                        place: hop.place,
                        bytes,
                        etag,
                    }))
                }
                Some((Checked::Pending, _, _)) => return Err(Stop::Pending(hop.place, fence)),
                Some((Checked::Sealed(next), _, _)) => {
                    if !(next.is_replace_seal() && next.by == name) {
                        return Ok(None);
                    }
                    fence = next;
                    from = hop.sid;
                }
            }
        }
        let Some(place) = fence.place.clone() else {
            return Ok(None);
        };
        let hop = Hop {
            place: place.clone(),
            sid: fence.by_session_id.clone(),
            package: fence.package.clone(),
            from: from.clone(),
            forward: false,
        };
        if !seen.insert(place.clone()) {
            return Err(Stop::Loop(place));
        }
        match try_hop(
            fetch,
            name,
            own,
            &root,
            root_sid.as_deref(),
            &hop,
            &mut hops,
        )? {
            None => return Err(Stop::Gone(place)),
            Some((Checked::Live, bytes, etag)) => return Ok(Some(Live { place, bytes, etag })),
            Some((Checked::Pending, _, _)) => return Err(Stop::Pending(place, fence)),
            Some((Checked::Sealed(next), _, _)) => {
                if !(next.is_replace_seal() && next.by == name) {
                    return Ok(None);
                }
                if !root_read {
                    root_read = true;
                    if let Some((bytes, _)) =
                        fetch(&root).map_err(|e| Stop::Unread(root.clone(), e))?
                    {
                        root_sid = header_of(&bytes)
                            .and_then(|h| h["session_id"].as_str().map(str::to_string));
                        forward = last_forward(&bytes);
                    }
                }
                fence = next;
                from = hop.sid;
            }
        }
    }
}

/// Read `hop`'s place and check it: `None` when it holds no log.
///
/// The place comes from bucket text (a seal or a forward), so before any
/// GET its key is checked: the name has to be `name`, since every replace
/// the walk follows kept the name, and the prefix has to be the hash of the
/// session id named or this workspace's. A place that fails either is
/// refused without being read.
fn try_hop(
    fetch: Fetch<'_>,
    name: &str,
    own: &str,
    root: &SessionPlace,
    root_sid: Option<&str>,
    hop: &Hop,
    hops: &mut usize,
) -> Result<Option<(Checked, Vec<u8>, String)>, Stop> {
    *hops += 1;
    if *hops > MAX_SUPERSEDE_HOPS {
        return Err(Stop::TooLong(hop.place.clone()));
    }
    if hop.place.name != name {
        return Err(Stop::Broken(
            hop.place.clone(),
            format!(
                "it names session {:?}, and a replace that kept the name leads only to '{name}'",
                hop.place.name
            ),
        ));
    }
    if hop.place.prefix != synthetic_prefix(&hop.sid) && hop.place.prefix != own {
        return Err(Stop::Broken(
            hop.place.clone(),
            format!(
                "its prefix is neither the hash of session id {} nor this workspace's",
                hop.sid
            ),
        ));
    }
    let Some((bytes, etag)) = fetch(&hop.place).map_err(|e| Stop::Unread(hop.place.clone(), e))?
    else {
        return Ok(None);
    };
    let checked = check_place(own, root, root_sid, hop, &bytes)
        .map_err(|why| Stop::Broken(hop.place.clone(), why))?;
    Ok(Some((checked, bytes, etag)))
}

/// A GET of a bucket key: `None` when nothing is there.
pub type KeyGet<'a> = &'a mut dyn FnMut(&str) -> Result<Option<Vec<u8>>, String>;

/// Where the session `name`, whose log `start` was read at `at`, lives
/// now, for a reader that walks the bucket without a copy of its own (a
/// fleet walk from a seat): its place and log, read through `get`.
/// `Ok(None)` when `start` holds no replace seal that kept the name. `own`
/// is the prefix of the name's workspace, the one a successor that isn't
/// under its own synthetic prefix must be under. `Err` says why the walk
/// stopped short.
pub fn live_place(
    name: &str,
    own: &str,
    at: &SessionPlace,
    start: &[u8],
    get: KeyGet<'_>,
) -> Result<Option<(SessionPlace, Vec<u8>)>, String> {
    let mut fetch = |place: &SessionPlace| {
        get(&format!(
            "{}/{}/{}",
            place.prefix,
            place.name,
            state_file_name(&place.name)
        ))
        .map(|b| b.map(|b| (b, String::new())))
        .map_err(|e| anyhow::anyhow!(e))
    };
    match walk(name, own, at, start, &mut fetch) {
        Ok(live) => Ok(live.map(|l| (l.place, l.bytes))),
        Err(stop) => Err(stop.refusal(name).message),
    }
}

impl Stop {
    fn refusal(self, name: &str) -> FollowRefused {
        let refused = |place: SessionPlace, message: String| FollowRefused {
            session: name.to_string(),
            place: Some(place),
            next: None,
            message,
        };
        match self {
            Stop::Broken(place, why) => {
                let message = format!(
                    "session '{name}' was replaced, and the place its replace names, {}, \
                     doesn't check out: {why}; nothing on this host was changed",
                    shown(&place)
                );
                refused(place, message)
            }
            Stop::Gone(place) => {
                let message = format!(
                    "session '{name}' was replaced, and the place its replace names, {}, \
                     holds no log; nothing on this host was changed",
                    shown(&place)
                );
                refused(place, message)
            }
            Stop::Loop(place) => {
                let message = format!(
                    "session '{name}' was replaced, and its replaces lead back to {}; \
                     nothing on this host was changed",
                    shown(&place)
                );
                refused(place, message)
            }
            Stop::TooLong(place) => {
                let message = format!(
                    "session '{name}' was replaced more than {MAX_SUPERSEDE_HOPS} times in a \
                     row without a forward koto could use, so koto stopped at {}; nothing on \
                     this host was changed",
                    shown(&place)
                );
                refused(place, message)
            }
            Stop::Unread(place, e) => {
                let message = format!(
                    "session '{name}' was replaced, and the log at {} couldn't be read: {e:#}; \
                     nothing on this host was changed, so run the command again",
                    shown(&place)
                );
                refused(place, message)
            }
            Stop::Pending(place, fence) => {
                let host = fence.actor.host.clone().unwrap_or_default();
                let on = if host.is_empty() {
                    "the host that started it".to_string()
                } else {
                    format!("host '{host}', which started it")
                };
                let next = format!("koto session replace {name}");
                FollowRefused {
                    session: name.to_string(),
                    message: format!(
                        "a replace of session '{name}' is in progress: its successor at {} \
                         hasn't been released yet; run `{next}` again on {on}, then this \
                         command again; nothing on this host was changed",
                        shown(&place)
                    ),
                    place: Some(place),
                    next: Some(next),
                }
            }
        }
    }
}

impl CloudBackend {
    /// Follow `id` to its live session when the log this host's copy was
    /// replaced from, as the pull just left it, is sealed by a replace that
    /// kept the name. A copy holding writes the bucket never took (a batch
    /// still open, or a log past its last sync) starts from the bucket's
    /// copy at its home instead, one GET. That GET isn't made when the
    /// session was `settled` by its own tick's or write window's first pull,
    /// unless the pull just met the seal (`seal_reported`); and a GET that
    /// fails when the pull didn't meet the seal leaves the local copy in
    /// use, as the pull does. `true` when the live session was taken; nothing is changed
    /// unless the walk reaches one that checks out.
    pub(super) fn follow_named(
        &self,
        id: &str,
        held: Option<&HeldLogLock>,
        seal_reported: bool,
        settled: bool,
    ) -> anyhow::Result<bool> {
        if super::offline(id) {
            return Ok(false);
        }
        let Some(local) = self.read_local_state_bytes(id) else {
            return Ok(false);
        };
        let Ok(home) = self.home_prefix(id) else {
            return Ok(false);
        };
        let at = SessionPlace {
            prefix: home.prefix.clone(),
            name: id.to_string(),
        };
        let mut fetch = |place: &SessionPlace| {
            self.replace_get_etag(&format!(
                "{}/{}/{}",
                place.prefix,
                place.name,
                state_file_name(&place.name)
            ))
        };
        let unpushed =
            self.journal(id).is_open() || !self.stamp(id).is_some_and(|s| s.matches(&local));
        let sealed = |log: &[u8]| {
            superseded_by_in_log(&String::from_utf8_lossy(log))
                .is_some_and(|f| f.is_replace_seal() && f.by == id)
        };
        let start = if sealed(&local) {
            local.clone()
        } else if seal_reported {
            match fetch(&at)? {
                Some((bytes, _)) if sealed(&bytes) => bytes,
                _ => return Ok(false),
            }
        } else if unpushed && !settled {
            match fetch(&at) {
                Ok(Some((bytes, _))) if sealed(&bytes) => bytes,
                _ => return Ok(false),
            }
        } else {
            return Ok(false);
        };
        let live = walk(id, &self.prefix, &at, &start, &mut fetch)
            .map_err(|stop| met(stop.refusal(id)))?;
        let Some(live) = live else {
            return Ok(false);
        };
        self.adopt_followed(id, &local, unpushed, live, held)?;
        Ok(true)
    }

    /// Swap `live`'s log in for this host's copy of `id`, which read `local`,
    /// under the copy's append lock. The live log is staged in a directory
    /// with nothing else, so the old copy's context isn't left beside it.
    /// A copy holding writes the bucket never took (`unpushed`) is copied
    /// whole to `.kept-follow/<id>-<its session id>` under the sessions
    /// directory first, and the command says where.
    fn adopt_followed(
        &self,
        id: &str,
        local: &[u8],
        unpushed: bool,
        live: Live,
        held: Option<&HeldLogLock>,
    ) -> anyhow::Result<()> {
        let dir = self.local.session_dir(id);
        let state_path = dir.join(state_file_name(id));
        let refused = |message: String| {
            met(FollowRefused {
                session: id.to_string(),
                place: Some(live.place.clone()),
                next: None,
                message,
            })
        };
        let local_sid = header_of(local)
            .and_then(|h| h["session_id"].as_str().map(str::to_string))
            .unwrap_or_default();
        let staging = tempfile::Builder::new()
            .prefix(&format!(".follow-{id}-"))
            .tempdir_in(self.local.base_dir())?;
        let staged = staging.path().join(id);
        std::fs::create_dir_all(&staged)?;
        std::fs::write(staged.join(state_file_name(id)), &live.bytes)?;
        // A tick that holds the old copy's tick lock still holds the new
        // one's.
        let tick = dir.join("tick.lock");
        if tick.is_file() {
            let _ = std::fs::hard_link(&tick, staged.join("tick.lock"));
        }
        let kept = self
            .local
            .base_dir()
            .join(KEPT_DIR)
            .join(kept_name(id, &local_sid));
        let swap = || {
            if std::fs::read(&state_path).ok().as_deref() != Some(local) {
                return Err(refused(format!(
                    "session '{id}' was replaced, and this host's copy changed while koto was \
                     reaching the session at {}; nothing was changed, so run the command again",
                    shown(&live.place)
                )));
            }
            if unpushed {
                copy_tree(&dir, &kept).map_err(|e| {
                    refused(format!(
                        "session '{id}' was replaced by the session at {}, and this host's copy \
                         holds writes the bucket never took, which koto couldn't keep at {}: \
                         {e}; nothing was changed",
                        shown(&live.place),
                        kept.display()
                    ))
                })?;
            }
            let adopted = self.replace_adopt_mirror(
                id,
                &staged,
                &live.bytes,
                Some(&live.etag),
                std::slice::from_ref(&local_sid),
            )?;
            if !adopted {
                return Err(refused(format!(
                    "session '{id}' was replaced, and another session took its name on this host \
                     while koto was reaching the session at {}; nothing was changed",
                    shown(&live.place)
                )));
            }
            Ok(())
        };
        match held {
            Some(held) => crate::engine::persistence::with_held_log_lock(held, &state_path, swap)?,
            None => crate::engine::persistence::with_log_replace_lock(
                &state_path,
                crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
                swap,
            )?,
        }
        if unpushed {
            eprintln!(
                "warning: session '{id}' was replaced by the session at {}, and this host's copy \
                 held writes the bucket never took; that copy was kept whole at {}, and this \
                 command runs on the live session",
                shown(&live.place),
                kept.display()
            );
        }
        Ok(())
    }
}

impl CloudBackend {
    /// The live sessions that copies of `id` under other prefixes lead to
    /// when a replace sealed them, for a refusal to name. `indexed` is the
    /// name index's prefixes for `id` that the lookup already listed, this
    /// workspace's left out. A name never replaced has one entry there, so
    /// nothing more is asked; a replace adds one for the successor, and only
    /// then is each copy's log read, at most [`MAX_ELSEWHERE`] of them, and a
    /// sealed one walked to the session that holds the name now, checked as
    /// a command naming it would check it. Anything that can't be read is
    /// left out.
    pub(super) fn live_places_elsewhere(&self, id: &str, indexed: &[String]) -> Vec<SessionPlace> {
        if indexed.len() < 2 {
            return Vec::new();
        }
        let mut get = |key: &str| {
            self.replace_get_etag(key)
                .map(|found| found.map(|(bytes, _)| bytes))
                .map_err(|e| format!("{e:#}"))
        };
        let mut live = Vec::new();
        for prefix in indexed.iter().take(MAX_ELSEWHERE) {
            let at = SessionPlace {
                prefix: prefix.clone(),
                name: id.to_string(),
            };
            let key = format!("{prefix}/{id}/{}", state_file_name(id));
            let Ok(Some(log)) = get(&key) else {
                continue;
            };
            if let Ok(Some((place, _))) = live_place(id, prefix, &at, &log, &mut get) {
                if !live.contains(&place) {
                    live.push(place);
                }
            }
        }
        live
    }
}

impl CloudBackend {
    /// Take the session `id` from the name index when its first place, this
    /// workspace's, holds no log any more: the first of `indexed`'s prefixes
    /// (at most [`MAX_ELSEWHERE`]) whose log is a successor under its own
    /// synthetic prefix, released, with this workspace's place of `id` as its
    /// root. A sealed one is followed on as a seal at any place is. `true`
    /// when a live session was put here as this host's copy; `false`, with
    /// nothing changed, when no copy is such a successor. A walk that stops
    /// short refuses, as it does from a seal.
    pub(super) fn adopt_by_index(&self, id: &str, indexed: &[String]) -> anyhow::Result<bool> {
        let root = SessionPlace {
            prefix: self.prefix.clone(),
            name: id.to_string(),
        };
        let mut fetch = |place: &SessionPlace| {
            self.replace_get_etag(&format!(
                "{}/{}/{}",
                place.prefix,
                place.name,
                state_file_name(&place.name)
            ))
        };
        for prefix in indexed.iter().take(MAX_ELSEWHERE) {
            let at = SessionPlace {
                prefix: prefix.clone(),
                name: id.to_string(),
            };
            let Some((bytes, etag)) = fetch(&at)? else {
                continue;
            };
            let Some(header) = header_of(&bytes) else {
                continue;
            };
            let sid = header["session_id"].as_str().unwrap_or_default();
            let successor = !sid.is_empty()
                && *prefix == synthetic_prefix(sid)
                && place_of(&header["root"]).as_ref() == Some(&root)
                && header["absorbed"].as_array().is_some_and(|a| !a.is_empty())
                && header["schema_version"].as_u64() != Some(u64::from(PENDING_SCHEMA_VERSION));
            if !successor {
                continue;
            }
            let live = match walk(id, &self.prefix, &at, &bytes, &mut fetch) {
                Ok(Some(live)) => live,
                Ok(None) if superseded_by_in_log(&String::from_utf8_lossy(&bytes)).is_none() => {
                    Live {
                        place: at,
                        bytes,
                        etag,
                    }
                }
                Ok(None) => continue,
                Err(stop) => return Err(met(stop.refusal(id))),
            };
            // A host with no copy may have no sessions directory yet.
            std::fs::create_dir_all(self.local.base_dir())?;
            let staging = tempfile::Builder::new()
                .prefix(&format!(".follow-{id}-"))
                .tempdir_in(self.local.base_dir())?;
            let staged = staging.path().join(id);
            std::fs::create_dir_all(&staged)?;
            std::fs::write(staged.join(state_file_name(id)), &live.bytes)?;
            return self.replace_adopt_mirror(id, &staged, &live.bytes, Some(&live.etag), &[]);
        }
        Ok(false)
    }
}

/// How many copies under other prefixes a refusal reads to name the live
/// session.
const MAX_ELSEWHERE: usize = 8;

/// Where, under the sessions directory, a follow keeps a copy that held
/// writes the bucket never took. Not a session name, so no listing reads it.
const KEPT_DIR: &str = ".kept-follow";

/// The directory under `.kept-follow` a copy of `id` is kept in:
/// `<id>-<session id>`. The session id comes from the copy's header, which
/// may have been pulled from the bucket, so one koto wouldn't generate (a
/// `/`, a `..`, nothing at all) is never part of a path: such a copy is
/// kept under `<id>-unknown-<time>` instead, and its writes are kept all
/// the same. [`copy_tree`] clears its target first, so this is what keeps
/// it inside `.kept-follow`.
fn kept_name(id: &str, local_sid: &str) -> String {
    if crate::session::continues_bucket::is_session_id(local_sid) {
        return format!("{id}-{local_sid}");
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{id}-unknown-{nanos}-{}", std::process::id())
}

/// Copy the directory `from` to `to`, replacing what `to` held.
fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to)?;
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PKG: &str = "sha256:aa";

    fn place(prefix: &str, name: &str) -> SessionPlace {
        SessionPlace {
            prefix: prefix.to_string(),
            name: name.to_string(),
        }
    }

    fn log(header: Value, events: &[Value]) -> Vec<u8> {
        let mut out = serde_json::to_string(&header).unwrap();
        for e in events {
            out.push('\n');
            out.push_str(&serde_json::to_string(e).unwrap());
        }
        out.push('\n');
        out.into_bytes()
    }

    fn seal(by_sid: &str, at: &SessionPlace, root: &SessionPlace) -> Value {
        json!({"seq": 9, "timestamp": "t", "type": "session_superseded", "payload": {
            "by": "n", "by_session_id": by_sid, "actor": {"host": "h1"}, "at": "t",
            "replaced": true, "place": at, "root": root, "package": PKG}})
    }

    fn successor(sid: &str, root: &SessionPlace, from: &[&str]) -> Value {
        let absorbed: Vec<Value> = from
            .iter()
            .map(|s| json!({"name": "n", "session_id": s, "kind": "replaced", "package": PKG}))
            .collect();
        json!({"schema_version": 1, "workflow": "n", "session_id": sid,
               "root": root, "absorbed": absorbed})
    }

    fn hop(sid: &str, from: &str) -> Hop {
        Hop {
            place: place(&synthetic_prefix(sid), "n"),
            sid: sid.to_string(),
            package: Some(PKG.to_string()),
            from: from.to_string(),
            forward: false,
        }
    }

    #[test]
    fn a_place_checks_out_only_when_every_condition_holds() {
        let root = place("p0000000000000000", "n");
        let good = log(successor("s1", &root, &["s0"]), &[]);
        let h = hop("s1", "s0");
        assert!(matches!(
            check_place("own", &root, None, &h, &good),
            Ok(Checked::Live)
        ));

        let mut wrong_prefix = h.clone();
        wrong_prefix.place.prefix = "ffffffffffffffff".into();
        assert!(check_place("own", &root, None, &wrong_prefix, &good)
            .unwrap_err()
            .contains("prefix"));
        // This workspace's own prefix is a place too (--from).
        let mut own = h.clone();
        own.place.prefix = "own".into();
        assert!(check_place("own", &root, None, &own, &good).is_ok());

        let other_id = log(successor("s9", &root, &["s0"]), &[]);
        assert!(check_place("own", &root, None, &h, &other_id)
            .unwrap_err()
            .contains("session id"));
        let other_root = log(successor("s1", &place("q", "n"), &["s0"]), &[]);
        assert!(check_place("own", &root, None, &h, &other_root)
            .unwrap_err()
            .contains("first place"));
        let other_from = log(successor("s1", &root, &["s7"]), &[]);
        assert!(check_place("own", &root, None, &h, &other_from)
            .unwrap_err()
            .contains("replaced from"));
        let mut other_pkg = h.clone();
        other_pkg.package = Some("sha256:bb".into());
        assert!(check_place("own", &root, None, &other_pkg, &good)
            .unwrap_err()
            .contains("package"));

        let mut pending = successor("s1", &root, &["s0"]);
        pending["schema_version"] = json!(u64::from(PENDING_SCHEMA_VERSION));
        assert!(matches!(
            check_place("own", &root, None, &h, &log(pending, &[])),
            Ok(Checked::Pending)
        ));
    }

    #[test]
    fn a_forward_needs_the_roots_id_anywhere_in_absorbed() {
        let root = place("p0000000000000000", "n");
        let newest = log(successor("s3", &root, &["s0", "s1", "s2"]), &[]);
        let mut h = hop("s3", "s0");
        h.forward = true;
        assert!(check_place("own", &root, Some("s0"), &h, &newest).is_ok());
        assert!(check_place("own", &root, Some("s5"), &h, &newest).is_err());
        // The same hop read from a seal needs the last entry.
        h.forward = false;
        assert!(check_place("own", &root, None, &h, &newest).is_err());
    }

    #[test]
    fn a_walk_follows_seals_and_stops_at_a_loop() {
        let root = place("p0000000000000000", "n");
        let a = place(&synthetic_prefix("s1"), "n");
        let b = place(&synthetic_prefix("s2"), "n");
        let start = log(
            json!({"schema_version": 1, "session_id": "s0"}),
            &[seal("s1", &a, &root)],
        );
        let at_a = log(successor("s1", &root, &["s0"]), &[seal("s2", &b, &root)]);
        let at_b = log(successor("s2", &root, &["s0", "s1"]), &[]);
        let mut asked = Vec::new();
        let live = walk("n", "own", &root, &start, &mut |p| {
            asked.push(p.clone());
            Ok(if *p == a {
                Some((at_a.clone(), "ea".into()))
            } else if *p == b {
                Some((at_b.clone(), "eb".into()))
            } else {
                None
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(live.place, b);
        assert_eq!(asked, [a.clone(), b.clone()]);

        // b sealed back to a: a loop.
        let looped = log(
            successor("s2", &root, &["s0", "s1"]),
            &[seal("s1", &a, &root)],
        );
        let stop = walk("n", "own", &root, &start, &mut |p| {
            Ok(if *p == a {
                Some((at_a.clone(), "ea".into()))
            } else if *p == b {
                Some((looped.clone(), "eb".into()))
            } else {
                None
            })
        })
        .unwrap_err();
        assert!(matches!(stop, Stop::Loop(ref p) if *p == a), "{stop:?}");
    }

    #[test]
    fn a_place_with_another_name_or_prefix_is_refused_without_a_read() {
        let root = place("p0000000000000000", "n");
        let start_at = |at: &SessionPlace| {
            log(
                json!({"schema_version": 1, "session_id": "s0"}),
                &[seal("s1", at, &root)],
            )
        };
        let good_prefix = synthetic_prefix("s1");
        for (at, why) in [
            (place(&good_prefix, "../escape"), "names session"),
            (place(&good_prefix, "other"), "names session"),
            (place(&good_prefix, ""), "names session"),
            (place("ffffffffffffffff/../x", "n"), "prefix"),
        ] {
            let mut asked = Vec::new();
            let stop = walk("n", "own", &root, &start_at(&at), &mut |p| {
                asked.push(p.clone());
                Ok(None)
            })
            .unwrap_err();
            assert!(
                matches!(&stop, Stop::Broken(p, w) if *p == at && w.contains(why)),
                "{at:?}: {stop:?}"
            );
            assert!(asked.is_empty(), "{at:?} was read: {asked:?}");
        }
    }

    #[test]
    fn a_kept_copy_is_named_by_its_session_id_only_when_koto_could_have_made_it() {
        let sid = "0123abcd-0123-4567-89ab-0123456789ab";
        assert_eq!(kept_name("n", sid), format!("n-{sid}"));
        for bad in [
            "",
            "../..",
            "a/b",
            "../../etc",
            "0123ABCD-0123-4567-89ab-0123456789ab",
        ] {
            let kept = kept_name("n", bad);
            assert!(kept.starts_with("n-unknown-"), "{bad:?}: {kept}");
            assert!(
                !kept.contains('/') && !kept.contains(".."),
                "{bad:?}: {kept}"
            );
        }
    }

    #[test]
    fn a_walk_past_the_hop_limit_stops_where_it_reached() {
        let root = place("p0000000000000000", "n");
        let sids: Vec<String> = (0..=MAX_SUPERSEDE_HOPS + 1)
            .map(|i| format!("s{i}"))
            .collect();
        let at = |i: usize| place(&synthetic_prefix(&sids[i]), "n");
        // Every place checks out and is sealed on to the next: only the
        // hop limit stops the walk.
        let logs: Vec<Vec<u8>> = (1..sids.len())
            .map(|i| {
                let from: Vec<&str> = sids[..i].iter().map(String::as_str).collect();
                let next = (i + 1 < sids.len())
                    .then(|| seal(&sids[i + 1], &at(i + 1), &root))
                    .into_iter()
                    .collect::<Vec<_>>();
                log(successor(&sids[i], &root, &from), &next)
            })
            .collect();
        let start = log(
            json!({"schema_version": 1, "session_id": "s0"}),
            &[seal("s1", &at(1), &root)],
        );
        let mut asked = 0;
        let stop = walk("n", "own", &root, &start, &mut |p| {
            asked += 1;
            Ok((1..sids.len())
                .find(|&i| at(i) == *p)
                .map(|i| (logs[i - 1].clone(), format!("e{i}"))))
        })
        .unwrap_err();
        let limit = MAX_SUPERSEDE_HOPS + 1;
        assert!(
            matches!(stop, Stop::TooLong(ref p) if *p == at(limit)),
            "{stop:?}"
        );
        assert_eq!(asked, MAX_SUPERSEDE_HOPS, "no place past the limit is read");
        let refused = stop.refusal("n");
        assert_eq!(refused.place, Some(at(limit)));
        assert_eq!(refused.next, None);
    }
}
