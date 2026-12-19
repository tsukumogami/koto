//! Tests for the orphaned-copy read: the flag, which copies count, when a
//! child is gone, one read per holder and one lookup per child. Every store
//! is a temporary directory; the bucket is in memory and counts its
//! requests.

use std::path::Path;
use std::sync::Mutex;

use super::super::read::tests::{
    bundle_of, copy_of, holder, key_of, note, pointer_body, pointer_bytes, question, record, Host,
    CP, DEC_SID, POS_SID,
};
use super::super::{Envelope, CARRIED};
use super::*;
use crate::session::fleet::{pointer_key, Listed, DISPATCHED_AREA};
use crate::session::state_file_name;

const RP: &str = "1111111111111111";
const ID: &str = "000000000001";

fn put(ctx: &Path, key: &str, bytes: &[u8]) {
    let path = key_path(ctx, key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Put an accepted copy of the open question `id` raised by `child`
/// (session id [`DEC_SID`]) under the session files at `ctx`, and return
/// its identity.
pub(crate) fn plant_copy(ctx: &Path, child: &str, id: &str) -> String {
    let mut body = question(id, "q1");
    body.session.name = child.to_string();
    plant(ctx, child, &body)
}

/// Put `child`'s accepted copy of `body`, whose owner chain is the session
/// `parent`, under the session files at `ctx`; its identity.
fn plant(ctx: &Path, child: &str, body: &DecisionBody) -> String {
    let mut bundle = bundle_of(child, body);
    bundle.decider.owner_chain = vec![holder(CP, "parent", "s-parent")];
    put(
        ctx,
        &key_of(child, &body.session.id, &body.id),
        &bundle.to_bytes().unwrap(),
    );
    put(
        ctx,
        &format!("{DISPATCHED_AREA}/{CP}/{child}"),
        &pointer_bytes(POS_SID),
    );
    format!("{}/{}", body.session.id, body.id)
}

/// [`plant_copy`] of an open `action` need addressed to a person.
pub(crate) fn plant_need(ctx: &Path, child: &str, id: &str) -> String {
    let body = record(
        child,
        DEC_SID,
        id,
        "escalate",
        serde_json::json!({
            "question": "q1", "text": "run it?", "recipient": "person:owner",
            "need_kind": "action",
        }),
    );
    plant(ctx, child, &body)
}

/// Record in `parent`, whose files are at `ctx`, a dismissal of the item
/// `id` that [`plant_copy`] planted.
pub(crate) fn dismiss(host: &Host, ctx: &Path, id: &str) {
    let sid = super::super::session_id_of(&host.backend, "parent").unwrap();
    let mut moot = record(
        "parent",
        &sid,
        "000000000099",
        "moot",
        serde_json::json!({"disposition": "obsolete", "reason": "gone stale"}),
    );
    moot.outcome = "moot".to_string();
    moot.written_by = Some("parent".to_string());
    moot.target = Some(crate::decisions::body::Target {
        name: "child".to_string(),
        id: DEC_SID.to_string(),
        decision: id.to_string(),
    });
    put(
        ctx,
        &format!("{}/{DEC_SID}/{}", crate::decisions::AIMED_AREA, moot.id),
        &serde_json::to_vec(&moot).unwrap(),
    );
}

/// A host whose store holds the session `parent`, and its `ctx/`.
pub(crate) fn parent() -> (Host, std::path::PathBuf) {
    let host = Host::new();
    host.anchor("parent");
    let ctx = host.local().ctx_path("parent");
    (host, ctx)
}

fn reader(host: &Host) -> OrphanedCopies {
    OrphanedCopies::new(host.local().base_dir())
}

// ===== The flag =====

#[test]
fn holds_child_copies_only_with_a_key_under_the_area() {
    let (host, ctx) = parent();
    assert!(!holds_child_copies(&ctx));
    std::fs::create_dir_all(key_path(&ctx, &format!("{AREA}/{CP}/child"))).unwrap();
    assert!(!holds_child_copies(&ctx), "empty directories hold no key");
    plant_copy(&ctx, "child", ID);
    assert!(holds_child_copies(&ctx));

    // A carried key sits deeper than a direct one.
    host.anchor("top");
    let top = host.local().ctx_path("top");
    put(
        &top,
        &format!("{AREA}/{CP}/mid/s-mid/{CARRIED}/{DEC_SID}/{ID}"),
        b"x",
    );
    assert!(holds_child_copies(&top));
}

// ===== Which copies count =====

#[test]
fn orphaned_open_names_the_item_its_kind_and_the_removed_child() {
    let (host, ctx) = parent();
    let identity = plant_copy(&ctx, "child", ID);
    let held = held(&host.backend, "parent");
    assert!(held.keeps());
    assert_eq!(held.unreadable, Vec::<String>::new());
    assert_eq!(held.identities(), vec![identity.clone()]);
    assert_eq!(held.orphaned[0].what, "question");
    assert_eq!(held.orphaned[0].child, "child");
    assert_eq!(held.orphaned[0].child_prefix, CP);
    let text = held.text();
    assert!(text.contains(&identity) && text.contains("child"), "{text}");
}

#[test]
fn orphaned_open_leaves_out_notes_and_copies_that_fail_membership() {
    let (host, ctx) = parent();
    let (key, bytes) = copy_of("child", &note(ID));
    put(&ctx, &key, &bytes);
    put(
        &ctx,
        &format!("{DISPATCHED_AREA}/{CP}/child"),
        &pointer_bytes(POS_SID),
    );
    // No pointer names this one's child.
    let (key, bytes) = copy_of("stranger", &question("000000000002", "q2"));
    put(&ctx, &key, &bytes);
    assert_eq!(held(&host.backend, "parent"), HeldCopies::EMPTY);
}

#[test]
fn orphaned_open_leaves_out_a_dismissed_item_and_keeps_the_one_beside_it() {
    let (host, ctx) = parent();
    plant_copy(&ctx, "child", ID);
    let other = plant_copy(&ctx, "child", "000000000002");
    dismiss(&host, &ctx, ID);
    let held = super::held(&host.backend, "parent");
    assert_eq!(held.identities(), vec![other], "{held:?}");
}

#[test]
fn orphaned_open_leaves_out_a_present_child_but_not_a_later_one_of_its_name() {
    let (host, ctx) = parent();
    let sid = host.anchor("child");
    let mut body = question(ID, "q1");
    body.session.id = sid.clone();
    let (key, bytes) = copy_of("child", &body);
    put(&ctx, &key, &bytes);
    put(
        &ctx,
        &format!("{DISPATCHED_AREA}/{CP}/child"),
        &pointer_bytes(POS_SID),
    );
    assert!(!held(&host.backend, "parent").keeps());

    host.local().cleanup("child").unwrap();
    assert_eq!(
        held(&host.backend, "parent").identities(),
        vec![format!("{sid}/{ID}")]
    );
    host.anchor("child");
    assert!(
        held(&host.backend, "parent").keeps(),
        "another session under the name isn't the child"
    );
}

#[test]
fn orphaned_open_asks_about_the_carrier_of_a_carried_copy() {
    let (host, ctx) = parent();
    let mid = host.anchor("mid");
    let envelope = Envelope::wrap(
        &bundle_of("child", &question(ID, "q1")).to_bytes().unwrap(),
        holder(CP, "mid", &mid),
        pointer_body("s-x"),
    )
    .unwrap()
    .to_bytes()
    .unwrap();
    put(
        &ctx,
        &format!("{AREA}/{CP}/mid/{mid}/{CARRIED}/{DEC_SID}/{ID}"),
        &envelope,
    );
    put(
        &ctx,
        &format!("{DISPATCHED_AREA}/{CP}/mid"),
        &pointer_bytes(&mid),
    );
    assert!(
        !held(&host.backend, "parent").keeps(),
        "the carrier still holds the item"
    );
    host.local().cleanup("mid").unwrap();
    let held = held(&host.backend, "parent");
    assert_eq!(held.identities(), vec![format!("{DEC_SID}/{ID}")]);
    assert_eq!(held.orphaned[0].child, "mid");
}

/// `parent` is responsible for the removed child going by the copy's owner
/// chain, and `moved` holds the copy: `parent`'s dismissal releases it for
/// as long as `parent` is there. A carried copy is judged by the session
/// that raised the item, as the verbs judge it, not by its carrier.
#[test]
fn orphaned_open_leaves_out_what_the_childs_responsible_session_dismissed() {
    for carried in [false, true] {
        let (host, parent_ctx) = parent();
        host.anchor("moved");
        let ctx = host.local().ctx_path("moved");
        if carried {
            let mut bundle = bundle_of("child", &question(ID, "q1"));
            bundle.decider.owner_chain = vec![holder(CP, "parent", "s-parent")];
            let envelope = Envelope::wrap(
                &bundle.to_bytes().unwrap(),
                holder(CP, "mid", "s-mid"),
                pointer_body("s-x"),
            )
            .unwrap();
            put(
                &ctx,
                &format!("{AREA}/{CP}/mid/s-mid/{CARRIED}/{DEC_SID}/{ID}"),
                &envelope.to_bytes().unwrap(),
            );
            put(
                &ctx,
                &format!("{DISPATCHED_AREA}/{CP}/mid"),
                &pointer_bytes("s-mid"),
            );
        } else {
            plant_copy(&ctx, "child", ID);
        }
        assert!(held(&host.backend, "moved").keeps(), "carried={carried}");

        dismiss(&host, &parent_ctx, ID);
        let after = held(&host.backend, "moved");
        assert_eq!(after, HeldCopies::EMPTY, "carried={carried}");

        host.local().cleanup("parent").unwrap();
        assert!(
            held(&host.backend, "moved").keeps(),
            "nobody has decided any more, carried={carried}"
        );
    }
}

#[test]
fn what_lets_a_holder_go_names_commands_that_run_in_it() {
    let (host, ctx) = parent();
    let identity = plant_copy(&ctx, "child", ID);
    let until = held(&host.backend, "parent").until("parent");
    for verb in ["inherit", "dismiss"] {
        let command = format!("koto decisions {verb} {identity} --in parent");
        assert!(until.contains(&command), "{until}");
    }
    plant_copy(&ctx, "child", "000000000002");
    let until = held(&host.backend, "parent").until("parent");
    assert!(until.contains("inherit <identity> --in parent"), "{until}");
}

#[test]
fn orphaned_open_a_copy_that_cant_be_read_keeps_the_holder_and_says_why() {
    let (host, ctx) = parent();
    plant_copy(&ctx, "child", ID);
    put(&ctx, &key_of("child", DEC_SID, ID), b"not a bundle");
    let held = super::held(&host.backend, "parent");
    assert!(held.orphaned.is_empty());
    assert_eq!(held.unreadable.len(), 1, "{held:?}");
    assert!(held.keeps());

    // An area that can't be listed.
    let area = key_path(&ctx, AREA);
    std::fs::remove_dir_all(&area).unwrap();
    std::fs::write(&area, b"a file").unwrap();
    let held = super::held(&host.backend, "parent");
    assert!(held.keeps());
    assert!(
        held.unreadable[0].contains("can't be read"),
        "{:?}",
        held.unreadable
    );
}

// ===== Reads =====

#[test]
fn orphaned_open_reads_nothing_without_the_flag_and_each_holder_once() {
    let (host, ctx) = parent();
    plant_copy(&ctx, "child", ID);
    let mut copies = reader(&host);
    for _ in 0..5 {
        assert_eq!(copies.orphaned_open("parent", false), HeldCopies::EMPTY);
    }
    assert_eq!(copies.areas_read(), 0);
    for _ in 0..5 {
        assert!(copies.orphaned_open("parent", true).keeps());
    }
    assert_eq!(copies.areas_read(), 1);
}

// ===== The bucket =====

#[derive(Default)]
struct Counting {
    objects: BTreeMap<String, Vec<u8>>,
    fail_lookups: bool,
    /// The listings under the children's prefix, which only a lookup sends.
    lookups: Mutex<Vec<String>>,
    requests: Mutex<usize>,
}

impl Counting {
    /// The copy, under `parent`'s `ctx/`, of a question `child` raised.
    fn copy(&mut self, child: &str, id: &str) {
        let mut body = question(id, "q1");
        body.session.name = child.to_string();
        let (key, bytes) = copy_of(child, &body);
        self.objects.insert(format!("{RP}/parent/ctx/{key}"), bytes);
        self.objects.insert(
            pointer_key(RP, "parent", CP, child).unwrap(),
            pointer_bytes(POS_SID),
        );
    }

    /// The state file of a session `name` with id `sid`.
    fn state(&mut self, name: &str, sid: &str) {
        let key = format!("{CP}/{name}/{}", state_file_name(name));
        let line = serde_json::json!({"schema_version": 1, "session_id": sid});
        self.objects.insert(key, format!("{line}\n").into_bytes());
    }

    fn lookups(&self) -> Vec<String> {
        self.lookups.lock().unwrap().clone()
    }
}

impl FleetBucket for Counting {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        *self.requests.lock().unwrap() += 1;
        if prefix.starts_with(&format!("{CP}/")) {
            self.lookups.lock().unwrap().push(prefix.to_string());
            if self.fail_lookups {
                return Err("the bucket answered 503".to_string());
            }
        }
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
        *self.requests.lock().unwrap() += 1;
        Ok(self.objects.get(key).cloned())
    }

    fn fleet_create(&self, _key: &str, _bytes: &[u8]) -> Result<bool, String> {
        panic!("the read writes nothing")
    }

    fn fleet_head(&self, _key: &str) -> Result<bool, String> {
        panic!("a child is looked up by a listing")
    }
}

#[test]
fn orphaned_open_in_the_bucket_looks_up_each_child_once_at_its_own_prefix() {
    let (host, _) = parent();
    let mut bucket = Counting::default();
    bucket.copy("gone", ID);
    bucket.copy("gone", "000000000002");
    bucket.copy("there", "000000000003");
    bucket.state("there", DEC_SID);

    let mut copies = reader(&host);
    for _ in 0..3 {
        let held = copies.orphaned_open_in(&bucket, RP, "parent", true);
        assert_eq!(
            held.identities(),
            vec![format!("{DEC_SID}/{ID}"), format!("{DEC_SID}/000000000002")]
        );
        assert!(held.unreadable.is_empty(), "{held:?}");
    }
    let mut lookups = bucket.lookups();
    lookups.sort();
    assert_eq!(lookups, vec![format!("{CP}/gone"), format!("{CP}/there")]);
}

/// A child renamed with its parent still has its record, here or in the
/// bucket, so its copy under the old name keeps nothing.
#[test]
fn orphaned_open_leaves_out_a_child_renamed_since_its_copy_was_written() {
    let (host, _) = parent();
    let mut bucket = Counting::default();
    bucket.copy("cp.w", ID);
    bucket.state("cp_r1.w", DEC_SID);
    let held = reader(&host).orphaned_open_in(&bucket, RP, "parent", true);
    assert!(!held.keeps(), "{held:?}");

    let (host, ctx) = parent();
    let sid = host.anchor("cp_r1.w");
    let mut body = question(ID, "q1");
    body.session.id = sid;
    body.session.name = "cp.w".to_string();
    plant(&ctx, "cp.w", &body);
    let held = reader(&host).orphaned_open("parent", true);
    assert!(!held.keeps(), "{held:?}");
}

/// One command's reader outlives its removals: a child it found on this
/// host, removed here and from the bucket since, is looked up again, so the
/// check right before its holder goes sees the copy is the only one left.
#[test]
fn orphaned_open_in_the_bucket_sees_a_child_removed_since_it_was_found() {
    let (host, _) = parent();
    let sid = host.anchor("child");
    let mut body = question(ID, "q1");
    body.session.id = sid.clone();
    let (key, bytes) = copy_of("child", &body);
    let mut bucket = Counting::default();
    bucket
        .objects
        .insert(format!("{RP}/parent/ctx/{key}"), bytes);
    bucket.objects.insert(
        pointer_key(RP, "parent", CP, "child").unwrap(),
        pointer_bytes(POS_SID),
    );

    let mut copies = reader(&host);
    let held = copies.orphaned_open_in(&bucket, RP, "parent", true);
    assert!(!held.keeps(), "{held:?}");
    assert!(bucket.lookups().is_empty(), "this host answered");

    host.local().cleanup("child").unwrap();
    for _ in 0..2 {
        let held = copies.orphaned_open_in(&bucket, RP, "parent", true);
        assert_eq!(held.identities(), vec![format!("{sid}/{ID}")]);
    }
    assert_eq!(bucket.lookups().len(), 1, "the bucket is asked once");
}

#[test]
fn orphaned_open_in_the_bucket_asks_nothing_without_the_flag() {
    let (host, _) = parent();
    let mut bucket = Counting::default();
    bucket.copy("gone", ID);
    let held = reader(&host).orphaned_open_in(&bucket, RP, "parent", false);
    assert_eq!(held, HeldCopies::EMPTY);
    assert_eq!(*bucket.requests.lock().unwrap(), 0);
}

#[test]
fn orphaned_open_in_the_bucket_a_failed_lookup_keeps_and_a_reused_name_is_gone() {
    let (host, _) = parent();
    let mut bucket = Counting {
        fail_lookups: true,
        ..Counting::default()
    };
    bucket.copy("child", ID);
    let held = reader(&host).orphaned_open_in(&bucket, RP, "parent", true);
    assert!(held.orphaned.is_empty() && held.keeps(), "{held:?}");
    assert!(held.unreadable[0].contains("503"), "{held:?}");

    bucket.fail_lookups = false;
    bucket.state("child", "s-later");
    let held = reader(&host).orphaned_open_in(&bucket, RP, "parent", true);
    assert_eq!(held.identities(), vec![format!("{DEC_SID}/{ID}")]);
}

#[test]
fn orphaned_open_in_the_bucket_past_the_cap_keeps_the_holder() {
    let (host, _) = parent();
    let mut bucket = Counting::default();
    for i in 0..=MAX_CHILD_LOOKUPS {
        let name = format!("child-{i}");
        bucket.copy(&name, &format!("{i:012}"));
        bucket.state(&name, DEC_SID);
    }
    let held = reader(&host).orphaned_open_in(&bucket, RP, "parent", true);
    assert_eq!(bucket.lookups().len(), MAX_CHILD_LOOKUPS);
    assert!(held.orphaned.is_empty());
    assert_eq!(held.unreadable.len(), 1, "{held:?}");
}
