//! Tests for finding a session by its id, here and in the bucket, and for
//! judging a run by its pushed log. Every store is a temporary directory;
//! the bucket is in memory.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::super::read::tests::Host;
use super::*;
use crate::session::fleet::Listed;

const WS: &str = "1111111111111111";
const ID: &str = "s-child";

#[derive(Default)]
struct Mem {
    objects: BTreeMap<String, Vec<u8>>,
    /// Keys and listing prefixes that answer 503.
    down: Vec<String>,
    gets: Mutex<usize>,
}

impl Mem {
    fn put(&mut self, name: &str, file: &str, bytes: Vec<u8>) {
        self.objects.insert(format!("{WS}/{name}/{file}"), bytes);
    }

    fn header(&mut self, name: &str, id: &str) {
        let line = serde_json::json!({"schema_version": 1, "session_id": id});
        self.put(
            name,
            &state_file_name(name),
            format!("{line}\n").into_bytes(),
        );
    }

    fn answer(&self, at: &str) -> Result<(), String> {
        match self.down.iter().any(|d| d == at) {
            true => Err("the bucket answered 503".to_string()),
            false => Ok(()),
        }
    }

    fn find(&self, name: &str) -> Result<Option<String>, String> {
        in_bucket(self, WS, name, ID).map(|p| p.map(|p| p.name))
    }
}

impl FleetBucket for Mem {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        self.answer(prefix)?;
        Ok(self
            .objects
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| Listed {
                key: k.clone(),
                size: v.len() as u64,
            })
            .collect())
    }

    fn fleet_get(&self, key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
        *self.gets.lock().unwrap() += 1;
        self.answer(key)?;
        Ok(self.objects.get(key).cloned())
    }

    fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
        panic!("a lookup writes nothing")
    }

    fn fleet_head(&self, _key: &str) -> Result<bool, String> {
        panic!("a lookup sends no HEAD")
    }
}

// ===== This host's store =====

#[test]
fn a_session_is_found_here_by_its_id_under_any_name() {
    let host = Host::new();
    let id = host.anchor("cp_r1.w");
    let other = host.anchor("cp.w");
    let found = here(&host.backend, &id).unwrap();
    assert_eq!(found.of("cp.w").unwrap(), Some("cp_r1.w"));
    assert_eq!(
        here(&host.backend, &other).unwrap().of("cp.w").unwrap(),
        Some("cp.w")
    );
    let none = here(&host.backend, "s-absent").unwrap();
    assert_eq!(none.of("cp.w").unwrap(), None, "the name alone is nothing");
}

#[test]
fn an_unreadable_session_here_counts_only_against_the_names_it_could_hold() {
    let host = Host::new();
    host.anchor("cp_r1.w");
    std::fs::write(host.local().state_path("cp_r1.w"), b"not a header\n").unwrap();
    let found = here(&host.backend, "s-absent").unwrap();
    let err = found.of("cp.w").unwrap_err();
    assert!(err.contains("'cp_r1.w' can't be read"), "{err}");
    assert_eq!(found.of("other").unwrap(), None);
}

#[test]
fn a_store_that_was_never_made_holds_nothing() {
    let host = Host::new();
    assert_eq!(here(&host.backend, ID).unwrap().of("cp.w").unwrap(), None);
}

// ===== The bucket =====

#[test]
fn a_session_is_found_in_the_bucket_under_the_names_a_rename_gives() {
    for now in ["cp.w", "cp_r1.w", "cp_r12.w", "cp~2.w"] {
        let mut b = Mem::default();
        b.header(now, ID);
        assert_eq!(b.find("cp.w").unwrap().as_deref(), Some(now));
    }
    // The copy can be the one with the later name.
    let mut b = Mem::default();
    b.header("cp.w", ID);
    assert_eq!(b.find("cp_r1.w").unwrap().as_deref(), Some("cp.w"));
}

#[test]
fn a_session_the_bucket_holds_under_no_such_name_is_gone() {
    let mut b = Mem::default();
    b.header("cp.w", "s-later");
    b.header("cp.worker", ID);
    b.put("cp_r1.w", "ctx/left-behind", b"x".to_vec());
    assert_eq!(b.find("cp.w").unwrap(), None);
    assert_eq!(*b.gets.lock().unwrap(), 2, "cp.worker isn't a candidate");
}

#[test]
fn a_failed_read_in_the_bucket_is_an_error_never_an_absence() {
    let key = |name: &str| state_key(WS, name);
    for down in [format!("{WS}/cp"), key("cp.w"), key("cp_r1.w")] {
        let mut b = Mem {
            down: vec![down.clone()],
            ..Mem::default()
        };
        b.header("cp.w", "s-later");
        b.header("cp_r1.w", "s-other");
        let err = b.find("cp.w").unwrap_err();
        assert!(err.contains("can't be looked up in the bucket"), "{err}");
        assert!(err.contains("503"), "{down}: {err}");
    }
    // Found under one name, whatever another one answered.
    let mut b = Mem {
        down: vec![key("cp.w")],
        ..Mem::default()
    };
    b.header("cp.w", "s-later");
    b.header("cp_r1.w", ID);
    assert_eq!(b.find("cp.w").unwrap().as_deref(), Some("cp_r1.w"));
    // A header without an id says nothing about whose it is.
    let mut b = Mem::default();
    b.put("cp.w", &state_file_name("cp.w"), b"{}\n".to_vec());
    assert!(b.find("cp.w").unwrap_err().contains("no session id"));
}

