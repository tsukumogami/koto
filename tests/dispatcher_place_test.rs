//! A question to the session that dispatched the raiser, when the anchor's
//! record places that dispatcher in the wrong workspace (koto#1187).
//!
//! An anchor opened with `KOTO_DISPATCHER_ANCHOR` and no
//! `KOTO_DISPATCHER_PREFIX` used to record its own workspace as the
//! dispatcher's, so the dispatcher counted as a session of another tree.
//! Anchors holding such a record must route as if it were right, a session
//! that only shares the dispatcher's name must never be taken for it, and a
//! lookup that can't finish must say so.
//!
//! Every koto here runs in a scratch home; the cloud tests use the
//! in-process endpoint from `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::Value;

/// Another workspace directory of `home`'s machine: the same store, cache
/// and machine name.
fn workspace(home: &Home, name: &str) -> Home {
    let root = tempfile::TempDir::new().unwrap();
    let ws = mk(root.path().join(name));
    Home {
        _root: root,
        home: home.home.clone(),
        cache: home.cache.clone(),
        ws,
        machine: home.machine.clone(),
        endpoint: home.endpoint.clone(),
    }
}

/// How a test's commands reach their store: `cloud` or `local`.
#[derive(Clone, Copy)]
struct Store(&'static str);

const CLOUD: Store = Store("cloud");
const LOCAL: Store = Store("local");

impl Store {
    fn run(self, home: &Home, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut all = vec![("KOTO_SESSION_BACKEND", self.0)];
        all.extend_from_slice(env);
        home.run_env(&all, args)
    }

    fn ok(self, home: &Home, env: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.run(home, env, args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out
    }

    fn anchor(self, home: &Home, harness: &str, env: &[(&str, &str)]) -> String {
        let arg = format!("--harness-session={harness}");
        self.ok(
            home,
            env,
            &["session", "anchor", "open", &arg, "--source=startup"],
        );
        format!("anchor-{harness}")
    }

    /// Start workflow `name` held by `anchor`, dispatched by `by` when one
    /// is named.
    fn held(self, home: &Home, name: &str, anchor: &str, by: Option<&str>) {
        let template = home.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        if let Some(by) = by {
            args.extend(["--dispatched-by", by]);
        }
        self.ok(home, &[("KOTO_ANCHOR", anchor)], &args);
    }

    fn raise(self, home: &Home, session: &str, question: &str, to: Option<&str>) -> Out {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let to = to.map(|to| format!("recipient={to}"));
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--by",
            "session",
            "--subject",
            &q,
            "--subject",
            &text,
        ];
        if let Some(to) = &to {
            args.extend(["--subject", to]);
        }
        self.run(home, &[], &args)
    }

    /// The dispatcher `koto session origin` names for `session`.
    fn origin(self, home: &Home, session: &str) -> String {
        let out = self.ok(home, &[], &["session", "origin", session]).json();
        out["origin"]["dispatcher"]
            .as_str()
            .unwrap_or_else(|| panic!("no dispatcher: {out}"))
            .to_string()
    }
}

/// `out` raised the question to `to`.
fn went_to(out: &Out, to: &str) {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["decision"]["subject"]["recipient"], to);
}

/// `out` was refused with `code` and `exit`.
fn refused(out: &Out, code: &str, exit: i32) -> Value {
    assert_eq!(out.code, Some(exit), "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["code"], code, "{v}");
    v
}

/// The `anchor_started` payload that created `anchor`.
fn started(home: &Home, anchor: &str) -> Value {
    let log = home
        .home
        .join(".koto/sessions")
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"));
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|e| e["type"] == "anchor_started")
        .unwrap()["payload"]
        .clone()
}

