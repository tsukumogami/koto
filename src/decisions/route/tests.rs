use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;

/// A tree held in memory: each place's reading, its successors, and every
/// read made.
#[derive(Default)]
struct Fake {
    seen: BTreeMap<Place, Seen>,
    successors: BTreeMap<Place, Vec<Place>>,
    superseded: BTreeMap<Place, Vec<Place>>,
    broken: std::collections::BTreeSet<Place>,
    reads: RefCell<Vec<String>>,
    /// Each child's recorded owner chain, nearest first.
    chains: BTreeMap<Place, Vec<Holder>>,
    /// Children whose owner-chain read fails.
    broken_chains: std::collections::BTreeSet<Place>,
    successor_reads: RefCell<Vec<String>>,
    chain_reads: RefCell<Vec<String>>,
}

const PREFIX: &str = "aaaaaaaaaaaaaaaa";

fn p(name: &str) -> Place {
    Place::new(PREFIX, name)
}

/// An owner-chain entry for `name`.
fn h(name: &str) -> Holder {
    Holder {
        prefix: PREFIX.to_string(),
        name: name.to_string(),
        session_id: format!("sid-{name}"),
    }
}

impl Fake {
    fn anchor(&mut self, name: &str, dispatcher: Option<&str>, ended: bool) {
        self.seen.insert(
            p(name),
            Seen {
                kind: SessionKind::Anchor,
                record: dispatcher.map(p),
                ended,
                ..Seen::default()
            },
        );
    }

    fn workflow(&mut self, name: &str, held_by: Option<&str>, dispatched_by: Option<&str>) {
        self.seen.insert(
            p(name),
            Seen {
                kind: SessionKind::Ordinary,
                held_by: held_by.map(p).into_iter().collect(),
                dispatched_by: dispatched_by.map(p).into_iter().collect(),
                ..Seen::default()
            },
        );
    }
}

impl TreeReads for Fake {
    fn read(&self, place: &Place) -> Result<Option<Seen>, String> {
        self.reads.borrow_mut().push(place.name.clone());
        if self.broken.contains(place) {
            return Err(format!("reading '{}' failed", place.name));
        }
        Ok(self.seen.get(place).cloned())
    }

    fn successors(&self, place: &Place) -> Result<Vec<Place>, String> {
        self.successor_reads.borrow_mut().push(place.name.clone());
        Ok(self.successors.get(place).cloned().unwrap_or_default())
    }

    fn locate(&self, name: &str, _near: &[Place]) -> Result<Option<Place>, String> {
        Ok(self.seen.contains_key(&p(name)).then(|| p(name)))
    }

    fn superseded(&self, place: &Place) -> Result<Vec<Place>, String> {
        Ok(self.superseded.get(place).cloned().unwrap_or_default())
    }

    fn owner_chain(&self, child: &Place) -> Result<Vec<Holder>, String> {
        self.chain_reads.borrow_mut().push(child.name.clone());
        if self.broken_chains.contains(child) {
            return Err(format!("the owner chain of '{}' can't be read", child.name));
        }
        Ok(self.chains.get(child).cloned().unwrap_or_default())
    }
}

fn owner(fake: &Fake, raiser: &str) -> Result<Place, RouteError> {
    let (position, seen) = position_of(fake, &p(raiser))?;
    live_owner(fake, &position, &seen)
}

#[test]
fn a_workflow_sits_at_its_anchor_and_goes_to_the_anchors_dispatcher() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("worker", Some("top"), false);
    f.workflow("w", Some("worker"), None);
    assert_eq!(owner(&f, "w"), Ok(p("top")));
    assert_eq!(owner(&f, "worker"), Ok(p("top")));
}

#[test]
fn an_ended_dispatcher_with_a_successor_routes_to_the_successor() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("mid", Some("top"), true);
    f.anchor("mid2", Some("top"), false);
    f.workflow("wm2", Some("mid2"), None);
    f.anchor("worker", Some("mid"), false);
    f.successors.insert(p("mid"), vec![p("wm2")]);
    assert_eq!(owner(&f, "worker"), Ok(p("mid2")));
}

#[test]
fn an_ended_dispatcher_with_no_successor_climbs() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("mid", Some("top"), true);
    f.anchor("worker", Some("mid"), false);
    assert_eq!(owner(&f, "worker"), Ok(p("top")));
}

#[test]
fn nothing_live_names_every_session_climbed() {
    let mut f = Fake::default();
    f.anchor("top", None, true);
    f.anchor("mid", Some("top"), true);
    f.anchor("worker", Some("mid"), false);
    assert_eq!(
        owner(&f, "worker"),
        Err(RouteError::NoLiveOwner {
            climbed: vec!["mid".to_string(), "top".to_string()]
        })
    );
}

#[test]
fn a_root_has_no_owner() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    assert_eq!(
        owner(&f, "top"),
        Err(RouteError::NoLiveOwner { climbed: vec![] })
    );
}

