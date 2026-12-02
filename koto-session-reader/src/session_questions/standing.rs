//! A copy of the lookups koto's question rules read the store through.
//!
//! Copied from koto's `src/decisions/standing.rs` (`Index`'s maps and
//! lookups, `status`, `winner`, `race_key`, `past_cutoff`,
//! `entered_through`, `verified_in`), `src/decisions/chain.rs`
//! (`run_predecessors`, `hops_to`, `session_present`, `header_session_id`,
//! `peers`), `src/decisions/prompt.rs` (`verified_here`, `read_host_id`,
//! `seal`), `src/decisions/questions.rs` (`Runs`) and
//! `src/session/links.rs` (`supersede_fence`), local store only. Where koto
//! reads every session up front, this index holds only what it was loaded
//! with and records each lookup that needed more, so the read can load
//! that and ask again (koto's `Index::printing_local` works the same way).
//! `tests/session_questions_pin_test.rs` fails when a copied region of koto
//! changes.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::body::{valid_workflow_name, Decider, DecisionBody};
use super::store::{read_marker, Entry};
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

// ---- koto src/decisions/standing.rs ----

fn race_key(b: &DecisionBody) -> (&str, &str, &str, &str) {
    (&b.time, reverser_of(b), &b.id, &b.session.name)
}

fn reverser_of(b: &DecisionBody) -> &str {
    match entered_through(&b.decider) {
        "" => &b.session.name,
        entered => entered,
    }
}

fn entered_through(decider: &Decider) -> &str {
    match decider {
        Decider::Session { session, .. } | Decider::Check { session, .. } => &session.value,
        Decider::Person { entering, .. } => &entering.session.value,
    }
}

pub fn winner<'a>(
    reversals: impl IntoIterator<Item = &'a DecisionBody>,
) -> Option<&'a DecisionBody> {
    reversals
        .into_iter()
        .min_by(|a, b| race_key(a).cmp(&race_key(b)))
}

fn same(a: &DecisionBody, b: &DecisionBody) -> bool {
    a.session.name == b.session.name && a.id == b.id
}

fn past_cutoff(cutoffs: &BTreeMap<String, Option<String>>, body: &DecisionBody) -> bool {
    cutoffs
        .get(&body.session.name)
        .is_some_and(|through| through.as_deref().is_none_or(|t| body.id.as_str() > t))
}

/// What a lookup asked for that the index wasn't loaded with.
#[derive(Debug, Default, Clone)]
pub struct Asked {
    pub sessions: BTreeSet<String>,
    pub targets: BTreeSet<String>,
    pub all: bool,
}

impl Asked {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.targets.is_empty() && !self.all
    }
}

/// What the index was loaded with: sessions read in full, targets whose
/// every holder's aimed area was read, or everything.
#[derive(Debug, Default, Clone)]
pub struct Loaded {
    pub full: BTreeSet<String>,
    pub targets: BTreeSet<String>,
}

pub struct Index {
    sessions: BTreeMap<String, Vec<Entry>>,
    reversals: BTreeMap<(String, String), Vec<DecisionBody>>,
    answers: BTreeMap<(String, String), Vec<DecisionBody>>,
    readdresses: BTreeMap<(String, String), Vec<DecisionBody>>,
    cutoffs: BTreeMap<String, Option<String>>,
    loaded: Loaded,
    asked: RefCell<Asked>,
}

impl Index {
    pub fn from_sessions_cut(
        sessions: BTreeMap<String, Vec<Entry>>,
        cutoffs: BTreeMap<String, Option<String>>,
        loaded: Loaded,
    ) -> Self {
        let mut reversals: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        let mut answers: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        let mut readdresses: BTreeMap<(String, String), Vec<DecisionBody>> = BTreeMap::new();
        for entries in sessions.values() {
            for entry in entries {
                let Entry::Decision(b) = entry else { continue };
                if past_cutoff(&cutoffs, b) {
                    continue;
                }
                let Some(t) = &b.target else { continue };
                let into = match b.kind.as_str() {
                    "reverse" => &mut reversals,
                    "answer" => &mut answers,
                    "readdress" if b.outcome == "passed" => &mut readdresses,
                    _ => continue,
                };
                into.entry((t.id.clone(), t.decision.clone()))
                    .or_default()
                    .push((**b).clone());
            }
        }
        Self {
            sessions,
            reversals,
            answers,
            readdresses,
            cutoffs,
            loaded,
            asked: RefCell::new(Asked::default()),
        }
    }

    /// What the lookups asked for beyond what the index was loaded with.
    pub fn asked(&self) -> Asked {
        self.asked.borrow().clone()
    }

    fn need_session(&self, session: &str) {
        if !self.loaded.full.contains(session) {
            self.asked.borrow_mut().sessions.insert(session.to_string());
        }
    }

