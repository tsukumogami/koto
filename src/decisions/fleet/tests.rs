use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;
use crate::engine::types::{AnchorStarted, Event, ANCHOR_STARTED};
use crate::session::fleet::{pointer_key, Listed};

const PA: &str = "aaaaaaaaaaaaaaaa";
const PB: &str = "bbbbbbbbbbbbbbbb";

/// A bucket held in memory. A key in `failing` fails every read of it, and
/// a listing under a prefix in `failing` fails too.
#[derive(Default)]
struct Mem {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    failing: Vec<String>,
}

impl Mem {
    fn put(&self, key: &str, bytes: &[u8]) {
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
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
}

fn root(prefix: &str, name: &str) -> Node {
    Node {
        prefix: prefix.to_string(),
        name: name.to_string(),
        machine: "here".to_string(),
        session_id: Some(format!("sid-{name}")),
        depth: 0,
        kind: SessionKind::Anchor,
        cancelled: false,
    }
}

/// Plant anchor `name` at `prefix`, dispatched by `dispatcher` at
/// `dispatcher_prefix`, with its pointer under the dispatcher.
fn plant(m: &Mem, prefix: &str, name: &str, dispatcher_prefix: &str, dispatcher: &str) {
    plant_state(m, prefix, name, Some((dispatcher_prefix, dispatcher)));
    plant_pointer(m, dispatcher_prefix, dispatcher, prefix, name, "machine-x");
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
    let reasons: Vec<&str> = tree.unread.iter().map(|u| u.reason.as_str()).collect();
    assert_eq!(
        reasons,
        vec![
            reasons::KEY_PREFIX,
            reasons::KEY_CONTROL,
            reasons::BODY_SIZE,
            reasons::BODY_JSON,
        ]
    );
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