#[test]
fn a_cycle_of_records_ends() {
    let mut f = Fake::default();
    f.anchor("a", Some("b"), true);
    f.anchor("b", Some("a"), true);
    f.anchor("worker", Some("a"), false);
    assert!(matches!(
        owner(&f, "worker"),
        Err(RouteError::NoLiveOwner { .. })
    ));
}

#[test]
fn an_unheld_workflow_keeps_its_dispatched_by_link() {
    let mut f = Fake::default();
    f.workflow("boss", None, None);
    f.workflow("w", None, Some("boss"));
    assert_eq!(owner(&f, "w"), Ok(p("boss")));
}

#[test]
fn same_tree_and_the_dispatcher_chain() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("a", Some("top"), false);
    f.anchor("b", Some("top"), false);
    f.anchor("a1", Some("a"), false);
    f.anchor("other", None, false);
    f.workflow("w", Some("a1"), None);
    assert_eq!(same_tree(&f, &p("a1"), &p("b")), Ok(true));
    assert_eq!(same_tree(&f, &p("w"), &p("b")), Ok(true));
    assert_eq!(same_tree(&f, &p("a1"), &p("other")), Ok(false));
    assert_eq!(on_dispatcher_chain(&f, &p("top"), &p("a1")), Ok(true));
    assert_eq!(on_dispatcher_chain(&f, &p("a"), &p("w")), Ok(true));
    assert_eq!(on_dispatcher_chain(&f, &p("b"), &p("a1")), Ok(false));
    assert_eq!(on_dispatcher_chain(&f, &p("a1"), &p("a1")), Ok(false));
}

#[test]
fn a_named_recipient_is_checked_against_the_tree() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("a", Some("top"), false);
    f.anchor("b", Some("top"), false);
    f.anchor("other", None, false);
    assert_eq!(check_named(&f, &p("a"), "top"), Ok(p("top")));
    assert_eq!(check_named(&f, &p("a"), "b"), Ok(p("b")));
    assert_eq!(
        check_named(&f, &p("a"), "other"),
        Err(RouteError::OutsideTree)
    );
    assert_eq!(check_named(&f, &p("a"), "ghost"), Err(RouteError::Unknown));
}

#[test]
fn a_session_superseding_one_in_the_tree_is_in_the_tree() {
    let mut f = Fake::default();
    // A root lane with a worker, replaced by a run with no link of its
    // own, then replaced again.
    f.workflow("lane1", None, None);
    f.workflow("lane1w", None, Some("lane1"));
    f.workflow("lane2", None, None);
    f.workflow("lane3", None, None);
    f.superseded.insert(p("lane2"), vec![p("lane1")]);
    f.superseded
        .insert(p("lane3"), vec![p("lane2"), p("lane1")]);
    // Another root, and a run superseding it.
    f.workflow("other", None, None);
    f.workflow("other2", None, None);
    f.superseded.insert(p("other2"), vec![p("other")]);

    assert_eq!(check_named(&f, &p("lane1w"), "lane2"), Ok(p("lane2")));
    assert_eq!(check_named(&f, &p("lane1w"), "lane3"), Ok(p("lane3")));
    assert_eq!(check_named(&f, &p("lane1"), "lane2"), Ok(p("lane2")));
    assert_eq!(same_tree(&f, &p("lane2"), &p("lane1w")), Ok(true));
    for outside in ["other", "other2"] {
        assert_eq!(
            check_named(&f, &p("lane1w"), outside),
            Err(RouteError::OutsideTree),
            "{outside}"
        );
    }
    // Superseding gives no standing to the predecessor in the successor's
    // own tree beyond what it shared: two unrelated roots stay apart.
    assert_eq!(same_tree(&f, &p("other2"), &p("lane2")), Ok(false));
}

#[test]
fn standing_passes_down_the_tree_below_a_superseding_session() {
    let mut f = Fake::default();
    // A root lane with a worker, replaced by lane2, which dispatched a
    // worker of its own.
    f.workflow("lane1", None, None);
    f.workflow("lane1w", None, Some("lane1"));
    f.workflow("lane2", None, None);
    f.workflow("lane2w", None, Some("lane2"));
    f.superseded.insert(p("lane2"), vec![p("lane1")]);
    assert_eq!(check_named(&f, &p("lane1w"), "lane2w"), Ok(p("lane2w")));
    assert_eq!(check_named(&f, &p("lane2w"), "lane1w"), Ok(p("lane1w")));

    // A director replaced by d2: a worker under the old director's lane
    // reaches a lane d2 dispatched.
    f.workflow("d", None, None);
    f.workflow("l", None, Some("d"));
    f.workflow("w", None, Some("l"));
    f.workflow("d2", None, None);
    f.workflow("l2", None, Some("d2"));
    f.superseded.insert(p("d2"), vec![p("d")]);
    assert_eq!(check_named(&f, &p("w"), "l2"), Ok(p("l2")));

    f.workflow("other", None, None);
    f.workflow("otherw", None, Some("other"));
    assert_eq!(
        check_named(&f, &p("lane1w"), "otherw"),
        Err(RouteError::OutsideTree)
    );
}

