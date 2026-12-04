//! Reading a succession chain from any member (`koto session chain`).
//!
//! The walk goes backward through each member's continues link and forward
//! through each member's supersede records (the `koto/superseded-by` marker,
//! else the `session_superseded` fence in its log). It asks a
//! [`ChainSource`] about chain members only, so its cost grows with the
//! chain, never with the store, and it writes nothing.
//!
//! Every name a record yields is data: it must be a valid workflow name and
//! name a session whose header exists (and whose id matches the id the
//! record carries) before the walk moves onto it. Anything else is a broken
//! hop and ends that direction with the members reached so far kept.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;

use serde::Serialize;

use crate::session::state_file_name;

/// The most hops one walk takes, backward and forward together.
pub use koto_session_reader::chain::MAX_CHAIN_HOPS;

/// A forward record on a predecessor naming its successor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub name: String,
    pub session_id: Option<String>,
}

/// Where the walk reads from. An implementation reads only the named
/// session's own files.
pub trait ChainSource {
    /// `Ok(Some(id))` when the session exists and its header reads (`id` is
    /// `None` when the header has no session id); `Ok(None)` when there is no
    /// such session; `Err(())` when it exists but can't be read.
    #[allow(clippy::result_unit_err)]
    fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()>;

    /// The predecessor named by `name`'s continues link (at most one; more
    /// than one, or an unreadable link area, is `Err`), with the session id
    /// its body recorded, if any.
    #[allow(clippy::result_unit_err)]
    fn predecessor(&self, name: &str) -> Result<Option<(String, Option<String>)>, ()>;

    /// `name`'s forward supersede record: the `ctx/koto/superseded-by`
    /// marker first, else the `session_superseded` fence in its log.
    /// `Ok(None)` when it has neither.
    #[allow(clippy::result_unit_err)]
    fn successor(&self, name: &str) -> Result<Option<Forward>, ()>;
}

/// A whole chain, as `koto session chain --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Chain {
    pub v: u32,
    pub store: &'static str,
    pub stretches: Vec<Stretch>,
}

/// One unbroken run of members, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stretch {
    pub complete: bool,
    pub stop: Option<Stop>,
    pub members: Vec<Member>,
}

/// Why a stretch isn't known to be complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    BrokenHop,
    HopCap,
    PointersPredateRecord,
}

impl Stop {
    /// The name the stop is printed with.
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::BrokenHop => "broken_hop",
            Stop::HopCap => "hop_cap",
            Stop::PointersPredateRecord => "pointers_predate_record",
        }
    }
}

/// One session in a chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub name: String,
    pub session_id: Option<String>,
    pub joined_by: Option<Join>,
    pub newest: bool,
}

/// How a member is joined to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    Supersede,
    Continues,
}

impl Join {
    /// The name the join is printed with.
    pub fn as_str(self) -> &'static str {
        match self {
            Join::Supersede => "supersede",
            Join::Continues => "continues",
        }
    }
}

/// Why no chain could be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkError {
    /// The start names no session.
    Unknown,
    /// The start's header can't be read.
    Unreadable,
}

fn usable(name: &str) -> bool {
    crate::discover::validate_workflow_name(name).is_ok()
}

/// Whether a recorded id agrees with a header's: both must carry an id and
/// the ids must be equal. A missing id on either side never agrees.
fn id_agrees(recorded: Option<&String>, actual: Option<&String>) -> bool {
    matches!((recorded, actual), (Some(r), Some(a)) if r == a)
}

/// Whether a backward hop's recorded id agrees with the predecessor's header.
///
/// A header's `session_id` was added in v0.9.0 (koto#152), so a predecessor
/// started by an older koto has none. Such a predecessor is accepted by name
/// when the link recorded no id either; a link that recorded an id never
/// agrees with a header that has none or another one.
fn predecessor_agrees(recorded: Option<&String>, actual: Option<&String>) -> bool {
    match actual {
        None => recorded.is_none(),
        Some(_) => id_agrees(recorded, actual),
    }
}

