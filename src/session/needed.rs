//! `koto session needed <PATH>`: whether a workflow session still needs a
//! directory, for a workspace manager deciding whether it may remove it.
//!
//! A path is needed while a workflow session anchored at or under it (its
//! header's `execution_dir`, compared by whole path components after
//! resolving symlinks) is running and no later member of its lineage is
//! anchored outside it. The lineage is the continues relation
//! (`koto/links/continues/<pred>`): the sessions continuing a session, the
//! sessions continuing those, and so on. A later member anchored outside the
//! path releases it whatever that member's own standing, so a run taken over
//! elsewhere, or one that finished elsewhere, stops holding its old
//! directory. A later member with no recorded anchor releases nothing.
//! Terminal and cancelled sessions don't need a path, and a session anchored
//! above the path doesn't count.
//!
//! A session whose log is missing a piece needs the path wherever it stands,
//! until `koto next` on it has shown the piece
//! ([`crate::session::lost_piece`]): the write that is gone may be one
//! somebody counts on. A replaced or superseded session doesn't, since its
//! successor carries the mark or the command that opened a successor
//! starting afresh has shown it. Neither does one the bucket says was
//! imported into another workspace, since `koto next` refuses it here.
//!
//! Anything that can't be judged keeps the path: a session under it whose
//! log or template can't be read, and a running one whose continues
//! relation can't be read, are needed and named as unreadable. A session
//! whose header can't be read, its directory unreadable among the reasons,
//! may be anchored anywhere, so the answer is undecided unless another
//! session already needs the path.
//!
//! The caller can say the path's owner has ended (`--owner-ended`, which a
//! workspace manager passes once it has read every session mapped to the
//! path as gone). Then a running session that is readable and whose lineage
//! was fully read, here and in the bucket, no longer needs the path: nobody
//! will drive it from there again. Every case above that can't be judged
//! keeps the path exactly as it does without the flag. The session itself
//! is left as it is.
//!
//! An imported copy is a later member too: a local copy whose
//! `koto/imported-from` names the session, which the hierarchy [`Graph`]
//! counts as having taken the session over. Under the cloud backend, a
//! running session the local lineage doesn't release is also looked up in
//! the bucket ([`bucket`]): successors this host never pulled, recorded by
//! the back-references they keep beside it, and a copy an import into
//! another workspace left a migration marker naming. What the bucket can't
//! answer keeps the path, named as unchecked.
//!
//! The answer comes from the path index when it can ([`path_index`]): a
//! session the index vouches for (its state log still matches the newest
//! witness) and whose anchor isn't under the path isn't read, and its
//! lineage reaches the answer through the index's `continues` and `import`
//! rows. Every session the index can't vouch for is read as below. A missing,
//! damaged or unknown index, or a store on a filesystem whose ctime isn't
//! trusted, sends the call to the exact scan of every session, with one
//! notice on stderr; the answer is the same either way.
//!
//! By either route, the decision records of every session in the store that
//! holds any are read: a question waiting on a session under the path can
//! sit in a session anywhere, and so can the record that passed it on.
//!
//! Under the cloud backend a child's question or need is copied to the
//! session responsible for it in the bucket alone, so the local item rule
//! ([`items`]) can't see it. When nothing else keeps the path, the copies
//! those sessions hold in the bucket are read too ([`copies`]), and an open
//! one keeps the path as it does under the local backend. That holds also when
//! a session's header, or something an item rests on, can't be read here or is
//! missing: an open copy in the bucket is certain, so it answers before that
//! does, and without one the answer stays undecided for what is here. All
//! the bucket reads of one call share one time limit ([`BUCKET_LIMIT`]);
//! what it cuts off counts as unchecked.
//!
//! A session superseded by `koto init --supersede` keeps the path until
//! its successor holds the completion marker of its start-copy
//! ([`start_copy`]): until then its decision copies may be nowhere else.
//!
//! The local read goes through the same two reads the rest of koto uses:
//! [`inventory::inspect`] for each session's standing, as
//! `koto session list --execution-dir` reads it, and the hierarchy
//! [`Graph`]'s resolved continues links for the lineage. The bucket is only
//! listed and read. Nothing here writes, and nothing pulls, spools or
//! restores a session.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::engine::types::SessionKind;
use crate::session::continues_bucket::{is_workspace_prefix, BucketReads, Listed, Pointer};
use crate::session::fleet::FleetBucket;
use crate::session::hierarchy::{Graph, UncheckedError};
use crate::session::inventory::{self, under_dir, SessionStatus, TemplateCache};
use crate::session::path_index;
use crate::session::state_file_name;