    fn need_target(&self, target: &str) {
        if !self.loaded.targets.contains(target) {
            self.asked.borrow_mut().targets.insert(target.to_string());
        }
    }

    /// A lookup no key bounds. The read never answers it: once it is all
    /// that is asked, the read is missing.
    fn need_all(&self) {
        self.asked.borrow_mut().all = true;
    }

    pub fn after_fence(&self, body: &DecisionBody) -> bool {
        past_cutoff(&self.cutoffs, body)
    }

    pub fn find(&self, session: &str, id: &str) -> Option<&Entry> {
        self.need_session(session);
        let entries = self.sessions.get(session)?;
        entries.iter().find(|e| match e {
            Entry::Decision(b) => b.id == id,
            Entry::Unreadable { id: Some(i), .. } => i == id,
            Entry::Unreadable { id: None, .. } => false,
        })
    }

    pub fn reversals_of(&self, session_id: &str, id: &str) -> &[DecisionBody] {
        self.need_target(session_id);
        self.reversals
            .get(&(session_id.to_string(), id.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn answers_of(&self, session_id: &str, id: &str) -> Vec<&DecisionBody> {
        self.need_target(session_id);
        let mut out: Vec<&DecisionBody> = self
            .answers
            .get(&(session_id.to_string(), id.to_string()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
        });
        out
    }

    pub fn holders(&self, body: &DecisionBody) -> Vec<&str> {
        match &body.target {
            Some(t) if matches!(body.kind.as_str(), "reverse" | "answer" | "readdress") => {
                self.need_target(&t.id)
            }
            _ => self.need_all(),
        }
        self.sessions
            .iter()
            .filter(|(_, entries)| {
                entries.iter().any(|e| {
                    matches!(e, Entry::Decision(b)
                        if b.session.id == body.session.id && b.id == body.id)
                })
            })
            .map(|(name, _)| name.as_str())
            .collect()
    }

    pub fn readdresses_of(&self, session_id: &str, id: &str) -> Vec<&DecisionBody> {
        self.need_target(session_id);
        let mut out: Vec<&DecisionBody> = self
            .readdresses
            .get(&(session_id.to_string(), id.to_string()))
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
        });
        out
    }

    pub fn session_entries(&self, session: &str) -> Option<&Vec<Entry>> {
        self.need_session(session);
        self.sessions.get(session)
    }

    pub fn sessions(&self) -> &BTreeMap<String, Vec<Entry>> {
        self.need_all();
        &self.sessions
    }

    pub fn winner_of(&self, session_id: &str, id: &str) -> Option<&DecisionBody> {
        winner(self.reversals_of(session_id, id))
    }

    pub fn status(&self, body: &DecisionBody) -> &'static str {
        if self.after_fence(body) {
            return "refused";
        }
        match body.kind.as_str() {
            "refused" => "refused",
            "reverse" => {
                let won = body
                    .target
                    .as_ref()
                    .and_then(|t| self.winner_of(&t.id, &t.decision))
                    .is_none_or(|w| same(w, body));
                if won {
                    "in-effect"
                } else {
                    "refused"
                }
            }
            _ if self.winner_of(&body.session.id, &body.id).is_some() => "reversed",
            _ => "in-effect",
        }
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

fn seal(host: &[u8; 32], holder: &str, body: &DecisionBody) -> String {
    use sha2::{Digest, Sha256};
    let stored = Sha256::digest(serde_json::to_vec(body).unwrap_or_default());
    let mut h = Sha256::new();
    h.update(host);
    h.update([0]);
    h.update(holder.as_bytes());
    h.update([0]);
    h.update(stored);
    hex::encode(h.finalize())
}

fn note_line(host: &[u8; 32], holder: &str, body: &DecisionBody) -> String {
    format!(
        "{} {} {}",
        body.session.id,
        body.id,
        seal(host, holder, body)
    )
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

// ---- koto src/decisions/questions.rs ----

/// The names each session stands for, looked up once per session.
pub struct Runs<'a> {
    ctx: &'a Ctx,
    cache: RefCell<BTreeMap<String, Vec<String>>>,
}

impl<'a> Runs<'a> {
    pub fn new(ctx: &'a Ctx) -> Self {
        Runs {
            ctx,
            cache: RefCell::new(BTreeMap::new()),
        }
    }

    pub fn backend(&self) -> &'a Ctx {
        self.ctx
    }

    pub fn stands_for(&self, name: &str) -> Vec<String> {
        if let Some(hit) = self.cache.borrow().get(name) {
            return hit.clone();
        }
        let mut out = vec![name.to_string()];
        out.extend(run_predecessors(self.ctx, name));
        self.cache
            .borrow_mut()
            .insert(name.to_string(), out.clone());
        out
    }
}
