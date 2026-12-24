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
    for to in [Some("anchor:anchor-top"), None] {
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

// ---------------------------------------------------------------------
// Putting the record right
// ---------------------------------------------------------------------

/// `anchor`'s log on `home`.
fn log_path(home: &Home, anchor: &str) -> std::path::PathBuf {
    home.home
        .join(".koto/sessions")
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"))
}

/// The payloads of the `dispatcher_corrected` events in `anchor`'s log.
fn corrections(home: &Home, anchor: &str) -> Vec<Value> {
    std::fs::read_to_string(log_path(home, anchor))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| e["type"] == "dispatcher_corrected")
        .map(|e| e["payload"].clone())
        .collect()
}

/// The identity of the question `out` raised.
fn identity(out: &Out) -> String {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    format!(
        "{}/{}",
        v["decision"]["session"]["id"].as_str().unwrap(),
        v["id"].as_str().unwrap()
    )
}

/// `anchor-top` on machine A, and `run-b` on machine B held by
/// `anchor-child`, whose record names `anchor-top` in B's own workspace. No
/// session id is recorded, since B holds no copy of the dispatcher.
fn two_machines(s3: &FakeS3) -> (Home, Home) {
    let a = Home::new(s3, "machine-a");
    let b = Home::new(s3, "machine-b");
    CLOUD.anchor(&a, "top", &[]);
    wrongly_placed_child(&b);
    (a, b)
}

/// `run-b` in `b`, held by `anchor-child`, whose record names `anchor-top`
/// in `b`'s own workspace.
fn wrongly_placed_child(b: &Home) {
    let child = CLOUD.anchor(
        b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "anchor-top"),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&b.ws)),
        ],
    );
    CLOUD.held(b, "run-b", &child, None);
}

/// The dispatcher on another machine finds the anchors under it through
/// their pointers, which are written where the record says it is. A raise
/// that finds it elsewhere moves the record there, once.
#[test]
fn a_raise_puts_the_record_right_so_another_machine_lists_the_question() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    let first = b.ask_run("run-b", "first", Some("person:owner"));
    let first_id = identity(&first);
    assert_eq!(
        corrections(&b, "anchor-child"),
        [serde_json::json!({
            "old": "anchor-top",
            "new": "anchor-top",
            "new_prefix": workspace_prefix(&a.ws),
            "cause": "raise",
        })]
    );
    let record = &first.json()["dispatcher_record"];
    assert_eq!(record["corrected"], true, "{record}");
    assert_eq!(record["anchor"], "anchor-child", "{record}");
    assert_eq!(record["old_prefix"], workspace_prefix(&b.ws), "{record}");
    assert_eq!(record["new_prefix"], workspace_prefix(&a.ws), "{record}");
    assert!(record.get("command").is_none(), "{record}");
    assert!(identities(&a.fleet_read("anchor-top")).contains(&first_id));

    // A launcher leaves a record alone once the origin names any cause, so
    // the cause has to show there.
    let origin = b.ok(&["session", "origin", "anchor-child"]);
    assert_eq!(origin["origin"]["dispatcher"], "anchor-top", "{origin}");
    assert_eq!(origin["origin"]["changed_by"], "raise", "{origin}");

    let second = CLOUD.raise(&b, "run-b", "second", None);
    went_to(&second, "session:anchor-top");
    assert!(second.json().get("dispatcher_record").is_none());
    assert_eq!(corrections(&b, "anchor-child").len(), 1);
}

#[test]
fn a_pass_up_puts_the_record_right() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    // Raised while the lookup fails, so the raise corrects nothing.
    s3.fail("LIST", "koto-names/anchor-top/", 503);
    let raised = b.ask_run("run-b", "q", Some("person:owner"));
    let id = raised.json()["id"].as_str().unwrap().to_string();
    assert!(corrections(&b, "anchor-child").is_empty());
    s3.clear_faults();
    let passed = pass_up(CLOUD, &b, "run-b", &id, "anchor:anchor-top");
    assert_eq!(passed.code, Some(0), "{}\n{}", passed.stdout, passed.stderr);
    assert_eq!(passed.json()["dispatcher_record"]["corrected"], true);
    let events = corrections(&b, "anchor-child");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["new_prefix"], workspace_prefix(&a.ws));
}

/// Pass question `id` of `run` up to `to`.
fn pass_up(store: Store, home: &Home, run: &str, id: &str, to: &str) -> Out {
    store.run(
        home,
        &[],
        &[
            "decisions",
            "readdress",
            run,
            id,
            "--in",
            run,
            "--to",
            to,
            "--reason",
            "theirs to decide",
            "--by",
            "session",
        ],
    )
}

/// A question passed up to the dispatcher the origin names is accepted, by
/// the anchor's record and by the run's own link alone.
#[test]
fn a_question_is_passed_up_to_the_dispatcher_the_origin_names() {
    for store in [LOCAL, CLOUD] {
        for recorded in [true, false] {
            let s3 = FakeS3::start(BUCKET);
            let a = Home::new(&s3, "machine-a");
            let b = workspace(&a, "ws-b");
            if recorded {
                dispatched(store, &a, &b, Some(&workspace_prefix(&b.ws)));
            } else {
                let top = store.anchor(&a, "top", &[]);
                store.held(&a, "run-a", &top, None);
                let child = store.anchor(&b, "child", &[]);
                store.held(&b, "run-b", &child, Some("run-a"));
            }
            assert_eq!(store.origin(&b, "run-b"), "run-a");
            let raised = store.raise(&b, "run-b", "q", Some("session:run-b"));
            assert_eq!(raised.code, Some(0), "{}", raised.stdout);
            let id = raised.json()["id"].as_str().unwrap().to_string();
            let out = pass_up(store, &b, "run-b", &id, "session:run-a");
            assert_eq!(
                out.code,
                Some(0),
                "{} recorded={recorded}: {}\n{}",
                store.0,
                out.stdout,
                out.stderr
            );
            assert_eq!(out.json()["addressee"]["name"], "run-a");
        }
    }
}

