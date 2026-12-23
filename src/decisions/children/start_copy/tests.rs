//! Tests for the successor's start-copy: the order of the mark, the
//! listing, the puts and the completion marker, what a re-run puts, the cap,
//! and the flat keys of a line of three runs. Every test runs in its own
//! temporary koto root.

use super::super::tests::{is_root, link_path, plant_wrong_link, Tree};
use super::super::{key_path, parse_envelope, Admission};
use super::*;

/// [`Deliver`] over the store that counts the writes it is asked for and
/// fails the put numbered `fail_at` (from 1).
struct Counting<'b> {
    inner: Direct<'b>,
    admits: usize,
    puts: usize,
    fail_at: Option<usize>,
}

impl<'b> Counting<'b> {
    fn new(backend: &'b Backend) -> Counting<'b> {
        Counting {
            inner: Direct(backend),
            admits: 0,
            puts: 0,
            fail_at: None,
        }
    }
}

impl Deliver for Counting<'_> {
    fn admit(
        &mut self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        self.admits += 1;
        self.inner.admit(aim, receiver, holder)
    }

    fn put(&mut self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        self.puts += 1;
        if self.fail_at == Some(self.puts) {
            return Err("the put failed for the test".to_string());
        }
        self.inner.put(target, bytes)
    }
}

/// `parent` with one child, `child`, that raised `n` questions to it, and
/// the successor `succ`. Returns the line, the child's session id and the
/// record ids.
fn a_parent(t: &Tree, n: usize) -> (Line, String, Vec<String>) {
    let p_sid = t.anchor("parent", None);
    let c_sid = t.anchor("child", Some("parent"));
    let ids = (0..n)
        .map(|_| t.write("child", "raise").unwrap().id)
        .collect();
    let s_sid = t.anchor("succ", None);
    let line = Line {
        pred: Place::new("", "parent"),
        pred_sid: p_sid,
        succ: Place::new("", "succ"),
        succ_sid: s_sid,
    };
    (line, c_sid, ids)
}

/// `receiver`'s entry nested under `carrier` (session `carrier_sid`) for
/// `decider_sid`'s record `id`.
fn nested(
    t: &Tree,
    receiver: &str,
    carrier: &str,
    carrier_sid: &str,
    decider_sid: &str,
    id: &str,
) -> PathBuf {
    key_path(
        &t.ctx(receiver),
        &format!(
            "{AREA}/{}/{carrier}/{carrier_sid}/{CARRIED}/{decider_sid}/{id}",
            t.prefix()
        ),
    )
}

fn marker_path(t: &Tree, line: &Line) -> PathBuf {
    key_path(
        &t.ctx(&line.succ.name),
        &complete_key(&line.pred_sid).unwrap(),
    )
}

fn run_counting(t: &Tree, line: &Line, by: &mut Counting<'_>) -> Result<Done, StartCopyError> {
    run_with(&t.backend, line, by, &|| false, MAX_START_COPY_ENTRIES)
}

#[test]
fn each_entry_lands_under_the_predecessor_create_only() {
    let t = Tree::new();
    let (line, c_sid, ids) = a_parent(&t, 1);
    let original = std::fs::read(t.copy_path("parent", "child", &c_sid, &ids[0])).unwrap();

    let done = run(&t.backend, &line).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 1,
            written: 1,
            already_complete: false,
        }
    );

    let path = nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &ids[0]);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(envelope.bundle, original, "the bundle is byte for byte");
    assert_eq!(envelope.via, vec![t.holder("parent", &line.pred_sid)]);
    // S vouches for P by its own delivery link, so its reader accepts it.
    assert!(link_path(&t, "succ", "parent", &line.pred_sid).is_file());
    let copies = read::enumerate_in(&t.backend, "succ", None).unwrap();
    assert_eq!(copies.accepted.len(), 1, "{copies:?}");
    assert!(copies.unlinked.is_empty(), "{copies:?}");
    // Nothing was written in P.
    assert_eq!(t.children_files("parent").len(), 1);
}