mod asks;
mod bucket;
mod copies;
pub mod items;
mod start_copy;

pub use asks::Limit;

/// The longest line the verb prints, in bytes.
pub const MAX_LINE_BYTES: usize = 200;

/// The longest header line read, as the hierarchy scan bounds it.
const MAX_HEADER_BYTES: u64 = 256 * 1024;

/// The most bucket walks one call has in flight. A constant, not a setting:
/// a configurable bound would let a configuration flood the bucket.
const MAX_CONCURRENT_WALKS: usize = 8;

/// How long one call waits for the bucket in all. niwa stops waiting for a
/// koto command after 10 s, and runs `koto session ensure` first, which
/// takes up to 5 ([`crate::session::ensure::RUN_DEADLINE`]); this leaves a
/// second and a half for the local reads.
pub const BUCKET_LIMIT: Duration = Duration::from_millis(3500);

/// The verb's answer, and the one line it prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// No session needs the path: exit 0.
    NotNeeded,
    /// A session needs the path: exit 1, with the line naming it.
    Needed(String),
    /// The path couldn't be judged: exit 2, with the line saying why.
    Undecided(String),
}

impl Answer {
    /// The exit code the verb returns.
    pub fn exit_code(&self) -> i32 {
        match self {
            Answer::NotNeeded => 0,
            Answer::Needed(_) => 1,
            Answer::Undecided(_) => 2,
        }
    }

    /// The line the verb prints, at most [`MAX_LINE_BYTES`] bytes.
    pub fn line(&self) -> String {
        let line = match self {
            Answer::NotNeeded => "not needed",
            Answer::Needed(line) | Answer::Undecided(line) => line.as_str(),
        };
        truncate(line, MAX_LINE_BYTES)
    }
}

/// The bucket as the verb reads it: the walks' reads, and the fleet reads
/// the copies rule makes. Owned and shared, since a read still waiting when
/// the time limit passes is left behind on its own thread.
pub trait PathReads: BucketReads + FleetBucket + Send + Sync {}

impl<T: BucketReads + FleetBucket + Send + Sync> PathReads for T {}

/// What the verb may ask the bucket.
pub enum Bucket {
    /// The local backend: there is no bucket.
    None,
    /// The cloud backend, whose bucket can't be read: every running session
    /// it would be asked about stays needed, and a path only the bucket
    /// could release is undecided.
    Unavailable,
    /// The cloud backend's bucket, which is only listed and read, until the
    /// limit.
    Reads(Arc<dyn PathReads>, Limit),
}

/// Why a session needs the path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    Running,
    Unreadable,
    /// Running, and the continues relation `holder` holds about it can't be
    /// read, so whether it was continued elsewhere is unknown.
    RelationUnreadable(String),
    /// Running, and the bucket couldn't be asked about its later members,
    /// or couldn't answer.
    BucketUnchecked,
    /// Its log is missing a piece no `koto next` has shown.
    PieceMissing,
}

impl Why {
    /// What the line says about session `name`.
    fn text(&self, name: &str) -> String {
        match self {
            Why::Running => format!("has an unfinished run; release it with koto cancel {name}"),
            Why::Unreadable => "is unreadable".to_string(),
            Why::RelationUnreadable(holder) => format!(
                "has an unfinished run, and its continues relation from {holder} is unreadable"
            ),
            Why::BucketUnchecked => {
                "has an unfinished run, and its successors in the bucket can't be checked"
                    .to_string()
            }
            Why::PieceMissing => {
                format!("has a log that is missing a piece; koto next {name} shows where")
            }
        }
    }
}

/// What a session's header says about its execution anchor.
type Anchor = Result<Option<PathBuf>, String>;

/// Judge `path` against the local sessions directory `base`, and, under the
/// cloud backend, `bucket`. With `owner_ended`, a running session that is
/// readable and whose lineage was fully read doesn't need the path; every
/// case that can't be judged answers as it does without it.
pub fn needed(base: &Path, path: &Path, bucket: &Bucket, owner_ended: bool) -> Answer {
    needed_noted(base, path, bucket, owner_ended).0
}