#[test]
fn a_right_record_is_left_alone() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = CLOUD.anchor(&a, "top", &[]);
    let child = b.child_of("child", &top, &a, &s3);
    CLOUD.held(&b, "run-b", &child, None);
    let out = CLOUD.raise(&b, "run-b", "q", None);
    went_to(&out, "session:anchor-top");
    assert!(out.json().get("dispatcher_record").is_none());
    assert!(corrections(&b, &child).is_empty());
}

/// The anchor's link kept the dispatcher's session id. A new session under
/// the same name isn't the one that dispatched it.
#[test]
fn a_dispatcher_with_another_session_id_is_refused_and_corrects_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    CLOUD.anchor(&a, "top", &[]);
    wrongly_placed_child(&b);
    CLOUD.ok(&a, &[], &["session", "cleanup", "anchor-top", "--force"]);
    assert_eq!(CLOUD.anchor(&a, "top", &[]), "anchor-top");
    let v = refused(
        &CLOUD.raise(&b, "run-b", "q", None),
        "routing_unreadable",
        3,
    );
    assert!(v["error"].as_str().unwrap().contains("session id"), "{v}");
    let asked = b.ask_run("run-b", "for-the-owner", Some("person:owner"));
    went_to(&asked, "person:owner");
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// Anchors whose names only resemble the dispatcher's, in the bucket and on
/// this host, are never written into the record.
#[test]
fn a_similar_name_never_gets_into_the_record() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = workspace(&b, "ws-c");
    for near in ["top2", "to", "top-2", "Top"] {
        CLOUD.anchor(&c, near, &[]);
        CLOUD.anchor(&a, &format!("{near}x"), &[]);
    }
    wrongly_placed_child(&b);
    refused(&CLOUD.raise(&b, "run-b", "q", None), "no_live_owner", 2);
    went_to(
        &b.ask_run("run-b", "early", Some("person:owner")),
        "person:owner",
    );
    assert!(corrections(&b, "anchor-child").is_empty());

    CLOUD.anchor(&a, "top", &[]);
    went_to(&CLOUD.raise(&b, "run-b", "q", None), "session:anchor-top");
    let events = corrections(&b, "anchor-child");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["new"], "anchor-top");
    assert_eq!(events[0]["new_prefix"], workspace_prefix(&a.ws));
}

/// Two anchors of exactly the dispatcher's name: neither is written into
/// the record, though a question to a person still goes through.
#[test]
fn the_same_name_in_two_places_corrects_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let (_a, b) = two_machines(&s3);
    let c = Home::new(&s3, "machine-c");
    CLOUD.anchor(&c, "top", &[]);
    refused(
        &CLOUD.raise(&b, "run-b", "q", None),
        "routing_unreadable",
        3,
    );
    went_to(
        &b.ask_run("run-b", "for-the-owner", Some("person:owner")),
        "person:owner",
    );
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// With no session id recorded, a session of the dispatcher's name at the
/// recorded place, of any kind, leaves the record as it is, and the answer
/// says so.
#[test]
fn a_session_at_the_recorded_place_leaves_the_record_alone() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    workflow_named_top(&s3, &b);
    let out = CLOUD.raise(&b, "run-b", "q", None);
    went_to(&out, "session:anchor-top");
    not_corrected(&out, &a, &b);
}

/// Put a workflow named `anchor-top` in the bucket under `b`'s workspace.
fn workflow_named_top(s3: &FakeS3, b: &Home) {
    let prefix = workspace_prefix(&b.ws);
    let workflow = s3
        .object(&format!("{prefix}/run-b/koto-run-b.state.jsonl"))
        .unwrap();
    let workflow = String::from_utf8(workflow)
        .unwrap()
        .replace("run-b", "anchor-top");
    s3.put(
        &format!("{prefix}/anchor-top/koto-anchor-top.state.jsonl"),
        workflow.as_bytes(),
    );
}

/// The prefix `anchor-next`'s record got when its run continued `run-b`.
fn prefix_after_continues(b: &Home) -> Value {
    let first = CLOUD.anchor(b, "first", &[]);
    let next = CLOUD.anchor(b, "next", &[("KOTO_DISPATCHER_ANCHOR", &first)]);
    b.continues(&next, "run-c", "run-b");
    let events = corrections(b, &next);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["cause"], "continues");
    assert_eq!(events[0]["new"], "anchor-top");
    events[0]["new_prefix"].clone()
}

/// A successor's anchor takes its predecessor's dispatcher where the lookup
/// finds it, not where the predecessor's record wrongly says.
#[test]
fn a_successor_gets_the_place_the_dispatcher_was_found_in() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    assert_eq!(prefix_after_continues(&b), workspace_prefix(&a.ws));
}

/// Where a raise would leave the predecessor's record as it is, the
/// successor's gets no other place either.
#[test]
fn a_successor_gets_the_recorded_place_when_a_raise_would_keep_it() {
    let s3 = FakeS3::start(BUCKET);
    let (_a, b) = two_machines(&s3);
    workflow_named_top(&s3, &b);
    assert_eq!(prefix_after_continues(&b), workspace_prefix(&b.ws));
}

