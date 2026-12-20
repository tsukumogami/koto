//! Tests for carry-up: the flat key at each hop, the envelope's levels,
//! the mark and its advance, the pending check and what a refusal leaves.
//! Every test runs in its own temporary koto root.

use std::cell::Cell;

use super::super::tests::{plant_wrong_link, store_hash, Tree};
use super::super::{key_path, parse_envelope, Direct, AREA, CARRIED};
use super::*;

/// Carry `holder` up with nothing late.
fn carry(t: &Tree, holder: &str) -> Carry {
    carry_up(&t.backend, holder, &mut Direct(&t.backend), &|| false).unwrap()
}

fn report(c: Carry) -> Report {
    match c {
        Carry::Carried(r) => r,
        other => panic!("expected a carry that put entries, got {other:?}"),
    }
}

fn mark_of(t: &Tree, holder: &str) -> Option<Mark> {
    read_mark(&read::LocalSource::new(t.ctx(holder))).unwrap()
}

/// `<receiver>`'s carried entry from `carrier` (session `carrier_sid`) for
/// `decider_sid`'s record `id`.
fn carried_path(
    t: &Tree,
    receiver: &str,
    carrier: &str,
    carrier_sid: &str,
    decider_sid: &str,
    id: &str,
) -> std::path::PathBuf {
    key_path(
        &t.ctx(receiver),
        &format!(
            "{AREA}/{}/{carrier}/{carrier_sid}/{CARRIED}/{decider_sid}/{id}",
            t.prefix()
        ),
    )
}

fn pending_of(t: &Tree, holder: &str) -> Option<Pending> {
    let source = read::LocalSource::new(t.ctx(holder));
    let count = area_count(t, holder);
    pending(&t.backend, &source, holder, count).unwrap()
}

fn area_count(t: &Tree, holder: &str) -> usize {
    let source = read::LocalSource::new(t.ctx(holder));
    let standing = Standing {
        receiver: holder.to_string(),
        own: crate::decisions::read::read_session(&t.backend, holder),
        host: &t.backend,
    };
    carried_entries(&read::enumerate(&source, None, &standing).unwrap()).len()
}

#[test]
fn one_hop_puts_the_bundle_unchanged_under_a_flat_key_and_marks_it() {
    let t = Tree::new();
    let g_sid = t.anchor("grand", None);
    let p_sid = t.anchor("parent", Some("grand"));
    let c_sid = t.anchor("child", Some("parent"));
    let raised = t.write("child", "raise").unwrap();
    let original = std::fs::read(t.copy_path("parent", "child", &c_sid, &raised.id)).unwrap();

    let r = report(carry(&t, "parent"));
    assert_eq!(r.target.name, "grand");
    assert_eq!((r.count, r.delivered, r.marked), (1, 1, 1));
    assert_eq!(r.failed, vec![]);

    let path = carried_path(&t, "grand", "parent", &p_sid, &c_sid, &raised.id);
    assert_eq!(r.written.len(), 1);
    let envelope = parse_envelope(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(envelope.bundle, original, "the bundle is byte for byte");
    assert_eq!(envelope.via, vec![t.holder("parent", &p_sid)]);
    assert_eq!(envelope.pointers.len(), 1);
    assert_eq!(envelope.pointers[0].holder_session_id, c_sid);
    let mark = mark_of(&t, "parent").unwrap();
    assert_eq!((mark.target.as_str(), mark.count), ("grand", 1));
    assert!(mark_of(&t, "grand").is_none());
    let _ = g_sid;
}

#[test]
fn a_second_carry_of_an_unchanged_area_writes_nothing() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    report(carry(&t, "parent"));

    let before = store_hash(&t);
    assert!(matches!(
        carry(&t, "parent"),
        Carry::UpToDate { count: 1, .. }
    ));
    assert_eq!(store_hash(&t), before);
}

