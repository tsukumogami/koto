//! Tests for `koto session ensure`'s walk and steps, over a temporary local
//! store and a counting store in front of it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use super::*;
use crate::decisions::children::tests::{
    body, is_root, plant_wrong_link, read_bundle, store_hash, stored, Tree,
};
use crate::decisions::children::{owed, parse_bundle, Bundle};
use crate::decisions::store::Area;
use crate::decisions::DecisionError;
use crate::session::needed::items;

// ===== Harness =====

/// A value the threads of a run share.
struct Shared<T>(Mutex<T>);

impl<T: Clone> Shared<T> {
    fn new(value: T) -> Self {
        Shared(Mutex::new(value))
    }

    fn get(&self) -> T {
        self.0.lock().unwrap().clone()
    }

    /// Change the value with `f`, returning what it was.
    fn update(&self, f: impl FnOnce(&mut T)) -> T {
        let mut held = self.0.lock().unwrap();
        let was = held.clone();
        f(&mut held);
        was
    }
}

/// A clock that stands still.
struct Still {
    at: Instant,
}

impl Clock for Still {
    fn now(&self) -> Instant {
        self.at
    }
}

/// A clock whose every reading is a minute later than the last, so any
/// deadline made from it has passed by the first check.
struct Racing {
    at: Shared<Instant>,
}

impl Clock for Racing {
    fn now(&self) -> Instant {
        self.at.update(|at| *at += Duration::from_secs(60))
    }
}

/// The tree's store, counting each LIST and put, and failing puts or
/// LISTs on request.
struct Counting<'b> {
    inner: BackendStore<'b>,
    lists: Shared<usize>,
    puts: Shared<Vec<String>>,
    fail_puts: bool,
    fail_lists: bool,
}

impl<'b> Counting<'b> {
    fn new(backend: &'b Backend) -> Self {
        Counting {
            inner: BackendStore(backend),
            lists: Shared::new(0),
            puts: Shared::new(Vec::new()),
            fail_puts: false,
            fail_lists: false,
        }
    }

    fn failing_puts(backend: &'b Backend) -> Self {
        Counting {
            fail_puts: true,
            ..Counting::new(backend)
        }
    }

    fn puts(&self) -> usize {
        self.puts.get().len()
    }
}

impl CopyStore for Counting<'_> {
    fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String> {
        self.lists.update(|n| *n += 1);
        if self.fail_lists {
            return Err("the store can't be reached".to_string());
        }
        self.inner.list_area(receiver, area)
    }

    fn admit(
        &self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        self.inner.admit(aim, receiver, holder)
    }

    fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String> {
        self.inner.source(receiver)
    }

    fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        self.puts.update(|p| p.push(target.key().to_string()));
        if self.fail_puts {
            return Err("the store refused the put".to_string());
        }
        self.inner.put(target, bytes)
    }
}

/// What one run did, with each call to `on_unreached`.
struct Ran {
    report: Report,
    unreached: Vec<(String, Vec<String>)>,
}

fn walk(t: &Tree, store: &dyn CopyStore, sessions: &[&str], clock: &dyn Clock) -> Ran {
    let names: Vec<String> = sessions.iter().map(|s| s.to_string()).collect();
    let deadline = Deadline::new(clock, RUN_DEADLINE);
    let mut unreached = Vec::new();
    let report = run(
        &t.backend,
        store,
        &names,
        &deadline,
        false,
        &[&RetryOwed, &WriteMissing],
        &mut |child, climbed| unreached.push((child.to_string(), climbed.to_vec())),
    );
    Ran { report, unreached }
}

fn now() -> Still {
    Still { at: Instant::now() }
}

/// Every file under `receiver`'s children area, by path.
fn copies_in(t: &Tree, receiver: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    t.children_files(receiver)
        .into_iter()
        .map(|p| {
            let bytes = std::fs::read(&p).unwrap();
            (p, bytes)
        })
        .collect()
}

/// Delete every copy `receiver` holds, as if the records had been written
/// before copies existed, and return them by path.
fn forget_copies(t: &Tree, receiver: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    let held = copies_in(t, receiver);
    for p in held.keys() {
        std::fs::remove_file(p).unwrap();
    }
    held
}

/// `b` with the two times a later writer stamps set to `like`'s, for
/// comparing what two writers built.
fn same_times(mut b: Bundle, like: &Bundle) -> Bundle {
    b.written_at = like.written_at.clone();
    b.first_copy_at = like.first_copy_at.clone();
    b
}

fn spool_entries(t: &Tree, sid: &str) -> Vec<String> {
    spool::list(t.local(), sid)
}

/// An owed copy: the parent's area is unwritable while the child records,
/// then restored. Returns the child's session id, the record id, the
/// copy's path and the spooled bytes.
fn owed_copy(t: &Tree) -> (String, String, PathBuf, Vec<u8>) {
    use std::os::unix::fs::PermissionsExt;
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let ctx = t.ctx("parent");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o500)).unwrap();
    let first = t.write("child", "raise").unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o700)).unwrap();
    let spooled = spool::read(t.local(), &c_sid, &first.id).unwrap().unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &first.id);
    (c_sid, first.id, path, spooled.bytes)
}

// ===== The walk =====

#[test]
fn the_walk_visits_children_before_the_sessions_they_report_to() {
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("a1", Some("top"));
    t.anchor("b2", Some("a1"));
    t.anchor("c3", Some("b2"));
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["a1", "b2", "c3", "top"], &now());
    // `top` reports to no one, so it has nothing to copy.
    assert_eq!(ran.report.visited, vec!["c3", "b2", "a1"]);
    assert!(ran.report.landed(), "{:?}", ran.report);
}

