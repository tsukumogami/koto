//! Look-ups in a store kept in memory, which counts the requests made of it.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::{json, Value};
use tempfile::TempDir;

use super::*;
use crate::home_id::HomeId;
use crate::session::owed;
use crate::session::sync_stamp::{self, sha256_hex};

const BUCKET: &str = "sessions";
const PREFIX: &str = "00000000000000aa";
const OTHER_PREFIX: &str = "00000000000000bb";
const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(Default)]
struct Bucket {
    objects: RefCell<BTreeMap<String, Vec<u8>>>,
    asked: RefCell<Vec<String>>,
    failure: Cell<Option<FailureClass>>,
}

impl Bucket {
    fn put(&self, key: &str, bytes: impl Into<Vec<u8>>) {
        self.objects
            .borrow_mut()
            .insert(key.to_string(), bytes.into());
    }

    fn etag(&self, key: &str) -> Option<String> {
        self.objects.borrow().get(key).map(|b| sha256_hex(b))
    }

    fn ask(&self, request: String) -> Result<(), FailureClass> {
        self.asked.borrow_mut().push(request);
        self.failure.get().map_or(Ok(()), Err)
    }

    /// The requests since the last call.
    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }
}

impl Store for Bucket {
    fn list(&self, under: &str) -> Result<Vec<Listed>, FailureClass> {
        self.ask(format!("list {under}"))?;
        let mut listed: Vec<Listed> = Vec::new();
        for (key, bytes) in self.objects.borrow().iter() {
            let Some(rest) = key.strip_prefix(under) else {
                continue;
            };
            let folder = rest.find('/').map(|at| format!("{under}{}", &rest[..=at]));
            if folder.is_some() && listed.last().map(|l| &l.key) == folder.as_ref() {
                continue;
            }
            listed.push(match folder {
                Some(key) => Listed {
                    key,
                    etag: String::new(),
                    size: 0,
                },
                None => Listed {
                    key: key.clone(),
                    etag: sha256_hex(bytes),
                    size: bytes.len() as u64,
                },
            });
        }
        Ok(listed)
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, FailureClass> {
        self.ask(format!("get {key}"))?;
        Ok(self.objects.borrow().get(key).cloned())
    }

    fn range(&self, key: &str, start: u64, end: Option<u64>) -> Result<Vec<u8>, FailureClass> {
        self.ask(format!("range {key}"))?;
        let objects = self.objects.borrow();
        let bytes = objects.get(key).ok_or(FailureClass::Unreachable)?;
        let end = end.map_or(bytes.len(), |end| bytes.len().min(end as usize + 1));
        Ok(bytes[start as usize..end].to_vec())
    }
}

/// A koto home with its copies of sessions.
struct Home {
    dir: TempDir,
    this: ThisHome,
}

impl Home {
    fn new(id: &str, machine: &str) -> Self {
        Home {
            dir: TempDir::new().unwrap(),
            this: ThisHome {
                id: HomeId::Ok(id.to_string()),
                machine_id: format!("id-of-{machine}"),
                name: machine.to_string(),
                other_names: Vec::new(),
            },
        }
    }

    fn look(&self, bucket: &Bucket, session: &str) -> Found {
        self.look_under(bucket, session, &[PREFIX])
    }

    /// [`Home::look`], with a copy's place in one of `places`.
    fn look_under(&self, bucket: &Bucket, session: &str, places: &[&str]) -> Found {
        let candidates = |name: &str| {
            let copy = self.folder(name).join(state_file_name(name));
            let places = if copy.exists() { places } else { &[] };
            places.iter().map(|place| place.to_string()).collect()
        };
        Reader {
            store: bucket,
            bucket: BUCKET,
            here: &self.this,
            sessions: self.dir.path(),
            own_prefix: PREFIX,
            candidates: &candidates,
        }
        .look(session)
    }

    fn outcome(&self, bucket: &Bucket) -> Outcome {
        self.look(bucket, "s").outcome
    }

    fn folder(&self, session: &str) -> PathBuf {
        self.dir.path().join(session)
    }

    fn write(&self, session: &str, file: &str, bytes: &[u8]) {
        std::fs::create_dir_all(self.folder(session)).unwrap();
        std::fs::write(self.folder(session).join(file), bytes).unwrap();
    }

    /// Give this home a copy of `s` as it is in the store now, synced.
    fn sync(&self, bucket: &Bucket) {
        let key = log_key("s");
        let log = bucket.objects.borrow()[&key].clone();
        self.write("s", &state_file_name("s"), &log);
        let mut stamp = Stamp::for_bytes(None, &key, &bucket.etag(&key).unwrap(), &log);
        stamp.manifest_etag = bucket.etag(&session_key("s", MANIFEST));
        stamp.save(&self.folder("s"));
        self.write("s", VERSION_FILE, &version("any", 3, 3));
    }