/// [`needed`], and the one line the caller should print on stderr when the
/// call had to answer from the exact scan because the path index couldn't be
/// trusted. The answer is the same either way.
pub fn needed_noted(
    base: &Path,
    path: &Path,
    bucket: &Bucket,
    owner_ended: bool,
) -> (Answer, Option<String>) {
    let target = match fs::canonicalize(path) {
        Ok(p) => p,
        Err(e) => {
            return (
                Answer::Undecided(format!("can't decide: the path can't be resolved: {e}")),
                None,
            )
        }
    };
    // Anchors read for the index route are real header reads, so they stay
    // valid if the call falls back to the full scan.
    let mut anchors: BTreeMap<String, Anchor> = BTreeMap::new();
    let mut waits: Vec<path_index::Wait> = Vec::new();
    let (graph, notice) = match indexed_graph(base, &target, &mut anchors) {
        Ok((graph, rows)) => {
            waits = rows;
            (graph, None)
        }
        Err(why) => {
            let notice = format!(
                "koto: the path index can't be used ({why}), so this answer comes from a full \
                 scan of the sessions directory, which is slower; \
                 `koto session path-index rebuild` builds it"
            );
            match Graph::scan(base) {
                Ok(graph) => (graph, Some(notice)),
                Err(e) => {
                    return (
                        Answer::Undecided(format!(
                            "can't decide: the sessions directory can't be listed: {e:#}"
                        )),
                        Some(notice),
                    )
                }
            }
        }
    };
    (
        judge(&graph, anchors, &waits, base, &target, bucket, owner_ended),
        notice,
    )
}

/// The graph over the sessions the path index can't rule out for `target`,
/// and the sessions their lineage reaches, with each candidate's real
/// anchor already read into `anchors`. `Err` is why the index can't answer:
/// a candidate whose header can't be read sends the call to the exact scan,
/// whose line counts every such session.
fn indexed_graph(
    base: &Path,
    target: &Path,
    anchors: &mut BTreeMap<String, Anchor>,
) -> Result<(Graph, Vec<path_index::Wait>), String> {
    let found = path_index::candidates(base, target)?;
    anchors.extend(read_anchors(base, &found.candidates)?);
    Ok((Graph::scan_names(base, found.closure), found.waits))
}

/// The real anchor of each of `names`, read from its header. `Err` names the
/// first session whose header can't be read, in the words of the notice. The
/// one check `needed` makes of every candidate and `koto session path-index
/// status` makes of every session the index can't vouch for.
pub(crate) fn read_anchors(
    base: &Path,
    names: &[String],
) -> Result<BTreeMap<String, Anchor>, String> {
    let mut out = BTreeMap::new();
    for name in names {
        let anchor = read_anchor(base, name);
        if anchor.is_err() {
            return Err(path_index::unread_cause(base, name));
        }
        out.insert(name.clone(), anchor);
    }
    Ok(out)
}