/// `out` raised its question and says `anchor-child`'s record wasn't
/// corrected, with the command that corrects it.
fn not_corrected(out: &Out, a: &Home, b: &Home) {
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let record = out.json()["dispatcher_record"].clone();
    assert_eq!(record["corrected"], false, "{record}");
    assert!(!record["reason"].as_str().unwrap().is_empty(), "{record}");
    assert_eq!(
        record["command"],
        format!(
            "koto session anchor correct --anchor=anchor-child --old=anchor-top \
             --new=anchor-top --new-prefix={}",
            workspace_prefix(&a.ws)
        )
    );
    assert!(
        out.stderr.contains("koto session anchor correct"),
        "{}",
        out.stderr
    );
    assert!(corrections(b, "anchor-child").is_empty());
}

/// The question is written before the record is touched. When the anchor's
/// log can't take the event, the raise stands and its answer says the record
/// wasn't corrected; the command it gives corrects it.
#[test]
fn a_correction_that_fails_after_the_question_is_written_is_told() {
    use std::os::unix::fs::PermissionsExt;
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    let log = log_path(&b, "anchor-child");
    let mode = |m| std::fs::set_permissions(&log, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o400);
    let out = b.ask_run("run-b", "q", Some("person:owner"));
    mode(0o600);
    let id = identity(&out);
    not_corrected(&out, &a, &b);
    assert!(!identities(&a.fleet_read("anchor-top")).contains(&id));

    let command = out.json()["dispatcher_record"]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let args: Vec<&str> = command.split_whitespace().skip(1).collect();
    CLOUD.ok(&b, &[], &args);
    assert!(identities(&a.fleet_read("anchor-top")).contains(&id));
}

/// The record changed and its pointer couldn't be written: the answer names
/// the command that writes it.
#[test]
fn a_pointer_that_fails_after_the_question_is_written_is_told() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    let key = pointer_key(
        &workspace_prefix(&a.ws),
        "anchor-top",
        &workspace_prefix(&b.ws),
        "anchor-child",
    );
    s3.fail("PUT", &key, 503);
    let out = b.ask_run("run-b", "q", Some("person:owner"));
    let id = identity(&out);
    let record = out.json()["dispatcher_record"].clone();
    assert_eq!(record["corrected"], true, "{record}");
    assert!(
        record["reason"].as_str().unwrap().contains(&key),
        "{record}"
    );
    s3.clear_faults();
    let command = record["command"].as_str().unwrap().to_string();
    let args: Vec<&str> = command.split_whitespace().skip(1).collect();
    CLOUD.ok(&b, &[], &args);
    assert!(identities(&a.fleet_read("anchor-top")).contains(&id));
}

#[test]
fn two_raises_at_once_correct_the_record_once() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    CLOUD.held(&b, "run-c", "anchor-child", None);
    let start = std::sync::Barrier::new(2);
    let outs: Vec<Out> = std::thread::scope(|s| {
        let runs: Vec<_> = ["run-b", "run-c"]
            .into_iter()
            .map(|run| {
                let (b, start) = (&b, &start);
                s.spawn(move || {
                    start.wait();
                    CLOUD.raise(b, run, "q", None)
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    for out in &outs {
        went_to(out, "session:anchor-top");
        let v = out.json();
        assert_ne!(v["dispatcher_record"]["corrected"], false, "{v}");
    }
    let events = corrections(&b, "anchor-child");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["new_prefix"], workspace_prefix(&a.ws));
}

/// The run's own link kept its dispatcher's session id too: another run
/// started later under that name isn't the dispatcher.
#[test]
fn a_link_to_another_session_of_that_name_accepts_nothing() {
    for store in [LOCAL, CLOUD] {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        let b = workspace(&a, "ws-b");
        let top = store.anchor(&a, "top", &[]);
        store.held(&a, "run-a", &top, None);
        let child = store.anchor(&b, "child", &[]);
        store.held(&b, "run-b", &child, Some("run-a"));
        store.ok(&a, &[], &["session", "cleanup", "run-a", "--force"]);
        store.held(&a, "run-a", &top, None);
        refused(
            &store.raise(&b, "run-b", "q", Some("session:run-a")),
            "routing_unreadable",
            3,
        );
    }
}

/// The lookup finds agent sessions' anchors. A workflow that has the
/// recorded name in another workspace isn't adopted as the dispatcher. It is
/// still the one `koto session origin` names, so the refusal says the lookup
/// couldn't settle it, never that it's outside the tree.
#[test]
fn the_lookup_does_not_adopt_a_workflow() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = CLOUD.anchor(&a, "top", &[]);
    CLOUD.held(&a, "run-a", &top, None);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "run-a"),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&b.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, None);
    for to in [None, Some("session:run-a")] {
        let out = CLOUD.raise(&b, "run-b", "q", to);
        refused(&out, "routing_unreadable", 3);
    }
    went_to(
        &b.ask_run("run-b", "for-the-owner", Some("person:owner")),
        "person:owner",
    );
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// This host holds a stranger under the dispatcher's name, whose session id
/// the anchor's link took, and the record rightly names another workspace.
#[test]
fn a_stranger_here_does_not_spoil_a_right_record() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = workspace(&b, "ws-c");
    let top = CLOUD.anchor(&a, "top", &[]);
    CLOUD.anchor(&c, "top", &[]);
    let child = b.child_of("child", &top, &a, &s3);
    CLOUD.held(&b, "run-b", &child, None);
    let out = CLOUD.raise(&b, "run-b", "q1", None);
    went_to(&out, "session:anchor-top");
    assert!(out.json().get("dispatcher_record").is_none());
    let asked = b.ask_run("run-b", "q2", Some("person:owner"));
    let id = identity(&asked);
    assert!(identities(&a.fleet_read("anchor-top")).contains(&id));
    assert!(corrections(&b, &child).is_empty());
}

/// A record koto moved to the wrong session of that name is put right by
/// hand, and no later raise moves it back.
#[test]
fn a_wrong_correction_is_undone_by_hand_and_stays_undone() {
    let s3 = FakeS3::start(BUCKET);
    let (_a, b) = two_machines(&s3);
    went_to(&CLOUD.raise(&b, "run-b", "q1", None), "session:anchor-top");
    let c = Home::new(&s3, "machine-c");
    CLOUD.anchor(&c, "top", &[]);
    let right = workspace_prefix(&c.ws);
    let to = format!("--new-prefix={right}");
    CLOUD.ok(
        &b,
        &[],
        &[
            "session",
            "anchor",
            "correct",
            "--anchor=anchor-child",
            "--old=anchor-top",
            "--new=anchor-top",
            &to,
        ],
    );
    went_to(&CLOUD.raise(&b, "run-b", "q2", None), "session:anchor-top");
    let events = corrections(&b, "anchor-child");
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["new_prefix"], right);
}