#[test]
fn named_standing_lists_what_an_acceptance_across_a_hop_rests_on() {
    let mut f = Fake::default();
    // Director d with lane l, replaced by d2 with lane l2 and its worker
    // w2; then d2 replaced again by d3.
    f.workflow("d", None, None);
    f.workflow("l", None, Some("d"));
    f.workflow("d2", None, None);
    f.workflow("l2", None, Some("d2"));
    f.workflow("l3", None, Some("d2"));
    f.workflow("w2", None, Some("l2"));
    f.superseded.insert(p("d2"), vec![p("d")]);
    // w2 reaches l only through d2 -> d.
    assert_eq!(
        named_standing(&f, &p("w2"), "l"),
        Ok(HopStanding {
            hops: vec![(p("d2"), p("d"))],
            visited: ["w2", "l2", "d2", "d", "l"].map(p).into_iter().collect(),
        })
    );
    // Direct chains that meet rest on no hop, even with one above them.
    let none = Ok(HopStanding::default());
    assert_eq!(named_standing(&f, &p("w2"), "l3"), none);
    assert_eq!(named_standing(&f, &p("w2"), "d2"), none);
    // Outside the tree, or unknown: nothing to keep.
    f.workflow("other", None, None);
    assert_eq!(named_standing(&f, &p("w2"), "other"), none);
    assert_eq!(named_standing(&f, &p("w2"), "nowhere"), none);
    // A chain of supersedes: every hop on the way.
    f.workflow("d3", None, None);
    f.workflow("l4", None, Some("d3"));
    f.superseded.insert(p("d3"), vec![p("d2"), p("d")]);
    let hops = named_standing(&f, &p("l4"), "l").unwrap().hops;
    assert!(hops.contains(&(p("d3"), p("d2"))), "{hops:?}");
    assert!(hops.contains(&(p("d2"), p("d"))), "{hops:?}");
}

/// A worker replaced by a session with no dispatcher of its own: the climb
/// from the successor's side passes through the worker's lane on its way to
/// the director it shares with the destination, so the lane is among what
/// the acceptance rests on though it is no end of the hop.
#[test]
fn named_standing_visits_the_chain_between_a_hop_and_the_meeting_point() {
    let mut f = Fake::default();
    f.workflow("d", None, None);
    f.workflow("l", None, Some("d"));
    f.workflow("w", None, Some("l"));
    f.workflow("l1", None, Some("d"));
    f.workflow("s", None, None);
    f.workflow("r", None, Some("s"));
    f.superseded.insert(p("s"), vec![p("w")]);
    let standing = named_standing(&f, &p("r"), "l1").unwrap();
    assert_eq!(standing.hops, vec![(p("s"), p("w"))]);
    for name in ["r", "s", "w", "l", "d", "l1"] {
        assert!(standing.visited.contains(&p(name)), "{name}: {standing:?}");
    }
}

#[test]
fn an_unreadable_predecessor_gives_no_standing_and_refuses_nothing() {
    let mut f = Fake::default();
    f.workflow("top", None, None);
    f.workflow("a", None, Some("top"));
    f.workflow("b", None, Some("top"));
    f.workflow("lost", None, None);
    f.broken.insert(p("lost"));
    f.superseded.insert(p("a"), vec![p("lost")]);
    f.superseded.insert(p("b"), vec![p("lost")]);
    // The direct chains share top: accepted, as before any supersede.
    assert_eq!(check_named(&f, &p("a"), "b"), Ok(p("b")));
    assert_eq!(same_tree(&f, &p("a"), &p("b")), Ok(true));
    // A session whose only tie is through the unreadable predecessor is
    // outside the tree, not unreadable.
    f.workflow("c", None, None);
    f.superseded.insert(p("c"), vec![p("lost")]);
    assert_eq!(check_named(&f, &p("a"), "c"), Err(RouteError::OutsideTree));
}

#[test]
fn routing_reads_only_the_chains_it_names() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("mid", Some("top"), false);
    f.anchor("worker", Some("mid"), false);
    for i in 0..10 {
        f.anchor(&format!("sibling{i}"), Some("top"), false);
    }
    owner(&f, "worker").unwrap();
    check_named(&f, &p("worker"), "top").unwrap();
    let reads = f.reads.borrow();
    assert!(
        reads
            .iter()
            .all(|r| ["worker", "mid", "top"].contains(&r.as_str())),
        "{reads:?}"
    );
}

// ===== The responsible session =====

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn responsible(fake: &Fake, child: &str) -> Result<Responsible, String> {
    responsible_for(fake, &p(child))
}

fn reached(name: &str) -> Result<Responsible, String> {
    Ok(Responsible::Reached(p(name)))
}

fn unreached(climbed: &[&str]) -> Result<Responsible, String> {
    Ok(Responsible::Unreached {
        climbed: names(climbed),
    })
}

