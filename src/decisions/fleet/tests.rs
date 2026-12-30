use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;
use crate::engine::types::{AnchorStarted, Event, ANCHOR_STARTED};
use crate::session::fleet::{pointer_key, Listed};

// The cloud store's own tests load it too.
#[allow(clippy::duplicate_mod)]
#[path = "../../../tests/support/fake_s3.rs"]
mod fake_s3;

const PA: &str = "aaaaaaaaaaaaaaaa";
const PB: &str = "bbbbbbbbbbbbbbbb";

/// A bucket held in memory. A key in `failing` fails every read of it, and
/// a listing under a prefix in `failing` fails too.
#[derive(Default)]
struct Mem {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    failing: Vec<String>,
    /// Keys (or listing prefixes) whose reads take this long to answer.
    stalls: Vec<(String, Duration)>,
    /// How long every other read takes to answer.
    latency: Duration,
}

impl Mem {
    fn put(&self, key: &str, bytes: &[u8]) {
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
    }

    /// Wait as a stalled read of `key` would, at most `wait`; an error
    /// when the answer would come later than that.
    fn stall(&self, key: &str, wait: Duration) -> Result<(), String> {
        let stalled = self.stalls.iter().find(|(k, _)| k == key);
        let d = stalled.map_or(self.latency, |(_, d)| *d);
        std::thread::sleep(d.min(wait));
        if d > wait {
            return Err("no answer in time".to_string());
        }
        Ok(())
    }
}

impl FleetBucket for Mem {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        if self.failing.iter().any(|f| f == prefix) {
            return Err("unreachable".to_string());
        }
        Ok(self
            .objects
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| Listed {
                key: k.clone(),
                size: v.len() as u64,
            })
            .collect())
    }

    fn fleet_get(&self, key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
        if self.failing.iter().any(|f| f == key) {
            return Err("unreachable".to_string());
        }
        Ok(self.objects.lock().unwrap().get(key).cloned())
    }

    fn fleet_create(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        let mut objects = self.objects.lock().unwrap();
        if objects.contains_key(key) {
            return Ok(false);
        }
        objects.insert(key.to_string(), bytes.to_vec());
        Ok(true)
    }

    fn fleet_list_within(&self, prefix: &str, wait: Duration) -> Result<Vec<Listed>, String> {
        self.stall(prefix, wait)?;
        self.fleet_list(prefix)
    }

    fn fleet_get_within(
        &self,
        key: &str,
        max: usize,
        wait: Duration,
    ) -> Result<Option<Vec<u8>>, String> {
        self.stall(key, wait)?;
        self.fleet_get(key, max)
    }
}

/// Deadlines short enough for a unit test: 100 ms a request, 400 ms a
/// subtree, 800 ms the listing.
const QUICK: Deadlines = Deadlines {
    request: Duration::from_millis(100),
    subtree: Duration::from_millis(400),
    listing: Duration::from_millis(800),
};

fn quick() -> Walk {
    Walk {
        deadlines: QUICK,
        areas: Vec::new(),
    }
}

fn root(prefix: &str, name: &str) -> Node {
    Node {
        prefix: prefix.to_string(),
        linked_at: prefix.to_string(),
        name: name.to_string(),
        machine: "here".to_string(),
        session_id: Some(format!("sid-{name}")),
        depth: 0,
        kind: SessionKind::Anchor,
        cancelled: false,
        held_by: None,
        absorbed: Vec::new(),
    }
}

/// Plant anchor `name` at `prefix`, dispatched by `dispatcher` at
/// `dispatcher_prefix`, with its pointer under the dispatcher.
fn plant(m: &Mem, prefix: &str, name: &str, dispatcher_prefix: &str, dispatcher: &str) {
    plant_state(m, prefix, name, Some((dispatcher_prefix, dispatcher)));
    plant_pointer(m, dispatcher_prefix, dispatcher, prefix, name, "machine-x");
}

/// Plant workflow `name` at `prefix`, held by `anchor` at
/// `anchor_prefix`: its state, its held-by link and the holds pointer.
fn plant_held(m: &Mem, prefix: &str, name: &str, anchor_prefix: &str, anchor: &str) {
    plant_workflow_state(m, prefix, name);
    m.put(
        &format!("{prefix}/{name}/ctx/koto/links/held-by/{anchor}"),
        br#"{"v":1}"#,
    );
    plant_holds_pointer(m, anchor_prefix, anchor, prefix, name);
}

fn plant_holds_pointer(m: &Mem, ap: &str, anchor: &str, wp: &str, wf: &str) {
    let body = serde_json::json!({
        "v": 1, "holder_session_id": format!("sid-{wf}"), "at": "2026-12-01T00:00:00Z",
    });
    m.put(
        &format!("{}{wp}/{wf}", holds_root(ap, anchor)),
        body.to_string().as_bytes(),
    );
}

fn plant_workflow_state(m: &Mem, prefix: &str, name: &str) {
    let header = serde_json::json!({
        "schema_version": 1, "workflow": name, "template_hash": "x",
        "created_at": "2026-12-01T00:00:00.000Z", "session_id": format!("sid-{name}"),
    });
    m.put(
        &format!("{prefix}/{name}/{}", state_file_name(name)),
        format!("{header}\n").as_bytes(),
    );
}