    /// Add `lines` to this home's copy of `s` alone.
    fn append(&self, lines: &[String]) {
        let path = self.folder("s").join(state_file_name("s"));
        let mut log = std::fs::read(&path).unwrap();
        log.extend(lines.iter().flat_map(|l| format!("{l}\n").into_bytes()));
        std::fs::write(path, log).unwrap();
    }
}

fn session_key(session: &str, object: &str) -> String {
    format!("{PREFIX}/{session}/{object}")
}

fn log_key(session: &str) -> String {
    session_key(session, &state_file_name(session))
}

fn event(kind: &str, payload: Value) -> Value {
    json!({"seq": 1, "timestamp": "2025-01-01T00:00:00Z", "type": kind, "payload": payload})
}

fn start(machine: Option<&str>) -> String {
    event(
        "workflow_initialized",
        json!({"template_path": "t", "variables": {}, "machine": machine}),
    )
    .to_string()
}

/// A tick's step, taken in the home `(id, machine)`, or in one without an id.
fn step(home: Option<(&str, &str)>) -> String {
    let mut step = event(
        "transitioned",
        json!({"from": "x", "to": "y", "condition_type": "gate"}),
    );
    if let Some((id, machine)) = home {
        step["home_id"] = id.into();
        step["home_machine"] = machine.into();
    }
    step.to_string()
}

/// An event that isn't a step, `size` bytes and a little long.
fn other(size: usize) -> String {
    event("context_added", json!({"key": "k".repeat(size)})).to_string()
}

fn fence(by: &str, replaced: bool) -> String {
    event(
        "session_superseded",
        json!({
            "by": by, "by_session_id": format!("id-{by}"), "replaced": replaced,
            "actor": {"kind": "agent"}, "at": "2025-01-01T00:00:00Z",
        }),
    )
    .to_string()
}

fn log(session: &str, lines: &[String]) -> Vec<u8> {
    let header =
        json!({"schema_version": 1, "workflow": session, "session_id": format!("id-{session}")});
    format!("{header}\n{}\n", lines.join("\n")).into_bytes()
}

fn version(machine: &str, version: u64, base: u64) -> Vec<u8> {
    json!({"version": version, "last_sync_base": base, "machine_id": machine})
        .to_string()
        .into_bytes()
}

fn summary(session: &str, machine: Option<&str>, ended: bool) -> Vec<u8> {
    json!({
        "schema": 1, "session_id": format!("id-{session}"), "name": session, "home": PREFIX,
        "kind": null, "parent": null, "created_at": "2025-01-01T00:00:00Z",
        "template_name": null, "current_state": null, "is_terminal": ended,
        "is_blocked": false, "failed": false, "intent": null, "salient_var": null,
        "is_batch_task": false, "is_request_leg": false, "last_event_at": null,
        "last_seq": 1, "state_etag": "e", "machine": machine, "sources": [],
    })
    .to_string()
    .into_bytes()
}

/// A store that holds session `s` with `lines`, and the homes A and B.
fn world(lines: &[String]) -> (Bucket, Home, Home) {
    let bucket = Bucket::default();
    bucket.put(&log_key("s"), log("s", lines));
    (bucket, Home::new(A, "a"), Home::new(B, "b"))
}

fn elsewhere(machine: Option<&str>, log_names: Option<&str>) -> Outcome {
    Outcome::Elsewhere {
        machine: machine.map(str::to_string),
        log_names: log_names.map(str::to_string),
        may_tick_here: false,
    }
}

/// Both copies of `s` changed.
fn open(may_flush: bool) -> Outcome {
    let session = "s".to_string();
    Outcome::Unread(Unread::BothChanged { session, may_flush })
}

fn requests(bucket: &Bucket) -> Vec<String> {
    let kinds = |request: String| {
        let (kind, key) = request.split_once(' ').unwrap();
        let object = key.rsplit('/').next().unwrap();
        match object {
            "" => kind.to_string(),
            _ if object.ends_with(".jsonl") => format!("{kind} log"),
            _ => format!("{kind} {object}"),
        }
    };
    bucket.asked().into_iter().map(kinds).collect()
}

/// Nothing changed in the store since this home synced: its own copy is the
/// whole log, and the last step is found in it however far back.
#[test]
fn an_unchanged_store_takes_one_request_whatever_the_log_s_size() {
    let (bucket, a, _) = world(&[start(Some("a")), step(Some((A, "a"))), other(5 << 20)]);
    a.sync(&bucket);
    assert_eq!(a.outcome(&bucket), Outcome::Record);
    assert_eq!(requests(&bucket), ["list"]);
}

/// A step taken here that hasn't reached the store counts, as long as nothing
/// else has.
#[test]
fn a_step_here_that_isnt_pushed_yet_counts() {
    let (bucket, a, _) = world(&[start(Some("b")), step(Some((B, "b")))]);
    a.sync(&bucket);
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("b")));
    a.append(&[step(Some((A, "a")))]);
    assert_eq!(a.outcome(&bucket), Outcome::Record);
}

/// The home that took the last step records, and the one the session came
/// from refuses, with or without a copy.
#[test]
fn the_home_of_the_store_s_last_step_records_and_the_others_refuse() {
    let before = [start(Some("a")), step(Some((A, "a")))];
    let (bucket, a, b) = world(&before);
    a.sync(&bucket);
    let mut lines = before.to_vec();
    lines.extend([step(Some((B, "b"))), other(1)]);
    bucket.put(&log_key("s"), log("s", &lines));
    b.sync(&bucket);
    bucket.asked();

    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));
    assert_eq!(requests(&bucket), ["list", "range log"]);
    assert_eq!(b.outcome(&bucket), Outcome::Record);
    let c = Home::new("cccccccccccccccccccccccccccccccc", "c");
    assert_eq!(c.outcome(&bucket), elsewhere(Some("b"), Some("a")));
    assert_eq!(requests(&bucket), ["list", "list", "range log"]);
}

/// The first read ends inside the step's line, and the second one completes
/// it.
#[test]
fn a_step_further_back_takes_one_more_read() {
    let after = other(FIRST_READ as usize - 200);
    for step_size in [0, 100] {
        let mut long = step(Some((B, "b")));
        long.insert_str(1, &format!("\"pad\":\"{}\",", "p".repeat(step_size)));
        let (bucket, a, _) = world(&[start(None), long, after.clone(), other(20)]);
        assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), None));
        assert_eq!(requests(&bucket), ["list", "range log", "range log"]);
    }
}

#[test]
fn a_step_too_far_back_leaves_it_open_and_says_how_the_session_goes_on() {
    let far = [step(Some((B, "b"))), other(FURTHEST_READ as usize)];
    let too_far = |course| Outcome::Unread(Unread::TooFarBack { course });

    let (bucket, a, _) = world(&far);
    assert_eq!(a.outcome(&bucket), too_far(Course::Ticks));
    assert_eq!(requests(&bucket), ["list", "range log", "range log"]);

    bucket.put(&session_key("s", SUMMARY_FILE), summary("s", None, true));
    assert_eq!(a.outcome(&bucket), too_far(Course::Ended));

    bucket.put(&log_key("anchor-1"), log("anchor-1", &far));
    assert_eq!(a.look(&bucket, "anchor-1").outcome, too_far(Course::Anchor));
}