// ---------------------------------------------------------------------
// The anchor's record against the run's own link
// ---------------------------------------------------------------------

/// What `anchor-child`'s record says of its dispatcher, `anchor-top` in A.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Record {
    Right,
    /// `anchor-top`, in `anchor-child`'s own workspace.
    WrongPlace,
    /// `anchor-top`, in a third workspace that never held one.
    HandedOnWrongly,
    /// `anchor-other`, whose tree `run-a` isn't in.
    Another,
    /// `anchor-top` in the wrong place, and the lookup fails.
    Unreadable,
    Missing,
}

/// What `run-b`'s own dispatched-by link says of its dispatcher, `run-a`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Linked {
    Right,
    /// `run-a` ended and a new one has its name, held by `anchor-top`.
    ReplacedInTree,
    /// The same, held by an anchor of no one's tree.
    ReplacedOutside,
    Gone,
    Missing,
}

/// `anchor-top` holding `run-a` in A, `anchor-other` beside it, and `run-b`
/// in B, held by `anchor-child`, with `record` and `linked` as they say.
/// Returns both, A first: the scratch home they share goes when A does.
fn recorded_and_linked(store: Store, s3: &FakeS3, record: Record, linked: Linked) -> (Home, Home) {
    let a = Home::new(s3, "machine-a");
    let b = workspace(&a, "ws-b");
    let top = store.anchor(&a, "top", &[]);
    let other = store.anchor(&a, "other", &[]);
    let outside = store.anchor(&a, "outside", &[]);
    store.held(&a, "run-a", &top, None);
    let (here, there) = (workspace_prefix(&b.ws), workspace_prefix(&a.ws));
    let third = workspace_prefix(&workspace(&a, "ws-old").ws);
    let env = |anchor, prefix| {
        vec![
            ("KOTO_DISPATCHER_ANCHOR", anchor),
            ("KOTO_DISPATCHER_PREFIX", prefix),
        ]
    };
    let env = match record {
        Record::Right => env(top.as_str(), there.as_str()),
        Record::WrongPlace | Record::Unreadable => env(top.as_str(), here.as_str()),
        Record::HandedOnWrongly => env(top.as_str(), third.as_str()),
        Record::Another => env(other.as_str(), there.as_str()),
        Record::Missing => vec![],
    };
    let child = store.anchor(&b, "child", &env);
    let by = (linked != Linked::Missing).then_some("run-a");
    store.held(&b, "run-b", &child, by);
    if !matches!(linked, Linked::Right | Linked::Missing) {
        store.ok(&a, &[], &["session", "cleanup", "run-a", "--force"]);
    }
    match linked {
        Linked::ReplacedInTree => store.held(&a, "run-a", &top, None),
        Linked::ReplacedOutside => store.held(&a, "run-a", &outside, None),
        _ => {}
    }
    if record == Record::Unreadable {
        s3.fail("LIST", "koto-names/anchor-top/", 503);
    }
    (a, b)
}

/// What a question to `run-a` gets: accepted, with or without the record
/// being corrected, or refused with a code.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Accepted,
    Corrected,
    Refused(&'static str),
}

const UNREADABLE: Answer = Answer::Refused("routing_unreadable");
const UNKNOWN: Answer = Answer::Refused("recipient_unknown");
const OUTSIDE: Answer = Answer::Refused("recipient_outside_tree");

/// Raise from `run-b` to `run-a` under `record` with each kind of link, in
/// the order [`Linked`] lists them.
fn answers(stores: &[Store], record: Record, expected: [Answer; 5]) {
    let links = [
        Linked::Right,
        Linked::ReplacedInTree,
        Linked::ReplacedOutside,
        Linked::Gone,
        Linked::Missing,
    ];
    for &store in stores {
        for (linked, answer) in links.into_iter().zip(expected) {
            let s3 = FakeS3::start(BUCKET);
            let (_a, b) = recorded_and_linked(store, &s3, record, linked);
            let out = store.raise(&b, "run-b", "q", Some("session:run-a"));
            let case = format!(
                "{} {record:?}/{linked:?}: {}\n{}",
                store.0, out.stdout, out.stderr
            );
            let code = match answer {
                Answer::Refused(code) => code,
                _ => {
                    assert_eq!(out.code, Some(0), "{case}");
                    ""
                }
            };
            if !code.is_empty() {
                assert_eq!(out.json()["code"], code, "{case}");
            }
            let corrected = usize::from(matches!(answer, Answer::Corrected));
            assert_eq!(corrections(&b, "anchor-child").len(), corrected, "{case}");
        }
    }
}

/// `run-a` is in the tree the record leads to, so the link isn't needed. A
/// new run of that name is taken there too, once the linked one is gone.
#[test]
fn a_right_record_answers_with_any_link() {
    use Answer::Accepted;
    let expected = [Accepted, Accepted, UNREADABLE, UNKNOWN, Accepted];
    answers(&[LOCAL, CLOUD], Record::Right, expected);
}