#[test]
fn responsible_for_returns_the_two_variants_with_climbed_names() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("mid", Some("top"), true);
    f.anchor("worker", Some("mid"), false);
    let Ok(Responsible::Reached(place)) = responsible(&f, "worker") else {
        panic!("top is reachable");
    };
    assert_eq!(place.name, "top");
    assert_eq!(place, p("top"));

    f.anchor("top", None, true);
    assert_eq!(responsible(&f, "worker"), unreached(&["mid", "top"]));
}

#[test]
fn responsible_for_with_a_live_dispatcher_matches_live_owner() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("worker", Some("top"), false);
    f.workflow("w", Some("worker"), None);
    f.workflow("boss", None, None);
    f.workflow("u", None, Some("boss"));
    for (child, expect) in [("worker", "top"), ("w", "top"), ("u", "boss")] {
        assert_eq!(owner(&f, child), Ok(p(expect)), "{child}");
        assert_eq!(responsible(&f, child), reached(expect), "{child}");
    }
}

#[test]
fn responsible_for_skips_a_closed_parent_anchor() {
    let mut f = Fake::default();
    f.anchor("grand", None, false);
    f.anchor("parent", None, true);
    f.anchor("worker", Some("parent"), false);
    f.chains.insert(p("worker"), vec![h("parent"), h("grand")]);
    assert_eq!(
        owner(&f, "worker"),
        Err(RouteError::NoLiveOwner {
            climbed: names(&["parent"])
        })
    );
    assert_eq!(responsible(&f, "worker"), reached("grand"));
}

#[test]
fn responsible_for_follows_the_chain_past_a_gone_middle_session() {
    let mut f = Fake::default();
    f.anchor("grand", None, false);
    // The parent is gone: nothing can be read of it.
    f.anchor("worker", Some("parent"), false);
    f.chains.insert(p("worker"), vec![h("parent"), h("grand")]);
    assert_eq!(
        owner(&f, "worker"),
        Err(RouteError::NoLiveOwner {
            climbed: names(&["parent"])
        }),
        "the climb alone stops at the gone session"
    );
    assert_eq!(responsible(&f, "worker"), reached("grand"));
}

#[test]
fn responsible_for_reports_unreached_with_every_session_climbed() {
    let mut f = Fake::default();
    f.anchor("grand", None, true);
    f.anchor("worker", Some("parent"), false);
    f.chains
        .insert(p("worker"), vec![h("parent"), h("grand"), h("great")]);
    assert_eq!(
        responsible(&f, "worker"),
        unreached(&["parent", "grand", "great"])
    );
}

#[test]
fn responsible_for_follows_a_successor_of_an_ended_dispatcher() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("parent", Some("top"), true);
    f.anchor("parent2", Some("top"), false);
    f.workflow("wp2", Some("parent2"), None);
    f.successors.insert(p("parent"), vec![p("wp2")]);
    f.anchor("worker", Some("parent"), false);
    assert_eq!(owner(&f, "worker"), Ok(p("parent2")));
    assert_eq!(responsible(&f, "worker"), reached("parent2"));

    // The same past a gone session, from an ended chain entry.
    f.anchor("mid", None, true);
    f.anchor("mid2", None, false);
    f.successors.insert(p("mid"), vec![p("mid2")]);
    f.anchor("child", Some("gone"), false);
    f.chains.insert(p("child"), vec![h("gone"), h("mid")]);
    assert_eq!(responsible(&f, "child"), reached("mid2"));
}

#[test]
fn responsible_for_stops_after_max_successors() {
    let build = |ended: usize| {
        let mut f = Fake::default();
        f.anchor("parent", None, true);
        f.anchor("worker", Some("parent"), false);
        let mut list = Vec::new();
        for i in 0..ended {
            let name = format!("s{i}");
            f.anchor(&name, None, true);
            list.push(p(&name));
        }
        f.anchor("late", None, false);
        list.push(p("late"));
        f.successors.insert(p("parent"), list);
        f
    };
    let at_limit = build(MAX_SUCCESSORS - 1);
    assert_eq!(responsible(&at_limit, "worker"), reached("late"));
    let past_limit = build(MAX_SUCCESSORS);
    assert!(
        matches!(
            responsible(&past_limit, "worker"),
            Ok(Responsible::Unreached { .. })
        ),
        "the live successor past the limit isn't followed"
    );
}