/// `koto next` refuses a session with a cancel anywhere in its log, so it goes
/// on no more, also when a step came after the cancel. The summary doesn't
/// show a cancel, and isn't asked for once the log does.
#[test]
fn a_cancelled_session_has_ended() {
    let cancel = || event("workflow_cancelled", json!({"state": "x", "reason": "r"})).to_string();
    let replaced = || event("session_absorbed", json!({})).to_string();
    let quoted = event("context_added", json!({"key": "workflow_cancelled"})).to_string();
    let before = || step(Some((A, "a")));
    let far = || other(FURTHEST_READ as usize);
    let course = |lines: &[String]| {
        let (bucket, a, _) = world(lines);
        bucket.put(&session_key("s", SUMMARY_FILE), summary("s", None, false));
        let course = match a.outcome(&bucket) {
            Outcome::Unread(Unread::Doubt { course, .. } | Unread::TooFarBack { course }) => course,
            other => panic!("{other:?}"),
        };
        let summary = "get summary.json".to_string();
        (course, requests(&bucket).contains(&summary))
    };
    assert_eq!(course(&[before(), replaced()]), (Course::Ticks, true));
    for (case, log) in [
        ("last", vec![before(), replaced(), cancel()]),
        (
            "then a step",
            vec![before(), cancel(), replaced(), other(1)],
        ),
        ("far from a step", vec![before(), far(), cancel(), other(1)]),
    ] {
        assert_eq!(course(&log), (Course::Ended, false), "{case}");
    }
    // Its name in another event is no cancel, and one that lies before what
    // is read of the log isn't seen.
    for (case, log) in [
        ("quoted", vec![before(), replaced(), quoted]),
        ("too far back", vec![before(), cancel(), far()]),
    ] {
        assert_eq!(course(&log), (Course::Ticks, true), "{case}");
    }

    // The copy here is the whole log.
    let (bucket, a, _) = world(&[before(), replaced(), cancel()]);
    a.sync(&bucket);
    let found = a.outcome(&bucket);
    let ended = matches!(
        found,
        Outcome::Unread(Unread::Doubt {
            course: Course::Ended,
            ..
        })
    );
    assert!(ended, "{found:?}");

    // A step under this machine's name and another id would do here, unless
    // the session takes none any more.
    for (lines, ticks) in [
        (vec![step(Some((B, "a")))], true),
        (vec![step(Some((B, "a"))), cancel()], false),
    ] {
        let (bucket, a, _) = world(&lines);
        match a.outcome(&bucket) {
            Outcome::Elsewhere { may_tick_here, .. } => assert_eq!(may_tick_here, ticks),
            other => panic!("{other:?}"),
        }
    }
}

/// Koto can't tell, seen from a home without a copy.
fn doubt(doubt: Doubt) -> Outcome {
    Outcome::Unread(Unread::Doubt {
        doubt,
        course: Course::Ticks,
        nothing_missing: false,
        as_last_synced: false,
    })
}

/// The two signs, once the last step names no home. An id on an earlier step
/// is out of date.
#[test]
fn a_last_step_without_an_id_goes_by_the_version_record_and_the_name() {
    let record = |machine: &str| Some(version(machine, 1, 1));
    for (named, record, expected) in [
        (Some("a"), record("id-of-a"), Outcome::Record),
        (Some("b"), record("id-of-b"), elsewhere(None, Some("b"))),
        (Some("a"), record("id-of-b"), doubt(Doubt::AnotherWroteLast)),
        (
            Some("b"),
            record("id-of-a"),
            doubt(Doubt::LogNamesAnother { name: "b".into() }),
        ),
        (None, record("id-of-a"), Outcome::Record),
        (None, record("id-of-b"), elsewhere(None, None)),
        (Some("a"), None, Outcome::Record),
        (Some("b"), None, elsewhere(None, Some("b"))),
        (None, None, Outcome::Record),
        (Some("a"), Some(b"{".to_vec()), doubt(Doubt::VersionRecord)),
    ] {
        let (bucket, a, _) = world(&[start(named), step(Some((A, "a"))), step(None)]);
        let mut expected_requests = vec!["list", "range log"];
        if let Some(record) = &record {
            bucket.put(&session_key("s", VERSION_FILE), record.clone());
            expected_requests.push("get version.json");
        }
        assert_eq!(a.outcome(&bucket), expected, "{named:?} {record:?}");
        assert_eq!(
            requests(&bucket)[..expected_requests.len()],
            expected_requests
        );
    }
}

/// The name stands at the log's start, which the read of its end misses.
#[test]
fn the_name_comes_from_the_summary_or_else_from_the_log_s_start() {
    let far = other(FIRST_READ as usize);
    let (bucket, a, _) = world(&[start(Some("b")), far, step(None)]);
    assert_eq!(a.outcome(&bucket), elsewhere(None, Some("b")));
    assert_eq!(requests(&bucket), ["list", "range log", "range log"]);

    bucket.put(
        &session_key("s", SUMMARY_FILE),
        summary("s", Some("a"), false),
    );
    assert_eq!(a.outcome(&bucket), Outcome::Record);
    assert_eq!(requests(&bucket), ["list", "range log", "get summary.json"]);

    // One that can't be a machine's name is none, so it contradicts nothing.
    bucket.put(
        &session_key("s", SUMMARY_FILE),
        summary("s", Some("b\nc"), false),
    );
    bucket.put(&session_key("s", VERSION_FILE), version("id-of-a", 1, 1));
    assert_eq!(a.outcome(&bucket), Outcome::Record);
}

/// Both sides went on: a step here isn't in the store's log.
#[test]
fn a_step_the_changed_store_lacks_leaves_it_open() {
    let before = [start(Some("a")), step(Some((A, "a")))];
    let (bucket, a, _) = world(&before);
    a.sync(&bucket);
    let mut lines = before.to_vec();
    lines.push(step(Some((B, "b"))));
    bucket.put(&log_key("s"), log("s", &lines));

    // What isn't a step makes no difference.
    a.append(&[other(1)]);
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));
    a.append(&[step(Some((A, "here-only")))]);
    assert_eq!(a.outcome(&bucket), open(false));
    // The step waits to be sent, then a context file does too, then only the
    // files' manifest.
    let folder = a.folder("s");
    owed::mark(&folder, OwedClass::StateLog).unwrap();
    assert_eq!(a.outcome(&bucket), open(true));
    sync_stamp::mark_owed(&folder, "k", "h").unwrap();
    assert_eq!(a.outcome(&bucket), open(false));
    sync_stamp::forget_owed(&folder, "k").unwrap();
    assert_eq!(a.outcome(&bucket), open(true));
    owed::mark(&folder, OwedClass::ContextManifest).unwrap();
    assert_eq!(a.outcome(&bucket), open(false));
    // Without a stamp the store's log has to show the step.
    std::fs::remove_file(a.folder("s").join("cloud-sync.json")).unwrap();
    assert_eq!(a.outcome(&bucket), open(false));
    a.write("s", &state_file_name("s"), &log("s", &before));
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));

    // The step here is too far back to be in what is read of the store's log,
    // and the stamp still says that it was synced.
    let (bucket, a, _) = world(&before);
    a.sync(&bucket);
    let far = other(FIRST_READ as usize);
    let lines = [&before[..], &[far, step(Some((B, "b")))]].concat();
    bucket.put(&log_key("s"), log("s", &lines));
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));
    a.append(&[other(1)]);
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));
}

/// `log` without its session id.
fn without_id(log: Vec<u8>) -> Vec<u8> {
    let log = String::from_utf8(log).unwrap();
    log.replacen("\"session_id\"", "\"no_id\"", 1).into_bytes()
}