/// Judge `target` over `graph`, whose sessions are every one that could
/// need it.
fn judge(
    graph: &Graph,
    mut anchors: BTreeMap<String, Anchor>,
    waits: &[path_index::Wait],
    base: &Path,
    target: &Path,
    bucket: &Bucket,
    owner_ended: bool,
) -> Answer {
    let mut cache = TemplateCache::new();
    let mut undecided: Vec<String> = Vec::new();
    // One record per session that needs the path, in name order.
    let mut slots: Vec<Slot> = Vec::new();

    // Sorted, so the line names the session whose name sorts first.
    let mut names: Vec<String> = graph.names().map(str::to_string).collect();
    names.sort();

    // Every session anchored under the path, whatever its kind or status,
    // is read for items. A header that can't be read is undecided below.
    let under: Vec<String> = names
        .iter()
        .filter(|n| matches!(anchor_of(&mut anchors, base, n), Ok(Some(dir)) if under_dir(&dir, target)))
        .cloned()
        .collect();
    let backend = crate::session::Backend::Local(
        crate::session::local::LocalBackend::with_base_dir(base.to_path_buf()),
    );
    let (items, responsibles) = items::judge_items(&backend, &under, waits, &mut |s| {
        items::responsible_name(&backend, s)
    });

    for name in &names {
        if graph
            .facts(name)
            .is_some_and(|f| f.kind != SessionKind::Ordinary)
        {
            continue;
        }
        let anchor = anchor_of(&mut anchors, base, name);
        let dir = match anchor {
            Ok(Some(dir)) => dir,
            Ok(None) => continue,
            Err(_) => {
                undecided.push(name.clone());
                continue;
            }
        };
        if !under_dir(&dir, target) {
            continue;
        }
        let inspected = inventory::inspect(base, name, &mut cache);
        let why = match inspected.status {
            // `koto next` refuses a session that was imported away, so
            // nothing here can show the piece: only the bucket's migration
            // marker frees the path.
            _ if inspected.missing_piece => Why::PieceMissing,
            SessionStatus::Terminal | SessionStatus::Cancelled | SessionStatus::Replaced => {
                continue
            }
            SessionStatus::Unreadable => {
                slots.push(Slot::Needs(name.clone(), Why::Unreadable));
                continue;
            }
            SessionStatus::Running => {
                let Some(why) = held(graph, &mut anchors, base, name, target) else {
                    continue;
                };
                why
            }
        };
        slots.push(match bucket {
            Bucket::None => Slot::Judged(name.clone(), bucket::Found::Kept, why),
            Bucket::Unavailable => Slot::Judged(name.clone(), bucket::Found::Unchecked, why),
            Bucket::Reads(..) => match read_prefix(base, name) {
                Some(prefix) => Slot::Walk {
                    name: name.clone(),
                    prefix,
                    id: graph
                        .facts(name)
                        .and_then(|f| f.session_id.as_deref())
                        .map(str::to_string),
                    why,
                },
                // Where the bucket keeps it is unknown.
                None => Slot::Judged(name.clone(), bucket::Found::Unchecked, why),
            },
        });
    }

    let walked = match bucket {
        Bucket::Reads(reads, limit) => run_walks(reads, *limit, &slots, target),
        _ => Vec::new(),
    };

    // Fold in the original order, so the line names the first-sorted session
    // however the walks finished.
    let mut needing: Vec<(String, Why)> = Vec::new();
    let mut walked = walked.into_iter();
    // Sessions whose whole prefix a walk listed and found no copy in.
    let mut no_copies: BTreeSet<String> = BTreeSet::new();
    for slot in slots {
        let (name, found, why) = match slot {
            Slot::Needs(name, why) => {
                needing.push((name, why));
                continue;
            }
            Slot::Judged(name, found, why) => (name, found, why),
            Slot::Walk { name, why, .. } => {
                let walked = walked.next().unwrap_or(bucket::Walked::UNCHECKED);
                if walked.no_copies {
                    no_copies.insert(name.clone());
                }
                (name, walked.found, why)
            }
        };
        match (found, why) {
            (bucket::Found::Released, _) => {}
            (bucket::Found::Unchecked, Why::Running) => needing.push((name, Why::BucketUnchecked)),
            // Readable, its lineage fully read, and nobody left to drive it
            // from here.
            (bucket::Found::Kept, Why::Running) if owner_ended => {}
            (_, why) => needing.push((name, why)),
        }
    }

    // An undecided item comes first, whatever `--owner-ended` says: the
    // line names who can act on it.
    if let Some(first) = items.kept.first() {
        let responsible = responsibles
            .get(&first.session)
            .cloned()
            .unwrap_or(Ok(None));
        return Answer::Needed(items::kept_line(&items.kept, &responsible));
    }

    // The count comes before the names, so a cut at
    // MAX_LINE_BYTES never drops it.
    if let Some((first, why)) = needing.first() {
        return Answer::Needed(format!(
            "needed{}: session {first} {}",
            count_note(needing.len()),
            why.text(first)
        ));
    }
    // A superseded session keeps its path until its successor holds its
    // decision copies: until then they may be nowhere else. A kept one
    // answers before anything undecided does, as every keeper above does.
    let handover = start_copy::look(base, &under, bucket);
    if let Some(answer @ Answer::Needed(_)) = handover.answer {
        return answer;
    }
    let undecided_here = if let Some(first) = undecided.first() {
        Some(format!(
            "can't decide{}: session {first}'s {} can't be read, so where it is anchored is \
             unknown",
            count_note(undecided.len()),
            path_index::unread_part(base, first)
        ))
    } else {
        items.unread.map(|why| {
            let count = if items.unread_count > 1 {
                format!(" ({} reads)", items.unread_count)
            } else {
                String::new()
            };
            format!("can't decide{count}: {why}")
        })
    };
    if let Some(line) = undecided_here {
        // An open or uncarried copy in the bucket keeps the path whatever
        // can't be told here. Nothing else the bucket says, or fails to,
        // changes the line.
        return match copies::look(base, &under, &no_copies, bucket) {
            Some(answer @ Answer::Needed(_)) => answer,
            _ => Answer::Undecided(line),
        };
    }
    if let Some(answer) = handover.answer {
        return answer;
    }
    // A session whose copy here shows no fence, and whose owed record the
    // bucket couldn't be asked about, is undecided only once the open
    // copies keep nothing and leave nothing undecided themselves.
    copies::look(base, &under, &no_copies, bucket)
        .or(handover.unchecked)
        .unwrap_or(Answer::NotNeeded)
}