#[test]
fn completion_then_mark_removed() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 2);
    run(&t.backend, &line).unwrap();
    assert!(marker_path(&t, &line).is_file());
    assert!(!has_mark(t.local(), "succ"));
    // A run once the marker is there puts nothing and reads no entry.
    let before = super::super::tests::store_hash(&t);
    let mut by = Counting::new(&t.backend);
    assert_eq!(
        run_counting(&t, &line, &mut by).unwrap(),
        Done {
            entries: 0,
            written: 0,
            already_complete: true,
        }
    );
    assert_eq!((by.admits, by.puts), (0, 0));
    assert_eq!(super::super::tests::store_hash(&t), before);
}

#[test]
fn an_unlinked_entry_is_not_copied() {
    let t = Tree::new();
    let (line, c_sid, _) = a_parent(&t, 1);
    // P's link for the child now names another session: nothing in P
    // vouches for the entry.
    plant_wrong_link(&t, "parent", "child", &c_sid);
    let done = run(&t.backend, &line).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 0,
            written: 0,
            already_complete: false,
        }
    );
    assert!(t.children_files("succ").is_empty());
    assert!(marker_path(&t, &line).is_file());
}

#[test]
fn a_failed_put_writes_no_completion_marker() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 2);
    let mut by = Counting::new(&t.backend);
    by.fail_at = Some(2);
    match run_counting(&t, &line, &mut by) {
        Err(StartCopyError::Incomplete { failed }) => assert_eq!(failed.len(), 1),
        other => panic!("expected an incomplete start-copy, got {other:?}"),
    }
    assert!(!marker_path(&t, &line).exists());
    assert!(has_mark(t.local(), "succ"), "the mark stays");
    assert_eq!(t.children_files("succ").len(), 1);

    let done = run(&t.backend, &line).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 2,
            written: 1,
            already_complete: false,
        }
    );
    assert!(marker_path(&t, &line).is_file());
    assert!(!has_mark(t.local(), "succ"));
}

#[test]
fn a_rerun_puts_only_missing_keys() {
    let t = Tree::new();
    let (line, c_sid, ids) = a_parent(&t, 3);
    run(&t.backend, &line).unwrap();
    // A crash after one entry: the others and the marker are gone.
    let kept = nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &ids[0]);
    let kept_bytes = std::fs::read(&kept).unwrap();
    let kept_time = std::fs::metadata(&kept).unwrap().modified().unwrap();
    for id in &ids[1..] {
        std::fs::remove_file(nested(&t, "succ", "parent", &line.pred_sid, &c_sid, id)).unwrap();
    }
    std::fs::remove_file(marker_path(&t, &line)).unwrap();

    let mut by = Counting::new(&t.backend);
    let done = run_counting(&t, &line, &mut by).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 3,
            written: 2,
            already_complete: false,
        }
    );
    assert_eq!(by.puts, 2, "only the missing keys are put");
    assert_eq!(std::fs::read(&kept).unwrap(), kept_bytes);
    assert_eq!(
        std::fs::metadata(&kept).unwrap().modified().unwrap(),
        kept_time
    );
    assert!(marker_path(&t, &line).is_file());
    assert!(!has_mark(t.local(), "succ"));
}

#[test]
fn over_the_cap_refuses_before_reading() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 2);
    let mut by = Counting::new(&t.backend);
    let got = run_with(&t.backend, &line, &mut by, &|| false, 1);
    assert_eq!(got, Err(StartCopyError::OverCap { entries: 2, cap: 1 }));
    assert!(got.unwrap_err().to_string().contains("cap of 1"));
    assert_eq!((by.admits, by.puts), (0, 0));
    assert!(t.children_files("succ").is_empty());
    assert!(!link_path(&t, "succ", "parent", &line.pred_sid).exists());
    assert!(!marker_path(&t, &line).exists());
    assert!(has_mark(t.local(), "succ"), "the refusal stays visible");
}