/// Walk the chain `start` belongs to, taking at most `cap` hops in total.
pub fn walk(source: &dyn ChainSource, start: &str, cap: usize) -> Result<Chain, WalkError> {
    let start_id = match source.header_id(start) {
        Ok(Some(id)) => id,
        Ok(None) => return Err(WalkError::Unknown),
        Err(()) => return Err(WalkError::Unreadable),
    };
    let mut visited: HashSet<String> = HashSet::from([start.to_string()]);
    let mut budget = cap;
    let mut stop: Option<Stop> = None;
    let mut members: VecDeque<Member> = VecDeque::new();
    members.push_back(Member {
        name: start.to_string(),
        session_id: start_id,
        joined_by: None,
        newest: false,
    });

    // Backward through continues links.
    let mut cur = start.to_string();
    loop {
        let (pred, recorded) = match source.predecessor(&cur) {
            Ok(None) => break,
            Err(()) => {
                stop = Some(Stop::BrokenHop);
                break;
            }
            Ok(Some(found)) => found,
        };
        if !usable(&pred) || visited.contains(&pred) {
            stop = Some(Stop::BrokenHop);
            break;
        }
        let pred_id = match source.header_id(&pred) {
            Ok(Some(id)) => id,
            _ => {
                stop = Some(Stop::BrokenHop);
                break;
            }
        };
        if !predecessor_agrees(recorded.as_ref(), pred_id.as_ref()) {
            stop = Some(Stop::BrokenHop);
            break;
        }
        if budget == 0 {
            stop = Some(Stop::HopCap);
            break;
        }
        budget -= 1;
        let cur_id = members.front().and_then(|m| m.session_id.clone());
        let join = match source.successor(&pred) {
            Ok(Some(f)) if f.name == cur && id_agrees(f.session_id.as_ref(), cur_id.as_ref()) => {
                Join::Supersede
            }
            _ => Join::Continues,
        };
        if let Some(first) = members.front_mut() {
            first.joined_by = Some(join);
        }
        visited.insert(pred.clone());
        members.push_front(Member {
            name: pred.clone(),
            session_id: pred_id,
            joined_by: None,
            newest: false,
        });
        cur = pred;
    }

    // Forward through supersede records.
    let mut cur = start.to_string();
    loop {
        let fwd = match source.successor(&cur) {
            Ok(None) => break,
            Err(()) => {
                stop = stop.or(Some(Stop::BrokenHop));
                break;
            }
            Ok(Some(f)) => f,
        };
        if !usable(&fwd.name) || visited.contains(&fwd.name) {
            stop = stop.or(Some(Stop::BrokenHop));
            break;
        }
        let next_id = match source.header_id(&fwd.name) {
            Ok(Some(id)) => id,
            _ => {
                stop = stop.or(Some(Stop::BrokenHop));
                break;
            }
        };
        if !id_agrees(fwd.session_id.as_ref(), next_id.as_ref()) {
            stop = stop.or(Some(Stop::BrokenHop));
            break;
        }
        if budget == 0 {
            stop = stop.or(Some(Stop::HopCap));
            break;
        }
        budget -= 1;
        visited.insert(fwd.name.clone());
        members.push_back(Member {
            name: fwd.name.clone(),
            session_id: next_id,
            joined_by: Some(Join::Supersede),
            newest: false,
        });
        cur = fwd.name;
    }

    // The walk always ends with a stop in this slice: a successor started
    // with `--continues` alone isn't recorded on its predecessor, so the
    // newest member is only the newest one the records show.
    let stop = stop.or(Some(Stop::PointersPredateRecord));
    let mut members: Vec<Member> = members.into_iter().collect();
    if let Some(last) = members.last_mut() {
        last.newest = true;
    }
    Ok(Chain {
        v: 1,
        store: "local",
        stretches: vec![Stretch {
            complete: stop.is_none(),
            stop,
            members,
        }],
    })
}

/// A [`ChainSource`] over the local sessions directory. It reads only
/// `<base>/<name>/...` for the names it is asked about, takes no lock and
/// writes nothing.
pub struct LocalSource {
    pub base: PathBuf,
}

