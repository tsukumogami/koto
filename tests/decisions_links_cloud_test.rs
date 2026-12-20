//! A child's decision copy is accepted by the session it lands in under the
//! cloud backend, through the real binary: redirected past a removed
//! parent, from a child no anchor holds, under a reopened anchor, and into
//! another workspace's prefix. Each needs a delivery link
//! (`koto/child-links/<prefix>/<child>/<session id>`) beside the copy,
//! since the receiver's children pointer doesn't name the child's session.
//!
//! The two homes of `support/fleet_home.rs` share one stand-in bucket
//! (`support/fake_s3.rs`), which records every request.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::Value;

/// `home`'s listing of the open copies `receiver` accepts.
fn open_copies(home: &Home, receiver: &str) -> Value {
    home.ok(&["decisions", "copies", "--in", receiver, "--open", "--json"])
}

fn opened(doc: &Value) -> Vec<String> {
    doc["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {doc}"))
        .iter()
        .map(|i| i["identity"].as_str().unwrap().to_string())
        .collect()
}

/// Start `name` in `home`, dispatched by `by` and held by no anchor.
fn unanchored(home: &Home, name: &str, by: &str) {
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let out = home.run(&[
        "init",
        name,
        "--template",
        template.to_str().unwrap(),
        "--dispatched-by",
        by,
    ]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
}

fn remove(home: &Home, name: &str) {
    let out = home.run(&["session", "cleanup", name, "--force"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
}

/// The bucket area `area` of `receiver` at `prefix`.
fn area(prefix: &str, receiver: &str, area: &str) -> String {
    format!("{prefix}/{receiver}/ctx/koto/{area}/")
}

/// The GETs and PUTs under `receiver`'s areas that a delivery touches, as
/// `(method, area)`, since the last [`FakeS3::clear_requests`].
fn delivery_requests(s3: &FakeS3, prefix: &str, receiver: &str) -> Vec<(String, String)> {
    let under = format!("{prefix}/{receiver}/ctx/koto/");
    s3.requests()
        .iter()
        .filter(|r| r.method == "GET" || r.method == "PUT")
        .filter_map(|r| {
            let area = r.key.strip_prefix(&under)?.split('/').next()?;
            ["dispatched", "child-links", "children"]
                .contains(&area)
                .then(|| (r.method.clone(), area.to_string()))
        })
        .collect()
}

fn requests(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(m, a)| (m.to_string(), a.to_string()))
        .collect()
}

#[test]
fn a_copy_redirected_past_a_removed_parent_is_accepted() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let p = prefix_of(&s3, &a, &top);
    let mid = a.child_of("mid", &top, &a, &s3);
    unanchored(&a, "leaf", &mid);
    // The first copy is what records the chain the next one climbs. Removing
    // `mid` carries the copy it held up to `top`, so `top` holds both.
    let q0 = a.raise("leaf", "q0", &format!("session:{mid}"));
    remove(&a, &mid);
    let q = a.raise("leaf", "q1", "session:leaf");
    let both = vec![q0, q.clone()];
    assert_eq!(opened(&open_copies(&a, &top)), both);
    let links = s3.keys_under(&area(&p, &top, "child-links"));
    let sid = q.split('/').next().unwrap();
    assert_eq!(
        links,
        vec![format!("{}{p}/leaf/{sid}", area(&p, &top, "child-links"))]
    );

    remove(&a, "leaf");
    assert_eq!(opened(&open_copies(&a, &top)), both);
    let kept = a.run(&["session", "cleanup", &top]);
    assert_ne!(kept.code, Some(0), "kept for it: {}", kept.stdout);
}

/// What one delivery asks of the receiver's areas in the bucket: the first
/// that needs a link, one whose link is there, and one its pointer vouches
/// for. The S3 client asks twice for an object that isn't there.
#[test]
fn a_delivery_asks_for_the_pointer_then_the_link_then_puts_the_copy() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let p = prefix_of(&s3, &a, &top);
    unanchored(&a, "leaf", &top);
    s3.clear_requests();
    a.raise_to("leaf", "q1", None);
    assert_eq!(
        delivery_requests(&s3, &p, &top),
        requests(&[
            ("GET", "dispatched"),
            ("GET", "dispatched"),
            ("GET", "child-links"),
            ("GET", "child-links"),
            ("PUT", "child-links"),
            ("PUT", "children"),
        ])
    );
    s3.clear_requests();
    a.raise_to("leaf", "q2", None);
    assert_eq!(
        delivery_requests(&s3, &p, &top),
        requests(&[
            ("GET", "dispatched"),
            ("GET", "dispatched"),
            ("GET", "child-links"),
            ("PUT", "children"),
        ])
    );

    let held = a.child_of("held", &top, &a, &s3);
    a.held("under", &held);
    s3.clear_requests();
    a.raise_to("under", "q3", None);
    assert_eq!(
        delivery_requests(&s3, &p, &top),
        requests(&[("GET", "dispatched"), ("PUT", "children")])
    );
    assert_eq!(opened(&open_copies(&a, &top)).len(), 3);
}