#[test]
fn each_visited_session_lists_its_receiving_area_once() {
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("a1", Some("top"));
    t.anchor("b2", Some("a1"));
    t.anchor("c3", Some("b2"));
    for s in ["a1", "b2", "c3"] {
        t.write(s, "raise").unwrap();
        t.write(s, "settle").unwrap();
    }
    for s in ["top", "a1", "b2"] {
        forget_copies(&t, s);
    }
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["a1", "b2", "c3", "top"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(store.lists.get(), 3, "one LIST per child per level");
    assert_eq!(store.puts(), 6);
}

// ===== Owed copies =====

#[test]
fn an_owed_spool_is_put_byte_identical_and_removed() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, _, path, bytes) = owed_copy(&t);
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(spool_entries(&t, &c_sid).is_empty());
    assert_eq!(store.puts(), 1, "the owed copy, and no second write of it");
}

#[test]
fn an_uncommitted_spool_is_discarded_and_nothing_is_put() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let mut commit = |_: &crate::decisions::body::DecisionBody| -> Result<(), DecisionError> {
        Err(DecisionError::new("x", "boom"))
    };
    store::write_in_with(
        &t.backend,
        "child",
        &Area::Decisions,
        |id| Ok(body("child", id, "raise", "x")),
        &mut commit,
    )
    .unwrap_err();
    assert_eq!(spool_entries(&t, &c_sid).len(), 1);

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(spool_entries(&t, &c_sid).is_empty());
    assert_eq!(store.puts(), 0);
    assert!(t.children_files("parent").is_empty());
}

#[test]
fn a_copy_already_there_with_the_same_bytes_counts_as_written() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, _, path, bytes) = owed_copy(&t);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();

    let ran = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(ran.report.written.len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(spool_entries(&t, &c_sid).is_empty());
    assert_eq!(t.children_files("parent").len(), 1, "no second copy");
}

#[test]
fn a_copy_already_there_with_other_bytes_moves_to_its_suffixed_key() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, id, path, bytes) = owed_copy(&t);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{\"other\":true}").unwrap();

    let ran = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{\"other\":true}",
        "never overwritten"
    );
    let suffixed: Vec<PathBuf> = t
        .children_files("parent")
        .into_iter()
        .filter(|p| p != &path)
        .collect();
    assert_eq!(suffixed.len(), 1);
    let name = suffixed[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let (head, hex) = name.split_once('~').unwrap();
    assert_eq!(head, id);
    assert_eq!(hex.len(), 16);
    assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(std::fs::read(&suffixed[0]).unwrap(), bytes);
    assert!(spool_entries(&t, &c_sid).is_empty());
}

// ===== Missing copies =====

#[test]
fn a_missing_copy_is_what_the_record_time_writer_builds() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let first = t.write("child", "raise").unwrap();
    let second = t.write("child", "settle").unwrap();
    let before = forget_copies(&t, "parent");
    assert_eq!(before.len(), 2);

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(store.lists.get(), 1);
    for id in [&first.id, &second.id] {
        let path = t.copy_path("parent", "child", &c_sid, id);
        let original = parse_bundle(&before[&path]).unwrap();
        let again = read_bundle(&path);
        assert_eq!(
            again.record.body.as_bytes(),
            stored(&t, "child", id).as_slice()
        );
        assert_eq!(same_times(again, &original), original);
    }
    assert!(spool_entries(&t, &c_sid).is_empty());
}

#[test]
fn a_receiver_from_another_store_is_not_written() {
    use crate::session::store_context::{self, StoreRef};
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    forget_copies(&t, "parent");
    // The parent's header, as this host holds it, records a cloud store.
    let log = t
        .backend
        .session_dir("parent")
        .join(crate::session::state_file_name("parent"));
    let text = std::fs::read_to_string(&log).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(first).unwrap();
    header["origin"] = serde_json::json!({
        "anchor": "/w",
        "store": {"kind": "cloud", "base": "/h", "bucket": "b"},
    });
    std::fs::write(&log, format!("{header}\n{rest}")).unwrap();
    let _resolved = store_context::set_resolved_for_test(StoreRef::local());

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(!ran.report.landed());
    assert_eq!(store.puts(), 0);
    assert_eq!(store.lists.get(), 0);
    assert!(t.children_files("parent").is_empty());
    assert_eq!(ran.report.failed.len(), 1, "{:?}", ran.report);
    assert_eq!(ran.report.failed[0].0, "child");
    assert!(
        ran.report.failed[0].1.contains("another session store"),
        "{}",
        ran.report.failed[0].1
    );
}

#[test]
fn a_second_run_writes_nothing() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    forget_copies(&t, "parent");
    let first = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
    assert!(first.report.landed(), "{:?}", first.report);
    let spool_dir = spool::dir(t.local(), &c_sid);
    let spool_before = spool_dir.exists().then(|| spool_entries(&t, &c_sid));
    let hash = store_hash(&t);

    // Every put fails now, so the run passes only if it attempts none.
    let store = Counting::failing_puts(&t.backend);
    let second = walk(&t, &store, &["child", "parent"], &now());
    assert!(second.report.landed(), "{:?}", second.report);
    assert_eq!(second.report.exit_code(), 0);
    assert_eq!(store.puts(), 0);
    assert!(second.report.written.is_empty());
    assert_eq!(
        spool_dir.exists().then(|| spool_entries(&t, &c_sid)),
        spool_before
    );
    assert_eq!(store_hash(&t), hash);
}