fn plant_state(m: &Mem, prefix: &str, name: &str, record: Option<(&str, &str)>) {
    let header = serde_json::json!({
        "schema_version": 1, "workflow": name, "template_hash": "x",
        "created_at": "2026-12-01T00:00:00.000Z", "session_id": format!("sid-{name}"),
        "kind": "anchor",
    });
    let event = Event {
        seq: 1,
        timestamp: "2026-12-01T00:00:00.000Z".to_string(),
        event_type: ANCHOR_STARTED.to_string(),
        payload: EventPayload::AnchorStarted(AnchorStarted {
            source: "startup".to_string(),
            harness_session: name.to_string(),
            opened: "new".to_string(),
            process: None,
            workspace: None,
            transcript: None,
            predecessor: None,
            reason: None,
            dispatched_by: record.map(|(_, d)| d.to_string()),
            dispatcher_prefix: record.map(|(p, _)| p.to_string()),
            origin: None,
        }),
        idempotency_hash: None,
    };
    let log = format!("{header}\n{}\n", serde_json::to_string(&event).unwrap());
    m.put(
        &format!("{prefix}/{name}/{}", state_file_name(name)),
        log.as_bytes(),
    );
}

fn plant_pointer(m: &Mem, dp: &str, d: &str, cp: &str, c: &str, machine: &str) {
    let body = serde_json::json!({
        "v": 1, "holder_session_id": format!("sid-{c}"), "machine": machine,
        "at": "2026-12-01T00:00:00Z",
    });
    m.put(
        &pointer_key(dp, d, cp, c).unwrap(),
        body.to_string().as_bytes(),
    );
}

fn names(tree: &Tree) -> Vec<&str> {
    tree.nodes.iter().map(|n| n.name.as_str()).collect()
}

#[test]
fn the_walk_goes_down_level_by_level_across_prefixes() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-b1", PA, "anchor-a");
    plant(&m, PA, "anchor-c", PB, "anchor-b1");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a", "anchor-b1", "anchor-c"]);
    assert_eq!(tree.nodes[2].depth, 2);
    assert_eq!(tree.nodes[1].machine, "machine-x");
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn a_pointer_the_childs_record_doesnt_back_is_ignored() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    // The child's record names another dispatcher.
    plant_state(&m, PB, "anchor-b", Some((PA, "anchor-other")));
    plant_pointer(&m, PA, "anchor-a", PB, "anchor-b", "m");
    // The child's record names the right name under another prefix.
    plant_state(&m, PB, "anchor-c", Some((PB, "anchor-a")));
    plant_pointer(&m, PA, "anchor-a", PB, "anchor-c", "m");
    // The holder id differs from the child's header.
    plant_state(&m, PB, "anchor-d", Some((PA, "anchor-a")));
    m.put(
        &pointer_key(PA, "anchor-a", PB, "anchor-d").unwrap(),
        br#"{"v":1,"holder_session_id":"someone-else","machine":"m","at":"x"}"#,
    );
    // The child is gone.
    plant_pointer(&m, PA, "anchor-a", PB, "anchor-gone", "m");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a"]);
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn a_cycle_is_visited_once_and_the_walk_ends() {
    let m = Mem::default();
    plant(&m, PA, "anchor-a", PB, "anchor-b");
    plant(&m, PB, "anchor-b", PA, "anchor-a");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a", "anchor-b"]);
}

#[test]
fn a_pointer_that_fails_validation_is_named_unread() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    let base = dispatched_root(PA, "anchor-a");
    m.put(&format!("{base}NOTHEX/anchor-x"), b"{}");
    m.put(&format!("{base}{PB}/anchor\u{1b}y"), b"{}");
    m.put(&format!("{base}{PB}/anchor-z"), b"not json");
    m.put(
        &format!("{base}{PB}/anchor-w"),
        &vec![b' '; MAX_POINTER_BYTES + 1],
    );
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a"]);
    let mut reasons: Vec<&str> = tree.unread.iter().map(|u| u.reason.as_str()).collect();
    reasons.sort();
    let mut want = vec![
        reasons::KEY_PREFIX,
        reasons::KEY_CONTROL,
        reasons::BODY_SIZE,
        reasons::BODY_JSON,
    ];
    want.sort();
    assert_eq!(reasons, want);
    for u in &tree.unread {
        assert_eq!(u.machine, MACHINE_NOT_KNOWN);
        assert!(!u.part.is_empty());
        assert!(!u.part.chars().any(char::is_control), "{u:?}");
    }
}

#[test]
fn a_listing_that_fails_names_the_nodes_children_unread() {
    let m = Mem {
        failing: vec![dispatched_root(PA, "anchor-a")],
        ..Default::default()
    };
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(tree.unread.len(), 1);
    assert_eq!(tree.unread[0].machine, MACHINE_NOT_KNOWN);
    assert_eq!(tree.unread[0].part, format!("children of {PA}/anchor-a"));
}

#[test]
fn a_child_whose_state_cant_be_read_is_named_with_its_pointers_machine() {
    let m = Mem {
        failing: vec![format!("{PB}/anchor-b/{}", state_file_name("anchor-b"))],
        ..Default::default()
    };
    plant(&m, PB, "anchor-b", PA, "anchor-a");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a"]);
    assert_eq!(tree.unread.len(), 1);
    assert_eq!(tree.unread[0].machine, "machine-x");
    assert_eq!(tree.unread[0].part, format!("{PB}/anchor-b"));
}

#[test]
fn workflows_are_reached_through_each_anchors_holds_pointers() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-b", PA, "anchor-a");
    plant_held(&m, PB, "wf-1", PB, "anchor-b");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a", "anchor-b", "wf-1"]);
    let wf = &tree.nodes[2];
    assert_eq!(wf.held_by.as_deref(), Some("anchor-b"));
    assert_eq!(wf.machine, "machine-x");
    assert_eq!(wf.depth, 1);
    assert_eq!(wf.kind, SessionKind::Ordinary);
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn an_anchor_a_held_workflow_dispatched_is_reached_with_what_it_holds() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant_held(&m, PA, "boss", PA, "anchor-a");
    plant(&m, PB, "anchor-b", PA, "boss");
    plant_held(&m, PB, "lane", PB, "anchor-b");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a", "boss", "anchor-b", "lane"]);
    assert_eq!(tree.nodes[2].depth, 1);
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn a_held_workflow_whose_children_cant_be_listed_is_named_unread() {
    let m = Mem {
        failing: vec![dispatched_root(PA, "boss")],
        ..Mem::default()
    };
    plant_state(&m, PA, "anchor-a", None);
    plant_held(&m, PA, "boss", PA, "anchor-a");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a", "boss"]);
    assert_eq!(tree.unread.len(), 1, "{:?}", tree.unread);
    assert_eq!(tree.unread[0].part, format!("children of {PA}/boss"));
}