/// One session under the path, in the order the line names them.
enum Slot {
    /// Needs the path with nothing to ask the bucket.
    Needs(String, Why),
    /// Held, by a run or by a log missing a piece, with the bucket's answer
    /// already known.
    Judged(String, bucket::Found, Why),
    /// Held in the same way, its bucket walk still to run.
    Walk {
        name: String,
        prefix: String,
        id: Option<String>,
        why: Why,
    },
}

/// A bucket read by a walk, each failed request asked once more
/// ([`asks::twice`]).
struct Retried<'a>(&'a dyn PathReads);

impl BucketReads for Retried<'_> {
    fn list(&self, prefix: &str) -> Result<Listed, UncheckedError> {
        asks::twice(|| self.0.list(prefix), Result::is_err)
    }

    fn get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, UncheckedError> {
        asks::twice(|| self.0.get(key, max), Result::is_err)
    }

    fn cached_template(&self, hash: &str) -> Option<Vec<u8>> {
        self.0.cached_template(hash)
    }

    fn marker_target(
        &self,
        prefix: &str,
        name: &str,
    ) -> (Result<Option<Pointer>, UncheckedError>, usize) {
        asks::twice(|| self.0.marker_target(prefix, name), |(r, _)| r.is_err())
    }
}

/// Run the walks `slots` hold, at most [`MAX_CONCURRENT_WALKS`] at once, and
/// return their answers in slot order. A walk that panics, that no thread
/// could be started for, or that hasn't ended when `limit` passes is
/// [`bucket::Found::Unchecked`], which keeps the path as a read that failed
/// does.
fn run_walks(
    reads: &Arc<dyn PathReads>,
    limit: Limit,
    slots: &[Slot],
    target: &Path,
) -> Vec<bucket::Walked> {
    type Pending = (String, String, Option<String>, bool);
    let pending: Vec<Pending> = slots
        .iter()
        .filter_map(|slot| match slot {
            Slot::Walk {
                name,
                prefix,
                id,
                why,
            } => {
                let imports_only = matches!(why, Why::PieceMissing);
                Some((name.clone(), prefix.clone(), id.clone(), imports_only))
            }
            _ => None,
        })
        .collect();
    let reads = Arc::clone(reads);
    let target = target.to_path_buf();
    asks::run(
        pending,
        MAX_CONCURRENT_WALKS,
        limit,
        move |(name, prefix, id, imports_only): &Pending| {
            bucket::walk(
                &Retried(reads.as_ref()),
                prefix,
                name,
                id.as_deref(),
                &target,
                *imports_only,
            )
        },
    )
    .into_iter()
    .map(|walked| walked.unwrap_or(bucket::Walked::UNCHECKED))
    .collect()
}

