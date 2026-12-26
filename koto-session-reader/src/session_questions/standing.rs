//! The reader's lazy index, and the reader's own host reads beside it.
//!
//! The index's maps and lookups are koto's own, from
//! [`crate::decisions::index`], and so is the note-line seal, from
//! [`crate::decisions::prompt`]. The host reads here (`verified_in`,
//! `run_predecessors`, `hops_to`, `session_present`, `header_session_id`,
//! `read_host_id` and `supersede_fence`) read the local store the way koto's
//! do, without koto's backend. They back the reader's [`QuestionHost`], so
//! the question rules in [`crate::decisions::questions`] run over them, and
//! `tests/session_questions_agreement_test.rs` in koto holds the two reads
//! in step. Where koto reads every session up front, this index holds only
//! what it was loaded with and records each lookup that needed more, so the
//! read can load that and ask again (koto's `Index::printing_local` works
//! the same way).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::body::{valid_workflow_name, DecisionBody};
use super::store::{read_marker, Entry};
use crate::decisions::index::{Asked, Maps, QuestionIndex};
use crate::decisions::prompt::note_line;
use crate::decisions::questions::QuestionHost;
use crate::fs_read::{read_store_file, ReadMode};

/// Where the read runs: the sessions directory, the koto root, and every
/// file it has opened so far.
pub struct Ctx {
    pub root: PathBuf,
    pub koto_home: Option<PathBuf>,
    pub opened: RefCell<BTreeSet<PathBuf>>,
}

impl Ctx {
    pub fn session_dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn state_file(&self, name: &str) -> PathBuf {
        self.session_dir(name)
            .join(crate::session::state_file_name(name))
    }

    pub fn opened(&self, path: &Path) {
        self.opened.borrow_mut().insert(path.to_path_buf());
    }
}

// ---- the lazy index over the crate's maps ----

/// What the index was loaded with: sessions read in full, targets whose
/// every holder's aimed area was read, or everything.
#[derive(Debug, Default, Clone)]
pub struct Loaded {
    pub full: BTreeSet<String>,
    pub targets: BTreeSet<String>,
}

pub struct Index {
    maps: Maps,
    loaded: Loaded,
    asked: RefCell<Asked>,
}

impl Index {
    pub fn from_sessions_cut(
        sessions: BTreeMap<String, Vec<Entry>>,
        cutoffs: BTreeMap<String, Option<String>>,
        loaded: Loaded,
    ) -> Self {
        Self {
            maps: Maps::new(sessions, cutoffs),
            loaded,
            asked: RefCell::new(Asked::default()),
        }
    }

    /// This index with the claims to absorbed ids resolved for it.
    pub fn with_claims(
        mut self,
        claims: BTreeMap<String, crate::decisions::claims::IdClaim>,
    ) -> Self {
        self.maps.claims = claims;
        self
    }

    /// What the lookups asked for beyond what the index was loaded with.
    pub fn asked(&self) -> Asked {
        self.asked.borrow().clone()
    }
}

impl QuestionIndex for Index {
    fn maps(&self) -> &Maps {
        &self.maps
    }

    fn need_session(&self, session: &str) -> bool {
        let read = self.loaded.full.contains(session);
        if !read {
            self.asked.borrow_mut().sessions.insert(session.to_string());
        }
        read
    }

    fn need_target(&self, target: &str) -> bool {
        // An entry's own record names it, and no area is kept for an id
        // koto doesn't give a session, so there is nothing to look up.
        let read =
            !crate::decisions::entry::is_target_id(target) || self.loaded.targets.contains(target);
        if !read {
            self.asked.borrow_mut().targets.insert(target.to_string());
        }
        read
    }

    /// A lookup no key bounds. The read never answers it: once it is all
    /// that is asked, the read is missing.
    fn need_all(&self) {
        self.asked.borrow_mut().all = true;
    }

    /// Notes the session before looking, so a session the index wasn't
    /// loaded with is read and asked again.
    fn find(&self, session: &str, id: &str) -> Option<&Entry> {
        self.need_session(session);
        let entries = self.maps.sessions.get(session)?;
        entries.iter().find(|e| match e {
            Entry::Decision(b) => b.id == id,
            Entry::Unreadable { id: Some(i), .. } => i == id,
            Entry::Unreadable { id: None, .. } => false,
        })
    }
}

/// The `decisions_through` of `session`'s supersede marker, when it has
/// one that reads: an entry of the index's cutoffs.
pub fn cutoff_of(ctx: &Ctx, session: &str) -> Option<Option<String>> {
    let ctx_dir = ctx.session_dir(session).join("ctx");
    let path = ctx_dir.join(super::store::SUPERSEDED_BY_KEY);
    let marker = read_marker(&ctx.root, &ctx_dir);
    if !matches!(marker, Ok(None)) {
        ctx.opened(&path);
    }
    marker.ok().flatten().map(|m| m.decisions_through)
}

// ---- koto src/decisions/prompt.rs ----

const VERIFIED_HERE_FILE: &str = "koto-verified-here";
const HOST_ID_FILE: &str = "host-id";
const MAX_NOTE_BYTES: u64 = 1 << 20;

fn read_host_id(ctx: &Ctx, koto_home: &Path) -> Option<[u8; 32]> {
    let path = koto_home.join(HOST_ID_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !meta.is_file() || meta.permissions().mode() & 0o022 != 0 {
            return None;
        }
    }
    ctx.opened(&path);
    let bytes = read_store_file(&path, 65, ReadMode::InStore { root: koto_home }).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let bytes = hex::decode(text.trim_end_matches('\n')).ok()?;
    bytes.try_into().ok()
}