#[test]
fn a_session_reached_on_two_ways_or_in_a_circle_is_visited_once() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant_held(&m, PA, "boss", PA, "anchor-a");
    plant(&m, PB, "anchor-b", PA, "boss");
    // The anchor the run dispatched holds that same run too.
    plant_holds_pointer(&m, PB, "anchor-b", PA, "boss");
    m.put(&format!("{PA}/boss/ctx/koto/links/held-by/anchor-b"), b"{}");
    // Both anchors hold one more workflow.
    plant_held(&m, PB, "lane", PB, "anchor-b");
    plant_holds_pointer(&m, PA, "anchor-a", PB, "lane");
    m.put(&format!("{PB}/lane/ctx/koto/links/held-by/anchor-a"), b"{}");
    let tree = walk(&m, root(PA, "anchor-a"));
    let mut seen = names(&tree);
    seen.sort();
    assert_eq!(seen, vec!["anchor-a", "anchor-b", "boss", "lane"]);
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn a_holds_pointer_the_workflow_doesnt_back_is_ignored() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    // No held-by link in the workflow.
    plant_workflow_state(&m, PA, "wf-unlinked");
    plant_holds_pointer(&m, PA, "anchor-a", PA, "wf-unlinked");
    // A holder id the workflow's header doesn't carry.
    plant_held(&m, PA, "wf-other", PA, "anchor-elsewhere");
    m.put(
        &format!("{}{PA}/wf-other", holds_root(PA, "anchor-a")),
        br#"{"v":1,"holder_session_id":"someone-else","at":"x"}"#,
    );
    // A workflow that is gone.
    plant_holds_pointer(&m, PA, "anchor-a", PA, "wf-gone");
    let tree = walk(&m, root(PA, "anchor-a"));
    assert_eq!(names(&tree), vec!["anchor-a"]);
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
}

#[test]
fn the_walk_reads_each_members_decisions_when_asked() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-b", PA, "anchor-a");
    plant_held(&m, PB, "wf-1", PB, "anchor-b");
    m.put(&format!("{PB}/wf-1/ctx/koto/decisions/0001"), b"{}");
    let opts = Walk {
        areas: vec!["koto/decisions".to_string()],
        ..Walk::default()
    };
    let tree = walk_with(&m, root(PA, "anchor-a"), &opts);
    let objects = &tree.objects[&(PB.to_string(), "wf-1".to_string())];
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].0, "koto/decisions/0001");
    // The position's own decisions are read by the caller, not the walk.
    assert!(!tree
        .objects
        .contains_key(&(PA.to_string(), "anchor-a".to_string())));
}

#[test]
fn a_subtree_past_the_depth_cap_is_named_with_the_cap() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-0", None);
    for i in 1..=MAX_DEPTH + 1 {
        plant(
            &m,
            PA,
            &format!("anchor-{i}"),
            PA,
            &format!("anchor-{}", i - 1),
        );
    }
    let tree = walk(&m, root(PA, "anchor-0"));
    assert_eq!(tree.nodes.len(), MAX_DEPTH + 1);
    assert_eq!(tree.unread.len(), 1, "{:?}", tree.unread);
    assert!(tree.unread[0].reason.contains("depth cap"));
    assert_eq!(
        tree.unread[0].part,
        format!("children of {PA}/anchor-{MAX_DEPTH}")
    );
}

#[test]
fn pointers_past_the_fan_out_cap_are_named_with_the_cap() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    let base = dispatched_root(PA, "anchor-a");
    for i in 0..MAX_FANOUT + 3 {
        // Keys that fail validation cost no read, so the test stays quick.
        m.put(&format!("{base}NOTHEX/anchor-{i:04}"), b"{}");
    }
    let tree = walk(&m, root(PA, "anchor-a"));
    let capped: Vec<&Unread> = tree
        .unread
        .iter()
        .filter(|u| u.reason.contains("fan-out cap"))
        .collect();
    assert_eq!(capped.len(), 3, "{:?}", tree.unread);
    assert_eq!(tree.unread.len(), MAX_FANOUT + 3);
}

#[test]
fn a_stalled_read_is_named_and_its_siblings_still_come_back() {
    let state = format!("{PB}/anchor-slow/{}", state_file_name("anchor-slow"));
    let m = Mem {
        stalls: vec![(state, Duration::from_secs(5))],
        ..Default::default()
    };
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-slow", PA, "anchor-a");
    plant(&m, PB, "anchor-fast", PA, "anchor-a");
    let started = Instant::now();
    let tree = walk_with(&m, root(PA, "anchor-a"), &quick());
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "waited past the request deadline"
    );
    assert_eq!(names(&tree), vec!["anchor-a", "anchor-fast"]);
    assert_eq!(tree.unread.len(), 1, "{:?}", tree.unread);
    assert_eq!(tree.unread[0].machine, "machine-x");
    assert_eq!(tree.unread[0].part, format!("{PB}/anchor-slow"));
}