#[test]
fn keys_stay_flat_at_two_and_three_hops_and_every_level_is_listed() {
    let t = Tree::new();
    t.anchor("top", None);
    let g2 = t.anchor("great", Some("top"));
    let g1 = t.anchor("grand", Some("great"));
    let p = t.anchor("parent", Some("grand"));
    let c = t.anchor("child", Some("parent"));
    let raised = t.write("child", "raise").unwrap();
    let original = std::fs::read(t.copy_path("parent", "child", &c, &raised.id)).unwrap();

    report(carry(&t, "parent"));
    let r = report(carry(&t, "grand"));
    assert_eq!(r.target.name, "great");
    let two = carried_path(&t, "great", "grand", &g1, &c, &raised.id);
    let envelope = parse_envelope(&std::fs::read(&two).unwrap()).unwrap();
    assert_eq!(envelope.bundle, original);
    assert_eq!(
        envelope.via,
        vec![t.holder("grand", &g1), t.holder("parent", &p)]
    );
    assert_eq!(envelope.pointers.len(), 2);
    assert_eq!(envelope.pointers[0].holder_session_id, p);

    report(carry(&t, "great"));
    let three = carried_path(&t, "top", "great", &g2, &c, &raised.id);
    let envelope = parse_envelope(&std::fs::read(&three).unwrap()).unwrap();
    assert_eq!(envelope.bundle, original);
    assert_eq!(envelope.via.len(), 3);
    assert_eq!(envelope.pointers.len(), 3);
    for files in [t.children_files("great"), t.children_files("top")] {
        for f in files {
            let tail = f.to_string_lossy().into_owned();
            assert_eq!(tail.matches("/carried/").count(), 1, "{tail}");
        }
    }
}

#[test]
fn answered_and_settled_items_are_carried_as_well_as_open_ones() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    for kind in ["raise", "answer", "settle"] {
        t.write("child", kind).unwrap();
    }
    let r = report(carry(&t, "parent"));
    assert_eq!((r.count, r.delivered), (3, 3));
    assert_eq!(t.children_files("grand").len(), 3);
}

#[test]
fn equal_bytes_already_there_count_and_different_bytes_go_to_the_suffix() {
    let t = Tree::new();
    t.anchor("grand", None);
    let p = t.anchor("parent", Some("grand"));
    let c = t.anchor("child", Some("parent"));
    let first = t.write("child", "raise").unwrap();
    let second = t.write("child", "settle").unwrap();
    report(carry(&t, "parent"));

    // The mark lost: the equal entry counts as written, nothing is added.
    std::fs::remove_file(key_path(&t.ctx("parent"), MARK_KEY)).unwrap();
    let path = carried_path(&t, "grand", "parent", &p, &c, &second.id);
    let r = report(carry(&t, "parent"));
    assert_eq!((r.delivered, r.marked), (2, 2));
    assert_eq!(r.written, Vec::<String>::new());

    // Other bytes at one plain key: that entry goes to the suffixed key.
    std::fs::remove_file(key_path(&t.ctx("parent"), MARK_KEY)).unwrap();
    let other = std::fs::read(carried_path(&t, "grand", "parent", &p, &c, &first.id)).unwrap();
    std::fs::write(&path, other).unwrap();
    let r = report(carry(&t, "parent"));
    assert_eq!(r.delivered, 2);
    assert_eq!(r.written.len(), 1, "{r:?}");
    assert!(r.written[0].contains(&format!("{}~", second.id)), "{r:?}");
}

#[test]
fn a_carry_cut_short_marks_what_it_reached_and_the_next_puts_the_rest() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();
    t.write("child", "raise").unwrap();

    let asked = Cell::new(0);
    let late = || {
        asked.set(asked.get() + 1);
        asked.get() > 1
    };
    let r = report(carry_up(&t.backend, "parent", &mut Direct(&t.backend), &late).unwrap());
    assert_eq!((r.count, r.delivered, r.marked), (2, 1, 1));
    assert_eq!(r.failed.len(), 1);
    assert_eq!(mark_of(&t, "parent").unwrap().count, 1);
    assert_eq!(pending_of(&t, "parent").unwrap().carried, 1);

    let r = report(carry(&t, "parent"));
    assert_eq!((r.delivered, r.marked), (2, 2));
    assert_eq!(r.written.len(), 1, "only the missing one is written");
    assert_eq!(mark_of(&t, "parent").unwrap().count, 2);
    assert_eq!(pending_of(&t, "parent"), None);
}

#[test]
fn an_unlinked_copy_is_neither_carried_nor_counted() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("parent", Some("grand"));
    let c = t.anchor("child", Some("parent"));
    plant_wrong_link(&t, "parent", "child", &c);
    t.write("child", "raise").unwrap();
    assert_eq!(t.children_files("parent").len(), 1, "the copy is put");

    assert_eq!(area_count(&t, "parent"), 0);
    assert_eq!(carry(&t, "parent"), Carry::Empty);
    assert!(t.children_files("grand").is_empty());
    assert_eq!(pending_of(&t, "parent"), None);
}