#[test]
fn backfill_copies_writes_only_what_is_missing_and_nothing_the_second_time() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let kept = t.write("child", "raise").unwrap();
    let lost = t.write("child", "settle").unwrap();
    let lost_path = t.copy_path("parent", "child", &c_sid, &lost.id);
    std::fs::remove_file(&lost_path).unwrap();
    let kept_path = t.copy_path("parent", "child", &c_sid, &kept.id);
    let kept_bytes = std::fs::read(&kept_path).unwrap();

    let clock = now();
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let store = Counting::new(&t.backend);
    let report = backfill_copies(&t.backend, &store, "child", &deadline);
    assert!(report.landed(), "{report:?}");
    assert_eq!(store.puts(), 1);
    assert!(lost_path.exists());
    assert_eq!(std::fs::read(&kept_path).unwrap(), kept_bytes);

    let hash = store_hash(&t);
    let store = Counting::failing_puts(&t.backend);
    let report = backfill_copies(&t.backend, &store, "child", &deadline);
    assert!(report.landed(), "{report:?}");
    assert_eq!(store.puts(), 0);
    assert_eq!(store_hash(&t), hash);
}

#[test]
fn backfill_copies_on_a_session_already_copied_writes_nothing() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    let hash = store_hash(&t);
    let clock = now();
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let store = Counting::failing_puts(&t.backend);
    let report = backfill_copies(&t.backend, &store, "child", &deadline);
    assert!(report.landed(), "{report:?}");
    assert_eq!(store.puts(), 0);
    assert_eq!(store_hash(&t), hash);
}

// ===== The redirect =====

#[test]
fn with_the_parent_gone_the_copy_goes_to_the_session_responsible() {
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("mid", Some("top"));
    t.anchor("leaf", Some("mid"));
    let written = t.write("leaf", "raise").unwrap();
    t.remove("mid");
    let top_before = t.children_files("top").len();

    let ran = walk(&t, &Counting::new(&t.backend), &["leaf", "top"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(
        !t.session_dir("mid").exists(),
        "nothing is written under the gone parent"
    );
    let top_after = t.children_files("top");
    assert_eq!(top_after.len(), top_before + 1);
    assert!(top_after
        .iter()
        .any(|p| p.file_name().unwrap().to_str().unwrap() == written.id));
    assert!(ran.unreached.is_empty());
}

#[test]
fn with_the_parent_gone_an_owed_copy_is_reaimed_with_the_same_bytes() {
    use std::os::unix::fs::PermissionsExt;
    if is_root() {
        return;
    }
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("mid", Some("top"));
    let l_sid = t.anchor("leaf", Some("mid"));
    let ctx = t.ctx("mid");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o500)).unwrap();
    let written = t.write("leaf", "raise").unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o700)).unwrap();
    let spooled = spool::read(t.local(), &l_sid, &written.id)
        .unwrap()
        .unwrap();
    t.remove("mid");

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["leaf", "top"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(
        !t.session_dir("mid").exists(),
        "nothing under the gone parent"
    );
    let landed: Vec<PathBuf> = t
        .children_files("top")
        .into_iter()
        .filter(|p| p.file_name().unwrap().to_str().unwrap() == written.id)
        .collect();
    assert_eq!(landed.len(), 1, "{landed:?}");
    let key = landed[0].to_string_lossy().into_owned();
    assert!(key.contains(&l_sid), "under the leaf's session id: {key}");
    assert!(key.contains("/leaf/"), "under the leaf's name: {key}");
    assert_eq!(std::fs::read(&landed[0]).unwrap(), spooled.bytes);
    assert!(spool_entries(&t, &l_sid).is_empty());
}

#[test]
fn with_the_parent_reachable_nothing_is_redirected() {
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("mid", Some("top"));
    let l_sid = t.anchor("leaf", Some("mid"));
    let written = t.write("leaf", "raise").unwrap();
    forget_copies(&t, "mid");
    let top = copies_in(&t, "top");

    let ran = walk(
        &t,
        &Counting::new(&t.backend),
        &["leaf", "mid", "top"],
        &now(),
    );
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(t.copy_path("mid", "leaf", &l_sid, &written.id).exists());
    assert_eq!(copies_in(&t, "top"), top, "the grandparent gets nothing");
}