#[test]
fn a_lookup_past_its_cap_fails_before_reading_any_header() {
    let mut b = Mem::default();
    for i in 1..=MAX_CANDIDATES + 1 {
        b.header(&format!("cp_r{i}.w"), "s-other");
    }
    let err = b.find("cp.w").unwrap_err();
    assert!(err.contains("65 sessions there could be it"), "{err}");
    assert_eq!(*b.gets.lock().unwrap(), 0);
}

#[test]
fn a_name_that_cant_be_a_key_is_refused() {
    let b = Mem::default();
    assert!(in_bucket(&b, "not-a-prefix", "cp.w", ID).is_err());
    assert!(in_bucket(&b, WS, "../cp", ID).is_err());
}

// ===== A run only the bucket holds =====

fn template() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "format_version": 1,
        "name": "t",
        "version": "1",
        "initial_state": "work",
        "states": {
            "work": {"directive": "w"},
            "done": {"directive": "d", "terminal": true},
        },
    }))
    .unwrap()
}

/// The log of a run that went on to `to`, and was cancelled then when
/// `cancelled`.
fn log(to: &str, cancelled: bool) -> Vec<u8> {
    let at = "2026-12-01T00:00:00Z";
    let mut lines = vec![
        serde_json::json!({
            "schema_version": 1, "workflow": "w", "created_at": at, "session_id": ID,
            "template_hash": crate::cache::sha256_hex(&template()),
        }),
        serde_json::json!({
            "seq": 1, "timestamp": at, "type": "workflow_initialized",
            "payload": {"template_path": "/t.json", "variables": {}},
        }),
        serde_json::json!({
            "seq": 2, "timestamp": at, "type": "transitioned",
            "payload": {"from": "work", "to": to, "condition_type": "auto"},
        }),
    ];
    if cancelled {
        lines.push(serde_json::json!({
            "seq": 3, "timestamp": at, "type": "workflow_cancelled",
            "payload": {"state": to, "reason": "stopped"},
        }));
    }
    let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    format!("{}\n", lines.join("\n")).into_bytes()
}

fn pushed(log: Vec<u8>) -> Mem {
    let mut b = Mem::default();
    b.put("w", &state_file_name("w"), log);
    b
}

fn judged(b: &Mem, cached: Option<Vec<u8>>) -> Result<PushedRun, String> {
    pushed_run(b, |_| cached.clone(), &Place::new(WS, "w"))
}

#[test]
fn a_pushed_log_is_judged_by_the_template_its_hash_names() {
    let running = || {
        PushedRun::NotFinished("its log there shows it still running at state 'work'".to_string())
    };
    for (to, stands) in [("done", PushedRun::Terminal), ("work", running())] {
        let b = pushed(log(to, false));
        assert_eq!(judged(&b, Some(template())).unwrap(), stands);
        // The copy beside the log, when this host has none or another.
        let mut b = pushed(log(to, false));
        b.put("w", crate::session::cloud::TEMPLATE_OBJECT, template());
        assert_eq!(judged(&b, None).unwrap(), stands);
        assert_eq!(judged(&b, Some(b"{}".to_vec())).unwrap(), stands);
    }
    let b = pushed(log("work", true));
    assert_eq!(judged(&b, None).unwrap(), PushedRun::Cancelled);
}

#[test]
fn a_pushed_log_with_no_template_to_judge_it_isnt_finished() {
    let mut b = pushed(log("done", false));
    let PushedRun::NotFinished(how) = judged(&b, None).unwrap() else {
        panic!("a run is finished only when its template says so");
    };
    assert!(how.contains("no template"), "{how}");
    b.put("w", crate::session::cloud::TEMPLATE_OBJECT, b"{}".to_vec());
    assert!(matches!(
        judged(&b, None).unwrap(),
        PushedRun::NotFinished(_)
    ));
}

#[test]
fn a_pushed_run_that_cant_be_read_is_an_error() {
    let template_key = format!("{WS}/w/{}", crate::session::cloud::TEMPLATE_OBJECT);
    let marker = format!("{WS}/w/{}", crate::session::cloud::MIGRATED_MARKER);
    for down in [state_key(WS, "w"), template_key, marker.clone()] {
        let mut b = pushed(log("done", false));
        b.down = vec![down.clone()];
        assert!(judged(&b, None).unwrap_err().contains("503"), "{down}");
    }
    let err = judged(&pushed(b"not a log\n".to_vec()), None).unwrap_err();
    assert!(err.contains("can't be parsed"), "{err}");
    let err = judged(&Mem::default(), None).unwrap_err();
    assert!(err.contains("went while it was read"), "{err}");

    let mut b = pushed(log("done", false));
    b.objects.insert(marker, b"{}".to_vec());
    let err = judged(&b, Some(template())).unwrap_err();
    assert!(err.contains("migrated to another workspace"), "{err}");
}