/// The store's log of the name is another session's, whether or not a step
/// waits here: no place is told by it. It takes one request more at most.
#[test]
fn another_session_of_the_name_tells_nothing_of_the_one_here() {
    let short = [start(Some("a")), step(Some((B, "b")))];
    let long = [
        start(Some("a")),
        other(FIRST_READ as usize),
        step(Some((B, "b"))),
    ];
    let theirs = || elsewhere(Some("b"), Some("a"));
    // The unsent step here, the store's new log and its requests.
    for (unsent, new, asked) in [
        (false, &short[..], &["list", "range log"][..]),
        (true, &short[..], &["list", "range log"][..]),
        (false, &long[..], &["list", "range log", "range log"][..]),
        (true, &long[..], &["list", "range log", "range log"][..]),
    ] {
        let (bucket, a, _) = world(&[start(Some("a")), step(Some((A, "a")))]);
        a.sync(&bucket);
        if unsent {
            a.append(&[step(Some((A, "unsent")))]);
            owed::mark(&a.folder("s"), OwedClass::StateLog).unwrap();
        }
        let same_id = log("s", new);
        let other_id = String::from_utf8(same_id.clone())
            .unwrap()
            .replacen("id-s", "id-of-the-new-one", 1)
            .into_bytes();
        bucket.put(&log_key("s"), other_id);
        bucket.asked();
        let session = "s".to_string();
        let another = Outcome::Unread(Unread::AnotherSession { session });
        assert_eq!(a.outcome(&bucket), another, "{unsent}");
        assert_eq!(requests(&bucket), asked, "{unsent}");

        // The same session's log is no other one.
        bucket.put(&log_key("s"), same_id.clone());
        let expected = if unsent { open(true) } else { theirs() };
        assert_eq!(a.outcome(&bucket), expected, "{unsent}");

        // Without an id in one of the two, koto doesn't say it's another
        // session: the store's log counts as before, and no flush is named.
        let expected = if unsent { open(false) } else { theirs() };
        bucket.put(&log_key("s"), without_id(same_id.clone()));
        assert_eq!(a.outcome(&bucket), expected, "{unsent}");
        bucket.put(&log_key("s"), same_id);
        let file = state_file_name("s");
        let here = std::fs::read(a.folder("s").join(&file)).unwrap();
        a.write("s", &file, &without_id(here));
        std::fs::remove_file(a.folder("s").join("cloud-sync.json")).unwrap();
        assert_eq!(a.outcome(&bucket), open(false), "{unsent}");
    }
}

/// One of the two logs has no id and they share no step, so the name may have
/// been used again. No doubt suggests a command then that would put one log in
/// the place of the other.
#[test]
fn logs_that_may_be_two_sessions_suggest_no_command() {
    let first = event("transitioned", json!({"from": "w", "to": "x"})).to_string();
    let found = |here_has_id: bool, store_has_id: bool, last: String, record: &str, id: HomeId| {
        let with = |has_id, log| if has_id { log } else { without_id(log) };
        let before = log("s", &[start(Some("a")), first.clone()]);
        let (bucket, mut a, _) = world(&[]);
        a.this.id = id;
        bucket.put(&log_key("s"), with(here_has_id, before));
        a.sync(&bucket);
        let after = log("s", &[start(Some("a")), last]);
        bucket.put(&log_key("s"), with(store_has_id, after));
        bucket.put(&session_key("s", VERSION_FILE), version(record, 4, 4));
        a.outcome(&bucket)
    };
    let ok = || HomeId::Ok(A.to_string());
    let copied = || HomeId::Copied(A.to_string());
    let replaced = || event("session_absorbed", json!({})).to_string();
    for (here_has_id, store_has_id) in [(true, true), (true, false), (false, true), (false, false)]
    {
        let one_session = here_has_id && store_has_id;
        for (doubt, last, record, id) in [
            (Doubt::AnotherWroteLast, step(None), "id-of-b", ok()),
            (Doubt::Replaced, replaced(), "id-of-b", ok()),
            (Doubt::CopiedHome, step(Some((A, "a"))), "id-of-b", copied()),
        ] {
            let expected = Outcome::Unread(Unread::Doubt {
                doubt,
                course: if one_session {
                    Course::Ticks
                } else {
                    Course::Unsure
                },
                nothing_missing: one_session,
                as_last_synced: false,
            });
            assert_eq!(found(here_has_id, store_has_id, last, record, id), expected);
        }
        let last = step(Some((B, "a")));
        match found(here_has_id, store_has_id, last, "id-of-b", ok()) {
            Outcome::Elsewhere { may_tick_here, .. } => assert_eq!(may_tick_here, one_session),
            other => panic!("{other:?}"),
        }
    }
}

/// A step the store's log shows is proof enough that it's the same session's,
/// so the usual look-up asks for no header.
#[test]
fn a_shared_step_spares_the_header() {
    let far = other(FIRST_READ as usize);
    let before = [start(Some("a")), far, step(Some((A, "a")))];
    let (bucket, a, _) = world(&before);
    a.sync(&bucket);
    let lines = [&before[..], &[step(Some((B, "b")))]].concat();
    bucket.put(&log_key("s"), log("s", &lines));
    bucket.asked();
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), Some("a")));
    assert_eq!(requests(&bucket), ["list", "range log"]);
}

/// The newest session that carries this one on counts, and is the one named.
#[test]
fn a_session_carried_on_by_a_newer_one_goes_by_that_one() {
    let (bucket, a, b) = world(&[step(Some((A, "a"))), fence("s-r2", false)]);
    bucket.put(
        &log_key("s-r2"),
        log("s-r2", &[start(None), step(Some((B, "b")))]),
    );
    let found = a.look(&bucket, "s");
    assert_eq!(found.session, "s-r2");
    assert_eq!(found.outcome, elsewhere(Some("b"), None));
    // Two requests more for each newer session.
    assert_eq!(
        requests(&bucket),
        ["list", "range log", "list", "range log"]
    );
    assert_eq!(b.look(&bucket, "s").outcome, Outcome::Record);
}

/// The copies here show the way to the newest session among them, which
/// alone is asked for.
#[test]
fn a_chain_this_host_has_copies_of_takes_no_request_more() {
    let (bucket, a, _) = world(&[]);
    for (session, last) in [
        ("s", fence("s-r2", false)),
        ("s-r2", fence("s-r3", false)),
        ("s-r3", step(Some((B, "b")))),
    ] {
        let log = log(session, &[start(None), last]);
        bucket.put(&log_key(session), log.clone());
        a.write(session, &state_file_name(session), &log);
        let etag = bucket.etag(&log_key(session)).unwrap();
        Stamp::for_bytes(None, &log_key(session), &etag, &log).save(&a.folder(session));
    }
    let found = a.look(&bucket, "s");
    assert_eq!(found.session, "s-r3");
    assert_eq!(found.outcome, elsewhere(Some("b"), None));
    assert_eq!(requests(&bucket), ["list"]);
}