/// Whether running session `name`, anchored under `target`, still holds it
/// as far as the local store tells: `None` when a later member of its
/// lineage is anchored outside `target`, otherwise why it holds. The walk
/// follows every continues link that resolved to a session, and every local
/// copy an import moved a member to, breadth first, and never revisits a
/// session, so a cycle ends it.
fn held(
    graph: &Graph,
    anchors: &mut BTreeMap<String, Anchor>,
    base: &Path,
    name: &str,
    target: &Path,
) -> Option<Why> {
    let mut seen: BTreeSet<String> = BTreeSet::from([name.to_string()]);
    let mut queue: VecDeque<String> = VecDeque::from([name.to_string()]);
    let mut unreadable: Option<String> = None;
    while let Some(current) = queue.pop_front() {
        let resolved: BTreeSet<String> = graph
            .directed()
            .iter()
            .filter(|d| d.target == current && d.holder != current)
            .map(|d| d.holder.clone())
            .collect();
        let later: BTreeSet<String> = resolved
            .iter()
            .cloned()
            .chain(graph.copies_of(&current).iter().cloned())
            .collect();
        if unreadable.is_none() {
            unreadable = graph
                .successors_of(&current)
                .into_iter()
                .find(|holder| !resolved.contains(holder));
        }
        for holder in later {
            if !seen.insert(holder.clone()) {
                continue;
            }
            // Only an anchor read and found outside releases: a member with
            // no anchor recorded, or whose header can't be read, may be
            // anchored anywhere, so it releases nothing.
            if let Ok(Some(dir)) = anchor_of(anchors, base, &holder) {
                if !under_dir(&dir, target) {
                    return None;
                }
            }
            queue.push_back(holder);
        }
    }
    Some(match unreadable {
        Some(holder) => Why::RelationUnreadable(holder),
        None => Why::Running,
    })
}

/// Session `name`'s recorded anchor, read once per call.
fn anchor_of(anchors: &mut BTreeMap<String, Anchor>, base: &Path, name: &str) -> Anchor {
    anchors
        .entry(name.to_string())
        .or_insert_with(|| read_anchor(base, name))
        .clone()
}

/// Read the `execution_dir` from the first line of session `name`'s state
/// file. Only the header is read, so a log that doesn't parse past it still
/// says where the session is anchored. `Ok(None)` is a header with no
/// anchor recorded (a session from before anchoring, never ticked since).
fn read_anchor(base: &Path, name: &str) -> Anchor {
    let header = read_header(base, name)?;
    match header.get("execution_dir") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(dir)) => Ok(Some(PathBuf::from(dir))),
        Some(_) => Err("its execution_dir isn't a path".to_string()),
    }
}

/// The bucket prefix session `name`'s header records it was created under
/// (`origin.store.prefix`), when it records a well-formed one.
fn read_prefix(base: &Path, name: &str) -> Option<String> {
    read_header(base, name)
        .ok()?
        .pointer("/origin/store/prefix")?
        .as_str()
        .filter(|p| is_workspace_prefix(p))
        .map(str::to_string)
}

/// The first line of session `name`'s state file, parsed.
pub(crate) fn read_header(base: &Path, name: &str) -> Result<serde_json::Value, String> {
    let dir = base.join(name);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return Err("its session directory is a symlink or not a directory".to_string()),
    }
    let path = dir.join(state_file_name(name));
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_file() => {}
        _ => return Err("its state file is a symlink or not a regular file".to_string()),
    }
    let file = fs::File::open(&path).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(file.take(MAX_HEADER_BYTES))
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| e.to_string())
}

/// ` (N sessions)` for a list of `count` sessions, empty for one.
fn count_note(count: usize) -> String {
    if count > 1 {
        format!(" ({count} sessions)")
    } else {
        String::new()
    }
}

