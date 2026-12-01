//! The bucket source against the local one: the same family, laid out as a
//! sessions directory and as the bucket holds it, reads the same apart
//! from `store`, at every budget.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use koto_session_reader::chain::{
    session_workflows, Budget, ChainSource, Limits, PointerArea, Stop, StoreKind, WorkflowsOptions,
    WorkflowsRead, LISTING_PAGE, MAX_POINTERS_PER_HOLDER,
};
use koto_session_reader::source::LocalDirSource;
use serde_json::{json, Value};
use tempfile::TempDir;

use super::{BucketChainSource, ChainBucket, ChainPage};
use crate::session::hierarchy::UncheckedError;

const PREFIX: &str = "0123456789abcdef";
const OTHER_PREFIX: &str = "fedcba9876543210";

/// An in-memory bucket that pages its listings as S3 does and records
/// every request.
#[derive(Default)]
struct MemBucket {
    objects: BTreeMap<String, Vec<u8>>,
    requests: Cell<usize>,
    got: RefCell<Vec<String>>,
}

impl ChainBucket for MemBucket {
    fn list_page(&self, prefix: &str, token: Option<&str>) -> Result<ChainPage, UncheckedError> {
        self.requests.set(self.requests.get() + 1);
        let mut keys = self
            .objects
            .iter()
            .filter(|(k, _)| k.starts_with(prefix) && token.is_none_or(|t| k.as_str() > t));
        let objects: Vec<(String, u64)> = keys
            .by_ref()
            .take(LISTING_PAGE)
            .map(|(k, v)| (k.clone(), v.len() as u64))
            .collect();
        let next = match keys.next() {
            Some(_) => objects.last().map(|(k, _)| k.clone()),
            None => None,
        };
        Ok(ChainPage { objects, next })
    }

    fn get(&self, key: &str, max: u64) -> Result<Option<Vec<u8>>, UncheckedError> {
        self.requests.set(self.requests.get() + 1);
        self.got.borrow_mut().push(key.to_string());
        Ok(self.objects.get(key).map(|bytes| {
            let end = bytes.len().min(usize::try_from(max).unwrap() + 1);
            bytes[..end].to_vec()
        }))
    }
}

/// A family laid out as a local sessions directory (`store`), with the
/// template cache beside it, and the host directory the bucket source takes
/// finished records from (`host`), which holds nothing else.
struct Family {
    tmp: TempDir,
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn log_text(header: Value, events: &[Value]) -> String {
    let mut text = header.to_string() + "\n";
    for event in events {
        text.push_str(&event.to_string());
        text.push('\n');
    }
    text
}

impl Family {
    fn store(&self) -> PathBuf {
        self.tmp.path().join("store")
    }
    fn host(&self) -> PathBuf {
        self.tmp.path().join("host")
    }
    fn cache(&self) -> PathBuf {
        self.tmp.path().join("cache")
    }
    fn template(&self) -> PathBuf {
        self.cache().join(format!("{}.json", "ab".repeat(32)))
    }

    fn anchor(&self, name: &str) {
        let header = json!({
            "schema_version": 1, "workflow": name, "template_hash": "h",
            "created_at": "2026-11-01T10:00:00Z", "session_id": format!("{name}-id"),
            "kind": "anchor", "holds_recorded": true,
        });
        let path = self
            .store()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"));
        write(&path, log_text(header, &[]).as_bytes());
    }

