//! Reading a succession chain from any of its members, for
//! `koto session chain` and for any program that links this crate.
//!
//! [`holder_chain`] walks backward through each member's `continues` link
//! and forward through each member's supersede record (the
//! `koto/superseded-by` marker, else the `session_superseded` fence in its
//! log). It asks its [`ChainSource`] about chain members only, so its cost
//! grows with the chain, never with the store, and it writes nothing.
//!
//! Every name a record yields is data: it must be a session name, and name
//! a session whose header reads and whose id matches the id the record
//! carries, before the walk moves onto it. Anything else is a broken hop and
//! ends that direction with the members reached so far kept.

use std::collections::{HashSet, VecDeque};

use serde::Serialize;

use super::{
    is_session_name, Budget, ChainSource, Forward, Limits, LinkKind, ReadError, Stop, StoreKind,
    MAX_CHAIN_REQUESTS,
};

/// The version of [`Chain`]'s JSON. A new field leaves it at 1.
pub const CHAIN_READ_VERSION: u32 = 1;

/// Options for [`holder_chain`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ChainOptions {
    /// [`Limits::hops`] caps each stretch's hops, backward and forward
    /// together; the budget is shared by every stretch of one read. The
    /// default asks for [`MAX_CHAIN_REQUESTS`] objects.
    pub limits: Limits,
}

impl Default for ChainOptions {
    fn default() -> Self {
        ChainOptions {
            limits: Limits {
                requests: MAX_CHAIN_REQUESTS,
                ..Limits::default()
            },
        }
    }
}

/// What [`holder_chain`] answers, and `koto session chain --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Chain {
    /// [`CHAIN_READ_VERSION`].
    pub v: u32,
    pub store: StoreKind,
    /// One for each name asked about that no earlier stretch holds, in the
    /// order the names were given.
    pub stretches: Vec<Stretch>,
    /// Names asked about that the read's budget left unread, in the order
    /// given. Left out of the JSON when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<String>,
}

/// One unbroken run of members, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Stretch {
    /// No stop: the records show where the stretch begins and ends.
    pub complete: bool,
    pub stop: Option<Stop>,
    pub members: Vec<Member>,
}

/// One session in a stretch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Member {
    pub name: String,
    /// The id its header carries, `null` for a session from before header
    /// ids.
    pub session_id: Option<String>,
    /// How it is joined to the member before it; `null` on the first.
    pub joined_by: Option<Join>,
    /// The last member, the newest the records show.
    pub newest: bool,
}

/// How a member is joined to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Join {
    /// It superseded the one before it, which recorded so.
    Supersede,
    /// It continues the one before it, which recorded no supersede.
    Continues,
}

impl Join {
    /// The join's name, as the JSON spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Join::Supersede => "supersede",
            Join::Continues => "continues",
        }
    }
}

/// The succession chains `names` belong to, read through `src`.
///
/// Each name that no earlier stretch already holds is walked into a
/// [`Stretch`]: backward first, then forward, at most
/// [`Limits::hops`] hops in all, so a stretch has at most one member more
/// than that. A walk never steps onto a member of an earlier stretch; that
/// hop reads as broken.
///
/// Refuses a name outside the session-name grammar
/// ([`ReadError::InvalidName`]) before reading anything. A name with no
/// session is [`ReadError::UnknownName`], naming every such name once the
/// others are read; a name whose header can't be read fails the read
/// ([`ReadError::Unreadable`]). A stretch the budget cut stops with
/// [`Stop::RequestBudget`], and the names after it are listed in
/// [`Chain::unread`].
pub fn holder_chain<N: AsRef<str>>(
    src: &dyn ChainSource,
    names: &[N],
    opts: ChainOptions,
) -> Result<Chain, ReadError> {
    if names.iter().any(|n| !is_session_name(n.as_ref())) {
        return Err(ReadError::InvalidName);
    }
    let budget = Budget::new(&opts.limits);
    let mut chain = Chain {
        v: CHAIN_READ_VERSION,
        store: src.store(),
        stretches: Vec::new(),
        unread: Vec::new(),
    };
    let mut taken: HashSet<String> = HashSet::new();
    let mut unknown: Vec<String> = Vec::new();
    for name in names {
        let name = name.as_ref();
        if taken.contains(name) {
            continue;
        }
        if budget.spent() {
            chain.unread.push(name.to_string());
            continue;
        }
        let start_id = match src.header(name, &budget) {
            Ok(Some(header)) => non_empty(header.session_id),
            Ok(None) => {
                unknown.push(name.to_string());
                taken.insert(name.to_string());
                continue;
            }
            Err(_) if budget.spent() => {
                chain.unread.push(name.to_string());
                continue;
            }
            Err(e) => return Err(e),
        };
        let stretch = walk(src, name, start_id, &taken, opts.limits.hops, &budget);
        taken.extend(stretch.members.iter().map(|m| m.name.clone()));
        chain.stretches.push(stretch);
    }
    if !unknown.is_empty() {
        return Err(ReadError::UnknownName(unknown));
    }
    Ok(chain)
}