/// `run-a` held by `anchor-top` in `a`, and `run-b`, dispatched by `run-a`,
/// held in `b` by `anchor-child`, which was opened with `prefix` as its
/// dispatcher's prefix, or with none.
fn dispatched(store: Store, a: &Home, b: &Home, prefix: Option<&str>) {
    let top = store.anchor(a, "top", &[]);
    store.held(a, "run-a", &top, None);
    let mut env = vec![("KOTO_DISPATCHER_ANCHOR", top.as_str())];
    if let Some(prefix) = prefix {
        env.push(("KOTO_DISPATCHER_PREFIX", prefix));
    }
    let child = store.anchor(b, "child", &env);
    store.held(b, "run-b", &child, Some("run-a"));
}

/// `run-b` reaches the run that dispatched it, that run's anchor, and with
/// no recipient named, the live owner of its place.
fn reaches_its_dispatcher(store: Store, b: &Home) {
    assert_eq!(store.origin(b, "run-b"), "run-a");
    went_to(
        &store.raise(b, "run-b", "q1", Some("session:run-a")),
        "session:run-a",
    );
    went_to(
        &store.raise(b, "run-b", "q2", Some("anchor:anchor-top")),
        "anchor:anchor-top",
    );
    went_to(&store.raise(b, "run-b", "q3", None), "session:anchor-top");
}

/// The anchor already holds its own workspace as its dispatcher's: what an
/// open with no `KOTO_DISPATCHER_PREFIX` recorded before the fix.
#[test]
fn a_stored_wrong_prefix_still_reaches_the_dispatcher() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    let wrong = workspace_prefix(&b.ws);
    dispatched(CLOUD, &a, &b, Some(&wrong));
    assert_eq!(started(&b, "anchor-child")["dispatcher_prefix"], wrong);
    reaches_its_dispatcher(CLOUD, &b);
}

#[test]
fn an_open_with_no_prefix_records_where_the_dispatcher_is() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    dispatched(CLOUD, &a, &b, None);
    reaches_its_dispatcher(CLOUD, &b);
    assert_eq!(
        started(&b, "anchor-child")["dispatcher_prefix"],
        workspace_prefix(&a.ws)
    );
}

/// The dispatcher is on another machine, so only the bucket's name index
/// says where it is.
#[test]
fn a_stored_wrong_prefix_reaches_a_dispatcher_on_another_machine() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let wrong = workspace_prefix(&b.ws);
    let top = CLOUD.anchor(&a, "top", &[]);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &wrong),
        ],
    );
    let sibling = CLOUD.anchor(
        &b,
        "sibling",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&a.ws)),
        ],
    );
    went_to(&CLOUD.raise(&b, &child, "q1", None), "session:anchor-top");
    let to = format!("session:{sibling}");
    went_to(&CLOUD.raise(&b, &child, "q2", Some(&to)), &to);
}

#[test]
fn the_local_backend_reaches_the_dispatcher() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    dispatched(LOCAL, &a, &b, None);
    reaches_its_dispatcher(LOCAL, &b);
    assert!(s3.requests().is_empty(), "the local backend asked a bucket");
}

/// The run's own link names its dispatcher while its anchor records none:
/// `koto session origin` answers from the link, and so does routing.
#[test]
fn the_dispatcher_the_origin_names_is_in_the_tree_without_an_anchor_record() {
    for store in [LOCAL, CLOUD] {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        let b = workspace(&a, "ws-b");
        let top = store.anchor(&a, "top", &[]);
        store.held(&a, "run-a", &top, None);
        store.held(&a, "run-other", &store.anchor(&a, "other", &[]), None);
        let child = store.anchor(&b, "child", &[]);
        store.held(&b, "run-b", &child, Some("run-a"));
        assert_eq!(store.origin(&b, "run-b"), "run-a");
        went_to(
            &store.raise(&b, "run-b", "q1", Some("session:run-a")),
            "session:run-a",
        );
        refused(
            &store.raise(&b, "run-b", "q2", Some("session:run-other")),
            "recipient_outside_tree",
            2,
        );
    }
}

/// `run-b` in `b`, linked to `run-a` and held by an anchor that records no
/// dispatcher, so only the run's own link says `run-a` dispatched it.
fn linked_only(a: &Home, b: &Home) {
    let top = CLOUD.anchor(a, "top", &[]);
    CLOUD.held(a, "run-a", &top, None);
    let child = CLOUD.anchor(b, "child", &[]);
    CLOUD.held(b, "run-b", &child, Some("run-a"));
}