#[test]
fn a_subtree_stops_at_its_deadline_and_is_named() {
    // A chain below anchor-b0 whose children listings each answer just
    // inside the request deadline, one after another, so only the
    // subtree's deadline ends them.
    let slow = Duration::from_millis(90);
    let m = Mem {
        stalls: (0..6)
            .map(|i| (dispatched_root(PB, &format!("anchor-b{i}")), slow))
            .collect(),
        ..Default::default()
    };
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-b0", PA, "anchor-a");
    for i in 1..6 {
        plant(
            &m,
            PB,
            &format!("anchor-b{i}"),
            PB,
            &format!("anchor-b{}", i - 1),
        );
    }
    // A sibling subtree with nothing slow.
    plant(&m, PB, "anchor-c", PA, "anchor-a");
    let opts = Walk {
        deadlines: Deadlines {
            request: Duration::from_millis(100),
            subtree: Duration::from_millis(250),
            listing: Duration::from_secs(5),
        },
        areas: vec!["koto/decisions".to_string()],
    };
    let started = Instant::now();
    let tree = walk_with(&m, root(PA, "anchor-a"), &opts);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(names(&tree).contains(&"anchor-c"));
    assert!(
        tree.objects
            .contains_key(&(PB.to_string(), "anchor-c".to_string())),
        "the sibling's read was held up"
    );
    let cut: Vec<&Unread> = tree
        .unread
        .iter()
        .filter(|u| u.reason.contains("subtree"))
        .collect();
    assert!(!cut.is_empty(), "{:?}", tree.unread);
    for u in &tree.unread {
        assert!(!u.machine.is_empty() && !u.part.is_empty() && !u.reason.is_empty());
    }
    assert!(!names(&tree).contains(&"anchor-b5"), "{:?}", names(&tree));
}

#[test]
fn the_listing_stops_at_its_deadline_and_names_everything_not_read() {
    // More stalled pointers than the workers can wait out before the
    // listing's deadline.
    let base = dispatched_root(PA, "anchor-a");
    let n = LEVEL_WORKERS * 12;
    let keys: Vec<String> = (0..n)
        .map(|i| format!("{base}{PB}/anchor-s{i:03}"))
        .collect();
    let m = Mem {
        stalls: keys
            .iter()
            .map(|k| (k.clone(), Duration::from_secs(5)))
            .collect(),
        ..Default::default()
    };
    plant_state(&m, PA, "anchor-a", None);
    for i in 0..n {
        plant(&m, PB, &format!("anchor-s{i:03}"), PA, "anchor-a");
    }
    let started = Instant::now();
    let tree = walk_with(&m, root(PA, "anchor-a"), &quick());
    let took = started.elapsed();
    assert!(
        took < QUICK.listing + Duration::from_millis(300),
        "took {took:?}"
    );
    assert_eq!(names(&tree), vec!["anchor-a"]);
    // Every child is named once, by the request deadline or the
    // listing's, with no pointer read and so no machine known.
    assert_eq!(tree.unread.len(), n, "{:?}", tree.unread);
    assert!(tree
        .unread
        .iter()
        .any(|u| u.reason.contains("listing passed")));
    for u in &tree.unread {
        assert_eq!(u.machine, MACHINE_NOT_KNOWN);
    }
}

/// A position with `n` children, every read of the bucket taking 50 ms.
fn wide(n: usize) -> Mem {
    let m = Mem {
        latency: Duration::from_millis(50),
        ..Default::default()
    };
    plant_state(&m, PA, "anchor-a", None);
    for i in 0..n {
        plant(&m, PB, &format!("anchor-w{i:03}"), PA, "anchor-a");
    }
    m
}

#[test]
fn time_a_subtree_spends_queued_isnt_charged_to_it() {
    // Each child needs 200 ms of reads, and waits about 1.5 s
    // between its first two and its last two while every sibling's first
    // two run: longer than a subtree gets, which is itself far more than the
    // reads need, so a slow machine doesn't fail it.
    let n = LEVEL_WORKERS * 15;
    let opts = Walk {
        deadlines: Deadlines {
            request: Duration::from_secs(2),
            subtree: Duration::from_secs(1),
            listing: Duration::from_secs(60),
        },
        areas: Vec::new(),
    };
    let started = Instant::now();
    let tree = walk_with(&wide(n), root(PA, "anchor-a"), &opts);
    assert!(
        started.elapsed() > Duration::from_secs(2),
        "the children never queued, so this shows nothing"
    );
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
    assert_eq!(tree.nodes.len(), n + 1);
}

#[test]
fn reads_queued_past_the_listing_deadline_are_cut_there() {
    // The same tree with a listing deadline its queue outlasts: a clock
    // that stops while a subtree waits never carries the walk past it.
    let n = LEVEL_WORKERS * 10;
    let listing = Duration::from_millis(600);
    let opts = Walk {
        deadlines: Deadlines {
            request: Duration::from_millis(500),
            subtree: Duration::from_secs(30),
            listing,
        },
        areas: Vec::new(),
    };
    let started = Instant::now();
    let tree = walk_with(&wide(n), root(PA, "anchor-a"), &opts);
    let took = started.elapsed();
    // Uncut, the reads take two seconds.
    assert!(took < listing + Duration::from_millis(900), "took {took:?}");
    // Every child is either reached or named. The first two reads of each
    // take the whole listing, so no child's own children are read, and
    // each one reached has them named.
    for i in 0..n {
        let name = format!("anchor-w{i:03}");
        let named = |part: String| tree.unread.iter().any(|u| u.part == part);
        let child = format!("{PB}/{name}");
        let reached = names(&tree).contains(&name.as_str());
        assert!(
            reached || named(child.clone()),
            "{name} is neither reached nor named"
        );
        assert!(
            !reached || named(format!("children of {child}")),
            "{name}'s children weren't read and aren't named"
        );
    }
    assert!(tree
        .unread
        .iter()
        .any(|u| u.reason.contains("listing passed")));
}