fn non_empty(id: String) -> Option<String> {
    Some(id).filter(|id| !id.is_empty())
}

/// Whether a recorded id agrees with a header's: both must carry an id and
/// the ids must be equal. A missing id on either side never agrees.
fn id_agrees(recorded: Option<&String>, actual: Option<&String>) -> bool {
    matches!((recorded, actual), (Some(r), Some(a)) if r == a)
}

/// Whether a backward hop's recorded id agrees with the predecessor's
/// header.
///
/// A header's `session_id` was added in v0.9.0, so a predecessor started by
/// an older koto has none. Such a predecessor is accepted by name when the
/// link recorded no id either; a link that recorded an id never agrees with
/// a header that has none or another one.
fn predecessor_agrees(recorded: Option<&String>, actual: Option<&String>) -> bool {
    match actual {
        None => recorded.is_none(),
        Some(_) => id_agrees(recorded, actual),
    }
}

/// Why a step of the walk found no next member.
enum Halt {
    /// The records end here.
    End,
    /// The walk stops here, for this reason.
    Stop(Stop),
}

/// The stop for a source error: [`Stop::RequestBudget`] once the budget is
/// spent, whatever the error says, else [`Stop::BrokenHop`].
fn failed(budget: &Budget) -> Halt {
    if budget.spent() {
        Halt::Stop(Stop::RequestBudget)
    } else {
        Halt::Stop(Stop::BrokenHop)
    }
}

/// The predecessor `name`'s `continues` link names, with the session id the
/// link recorded. More than one link, or a refused entry, is a broken hop.
/// A link body that can't be read leaves the recorded id unknown: a link
/// from before ids joins by name.
fn predecessor(
    src: &dyn ChainSource,
    name: &str,
    budget: &Budget,
) -> Result<(String, Option<String>), Halt> {
    let listing = src
        .link_peers(name, LinkKind::Continues, budget)
        .map_err(|_| failed(budget))?;
    if listing.refused > 0 || listing.peers.len() > 1 {
        return Err(Halt::Stop(Stop::BrokenHop));
    }
    let Some(peer) = listing.peers.into_iter().next() else {
        return Err(Halt::End);
    };
    let recorded = match src.link(name, LinkKind::Continues, &peer, budget) {
        Ok(link) => link.and_then(|l| l.peer_session_id),
        Err(_) if budget.spent() => return Err(Halt::Stop(Stop::RequestBudget)),
        Err(_) => None,
    };
    Ok((peer, recorded))
}

/// `name`'s header id, for a session the walk is about to step onto: one
/// that is missing or can't be read is a broken hop.
fn header_id(src: &dyn ChainSource, name: &str, budget: &Budget) -> Result<Option<String>, Halt> {
    match src.header(name, budget) {
        Ok(Some(header)) => Ok(non_empty(header.session_id)),
        Ok(None) => Err(Halt::Stop(Stop::BrokenHop)),
        Err(_) => Err(failed(budget)),
    }
}