#[test]
fn a_wrongly_placed_record_answers_with_any_link_and_is_corrected() {
    use Answer::Corrected;
    let expected = [Corrected, Corrected, UNREADABLE, UNKNOWN, Corrected];
    answers(&[CLOUD], Record::WrongPlace, expected);
    answers(&[CLOUD], Record::HandedOnWrongly, expected);
}

#[test]
fn a_record_of_another_dispatcher_answers_by_the_link() {
    let expected = [Answer::Accepted, UNREADABLE, UNREADABLE, UNKNOWN, OUTSIDE];
    answers(&[LOCAL, CLOUD], Record::Another, expected);
}

/// The link can settle what the record can't. When neither does, the answer
/// is that the dispatcher couldn't be told, never that it's elsewhere.
#[test]
fn an_unreadable_record_answers_by_the_link() {
    let expected = [
        Answer::Accepted,
        UNREADABLE,
        UNREADABLE,
        UNREADABLE,
        UNREADABLE,
    ];
    answers(&[CLOUD], Record::Unreadable, expected);
}

#[test]
fn a_missing_record_answers_by_the_link() {
    let expected = [Answer::Accepted, UNREADABLE, UNREADABLE, UNKNOWN, OUTSIDE];
    answers(&[LOCAL, CLOUD], Record::Missing, expected);
}

/// The record leads to one dispatcher and the link to another. The link's is
/// the one `koto session origin` names, so it's taken, and the record stays
/// as it is even where the lookup found its own dispatcher elsewhere. A
/// session neither way leads to is still outside the tree.
#[test]
fn a_dispatcher_the_link_names_beside_the_records_is_taken_and_corrects_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    CLOUD.held(&a, "run-a", &CLOUD.anchor(&a, "mine", &[]), None);
    CLOUD.held(&a, "run-z", &CLOUD.anchor(&a, "z", &[]), None);
    CLOUD.anchor(&a, "top", &[]);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "anchor-top"),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&b.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, Some("run-a"));
    assert_eq!(CLOUD.origin(&b, "run-b"), "run-a");
    refused(
        &CLOUD.raise(&b, "run-b", "q1", Some("session:run-z")),
        "recipient_outside_tree",
        2,
    );
    let out = CLOUD.raise(&b, "run-b", "q2", Some("session:run-a"));
    went_to(&out, "session:run-a");
    assert!(out.json().get("dispatcher_record").is_none());
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// The record and the link name the same run, and the record puts it in the
/// wrong workspace. The lookup takes only anchors, so the record can't be
/// settled; the link can, for a raise and for a pass-up.
#[test]
fn a_dispatching_run_the_record_misplaces_is_taken_by_the_link() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    CLOUD.held(&a, "run-a", &CLOUD.anchor(&a, "top", &[]), None);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "run-a"),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&b.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, Some("run-a"));
    went_to(
        &CLOUD.raise(&b, "run-b", "q1", Some("session:run-a")),
        "session:run-a",
    );
    let asked = b.ask_run("run-b", "q2", Some("person:owner"));
    let id = asked.json()["id"].as_str().unwrap().to_string();
    let passed = pass_up(CLOUD, &b, "run-b", &id, "session:run-a");
    assert_eq!(passed.code, Some(0), "{}\n{}", passed.stdout, passed.stderr);
    assert_eq!(passed.json()["addressee"]["name"], "run-a");
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// Two runs are called `run-a`: the record leads to the one on machine C,
/// the link to the one in A. Neither is picked.
#[test]
fn two_runs_of_one_name_by_the_record_and_the_link_are_refused() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    let c = Home::new(&s3, "machine-c");
    CLOUD.held(&a, "run-a", &CLOUD.anchor(&a, "top", &[]), None);
    CLOUD.held(&c, "run-a", &CLOUD.anchor(&c, "elsewhere", &[]), None);
    let child = CLOUD.anchor(
        &b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "run-a"),
            ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&c.ws)),
        ],
    );
    CLOUD.held(&b, "run-b", &child, Some("run-a"));
    let v = refused(
        &CLOUD.raise(&b, "run-b", "q", Some("session:run-a")),
        "routing_unreadable",
        3,
    );
    let error = v["error"].as_str().unwrap();
    for part in [
        "two sessions of that name were found",
        &workspace_prefix(&a.ws),
        &workspace_prefix(&c.ws),
    ] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// A predecessor's record with no workspace says nothing of where its
/// dispatcher is, so a successor in another workspace isn't told that it's
/// in the predecessor's.
#[test]
fn a_successor_elsewhere_gets_no_guessed_place() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    let c = workspace(&a, "ws-c");
    let child = CLOUD.anchor(&b, "child", &[("KOTO_DISPATCHER_ANCHOR", "anchor-top")]);
    assert!(started(&b, &child).get("dispatcher_prefix").is_none());
    CLOUD.held(&b, "run-b", &child, None);
    let first = CLOUD.anchor(&c, "first", &[]);
    let next = CLOUD.anchor(&c, "next", &[("KOTO_DISPATCHER_ANCHOR", &first)]);
    c.continues(&next, "run-c", "run-b");
    let events = corrections(&c, &next);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["new"], "anchor-top");
    assert_ne!(events[0]["new_prefix"], workspace_prefix(&b.ws));
    // Once the dispatcher is there, the successor finds it.
    let d = Home::new(&s3, "machine-d");
    CLOUD.anchor(&d, "top", &[]);
    went_to(&CLOUD.raise(&c, "run-c", "q", None), "session:anchor-top");
}