#[test]
fn a_callers_deadline_only_ever_lengthens_the_walks() {
    let secs = Duration::from_secs;
    for short in [0, 1, 5, 20, 25] {
        assert_eq!(Deadlines::within(secs(short)), DEADLINES, "{short} s");
    }
    assert_eq!(
        Deadlines::within(secs(250)),
        Deadlines {
            request: secs(30),
            subtree: secs(200),
            listing: secs(200),
        }
    );
    for passed in 1..=120 {
        let d = Deadlines::within(secs(passed));
        assert!(d.request >= DEADLINES.request, "{passed} s");
        assert!(d.subtree >= DEADLINES.subtree, "{passed} s");
        assert!(d.listing >= DEADLINES.listing, "{passed} s");
        assert_eq!(d == DEADLINES, passed < 27, "{passed} s");
        // The lookups after a lengthened walk get time of their own and
        // stop with some left to answer in.
        if let Some(lookups) = d.lookups() {
            assert!(d.listing + secs(2) < lookups, "{passed} s");
            assert!(lookups + secs(2) < secs(passed), "{passed} s");
        }
    }
    assert_eq!(DEADLINES.lookups(), None);
    // A deadline is read off a running clock, and a reason still shows it
    // in whole seconds.
    let ran = Deadlines::within(Duration::from_millis(299_873));
    assert_eq!(ran.listing, secs(239));
    assert_eq!(Deadlines::within(secs(3600)).request, secs(60));
    // The most seconds the flag takes still make a clock.
    let most = Deadlines::within(secs(u64::MAX));
    assert!(Clock::start(most).cut().is_none());
    let just_past = Deadlines::within(Duration::from_millis(25_001));
    assert!(just_past.request >= DEADLINES.request);
    assert!(just_past.subtree >= DEADLINES.subtree);
}

// ===== The sessions below the position on this host =====

/// A workflow session in `store` holding just a header.
fn local_session(store: &crate::session::local::LocalBackend, name: &str) {
    use crate::session::SessionBackend;
    let mut h: crate::engine::types::StateFileHeader = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    h.session_id = format!("id-{name}");
    store.create(name).unwrap();
    store.append_header(name, &h).unwrap();
}

#[test]
fn the_sessions_below_the_position_are_read_without_asking_the_bucket() {
    use crate::session::cloud::test_support::{cloud_backend_at, serve};
    use crate::session::links::{self, LinkHints, LinkKind};

    let tmp = tempfile::TempDir::new().unwrap();
    let endpoint = serve(Vec::new());
    let cloud = cloud_backend_at(&tmp.path().join("sessions"), endpoint.url.clone());
    let store = cloud.local();
    // coord dispatched w1, w1 dispatched w2, and w3 hangs off another
    // coordinator.
    for name in ["coord", "other", "w1", "w2", "w3"] {
        local_session(store, name);
    }
    for (session, peer) in [("w1", "coord"), ("w2", "w1"), ("w3", "other")] {
        links::write_link(
            store,
            session,
            LinkKind::DispatchedBy,
            peer,
            &LinkHints::default(),
        )
        .unwrap();
    }
    let before = endpoint.requests().len();

    let backend = Backend::Cloud(cloud);
    let sessions = read::local_sessions(&backend);
    let below = local_below(&backend, &sessions, &BTreeMap::new(), "coord");

    assert_eq!(
        below.into_iter().collect::<Vec<_>>(),
        vec!["w1".to_string(), "w2".to_string()]
    );
    // Every link was read from the local copies: the walk over the local
    // store sent nothing to the bucket, where each session would cost a
    // listing of its own.
    let asked: Vec<String> = endpoint.requests()[before..]
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    assert!(
        asked.is_empty(),
        "the below walk must read local copies only, but it asked the bucket: {asked:?}"
    );
}

/// The search for a raiser the walk never placed stops at the lookups'
/// limit and names it, where trying all of these prefixes takes most of a
/// minute.
#[test]
fn the_search_for_a_raiser_with_no_known_place_stops_at_the_limit() {
    use crate::session::cloud::test_support::cloud_backend_at;
    use questions::QuestionHost;

    let tmp = tempfile::TempDir::new().unwrap();
    let s3 = fake_s3::FakeS3::start("test-bucket");
    let cloud = cloud_backend_at(&tmp.path().join("sessions"), s3.endpoint());
    let backend = Backend::Cloud(cloud);
    s3.set_latency(Duration::from_millis(100));
    let placed = questions::Placed {
        backend: &backend,
        near: (0..40)
            .map(|i| crate::decisions::route::Place::new(format!("{i:016x}"), format!("w{i}")))
            .collect(),
    };
    let started = Instant::now();
    let limit = Some(started + Duration::from_secs(1));
    let timed = Timed::new(placed, BTreeMap::new(), limit);
    assert!(timed.raiser_tree("nowhere").is_none());
    let took = started.elapsed();
    assert!(took < Duration::from_secs(4), "took {took:?}");
    assert_eq!(
        timed.missed.into_inner(),
        BTreeMap::from([(
            "nowhere".to_string(),
            "the read's deadline left no time to look for it".to_string()
        )])
    );
}

/// Once no prefix holds the raiser, the search follows the places' pointers
/// one by one, and stops at the limit between two of those too.
#[test]
fn the_search_for_a_raiser_stops_at_the_limit_among_the_pointers() {
    use crate::session::cloud::test_support::{cloud_backend_under, PREFIX};
    use questions::QuestionHost;

    let tmp = tempfile::TempDir::new().unwrap();
    let s3 = fake_s3::FakeS3::start("test-bucket");
    let cloud = cloud_backend_under(&tmp.path().join("sessions"), s3.endpoint(), PREFIX);
    let backend = Backend::Cloud(cloud);
    s3.set_latency(Duration::from_millis(250));
    // Every place shares the workspace's own prefix, so one lookup for the
    // session is all that comes before the 60 listings.
    let placed = questions::Placed {
        backend: &backend,
        near: (0..60)
            .map(|i| crate::decisions::route::Place::new(PREFIX, format!("w{i}")))
            .collect(),
    };
    let started = Instant::now();
    let limit = Some(started + Duration::from_secs(4));
    let timed = Timed::new(placed, BTreeMap::new(), limit);
    assert!(timed.raiser_tree("nowhere").is_none());
    let took = started.elapsed();
    assert!(took < Duration::from_secs(9), "took {took:?}");
    assert_eq!(
        timed.missed.into_inner()["nowhere"],
        "the read's deadline left no time to look for it"
    );
    let requests = s3.requests();
    let listed = requests
        .iter()
        .filter_map(|r| r.list_prefix.as_ref())
        .filter(|p| p.contains("/koto/dispatched/"))
        .count();
    assert!((1..60).contains(&listed), "{listed} places listed");
}