#[test]
fn the_mark_comes_before_the_listing() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 1);
    let area = t.ctx("parent").join("koto").join("children");
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let got = run(&t.backend, &line);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(got, Err(StartCopyError::Failed(_))), "{got:?}");
    let mark = read_mark(t.local(), "succ")
        .unwrap()
        .expect("the owed mark");
    assert_eq!(mark.pred, "parent");
    assert_eq!(mark.pred_session_id, line.pred_sid);
    assert_eq!(mark.successor_session_id, line.succ_sid);
    assert!(t.children_files("succ").is_empty());
}

/// Make S's `ctx/koto` read-only (so the owed signal can't be written),
/// run `f`, and restore it.
fn with_signal_unwritable<R>(t: &Tree, succ: &str, f: impl FnOnce() -> R) -> R {
    use std::os::unix::fs::PermissionsExt;
    let dir = t.ctx(succ).join("koto");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let got = f();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    got
}

/// With the owed signal unwritable and no mark here, the copy isn't
/// queued: `owe` fails, the start-copy fails as `Unrecorded` before it
/// lists anything, and no mark is left behind.
#[test]
fn an_unwritable_signal_with_no_mark_leaves_the_copy_unrecorded() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 1);
    let owed = with_signal_unwritable(&t, "succ", || owe(&t.backend, &line));
    assert!(owed.is_err(), "{owed:?}");
    assert!(!has_mark(t.local(), "succ"), "no mark without the signal");

    let mut by = Counting::new(&t.backend);
    let got = with_signal_unwritable(&t, "succ", || run_counting(&t, &line, &mut by));
    assert!(matches!(got, Err(StartCopyError::Unrecorded(_))), "{got:?}");
    assert_eq!((by.admits, by.puts), (0, 0));
    assert!(!has_mark(t.local(), "succ"));
    assert!(!marker_path(&t, &line).exists());

    // Once the signal can be written, the same run records and finishes it.
    run(&t.backend, &line).unwrap();
    assert!(marker_path(&t, &line).is_file());
}

/// This line's mark already here queues the copy (the run that wrote it
/// wrote the signal first), so `owe` asks nothing more and succeeds even
/// while the signal can't be written. A mark naming another session
/// doesn't queue this copy: the signal is still written, but `owe` fails
/// and the start-copy reports `Unrecorded`, since nothing on this host
/// would retry it.
#[test]
fn owe_counts_only_this_lines_mark_as_queued() {
    if is_root() {
        return;
    }
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 1);
    owe(&t.backend, &line).unwrap();
    let signal = key_path(&t.ctx("succ"), &owed_key(&line.pred_sid).unwrap());
    std::fs::remove_file(&signal).unwrap();
    let again = with_signal_unwritable(&t, "succ", || owe(&t.backend, &line));
    assert_eq!(again, Ok(()));

    let other = Line {
        succ_sid: "s-a-later-succ".to_string(),
        ..line.clone()
    };
    let got = owe(&t.backend, &other);
    assert!(got.is_err(), "{got:?}");
    assert!(signal.is_file(), "the signal records the other line's copy");
    // The mark it couldn't replace is left as it is.
    let got = run(&t.backend, &other);
    assert!(matches!(got, Err(StartCopyError::Unrecorded(_))), "{got:?}");
    assert_eq!(
        read_mark(t.local(), "succ")
            .unwrap()
            .unwrap()
            .successor_session_id,
        line.succ_sid
    );
}

#[test]
fn a_mark_naming_another_session_is_refused_and_stays() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 1);
    let earlier = Line {
        succ_sid: "s-an-earlier-succ".to_string(),
        ..line.clone()
    };
    let mut by = Counting::new(&t.backend);
    by.fail_at = Some(1);
    assert!(run_counting(&t, &earlier, &mut by).is_err());
    let held = std::fs::read(mark_path(t.local(), "succ")).unwrap();

    // The tick reads the mark and finds another session's id in it.
    assert!(matches!(
        finish_with(&t.backend, "succ", &mut Direct(&t.backend), &|| false),
        Err(StartCopyError::Failed(_))
    ));
    // And a run for this session leaves the other's mark as it is; with no
    // mark of its own here, its copy isn't queued.
    assert!(matches!(
        run(&t.backend, &line),
        Err(StartCopyError::Unrecorded(_))
    ));
    assert_eq!(std::fs::read(mark_path(t.local(), "succ")).unwrap(), held);
}