#[test]
fn responsible_for_stops_after_max_climb() {
    // A record chain of ended anchors, with the live one past the budget.
    let mut f = Fake::default();
    let n = MAX_CLIMB + 2;
    for i in 0..n {
        let above = format!("a{}", i + 1);
        let live = i == n - 1;
        f.anchor(&format!("a{i}"), (!live).then_some(above.as_str()), !live);
    }
    f.anchor("worker", Some("a0"), false);
    let Ok(Responsible::Unreached { climbed }) = responsible(&f, "worker") else {
        panic!("the climb stops at its budget");
    };
    assert_eq!(climbed.len(), MAX_CLIMB);

    // A recorded chain shares the same budget with the climb before it.
    let build = |entries: usize| {
        let mut f = Fake::default();
        f.anchor("worker", Some("gone"), false);
        let mut chain = vec![h("gone")];
        for i in 0..entries {
            let name = format!("e{i}");
            f.anchor(&name, None, true);
            chain.push(h(&name));
        }
        f.anchor("live", None, false);
        chain.push(h("live"));
        f.chains.insert(p("worker"), chain);
        f
    };
    // The gone session and each ended entry take one name of the budget
    // each: with MAX_CLIMB - 2 entries, 1 + (MAX_CLIMB - 2) = MAX_CLIMB - 1
    // names are spent, so the live entry is still read. With MAX_CLIMB
    // entries the budget runs out before it.
    assert_eq!(
        responsible(&build(MAX_CLIMB - 2), "worker"),
        reached("live")
    );
    let Ok(Responsible::Unreached { climbed }) = responsible(&build(MAX_CLIMB), "worker") else {
        panic!("the chain stops at the shared budget");
    };
    assert_eq!(climbed.len(), MAX_CLIMB);
}

#[test]
fn responsible_for_ends_on_a_cyclic_chain() {
    let mut f = Fake::default();
    f.anchor("a", Some("b"), true);
    f.anchor("b", Some("a"), true);
    f.anchor("worker", Some("a"), false);
    assert_eq!(responsible(&f, "worker"), unreached(&["a", "b"]));

    f.anchor("x", Some("y"), true);
    f.anchor("y", Some("x"), true);
    f.anchor("child", Some("gone"), false);
    f.chains.insert(
        p("child"),
        vec![h("gone"), h("x"), h("y"), h("x"), h("child"), h("y")],
    );
    assert_eq!(responsible(&f, "child"), unreached(&["gone", "x", "y"]));
}

#[test]
fn responsible_for_performs_no_write() {
    let mut f = Fake::default();
    f.anchor("grand", None, false);
    f.anchor("parent", Some("mid"), true);
    f.anchor("worker", Some("parent"), false);
    f.chains
        .insert(p("worker"), vec![h("parent"), h("mid"), h("grand")]);
    let seen_before = f.seen.clone();
    let chains_before = f.chains.clone();
    let successors_before = f.successors.clone();

    // TreeReads has read methods only, so every call the resolver can make
    // is one of the three counted here.
    let first = responsible(&f, "worker");
    assert_eq!(first, reached("grand"));
    let one_pass = (
        f.reads.borrow().clone(),
        f.successor_reads.borrow().clone(),
        f.chain_reads.borrow().clone(),
    );
    assert_eq!(one_pass.0, names(&["worker", "parent", "mid", "grand"]));
    assert_eq!(one_pass.1, names(&["parent"]));
    assert_eq!(one_pass.2, names(&["worker"]));

    assert_eq!(responsible(&f, "worker"), first, "the same answer again");
    let twice = |v: &Vec<String>| [v.clone(), v.clone()].concat();
    assert_eq!(*f.reads.borrow(), twice(&one_pass.0));
    assert_eq!(*f.successor_reads.borrow(), twice(&one_pass.1));
    assert_eq!(*f.chain_reads.borrow(), twice(&one_pass.2));
    assert_eq!(f.seen, seen_before);
    assert_eq!(f.chains, chains_before);
    assert_eq!(f.successors, successors_before);
}

#[test]
fn responsible_for_reports_a_failed_read_as_an_error() {
    let base = || {
        let mut f = Fake::default();
        f.anchor("grand", None, false);
        f.anchor("worker", Some("parent"), false);
        f
    };
    let mut cases: Vec<(&str, Fake)> = Vec::new();

    let mut f = base();
    f.broken.insert(p("worker"));
    cases.push(("the position", f));

    let mut f = base();
    f.anchor("parent", Some("grand"), false);
    f.broken.insert(p("parent"));
    cases.push(("an ancestor", f));

    let mut f = base();
    f.anchor("parent", Some("grand"), true);
    f.anchor("succ", None, false);
    f.broken.insert(p("succ"));
    f.successors.insert(p("parent"), vec![p("succ")]);
    cases.push(("a successor", f));

    let mut f = base();
    f.chains.insert(p("worker"), vec![h("parent"), h("grand")]);
    f.broken.insert(p("grand"));
    cases.push(("a chain entry", f));

    let mut f = base();
    f.broken_chains.insert(p("worker"));
    cases.push(("the owner chain", f));

    for (what, f) in cases {
        let got = responsible(&f, "worker");
        assert!(got.is_err(), "{what}: {got:?}");
    }
}

#[test]
fn responsible_for_follows_an_adoption() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("other", None, false);
    f.anchor("worker", Some("top"), false);
    assert_eq!(responsible(&f, "worker"), reached("top"));
    f.anchor("worker", Some("other"), false);
    assert_eq!(responsible(&f, "worker"), reached("other"));
}