/// Seal the log of `name` at `prefix` with a replace that kept the name,
/// and plant its successor `new_sid` under its synthetic prefix, holding
/// `extra` beside its log. The successor's place.
fn replace_at(m: &Mem, prefix: &str, name: &str, new_sid: &str, extra: &[&str]) -> String {
    use crate::session::replace::cloud::synthetic_prefix;
    let key = format!("{prefix}/{name}/{}", state_file_name(name));
    let old = String::from_utf8(m.objects.lock().unwrap()[&key].clone()).unwrap();
    let old_sid = format!("sid-{name}");
    let live = synthetic_prefix(new_sid);
    let root = serde_json::json!({"prefix": prefix, "name": name});
    let place = |p: &str| crate::engine::types::SessionPlace {
        prefix: p.to_string(),
        name: name.to_string(),
    };
    let seal = serde_json::to_string(&Event {
        seq: old.lines().count() as u64,
        timestamp: "2026-12-02T00:00:00.000Z".to_string(),
        event_type: "session_superseded".to_string(),
        payload: EventPayload::SessionSuperseded {
            by: name.to_string(),
            by_session_id: new_sid.to_string(),
            actor: Default::default(),
            at: "2026-12-02T00:00:00.000Z".to_string(),
            replaced: true,
            place: Some(place(&live)),
            root: Some(place(prefix)),
            attempt: None,
            package: Some("sha256:aa".to_string()),
        },
        idempotency_hash: None,
    })
    .unwrap();
    m.put(&key, format!("{old}{seal}\n").as_bytes());
    let mut header: serde_json::Value = serde_json::from_str(old.lines().next().unwrap()).unwrap();
    header["session_id"] = new_sid.into();
    header["root"] = root;
    header["absorbed"] = serde_json::json!([{"name": name, "session_id": old_sid,
        "kind": "replaced", "package": "sha256:aa"}]);
    m.put(
        &format!("{live}/{name}/{}", state_file_name(name)),
        format!("{header}\n").as_bytes(),
    );
    for k in extra {
        m.put(&format!("{live}/{name}/{k}"), b"{}");
    }
    live
}

#[test]
fn a_replaced_child_or_held_workflow_is_reached_at_its_live_session() {
    let m = Mem::default();
    plant_state(&m, PA, "anchor-a", None);
    plant(&m, PB, "anchor-b", PA, "anchor-a");
    plant_held(&m, PB, "wf", PA, "anchor-a");
    let b = replace_at(&m, PB, "anchor-b", "sid-b2", &[]);
    let wf = replace_at(&m, PB, "wf", "sid-wf2", &[]);

    let tree = walk(&m, root(PA, "anchor-a"));
    assert!(tree.unread.is_empty(), "{:?}", tree.unread);
    let at = |name: &str| tree.nodes.iter().find(|n| n.name == name).unwrap();
    assert_eq!(at("anchor-b").prefix, b);
    assert_eq!(at("anchor-b").session_id.as_deref(), Some("sid-b2"));
    assert_eq!(at("wf").prefix, wf);
    // Its links stay where the pointers name them.
    assert_eq!(at("anchor-b").linked_at, PB);
    assert_eq!(at("wf").linked_at, PB);
    assert_eq!(at("wf").session_id.as_deref(), Some("sid-wf2"));

    // A successor that doesn't check out is named unread, not taken.
    let key = format!("{b}/anchor-b/{}", state_file_name("anchor-b"));
    m.put(
        &key,
        br#"{"schema_version":1,"workflow":"anchor-b","session_id":"sid-x"}
"#,
    );
    let tree = walk(&m, root(PA, "anchor-a"));
    assert!(
        names(&tree).iter().all(|n| *n != "anchor-b"),
        "{:?}",
        tree.nodes
    );
    assert_eq!(tree.unread.len(), 1, "{:?}", tree.unread);
    assert!(
        tree.unread[0].reason.contains("replaced"),
        "{:?}",
        tree.unread
    );
}

/// Either the close marker or the close session settles whether an anchor
/// closed; a failed read of one counts only when the other doesn't.
#[test]
fn a_close_check_fails_only_when_nothing_else_settles_it() {
    let node = root(PA, "n");
    let marker = fleet::closed_key(PA, "n");
    let session = format!("{PA}/n-closed/{}", state_file_name("n-closed"));
    let body = |id: &str| {
        format!(
            r#"{{"v":{},"anchor_session_id":"{id}","machine":"m","at":"t"}}"#,
            fleet::POINTER_VERSION
        )
    };
    // `None` is a check that didn't answer.
    let check = |stored: &[(&str, &str)], failing: &[&str]| {
        let m = Mem {
            failing: failing.iter().map(|k| k.to_string()).collect(),
            ..Mem::default()
        };
        for (key, bytes) in stored {
            m.put(key, bytes.as_bytes());
        }
        closed_in_bucket(&m, &node, &Clock::start(QUICK)).ok()
    };
    let (own, other) = (body("sid-n"), body("sid-another"));

    assert_eq!(check(&[], &[]), Some(false));
    assert_eq!(check(&[(&marker, &own)], &[]), Some(true));
    assert_eq!(check(&[(&marker, &other)], &[]), Some(false));
    assert_eq!(check(&[(&session, "{}")], &[]), Some(true));
    // A longer key under the same listing prefix isn't the marker.
    assert_eq!(check(&[(&format!("{marker}-x"), &own)], &[]), Some(false));

    assert_eq!(check(&[(&session, "{}")], &[&marker]), Some(true));
    assert_eq!(check(&[(&marker, &own)], &[&session]), Some(true));
    assert_eq!(check(&[], &[&marker]), None);
    assert_eq!(check(&[], &[&session]), None);
}