/// Two places of the store hold the log, and only the session's folder tells
/// which one is its own. With one of them empty the other is.
#[test]
fn a_log_in_two_places_leaves_it_open_and_names_the_folder() {
    let (bucket, a, _) = world(&[]);
    let with_folder = |folder: &Path, lines: &[String]| {
        let header = json!({
            "schema_version": 1, "workflow": "s", "session_id": "id-s",
            "execution_dir": folder,
            // Where the session was started, which may be another folder.
            "origin": {"anchor": "/started/here"},
        });
        format!("{header}\n{}\n", lines.join("\n")).into_bytes()
    };
    let places = [PREFIX, OTHER_PREFIX];
    let other_key = log_key("s").replacen(PREFIX, OTHER_PREFIX, 1);
    let gone = a.dir.path().join("gone");
    for (folder, folder_is_here) in [(a.dir.path(), true), (gone.as_path(), false)] {
        let log = with_folder(folder, &[start(Some("a")), step(Some((A, "a")))]);
        a.write("s", &state_file_name("s"), &log);
        bucket.put(&log_key("s"), log.clone());
        bucket.objects.borrow_mut().remove(&other_key);
        assert_eq!(a.look_under(&bucket, "s", &places).outcome, Outcome::Record);
        bucket.put(&other_key, log);
        let two_places = Unread::TwoPlaces {
            session: "s".to_string(),
            folder: folder.to_path_buf(),
            folder_is_here,
        };
        let found = a.look_under(&bucket, "s", &places);
        assert_eq!(found.outcome, Outcome::Unread(two_places));
    }
}

/// Only the session's own question counts as one that is here, not a copy of
/// another session's with the same id.
#[test]
fn a_copy_of_another_session_s_question_isnt_the_session_s_own() {
    let (_, a, _) = world(&[]);
    let id = "000000000001";
    let put = |area: &str| {
        let area = store::key_path(&a.folder("s").join("ctx"), area);
        std::fs::create_dir_all(&area).unwrap();
        std::fs::write(area.join(id), "{}").unwrap();
    };
    put("koto/copies/id-t");
    assert_eq!(question_in(&a.folder("s"), id), None);
    put("koto/decisions");
    assert_eq!(question_in(&a.folder("s"), id), Some(None));
}

/// A newer session in two places is the one that counts and is named. The
/// older one, which runs here by its own log, never decides instead.
#[test]
fn a_newer_session_in_two_places_isnt_decided_by_the_older_one() {
    let (bucket, a, _) = world(&[]);
    let places = [PREFIX, OTHER_PREFIX];
    let header = json!({
        "schema_version": 1, "workflow": "s-r2", "session_id": "id-s-r2",
        "origin": {"anchor": a.dir.path()},
    });
    let newer = format!("{header}\n{}\n", step(None)).into_bytes();
    a.write("s-r2", &state_file_name("s-r2"), &newer);
    bucket.put(&log_key("s-r2"), newer.clone());
    let other_key = log_key("s-r2").replacen(PREFIX, OTHER_PREFIX, 1);
    bucket.put(&other_key, newer);
    let older = [step(Some((A, "a"))), fence("s-r2", false)];
    bucket.put(&log_key("s"), log("s", &older));
    // Told of the newer one by the store's log, then by a copy here.
    for has_copy in [false, true] {
        if has_copy {
            a.write("s", &state_file_name("s"), &log("s", &older));
        }
        let found = a.look_under(&bucket, "s", &places);
        assert_eq!(found.session, "s-r2");
        let two_places = Unread::TwoPlaces {
            session: "s-r2".to_string(),
            folder: a.dir.path().to_path_buf(),
            folder_is_here: true,
        };
        assert_eq!(found.outcome, Outcome::Unread(two_places));
    }
}

/// The log says which session carried this one on, and anything can stand
/// there. A name no session can have leads to no request, and isn't repeated.
#[test]
fn a_newer_session_s_name_that_cant_be_one_is_never_asked_for() {
    for by in ["../t", "a/b", ""] {
        let (bucket, a, _) = world(&[step(Some((A, "a"))), fence(by, false)]);
        let found = a.look(&bucket, "s");
        let nameless = not_followed(Followed::Superseded, None);
        assert_eq!(found.outcome, nameless, "{by:?}");
        assert_eq!(found.session, "s");
        assert_eq!(requests(&bucket), ["list", "range log"], "{by:?}");
    }
}

/// The start of a newer session's log confirms its id and names its machine.
#[test]
fn a_log_s_start_is_read_once() {
    let (bucket, a, _) = world(&[step(None), fence("s-r2", false)]);
    let long = [start(Some("b")), other(FIRST_READ as usize), step(None)];
    bucket.put(&log_key("s-r2"), log("s-r2", &long));
    bucket.put(&session_key("s-r2", VERSION_FILE), version("id-of-b", 1, 1));
    assert_eq!(a.look(&bucket, "s").outcome, elsewhere(None, Some("b")));
    let of_the_newer = &requests(&bucket)[2..];
    let once = ["list", "range log", "range log", "get version.json"];
    assert_eq!(of_the_newer, once);

    // Nor again when it names no machine.
    let nameless = [other(1), other(FIRST_READ as usize), step(None)];
    bucket.put(&log_key("s-r2"), log("s-r2", &nameless));
    assert_eq!(a.look(&bucket, "s").outcome, elsewhere(None, None));
    assert_eq!(&requests(&bucket)[2..], once);
}

/// `koto session replace` gave the session a new place, under the name `by`.
fn seal(by: &str, prefix: &str, name: &str) -> String {
    let mut line: serde_json::Value = serde_json::from_str(&fence(by, true)).unwrap();
    line["payload"]["by_session_id"] = json!("id-new");
    line["payload"]["place"] = json!({"prefix": prefix, "name": name});
    line.to_string()
}

const NEW_PLACE: &str = "1111111111111111";

/// The session that replaced this one counts, at the place the seal gives and
/// under its name or another, for a home with the copy from before the replace
/// and for one with none.
#[test]
fn a_replaced_session_goes_by_the_one_that_replaced_it() {
    for name in ["s", "t"] {
        let (bucket, a, b) = world(&[step(Some((A, "a"))), seal(name, NEW_PLACE, name)]);
        let new = json!({"schema_version": 1, "workflow": name, "session_id": "id-new"});
        let new_log = |step: String| format!("{new}\n{step}\n").into_bytes();
        let key = log_key(name).replace(PREFIX, NEW_PLACE);
        bucket.put(&key, new_log(step(Some((B, "b")))));
        assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), None));
        assert_eq!(
            requests(&bucket),
            ["list", "range log", "list", "range log"]
        );
        assert_eq!(b.look(&bucket, "s").session, name);
        assert_eq!(b.outcome(&bucket), Outcome::Record);
        a.sync(&bucket);
        assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), None));
        // The older step's id doesn't count for the new session.
        bucket.put(&key, new_log(step(None)));
        assert_eq!(b.outcome(&bucket), Outcome::Record);
    }
}