#[test]
fn a_link_to_a_session_that_is_gone_accepts_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    linked_only(&a, &b);
    CLOUD.ok(&a, &[], &["session", "cleanup", "run-a", "--force"]);
    refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "recipient_unknown",
        2,
    );
}

#[test]
fn a_link_to_a_name_two_workspaces_hold_is_refused_as_undecided() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    linked_only(&a, &b);
    let other = Home::new(&s3, "machine-c");
    let elsewhere = CLOUD.anchor(&other, "elsewhere", &[]);
    CLOUD.held(&other, "run-a", &elsewhere, None);
    let v = refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "routing_unreadable",
        3,
    );
    assert!(
        v["error"].as_str().unwrap().contains("each hold one"),
        "{v}"
    );
}

#[test]
fn a_link_whose_lookup_fails_is_refused_as_unreadable() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    linked_only(&a, &b);
    s3.fail("LIST", "koto-names/run-a/", 503);
    refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "routing_unreadable",
        3,
    );
}

/// A record written before the fix that names the anchor's own workspace is
/// believed when a session of that name is there. An open after the fix
/// records no such guess, so the same two sessions are told apart or refused.
#[test]
fn a_new_open_does_not_guess_its_own_workspaces_session() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = CLOUD.anchor(&a, "top", &[]);
    let stranger = CLOUD.anchor(&b, "top", &[]);
    CLOUD.held(&b, "run-stranger", &stranger, None);
    let child = CLOUD.anchor(&b, "child", &[("KOTO_DISPATCHER_ANCHOR", &top)]);
    CLOUD.held(&b, "run-b", &child, None);
    let record = started(&b, &child);
    assert!(record.get("dispatcher_prefix").is_none(), "{record}");
    for to in [Some("session:run-stranger"), None] {
        refused(&CLOUD.raise(&b, "run-b", "q", to), "routing_unreadable", 3);
    }
    let told = CLOUD.anchor(
        &b,
        "told",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&a.ws)),
        ],
    );
    CLOUD.held(&b, "run-told", &told, None);
    refused(
        &CLOUD.raise(&b, "run-told", "q", Some("session:run-stranger")),
        "recipient_outside_tree",
        2,
    );
}

#[test]
fn a_recipient_in_another_tree_is_still_refused() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    dispatched(CLOUD, &a, &b, Some(&workspace_prefix(&b.ws)));
    let other = CLOUD.anchor(&b, "other", &[]);
    CLOUD.held(&b, "run-other", &other, None);
    for to in ["session:run-other", "anchor:anchor-other"] {
        refused(
            &CLOUD.raise(&b, "run-b", "q", Some(to)),
            "recipient_outside_tree",
            2,
        );
    }
}

/// The dispatcher is `anchor-top` on machine A. Machine B holds an
/// unrelated `anchor-top` of its own, in a third workspace: the record names
/// A's, so B's stays outside the tree.
#[test]
fn a_same_named_session_here_is_not_taken_for_the_dispatcher() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = workspace(&b, "ws-c");
    let top = CLOUD.anchor(&a, "top", &[]);
    let stranger = CLOUD.anchor(&c, "top", &[]);
    assert_eq!(top, stranger);
    CLOUD.held(&c, "run-stranger", &stranger, None);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&a.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, None);
    refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-stranger")),
        "recipient_outside_tree",
        2,
    );
}

/// The same two anchors, and a record that names the child's own
/// workspace, where neither is: nothing says which one dispatched it, so
/// the raise is refused as undecided rather than sent to either.
#[test]
fn two_sessions_of_the_dispatchers_name_are_refused_as_undecided() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = workspace(&b, "ws-c");
    let top = CLOUD.anchor(&a, "top", &[]);
    let stranger = CLOUD.anchor(&c, "top", &[]);
    CLOUD.held(&c, "run-stranger", &stranger, None);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&b.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, None);
    let v = refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-stranger")),
        "routing_unreadable",
        3,
    );
    assert!(v["error"].as_str().unwrap().contains(&top), "{v}");
    went_to(
        &b.ask_run("run-b", "for-the-owner", Some("person:owner")),
        "person:owner",
    );
    refused(
        &CLOUD.raise(&b, "run-b", "q", None),
        "routing_unreadable",
        3,
    );
}