#[test]
fn a_tick_with_no_mark_does_nothing() {
    let t = Tree::new();
    let (_, _, _) = a_parent(&t, 1);
    let before = super::super::tests::store_hash(&t);
    let mut by = Counting::new(&t.backend);
    assert_eq!(
        finish_with(&t.backend, "succ", &mut by, &|| false),
        Ok(None)
    );
    assert_eq!((by.admits, by.puts), (0, 0));
    assert_eq!(super::super::tests::store_hash(&t), before);
}

#[test]
fn a_tick_finishes_from_the_mark() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 2);
    let mut by = Counting::new(&t.backend);
    by.fail_at = Some(1);
    // The first put failed and the second went in.
    assert!(run_counting(&t, &line, &mut by).is_err());
    assert_eq!(t.children_files("succ").len(), 1);
    let done = finish_with(&t.backend, "succ", &mut Direct(&t.backend), &|| false).unwrap();
    assert_eq!(
        done,
        Some(Done {
            entries: 2,
            written: 1,
            already_complete: false,
        })
    );
    assert!(marker_path(&t, &line).is_file());
    assert!(!has_mark(t.local(), "succ"));
}

#[test]
fn a_late_start_copy_puts_nothing_more_and_stays_owed() {
    let t = Tree::new();
    let (line, _, _) = a_parent(&t, 2);
    let mut by = Counting::new(&t.backend);
    let got = run_with(&t.backend, &line, &mut by, &|| true, MAX_START_COPY_ENTRIES);
    assert!(
        matches!(got, Err(StartCopyError::Incomplete { .. })),
        "{got:?}"
    );
    assert_eq!(by.puts, 0);
    assert!(has_mark(t.local(), "succ"));
}

#[test]
fn start_copy_three_run_line_nests_under_the_nearest_predecessor() {
    let t = Tree::new();
    let (first, c_sid, ids) = a_parent(&t, 1);
    run(&t.backend, &first).unwrap();
    let s3_sid = t.anchor("succ3", None);
    let second = Line {
        pred: Place::new("", "succ"),
        pred_sid: first.succ_sid.clone(),
        succ: Place::new("", "succ3"),
        succ_sid: s3_sid,
    };
    assert_eq!(run(&t.backend, &second).unwrap().entries, 1);

    let path = nested(&t, "succ3", "succ", &first.succ_sid, &c_sid, &ids[0]);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        envelope.via,
        vec![
            t.holder("succ", &first.succ_sid),
            t.holder("parent", &first.pred_sid)
        ]
    );
    for file in t.children_files("succ3") {
        let text = file.to_string_lossy().into_owned();
        assert_eq!(text.matches("/carried/").count(), 1, "nested: {text}");
    }
    let copies = read::enumerate_in(&t.backend, "succ3", None).unwrap();
    assert_eq!(copies.accepted.len(), 1, "{copies:?}");
    // The cap counts the whole line: S2's area holds S1's entries.
    let s4_sid = t.anchor("succ4", None);
    let third = Line {
        pred: Place::new("", "succ3"),
        pred_sid: second.succ_sid.clone(),
        succ: Place::new("", "succ4"),
        succ_sid: s4_sid,
    };
    let mut by = Counting::new(&t.backend);
    assert_eq!(
        run_with(&t.backend, &third, &mut by, &|| false, 0),
        Err(StartCopyError::OverCap { entries: 1, cap: 0 })
    );
}

// ===== Late copies =====