/// `run-c`, in a third workspace, continues `run-b`, whose anchor's record
/// wrongly names its own workspace. Unlike a successor beside it, this one
/// would take that for a place somebody gave it, so it isn't handed on: the
/// successor's routing looks the dispatcher up itself.
fn successor_elsewhere(b: &Home) -> Home {
    let c = workspace(b, "ws-c");
    let first = CLOUD.anchor(&c, "first", &[]);
    let next = CLOUD.anchor(&c, "next", &[("KOTO_DISPATCHER_ANCHOR", &first)]);
    c.continues(&next, "run-c", "run-b");
    let events = corrections(&c, &next);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["new"], "anchor-top");
    assert_ne!(events[0]["new_prefix"], workspace_prefix(&b.ws));
    c
}

#[test]
fn a_successor_elsewhere_gets_no_wrong_place_from_a_failed_lookup() {
    let s3 = FakeS3::start(BUCKET);
    let (_a, b) = two_machines(&s3);
    s3.fail("LIST", "koto-names/anchor-top/", 503);
    let c = successor_elsewhere(&b);
    s3.clear_faults();
    for (q, to) in [("q1", Some("anchor:anchor-top")), ("q2", None)] {
        let out = CLOUD.raise(&c, "run-c", q, to);
        went_to(&out, to.unwrap_or("session:anchor-top"));
    }
}

#[test]
fn a_successor_elsewhere_gets_no_wrong_place_from_a_record_a_raise_would_keep() {
    let s3 = FakeS3::start(BUCKET);
    let (_a, b) = two_machines(&s3);
    workflow_named_top(&s3, &b);
    let c = successor_elsewhere(&b);
    went_to(
        &CLOUD.raise(&c, "run-c", "q", Some("anchor:anchor-top")),
        "anchor:anchor-top",
    );
}

/// With no recipient named the question goes by the anchor's record alone,
/// whatever the run's own link says.
#[test]
fn a_question_with_no_recipient_goes_by_the_record() {
    for (record, to) in [
        (Record::Right, Some("session:anchor-top")),
        (Record::WrongPlace, Some("session:anchor-top")),
        (Record::HandedOnWrongly, Some("session:anchor-top")),
        (Record::Another, Some("session:anchor-other")),
        (Record::Unreadable, None),
        (Record::Missing, None),
    ] {
        let s3 = FakeS3::start(BUCKET);
        let (_a, b) = recorded_and_linked(CLOUD, &s3, record, Linked::Right);
        let out = CLOUD.raise(&b, "run-b", "q", None);
        match (to, record) {
            (Some(to), _) => went_to(&out, to),
            (None, Record::Unreadable) => drop(refused(&out, "routing_unreadable", 3)),
            (None, _) => drop(refused(&out, "no_live_owner", 2)),
        }
    }
}

/// `run-b` on machine B, held by `anchor-child`, whose record names
/// `anchor-top` in a workspace that is neither its own nor the dispatcher's
/// and never held one. An older koto left records like it: a run continuing
/// one in another workspace got the place its predecessor's record guessed.
/// Returns that workspace's prefix.
fn taken_over_wrongly(b: &Home) -> String {
    let wrong = workspace_prefix(&workspace(b, "ws-old").ws);
    let child = CLOUD.anchor(
        b,
        "child",
        &[
            ("KOTO_DISPATCHER_ANCHOR", "anchor-top"),
            ("KOTO_DISPATCHER_PREFIX", &wrong),
        ],
    );
    CLOUD.held(b, "run-b", &child, None);
    wrong
}

#[test]
fn a_wrong_place_an_older_koto_handed_on_is_looked_up_and_corrected() {
    for to in [Some("session:run-a"), Some("anchor:anchor-top"), None] {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        let b = Home::new(&s3, "machine-b");
        let top = CLOUD.anchor(&a, "top", &[]);
        CLOUD.held(&a, "run-a", &top, None);
        let wrong = taken_over_wrongly(&b);
        let out = CLOUD.raise(&b, "run-b", "q", to);
        went_to(&out, to.unwrap_or("session:anchor-top"));
        let record = out.json()["dispatcher_record"].clone();
        assert_eq!(record["corrected"], true, "{record}");
        assert_eq!(record["old_prefix"], wrong);
        assert_eq!(record["new_prefix"], workspace_prefix(&a.ws));
    }
}

/// The link recorded the id of a session of that name that is gone. The one
/// that has the name now isn't it.
#[test]
fn a_place_handed_on_wrongly_is_refused_when_the_one_found_has_another_id() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = workspace(&b, "ws-c");
    CLOUD.anchor(&c, "top", &[]);
    taken_over_wrongly(&b);
    CLOUD.ok(&c, &[], &["session", "cleanup", "anchor-top", "--force"]);
    CLOUD.anchor(&a, "top", &[]);
    let out = CLOUD.raise(&b, "run-b", "q", Some("anchor:anchor-top"));
    let v = refused(&out, "routing_unreadable", 3);
    assert!(v["error"].as_str().unwrap().contains("session id"), "{v}");
    assert!(corrections(&b, "anchor-child").is_empty());
}

#[test]
fn a_place_handed_on_wrongly_is_refused_when_two_workspaces_hold_the_name() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = Home::new(&s3, "machine-c");
    CLOUD.anchor(&a, "top", &[]);
    CLOUD.anchor(&c, "top", &[]);
    taken_over_wrongly(&b);
    let out = CLOUD.raise(&b, "run-b", "q", Some("anchor:anchor-top"));
    let v = refused(&out, "routing_unreadable", 3);
    let why = v["error"].as_str().unwrap();
    for home in [&a, &c] {
        assert!(why.contains(&workspace_prefix(&home.ws)), "{v}");
    }
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// The name index knows no `anchor-top` at all: the lookup changes nothing.
#[test]
fn a_place_handed_on_wrongly_with_no_dispatcher_anywhere_is_refused_as_before() {
    let s3 = FakeS3::start(BUCKET);
    let b = Home::new(&s3, "machine-b");
    taken_over_wrongly(&b);
    let out = CLOUD.raise(&b, "run-b", "q", None);
    refused(&out, "no_live_owner", 2);
    assert!(corrections(&b, "anchor-child").is_empty());
}