#[test]
fn responsible_for_with_no_chain_resolves_as_live_owner() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("mid", Some("top"), true);
    f.anchor("worker", Some("mid"), false);
    assert_eq!(owner(&f, "worker"), Ok(p("top")));
    assert_eq!(responsible(&f, "worker"), reached("top"));

    f.anchor("orphan", Some("gone"), false);
    assert_eq!(
        owner(&f, "orphan"),
        Err(RouteError::NoLiveOwner {
            climbed: names(&["gone"])
        })
    );
    assert_eq!(responsible(&f, "orphan"), unreached(&["gone"]));
}

#[test]
fn responsible_for_skips_a_malformed_chain_entry() {
    let mut f = Fake::default();
    f.anchor("grand", None, false);
    f.anchor("worker", Some("parent"), false);
    // Sessions a malformed entry would name, live if they were ever read.
    let bad_prefix = Holder {
        prefix: "../../etc".to_string(),
        ..h("bad1")
    };
    let bad_name = h("../x");
    for e in [&bad_prefix, &bad_name] {
        f.seen.insert(
            Place::new(e.prefix.clone(), e.name.clone()),
            Seen {
                kind: SessionKind::Anchor,
                ..Seen::default()
            },
        );
    }
    f.chains.insert(
        p("worker"),
        vec![h("parent"), bad_prefix, bad_name, h("grand")],
    );
    assert_eq!(responsible(&f, "worker"), reached("grand"));
    let reads = f.reads.borrow();
    assert!(
        !reads.iter().any(|r| r == "bad1" || r == "../x"),
        "{reads:?}"
    );
}

#[test]
fn responsible_for_goes_to_the_chain_when_the_child_is_unknown() {
    let mut f = Fake::default();
    f.anchor("grand", None, false);
    f.chains.insert(p("ghost"), vec![h("parent"), h("grand")]);
    assert_eq!(responsible(&f, "ghost"), reached("grand"));
    assert_eq!(responsible(&f, "nobody"), unreached(&[]));
}

#[test]
fn live_owner_still_skips_a_broken_successor() {
    let mut f = Fake::default();
    f.anchor("top", None, false);
    f.anchor("parent", Some("top"), true);
    f.anchor("broken", None, false);
    f.anchor("next", None, false);
    f.broken.insert(p("broken"));
    f.successors
        .insert(p("parent"), vec![p("broken"), p("next")]);
    f.anchor("worker", Some("parent"), false);
    assert_eq!(owner(&f, "worker"), Ok(p("next")));
    assert!(responsible(&f, "worker").is_err());
}

// ===== A run handed over by `koto init --supersede` =====

/// A workflow no anchor holds, dispatched by `dispatcher`, with the session
/// id `sid-<name>` and, when `to` is given, a supersede marker naming the
/// successor `to` with the id `to_sid`.
fn run(f: &mut Fake, name: &str, dispatcher: Option<&str>, to: Option<(&str, &str)>) {
    f.seen.insert(
        p(name),
        Seen {
            kind: SessionKind::Ordinary,
            dispatched_by: dispatcher.map(p).into_iter().collect(),
            session_id: format!("sid-{name}"),
            handed_to: to.map(|(n, id)| Successor {
                name: n.to_string(),
                id: id.to_string(),
            }),
            ..Seen::default()
        },
    );
}

#[test]
fn live_owner_passes_a_run_handed_to_an_existing_successor() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-coord-s2")));
    run(&mut f, "coord-s2", None, None);
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(owner(&f, "w"), Ok(p("coord-s2")));
}

#[test]
fn live_owner_follows_a_line_of_two_handovers() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-coord-s2")));
    run(&mut f, "coord-s2", None, Some(("coord-s3", "sid-coord-s3")));
    run(&mut f, "coord-s3", None, None);
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    f.successors.insert(p("coord-s2"), vec![p("coord-s3")]);
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(owner(&f, "w"), Ok(p("coord-s3")));
    assert_eq!(responsible(&f, "w"), reached("coord-s3"));
}

#[test]
fn responsible_for_goes_to_the_successor_of_a_handed_over_run() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-coord-s2")));
    run(&mut f, "coord-s2", None, None);
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(responsible(&f, "w"), reached("coord-s2"));
}

#[test]
fn live_owner_keeps_a_fenced_run_whose_successor_is_missing() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-coord-s2")));
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(owner(&f, "w"), Ok(p("coord")));
    assert_eq!(responsible(&f, "w"), reached("coord"));
    // Listed as continuing it but not there: still missing.
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    assert_eq!(owner(&f, "w"), Ok(p("coord")));
}

#[test]
fn live_owner_keeps_a_fenced_run_whose_successor_has_another_id() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-earlier")));
    run(&mut f, "coord-s2", None, None);
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(owner(&f, "w"), Ok(p("coord")));
    assert_eq!(responsible(&f, "w"), reached("coord"));
}

#[test]
fn live_owner_lists_no_successor_of_a_run_without_a_marker() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, None);
    run(&mut f, "w", Some("coord"), None);
    assert_eq!(owner(&f, "w"), Ok(p("coord")));
    assert!(f.successor_reads.borrow().is_empty());
}