/// The dispatcher was in the recorded workspace and is gone. A session of
/// its name somewhere else isn't it.
#[test]
fn a_gone_dispatcher_is_not_replaced_by_a_same_named_session() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = CLOUD.anchor(&a, "top", &[]);
    let own = workspace_prefix(&b.ws);
    s3.put(&format!("koto-names/{top}/{own}"), b"");
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", &top),
            ("KOTO_DISPATCHER_PREFIX", &own),
        ],
    );
    CLOUD.held(&b, "run-b", &child, None);
    refused(&CLOUD.raise(&b, "run-b", "q", None), "no_live_owner", 2);
}

/// A lookup the bucket doesn't answer refuses the raise and says so. It
/// neither accepts the recipient nor calls it outside the tree, and a
/// question to a person, which needs no tree, isn't held up.
#[test]
fn a_lookup_that_fails_is_reported_as_unreadable() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    dispatched(CLOUD, &a, &b, Some(&workspace_prefix(&b.ws)));
    s3.fail("LIST", "koto-names/anchor-top/", 503);
    for to in [Some("session:run-a"), Some("anchor:anchor-top"), None] {
        let v = refused(&CLOUD.raise(&b, "run-b", "q", to), "routing_unreadable", 3);
        assert!(v["error"].as_str().unwrap().contains("anchor-top"), "{v}");
    }
    let to_person = b.ask_run("run-b", "for-the-owner", Some("person:owner"));
    went_to(&to_person, "person:owner");
    s3.clear_faults();
    went_to(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "session:run-a",
    );
}

/// An open that can't look the dispatcher up still opens the anchor, and
/// records the dispatcher with no prefix rather than a guess.
#[test]
fn an_open_whose_lookup_fails_records_no_prefix() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    s3.fail("LIST", "koto-names/anchor-top/", 503);
    dispatched(CLOUD, &a, &b, None);
    let record = started(&b, "anchor-child");
    assert_eq!(record["dispatched_by"], "anchor-top");
    assert!(record.get("dispatcher_prefix").is_none(), "{record}");
    s3.clear_faults();
    reaches_its_dispatcher(CLOUD, &b);
}

/// A dispatcher in the child's own workspace, the record's usual case,
/// costs the raise no lookup.
#[test]
fn a_right_record_on_this_host_asks_the_index_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    dispatched(CLOUD, &a, &a, Some(&workspace_prefix(&a.ws)));
    s3.clear_requests();
    went_to(
        &CLOUD.raise(&a, "run-b", "q", Some("session:run-a")),
        "session:run-a",
    );
    let looked: Vec<_> = s3
        .requests()
        .into_iter()
        .filter_map(|r| r.list_prefix)
        .filter(|p| p.starts_with("koto-names/anchor-top"))
        .collect();
    assert!(looked.is_empty(), "{looked:?}");
}

/// What the lookup adds to a raise when the record may be wrong and the
/// dispatcher is on this host: one listing of the name's index entries, and
/// one that finds no such session in the recorded workspace.
#[test]
fn a_wrong_record_on_this_host_costs_two_listings() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    let wrong = workspace_prefix(&b.ws);
    dispatched(CLOUD, &a, &b, Some(&wrong));
    s3.clear_requests();
    went_to(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "session:run-a",
    );
    let index = "koto-names/anchor-top/".to_string();
    let copy = format!("{wrong}/anchor-top/koto-anchor-top.state.jsonl");
    let looked: Vec<_> = s3
        .requests()
        .into_iter()
        .filter_map(|r| r.list_prefix)
        .filter(|p| *p == index || *p == copy)
        .collect();
    assert_eq!(looked, [index, copy]);
}