/// Hand `line.pred` over to `line.succ` (named `to`, with the id `to_sid`)
/// as `koto init --supersede` leaves it: the successor's continues link and
/// the predecessor's supersede marker.
fn hand_over(t: &Tree, line: &Line, to: &str, to_sid: &str) {
    crate::session::links::write_continues(
        t.local(),
        &line.succ.name,
        &line.pred.name,
        &crate::session::links::ContinuesHints {
            peer: Default::default(),
            prefix: None,
            holder_session_id: Some(line.succ_sid.clone()),
            holder_prefix: None,
        },
    )
    .unwrap();
    let marker = serde_json::json!({
        "v": 1,
        "successor": {"name": to, "id": to_sid},
        "actor": {},
        "time": "2026-12-01T00:00:00.000Z",
        "decisions_through": null,
    });
    let path = t.ctx(&line.pred.name).join(SUPERSEDED_BY_KEY);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(&marker).unwrap()).unwrap();
}

/// `parent`, its child, and `succ` that took `parent` over. No copy is
/// written yet. Returns the line and the child's session id.
fn handed_over_parent(t: &Tree) -> (Line, String) {
    let (line, c_sid, _) = a_parent(t, 0);
    let sid = line.succ_sid.clone();
    hand_over(t, &line, "succ", &sid);
    (line, c_sid)
}

#[test]
fn put_copy_repeats_into_the_successor_of_a_fenced_receiver() {
    let t = Tree::new();
    let (line, c_sid) = handed_over_parent(&t);
    // An anchor's dispatcher isn't passed on routing, so the record-time
    // copy still lands in `parent`: the late copy the re-check is for.
    let id = t.write("child", "raise").unwrap().id;
    let original = std::fs::read(t.copy_path("parent", "child", &c_sid, &id)).unwrap();
    let path = nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &id);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(envelope.bundle, original);
    assert_eq!(envelope.via, vec![t.holder("parent", &line.pred_sid)]);
    assert!(link_path(&t, "succ", "parent", &line.pred_sid).is_file());
    assert!(spool::list(t.local(), &c_sid).is_empty(), "nothing owed");
}

#[test]
fn put_copy_without_a_marker_puts_nothing_more() {
    let t = Tree::new();
    let (_, c_sid, ids) = a_parent(&t, 1);
    assert!(t.copy_path("parent", "child", &c_sid, &ids[0]).is_file());
    assert!(t.children_files("succ").is_empty());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

#[test]
fn put_copy_to_a_missing_or_other_successor_puts_nothing_more() {
    for (to, other_id) in [("ghost", false), ("succ", true)] {
        let t = Tree::new();
        let (line, c_sid, _) = a_parent(&t, 0);
        let sid = if other_id {
            "s-another".to_string()
        } else {
            line.succ_sid.clone()
        };
        hand_over(&t, &line, to, &sid);
        let id = t.write("child", "raise").unwrap().id;
        assert!(
            t.copy_path("parent", "child", &c_sid, &id).is_file(),
            "{to}"
        );
        assert!(t.children_files("succ").is_empty(), "{to}");
        assert!(spool::list(t.local(), &c_sid).is_empty(), "{to}");
    }
}

/// The start-copy lists first and sees nothing; the copy then lands in the
/// predecessor and the re-check puts it into the successor.
#[test]
fn put_copy_window_listing_first() {
    let t = Tree::new();
    let (line, c_sid) = handed_over_parent(&t);
    assert_eq!(
        run(&t.backend, &line).unwrap(),
        Done {
            entries: 0,
            written: 0,
            already_complete: false,
        }
    );
    let id = t.write("child", "raise").unwrap().id;
    assert!(nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &id).is_file());
    assert_eq!(t.children_files("succ").len(), 1);
}

/// The re-check puts the copy first; the start-copy then finds the same
/// key holding the same bytes and adds nothing.
#[test]
fn put_copy_window_recheck_first() {
    let t = Tree::new();
    let (line, c_sid) = handed_over_parent(&t);
    let id = t.write("child", "raise").unwrap().id;
    let path = nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &id);
    let before = std::fs::read(&path).unwrap();
    let done = run(&t.backend, &line).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 1,
            written: 0,
            already_complete: false,
        }
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(t.children_files("succ").len(), 1, "one key, one copy");
}