/// A replacement whose own line names no home stays open, whoever wrote the
/// version record, which isn't asked for: a context key writes it too.
#[test]
fn a_replacement_without_an_id_stays_open_whatever_the_version_record_says() {
    let record = |machine: &str| Some(version(machine, 1, 1));
    let replaced = || event("session_absorbed", json!({})).to_string();
    for named in [None, Some("a"), Some("b")] {
        for record in [
            record("id-of-a"),
            record("id-of-b"),
            Some(b"{".to_vec()),
            None,
        ] {
            let (bucket, a, b) = world(&[start(named), step(Some((A, "a"))), replaced()]);
            if let Some(record) = &record {
                bucket.put(&session_key("s", VERSION_FILE), record.clone());
            }
            for home in [&a, &b] {
                let found = home.outcome(&bucket);
                assert_eq!(found, doubt(Doubt::Replaced), "{named:?} {record:?}");
                assert_eq!(requests(&bucket), ["list", "range log"]);
            }
        }
    }
    // An anchor's line without an id leaves both signs in force.
    let opened = event("anchor_started", json!({})).to_string();
    let (bucket, a, _) = world(&[start(Some("a")), step(Some((B, "b"))), opened]);
    assert_eq!(a.outcome(&bucket), Outcome::Record);
}

/// The place stays open: `s` was closed when the other session took its place,
/// and that one isn't found.
fn not_followed(how: Followed, name: Option<&str>) -> Outcome {
    let name = name.map(str::to_string);
    Outcome::Unread(Unread::NotFollowed { how, name })
}

/// A log that says another session took its place is closed for good, so it
/// never decides instead of one that isn't found.
#[test]
fn a_fence_that_leads_nowhere_leaves_it_open() {
    let world_with = |fence: String| world(&[step(Some((A, "a"))), fence]);
    let b_s = |session: &str| log(session, &[step(Some((B, "b")))]);
    let expect = |bucket: &Bucket, a: &Home, outcome: Outcome| {
        let found = a.look(bucket, "s");
        assert_eq!((found.session.as_str(), found.outcome), ("s", outcome));
    };
    let superseded = || not_followed(Followed::Superseded, Some("s-r2"));
    // The successor isn't in the store yet.
    let (bucket, a, _) = world_with(fence("s-r2", false));
    expect(&bucket, &a, superseded());
    assert_eq!(
        requests(&bucket),
        ["list", "range log", "list", "list"],
        "the last for places of sessions that continue it"
    );
    // Another session has its name.
    bucket.put(&log_key("s-r2"), b_s("another"));
    expect(&bucket, &a, superseded());
    // A seal whose place is another name's, is no place, or holds nothing,
    // or another session than the one it gives.
    for (by, prefix, name) in [
        ("s", NEW_PLACE, "t"),
        ("t", NEW_PLACE, "s"),
        ("s", "../x", "s"),
        ("t", "../x", "t"),
        ("s", NEW_PLACE, "s"),
        ("t", NEW_PLACE, "t"),
    ] {
        let (bucket, a, _) = world_with(seal(by, prefix, name));
        expect(&bucket, &a, not_followed(Followed::Replaced, Some(by)));
        bucket.put(&log_key(name).replace(PREFIX, prefix), b_s("another"));
        expect(&bucket, &a, not_followed(Followed::Replaced, Some(by)));
        // Only a place it can have is asked for.
        let asked = requests(&bucket).len() > 2 * 2;
        assert_eq!(asked, prefix == NEW_PLACE && by == name);
    }
    // A name no session can have, whose place isn't asked for either.
    let (bucket, a, _) = world_with(seal("../t", NEW_PLACE, "../t"));
    expect(&bucket, &a, not_followed(Followed::Replaced, None));
    assert_eq!(requests(&bucket), ["list", "range log"]);
    // A seal without a place, under another name.
    let (bucket, a, _) = world_with(fence("s-r2", true));
    bucket.put(&log_key("s-r2"), b_s("s-r2"));
    expect(&bucket, &a, not_followed(Followed::Replaced, Some("s-r2")));
    assert_eq!(requests(&bucket), ["list", "range log"]);
}

/// Sessions that lead back to one another, or on and on, end the walk, and
/// none of them decides.
#[test]
fn a_chain_with_no_end_leaves_it_open() {
    let (bucket, a, _) = world(&[step(Some((A, "a"))), fence("s-r2", false)]);
    let back = [step(Some((A, "a"))), fence("s", false)];
    bucket.put(&log_key("s-r2"), log("s-r2", &back));
    assert_eq!(a.outcome(&bucket), Outcome::Unread(Unread::Log));
    assert_eq!(requests(&bucket), ["list", "range log"].repeat(3));

    let (bucket, a, _) = world(&[step(Some((A, "a"))), fence("s-1", false)]);
    for n in 1..=MAX_CHAIN_HOPS + 1 {
        let (name, next) = (format!("s-{n}"), format!("s-{}", n + 1));
        let lines = [step(Some((A, "a"))), fence(&next, false)];
        bucket.put(&log_key(&name), log(&name, &lines));
    }
    assert_eq!(a.outcome(&bucket), Outcome::Unread(Unread::Log));
}

/// A newer session started from another folder has another place, which the
/// reference beside the older one names. Only the session the fence names
/// counts, and only a workspace's prefix leads to a request.
#[test]
fn a_newer_session_in_another_place_is_found_by_its_reference() {
    let (bucket, a, b) = world(&[step(Some((A, "a"))), fence("s-r2", false)]);
    let reference = |prefix: &str| session_key("s", &format!("ctx/{CONTINUED_BY}{prefix}/s-r2"));
    let there = |prefix: &str| log_key("s-r2").replacen(PREFIX, prefix, 1);
    let lines = [step(Some((B, "b")))];
    bucket.put(&reference(OTHER_PREFIX), "{}");
    bucket.put(&there(OTHER_PREFIX), log("s-r2", &lines));
    let found = a.look(&bucket, "s");
    assert_eq!(found.session, "s-r2");
    assert_eq!(found.outcome, elsewhere(Some("b"), None));
    let requests_made = ["list", "range log", "list", "list", "list", "range log"];
    assert_eq!(requests(&bucket), requests_made);
    assert_eq!(b.outcome(&bucket), Outcome::Record);

    // Another place that has a session of that name doesn't get in the way.
    bucket.put(&reference(NEW_PLACE), "{}");
    let another = log("another", &[step(Some((A, "a")))]);
    bucket.put(&there(NEW_PLACE), another.clone());
    assert_eq!(a.outcome(&bucket), elsewhere(Some("b"), None));

    // None of them has the id the fence gives.
    bucket.put(&there(OTHER_PREFIX), another);
    let superseded = not_followed(Followed::Superseded, Some("s-r2"));
    assert_eq!(a.outcome(&bucket), superseded);

    // A folder that is no workspace's prefix is never asked for.
    let (bucket, a, _) = world(&[step(Some((A, "a"))), fence("s-r2", false)]);
    bucket.put(&reference("elsewhere"), "{}");
    bucket.put(&there("elsewhere"), log("s-r2", &lines));
    assert_eq!(a.outcome(&bucket), superseded);
    assert_eq!(requests(&bucket), ["list", "range log", "list", "list"]);
}