impl ChainSource for LocalSource {
    fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()> {
        let dir = self.base.join(name);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        }
        let header = crate::session::hierarchy::read_header_line(&dir, name).map_err(|_| ())?;
        Ok(Some(Some(header.session_id).filter(|id| !id.is_empty())))
    }

    fn predecessor(&self, name: &str) -> Result<Option<(String, Option<String>)>, ()> {
        let dir = self
            .base
            .join(name)
            .join("ctx")
            .join("koto")
            .join("links")
            .join(crate::session::links::LinkKind::Continues.as_str());
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        }
        // The local store keeps a per-key lock file (`<peer>.lock`) beside
        // each key, so only regular files named like a session count.
        let mut links = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|_| ())? {
            let entry = entry.map_err(|_| ())?;
            let Some(file_name) = entry.file_name().to_str().map(str::to_string) else {
                return Err(());
            };
            if file_name.ends_with(".lock") {
                continue;
            }
            if !entry.file_type().map_err(|_| ())?.is_file() || !usable(&file_name) {
                return Err(());
            }
            links.push((file_name, entry.path()));
        }
        let (peer, path) = match links.len() {
            0 => return Ok(None),
            1 => links.remove(0),
            _ => return Err(()),
        };
        let recorded = match crate::session::hierarchy::link_file_names(&path) {
            Ok(Some((_, session_id))) => session_id,
            _ => None,
        };
        Ok(Some((peer, recorded)))
    }

    fn successor(&self, name: &str) -> Result<Option<Forward>, ()> {
        let session_dir = self.base.join(name);
        // A marker that can't be read is a broken hop; only no marker at all
        // falls through to the fence.
        match crate::decisions::marker::read(&session_dir.join("ctx")) {
            Ok(Some(marker)) => {
                return Ok(Some(Forward {
                    name: marker.successor.name,
                    session_id: Some(marker.successor.id),
                }));
            }
            Ok(None) => {}
            Err(_) => return Err(()),
        }
        let log = session_dir.join(state_file_name(name));
        match fs::symlink_metadata(&log) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Err(()),
        }
        let content = fs::read_to_string(&log).map_err(|_| ())?;
        // A fence a restart wrote (`replaced`) names the run that replaced
        // the session, not a successor.
        Ok(crate::engine::persistence::superseded_by_in_log(&content)
            .filter(|fence| !fence.replaced)
            .map(|fence| Forward {
                name: fence.by,
                session_id: Some(fence.by_session_id),
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Mem {
        headers: HashMap<String, Option<String>>,
        unreadable: HashSet<String>,
        preds: HashMap<String, (String, Option<String>)>,
        succs: HashMap<String, Forward>,
        asked: RefCell<HashSet<String>>,
    }

    impl Mem {
        fn session(&mut self, name: &str) {
            self.headers
                .insert(name.to_string(), Some(format!("id-{name}")));
        }

        /// `from` is superseded by `to`, which continues `from`.
        fn supersede(&mut self, from: &str, to: &str) {
            self.session(from);
            self.session(to);
            self.preds.insert(
                to.to_string(),
                (from.to_string(), Some(format!("id-{from}"))),
            );
            self.succs.insert(
                from.to_string(),
                Forward {
                    name: to.to_string(),
                    session_id: Some(format!("id-{to}")),
                },
            );
        }

        fn continues(&mut self, from: &str, to: &str) {
            self.session(from);
            self.session(to);
            self.preds.insert(
                to.to_string(),
                (from.to_string(), Some(format!("id-{from}"))),
            );
        }

        fn note(&self, name: &str) {
            self.asked.borrow_mut().insert(name.to_string());
        }
    }

    impl ChainSource for Mem {
        fn header_id(&self, name: &str) -> Result<Option<Option<String>>, ()> {
            self.note(name);
            if self.unreadable.contains(name) {
                return Err(());
            }
            Ok(self.headers.get(name).cloned())
        }

        fn predecessor(&self, name: &str) -> Result<Option<(String, Option<String>)>, ()> {
            self.note(name);
            Ok(self.preds.get(name).cloned())
        }

        fn successor(&self, name: &str) -> Result<Option<Forward>, ()> {
            self.note(name);
            Ok(self.succs.get(name).cloned())
        }
    }

    fn names(chain: &Chain) -> Vec<&str> {
        chain.stretches[0]
            .members
            .iter()
            .map(|m| m.name.as_str())
            .collect()
    }

    fn joins(chain: &Chain) -> Vec<Option<Join>> {
        chain.stretches[0]
            .members
            .iter()
            .map(|m| m.joined_by)
            .collect()
    }

    #[test]
    fn supersede_chain_reads_the_same_from_every_member() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.supersede("b", "c");
        let first = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        for start in ["a", "b", "c"] {
            let chain = walk(&mem, start, MAX_CHAIN_HOPS).unwrap();
            assert_eq!(chain, first, "from {start}");
            assert_eq!(names(&chain), ["a", "b", "c"]);
            assert_eq!(
                joins(&chain),
                [None, Some(Join::Supersede), Some(Join::Supersede)]
            );
            let stretch = &chain.stretches[0];
            assert!(!stretch.complete);
            assert_eq!(stretch.stop, Some(Stop::PointersPredateRecord));
            let newest: Vec<bool> = stretch.members.iter().map(|m| m.newest).collect();
            assert_eq!(newest, [false, false, true]);
        }
        let allowed: HashSet<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert!(mem.asked.borrow().is_subset(&allowed));
    }

    #[test]
    fn continues_only_chain_stops_at_the_records() {
        let mut mem = Mem::default();
        mem.continues("a", "b");
        let chain = walk(&mem, "b", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a", "b"]);
        assert_eq!(joins(&chain), [None, Some(Join::Continues)]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::PointersPredateRecord));
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::PointersPredateRecord));
        assert!(!chain.stretches[0].complete);
    }

    #[test]
    fn missing_successor_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.headers.remove("b");
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn id_mismatch_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.succs.get_mut("a").unwrap().session_id = Some("forged".to_string());
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn successor_without_a_header_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.headers.insert("b".to_string(), None);
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn forward_record_without_an_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.succs.get_mut("a").unwrap().session_id = None;
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn predecessor_from_before_header_ids_is_accepted_by_name() {
        // Header ids arrived in v0.9.0; an older predecessor has none and
        // the link it was joined by recorded none.
        let mut mem = Mem::default();
        mem.continues("a", "b");
        mem.headers.insert("a".to_string(), None);
        mem.preds.insert("b".to_string(), ("a".to_string(), None));
        let chain = walk(&mem, "b", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a", "b"]);
        assert_eq!(chain.stretches[0].members[0].session_id, None);
    }

    #[test]
    fn predecessor_without_a_header_id_but_a_recorded_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.continues("a", "b");
        mem.headers.insert("a".to_string(), None);
        let chain = walk(&mem, "b", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["b"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn predecessor_with_another_header_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.continues("a", "b");
        mem.preds.insert(
            "b".to_string(),
            ("a".to_string(), Some("forged".to_string())),
        );
        let chain = walk(&mem, "b", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["b"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn cycle_is_a_broken_hop_and_terminates() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.succs.insert(
            "b".to_string(),
            Forward {
                name: "a".to_string(),
                session_id: Some("id-a".to_string()),
            },
        );
        let chain = walk(&mem, "a", MAX_CHAIN_HOPS).unwrap();
        assert_eq!(names(&chain), ["a", "b"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn hop_cap_ends_a_long_chain() {
        let mut mem = Mem::default();
        let all: Vec<String> = (0..10).map(|i| format!("s{i}")).collect();
        for pair in all.windows(2) {
            mem.supersede(&pair[0], &pair[1]);
        }
        let chain = walk(&mem, "s0", 3).unwrap();
        assert_eq!(chain.stretches[0].members.len(), 4);
        assert_eq!(chain.stretches[0].stop, Some(Stop::HopCap));
        assert!(!chain.stretches[0].complete);
    }

    #[test]
    fn unknown_start_is_unknown() {
        let mem = Mem::default();
        assert_eq!(
            walk(&mem, "nope", MAX_CHAIN_HOPS).unwrap_err(),
            WalkError::Unknown
        );
    }

    #[test]
    fn unreadable_start_is_unreadable() {
        let mut mem = Mem::default();
        mem.session("a");
        mem.unreadable.insert("a".to_string());
        assert_eq!(
            walk(&mem, "a", MAX_CHAIN_HOPS).unwrap_err(),
            WalkError::Unreadable
        );
    }
}