/// The pointer a reopened anchor finds under its dispatcher still names the
/// session before it, in another workspace's prefix: the link names the new
/// one, and what the earlier session sent stays accepted.
#[test]
fn a_reopened_anchor_in_another_prefix_is_accepted_beside_the_session_before_it() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    let first = b.child_of("child", &top, &a, &s3);
    let bp = prefix_of(&s3, &b, &first);
    let pointer = pointer_key(&ap, &top, &bp, &first);
    let before = s3.object(&pointer).expect("the first open's pointer");
    b.held("w1", &first);
    let q1 = b.raise_to("w1", "q1", None);
    remove(&b, "w1");
    remove(&b, &first);

    let again = b.child_of("child", &top, &a, &s3);
    assert_eq!(first, again, "the reopened anchor takes the same name");
    b.held("w2", &again);
    let q2 = b.raise_to("w2", "q2", None);
    assert_eq!(s3.object(&pointer), Some(before), "never rewritten");
    let links = s3.keys_under(&area(&ap, &top, "child-links"));
    assert_eq!(links.len(), 1, "{links:?}");
    assert!(
        links[0].contains(&format!("/child-links/{bp}/{first}/")),
        "{links:?}"
    );
    let mut items = opened(&open_copies(&a, &top));
    items.sort();
    let mut both = vec![q1, q2];
    both.sort();
    assert_eq!(items, both);
}

/// Links vouch for copies and nothing else: the fleet read lists the same
/// questions, and a question with no recipient waits on the same session,
/// whether the receiver holds a link or not.
#[test]
fn a_link_changes_neither_the_fleet_read_nor_routing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    let first = b.child_of("child", &top, &a, &s3);
    remove(&b, &first);
    let again = b.child_of("child", &top, &a, &s3);
    b.held("w", &again);

    // The first question is routed before there is a link, the second after.
    let links = area(&ap, &top, "child-links");
    assert_eq!(s3.keys_under(&links), Vec::<String>::new());
    let unlinked = b.raise_to("w", "q1", None);
    let linked = b.raise_to("w", "q2", None);
    let read = a.fleet_read(&top);
    let held = s3.keys_under(&links);
    assert_eq!(held.len(), 1, "{held:?}");
    for key in &held {
        s3.remove(key);
    }
    assert_eq!(a.fleet_read(&top)["items"], read["items"]);

    let shown = |id: &str| {
        let (_, record) = id.split_once('/').unwrap();
        let mut doc = b.ok(&["decisions", "show", "w", record]);
        doc["decision"]["subject"]["recipient"].take()
    };
    assert_eq!(shown(&unlinked), format!("session:{top}"));
    assert_eq!(shown(&linked), shown(&unlinked));
}

/// A link the bucket refuses leaves the copy owed and unsent, and the next
/// command writes both.
#[test]
fn a_link_the_bucket_refuses_leaves_the_copy_owed() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let p = prefix_of(&s3, &a, &top);
    unanchored(&a, "leaf", &top);
    let state = a.home.join(".koto/sessions/leaf/koto-leaf.state.jsonl");
    let header = std::fs::read_to_string(state).unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    let sid = header["session_id"].as_str().unwrap();
    let link = format!("{}{p}/leaf/{sid}", area(&p, &top, "child-links"));
    let copies = area(&p, &top, "children");
    s3.fail("PUT", &link, 503);
    let q1 = a.raise_to("leaf", "q1", None);
    assert!(s3.object(&link).is_none());
    assert_eq!(s3.keys_under(&copies), Vec::<String>::new());

    s3.clear_faults();
    let q2 = a.raise_to("leaf", "q2", None);
    assert!(s3.object(&link).is_some());
    let mut items = opened(&open_copies(&a, &top));
    items.sort();
    let mut both = vec![q1, q2];
    both.sort();
    assert_eq!(items, both);
}

/// A pull that replaces a host's copy of the receiver brings a link it
/// lacks and leaves one it has as it is.
#[test]
fn a_pull_never_overwrites_a_link_already_there() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let p = prefix_of(&s3, &a, &top);
    unanchored(&a, "leaf", &top);
    let q = a.raise_to("leaf", "q1", None);
    let sid = q.split('/').next().unwrap();
    let key = format!("{}{p}/leaf/{sid}", area(&p, &top, "child-links"));
    let local = a
        .home
        .join(".koto/sessions")
        .join(&top)
        .join("ctx/koto/child-links")
        .join(&p)
        .join("leaf")
        .join(sid);
    let pull = || {
        let out = a.run(&["session", "resolve", &top, "--keep", "remote"]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    };
    let _ = std::fs::remove_file(&local);
    pull();
    let brought = std::fs::read(&local).unwrap();
    assert_eq!(Some(&brought), s3.object(&key).as_ref());

    s3.put(&key, b"{}");
    pull();
    assert_eq!(std::fs::read(&local).unwrap(), brought);
}