#[test]
fn live_owner_reports_a_successor_read_that_fails_under_a_marker() {
    let mut f = Fake::default();
    run(&mut f, "coord", None, Some(("coord-s2", "sid-coord-s2")));
    run(&mut f, "coord-s2", None, None);
    f.broken.insert(p("coord-s2"));
    f.successors.insert(p("coord"), vec![p("coord-s2")]);
    run(&mut f, "w", Some("coord"), None);
    assert!(matches!(owner(&f, "w"), Err(RouteError::Unreadable(_))));
}

// The stores' own tests load it too.
#[allow(clippy::duplicate_mod)]
#[path = "../../../tests/support/fake_s3.rs"]
mod fake_s3;

/// An open anchor of another workspace, in a bucket a host reads that has
/// no copy of it.
struct Elsewhere {
    s3: fake_s3::FakeS3,
    backend: Backend,
    anchor: Place,
    _tmp: tempfile::TempDir,
}

impl Elsewhere {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let s3 = fake_s3::FakeS3::start("test-bucket");
        let cloud = crate::session::cloud::test_support::cloud_backend_at(
            &tmp.path().join("sessions"),
            s3.endpoint(),
        );
        let header = serde_json::json!({
            "schema_version": 1, "workflow": "anchor-far", "template_hash": "x",
            "created_at": "2026-12-01T00:00:00.000Z", "session_id": "sid-far",
            "kind": "anchor",
        });
        let far = Elsewhere {
            s3,
            backend: Backend::Cloud(cloud),
            anchor: p("anchor-far"),
            _tmp: tmp,
        };
        far.s3.put(
            &far.state_key("anchor-far"),
            format!("{header}\n").as_bytes(),
        );
        far
    }

    fn state_key(&self, name: &str) -> String {
        format!("{PREFIX}/{name}/{}", state_file_name(name))
    }

    fn marker_key(&self) -> String {
        fleet::closed_key(PREFIX, &self.anchor.name)
    }

    /// Plant the anchor's close marker, naming `session_id`.
    fn put_marker(&self, session_id: &str) {
        let marker = serde_json::json!({
            "v": 1, "anchor_session_id": session_id, "machine": "far",
            "at": "2026-12-01T00:00:00Z",
        });
        self.s3
            .put(&self.marker_key(), marker.to_string().as_bytes());
    }

    fn read(&self) -> Result<Option<Seen>, String> {
        StoreReads::new(&self.backend).read(&self.anchor)
    }

    fn ended(&self) -> bool {
        self.read().unwrap().expect("the anchor is there").ended
    }
}

/// An open anchor has neither a close marker nor a close session. The S3
/// client asks again for an absent object after a second, so neither is
/// asked for by a GET (koto#1148).
#[test]
fn an_open_anchor_elsewhere_is_read_without_fetching_what_isnt_there() {
    let far = Elsewhere::new();
    // Listed with what is looked for, and neither of them it.
    for key in [far.marker_key(), far.state_key("anchor-far-closed")] {
        far.s3.put(&format!("{key}.other"), b"x");
    }
    assert!(!far.ended());
    let fetched: Vec<String> = far
        .s3
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET" && r.list_prefix.is_none())
        .map(|r| r.key)
        .collect();
    assert_eq!(
        fetched,
        vec![far.state_key("anchor-far")],
        "a GET of an absent object costs one of the client's fixed sleeps"
    );
}

#[test]
fn an_anchor_elsewhere_has_ended_by_its_close_marker() {
    let far = Elsewhere::new();
    far.put_marker("sid-far");
    assert!(far.ended());
}

/// A marker left by an earlier anchor of the same name says nothing about
/// this one.
#[test]
fn an_anchor_elsewhere_isnt_ended_by_another_sessions_close_marker() {
    let far = Elsewhere::new();
    far.put_marker("sid-earlier");
    assert!(!far.ended());
}

#[test]
fn an_anchor_elsewhere_has_ended_by_its_close_session() {
    let far = Elsewhere::new();
    far.s3.put(&far.state_key("anchor-far-closed"), b"{}\n");
    assert!(far.ended());
}

/// A listing that fails doesn't say the object isn't there, so the anchor
/// is unreadable rather than open.
#[test]
fn an_anchor_elsewhere_is_unreadable_when_a_close_listing_fails() {
    for close_session in [false, true] {
        let far = Elsewhere::new();
        let key = if close_session {
            far.state_key("anchor-far-closed")
        } else {
            far.marker_key()
        };
        far.s3.fail("LIST", &key, 500);
        let why = far.read().expect_err("a failed listing read as no close");
        assert!(
            why.starts_with(&format!("listing {key} in the bucket failed")),
            "{why}"
        );
    }
}

/// One of the looks for an object that is often absent: the key it asks
/// about, and whether it took the object as being there.
struct Look {
    what: &'static str,
    key: String,
    found: fn(&Elsewhere) -> Result<bool, String>,
}