/// `parent` -> `succ` -> `succ3`, both hops handed over: `succ`'s
/// continues link and `parent`'s marker, then `succ3`'s and `succ`'s.
/// Nothing is copied yet. Returns both lines and the child's session id.
fn a_line_of_three(t: &Tree, n: usize) -> (Line, Line, String, Vec<String>) {
    let (first, c_sid, ids) = a_parent(t, n);
    let sid = first.succ_sid.clone();
    hand_over(t, &first, "succ", &sid);
    let s3_sid = t.anchor("succ3", None);
    let second = Line {
        pred: Place::new("", "succ"),
        pred_sid: first.succ_sid.clone(),
        succ: Place::new("", "succ3"),
        succ_sid: s3_sid.clone(),
    };
    hand_over(t, &second, "succ3", &s3_sid);
    (first, second, c_sid, ids)
}

/// S3's start-copy of S2 waits while S2 still owes its own copy of S1:
/// it stays owed, writes no completion marker and nothing anywhere. That
/// holds with S2's owed mark here and, on a host without it, from S2's
/// missing completion marker alone. Once S2's copy lands, S3 holds S1's
/// entries nested under S2, `via` both.
#[test]
fn start_copy_waits_while_its_predecessor_owes_its_own() {
    let t = Tree::new();
    let (first, second, c_sid, ids) = a_line_of_three(&t, 1);
    owe(&t.backend, &first).unwrap();
    let mut by = Counting::new(&t.backend);
    let got = run_counting(&t, &second, &mut by);
    assert!(
        matches!(&got, Err(StartCopyError::Waiting(why)) if why.contains("succ")),
        "{got:?}"
    );
    assert_eq!((by.admits, by.puts), (0, 0));
    assert!(!marker_path(&t, &second).exists());
    assert!(has_mark(t.local(), "succ3"), "S3's copy stays owed");
    assert!(t.children_files("succ3").is_empty());
    assert!(t.children_files("succ").is_empty());

    // Without S2's mark, its missing completion marker still says so.
    remove_mark(t.local(), "succ");
    assert!(matches!(
        run(&t.backend, &second),
        Err(StartCopyError::Waiting(_))
    ));
    assert!(!marker_path(&t, &second).exists());

    run(&t.backend, &first).unwrap();
    run(&t.backend, &second).unwrap();
    assert!(marker_path(&t, &second).is_file());
    assert!(!has_mark(t.local(), "succ3"));
    let path = nested(&t, "succ3", "succ", &first.succ_sid, &c_sid, &ids[0]);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        envelope.via,
        vec![
            t.holder("succ", &first.succ_sid),
            t.holder("parent", &first.pred_sid)
        ]
    );
    assert_eq!(t.children_files("succ3").len(), 1, "one key, one copy");
    let copies = read::enumerate_in(&t.backend, "succ3", None).unwrap();
    assert_eq!(copies.accepted.len(), 1, "{copies:?}");
}

/// A line made by a koto with no start-copy: S1 -> S2 is a confirmed
/// supersede hop, but S2 holds neither an owed signal nor a completion
/// marker for S1, and no mark is here. S2 was never owed a copy, so S3's
/// start-copy doesn't wait for one: it finishes and writes its marker.
#[test]
fn start_copy_doesnt_wait_on_a_predecessor_never_owed_a_copy() {
    let t = Tree::new();
    let (_, second, _, _) = a_line_of_three(&t, 1);
    assert!(!key_path(&t.ctx("succ"), OWED_AREA).exists());
    let done = run(&t.backend, &second).unwrap();
    assert_eq!(
        done,
        Done {
            entries: 0,
            written: 0,
            already_complete: false,
        }
    );
    assert!(marker_path(&t, &second).is_file());
    assert!(!has_mark(t.local(), "succ3"));
}

