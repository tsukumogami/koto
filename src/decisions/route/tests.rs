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
}

fn p(name: &str) -> Place {
    Place::new("aaaaaaaaaaaaaaaa", name)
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
        Ok(self.successors.get(place).cloned().unwrap_or_default())
    }

    fn locate(&self, name: &str, _near: &[Place]) -> Result<Option<Place>, String> {
        Ok(self.seen.contains_key(&p(name)).then(|| p(name)))
    }

    fn superseded(&self, place: &Place) -> Result<Vec<Place>, String> {
        Ok(self.superseded.get(place).cloned().unwrap_or_default())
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