/// An open question raised in `leaf`, landed in `top` by one walk, with the
/// real children pointers in place: `leaf` was dispatched by `top` when
/// `direct`, else by `mid`, which `top` dispatched and which is then gone.
/// Returns the tree, `leaf`'s session id and the question's id.
fn question_landed_in_top(direct: bool) -> (Tree, String, String) {
    use crate::session::fleet::{write_pointer, PointerWrite};
    let t = Tree::new();
    t.anchor("top", None);
    let parent = if direct {
        "top"
    } else {
        t.anchor("mid", Some("top"));
        let wrote = write_pointer(&t.backend, "mid");
        assert!(matches!(wrote, PointerWrite::Written { .. }), "{wrote:?}");
        "mid"
    };
    let l_sid = t.anchor("leaf", Some(parent));
    let wrote = write_pointer(&t.backend, "leaf");
    assert!(matches!(wrote, PointerWrite::Written { .. }), "{wrote:?}");
    let written = store::write(&t.backend, "leaf", |id| {
        let mut b = body("leaf", id, "escalate", "which one?");
        b.session.id = l_sid.clone();
        b.subject.insert("question".into(), "q1".into());
        b.subject
            .insert("recipient".into(), format!("session:{parent}").into());
        Ok(b)
    })
    .unwrap();
    if !direct {
        t.remove("mid");
    }
    let ran = walk(&t, &Counting::new(&t.backend), &["leaf", "top"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(
        t.copy_path("top", "leaf", &l_sid, &written.id).exists(),
        "the copy's file is in top"
    );
    (t, l_sid, written.id)
}

/// What `top` makes of the copy landed there, before and after `leaf` goes.
fn assert_top_answers_for_the_question(direct: bool) {
    use crate::decisions::children::{orphaned, read};
    let (t, l_sid, id) = question_landed_in_top(direct);
    let key = format!("{AREA}/{}/leaf/{l_sid}/{id}", t.prefix());
    let copy = read::read_copy_in(&t.backend, "top", &key);
    assert!(copy.is_ok(), "top's reader accepts the copy: {copy:?}");
    assert!(
        !orphaned::held(&t.backend, "leaf").keeps(),
        "nothing keeps leaf once its copy landed"
    );
    t.remove("leaf");
    let held = orphaned::held(&t.backend, "top");
    assert_eq!(held.identities(), vec![format!("{l_sid}/{id}")], "{held:?}");
    assert!(held.keeps(), "top is kept for the question leaf left");
}

#[test]
fn a_copy_landed_in_the_dispatcher_is_accepted_and_keeps_it() {
    assert_top_answers_for_the_question(true);
}

#[test]
fn a_copy_redirected_past_a_gone_parent_is_accepted_and_keeps_its_receiver() {
    assert_top_answers_for_the_question(false);
}

// ===== No reachable session =====

#[test]
fn an_unreached_child_is_handed_on_once_and_nothing_is_written() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    t.remove("parent");
    t.remove("grand");
    let hash = store_hash(&t);

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child"], &now());
    assert_eq!(
        ran.unreached,
        vec![(
            "child".to_string(),
            vec!["parent".to_string(), "grand".to_string()]
        )]
    );
    assert_eq!(ran.report.unreached, vec!["child"]);
    assert!(ran.report.visited.is_empty());
    assert_eq!(store.puts() + store.lists.get(), 0);
    assert_eq!(store_hash(&t), hash);
    assert!(
        ran.report.landed(),
        "an unreached child leaves the exit to needed"
    );
}

#[test]
fn the_siblings_of_an_unreached_child_are_still_written() {
    let t = Tree::new();
    t.anchor("parent", None);
    let s_sid = t.anchor("sibling", Some("parent"));
    t.anchor("orphan", Some("gone"));
    t.write("orphan", "raise").unwrap();
    let written = t.write("sibling", "raise").unwrap();
    forget_copies(&t, "parent");

    let ran = walk(
        &t,
        &Counting::new(&t.backend),
        &["orphan", "parent", "sibling"],
        &now(),
    );
    assert_eq!(ran.unreached.len(), 1);
    assert_eq!(ran.unreached[0].0, "orphan");
    assert!(t
        .copy_path("parent", "sibling", &s_sid, &written.id)
        .exists());
}

// ===== Failures and the deadline =====

#[test]
fn a_store_that_fails_after_the_mark_leaves_the_mark() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "raise").unwrap();
    forget_copies(&t, "parent");

    let store = Counting::failing_puts(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(!ran.report.landed());
    assert_eq!(ran.report.exit_code(), 1);
    assert_eq!(ran.report.owed.len(), 1);
    assert_eq!(spool_entries(&t, &c_sid), vec![written.id.clone()]);

    // What `needed` reads: the copy is owed.
    assert_eq!(owed::read(t.local(), "child").records, vec![written.id]);
}

#[test]
fn an_unreachable_store_exits_non_zero_and_puts_nothing() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    forget_copies(&t, "parent");

    let store = Counting {
        fail_lists: true,
        ..Counting::new(&t.backend)
    };
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert_eq!(ran.report.exit_code(), 1);
    assert_eq!(ran.report.failed.len(), 1);
    assert_eq!(store.puts(), 0);
    assert!(copies_in(&t, "parent").is_empty());
    assert!(spool_entries(&t, &c_sid).is_empty());
}

#[test]
fn a_clock_past_the_deadline_puts_nothing_and_exits_non_zero() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    forget_copies(&t, "parent");

    let store = Counting::new(&t.backend);
    let clock = Racing {
        at: Shared::new(Instant::now()),
    };
    let ran = walk(&t, &store, &["child", "parent"], &clock);
    assert!(ran.report.stopped);
    assert_eq!(ran.report.unread, ["child", "parent"]);
    assert_eq!(ran.report.exit_code(), 1);
    assert_eq!(store.puts(), 0);
    assert!(copies_in(&t, "parent").is_empty());
    assert!(spool_entries(&t, &c_sid).is_empty());
}

#[test]
fn the_run_deadline_is_inside_the_teardown_budget() {
    assert!(RUN_DEADLINE < Duration::from_secs(10));
}

// ===== A run stopped before it checked a session =====

/// A clock a test moves by hand.
struct Stepped {
    at: Shared<Instant>,
}

impl Stepped {
    fn pass_the_deadline(&self) {
        self.at.update(|at| *at += RUN_DEADLINE);
    }
}

impl Clock for Stepped {
    fn now(&self) -> Instant {
        self.at.get()
    }
}

/// The tree's store, running `on_list` before each LIST answers.
struct OnList<'b> {
    inner: BackendStore<'b>,
    on_list: &'b (dyn Fn() + Sync),
}