#[test]
fn a_position_names_what_its_listing_couldnt_take() {
    let record = |area, name: &str, bytes| store::Found {
        area,
        name: name.to_string(),
        bytes,
    };
    let failed = || Some(Err("HTTP 503".to_string()));
    let mut listing = store::Listing {
        found: vec![
            record(store::Area::Decisions, "000000000001", Some(Ok(vec![]))),
            record(store::Area::Decisions, "000000000002", failed()),
            record(
                store::Area::Aimed("q".to_string()),
                "000000000003",
                failed(),
            ),
        ],
        problem: None,
    };
    let named = |l: &store::Listing| -> Vec<(String, String)> {
        read_session(
            l.clone(),
            &[],
            "here",
            || "p/top".to_string(),
            |l| read_listed_owned("top", l, OwnIds::default),
        )
        .unread
        .into_iter()
        .map(|u| (u.part, u.reason))
        .collect()
    };
    let pair = |part: &str, reason: &str| (part.to_string(), reason.to_string());
    assert_eq!(
        named(&listing),
        [
            pair("decision 000000000001 of p/top", "body doesn't parse"),
            pair("decision 000000000002 of p/top", "HTTP 503"),
            pair(
                "record 000000000003 of p/top aimed at a question of q",
                "HTTP 503"
            ),
        ]
    );

    // A listing that failed names the session whole, and what it still
    // found is read and named as before.
    let found = named(&listing);
    listing.problem = Some("can't be listed".to_string());
    let whole = pair("p/top", "can't be listed");
    assert_eq!(named(&listing), [vec![whole], found].concat());

    // Whatever characters the bucket holds, none reaches a terminal raw.
    let raw = "a\u{1b}[31m\u{202e}b";
    let escaped = "a\\u{1b}[31m\\u{202e}b";
    let why = || Some(Err(format!("can't read '{raw}'")));
    let odd = store::Listing {
        found: vec![
            record(store::Area::Decisions, raw, why()),
            record(store::Area::Aimed(raw.to_string()), raw, why()),
        ],
        problem: None,
    };
    let reason = format!("can't read '{escaped}'");
    assert_eq!(
        named(&odd),
        [
            pair(&format!("decision {escaped} of p/top"), &reason),
            pair(
                &format!("record {escaped} of p/top aimed at a question of {escaped}"),
                &reason
            ),
        ]
    );

    // A replaced session's decisions are read in its successor.
    listing.problem = Some(crate::decisions::REPLACED_PROBLEM.to_string());
    assert_eq!(named(&listing), []);
}

/// A question of session `sid-top`, as its recorder stores it.
fn question(id: &str) -> Vec<u8> {
    let seen = |value: &str| serde_json::json!({"value": value, "source": "observed"});
    serde_json::to_vec(&serde_json::json!({
        "v": 1, "id": id, "session": {"id": "sid-top", "name": "top"},
        "time": "2026-12-24T00:00:00.000Z", "state": "", "log_seq": 1,
        "kind": "escalate", "outcome": "escalated",
        "subject": {"recipient": "person:owner", "text": "which way?"},
        "decider": {
            "kind": "session", "session": seen("top"), "harness": seen(""),
            "anchor": seen(""), "agent": seen("unknown"), "defaulted": false,
        },
        "authority": {
            "kind": "dispatch", "level": null, "grants": [], "source": "handed",
            "dispatcher": "none", "run_mode": seen("unknown"),
        },
        "chain": {"links": [], "incomplete": false},
    }))
    .unwrap()
}

fn owned() -> OwnIds {
    OwnIds {
        header: Some("sid-top".to_string()),
        ..OwnIds::default()
    }
}

#[test]
fn what_a_session_holds_unread_is_named_beside_the_records_that_read() {
    let object = |key: &str, bytes: &[u8]| (key.to_string(), Ok(bytes.to_vec()));
    let (one, two) = ("000000000001", "000000000002");
    // Whole but for a kind and an outcome this koto doesn't know.
    let mut later: serde_json::Value = serde_json::from_slice(&question("000000000003")).unwrap();
    later["kind"] = "a later kind".into();
    later["outcome"] = "a later outcome".into();
    let later = serde_json::to_vec(&later).unwrap();
    let objects = vec![
        object(&format!("koto/decisions/{one}"), &question(one)),
        object("koto/decisions/nested/entry", b"{}"),
        object("koto/decisions/notes", b"{}"),
        object(&format!("koto/decisions/{two}"), b"{\"secret\": \"words"),
        object("koto/aimed/q/000000000003", &later),
        object("koto/aimed/q/000000000004", b"[]"),
    ];
    let read = read_remote("top", objects.clone(), owned(), "there", "p/top");
    let good = read
        .entries
        .iter()
        .filter(|e| matches!(e, Entry::Decision(b) if b.id == one));
    assert_eq!(good.count(), 1);
    let parts: Vec<&str> = read.unread.iter().map(|u| u.part.as_str()).collect();
    assert_eq!(
        parts,
        [
            "entry koto/decisions/nested/entry of p/top",
            "decision notes of p/top",
            "decision 000000000002 of p/top",
            "record 000000000004 of p/top aimed at a question of q",
        ]
    );
    assert!(read.unread.iter().all(|u| u.machine == "there"));
    assert!(read.unread.iter().all(|u| !u.reason.contains("words")));
    // A whole record of a kind koto doesn't know isn't damaged: whether it
    // counts is for the read of the question it is aimed at.
    let odd: Vec<&str> = read.odd.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(odd, ["000000000003"]);
    assert!(read.odd[0].why.contains("kind or outcome"));

    // What a replace left behind is no part unread, whatever else is there.
    let mut left = objects;
    left.push(object(crate::decisions::REPLACED_MARKER, b"{}"));
    let read = read_remote("top", left, owned(), "there", "p/top");
    assert!(read.unread.is_empty() && read.odd.is_empty());
}