    /// Workflow `name` (session `id`, created at minute `created`), held
    /// by `anchors`, that entered `states` from minute `minute` on.
    fn workflow(
        &self,
        name: &str,
        id: &str,
        created: u32,
        anchors: &[&str],
        minute: u32,
        states: &[&str],
    ) {
        let header = json!({
            "schema_version": 1, "workflow": name, "template_hash": "ab".repeat(32),
            "created_at": format!("2026-11-01T10:{created:02}:00Z"), "session_id": id,
        });
        let mut events = vec![json!({
            "seq": 1, "timestamp": format!("2026-11-01T10:{created:02}:00Z"),
            "type": "workflow_initialized",
            "payload": {"template_path": self.template().to_str().unwrap()},
        })];
        let mut from: Option<&str> = None;
        for (i, to) in states.iter().enumerate() {
            events.push(json!({
                "seq": i + 2, "timestamp": format!("2026-11-01T10:{:02}:00Z", minute + i as u32),
                "type": "transitioned",
                "payload": {"from": from, "to": to, "condition_type": "auto"},
            }));
            from = Some(to);
        }
        let dir = self.store().join(name);
        write(
            &dir.join(format!("koto-{name}.state.jsonl")),
            log_text(header, &events).as_bytes(),
        );
        for anchor in anchors {
            let link = json!({
                "v": 1, "session": anchor, "session_id": format!("{anchor}-id"),
                "at": "2026-11-01T10:00:00Z",
            });
            write(
                &dir.join("ctx/koto/links/held-by").join(anchor),
                link.to_string().as_bytes(),
            );
        }
    }

    fn pointer(&self, anchor: &str, workflow: &str, id: &str, minute: u32) {
        let body = json!({
            "v": 1, "holder_session_id": id,
            "at": format!("2026-11-01T10:{minute:02}:00Z"),
        });
        let path = self
            .store()
            .join(anchor)
            .join("ctx/koto/holds")
            .join(workflow);
        write(&path, body.to_string().as_bytes());
    }

    fn finished(&self, name: &str, id: &str, state: &str) {
        let body = json!({
            "name": name, "session_id": id, "state": state,
            "finished_at": "2026-11-01T10:30:00Z",
        })
        .to_string();
        for dir in [self.store(), self.host()] {
            write(
                &dir.join(".finished").join(format!("{name}.json")),
                body.as_bytes(),
            );
        }
    }

    /// An anchor with a successor; under them a running workflow held by
    /// both, one held by the successor only, one created again since its
    /// pointer was written, and one removed with its finished record.
    fn new() -> Family {
        let family = Family {
            tmp: TempDir::new().unwrap(),
        };
        std::fs::create_dir_all(family.host()).unwrap();
        let template = json!({
            "initial_state": "a",
            "states": {
                "a": {"transitions": [{"target": "b"}]},
                "b": {"transitions": [{"target": "c"}]},
                "c": {"terminal": true},
            },
        });
        write(&family.template(), template.to_string().as_bytes());
        family.anchor("anchor-h1");
        family.anchor("anchor-h1-s2");
        family.workflow(
            "zeta",
            "zeta-id",
            1,
            &["anchor-h1", "anchor-h1-s2"],
            10,
            &["a", "b"],
        );
        family.pointer("anchor-h1", "zeta", "zeta-id", 1);
        family.pointer("anchor-h1-s2", "zeta", "zeta-id", 4);
        family.workflow("again", "again-new", 6, &["anchor-h1"], 7, &["a"]);
        family.pointer("anchor-h1", "again", "again-old", 2);
        family.pointer("anchor-h1", "gone", "gone-id", 3);
        family.finished("gone", "gone-id", "c");
        family.workflow("alpha", "alpha-id", 5, &["anchor-h1-s2"], 20, &["a"]);
        family.pointer("anchor-h1-s2", "alpha", "alpha-id", 5);
        family
    }

    fn local(&self) -> LocalDirSource {
        LocalDirSource::new(self.store())
            .unwrap()
            .with_template_cache(self.cache())
    }

    /// The bucket as the cloud backend lays the store out: every session's
    /// files under the prefix, a holds pointer keyed by its writer's
    /// prefix too. Finished records stay on the host.
    fn bucket(&self) -> MemBucket {
        let mut bucket = MemBucket::default();
        let store = self.store();
        let mut stack = vec![store.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path
                    .strip_prefix(&store)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string();
                if rel.starts_with(".finished") {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let key = match rel.split_once("/ctx/koto/holds/") {
                    Some((anchor, w)) => format!("{PREFIX}/{anchor}/ctx/koto/holds/{PREFIX}/{w}"),
                    None => format!("{PREFIX}/{rel}"),
                };
                bucket.objects.insert(key, std::fs::read(&path).unwrap());
            }
        }
        bucket
    }