const OWN: &str = crate::session::cloud::test_support::PREFIX;

/// The looks, with everything they pass on the way there in place and the
/// object itself absent.
fn looks(far: &Elsewhere) -> Vec<Look> {
    far.s3.remove(&far.state_key("anchor-far"));
    let named_by = continues_bucket::pointer_key(PREFIX, "anchor-far", PREFIX, "next");
    far.s3.put(&named_by, b"{}");
    vec![
        Look {
            what: "a session's log",
            key: far.state_key("anchor-far"),
            found: |far| Ok(far.read()?.is_some()),
        },
        Look {
            what: "a session by its name",
            key: format!("{OWN}/gone/{}", state_file_name("gone")),
            found: |far| {
                let found = StoreReads::new(&far.backend).locate("gone", &[])?;
                Ok(found == Some(Place::new(OWN, "gone")))
            },
        },
        Look {
            what: "a successor's relation",
            key: format!(
                "{PREFIX}/next/ctx/{}",
                links::link_key(LinkKind::Continues, "anchor-far")
            ),
            found: |far| {
                let next = StoreReads::new(&far.backend).successors(&far.anchor)?;
                Ok(next == [p("next")])
            },
        },
    ]
}

impl Elsewhere {
    /// How many GETs of exactly `key` the bucket answered.
    fn gets(&self, key: &str) -> usize {
        let requests = self.s3.requests();
        let of_key = |r: &&fake_s3::Request| r.method == "GET" && r.key == key;
        requests
            .iter()
            .filter(|r| r.list_prefix.is_none())
            .filter(of_key)
            .count()
    }
}

/// Every look that `wrong` has something to say about, one line each.
fn wrong_looks(wrong: impl Fn(&Elsewhere, &Look) -> Option<String>) -> Vec<String> {
    let far = Elsewhere::new();
    looks(&far)
        .iter()
        .filter_map(|look| Some(format!("{}: {}", look.what, wrong(&far, look)?)))
        .collect()
}

#[test]
fn a_look_finds_an_object_that_is_there() {
    let wrong = wrong_looks(|far, look| {
        let body = match look.what {
            "a session's log" => serde_json::json!({
                "schema_version": 1, "workflow": "anchor-far", "template_hash": "x",
                "created_at": "2026-12-01T00:00:00.000Z", "session_id": "sid-far",
                "kind": "anchor",
            })
            .to_string(),
            _ => "{}".to_string(),
        };
        far.s3.put(&look.key, format!("{body}\n").as_bytes());
        let found = (look.found)(far);
        (found != Ok(true)).then(|| format!("{found:?}"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The S3 client asks again for an absent object after a second, so an
/// absent object is looked for in a listing and never fetched (koto#1308).
/// A longer key that starts the same isn't the object.
#[test]
fn a_look_for_an_absent_object_fetches_nothing() {
    let wrong = wrong_looks(|far, look| {
        far.s3.put(&format!("{}.other", look.key), b"x");
        let found = (look.found)(far);
        let gets = far.gets(&look.key);
        (found != Ok(false) || gets != 0).then(|| format!("{found:?} after {gets} GETs"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_look_whose_listing_fails_is_an_error() {
    let wrong = wrong_looks(|far, look| {
        far.s3.fail("LIST", &look.key, 500);
        let found = (look.found)(far);
        let why = format!("listing {} in the bucket failed: ", look.key);
        let said = matches!(&found, Err(e) if e.starts_with(&why));
        (!said).then(|| format!("{found:?}"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_look_whose_listing_is_cut_off_is_an_error() {
    let wrong = wrong_looks(|far, look| {
        // More than one page of longer keys, or there is nothing to cut.
        for n in 0..=1000 {
            far.s3.put(&format!("{}.{n:04}", look.key), b"x");
        }
        far.s3.end_listing(&look.key, true);
        let found = (look.found)(far);
        let why = format!(
            "listing {} in the bucket failed: the listing ended before its last page",
            look.key
        );
        (found != Err(why)).then(|| format!("{found:?}"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A session's log is fetched after the listing that names it. When it's
/// removed between the two it isn't there, and when the fetch fails it
/// couldn't be read.
#[test]
fn a_log_that_is_listed_can_be_gone_or_unreadable_when_it_is_fetched() {
    let read = |set_up: fn(&Elsewhere, &str)| {
        let far = Elsewhere::new();
        let key = far.state_key("anchor-far");
        set_up(&far, &key);
        let found = far.read().map(|seen| seen.is_some());
        assert_ne!(far.gets(&key), 0, "the log was never fetched: {found:?}");
        (found, key)
    };

    let (gone, _) = read(|far, key| far.s3.remove_after("LIST", key, key));
    assert_eq!(gone, Ok(false), "removed after the listing");

    let (failed, key) = read(|far, key| far.s3.fail("GET", key, 500));
    let why = format!("reading {key} from the bucket failed: ");
    assert!(
        matches!(&failed, Err(e) if e.starts_with(&why)),
        "the fetch failed: {failed:?}"
    );
}