impl CopyStore for OnList<'_> {
    fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String> {
        (self.on_list)();
        self.inner.list_area(receiver, area)
    }

    fn admit(
        &self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        self.inner.admit(aim, receiver, holder)
    }

    fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String> {
        self.inner.source(receiver)
    }

    fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        self.inner.put(target, bytes)
    }
}

/// `parent`, and `child` holding one settled decision recorded before
/// copies existed: nothing open, nothing spooled, no copy.
fn settled_and_uncopied() -> Tree {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.write("child", "settle").unwrap();
    forget_copies(&t, "parent");
    assert_eq!(kept(&t), Vec::<String>::new(), "nothing keeps it yet");
    t
}

/// What `needed`'s item rule keeps the path for: the sessions named.
/// `needed` exits 1 exactly when there is one.
fn kept(t: &Tree) -> Vec<String> {
    kept_among(t, &["child", "parent"])
}

/// [`kept`] for a path holding those of `sessions` that still exist.
fn kept_among(t: &Tree, sessions: &[&str]) -> Vec<String> {
    let (kept, unread) = judged(t, sessions);
    assert_eq!(unread, None);
    kept
}

/// The sessions [`kept_among`] names, and why the verdict on them isn't
/// sure, when it isn't.
fn judged(t: &Tree, sessions: &[&str]) -> (Vec<String>, Option<String>) {
    let names: Vec<String> = sessions
        .iter()
        .map(|n| n.to_string())
        .filter(|n| t.session_dir(n).exists())
        .collect();
    let (verdict, _) = items::judge_items(&t.backend, &names, &names, &[], &mut |s| {
        items::responsible_name(&t.backend, s)
    });
    let kept = verdict.kept.into_iter().map(|k| k.session).collect();
    (kept, verdict.unread)
}

/// A later run with nothing in its way lands the copy and releases the path.
fn a_clean_run_releases(t: &Tree) {
    let store = Counting::new(&t.backend);
    let ran = walk(t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(store.puts(), 1);
    assert_eq!(kept(t), Vec::<String>::new());

    let hash = store_hash(t);
    let store = Counting::new(&t.backend);
    walk(t, &store, &["child", "parent"], &now());
    assert_eq!(store.puts(), 0);
    assert_eq!(store_hash(t), hash, "a second run changed the store");
}

#[test]
fn a_failed_list_keeps_the_path_for_a_settled_decision() {
    let t = settled_and_uncopied();
    let store = Counting {
        fail_lists: true,
        ..Counting::new(&t.backend)
    };
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert_eq!(ran.report.exit_code(), 1);
    assert_eq!(kept(&t), ["child"]);
    a_clean_run_releases(&t);
}

#[test]
fn a_deadline_passed_before_the_visit_keeps_the_path_for_a_settled_decision() {
    let t = settled_and_uncopied();
    let clock = Racing {
        at: Shared::new(Instant::now()),
    };
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &clock);
    assert!(ran.report.stopped);
    assert!(ran.report.visited.is_empty());
    assert_eq!(kept(&t), ["child"]);
    a_clean_run_releases(&t);
}

#[test]
fn a_deadline_passed_during_the_list_keeps_the_path_for_a_settled_decision() {
    let t = settled_and_uncopied();
    let clock = Stepped {
        at: Shared::new(Instant::now()),
    };
    let store = OnList {
        inner: BackendStore(&t.backend),
        on_list: &|| clock.pass_the_deadline(),
    };
    let ran = walk(&t, &store, &["child", "parent"], &clock);
    assert!(ran.report.stopped);
    assert_eq!(ran.report.visited, ["child"]);
    assert_eq!(kept(&t), ["child"]);
    a_clean_run_releases(&t);
}

#[test]
fn a_run_killed_during_the_list_keeps_the_path_for_a_settled_decision() {
    let t = settled_and_uncopied();
    let store = OnList {
        inner: BackendStore(&t.backend),
        on_list: &|| panic!("killed"),
    };
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        walk(&t, &store, &["child", "parent"], &now())
    }));
    assert!(killed.is_err());
    assert_eq!(kept(&t), ["child"]);
    a_clean_run_releases(&t);
}

/// A record whose bytes don't read as a decision can't be copied, so the
/// run says so and the path stays.
#[test]
fn a_record_that_cannot_be_read_keeps_the_path_and_is_reported() {
    let t = settled_and_uncopied();
    let dir = t.ctx("child").join("koto/decisions");
    let record = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| is_decision_id(&p.file_name().unwrap().to_string_lossy()))
        .unwrap();
    std::fs::write(&record, b"{not json").unwrap();
    let ran = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
    assert_eq!(ran.report.failed.len(), 1, "{:?}", ran.report);
    assert_eq!(ran.report.exit_code(), 1);
    let (kept, unread) = judged(&t, &["child", "parent"]);
    assert_eq!(kept, ["child"]);
    let unread = unread.expect("the damaged record is reported");
    assert!(
        unread.contains("of session child can't be read"),
        "{unread}"
    );
}

/// [`Counting`], failing only the LISTs of `receiver`'s area.
struct FailingAt<'b> {
    inner: BackendStore<'b>,
    receiver: &'b str,
}

impl CopyStore for FailingAt<'_> {
    fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String> {
        if receiver.name == self.receiver {
            return Err("the store can't be reached".to_string());
        }
        self.inner.list_area(receiver, area)
    }

    fn admit(
        &self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        self.inner.admit(aim, receiver, holder)
    }

    fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String> {
        self.inner.source(receiver)
    }

    fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        self.inner.put(target, bytes)
    }
}

