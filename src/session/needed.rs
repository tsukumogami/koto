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
//! Terminal and cancelled sessions never need a path, and a session anchored
//! above the path doesn't count.
//!
//! Anything that can't be judged keeps the path: a session under it whose
//! log or template can't be read, and a running one whose continues
//! relation can't be read, are needed and named as unreadable. A session
//! whose header can't be read may be anchored anywhere, so the answer is
//! undecided unless another session already needs the path.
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

use crate::engine::types::SessionKind;
use crate::session::continues_bucket::{is_workspace_prefix, BucketReads};
use crate::session::hierarchy::Graph;
use crate::session::inventory::{self, under_dir, SessionStatus, TemplateCache};
use crate::session::path_index;
use crate::session::state_file_name;

mod bucket;

/// The longest line the verb prints, in bytes.
pub const MAX_LINE_BYTES: usize = 200;

/// The longest header line read, as the hierarchy scan bounds it.
const MAX_HEADER_BYTES: u64 = 256 * 1024;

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

/// What the verb may ask the bucket.
pub enum Bucket<'a> {
    /// The local backend: there is no bucket.
    None,
    /// The cloud backend, whose bucket can't be read: every running session
    /// it would be asked about stays needed.
    Unavailable,
    /// The cloud backend's bucket, which is only listed and read.
    Reads(&'a dyn BucketReads),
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
        }
    }
}

/// What a session's header says about its execution anchor.
type Anchor = Result<Option<PathBuf>, String>;

/// Judge `path` against the local sessions directory `base`, and, under the
/// cloud backend, `bucket`. With `owner_ended`, a running session that is
/// readable and whose lineage was fully read doesn't need the path; every
/// case that can't be judged answers as it does without it.
pub fn needed(base: &Path, path: &Path, bucket: &Bucket<'_>, owner_ended: bool) -> Answer {
    needed_noted(base, path, bucket, owner_ended).0
}

/// [`needed`], and the one line the caller should print on stderr when the
/// call had to answer from the exact scan because the path index couldn't be
/// trusted. The answer is the same either way.
pub fn needed_noted(
    base: &Path,
    path: &Path,
    bucket: &Bucket<'_>,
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
    let (graph, notice) = match indexed_graph(base, &target, &mut anchors) {
        Ok(graph) => (graph, None),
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
        judge(&graph, anchors, base, &target, bucket, owner_ended),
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
) -> Result<Graph, String> {
    let found = path_index::candidates(base, target)?;
    anchors.extend(read_anchors(base, &found.candidates)?);
    Ok(Graph::scan_names(base, found.closure))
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
            return Err(path_index::header_cause(name));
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
    base: &Path,
    target: &Path,
    bucket: &Bucket<'_>,
    owner_ended: bool,
) -> Answer {
    let mut cache = TemplateCache::new();
    let mut needing: Vec<(String, Why)> = Vec::new();
    let mut undecided: Vec<String> = Vec::new();

    // Sorted, so the line names the session whose name sorts first.
    let mut names: Vec<String> = graph.names().map(str::to_string).collect();
    names.sort();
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
        match inventory::inspect(base, name, &mut cache).status {
            SessionStatus::Terminal | SessionStatus::Cancelled => {}
            SessionStatus::Unreadable => needing.push((name.clone(), Why::Unreadable)),
            SessionStatus::Running => {
                let Some(why) = held(graph, &mut anchors, base, name, target) else {
                    continue;
                };
                let found = match bucket {
                    Bucket::None => bucket::Found::Kept,
                    Bucket::Unavailable => bucket::Found::Unchecked,
                    Bucket::Reads(reads) => match read_prefix(base, name) {
                        Some(prefix) => bucket::walk(
                            *reads,
                            &prefix,
                            name,
                            graph.facts(name).and_then(|f| f.session_id.as_deref()),
                            target,
                        ),
                        // Where the bucket keeps it is unknown.
                        None => bucket::Found::Unchecked,
                    },
                };
                match (found, why) {
                    (bucket::Found::Released, _) => {}
                    (bucket::Found::Unchecked, Why::Running) => {
                        needing.push((name.clone(), Why::BucketUnchecked))
                    }
                    // Readable, its lineage fully read, and nobody left to
                    // drive it from here.
                    (bucket::Found::Kept, Why::Running) if owner_ended => {}
                    (_, why) => needing.push((name.clone(), why)),
                }
            }
        }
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
    if let Some(first) = undecided.first() {
        return Answer::Undecided(format!(
            "can't decide{}: session {first}'s header can't be read, so where it is anchored is \
             unknown",
            count_note(undecided.len())
        ));
    }
    Answer::NotNeeded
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
}