#[test]
fn a_session_of_a_members_name_at_another_place_is_named_unread() {
    let at = |prefix: &str, id: Option<&str>| Node {
        session_id: id.map(str::to_string),
        ..root(prefix, "twin")
    };
    let cases = [
        (Some("one"), Some("two"), reasons::OTHER_SESSION),
        (Some("one"), Some("one"), reasons::ANOTHER_COPY),
        (Some("one"), None, reasons::ANOTHER_COPY),
        (None, None, reasons::ANOTHER_COPY),
        (Some(""), Some(""), reasons::ANOTHER_COPY),
    ];
    for (member, reached, reason) in cases {
        // The name is a member already, or the same walk reached it twice.
        for member_before in [true, false] {
            let mut members = Members::default();
            let mut tree = Tree {
                nodes: vec![root(PA, "top")],
                ..Tree::default()
            };
            if member_before {
                members.names.insert("twin".to_string());
                members.nodes.push(at(PA, member));
            } else {
                tree.nodes.push(at(PA, member));
            }
            tree.nodes.push(at(PB, reached));
            members.take_below(tree, 1, |_| Moved::No);

            let twins = members.nodes.iter().filter(|n| n.name == "twin");
            let places: Vec<&str> = twins.map(|n| n.prefix.as_str()).collect();
            assert_eq!(places, [PA], "{member:?} {reached:?}");
            let named = Unread::new("here", format!("{PB}/twin"), reason);
            assert_eq!(members.unread, [named], "{member:?} {reached:?}");
        }
    }
}

#[test]
fn a_source_an_import_left_behind_isnt_named_beside_the_copy_that_is_read() {
    const PC: &str = "cccccccccccccccc";
    let at = |prefix: &str| Node {
        session_id: Some(format!("id-{prefix}")),
        ..root(prefix, "twin")
    };
    let marked = |m: &Mem, from: &str, to: &str| {
        let target = serde_json::json!({
            "session": "twin", "session_id": format!("id-{to}"), "prefix": to,
        });
        let marker = serde_json::json!({"schema": 1, "target": target});
        m.put(
            &format!("{from}/twin/migrated.json"),
            marker.to_string().as_bytes(),
        );
    };
    // Where the copies are, in the order they were reached, the markers, the
    // place that is read and those named unread. The first copy is a member
    // from before in half the runs.
    type Case<'a> = (
        &'a [&'a str],
        &'a [(&'a str, &'a str)],
        &'a str,
        &'a [&'a str],
    );
    let cases: [Case<'_>; 5] = [
        (&[PA, PB], &[(PB, PA)], PA, &[]),
        // Imported twice, and both sources are still there.
        (&[PA, PB, PC], &[(PC, PB), (PB, PA)], PA, &[]),
        // The import went somewhere else, or a third copy is no source.
        (&[PA, PB], &[(PB, PC)], PA, &[PB]),
        (&[PA, PB, PC], &[(PB, PA)], PA, &[PC]),
        // The source was reached first.
        (&[PA, PB], &[(PA, PB)], PB, &[]),
    ];
    let run_on = |m: Mem, places: &[&str], markers: &[(&str, &str)], member_before: bool| {
        for (from, to) in markers {
            marked(&m, from, to);
        }
        let mut members = Members::default();
        let mut tree = Tree {
            nodes: vec![root(PA, "top")],
            ..Tree::default()
        };
        tree.nodes.extend(places.iter().map(|p| at(p)));
        if member_before {
            members.names.insert("twin".to_string());
            members.nodes.push(tree.nodes.remove(1));
        }
        let clock = Clock::start(QUICK);
        members.take_below(tree, 1, |node| moved_to(&m, &clock, node));
        let twins = members.nodes.iter().filter(|n| n.name == "twin");
        let read: Vec<String> = twins.map(|n| n.prefix.clone()).collect();
        let unread: Vec<String> = members.unread.iter().map(|u| u.part.clone()).collect();
        (read, unread)
    };
    let run = |places: &[&str], markers: &[(&str, &str)], member_before: bool| {
        run_on(Mem::default(), places, markers, member_before)
    };
    let parts =
        |places: &[&str]| -> Vec<String> { places.iter().map(|p| format!("{p}/twin")).collect() };
    for (places, markers, read, unread) in cases {
        let found = run(places, markers, false);
        assert_eq!(
            found,
            (vec![read.to_string()], parts(unread)),
            "{markers:?}"
        );
        if read == places[0] {
            assert_eq!(run(places, markers, true), found, "{markers:?}");
        }
    }
    // Markers that lead to each other settle nothing.
    let circle = [(PA, PB), (PB, PA)];
    let other_named = (vec![PA.to_string()], parts(&[PB]));
    for member_before in [true, false] {
        assert_eq!(run(&[PA, PB], &circle, member_before), other_named);
    }
    // A member that is itself the source doesn't hide the copy.
    assert_eq!(run(&[PA, PB], &[(PA, PB)], true), other_named);
    // Whether the copy that is read was imported on can't be told.
    for member_before in [true, false] {
        let m = Mem {
            failing: vec![format!("{PA}/twin/migrated.json")],
            ..Mem::default()
        };
        let found = run_on(m, &[PA, PB], &[(PB, PA)], member_before);
        assert_eq!(found, other_named, "{member_before}");
    }
}