/// The child's check fails and its parent's, made after it, doesn't: the
/// run still fails and the path holding both is still kept, for the child.
/// The parent's own good check says nothing for its child, whose copy goes
/// to the next session up when the parent is removed anyway.
#[test]
fn a_parent_checked_after_its_child_failed_does_not_release_the_path() {
    let t = Tree::new();
    t.anchor("top", None);
    t.anchor("parent", Some("top"));
    t.anchor("child", Some("parent"));
    t.write("child", "settle").unwrap();
    t.write("parent", "settle").unwrap();
    forget_copies(&t, "parent");
    forget_copies(&t, "top");
    let all = ["child", "parent", "top"];
    let store = FailingAt {
        inner: BackendStore(&t.backend),
        receiver: "parent",
    };
    let ran = walk(&t, &store, &all, &now());
    assert_eq!(ran.report.visited, ["child", "parent"]);
    assert_eq!(ran.report.failed.len(), 1, "{:?}", ran.report);
    assert_eq!(ran.report.failed[0].0, "child");
    assert_eq!(ran.report.exit_code(), 1);
    assert!(unchecked::is_marked(t.local(), "child").unwrap());
    assert!(!unchecked::is_marked(t.local(), "parent").unwrap());
    assert_eq!(kept_among(&t, &all), ["child"]);

    t.remove("parent");
    assert_eq!(kept_among(&t, &all), ["child"]);
    let before = copies_in(&t, "top").len();
    let ran = walk(&t, &Counting::new(&t.backend), &["child", "top"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(copies_in(&t, "top").len(), before + 1);
    assert_eq!(kept_among(&t, &all), Vec::<String>::new());
}

/// The parent goes after a run that never got to check the child: the
/// child's mark stays, though there is no session left to copy to.
#[test]
fn a_mark_an_earlier_run_left_outlives_the_parent() {
    let t = settled_and_uncopied();
    let store = Counting {
        fail_lists: true,
        ..Counting::new(&t.backend)
    };
    walk(&t, &store, &["child", "parent"], &now());
    t.remove("parent");
    let ran = walk(&t, &Counting::new(&t.backend), &["child"], &now());
    assert_eq!(ran.report.unreached, ["child"]);
    assert_eq!(kept(&t), ["child"]);
}

/// With the parent already gone at the first run, the child is reported and
/// left with no mark, by a full run and by one that refuses the path.
#[test]
fn an_unreached_child_with_only_settled_decisions_gets_no_mark() {
    let t = settled_and_uncopied();
    t.remove("parent");
    let ran = walk(&t, &Counting::new(&t.backend), &["child"], &now());
    assert_eq!(ran.report.unreached, ["child"]);
    assert!(!unchecked::is_marked(t.local(), "child").unwrap());

    let clock = now();
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let report = mark_refused(&t.backend, &["child".to_string()], &deadline);
    assert_eq!(report.unreached, ["child"]);
    assert!(!unchecked::is_marked(t.local(), "child").unwrap());
}

/// An unreached child whose records can't be listed isn't taken for one with
/// nothing to copy: it is reported, the run fails, and it keeps its mark.
#[test]
fn an_unreached_child_whose_records_cannot_be_listed_is_reported() {
    let t = settled_and_uncopied();
    t.remove("parent");
    let dir = t.ctx("child").join("koto/decisions");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, b"").unwrap();
    let ran = walk(&t, &Counting::new(&t.backend), &["child"], &now());
    assert_eq!(ran.report.unreached, ["child"]);
    assert_eq!(ran.report.failed.len(), 1, "{:?}", ran.report);
    assert!(ran.report.failed[0].1.contains("can't be listed"));
    assert_eq!(ran.report.exit_code(), 1);
    assert!(unchecked::is_marked(t.local(), "child").unwrap());
}

/// The sessions the run didn't finish checking are named and counted, the
/// one it stopped at included.
#[test]
fn every_session_not_checked_by_the_deadline_is_unread() {
    let t = Tree::new();
    t.anchor("parent", None);
    for child in ["a", "b", "c"] {
        t.anchor(child, Some("parent"));
        t.write(child, "settle").unwrap();
    }
    forget_copies(&t, "parent");
    let clock = Stepped {
        at: Shared::new(Instant::now()),
    };
    let store = OnList {
        inner: BackendStore(&t.backend),
        on_list: &|| clock.pass_the_deadline(),
    };
    let ran = walk(&t, &store, &["a", "b", "c", "parent"], &clock);
    // They are visited side by side, so how many had begun varies.
    assert!(!ran.report.visited.is_empty());
    assert_eq!(ran.report.unread, ["a", "b", "c"]);
    assert!(ran.report.failed.is_empty(), "{:?}", ran.report);
    assert_eq!(
        ran.report.summary()["unread"],
        serde_json::json!(["a", "b", "c"])
    );
    assert_eq!(ran.report.exit_code(), 1);
}

/// A run that ends with sessions an earlier one had left unchecked too names
/// them as stuck; the first run to leave them doesn't.
#[test]
fn a_session_two_runs_did_not_finish_checking_is_stuck() {
    let t = settled_and_uncopied();
    let stopped_run = || {
        let clock = Stepped {
            at: Shared::new(Instant::now()),
        };
        let store = OnList {
            inner: BackendStore(&t.backend),
            on_list: &|| clock.pass_the_deadline(),
        };
        walk(&t, &store, &["child", "parent"], &clock).report
    };
    let first = stopped_run();
    assert_eq!(first.unread, ["child"]);
    assert!(first.stuck.is_empty(), "{first:?}");
    let second = stopped_run();
    assert_eq!(second.unread, ["child"]);
    assert_eq!(second.stuck, ["child"]);
    assert_eq!(second.summary()["stuck"], serde_json::json!(["child"]));
    let third = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
    assert!(third.report.landed(), "{:?}", third.report);
    assert!(third.report.stuck.is_empty());
}

/// A session no one dispatched has no copies to land, so a mark left on it
/// goes.
#[test]
fn a_session_that_reports_to_no_one_keeps_no_mark() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.write("parent", "settle").unwrap();
    assert!(unchecked::mark(t.local(), "parent").unwrap());
    let ran = walk(&t, &Counting::new(&t.backend), &["parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert!(!unchecked::is_marked(t.local(), "parent").unwrap());
}

// ===== Scale =====

/// 50 sessions holding 500 open items between them, each copied at
/// record time, as the removal path finds them: one parent and 49
/// children, ten of them with 11 open asks and the rest with 10.
fn fifty_sessions_five_hundred_items() -> (Tree, Vec<String>) {
    let t = Tree::new();
    t.anchor("parent", None);
    let mut names = vec!["parent".to_string()];
    for i in 0..49 {
        let child = format!("child-{i:02}");
        t.anchor(&child, Some("parent"));
        let records = if i < 10 { 11 } else { 10 };
        for _ in 0..records {
            t.write(&child, "raise").unwrap();
        }
        names.push(child);
    }
    assert_eq!(t.children_files("parent").len(), 500);
    (t, names)
}

#[test]
fn ensure_and_needed_finish_inside_the_budget_on_fifty_sessions_and_five_hundred_items() {
    let (t, names) = fifty_sessions_five_hundred_items();
    let sessions: Vec<&str> = names.iter().map(String::as_str).collect();

    let store = Counting::new(&t.backend);
    let started = Instant::now();
    let ran = walk(&t, &store, &sessions, &SystemClock);
    let took = started.elapsed();
    assert!(!ran.report.stopped, "the deadline ended the run");
    assert!(ran.report.landed(), "{:?}", ran.report.failed);
    assert_eq!(ran.report.visited.len(), 49);
    assert_eq!(store.lists.get(), 49, "one LIST per child");
    assert_eq!(store.puts(), 0, "every copy is already there");
    assert!(took < Duration::from_secs(10), "ensure took {took:?}");

    let started = Instant::now();
    let (verdict, _) = items::judge_items(&t.backend, &names, &names, &[], &mut |s| {
        items::responsible_name(&t.backend, s)
    });
    let took = started.elapsed();
    assert_eq!(verdict.unread_count, 0);
    assert!(took < Duration::from_secs(10), "needed took {took:?}");
}

#[test]
fn a_run_the_deadline_cuts_off_leaves_what_it_marked_owed() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let first = t.write("child", "raise").unwrap();
    let second = t.write("child", "settle").unwrap();
    forget_copies(&t, "parent");

    // The clock passes the deadline between the mark and the puts: it reads
    // a minute later once both copies are spooled.
    struct AfterMarking<'t> {
        start: Instant,
        spool: PathBuf,
        _t: &'t Tree,
    }
    impl Clock for AfterMarking<'_> {
        fn now(&self) -> Instant {
            let marked = std::fs::read_dir(&self.spool).map_or(0, |d| d.count());
            if marked < 2 {
                self.start
            } else {
                self.start + Duration::from_secs(60)
            }
        }
    }
    let clock = AfterMarking {
        start: Instant::now(),
        spool: spool::dir(t.local(), &c_sid),
        _t: &t,
    };
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &clock);
    assert!(ran.report.stopped);
    assert_eq!(ran.report.exit_code(), 1);
    assert_eq!(store.puts(), 0);
    let mut owed = spool_entries(&t, &c_sid);
    owed.sort();
    let mut want = vec![first.id, second.id];
    want.sort();
    assert_eq!(owed, want, "marked before the deadline, so owed after it");
}