/// koto's `verified_in`: whether this host checked the prompt of answer
/// `body`, as held in session `holder`'s directory.
pub fn verified_in(ctx: &Ctx, holder: &str, body: &DecisionBody) -> bool {
    let Some(host) = ctx
        .koto_home
        .as_deref()
        .and_then(|home| read_host_id(ctx, home))
    else {
        return false;
    };
    let path = ctx.session_dir(holder).join(VERIFIED_HERE_FILE);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    ctx.opened(&path);
    let Ok(bytes) = read_store_file(&path, MAX_NOTE_BYTES, ReadMode::InStore { root: &ctx.root })
    else {
        return false;
    };
    let want = note_line(&host, holder, body);
    String::from_utf8_lossy(&bytes).lines().any(|l| l == want)
}

// ---- koto src/decisions/chain.rs and src/session/links.rs ----

const MAX_SUPERSEDE_HOPS: usize = 64;
const CONTINUES_DIR: &str = "koto/links/continues";

/// The names of `session`'s continues links, sorted. Only the names are
/// read: the rule uses no link body.
fn continues_peers(ctx: &Ctx, session: &str) -> Result<Vec<String>, ()> {
    let dir = super::store::key_path(&ctx.session_dir(session).join("ctx"), CONTINUES_DIR);
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(()),
        Ok(meta) if !meta.is_dir() => return Err(()),
        Ok(_) => {}
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".lock") || !valid_workflow_name(&name) {
            continue;
        }
        if !std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file()) {
            continue;
        }
        out.push(name);
    }
    out.sort();
    Ok(out)
}

/// koto's `session_present`: the name is a session name and its state
/// file is there.
pub fn session_present(ctx: &Ctx, name: &str) -> bool {
    valid_workflow_name(name) && ctx.state_file(name).is_file()
}

/// The session id in `name`'s header.
pub fn header_session_id(ctx: &Ctx, name: &str) -> Option<String> {
    let path = ctx.state_file(name);
    ctx.opened(&path);
    crate::engine::persistence::read_header(&path)
        .ok()
        .map(|h| h.session_id)
}

fn supersede_fence(ctx: &Ctx, session: &str) -> Option<crate::engine::persistence::SupersedeFence> {
    if !valid_workflow_name(session) {
        return None;
    }
    let path = ctx.state_file(session);
    if path.exists() {
        ctx.opened(&path);
    }
    crate::engine::persistence::read_fence(&path).ok().flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Confirmed,
    Unconfirmed,
    No,
}

fn hops_to(ctx: &Ctx, from: &str, to: &str) -> Reach {
    let mut confirmed = true;
    let mut seen = BTreeSet::from([from.to_string()]);
    let mut at = from.to_string();
    for n in 0..2 * MAX_SUPERSEDE_HOPS {
        if n >= MAX_SUPERSEDE_HOPS {
            confirmed = false;
        }
        let ctx_dir = ctx.session_dir(&at).join("ctx");
        let marker = read_marker(&ctx.root, &ctx_dir);
        if !matches!(marker, Ok(None)) {
            ctx.opened(&ctx_dir.join(super::store::SUPERSEDED_BY_KEY));
        }
        let next = match marker {
            Ok(Some(m)) => {
                let name = m.successor.name.clone();
                let holds = session_present(ctx, &name)
                    && header_session_id(ctx, &name).as_deref() == Some(m.successor.id.as_str());
                confirmed &= holds;
                name
            }
            Ok(None) | Err(_) => {
                let Some(fence) = supersede_fence(ctx, &at) else {
                    return Reach::No;
                };
                if fence.replaced {
                    return Reach::No;
                }
                confirmed = false;
                fence.by
            }
        };
        if !valid_workflow_name(&next) || !seen.insert(next.clone()) {
            return Reach::No;
        }
        if next == to {
            return if confirmed {
                Reach::Confirmed
            } else {
                Reach::Unconfirmed
            };
        }
        at = next;
    }
    Reach::No
}

/// koto's `run_predecessors`: the earlier members of `session`'s run.
pub fn run_predecessors(ctx: &Ctx, session: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut at = session.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let Ok(peers) = continues_peers(ctx, &at) else {
            break;
        };
        let Some(pred) = peers.into_iter().next() else {
            break;
        };
        if pred == session || out.contains(&pred) {
            break;
        }
        if hops_to(ctx, &pred, session) != Reach::Confirmed {
            break;
        }
        out.push(pred.clone());
        at = pred;
    }
    out
}

/// The reader's host reads for the question rules: its own run chain and
/// verified-note reads, local store only.
impl QuestionHost for Ctx {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        run_predecessors(self, session)
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        verified_in(self, holder, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer's question names its session by id. One koto doesn't give a
    /// session has no area to look for, in this store or outside it.
    #[test]
    fn a_target_that_isnt_an_id_is_never_looked_up() {
        let index = Index::from_sessions_cut(BTreeMap::new(), BTreeMap::new(), Loaded::default());
        for bad in ["..", "../../x", "/etc", "a/b", ""] {
            index.need_target(bad);
        }
        assert!(index.asked().targets.is_empty());
        index.need_target("1a304ea0-f1ad-4779-acef-105b4dface95");
        assert_eq!(index.asked().targets.len(), 1);
    }
}