/// The owed signal is written in S before anything is listed and stays
/// once the copy is done, superseded by the completion marker; a P whose
/// signal is there with no marker beside it makes S wait from any host,
/// with no mark of P's here.
#[test]
fn the_owed_signal_outlives_the_mark_and_drives_the_wait() {
    let t = Tree::new();
    let (first, second, _, _) = a_line_of_three(&t, 1);
    owe(&t.backend, &first).unwrap();
    let signal = key_path(&t.ctx("succ"), &owed_key(&first.pred_sid).unwrap());
    assert!(signal.is_file());
    remove_mark(t.local(), "succ");
    assert!(matches!(
        run(&t.backend, &second),
        Err(StartCopyError::Waiting(_))
    ));
    run(&t.backend, &first).unwrap();
    assert!(signal.is_file(), "the signal stays");
    assert!(marker_path(&t, &first).is_file());
    run(&t.backend, &second).unwrap();
    assert!(marker_path(&t, &second).is_file());
}

/// A late copy written to S1 after S3 fenced S2, with both start-copies
/// done, reaches S3: the re-check goes on from S2 to S3, and S3 holds it as
/// its own start-copy of S2 would have, nested under S2 with `via` both.
#[test]
fn put_copy_late_into_the_first_run_reaches_the_third() {
    let t = Tree::new();
    let (first, second, c_sid, _) = a_line_of_three(&t, 0);
    run(&t.backend, &first).unwrap();
    run(&t.backend, &second).unwrap();
    let id = t.write("child", "raise").unwrap().id;
    assert!(t.copy_path("parent", "child", &c_sid, &id).is_file());
    assert!(nested(&t, "succ", "parent", &first.pred_sid, &c_sid, &id).is_file());
    let path = nested(&t, "succ3", "succ", &first.succ_sid, &c_sid, &id);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        envelope.via,
        vec![
            t.holder("succ", &first.succ_sid),
            t.holder("parent", &first.pred_sid)
        ]
    );
    assert!(spool::list(t.local(), &c_sid).is_empty(), "nothing owed");
    let copies = read::enumerate_in(&t.backend, "succ3", None).unwrap();
    assert_eq!(copies.accepted.len(), 1, "{copies:?}");
}

/// A put into the third run that fails leaves the late copy owed, though
/// the first two hops went in; its retry finishes the line.
#[test]
fn put_copy_failed_put_at_a_later_hop_leaves_the_copy_owed() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    let (first, second, c_sid, _) = a_line_of_three(&t, 0);
    run(&t.backend, &first).unwrap();
    run(&t.backend, &second).unwrap();
    let area = key_path(&t.ctx("succ3"), AREA);
    std::fs::create_dir_all(&area).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o555)).unwrap();
    let id = t.write("child", "raise");
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    let id = id.unwrap().id;
    assert!(nested(&t, "succ", "parent", &first.pred_sid, &c_sid, &id).is_file());
    assert!(t.children_files("succ3").is_empty());
    assert_eq!(spool::list(t.local(), &c_sid).len(), 1, "the copy is owed");

    super::super::retry_spooled(&t.backend, "child", &c_sid);
    assert!(nested(&t, "succ3", "succ", &first.succ_sid, &c_sid, &id).is_file());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// A successor put that fails leaves the copy owed in the writer's spool,
/// and its retry puts it into the successor.
#[test]
fn put_copy_failed_successor_put_leaves_the_copy_owed() {
    if is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new();
    let (line, c_sid) = handed_over_parent(&t);
    let ctx = key_path(&t.ctx("succ"), AREA);
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o555)).unwrap();
    let id = t.write("child", "raise");
    std::fs::set_permissions(&ctx, std::fs::Permissions::from_mode(0o755)).unwrap();
    let id = id.unwrap().id;
    assert!(t.copy_path("parent", "child", &c_sid, &id).is_file());
    assert!(t.children_files("succ").is_empty());
    assert_eq!(spool::list(t.local(), &c_sid).len(), 1, "the copy is owed");

    super::super::retry_spooled(&t.backend, "child", &c_sid);
    assert!(nested(&t, "succ", "parent", &line.pred_sid, &c_sid, &id).is_file());
    assert!(spool::list(t.local(), &c_sid).is_empty());
}