#[test]
fn the_top_of_a_line_gets_no_mark_and_no_envelope() {
    let t = Tree::new();
    t.anchor("parent", None);
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();

    let before = store_hash(&t);
    assert_eq!(carry(&t, "parent"), Carry::TopLevel);
    assert_eq!(pending_of(&t, "parent"), None);
    assert!(mark_of(&t, "parent").is_none());
    assert_eq!(store_hash(&t), before);
}

#[test]
fn pending_follows_the_count_and_the_target() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("other", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();

    let owed = pending_of(&t, "parent").unwrap();
    assert_eq!(
        (owed.target.as_str(), owed.count, owed.carried),
        ("grand", 1, 0)
    );
    assert_eq!(owed.text(), "holds 1 decision copy not carried up to grand");
    report(carry(&t, "parent"));
    assert_eq!(pending_of(&t, "parent"), None);

    // A new entry lands: held again.
    t.write("child", "settle").unwrap();
    assert_eq!(pending_of(&t, "parent").unwrap().carried, 1);
    report(carry(&t, "parent"));
    assert_eq!(pending_of(&t, "parent"), None);

    // Another session becomes responsible: held again, and the next carry
    // goes there.
    t.reparent("parent", "grand", "other");
    let owed = pending_of(&t, "parent").unwrap();
    assert_eq!((owed.target.as_str(), owed.carried), ("other", 0));
    let r = report(carry(&t, "parent"));
    assert_eq!((r.target.name.as_str(), r.delivered), ("other", 2));
    assert_eq!(pending_of(&t, "parent"), None);
}

/// A refused envelope keeps its bytes and its carrier, and never stops the
/// carrier recording.
#[test]
fn a_refused_envelope_keeps_the_entry_and_the_carrier_still_records() {
    let t = Tree::new();
    t.anchor("grand", None);
    let p = t.anchor("parent", Some("grand"));
    let c = t.anchor("child", Some("parent"));
    let raised = t.write("child", "raise").unwrap();
    plant_wrong_link(&t, "grand", "parent", &p);

    let r = report(carry(&t, "parent"));
    assert_eq!((r.delivered, r.marked), (0, 0));
    assert_eq!(r.failed.len(), 1, "{r:?}");
    assert!(r.failed[0].1.contains("doesn't accept it"), "{r:?}");
    assert!(mark_of(&t, "parent").is_none());

    let recorded = t.write("parent", "raise").unwrap();
    assert!(!recorded.id.is_empty());
    assert!(t.copy_path("parent", "child", &c, &raised.id).is_file());
    assert!(
        pending_of(&t, "parent").is_some(),
        "the carrier is still kept"
    );
}

/// `holder`'s files as the bucket holds them: every file under its `ctx/`
/// at `<prefix>/<holder>/ctx/<key>`.
struct Mirror(std::collections::BTreeMap<String, Vec<u8>>);

impl Mirror {
    fn of(t: &Tree, holder: &str) -> Mirror {
        let root = t.ctx(holder);
        let mut objects = std::collections::BTreeMap::new();
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let key = path.strip_prefix(&root).unwrap().to_str().unwrap();
                    let at = format!("{}/{holder}/ctx/{key}", t.prefix());
                    objects.insert(at, std::fs::read(&path).unwrap());
                }
            }
        }
        Mirror(objects)
    }
}

impl crate::session::fleet::FleetBucket for Mirror {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<crate::session::fleet::Listed>, String> {
        Ok(self
            .0
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| crate::session::fleet::Listed {
                key: k.clone(),
                size: v.len() as u64,
            })
            .collect())
    }

    fn fleet_get(&self, key: &str, _max: usize) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.get(key).cloned())
    }

    fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
        panic!("a keeper check writes nothing")
    }
}