/// `line` cut to at most `max` bytes on a character boundary.
fn truncate(line: &str, max: usize) -> String {
    if line.len() <= max {
        return line.to_string();
    }
    let mut end = max;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_line_is_cut_on_a_character_boundary() {
        let line = format!("{}é", "a".repeat(MAX_LINE_BYTES - 1));
        let cut = Answer::Needed(line).line();
        assert_eq!(cut.len(), MAX_LINE_BYTES - 1);
        assert!(cut.chars().all(|c| c == 'a'));
    }

    #[test]
    fn exit_codes_follow_the_answer() {
        assert_eq!(Answer::NotNeeded.exit_code(), 0);
        assert_eq!(Answer::Needed(String::new()).exit_code(), 1);
        assert_eq!(Answer::Undecided(String::new()).exit_code(), 2);
    }

    #[test]
    fn a_missing_path_is_undecided() {
        let tmp = tempfile::TempDir::new().unwrap();
        let answer = needed(
            tmp.path(),
            &tmp.path().join("no-such-dir"),
            &Bucket::None,
            false,
        );
        assert_eq!(answer.exit_code(), 2);
    }

    #[test]
    fn an_empty_store_needs_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions = tmp.path().join("sessions");
        assert_eq!(
            needed(&sessions, tmp.path(), &Bucket::None, false),
            Answer::NotNeeded
        );
    }

    #[test]
    fn a_header_is_read_even_when_the_log_after_it_is_garbage() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("s1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(state_file_name("s1")),
            "{\"workflow\":\"s1\",\"execution_dir\":\"/x/y\"}\nnot json\n",
        )
        .unwrap();
        assert_eq!(
            read_anchor(tmp.path(), "s1"),
            Ok(Some(PathBuf::from("/x/y")))
        );
        fs::write(dir.join(state_file_name("s1")), "{\"workflow\":\"s1\"}\n").unwrap();
        assert_eq!(read_anchor(tmp.path(), "s1"), Ok(None));
        fs::write(dir.join(state_file_name("s1")), "garbage\n").unwrap();
        assert!(read_anchor(tmp.path(), "s1").is_err());
    }

    mod walks {
        use super::*;
        use serde_json::json;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        const PREFIX: &str = "aaaaaaaaaaaaaaaa";
        const TEMPLATE: &str = "---\nname: scope\nversion: \"1.0\"\ninitial_state: work\n\
            states:\n  work:\n    accepts:\n      status:\n        type: string\n        \
            required: true\n    transitions:\n      - target: done\n        when:\n          \
            status: done\n  done:\n    terminal: true\n---\n\n## work\n\nWork.\n\n## done\n\nDone.\n";

        /// A store of running sessions anchored under one path, each
        /// created under the same bucket prefix.
        struct Store {
            _tmp: tempfile::TempDir,
            base: PathBuf,
            path: PathBuf,
        }

        fn store(names: &[String]) -> Store {
            let tmp = tempfile::TempDir::new().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            let base = root.join("sessions");
            let path = root.join("work");
            fs::create_dir_all(&path).unwrap();
            let tdir = root.join("templates");
            fs::create_dir_all(&tdir).unwrap();
            let src = tdir.join("scope.md");
            fs::write(&src, TEMPLATE).unwrap();
            let (compiled, _) = crate::cache::compile_cached_into(&src, &tdir, true).unwrap();
            let now = crate::engine::types::iso8601_at(std::time::SystemTime::now());
            for name in names {
                let dir = base.join(name);
                fs::create_dir_all(&dir).unwrap();
                // The session's own copy: the template is in no cache of koto's.
                fs::copy(&compiled, dir.join(compiled.file_name().unwrap())).unwrap();
                let header = json!({
                    "schema_version": 1,
                    "workflow": name,
                    "template_hash": "abc",
                    "created_at": now,
                    "session_id": format!("id-{name}"),
                    "execution_dir": path,
                    "origin": {
                        "anchor": path,
                        "store": {"kind": "cloud", "base": "/s", "bucket": "b", "prefix": PREFIX},
                    },
                });
                let events = [
                    (
                        "workflow_initialized",
                        json!({"template_path": compiled, "variables": {}}),
                    ),
                    (
                        "transitioned",
                        json!({"from": null, "to": "work", "condition_type": "auto"}),
                    ),
                ];
                let mut text = format!("{header}\n");
                for (i, (kind, payload)) in events.iter().enumerate() {
                    let event = json!({
                        "seq": i + 1,
                        "timestamp": now,
                        "type": kind,
                        "payload": payload,
                    });
                    text.push_str(&format!("{event}\n"));
                }
                fs::write(dir.join(state_file_name(name)), text).unwrap();
            }
            Store {
                _tmp: tmp,
                base,
                path,
            }
        }

        fn names(count: usize) -> Vec<String> {
            (0..count).map(|i| format!("s{i:02}")).collect()
        }

        /// A bucket whose listings take a set time per session, and that
        /// counts the reads in flight and in total.
        #[derive(Default)]
        struct Slow {
            delay: Duration,
            /// Per-session delay, replacing `delay`.
            delays: BTreeMap<String, Duration>,
            /// Sessions whose listing panics.
            panics: Vec<String>,
            in_flight: AtomicUsize,
            peak: AtomicUsize,
            total: AtomicUsize,
        }

        impl BucketReads for Slow {
            fn list(&self, prefix: &str) -> Result<Listed, UncheckedError> {
                self.total.fetch_add(1, Ordering::SeqCst);
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(now, Ordering::SeqCst);
                let delay = self
                    .delays
                    .iter()
                    .find(|(name, _)| prefix.contains(&format!("/{name}/")))
                    .map_or(self.delay, |(_, d)| *d);
                std::thread::sleep(delay);
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                if self
                    .panics
                    .iter()
                    .any(|n| prefix.contains(&format!("/{n}/")))
                {
                    panic!("a reader that panics");
                }
                Ok(Listed {
                    objects: Vec::new(),
                    requests: 1,
                })
            }

            fn get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, UncheckedError> {
                Ok(None)
            }

            fn cached_template(&self, _hash: &str) -> Option<Vec<u8>> {
                None
            }
        }

        /// The copies step's reads: an empty bucket.
        impl FleetBucket for Slow {
            fn fleet_list(
                &self,
                _prefix: &str,
            ) -> Result<Vec<crate::session::fleet::Listed>, String> {
                Ok(Vec::new())
            }

            fn fleet_get(&self, _key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
                Ok(None)
            }

            fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
                unreachable!("needed writes nothing")
            }
        }

        fn judged(store: &Store, reader: &Arc<Slow>, within: Duration, ended: bool) -> Answer {
            let reads: Arc<dyn PathReads> = reader.clone();
            let bucket = Bucket::Reads(reads, Limit::from_now(within));
            needed(&store.base, &store.path, &bucket, ended)
        }

        /// Longer than any of these tests takes.
        const LONG: Duration = Duration::from_secs(60);

        #[test]
        fn a_walk_that_never_ends_keeps_the_path_once_the_limit_passes() {
            let store = store(&names(3));
            let reader = Arc::new(Slow {
                delays: BTreeMap::from([("s01".to_string(), LONG)]),
                ..Slow::default()
            });
            let started = Instant::now();
            let answer = judged(&store, &reader, Duration::from_secs(2), true);
            assert!(started.elapsed() < LONG / 2, "{:?}", started.elapsed());
            let Answer::Needed(line) = &answer else {
                panic!("{answer:?}");
            };
            assert!(line.starts_with("needed: session s01 "), "{line}");
            assert!(line.ends_with("in the bucket can't be checked"), "{line}");
        }

        #[test]
        fn sixteen_walks_overlap_eight_at_a_time() {
            let store = store(&names(16));
            let reader = Arc::new(Slow {
                delay: Duration::from_millis(100),
                ..Slow::default()
            });
            let started = Instant::now();
            let answer = judged(&store, &reader, LONG, false);
            let took = started.elapsed();
            assert_eq!(answer.exit_code(), 1, "{answer:?}");
            // Sixteen walks of 100 ms take 1.6 s one after another; overlap
            // eight at a time must come in under that.
            assert!(took < Duration::from_millis(1600), "took {took:?}");
            assert_eq!(reader.peak.load(Ordering::SeqCst), MAX_CONCURRENT_WALKS);
            assert_eq!(reader.total.load(Ordering::SeqCst), 16);
        }

        #[test]
        fn the_line_names_the_first_sorted_session_though_its_walk_ends_last() {
            let store = store(&names(4));
            let reader = Arc::new(Slow {
                delays: BTreeMap::from([("s00".to_string(), Duration::from_millis(200))]),
                ..Slow::default()
            });
            let answer = judged(&store, &reader, LONG, false);
            let Answer::Needed(line) = &answer else {
                panic!("{answer:?}");
            };
            assert!(
                line.starts_with("needed (4 sessions): session s00 "),
                "{line}"
            );
            assert_eq!(answer.exit_code(), 1);
            assert_eq!(reader.total.load(Ordering::SeqCst), 4);
        }

        #[test]
        fn a_walk_that_panics_keeps_the_path_and_the_others_still_run() {
            let store = store(&names(3));
            let reader = Arc::new(Slow {
                panics: vec!["s01".to_string()],
                ..Slow::default()
            });
            // With the owner ended, a fully read lineage doesn't need the
            // path, so only the walk that panicked does.
            let answer = judged(&store, &reader, LONG, true);
            let Answer::Needed(line) = &answer else {
                panic!("{answer:?}");
            };
            assert!(line.starts_with("needed: session s01 "), "{line}");
            assert_eq!(reader.total.load(Ordering::SeqCst), 3);
        }
    }
}