// ===== A receiving session that doesn't accept the copy =====

/// A copy in the receiving session's store that it doesn't accept isn't
/// taken as there: the run fails and the child stays marked, on every run,
/// until something vouches for it.
#[test]
fn a_refused_session_keeps_its_mark_and_fails_the_run() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let wrong = plant_wrong_link(&t, "parent", "child", &c_sid);
    t.write("child", "settle").unwrap();
    assert_eq!(copies_in(&t, "parent").len(), 1, "put, and not accepted");
    for _ in 0..2 {
        let ran = walk(&t, &Counting::new(&t.backend), &["child", "parent"], &now());
        assert!(!ran.report.landed(), "{:?}", ran.report);
        let (session, why) = &ran.report.failed[0];
        assert_eq!(session, "child");
        assert!(why.contains("isn't accepted by"), "{why}");
        assert_eq!(kept(&t), vec!["child".to_string()]);
    }

    std::fs::remove_file(wrong).unwrap();
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(store.puts(), 0, "the copy there is accepted now");
    assert_eq!(kept(&t), Vec::<String>::new());
}

/// A listed copy written under an earlier, never linked session id of the
/// child's position isn't accepted, so it's written again beside it. The
/// one before it is left as it was.
#[test]
fn a_listed_copy_from_an_unlinked_position_is_written_again() {
    let t = Tree::new();
    t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let written = t.write("child", "settle").unwrap();
    let path = t.copy_path("parent", "child", &c_sid, &written.id);
    let mut bundle = read_bundle(&path);
    bundle.position.session_id = "s-earlier".into();
    let old = bundle.to_bytes().unwrap();
    std::fs::write(&path, &old).unwrap();

    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(std::fs::read(&path).unwrap(), old, "never overwritten");
    let held = copies_in(&t, "parent");
    assert_eq!(held.len(), 2, "{:?}", held.keys());
    let again = held.keys().find(|p| **p != path).unwrap();
    assert_eq!(read_bundle(again).position.session_id, c_sid);

    let store = Counting::new(&t.backend);
    walk(&t, &store, &["child", "parent"], &now());
    assert_eq!(store.puts(), 0, "and only once");
}