/// A record that rightly names another machine's workspace costs no lookup.
#[test]
fn a_right_record_of_another_machine_asks_the_index_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = CLOUD.anchor(&a, "top", &[]);
    let child = b.child_of("child", &top, &a, &s3);
    CLOUD.held(&b, "run-b", &child, None);
    s3.clear_requests();
    went_to(&CLOUD.raise(&b, "run-b", "q", None), "session:anchor-top");
    let looked: Vec<_> = s3
        .requests()
        .into_iter()
        .filter_map(|r| r.list_prefix)
        .filter(|p| p.starts_with("koto-names/anchor-top"))
        .collect();
    assert!(looked.is_empty(), "{looked:?}");
}

/// Raise `question` in `run`, waiting on `run` itself, and give its id.
fn raised_to_itself(store: Store, home: &Home, run: &str, question: &str) -> String {
    let raised = store.raise(home, run, question, Some(&format!("session:{run}")));
    assert_eq!(raised.code, Some(0), "{}", raised.stdout);
    raised.json()["id"].as_str().unwrap().to_string()
}

fn lifecycle(store: Store, home: &Home, verb: &str, id: &str, by: &str, more: &[&str]) -> Out {
    let mut args = vec![
        "decisions",
        verb,
        "run-b",
        id,
        "--in",
        by,
        "--reason",
        "r",
        "--by",
        "session",
    ];
    args.extend(more);
    store.run(home, &[], &args)
}

fn carry(store: Store, home: &Home, id: &str, to: &str) -> Out {
    lifecycle(store, home, "carry", id, "run-b", &["--to", to])
}

fn answer(store: Store, home: &Home, id: &str, by: &str) -> Out {
    store.run(
        home,
        &[],
        &[
            "decisions",
            "answer",
            "run-b",
            id,
            "--in",
            by,
            "--text",
            "yes",
            "--by",
            "session",
        ],
    )
}

/// Whom the one question `run-b` raised waits on; `None` once it is closed.
fn waits_on(store: Store, home: &Home) -> Option<String> {
    let open = store
        .ok(home, &[], &["decisions", "open", "--at", "run-b"])
        .json();
    let items = open["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("no questions: {open}"));
    assert!(items.len() < 2, "{open}");
    let on = items.first()?["addressee"]["name"].as_str();
    Some(on.expect("an addressee").to_string())
}

/// The carries recorded in `run`, as its files hold them.
fn carries(home: &Home, run: &str) -> usize {
    fn under(dir: &std::path::Path) -> usize {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        entries
            .map(|e| e.unwrap().path())
            .map(|p| match p.is_dir() {
                true => under(&p),
                false => std::fs::read_to_string(&p)
                    .is_ok_and(|s| s.contains("\"kind\":\"carried\""))
                    .into(),
            })
            .sum()
    }
    let log = log_path(home, run);
    under(&log.parent().unwrap().join("ctx/koto/aimed"))
}

/// The issue's first case (koto#1203): only the run's own link names the
/// dispatcher. The carry is written and counts, the dispatcher may then
/// answer, and a session of another tree is still refused.
#[test]
fn a_question_is_carried_to_the_dispatcher_the_runs_own_link_names() {
    for store in [LOCAL, CLOUD] {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        let b = workspace(&a, "ws-b");
        store.held(&a, "run-a", &store.anchor(&a, "top", &[]), None);
        store.held(&a, "run-other", &store.anchor(&a, "other", &[]), None);
        let child = store.anchor(&b, "child", &[]);
        store.held(&b, "run-b", &child, Some("run-a"));
        let id = raised_to_itself(store, &b, "run-b", "q");

        // Nothing about the dispatcher's own standing changes: it isn't on
        // the raiser's chain, so it can't close or move the question.
        for (verb, more) in [("carry", vec!["--to", "session:run-a"]), ("moot", vec![])] {
            let out = lifecycle(store, &b, verb, &id, "run-a", &more);
            assert_eq!(out.code, Some(0), "{} {verb}: {}", store.0, out.stdout);
            let v = out.json();
            assert_eq!(v["counts"], false, "{} {verb}: {v}", store.0);
            assert_eq!(v["anomaly"]["reason"], "writer_not_allowed", "{v}");
        }
        assert_ne!(answer(store, &b, &id, "run-a").code, Some(0));

        refused(
            &carry(store, &b, &id, "session:run-other"),
            "recipient_outside_tree",
            2,
        );
        assert_eq!(carries(&b, "run-b"), 0);
        let out = carry(store, &b, &id, "session:run-a");
        assert_eq!(out.code, Some(0), "{}: {}", store.0, out.stdout);
        assert_eq!(out.json()["counts"], true, "{}", out.stdout);
        assert_eq!(carries(&b, "run-b"), 1);

        assert_eq!(waits_on(store, &b).as_deref(), Some("run-a"));
        assert_ne!(answer(store, &b, &id, "run-other").code, Some(0));
        let answered = answer(store, &b, &id, "run-a");
        assert_eq!(answered.code, Some(0), "{}", answered.stdout);
        assert_eq!(waits_on(store, &b), None, "{}", store.0);
    }
}

/// The issue's second case (koto#1203): the anchor's record names the wrong
/// workspace and the lookup that would find the dispatcher fails.
#[test]
fn a_carry_whose_lookup_fails_is_refused_as_unreadable() {
    let s3 = FakeS3::start(BUCKET);
    let (a, b) = two_machines(&s3);
    CLOUD.held(&a, "run-a", "anchor-top", None);
    s3.fail("LIST", "koto-names/anchor-top/", 503);
    // A raise that finds the dispatcher puts the record right, so this one
    // goes to a person, which reads no dispatcher.
    let raised = b.ask_run("run-b", "q", Some("person:owner"));
    went_to(&raised, "person:owner");
    let id = raised.json()["id"].as_str().unwrap().to_string();
    let v = refused(
        &carry(CLOUD, &b, &id, "session:run-a"),
        "routing_unreadable",
        3,
    );
    assert!(v["error"].as_str().unwrap().contains("anchor-top"), "{v}");
    assert_eq!(carries(&b, "run-b"), 0);
    // A session the tree reaches without that lookup is still taken.
    let near = carry(CLOUD, &b, &id, "anchor:anchor-child");
    assert_eq!(near.code, Some(0), "{}", near.stdout);
    s3.clear_faults();
    let out = carry(CLOUD, &b, &id, "session:run-a");
    assert_eq!(out.code, Some(0), "{}", out.stdout);
    assert_eq!(out.json()["counts"], true, "{}", out.stdout);
}

/// The link's own lookup can fail too, and a carry recorded before that
/// reads as undecided until the bucket answers again.
#[test]
fn a_carry_by_the_link_is_undecided_while_its_lookup_fails() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = workspace(&a, "ws-b");
    linked_only(&a, &b);
    let id = raised_to_itself(CLOUD, &b, "run-b", "q");
    s3.fail("LIST", "koto-names/run-a/", 503);
    refused(
        &carry(CLOUD, &b, &id, "session:run-a"),
        "routing_unreadable",
        3,
    );
    assert_eq!(carries(&b, "run-b"), 0);
    s3.clear_faults();
    assert_eq!(carry(CLOUD, &b, &id, "session:run-a").code, Some(0));
    assert_eq!(waits_on(CLOUD, &b).as_deref(), Some("run-a"));
    s3.fail("LIST", "koto-names/run-a/", 503);
    assert_eq!(waits_on(CLOUD, &b).as_deref(), Some("run-b"));
    s3.clear_faults();
    assert_eq!(waits_on(CLOUD, &b).as_deref(), Some("run-a"));
}