#[test]
fn an_imported_session_goes_by_the_import() {
    let marker = |prefix: &str, id: &str| {
        json!({"target": {"prefix": prefix, "session": "t", "session_id": id}}).to_string()
    };
    let (bucket, a, b) = world(&[step(Some((A, "a")))]);
    // The second is no workspace's prefix, so nothing may be read there.
    for prefix in [OTHER_PREFIX, "../elsewhere"] {
        bucket.put(
            &format!("{prefix}/t/{}", state_file_name("t")),
            log("t", &[step(Some((A, "a"))), step(Some((B, "b")))]),
        );
    }
    let key = session_key("s", MIGRATED_MARKER);

    bucket.put(&key, marker(OTHER_PREFIX, "id-t"));
    let found = a.look(&bucket, "s");
    assert_eq!(found.session, "t");
    assert_eq!(found.outcome, elsewhere(Some("b"), None));
    assert_eq!(b.look(&bucket, "s").outcome, Outcome::Record);

    // A marker that doesn't lead to the session it names leaves it open, and
    // only a place it could have is asked for.
    let one_read = ["list", "range log", "get migrated.json"];
    for (marker, name, asks_there) in [
        (marker(OTHER_PREFIX, "another-id"), Some("t"), true),
        (marker("../elsewhere", "id-t"), Some("t"), false),
        ("{".to_string(), None, false),
    ] {
        bucket.put(&key, marker.clone());
        bucket.asked();
        let found = a.look(&bucket, "s");
        assert_eq!(found.session, "s", "{marker}");
        assert_eq!(found.outcome, not_followed(Followed::Imported, name));
        assert_eq!(requests(&bucket).len() > one_read.len(), asks_there);
    }
}

/// The store held the log this host synced, and no longer does: another home
/// removed the session, say. The copy here can't tell where it went.
#[test]
fn a_log_gone_from_the_store_leaves_it_open() {
    let gone = || {
        let session = "s".to_string();
        Outcome::Unread(Unread::LogGone { session })
    };
    let removed = || {
        let (bucket, a, _) = world(&[step(Some((A, "a")))]);
        a.sync(&bucket);
        bucket.objects.borrow_mut().clear();
        (bucket, a)
    };
    let (bucket, a) = removed();
    assert_eq!(a.outcome(&bucket), gone());
    assert_eq!(requests(&bucket), ["list"]);

    // The stamp is written only if that works. The version record tells it
    // too, but not one no push has come through for.
    let stamp = |a: &Home| a.folder("s").join(sync_stamp::STAMP_FILE);
    std::fs::remove_file(stamp(&a)).unwrap();
    assert_eq!(a.outcome(&bucket), gone());
    a.write("s", VERSION_FILE, &version("id-of-a", 0, 0));
    assert_eq!(a.outcome(&bucket), Outcome::Record);
    std::fs::remove_file(a.folder("s").join(VERSION_FILE)).unwrap();
    assert_eq!(a.outcome(&bucket), Outcome::Record);

    // The log's own push failed and a context file's came through: the
    // version record is in the store and the log still waits here.
    a.write("s", VERSION_FILE, &version("id-of-a", 1, 1));
    owed::mark(&a.folder("s"), OwedClass::StateLog).unwrap();
    bucket.put(&session_key("s", VERSION_FILE), version("id-of-a", 1, 1));
    assert_eq!(a.outcome(&bucket), Outcome::Record);
    // With that record gone too, somebody removed the session.
    bucket.objects.borrow_mut().clear();
    assert_eq!(a.outcome(&bucket), gone());

    // The stamp is another name's, from before a rename.
    let (bucket, a) = removed();
    let mut renamed = Stamp::load(&a.folder("s")).unwrap();
    renamed.state_key = log_key("t");
    renamed.save(&a.folder("s"));
    assert_eq!(a.outcome(&bucket), Outcome::Record);

    // A store that doesn't answer says nothing of the log.
    let (bucket, a) = removed();
    bucket.failure.set(Some(FailureClass::Denied));
    let denied = Outcome::Unread(Unread::Store(FailureClass::Denied));
    assert_eq!(a.outcome(&bucket), denied);
}

/// Of the places a copy can have, the one that held its log counts.
#[test]
fn a_log_gone_from_the_other_of_two_places_leaves_it_open() {
    let (bucket, a, _) = world(&[step(Some((A, "a")))]);
    a.sync(&bucket);
    bucket.objects.borrow_mut().clear();
    for places in [[PREFIX, OTHER_PREFIX], [OTHER_PREFIX, PREFIX]] {
        let found = a.look_under(&bucket, "s", &places);
        let session = "s".to_string();
        assert_eq!(found.outcome, Outcome::Unread(Unread::LogGone { session }));
    }
}

/// What was synced to another bucket never was in this one.
#[test]
fn a_copy_of_another_bucket_s_session_goes_by_the_copy_here() {
    for (bucket_of_it, held) in [(Some("another"), false), (Some(BUCKET), true), (None, true)] {
        let (bucket, a, _) = world(&[]);
        let mut header = json!({"schema_version": 1, "workflow": "s", "session_id": "id-s"});
        if let Some(name) = bucket_of_it {
            header["origin"] = json!({"store": {"kind": "cloud", "bucket": name}});
        }
        let log = format!("{header}\n{}\n", step(Some((A, "a"))));
        bucket.put(&log_key("s"), log);
        a.sync(&bucket);
        bucket.objects.borrow_mut().clear();
        let refused = matches!(a.outcome(&bucket), Outcome::Unread(Unread::LogGone { .. }));
        assert_eq!(refused, held, "{bucket_of_it:?}");
    }
}