/// The stretch `start`, whose header id is `start_id`, belongs to.
fn walk(
    src: &dyn ChainSource,
    start: &str,
    start_id: Option<String>,
    taken: &HashSet<String>,
    hops: usize,
    budget: &Budget,
) -> Stretch {
    let mut visited: HashSet<String> = HashSet::from([start.to_string()]);
    let blocked = |name: &str, visited: &HashSet<String>| {
        !is_session_name(name) || visited.contains(name) || taken.contains(name)
    };
    let mut left = hops;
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
        let step = (|| -> Result<Member, Halt> {
            let (pred, recorded) = predecessor(src, &cur, budget)?;
            if blocked(&pred, &visited) {
                return Err(Halt::Stop(Stop::BrokenHop));
            }
            let pred_id = header_id(src, &pred, budget)?;
            if !predecessor_agrees(recorded.as_ref(), pred_id.as_ref()) {
                return Err(Halt::Stop(Stop::BrokenHop));
            }
            if left == 0 {
                return Err(Halt::Stop(Stop::HopCap));
            }
            Ok(Member {
                name: pred,
                session_id: pred_id,
                joined_by: None,
                newest: false,
            })
        })();
        let pred = match step {
            Ok(pred) => pred,
            Err(Halt::End) => break,
            Err(Halt::Stop(s)) => {
                stop = Some(s);
                break;
            }
        };
        left -= 1;
        let cur_id = members.front().and_then(|m| m.session_id.clone());
        let join = match src.forward_record(&pred.name, budget) {
            Ok(Some(f)) if f.name == cur && id_agrees(f.session_id.as_ref(), cur_id.as_ref()) => {
                Join::Supersede
            }
            Err(_) if budget.spent() => {
                stop = Some(Stop::RequestBudget);
                break;
            }
            _ => Join::Continues,
        };
        if let Some(first) = members.front_mut() {
            first.joined_by = Some(join);
        }
        visited.insert(pred.name.clone());
        cur = pred.name.clone();
        members.push_front(pred);
    }

    // Forward through supersede records.
    let mut cur = start.to_string();
    loop {
        let step = (|| -> Result<Member, Halt> {
            let fwd: Forward = match src.forward_record(&cur, budget) {
                Ok(Some(fwd)) => fwd,
                Ok(None) => return Err(Halt::End),
                Err(_) => return Err(failed(budget)),
            };
            if blocked(&fwd.name, &visited) {
                return Err(Halt::Stop(Stop::BrokenHop));
            }
            let next_id = header_id(src, &fwd.name, budget)?;
            if !id_agrees(fwd.session_id.as_ref(), next_id.as_ref()) {
                return Err(Halt::Stop(Stop::BrokenHop));
            }
            if left == 0 {
                return Err(Halt::Stop(Stop::HopCap));
            }
            Ok(Member {
                name: fwd.name,
                session_id: next_id,
                joined_by: Some(Join::Supersede),
                newest: false,
            })
        })();
        let next = match step {
            Ok(next) => next,
            Err(Halt::End) => break,
            Err(Halt::Stop(s)) => {
                stop = stop.or(Some(s));
                break;
            }
        };
        left -= 1;
        visited.insert(next.name.clone());
        cur = next.name.clone();
        members.push_back(next);
    }

    // A successor started with `--continues` alone isn't recorded on its
    // predecessor, so the newest member is only the newest one the records
    // show.
    let stop = stop.or(Some(Stop::PointersPredateRecord));
    let mut members: Vec<Member> = members.into_iter().collect();
    if let Some(last) = members.last_mut() {
        last.newest = true;
    }
    Stretch {
        complete: stop.is_none(),
        stop,
        members,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::{
        unsupported, FinishedRecord, LinkRecord, PeerListing, PointerArea, PointerListing,
        SessionLog, MAX_CHAIN_HOPS,
    };
    use crate::engine::types::StateFileHeader;
    use crate::template::types::PathTemplate;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A store in memory. Each read costs what [`LocalDirSource`]'s does:
    /// one object for a header, a listing or a link, and for a forward
    /// record one for the marker probe and one more for the log when there
    /// is no marker.
    ///
    /// [`LocalDirSource`]: crate::source::LocalDirSource
    #[derive(Default)]
    struct Mem {
        headers: HashMap<String, Option<String>>,
        unreadable: HashSet<String>,
        preds: HashMap<String, (String, Option<String>)>,
        /// Forward records from a marker.
        markers: HashMap<String, Forward>,
        /// Forward records from a fence in the log.
        fences: HashMap<String, Forward>,
        asked: RefCell<HashSet<String>>,
    }

    impl Mem {
        fn session(&mut self, name: &str) {
            self.headers
                .insert(name.to_string(), Some(format!("id-{name}")));
        }

        /// `from` is superseded by `to`, which continues `from`; `from`
        /// keeps a marker.
        fn supersede(&mut self, from: &str, to: &str) {
            self.continues(from, to);
            self.markers.insert(
                from.to_string(),
                Forward {
                    name: to.to_string(),
                    session_id: Some(format!("id-{to}")),
                },
            );
        }

        /// As [`supersede`](Self::supersede), with the record in the log's
        /// fence instead of a marker.
        fn supersede_by_fence(&mut self, from: &str, to: &str) {
            self.continues(from, to);
            self.fences.insert(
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

        fn open(budget: &Budget, name: &str) -> Result<(), ReadError> {
            match budget.open() {
                Some(_) => Ok(()),
                None => Err(ReadError::over_budget(name)),
            }
        }
    }

    fn header(id: Option<&String>) -> StateFileHeader {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": "w",
            "template_hash": "0",
            "created_at": "2026-01-01T00:00:00Z",
            "session_id": id.cloned().unwrap_or_default(),
        }))
        .unwrap()
    }

    impl ChainSource for Mem {
        fn store(&self) -> StoreKind {
            StoreKind::Local
        }

        fn log(&self, name: &str, _: &Budget) -> Result<Option<SessionLog>, ReadError> {
            Err(unsupported(name))
        }

        fn link(
            &self,
            name: &str,
            kind: LinkKind,
            peer: &str,
            budget: &Budget,
        ) -> Result<Option<LinkRecord>, ReadError> {
            assert_eq!(kind, LinkKind::Continues);
            self.note(name);
            Mem::open(budget, name)?;
            Ok(self
                .preds
                .get(name)
                .filter(|(p, _)| p == peer)
                .map(|(p, id)| LinkRecord {
                    v: 1,
                    peer: p.clone(),
                    peer_session_id: id.clone(),
                    at: None,
                }))
        }

        fn pointers(
            &self,
            name: &str,
            _: PointerArea,
            _: usize,
            _: &Budget,
        ) -> Result<PointerListing, ReadError> {
            Err(unsupported(name))
        }

        fn template(&self, name: &str, _: &str, _: &Budget) -> Result<PathTemplate, ReadError> {
            Err(unsupported(name))
        }

        fn finished(&self, name: &str, _: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
            Err(unsupported(name))
        }

        fn header(
            &self,
            name: &str,
            budget: &Budget,
        ) -> Result<Option<StateFileHeader>, ReadError> {
            self.note(name);
            Mem::open(budget, name)?;
            if self.unreadable.contains(name) {
                return Err(unsupported(name));
            }
            Ok(self.headers.get(name).map(|id| header(id.as_ref())))
        }

        fn link_peers(
            &self,
            name: &str,
            kind: LinkKind,
            budget: &Budget,
        ) -> Result<PeerListing, ReadError> {
            assert_eq!(kind, LinkKind::Continues);
            self.note(name);
            Mem::open(budget, name)?;
            Ok(PeerListing {
                peers: self
                    .preds
                    .get(name)
                    .map(|(p, _)| p.clone())
                    .into_iter()
                    .collect(),
                refused: 0,
            })
        }

        fn forward_record(
            &self,
            name: &str,
            budget: &Budget,
        ) -> Result<Option<Forward>, ReadError> {
            self.note(name);
            Mem::open(budget, name)?;
            if let Some(marker) = self.markers.get(name) {
                return Ok(Some(marker.clone()));
            }
            Mem::open(budget, name)?;
            Ok(self.fences.get(name).cloned())
        }
    }

    fn read(mem: &Mem, start: &str) -> Result<Chain, ReadError> {
        holder_chain(mem, &[start], ChainOptions::default())
    }

    fn with_hops(mem: &Mem, start: &str, hops: usize) -> Chain {
        let mut opts = ChainOptions::default();
        opts.limits.hops = hops;
        holder_chain(mem, &[start], opts).unwrap()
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

    fn cost(mem: &Mem, start: &str) -> usize {
        let budget = Budget::new(&ChainOptions::default().limits);
        let id = mem.headers.get(start).cloned().flatten();
        budget.open();
        walk(mem, start, id, &HashSet::new(), MAX_CHAIN_HOPS, &budget);
        budget.requests_used()
    }

    #[test]
    fn supersede_chain_reads_the_same_from_every_member() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.supersede_by_fence("b", "c");
        let first = read(&mem, "a").unwrap();
        for start in ["a", "b", "c"] {
            let chain = read(&mem, start).unwrap();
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
        let chain = read(&mem, "b").unwrap();
        assert_eq!(names(&chain), ["a", "b"]);
        assert_eq!(joins(&chain), [None, Some(Join::Continues)]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::PointersPredateRecord));
        let chain = read(&mem, "a").unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::PointersPredateRecord));
        assert!(!chain.stretches[0].complete);
    }

    #[test]
    fn missing_successor_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.headers.remove("b");
        let chain = read(&mem, "a").unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn id_mismatch_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.markers.get_mut("a").unwrap().session_id = Some("forged".to_string());
        let chain = read(&mem, "a").unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn successor_without_a_header_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.headers.insert("b".to_string(), None);
        let chain = read(&mem, "a").unwrap();
        assert_eq!(names(&chain), ["a"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn forward_record_without_an_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.markers.get_mut("a").unwrap().session_id = None;
        let chain = read(&mem, "a").unwrap();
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
        let chain = read(&mem, "b").unwrap();
        assert_eq!(names(&chain), ["a", "b"]);
        assert_eq!(chain.stretches[0].members[0].session_id, None);
    }

    #[test]
    fn predecessor_without_a_header_id_but_a_recorded_id_is_a_broken_hop() {
        let mut mem = Mem::default();
        mem.continues("a", "b");
        mem.headers.insert("a".to_string(), None);
        let chain = read(&mem, "b").unwrap();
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
        let chain = read(&mem, "b").unwrap();
        assert_eq!(names(&chain), ["b"]);
        assert_eq!(chain.stretches[0].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn cycle_is_a_broken_hop_and_terminates() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.markers.insert(
            "b".to_string(),
            Forward {
                name: "a".to_string(),
                session_id: Some("id-a".to_string()),
            },
        );
        let chain = read(&mem, "a").unwrap();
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
        let chain = with_hops(&mem, "s0", 3);
        assert_eq!(chain.stretches[0].members.len(), 4);
        assert_eq!(chain.stretches[0].stop, Some(Stop::HopCap));
        assert!(!chain.stretches[0].complete);
    }

    #[test]
    fn unknown_start_is_unknown() {
        let mem = Mem::default();
        assert_eq!(
            read(&mem, "nope").unwrap_err(),
            ReadError::UnknownName(vec!["nope".to_string()])
        );
    }

    #[test]
    fn unreadable_start_is_unreadable() {
        let mut mem = Mem::default();
        mem.session("a");
        mem.unreadable.insert("a".to_string());
        assert_eq!(read(&mem, "a").unwrap_err().exit_code(), 3);
    }

    #[test]
    fn a_name_outside_the_grammar_is_refused_before_any_read() {
        let mem = Mem::default();
        assert_eq!(
            holder_chain(&mem, &["a/b"], ChainOptions::default()).unwrap_err(),
            ReadError::InvalidName
        );
        assert!(mem.asked.borrow().is_empty());
    }

    #[test]
    fn per_hop_reads() {
        // Every read pays for its start's header (1) and its two ends: the
        // oldest member's empty continues listing (1), and the newest
        // member's marker probe and log (2).
        const START: usize = 1;
        const ENDS: usize = 1 + 2;
        // Backward supersede hop: the continues listing and link, the
        // predecessor's header and its marker.
        const BACK_SUPERSEDE: usize = 4;
        // Backward continues hop: as above, with the marker probe and the
        // log in place of the marker.
        const BACK_CONTINUES: usize = 5;
        // Forward supersede hop: the marker and the successor's header.
        const FORWARD_SUPERSEDE: usize = 2;

        let mut mem = Mem::default();
        mem.session("x");
        assert_eq!(cost(&mem, "x"), START + ENDS);

        let mut mem = Mem::default();
        mem.supersede("a", "b");
        assert_eq!(cost(&mem, "b"), START + BACK_SUPERSEDE + ENDS);
        assert_eq!(cost(&mem, "a"), START + FORWARD_SUPERSEDE + ENDS);

        let mut mem = Mem::default();
        mem.continues("a", "b");
        assert_eq!(cost(&mem, "b"), START + BACK_CONTINUES + ENDS);

        // Each hop more costs the same again, and a middle start reads
        // each member once.
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.supersede("b", "c");
        assert_eq!(cost(&mem, "c"), START + 2 * BACK_SUPERSEDE + ENDS);
        assert_eq!(cost(&mem, "a"), START + 2 * FORWARD_SUPERSEDE + ENDS);
        assert_eq!(
            cost(&mem, "b"),
            START + BACK_SUPERSEDE + FORWARD_SUPERSEDE + ENDS
        );
    }

    #[test]
    fn hop_cap_binds_before_request_budget() {
        let all: Vec<String> = (0..1100).map(|i| format!("s{i:04}")).collect();
        for supersede in [true, false] {
            let mut mem = Mem::default();
            for pair in all.windows(2) {
                if supersede {
                    mem.supersede(&pair[0], &pair[1]);
                } else {
                    mem.continues(&pair[0], &pair[1]);
                }
            }
            // A continues-only chain has no forward record, so only a read
            // from far enough along reaches the cap.
            let starts = if supersede {
                vec![&all[0], &all[550], &all[1099]]
            } else {
                vec![&all[1099]]
            };
            for start in starts {
                let chain = read(&mem, start).unwrap();
                let stretch = &chain.stretches[0];
                assert_eq!(stretch.stop, Some(Stop::HopCap), "from {start}");
                assert_eq!(stretch.members.len(), MAX_CHAIN_HOPS + 1);
                assert!(chain.unread.is_empty());
            }
        }
    }

    #[test]
    fn request_budget_stops_a_lowered_limit() {
        let mut mem = Mem::default();
        let all: Vec<String> = (0..10).map(|i| format!("s{i}")).collect();
        for pair in all.windows(2) {
            mem.supersede(&pair[0], &pair[1]);
        }
        let mut opts = ChainOptions::default();
        opts.limits.requests = 12;
        let chain = holder_chain(&mem, &["s0", "s9"], opts).unwrap();
        assert_eq!(chain.stretches.len(), 1);
        let stretch = &chain.stretches[0];
        assert_eq!(stretch.stop, Some(Stop::RequestBudget));
        assert!(!stretch.complete);
        // The start, then a's listing, then two objects a hop.
        assert_eq!(stretch.members.len(), 1 + (12 - 2) / 2);
        assert_eq!(chain.unread, ["s9"]);
        let json = serde_json::to_value(&chain).unwrap();
        assert_eq!(json["unread"], serde_json::json!(["s9"]));
        assert_eq!(json["stretches"][0]["stop"], "request_budget");
    }

    #[test]
    fn stretches_from_several_names() {
        let mut mem = Mem::default();
        mem.supersede("a", "b");
        mem.continues("b", "c");
        mem.supersede("x", "y");
        mem.session("lone");
        let chain = holder_chain(
            &mem,
            &["c", "a", "y", "lone", "b", "x"],
            ChainOptions::default(),
        )
        .unwrap();
        let stretches: Vec<Vec<&str>> = chain
            .stretches
            .iter()
            .map(|s| s.members.iter().map(|m| m.name.as_str()).collect())
            .collect();
        assert_eq!(
            stretches,
            [vec!["a", "b", "c"], vec!["x", "y"], vec!["lone"]]
        );
        assert!(chain.unread.is_empty());
        let json = serde_json::to_value(&chain).unwrap();
        assert!(json.get("unread").is_none());

        // An unknown name among them fails the read, naming each.
        let err = holder_chain(&mem, &["a", "gone", "nope"], ChainOptions::default()).unwrap_err();
        assert_eq!(
            err,
            ReadError::UnknownName(vec!["gone".to_string(), "nope".to_string()])
        );
    }

    #[test]
    fn a_walk_never_steps_onto_an_earlier_stretch() {
        // b names a as its predecessor, but a's record names another
        // successor, so from a the walk never reaches b.
        let mut mem = Mem::default();
        mem.supersede("a", "z");
        mem.continues("a", "b");
        let chain = holder_chain(&mem, &["a", "b"], ChainOptions::default()).unwrap();
        assert_eq!(chain.stretches.len(), 2);
        assert_eq!(names(&chain), ["a", "z"]);
        let second: Vec<&str> = chain.stretches[1]
            .members
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(second, ["b"]);
        assert_eq!(chain.stretches[1].stop, Some(Stop::BrokenHop));
    }

    #[test]
    fn the_json_keeps_its_shape() {
        let mut mem = Mem::default();
        mem.continues("a", "b");
        let chain = read(&mem, "b").unwrap();
        assert_eq!(
            serde_json::to_value(&chain).unwrap(),
            serde_json::json!({
                "v": 1,
                "store": "local",
                "stretches": [{
                    "complete": false,
                    "stop": "pointers_predate_record",
                    "members": [
                        {"name": "a", "session_id": "id-a", "joined_by": null, "newest": false},
                        {"name": "b", "session_id": "id-b", "joined_by": "continues", "newest": true},
                    ],
                }],
            })
        );
    }
}