/// What each of the five places that keep a session says of `holder`'s
/// carry: the hierarchy's judgment, the terminal tick, a parent's sweep,
/// an explicit cleanup and the bucket's removal check. Reading them writes
/// nothing.
fn carry_at_every_site(t: &Tree, holder: &str) -> Vec<(&'static str, Option<Pending>)> {
    use crate::decisions::questions::{orphans, sweep_hold, tick_hold, TickHold};
    let before = store_hash(t);
    let of_hold = |hold: Option<TickHold>| match hold {
        Some(TickHold::Copies(held)) => held.owed.carry,
        None => None,
        Some(other) => panic!("held for something else: {other:?}"),
    };
    let base = t.local().base_dir().to_path_buf();
    let hierarchy = super::super::orphaned::OrphanedCopies::new(&base)
        .held(holder, true)
        .owed
        .carry;
    let bucket = super::super::orphaned::OrphanedCopies::new(&base)
        .orphaned_open_in(&Mirror::of(t, holder), &t.prefix(), holder, true)
        .owed
        .carry;
    let out = vec![
        ("hierarchy", hierarchy),
        ("tick", of_hold(tick_hold(&t.backend, holder))),
        ("sweep", of_hold(sweep_hold(&t.backend, holder))),
        ("cleanup", orphans(&t.backend, holder).copies.owed.carry),
        ("bucket", bucket),
    ];
    assert_eq!(store_hash(t), before, "a keeper check wrote to the store");
    out
}

fn everywhere(owed: Option<Pending>) -> Vec<(&'static str, Option<Pending>)> {
    ["hierarchy", "tick", "sweep", "cleanup", "bucket"]
        .into_iter()
        .map(|site| (site, owed.clone()))
        .collect()
}

fn owed(target: &str, count: usize, carried: usize) -> Option<Pending> {
    Some(Pending {
        target: target.to_string(),
        count,
        carried,
    })
}

/// Every place that keeps a session holds it for copies not carried up,
/// releases it once the mark covers them, and holds it again for a new
/// entry and for a new session above it.
#[test]
fn all_five_keeper_sites_hold_and_release_for_the_carry_alike() {
    let t = Tree::new();
    t.anchor("grand", None);
    t.anchor("other", None);
    t.anchor("parent", Some("grand"));
    t.anchor("child", Some("parent"));
    t.write("child", "raise").unwrap();

    assert_eq!(
        carry_at_every_site(&t, "parent"),
        everywhere(owed("grand", 1, 0))
    );
    report(carry(&t, "parent"));
    assert_eq!(carry_at_every_site(&t, "parent"), everywhere(None));

    t.write("child", "settle").unwrap();
    assert_eq!(
        carry_at_every_site(&t, "parent"),
        everywhere(owed("grand", 2, 1))
    );
    report(carry(&t, "parent"));
    assert_eq!(carry_at_every_site(&t, "parent"), everywhere(None));

    t.reparent("parent", "grand", "other");
    assert_eq!(
        carry_at_every_site(&t, "parent"),
        everywhere(owed("other", 2, 0))
    );
    report(carry(&t, "parent"));
    assert_eq!(carry_at_every_site(&t, "parent"), everywhere(None));
}

/// A session started again under its old name holds none of what the old
/// one took: the mark names the old session's id, so the holder is owed
/// again at every keeper site and the next carry puts the entry in the new
/// session.
#[test]
fn a_same_name_replacement_above_still_receives_the_copy() {
    let t = Tree::new();
    let old_sid = t.anchor("grand", None);
    let p_sid = t.anchor("parent", Some("grand"));
    let c_sid = t.anchor("child", Some("parent"));
    let raised = t.write("child", "raise").unwrap();
    report(carry(&t, "parent"));
    assert_eq!(mark_of(&t, "parent").unwrap().target_session_id, old_sid);

    t.remove("grand");
    // The replacement is started by a later command, which never saw the
    // old session's id.
    crate::session::id_check::forget_id(&t.local().state_path("grand"));
    let new_sid = t.anchor("grand", None);
    assert_ne!(new_sid, old_sid);
    let path = carried_path(&t, "grand", "parent", &p_sid, &c_sid, &raised.id);
    assert!(!path.exists());

    assert_eq!(
        carry_at_every_site(&t, "parent"),
        everywhere(owed("grand", 1, 0))
    );
    let r = report(carry(&t, "parent"));
    assert_eq!((r.delivered, r.marked), (1, 1));
    assert!(path.exists(), "the replacement holds the carried copy");
    let mark = mark_of(&t, "parent").unwrap();
    assert_eq!((mark.target_session_id, mark.count), (new_sid, 1));
    assert_eq!(carry_at_every_site(&t, "parent"), everywhere(None));
}