// ===== An owed start-copy =====

/// `parent`, with a child that raised two questions to it, and its
/// successor `succ`, a top-level session whose start-copy is owed: the mark
/// is written and nothing is copied yet.
fn an_owed_start_copy(t: &Tree) -> start_copy::Line {
    let p_sid = t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    t.write("child", "raise").unwrap();
    let s_sid = t.anchor("succ", None);
    let line = start_copy::Line {
        pred: Place::new("", "parent"),
        pred_sid: p_sid,
        succ: Place::new("", "succ"),
        succ_sid: s_sid,
    };
    start_copy::owe(&t.backend, &line).unwrap();
    line
}

fn names(sessions: &[&str]) -> Vec<String> {
    sessions.iter().map(|s| s.to_string()).collect()
}

/// The pass finishes the copy of a successor the walk itself never visits
/// (it reports to no one), through the run's store, and clears the mark.
#[test]
fn finish_start_copies_finishes_an_owed_copy() {
    let t = Tree::new();
    let line = an_owed_start_copy(&t);
    let store = Counting::new(&t.backend);
    let clock = now();
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let report = finish_start_copies(
        &t.backend,
        &store,
        &names(&["child", "parent", "succ"]),
        &deadline,
        false,
    );
    assert!(report.landed(), "{report:?}");
    assert_eq!(store.puts(), 2);
    assert_eq!(report.written.len(), 2);
    assert_eq!(t.children_files("succ").len(), 2);
    assert!(!start_copy::has_mark(t.local(), "succ"));
    let marker = key_path(
        &t.ctx("succ"),
        &start_copy::complete_key(&line.pred_sid).unwrap(),
    );
    assert!(marker.is_file());

    // A second pass has no mark to act on and puts nothing.
    let store = Counting::new(&t.backend);
    let report = finish_start_copies(&t.backend, &store, &names(&["succ"]), &deadline, false);
    assert!(report.landed(), "{report:?}");
    assert_eq!(store.puts(), 0);
}

/// Past the deadline the pass puts nothing, the successor is unread, the
/// mark stays, and the run exits 1.
#[test]
fn finish_start_copy_respects_the_deadline() {
    let t = Tree::new();
    an_owed_start_copy(&t);
    let store = Counting::new(&t.backend);
    let clock = Racing {
        at: Shared::new(Instant::now()),
    };
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let report = finish_start_copies(&t.backend, &store, &names(&["succ"]), &deadline, false);
    assert!(report.stopped);
    assert_eq!(report.unread, ["succ"]);
    assert_eq!(report.exit_code(), 1);
    assert_eq!(store.puts(), 0);
    assert!(t.children_files("succ").is_empty());
    assert!(start_copy::has_mark(t.local(), "succ"));
}

/// A deadline that passes after the first put leaves the rest owed: the
/// entry not put is reported, and the mark stays for the next run.
#[test]
fn finish_start_copy_cut_off_midway_stays_owed() {
    let t = Tree::new();
    an_owed_start_copy(&t);
    let clock = Stepped {
        at: Shared::new(Instant::now()),
    };
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    struct PassOnPut<'b> {
        inner: Counting<'b>,
        clock: &'b Stepped,
    }
    impl CopyStore for PassOnPut<'_> {
        fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String> {
            self.inner.list_area(receiver, area)
        }
        fn admit(
            &self,
            aim: Option<&Aim>,
            receiver: &Place,
            holder: &Holder,
        ) -> Result<Admission, String> {
            self.inner.admit(aim, receiver, holder)
        }
        fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String> {
            self.inner.source(receiver)
        }
        fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
            let put = self.inner.put(target, bytes);
            self.clock.pass_the_deadline();
            put
        }
    }
    let store = PassOnPut {
        inner: Counting::new(&t.backend),
        clock: &clock,
    };
    let report = finish_start_copies(&t.backend, &store, &names(&["succ"]), &deadline, false);
    assert_eq!(store.inner.puts(), 1);
    assert!(report.stopped);
    assert_eq!(report.owed.len(), 1, "{report:?}");
    assert_eq!(report.exit_code(), 1);
    assert!(start_copy::has_mark(t.local(), "succ"));
}

/// koto#1110: a spool another command delivers and removes between the
/// retry's list and its read isn't reported as owed.
#[test]
fn a_spool_delivered_between_the_list_and_the_read_is_not_reported_owed() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (c_sid, id, path, bytes) = owed_copy(&t);
    crate::decisions::children::tests::deliver_after_the_list(
        spool::path(t.local(), &c_sid, &id),
        path.clone(),
        bytes.clone(),
    );
    let store = Counting::new(&t.backend);
    let ran = walk(&t, &store, &["child", "parent"], &now());
    assert!(
        crate::decisions::children::AFTER_SPOOL_LIST.with(|h| h.borrow().is_none()),
        "the hook ran"
    );
    assert!(ran.report.owed.is_empty(), "{:?}", ran.report.owed);
    assert!(ran.report.landed(), "{:?}", ran.report);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(spool_entries(&t, &c_sid).is_empty());
}