/// The log of a newer session can be gone as well, and that one is named.
#[test]
fn a_newer_session_whose_log_is_gone_is_the_one_named() {
    let (bucket, a, _) = world(&[step(Some((A, "a"))), fence("s-r2", false)]);
    a.sync(&bucket);
    let newer = log("s-r2", &[step(Some((A, "a")))]);
    a.write("s-r2", &state_file_name("s-r2"), &newer);
    Stamp::for_bytes(None, &log_key("s-r2"), "e", &newer).save(&a.folder("s-r2"));
    let found = a.look(&bucket, "s");
    let session = "s-r2".to_string();
    assert_eq!(found.session, session);
    assert_eq!(found.outcome, Outcome::Unread(Unread::LogGone { session }));
}

/// Under this directory's prefix there's only a pointer to the session.
#[test]
fn a_session_of_another_workspace_is_found_by_its_pointer() {
    let bucket = Bucket::default();
    let b = Home::new(B, "b");
    assert_eq!(b.outcome(&bucket), Outcome::NotFound);
    let pointer = |id: &str| json!({"home": OTHER_PREFIX, "session_id": id}).to_string();
    bucket.put(
        &format!("{OTHER_PREFIX}/s/{}", state_file_name("s")),
        log("s", &[step(Some((A, "a")))]),
    );
    bucket.put(&session_key("s", HOME_POINTER), pointer("id-s"));
    bucket.asked();
    assert_eq!(b.outcome(&bucket), elsewhere(Some("a"), None));
    assert_eq!(requests(&bucket), ["list", "get home", "list", "range log"]);
    bucket.put(&session_key("s", HOME_POINTER), pointer("another-id"));
    assert_eq!(b.outcome(&bucket), Outcome::NotFound);
}

/// A copy the store never got is all there is.
#[test]
fn a_session_the_store_doesnt_hold_goes_by_the_copy_here() {
    let (_, a, b) = world(&[]);
    let bucket = Bucket::default();
    for home in [&a, &b] {
        let name = state_file_name("s");
        home.write("s", &name, &log("s", &[step(Some((A, "a")))]));
    }
    assert_eq!(a.outcome(&bucket), Outcome::Record);
    assert_eq!(b.outcome(&bucket), elsewhere(Some("a"), None));
    // Without an id, the copy's own version record is the first sign.
    a.write("s", &state_file_name("s"), &log("s", &[step(None)]));
    a.write("s", VERSION_FILE, &version("id-of-b", 1, 0));
    assert_eq!(a.outcome(&bucket), elsewhere(None, None));
}

#[test]
fn a_log_with_a_damaged_end_cant_be_read() {
    let (bucket, a, _) = world(&[step(Some((A, "a"))), "{".to_string(), other(1)]);
    let outcome = a.outcome(&bucket);
    assert_eq!(outcome, Outcome::Unread(Unread::Log));
}

#[test]
fn a_store_that_fails_is_named_by_how_it_failed() {
    let (bucket, a, _) = world(&[step(Some((A, "a")))]);
    for (class, reason) in [
        (FailureClass::Unreachable, "unreachable"),
        (FailureClass::Timeout, "timeout"),
        (FailureClass::Throttled, "throttled"),
        (FailureClass::Denied, "denied"),
    ] {
        bucket.failure.set(Some(class));
        match a.outcome(&bucket) {
            Outcome::Unread(unread) => assert_eq!(unread.reason(), reason),
            other => panic!("{reason}: {other:?}"),
        }
        // The first failure ends the look-up.
        assert_eq!(requests(&bucket), ["list"], "{reason}");
    }
}

/// Two homes with one id, one of them a copy.
#[test]
fn a_copied_home_has_a_reason_of_its_own() {
    let (bucket, mut a, _) = world(&[step(Some((A, "a")))]);
    a.this.id = HomeId::Copied(A.to_string());
    match a.outcome(&bucket) {
        Outcome::Unread(unread) => assert_eq!(unread.reason(), "copied_home"),
        other => panic!("{other:?}"),
    }
}

/// The step names this machine with another id. One tick here would tell, but
/// not in a session that has ended.
#[test]
fn a_tick_here_is_only_suggested_for_this_machine_s_name() {
    for (machine, ended, suggested) in [("a", false, true), ("a", true, false), ("b", false, false)]
    {
        let (bucket, a, _) = world(&[step(Some((B, machine)))]);
        bucket.put(&session_key("s", SUMMARY_FILE), summary("s", None, ended));
        match a.outcome(&bucket) {
            Outcome::Elsewhere { may_tick_here, .. } => assert_eq!(may_tick_here, suggested),
            other => panic!("{other:?}"),
        }
    }
}

/// What this home would lose by taking the store's copy, told by its own
/// files: a doubt says whether that is nothing.
#[test]
fn nothing_is_missing_only_when_every_local_sign_says_so() {
    let says = |change: &dyn Fn(&Home)| {
        let (bucket, a, _) = world(&[start(Some("a")), step(None)]);
        bucket.put(&session_key("s", VERSION_FILE), version("id-of-b", 4, 4));
        a.sync(&bucket);
        change(&a);
        match a.outcome(&bucket) {
            Outcome::Unread(Unread::Doubt {
                doubt: Doubt::AnotherWroteLast,
                nothing_missing,
                ..
            }) => nothing_missing,
            other => panic!("{other:?}"),
        }
    };
    assert!(says(&|_| {}));
    assert!(!says(&|a| a.append(&[other(1)])));
    assert!(!says(&|a| a.write(
        "s",
        VERSION_FILE,
        &version("id-of-a", 4, 3)
    )));
    assert!(!says(&|a| a.write("s", VERSION_FILE, b"{")));
    assert!(!says(&|a| {
        owed::mark(&a.folder("s"), owed::OwedClass::ContextManifest).unwrap();
    }));
}

/// An unreadable version record: whether the store still has what this home
/// last synced, by both ETags.
#[test]
fn an_unreadable_version_record_says_whether_the_store_changed() {
    let (bucket, a, _) = world(&[start(Some("a")), step(None)]);
    let says = |bucket: &Bucket| match a.outcome(bucket) {
        Outcome::Unread(Unread::Doubt {
            doubt: Doubt::VersionRecord,
            as_last_synced,
            ..
        }) => as_last_synced,
        other => panic!("{other:?}"),
    };
    bucket.put(&session_key("s", VERSION_FILE), "{");
    bucket.put(&session_key("s", MANIFEST), "{}");
    a.sync(&bucket);
    assert!(says(&bucket));
    assert_eq!(
        requests(&bucket),
        ["list", "get version.json", "list manifest.json"]
    );
    bucket.put(&session_key("s", MANIFEST), "{\"k\":1}");
    assert!(!says(&bucket));
    a.sync(&bucket);
    assert!(says(&bucket));
    let longer = log("s", &[start(Some("a")), step(None), other(1)]);
    bucket.put(&log_key("s"), longer);
    assert!(!says(&bucket));
}