/// Seal `parent` as `koto session replace` does, for a successor `to` with
/// the id `to_sid`.
fn seal_as_replaced(t: &Tree, to: &str, to_sid: &str) {
    let fence = crate::engine::persistence::SupersedeFence {
        by: to.to_string(),
        by_session_id: to_sid.to_string(),
        actor: Default::default(),
        at: "2026-12-01T00:00:02.000Z".to_string(),
        replaced: true,
        place: Some(crate::engine::types::SessionPlace {
            prefix: "local".to_string(),
            name: to.to_string(),
        }),
        root: None,
        attempt: None,
        package: None,
    };
    assert!(fence.is_replace_seal());
    crate::engine::persistence::append_supersede_fence(
        &t.local().state_path("parent"),
        &fence,
        &fence.at,
        std::time::Duration::from_secs(1),
    )
    .unwrap();
}

/// A replace sealed the receiver and hasn't swapped its successor in yet:
/// the copy sits where the successor will not have it, so it stays owed,
/// and its retry after the swap puts it into the successor.
#[test]
fn put_copy_into_a_receiver_a_replace_sealed_stays_owed_until_the_swap() {
    let t = Tree::new();
    let (_, c_sid, _) = a_parent(&t, 0);
    let dir = t.local().base_dir().join("parent");
    let log = std::fs::read(t.local().state_path("parent")).unwrap();
    seal_as_replaced(&t, "parent", "s-new");
    let id = t.write("child", "raise").unwrap().id;
    assert_eq!(spool::list(t.local(), &c_sid).len(), 1, "the copy is owed");

    // The swap: the sealed source moves aside, and an unsealed session is
    // at the name.
    std::fs::rename(&dir, t.local().base_dir().join("aside")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(t.local().state_path("parent"), log).unwrap();
    super::super::retry_spooled(&t.backend, "child", &c_sid);
    assert!(t.copy_path("parent", "child", &c_sid, &id).is_file());
    assert!(spool::list(t.local(), &c_sid).is_empty(), "nothing owed");
}

/// The swap came between the put and the re-check: the session at the
/// receiver's name doesn't hold the copy just put there.
#[test]
fn recheck_refuses_a_copy_that_left_with_a_swapped_receiver() {
    let t = Tree::new();
    let (_, c_sid, ids) = a_parent(&t, 1);
    let path = t.copy_path("parent", "child", &c_sid, &ids[0]);
    let bytes = std::fs::read(&path).unwrap();
    let bundle = super::super::parse_bundle(&bytes).unwrap();
    let target = Target::copy(Place::new("", "parent"), &bundle.position, &c_sid, &ids[0]).unwrap();
    recheck(&t.backend, &target, &bytes).unwrap();
    std::fs::remove_file(&path).unwrap();
    let why = recheck(&t.backend, &target, &bytes).unwrap_err();
    assert!(why.contains("replaced"), "{why}");
}

/// A replace that moved the successor to another name (`--as`) leaves the
/// source sealed at its own. A retry is routed by the recorded name, so it
/// would come back here every time and refuse the child's every later
/// record; the copy counts as put.
#[test]
fn put_copy_into_a_receiver_replaced_under_another_name_owes_nothing() {
    let t = Tree::new();
    let (_, c_sid, _) = a_parent(&t, 0);
    seal_as_replaced(&t, "elsewhere", "s-new");
    let id = t.write("child", "raise").unwrap().id;
    assert!(t.copy_path("parent", "child", &c_sid, &id).is_file());
    assert!(spool::list(t.local(), &c_sid).is_empty(), "nothing owed");
}