    fn source(&self, bucket: MemBucket) -> BucketChainSource<MemBucket> {
        let host = LocalDirSource::mirror(self.host())
            .unwrap()
            .with_template_cache(self.cache());
        BucketChainSource::new(bucket, PREFIX.to_string(), host)
    }
}

fn options(edit: impl FnOnce(&mut Limits)) -> WorkflowsOptions {
    let mut options = WorkflowsOptions::default();
    edit(&mut options.limits);
    options
}

fn read(src: &dyn ChainSource, options: WorkflowsOptions) -> WorkflowsRead {
    session_workflows(src, "h1", options).unwrap()
}

/// The bucket read and the local read under `limits`, which must be equal
/// apart from `store`. Returns the bucket read.
fn parity(
    family: &Family,
    bucket: &BucketChainSource<MemBucket>,
    edit: impl Fn(&mut Limits),
) -> WorkflowsRead {
    let from_bucket = read(bucket, options(&edit));
    assert_eq!(from_bucket.store, StoreKind::Bucket);
    let mut same = from_bucket.clone();
    same.store = StoreKind::Local;
    assert_eq!(same, read(&family.local(), options(&edit)));
    from_bucket
}

fn names(read: &WorkflowsRead) -> Vec<&str> {
    read.workflows.iter().map(|w| w.name.as_str()).collect()
}

fn entry(read: &WorkflowsRead, name: &str) -> Value {
    let w = read.workflows.iter().find(|w| w.name == name).unwrap();
    serde_json::to_value(w).unwrap()
}

#[test]
fn a_family_reads_the_same_from_the_bucket_as_from_the_store() {
    let family = Family::new();
    let bucket = family.source(family.bucket());
    let read = parity(&family, &bucket, |_| {});

    assert!(read.complete, "{read:?}");
    assert_eq!(read.anchors.len(), 2);
    assert_eq!(names(&read), ["zeta", "gone", "alpha", "again"]);
    assert_eq!(read.current.as_deref(), Some("alpha"));
    let zeta = entry(&read, "zeta");
    assert_eq!(zeta["read"], "ok");
    assert_eq!(zeta["anchor"], "anchor-h1");
    assert_eq!(
        zeta["position"],
        json!({"state": "with_total", "n": 2, "m": 3})
    );
    let gone = entry(&read, "gone");
    assert_eq!(gone["read"], "removed");
    assert_eq!(gone["current_state"], "c");
    assert_eq!(gone["terminal"], true);
    let again = entry(&read, "again");
    assert_eq!(again["session_id"], "again-new");
    assert_eq!(again["first_held_at"], "2026-11-01T10:06:00Z");
}

/// The names each request budget lists, from 0 up to the budget that reads
/// the family whole, with repeats run together. Each cut read lists the
/// start of the whole read's list, in the same order, and reads the same
/// from either source.
fn listings(family: &Family, bucket: &BucketChainSource<MemBucket>) -> Vec<Vec<String>> {
    let whole = read(bucket, WorkflowsOptions::default());
    let mut seen: Vec<Vec<String>> = Vec::new();
    for requests in 0..64 {
        let cut = parity(family, bucket, |l| l.requests = requests);
        let n = cut.workflows.len();
        assert!(n <= whole.workflows.len(), "{requests}");
        assert_eq!(cut.workflows[..], whole.workflows[..n], "{requests}");
        let listed: Vec<String> = names(&cut).into_iter().map(String::from).collect();
        if seen.last() != Some(&listed) {
            seen.push(listed);
        }
        if cut == whole {
            return seen;
        }
        assert_eq!(cut.stop, Some(Stop::RequestBudget), "{requests}");
        assert_eq!(cut.current, None, "{requests}");
    }
    panic!("no budget under 64 requests reads the family whole");
}

#[test]
fn every_request_and_byte_budget_reads_the_same_from_either() {
    let family = Family::new();
    let bucket = family.source(family.bucket());
    // The walk reads zeta, again (by its old pointer at minute 2), gone,
    // then alpha. again sorts last, at its creation: a cut anywhere
    // before alpha is read never lists it, since gone or alpha would sort
    // before it unread.
    assert_eq!(
        listings(&family, &bucket),
        [
            vec![],
            vec!["zeta"],
            vec!["zeta", "gone"],
            vec!["zeta", "gone", "alpha", "again"],
        ]
    );
    let whole = read(&bucket, WorkflowsOptions::default());
    for bytes in [0, 100, 300, 600, 1000, 1500, 2000, 3000, 4000, 6000] {
        let cut = parity(&family, &bucket, |l| l.bytes = bytes);
        let n = cut.workflows.len();
        assert!(n <= whole.workflows.len(), "{bytes}");
        assert_eq!(cut.workflows[..], whole.workflows[..n], "{bytes}");
    }
}

#[test]
fn a_cut_between_two_equal_first_holds_lists_the_start_of_the_whole_list() {
    let family = Family::new();
    // able is first held at minute 6, the minute again was created: the
    // two tie and sort by name, able first. The walk reads again early,
    // by its old pointer, and able last.
    family.workflow("able", "able-id", 6, &["anchor-h1"], 8, &["a"]);
    family.pointer("anchor-h1", "able", "able-id", 6);
    let bucket = family.source(family.bucket());
    let whole = read(&bucket, WorkflowsOptions::default());
    assert_eq!(names(&whole), ["zeta", "gone", "alpha", "able", "again"]);
    assert_eq!(
        entry(&whole, "able")["first_held_at"],
        entry(&whole, "again")["first_held_at"]
    );
    // A cut inside able lists neither: again ties with it and sorts after
    // it.
    assert_eq!(
        listings(&family, &bucket),
        [
            vec![],
            vec!["zeta"],
            vec!["zeta", "gone"],
            vec!["zeta", "gone", "alpha"],
            vec!["zeta", "gone", "alpha", "able", "again"],
        ]
    );
}

#[test]
fn three_requests_stop_with_request_budget_and_list_what_the_whole_read_lists() {
    let family = Family::new();
    let bucket = family.source(family.bucket());
    let whole = read(&bucket, WorkflowsOptions::default());
    let before = bucket.bucket.requests.get();
    let cut = read(&bucket, options(|l| l.requests = 3));
    // Three requests read the two anchors and find no third: none is left
    // for a holds listing, and none is made past the budget.
    assert_eq!(bucket.bucket.requests.get() - before, 3);
    assert_eq!(cut.stop, Some(Stop::RequestBudget));
    assert!(!cut.complete);
    assert_eq!(cut.current, None);
    assert_eq!(cut.anchors, whole.anchors);
    assert_eq!(cut.workflows[..], whole.workflows[..cut.workflows.len()]);
    parity(&family, &bucket, |l| l.requests = 3);
}

#[test]
fn one_pointer_per_holder_lists_one_workflow_and_stops() {
    let family = Family::new();
    let bucket = family.source(family.bucket());
    let cut = parity(&family, &bucket, |l| l.pointers_per_holder = 1);
    assert_eq!(cut.stop, Some(Stop::RequestBudget));
    assert_eq!(names(&cut), ["again"]);
}

#[test]
fn a_holds_listing_past_a_page_costs_one_request_a_page() {
    let family = Family::new();
    let holds = format!("{PREFIX}/anchor-h1/ctx/koto/holds/");
    let count = |bucket: &BucketChainSource<MemBucket>| {
        let budget = Budget::new(&Limits::default());
        let before = bucket.bucket.requests.get();
        let listing = bucket
            .pointers(
                "anchor-h1",
                PointerArea::Holds,
                MAX_POINTERS_PER_HOLDER,
                &budget,
            )
            .unwrap();
        assert_eq!(
            budget.requests_used(),
            bucket.bucket.requests.get() - before
        );
        (listing, budget.requests_used())
    };
    let (clean, clean_requests) = count(&family.source(family.bucket()));
    // One page and the three bodies.
    assert_eq!(clean_requests, 4);
    assert_eq!(clean.refused, 0);

    let mut junk = family.bucket();
    for i in 0..2_500 {
        // A name no session can have: it starts with a digit, so it sorts
        // before every real one and the grammar refuses it.
        junk.objects
            .insert(format!("{holds}{PREFIX}/9junk-{i:04}"), b"{}".to_vec());
    }
    let (listing, requests) = count(&family.source(junk));
    // 2,503 entries are three pages.
    assert_eq!(requests, clean_requests + 2);
    assert_eq!(listing.refused, 2_500);
    assert_eq!(listing.pointers, clean.pointers);
    assert!(listing.complete);
}

#[test]
fn entries_the_bucket_source_refuses_are_counted_and_never_followed() {
    let family = Family::new();
    let clean = read(&family.source(family.bucket()), WorkflowsOptions::default());

    let holds = format!("{PREFIX}/anchor-h1/ctx/koto/holds/");
    let good = family.bucket().objects[&format!("{holds}{PREFIX}/zeta")].clone();
    let mut hostile = family.bucket();
    let big = format!("{holds}{PREFIX}/big");
    for (key, body) in [
        // Over the 4 KiB cap, refused from its listed size alone.
        (big.clone(), vec![b' '; 5 * 1024]),
        // A name no session can have.
        (format!("{holds}{PREFIX}/9digit"), good.clone()),
        // Another workspace's workflow.
        (format!("{holds}{OTHER_PREFIX}/zeta"), good.clone()),
        // Not `<prefix>/<name>`.
        (format!("{holds}zeta"), good.clone()),
        (format!("{holds}{PREFIX}/zeta/more"), good.clone()),
        // A body that isn't a pointer.
        (format!("{holds}{PREFIX}/garbled"), b"{".to_vec()),
        // Passed by without counting, as a local staging file is.
        (format!("{holds}{PREFIX}/.staging"), good.clone()),
    ] {
        hostile.objects.insert(key, body);
    }
    let source = family.source(hostile);
    let read = read(&source, WorkflowsOptions::default());
    assert_eq!(read.refused, 6);
    assert!(!read.complete);
    assert_eq!(read.stop, None);
    assert_eq!(read.workflows, clean.workflows);
    let got = source.bucket.got.borrow();
    assert!(!got.contains(&big), "{got:?}");
    assert!(!got.iter().any(|k| k.starts_with(OTHER_PREFIX)), "{got:?}");
}

#[test]
fn a_template_path_outside_the_cache_is_never_opened_or_echoed() {
    let family = Family::new();
    let key = format!("{PREFIX}/zeta/koto-zeta.state.jsonl");
    let recorded = family.template().to_str().unwrap().to_string();
    let dotted = format!(
        "{}/../cache/{}.json",
        family.cache().display(),
        "ab".repeat(32)
    );
    for planted in ["/etc/hosts", "relative/t.json", dotted.as_str()] {
        let mut bucket = family.bucket();
        let log = String::from_utf8(bucket.objects[&key].clone()).unwrap();
        bucket
            .objects
            .insert(key.clone(), log.replace(&recorded, planted).into_bytes());
        let read = read(&family.source(bucket), WorkflowsOptions::default());
        let zeta = entry(&read, "zeta");
        assert_eq!(zeta["read"], "partial", "{planted}");
        assert_eq!(zeta["unreadable"], json!(["template"]), "{planted}");
        assert_eq!(zeta["position"]["state"], "unknown", "{planted}");
        let output = serde_json::to_string(&read).unwrap();
        assert!(!output.contains(planted), "{planted} echoed: {output}");
    }
}

#[test]
fn a_get_over_what_the_budget_has_left_spends_it() {
    let family = Family::new();
    let bucket = family.source(family.bucket());
    let budget = Budget::new(&options(|l| l.bytes = 10).limits);
    assert!(bucket.log("anchor-h1", &budget).is_err());
    assert!(budget.spent());
    assert_eq!(budget.requests_used(), 1);
    assert_eq!(bucket.bucket.requests.get(), 1);
}