/// A session that only has the dispatcher's name isn't the one the link
/// recorded, so nothing is carried to it.
#[test]
fn a_carry_to_another_session_of_the_dispatchers_name_is_refused() {
    for store in [LOCAL, CLOUD] {
        let s3 = FakeS3::start(BUCKET);
        let a = Home::new(&s3, "machine-a");
        let b = workspace(&a, "ws-b");
        let top = store.anchor(&a, "top", &[]);
        store.held(&a, "run-a", &top, None);
        store.held(&b, "run-b", &store.anchor(&b, "child", &[]), Some("run-a"));
        let id = raised_to_itself(store, &b, "run-b", "q");
        store.ok(&a, &[], &["session", "cleanup", "run-a", "--force"]);
        refused(
            &carry(store, &b, &id, "session:run-a"),
            "recipient_outside_tree",
            2,
        );
        store.held(&a, "run-a", &top, None);
        let v = refused(
            &carry(store, &b, &id, "session:run-a"),
            "routing_unreadable",
            3,
        );
        let why = v["error"].as_str().unwrap();
        assert!(why.contains("another session id"), "{v}");
        assert_eq!(carries(&b, "run-b"), 0);
    }
}

/// A machine that holds neither the raiser nor the dispatcher reads the
/// raiser's links from the bucket, and judges a carry the same way. Of two
/// links it goes by the first written, as `koto session origin` does.
#[test]
fn another_machine_counts_a_carry_by_the_raisers_link() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    // The same directory on another machine, so the same workspace.
    let c = Home {
        ws: b.ws.clone(),
        ..Home::new(&s3, "machine-c")
    };
    CLOUD.held(&a, "run-a", &CLOUD.anchor(&a, "top", &[]), None);
    CLOUD.held(&a, "run-0", "anchor-top", None);
    let up = CLOUD.anchor(&c, "up", &[]);
    CLOUD.held(&c, "run-c", &up, None);
    let env = [
        ("KOTO_DISPATCHER_ANCHOR", up.as_str()),
        ("KOTO_DISPATCHER_PREFIX", &workspace_prefix(&c.ws)),
    ];
    let child = CLOUD.anchor(&b, "child", &env);
    CLOUD.held(&b, "run-b", &child, Some("run-a"));
    let second = ["session", "link", "run-b", "--dispatched-by", "run-0"];
    CLOUD.ok(&b, &[], &second);
    let id = raised_to_itself(CLOUD, &b, "run-b", "q");
    // The raiser's dispatcher chain may carry its question, from here.
    let from_c = |to: &str| lifecycle(CLOUD, &c, "carry", &id, &up, &["--to", to]);
    refused(&from_c("session:run-0"), "recipient_outside_tree", 2);
    let out = carry(CLOUD, &b, &id, "session:run-a");
    assert_eq!(out.code, Some(0), "{}", out.stdout);
    let v = refused(&from_c("session:run-a"), "invalid_decision", 2);
    let why = v["error"].as_str().unwrap();
    assert!(why.contains("already waits on 'session:run-a'"), "{v}");
    let out = from_c("session:run-b");
    assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    let out = from_c("session:run-a");
    assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    // The dispatcher's own tree doesn't lead to the raiser, so its machine
    // doesn't find the question to answer it.
    let answered = answer(CLOUD, &a, &id, "run-a");
    assert_eq!(answered.code, Some(2), "{}", answered.stdout);
    assert_eq!(answered.json()["code"], "decision_not_found");
}
