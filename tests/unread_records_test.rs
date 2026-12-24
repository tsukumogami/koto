//! What `decisions open` says of a session's records it can't read
//! (koto#1231): each is named in `unread`, `--gate` refuses while there is
//! one, the session's other questions are still listed, and a session a
//! replace or an import made reads as it did where it was made.
//!
//! Two scratch homes share one in-process bucket from
//! `support/fake_s3.rs`; the local-store cases use one home and no bucket.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;

use fleet_home::*;
use serde_json::{json, Value};

/// The local backend, whatever the home's commands use otherwise.
const LOCAL: (&str, &str) = ("KOTO_SESSION_BACKEND", "local");

fn id_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().1
}

fn sid_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().0
}

/// The gate at `at`: its exit code and what it printed.
fn gate(home: &Home, at: &str) -> (Option<i32>, Value) {
    gate_env(home, &[], at)
}

fn gate_env(home: &Home, env: &[(&str, &str)], at: &str) -> (Option<i32>, Value) {
    let args = ["decisions", "open", "--person", "owner", "--at", at];
    let out = home.run_env(env, &[&args[..], &["--gate"]].concat());
    (out.code, out.json())
}

fn list_env(home: &Home, env: &[(&str, &str)], at: &str) -> Value {
    let args = ["decisions", "open", "--person", "owner", "--at", at];
    let out = home.run_env(env, &[&args[..], &["--format", "v1"]].concat());
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()
}

/// The bucket key of `identity`'s record in the session `at`
/// (`<prefix>/<name>`).
fn key_in(at: &str, identity: &str) -> String {
    format!("{at}/ctx/koto/decisions/{}", id_of(identity))
}

/// `identity`'s record in `home`'s own store.
fn file_in(home: &Home, session: &str, identity: &str) -> PathBuf {
    ctx(home, session).join("decisions").join(id_of(identity))
}

fn ctx(home: &Home, session: &str) -> PathBuf {
    let sessions = home.home.join(".koto/sessions");
    sessions.join(session).join("ctx/koto")
}

/// The listing and the gate at `at` both name exactly `parts`, each a part,
/// a machine and a piece of its reason; the gate refuses; and the listing
/// still holds `listed`.
fn names(home: &Home, env: &[(&str, &str)], at: &str, parts: &[[&str; 3]], listed: &[&str]) {
    let read = list_env(home, env, at);
    assert!(
        !unread(&read).is_empty(),
        "`unread` stays empty, and nothing is said on stderr: {read}"
    );
    let (code, verdict) = gate_env(home, env, at);
    assert_eq!(code, Some(1), "the gate passes, exit 0: {verdict}");
    assert_eq!(verdict["pass"], false, "{verdict}");
    assert_eq!(verdict["unknown"], read["unread"], "{verdict}\n{read}");
    let mut got: Vec<&Value> = unread(&read).iter().collect();
    got.sort_by_key(|u| u["part"].as_str().unwrap().to_string());
    let mut want = parts.to_vec();
    want.sort();
    assert_eq!(got.len(), want.len(), "{read}");
    for (u, [part, machine, reason]) in got.iter().zip(want) {
        assert_eq!(u["part"], part, "{read}");
        assert_eq!(u["machine"], machine, "{read}");
        assert!(u["reason"].as_str().unwrap().contains(reason), "{u}");
    }
    let mut ids = identities(&read);
    ids.sort();
    let mut want = listed.to_vec();
    want.sort();
    assert_eq!(ids, want, "{read}");
}

/// Nothing is unread at `at`, and the gate passes.
fn passes(home: &Home, at: &str) {
    let read = home.fleet_read(at);
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
    let (code, verdict) = gate(home, at);
    assert_eq!(verdict["unknown"], json!([]), "{verdict}");
    assert_eq!(code, Some(0), "{verdict}");
}

/// The child asks the owner two questions; what it gives is the child's
/// place in the bucket and the two identities.
fn two_questions(p: &Pair) -> (String, String, String) {
    let first = p.b.ask(&p.child, "first-q", "person:owner");
    let second = p.b.ask(&p.child, "second-q", "person:owner");
    let at = format!("{}/{}", prefix_of(&p.s3, &p.b, &p.child), p.child);
    (at, first, second)
}

fn part(identity: &str, at: &str) -> String {
    format!("decision {} of {at}", id_of(identity))
}

/// A record padded past what koto reads of one.
fn too_large(record: &[u8]) -> Vec<u8> {
    [record, &[b' '; 17 * 1024]].concat()
}

// --- A child on another machine -------------------------------------------

#[test]
fn records_the_bucket_answers_500_for_are_named_and_fail_the_gate() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    for id in [&first, &second] {
        p.s3.fail("GET", &key_in(&at, id), 500);
    }
    let parts = [&part(&first, &at), &part(&second, &at)];
    let parts = parts.map(|part| [part.as_str(), "machine-b", "500"]);
    names(&p.a, &[], &p.top, &parts, &[]);
}

#[test]
fn damaged_records_are_named_and_fail_the_gate() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    for id in [&first, &second] {
        p.s3.put(&key_in(&at, id), b"{");
    }
    let parts = [&part(&first, &at), &part(&second, &at)];
    let parts = parts.map(|part| [part.as_str(), "machine-b", "doesn't parse"]);
    names(&p.a, &[], &p.top, &parts, &[]);
}

#[test]
fn records_too_large_to_read_are_named_and_fail_the_gate() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    // Spaces after a record change nothing while it stays under the limit.
    let key = key_in(&at, &first);
    let record = p.s3.object(&key).unwrap();
    p.s3.put(&key, &[&record[..], &[b' '; 12 * 1024]].concat());
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read).len(), 2, "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");

    for id in [&first, &second] {
        let key = key_in(&at, id);
        p.s3.put(&key, &too_large(&p.s3.object(&key).unwrap()));
    }
    let parts = [&part(&first, &at), &part(&second, &at)];
    let parts = parts.map(|part| [part.as_str(), "machine-b", "larger than"]);
    names(&p.a, &[], &p.top, &parts, &[]);
}

#[test]
fn a_damaged_record_is_named_and_the_intact_one_beside_it_still_listed() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    p.s3.put(&key_in(&at, &first), b"{");
    let part = part(&first, &at);
    let parts = [[part.as_str(), "machine-b", "doesn't parse"]];
    names(&p.a, &[], &p.top, &parts, &[&second]);
}

#[test]
fn a_reason_never_repeats_what_a_record_holds() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    let key = key_in(&at, &first);
    let mut body: Value = serde_json::from_slice(&p.s3.object(&key).unwrap()).unwrap();
    body["v"] = json!("private words");
    p.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    let part = part(&first, &at);
    let parts = [[part.as_str(), "machine-b", "doesn't parse"]];
    names(&p.a, &[], &p.top, &parts, &[&second]);
    let read = p.a.fleet_read(&p.top);
    let said = unread(&read)[0].to_string();
    assert!(!said.contains("private words"), "{said}");
}

#[test]
fn an_entry_koto_cant_read_is_named_and_the_questions_beside_it_still_listed() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    let record = p.s3.object(&key_in(&at, &first)).unwrap();
    p.s3.put(&format!("{at}/ctx/koto/decisions/nested/entry"), &record);
    p.s3.put(&format!("{at}/ctx/koto/decisions/notes"), &record);
    let nested = format!("entry koto/decisions/nested/entry of {at}");
    let notes = format!("decision notes of {at}");
    let parts = [
        [nested.as_str(), "machine-b", "koto can't read"],
        [notes.as_str(), "machine-b", "isn't a decision id"],
    ];
    names(&p.a, &[], &p.top, &parts, &[&first, &second]);
}

/// At the child itself, the same entries are named and the rest listed.
#[test]
fn a_positions_own_unreadable_entries_are_named_and_the_rest_listed() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    p.s3.put(&format!("{at}/ctx/koto/decisions/nested/entry"), b"{}");
    // Damaged alike on the machine and in the bucket, so the copies agree.
    p.s3.put(&key_in(&at, &first), b"{");
    std::fs::write(file_in(&p.b, &p.child, &first), b"{").unwrap();
    let nested = format!("entry koto/decisions/nested/entry of {at}");
    let damaged = part(&first, &at);
    let parts = [
        [damaged.as_str(), "machine-b", "doesn't parse"],
        [nested.as_str(), "machine-b", "koto can't read"],
    ];
    names(&p.b, &[], &p.child, &parts, &[&second]);
}

// --- This machine's store -------------------------------------------------

/// An anchor and a workflow it holds, in `home`'s own store with no bucket,
/// with a question to the owner in each: the anchor and the two identities.
fn local_tree(home: &Home) -> (String, String, String) {
    let env = &[LOCAL];
    let top = home.anchor("top", env);
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let out = home.run_env(
        &[LOCAL, ("KOTO_ANCHOR", &top)],
        &["init", "wf", "--template", template.to_str().unwrap()],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let own = local_ask(home, &top, "own-q");
    let held = local_ask(home, "wf", "held-q");
    (top, own, held)
}

/// [`Home::ask`] under the local backend.
fn local_ask(home: &Home, session: &str, question: &str) -> String {
    let record = |args: &[&str]| -> Value {
        let head = ["decisions", "record", session, "--by", "session"];
        let out = home.run_env(&[LOCAL], &[&head[..], args].concat());
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.json()
    };
    let what = format!("what=could not decide {question}");
    let kind = ["--kind", "judgment", "--outcome", "settled"];
    let subject = ["--subject", &what, "--subject", "result=undecided"];
    let tried = record(&[&kind[..], &subject].concat());
    let basis = format!("{session}:{}", tried["id"].as_str().unwrap());
    let q = format!("question={question}");
    let text = format!("text={question}?");
    let packet = packet_subject(question);
    let v = record(&[
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        &q,
        "--subject",
        &text,
        "--subject",
        "recipient=person:owner",
        "--subject",
        &packet,
        "--basis",
        &basis,
    ]);
    let sid = v["decision"]["session"]["id"].as_str().unwrap();
    format!("{sid}/{}", v["id"].as_str().unwrap())
}

#[test]
fn damaged_and_too_large_records_in_this_machines_store_are_named() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let (top, own, held) = local_tree(&home);
    let spare = local_ask(&home, "wf", "spare-q");
    let read = list_env(&home, &[LOCAL], &top);
    assert_eq!(identities(&read).len(), 3, "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");

    std::fs::write(file_in(&home, &top, &own), b"{").unwrap();
    let file = file_in(&home, "wf", &held);
    std::fs::write(&file, too_large(&std::fs::read(&file).unwrap())).unwrap();
    let (own, held) = (part(&own, &top), part(&held, "wf"));
    let parts = [
        [own.as_str(), "machine-a", "doesn't parse"],
        [held.as_str(), "machine-a", "larger than"],
    ];
    names(&home, &[LOCAL], &top, &parts, &[&spare]);
    assert_eq!(s3.keys(), Vec::<String>::new());
}

#[test]
fn a_record_this_machine_cant_open_is_named_and_the_rest_listed() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let (top, own, held) = local_tree(&home);
    let file = file_in(&home, "wf", &held);
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("elsewhere", &file).unwrap();
    let part = part(&held, "wf");
    let parts = [[part.as_str(), "machine-a", "symlink"]];
    names(&home, &[LOCAL], &top, &parts, &[&own]);
}

#[test]
fn a_session_whose_records_cant_be_listed_is_named_whole() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let (top, own, held) = local_tree(&home);
    std::fs::write(ctx(&home, "wf").join("aimed"), b"not a directory").unwrap();
    let parts = [["wf", "machine-a", "isn't a directory"]];
    names(&home, &[LOCAL], &top, &parts, &[&own, &held]);
}

/// Under the bucket too, a session below the position is read from this
/// machine's store when the walk didn't reach it.
#[test]
fn a_damaged_record_of_a_session_only_this_machine_holds_is_named() {
    let p = pair();
    p.a.held("wf", &p.top);
    let id = p.a.ask("wf", "which-way", "person:owner");
    std::fs::write(file_in(&p.a, "wf", &id), b"{").unwrap();
    let at = format!("{}/wf", prefix_of(&p.s3, &p.a, "wf"));
    for key in p.s3.keys() {
        if key.starts_with(&at) || key.ends_with("/wf") {
            p.s3.remove(&key);
        }
    }
    let part = part(&id, &at);
    let parts = [[part.as_str(), "machine-a", "doesn't parse"]];
    names(&p.a, &[], &p.top, &parts, &[]);
}

// --- Replaced and imported sessions ---------------------------------------

/// Put the version floor a replace needs in effect; a day old is.
fn floor(p: &Pair) {
    let floor = "koto-floor.v1.0.1.0";
    p.s3.put(floor, b"");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    p.s3.set_last_modified(floor, std::time::SystemTime::now() - day);
}

/// Replace `wf` on `home`; the successor's id.
fn replace(home: &Home, extra: &[&str]) -> String {
    let out = home.run_env(
        &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")],
        &[&["session", "replace", "wf"], extra].concat(),
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    v["successor"]["id"].as_str().unwrap().to_string()
}

/// A template whose first state waits for evidence, so a tick stays there.
fn waiting() -> String {
    let goes = "    transitions:\n      - target: done\n";
    let waits = "    accepts:\n      result:\n        type: enum\n        values: [done]\n        \
                 required: true\n    transitions:\n      - target: done\n        when:\n          \
                 result: done\n";
    assert!(TEMPLATE.contains(goes));
    TEMPLATE.replacen(goes, waits, 1)
}

/// Run `args` on `home` as the agent session of `anchor`, which holds the
/// workflow they open or tick.
fn under(home: &Home, anchor: &str, args: &[&str]) {
    let out = home.run_env(&[("KOTO_ANCHOR", anchor)], args);
    assert_eq!(
        out.code,
        Some(0),
        "{args:?}\n{}\n{}",
        out.stdout,
        out.stderr
    );
}

/// `wf`, held under the pair's child on B or its top on A, with a judgment,
/// an answered question and that question's answer on its record.
fn worked(home: &Home, anchor: &str) {
    let template = home.ws.join("waiting.md");
    std::fs::write(&template, waiting()).unwrap();
    let init = ["init", "wf", "--template", template.to_str().unwrap()];
    under(home, anchor, &init);
    home.attempt("wf", "something", None);
    let id = home.raise("wf", "settled-q", &format!("session:{anchor}"));
    let args = ["decisions", "answer", "wf", id_of(&id), "--in", anchor];
    home.ok(&[&args[..], &["--by", "session", "--text", "yes"]].concat());
}

/// The one key in the bucket under a session whose log names `sid`:
/// `<prefix>/<name>`.
fn place_of(p: &Pair, name: &str, sid: &str) -> String {
    let state = format!("/{name}/koto-{name}.state.jsonl");
    let holds = |k: &String| {
        let log = String::from_utf8(p.s3.object(k).unwrap()).unwrap();
        let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        header["session_id"] == sid
    };
    p.s3.keys()
        .into_iter()
        .filter(|k| k.ends_with(&state))
        .find(holds)
        .map(|k| k[..k.len() - format!("/koto-{name}.state.jsonl").len()].to_string())
        .unwrap_or_else(|| panic!("no {name} {sid} in {:?}", p.s3.keys()))
}

/// A child replaced on another machine: its old place is no part unread,
/// the records it carried read there, and a question it asks since is
/// listed. A record of its own that is damaged is still named.
#[test]
fn a_replaced_child_on_another_machine_reads_whole_in_its_successor() {
    for extra in [&[][..], &["--as", "wf-next"]] {
        let p = pair();
        worked(&p.b, &p.child);
        passes(&p.a, &p.top);
        floor(&p);
        let sid = replace(&p.b, extra);
        let name = extra.last().copied().unwrap_or("wf");
        // The agent session goes on with it.
        under(&p.b, &p.child, &["next", name, "--no-cleanup"]);
        passes(&p.a, &p.top);

        let kept = p.b.ask(name, "which-way", "person:owner");
        let lost = p.b.ask(name, "other-way", "person:owner");
        assert_eq!(sid_of(&lost), sid);
        let at = place_of(&p, name, &sid);
        p.s3.put(&key_in(&at, &lost), b"{");
        let part = part(&lost, &at);
        let parts = [[part.as_str(), "machine-b", "doesn't parse"]];
        names(&p.a, &[], &p.top, &parts, &[&kept]);
    }
}

#[test]
fn a_replaced_session_on_this_machine_reads_whole_in_its_successor() {
    for extra in [&[][..], &["--as", "wf-next"]] {
        let p = pair();
        worked(&p.a, &p.top);
        floor(&p);
        let sid = replace(&p.a, extra);
        passes(&p.a, &p.top);
        passes(&p.a, "wf");

        let name = extra.last().copied().unwrap_or("wf");
        let id = p.a.ask(name, "which-way", "person:owner");
        assert_eq!(sid_of(&id), sid);
        let read = p.a.fleet_read(&p.top);
        assert_eq!(identities(&read), [id], "{read}");
        assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
    }
}

/// The successor's header is what says which ids it took over. Without that
/// the records it carried are named, never passed over.
#[test]
fn a_successor_that_doesnt_say_what_it_took_over_is_named() {
    let p = pair();
    worked(&p.b, &p.child);
    floor(&p);
    let sid = replace(&p.b, &["--as", "wf-next"]);
    under(&p.b, &p.child, &["next", "wf-next", "--no-cleanup"]);
    passes(&p.a, &p.top);
    let at = place_of(&p, "wf-next", &sid);
    let state = format!("{at}/koto-wf-next.state.jsonl");
    let log = String::from_utf8(p.s3.object(&state).unwrap()).unwrap();
    let (head, rest) = log.split_once('\n').unwrap();

    let mut header: Value = serde_json::from_str(head).unwrap();
    assert!(header.as_object_mut().unwrap().remove("absorbed").is_some());
    p.s3.put(&state, format!("{header}\n{rest}").as_bytes());
    let (code, v) = gate(&p.a, &p.top);
    assert_eq!(code, Some(1), "the gate passed: {v}");
    let unknown = v["unknown"].as_array().unwrap();
    assert!(!unknown.is_empty(), "{v}");
    for u in unknown {
        let of = format!(" of {at}");
        assert!(u["part"].as_str().unwrap().contains(&of), "{v}");
        let why = u["reason"].as_str().unwrap();
        let ids = ["session id", "an id this session holds"];
        assert!(ids.iter().any(|w| why.contains(w)), "{v}");
    }

    // A header that can't be read names the child itself.
    p.s3.put(&state, format!("{{\n{rest}").as_bytes());
    let (code, v) = gate(&p.a, &p.top);
    assert_eq!(code, Some(1), "the gate passed: {v}");
    let unknown = v["unknown"].as_array().unwrap();
    assert!(unknown.iter().any(|u| u["part"] == at.as_str()), "{v}");
}

/// `wf`, imported on `home` under `anchor` from another workspace there,
/// with one record it made before the import: that record's id.
fn imported(home: &Home, anchor: &str) -> String {
    let from = mk(home._root.path().join("ws-from"));
    let template = from.join("work.md");
    std::fs::write(&template, waiting()).unwrap();
    let there = |args: &[&str]| -> Value {
        let mut cmd = home.command_env(&[], args);
        let out = cmd.current_dir(&from).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {said}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    there(&["init", "wf", "--template", template.to_str().unwrap()]);
    let what = ["--subject", "what=something", "--subject", "result=decided"];
    let record = ["decisions", "record", "wf", "--by", "session"];
    let kind = ["--kind", "judgment", "--outcome", "settled"];
    let made = there(&[&record[..], &kind, &what].concat());
    // The agent session goes on with it.
    let import = ["session", "import", "wf", "--from", from.to_str().unwrap()];
    for args in [&import[..], &["next", "wf", "--no-cleanup"]] {
        under(home, anchor, args);
    }
    made["id"].as_str().unwrap().to_string()
}

/// An imported session that is replaced afterwards, once or more, still
/// reads whole on its own machine and on another. A record it carried that
/// is damaged is still named.
#[test]
fn an_imported_session_replaced_since_reads_whole_and_names_a_damaged_record() {
    for replaces in [&[&[][..]][..], &[&["--as", "wf-next"]], &[&[], &[]]] {
        let p = pair();
        let carried = imported(&p.b, &p.child);
        floor(&p);
        let (mut sid, mut name) = (String::new(), "wf");
        for extra in replaces {
            sid = replace(&p.b, extra);
            name = extra.last().copied().unwrap_or("wf");
            under(&p.b, &p.child, &["next", name, "--no-cleanup"]);
        }
        let at = place_of(&p, name, &sid);
        let key = key_in(&at, &format!("/{carried}"));
        assert!(p.s3.object(&key).is_some(), "{:?}", p.s3.keys());
        for (home, at) in [(&p.b, name), (&p.b, &p.child), (&p.a, &p.top)] {
            passes(home, at);
        }

        let since = p.b.ask(name, "since", "person:owner");
        p.s3.put(&key, b"{");
        let part = part(&format!("/{carried}"), &at);
        let parts = [[part.as_str(), "machine-b", "doesn't parse"]];
        names(&p.a, &[], &p.top, &parts, &[&since]);
    }
}

/// After a replace that starts a new log, the records the session carried
/// from an import aren't read, and one of them that is damaged is named.
#[test]
fn after_a_restart_an_imports_records_arent_read_and_a_damaged_one_is_named() {
    let p = pair();
    let carried = imported(&p.b, &p.child);
    floor(&p);
    let sid = replace(&p.b, &["--restart"]);
    under(&p.b, &p.child, &["next", "wf", "--no-cleanup"]);
    let at = place_of(&p, "wf", &sid);
    let key = key_in(&at, &format!("/{carried}"));
    assert!(p.s3.object(&key).is_some(), "{:?}", p.s3.keys());
    for (home, at) in [(&p.b, "wf"), (&p.b, &p.child), (&p.a, &p.top)] {
        passes(home, at);
    }

    let since = p.b.ask("wf", "since", "person:owner");
    p.s3.put(&key, b"{");
    let part = part(&format!("/{carried}"), &at);
    let parts = [[part.as_str(), "machine-b", "doesn't parse"]];
    names(&p.a, &[], &p.top, &parts, &[&since]);
}

/// A question's history holds what one session recorded about it when the
/// import of another that did can't be read.
#[test]
fn a_questions_history_keeps_its_other_records_when_one_import_cant_be_read() {
    let p = pair();
    let id = p.b.ask(&p.child, "which-way", "person:owner");
    let moot = ["decisions", "moot", &p.child, id_of(&id), "--in", &p.top];
    let why = ["--by", "session", "--reason", "the plan changed"];
    let made = p.a.ok(&[&moot[..], &why].concat());
    let history = || p.b.ok(&["decisions", "history", &id]);
    assert_eq!(history()["standing"], "moot");

    // The same record in an imported session, under the id of its source.
    imported(&p.a, &p.top);
    let at = |name: &str| format!("{}/{name}", prefix_of(&p.s3, &p.a, name));
    let aimed = format!("ctx/koto/aimed/{}", sid_of(&id));
    let made = format!("{}/{aimed}/{}", at(&p.top), made["id"].as_str().unwrap());
    let mut body: Value = serde_json::from_slice(&p.s3.object(&made).unwrap()).unwrap();
    body["id"] = json!("000000000778");
    body["session"]["id"] = json!("7b0c7a52-6f0f-4b52-9d6e-0d8f3a1c2b4e");
    let wf = at("wf");
    let key = format!("{wf}/{aimed}/000000000778");
    p.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    let index = format!("koto-aimed/{}/{wf}/000000000778", sid_of(&id));
    p.s3.put(&index, b"");
    p.s3.fail("GET", &format!("{wf}/ctx/koto/imported-from"), 500);
    let h = history();
    assert_eq!(h["standing"], "moot", "{h}");
}

/// An imported child keeps its records under the id it was imported from,
/// which its own record of the import names.
#[test]
fn an_imported_child_reads_whole_and_is_named_when_its_import_cant_be_read() {
    let p = pair();
    imported(&p.b, &p.child);
    let id = p.b.ask("wf", "which-way", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), std::slice::from_ref(&id), "{read}");
    assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");

    // The record of the import is what says whose the carried entry is.
    let at = place_of(&p, "wf", sid_of(&id));
    let import = format!("{at}/ctx/koto/imported-from");
    assert!(p.s3.object(&import).is_some(), "{:?}", p.s3.keys());
    p.s3.fail("GET", &import, 500);
    let (code, v) = gate(&p.a, &p.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["open"][0]["identity"], id.as_str(), "{v}");
    let unknown = v["unknown"].as_array().unwrap();
    assert!(
        unknown.iter().any(|u| u["part"] == at.as_str()
            && u["machine"] == "machine-b"
            && u["reason"].as_str().unwrap().contains("500")),
        "{v}"
    );

    // Neither is one the bucket doesn't answer for in time.
    p.s3.clear_faults();
    p.s3.stall("GET", &import, std::time::Duration::from_secs(60));
    let started = std::time::Instant::now();
    let (code, v) = gate(&p.a, &p.top);
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(12), "took {took:?}");
    assert_eq!(code, Some(1), "{v}");
    let unknown = v["unknown"].as_array().unwrap();
    assert!(unknown.iter().any(|u| u["part"] == at.as_str()), "{v}");
}

/// A record of a kind this koto doesn't know, held by a session of the tree,
/// is named. The gate refuses when it is aimed at a question of the tree,
/// and not when the question was raised outside it.
#[test]
fn a_record_of_an_unknown_kind_fails_the_gate_only_for_a_question_of_the_tree() {
    let p = pair();
    let attempt = p.b.attempt(&p.child, "something", None);
    let id = attempt.split_once(':').unwrap().1;
    let at = format!("{}/{}", prefix_of(&p.s3, &p.b, &p.child), p.child);
    let record = p.s3.object(&key_in(&at, &format!("/{id}"))).unwrap();
    let mut body: Value = serde_json::from_slice(&record).unwrap();
    let child = body["session"]["id"].as_str().unwrap().to_string();
    body["id"] = json!("000000000777");
    body["kind"] = json!("frobbed");
    body["outcome"] = json!("frobbed");
    let outside = "7b0c7a52-6f0f-4b52-9d6e-0d8f3a1c2b4e";
    for (target, code) in [(outside, 0), (&child, 1)] {
        body["target"] = json!({"name": "q", "id": target, "decision": "000000000001"});
        let key = format!("{at}/ctx/koto/aimed/{target}/000000000777");
        p.s3.put(&key, &serde_json::to_vec(&body).unwrap());
        let part = format!("record 000000000777 of {at} aimed at a question of {target}");
        let read = p.a.fleet_read(&p.top);
        assert!(unread(&read).iter().any(|u| u["part"] == part), "{read}");
        let (got, v) = gate(&p.a, &p.top);
        assert_eq!(got, Some(code), "{v}");
        let unknown = v["unknown"].as_array().unwrap();
        assert_eq!(unknown.iter().any(|u| u["part"] == part), code == 1, "{v}");
        says_newer(&read, &part);
        p.s3.remove(&key);
    }

    // One aimed at nothing may be a question, so the gate refuses for it.
    body.as_object_mut().unwrap().remove("target");
    p.s3.put(
        &key_in(&at, "/000000000777"),
        &serde_json::to_vec(&body).unwrap(),
    );
    let part = format!("decision 000000000777 of {at}");
    says_newer(&p.a.fleet_read(&p.top), &part);
    let (code, v) = gate(&p.a, &p.top);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["unknown"][0]["part"], part.as_str(), "{v}");
}

/// Put a record of a kind this koto doesn't know into the child's own
/// store, aimed at `target` of a question the child raised; its name in an
/// unread part when it is matched to no question.
fn odd_record(p: &Pair, sid: &str, mut target: Value) -> String {
    let attempt = p.b.attempt(&p.child, "something", None);
    let made = attempt.split_once(':').unwrap().1;
    let record = std::fs::read(file_in(&p.b, &p.child, &format!("/{made}"))).unwrap();
    let mut body: Value = serde_json::from_slice(&record).unwrap();
    target["name"] = json!(p.child);
    target["id"] = json!(sid);
    body["id"] = json!("000000000777");
    body["kind"] = json!("frobbed");
    body["outcome"] = json!("frobbed");
    body["target"] = target;
    let area = ctx(&p.b, &p.child).join("aimed").join(sid);
    std::fs::create_dir_all(&area).unwrap();
    let bytes = serde_json::to_vec(&body).unwrap();
    std::fs::write(area.join("000000000777"), bytes).unwrap();
    let at = format!("{}/{}", prefix_of(&p.s3, &p.b, &p.child), p.child);
    format!("record 000000000777 of {at} aimed at a question of {sid}")
}

/// The gate at the child refuses, and names `part`.
fn refuses_for(p: &Pair, part: &str) {
    let (code, v) = gate(&p.b, &p.child);
    assert_eq!(code, Some(1), "the gate passed: {v}");
    let unknown = v["unknown"].as_array().unwrap();
    assert!(unknown.iter().any(|u| u["part"] == part), "{v}");
}

/// A record is matched to its question by the question's id, and one about a
/// question of the tree fails the gate.
#[test]
fn a_record_is_matched_to_its_question_by_the_questions_id() {
    let p = pair();
    p.b.ask_to(&p.child, "outside-q", None);
    let id = p.b.ask(&p.child, "inside-q", "person:someone-else");
    passes(&p.b, &p.child);
    let part = odd_record(&p, sid_of(&id), json!({"decision": id_of(&id)}));
    refuses_for(&p, &part);
}

/// A record matched to a question that waits outside the tree is named, and
/// the gate leaves it out as it leaves out the question.
#[test]
fn a_record_matched_to_a_question_waiting_outside_the_tree_is_only_named() {
    let p = pair();
    let id = p.b.ask_to(&p.child, "outside-q", None);
    p.b.ask(&p.child, "inside-q", "person:someone-else");
    odd_record(&p, sid_of(&id), json!({"decision": id_of(&id)}));
    let read = p.b.fleet_read(&p.child);
    let part = format!("record 000000000777 in {} aimed at question {id}", p.child);
    assert!(unread(&read).iter().any(|u| u["part"] == part), "{read}");
    let (code, v) = gate(&p.b, &p.child);
    assert_eq!(code, Some(0), "{v}");
}

/// A record that can't be matched to a question fails the gate, and is named
/// with the session that holds it.
#[test]
fn a_record_that_cant_be_matched_to_a_question_fails_the_gate() {
    for target in [json!({}), json!({"decision": "which one"})] {
        let p = pair();
        let id = p.b.ask_to(&p.child, "outside-q", None);
        let part = odd_record(&p, sid_of(&id), target);
        refuses_for(&p, &part);
    }
}

/// A record of a later format version is named as one a newer koto may have
/// written.
#[test]
fn a_record_of_a_later_format_version_is_named() {
    let p = pair();
    let (at, first, second) = two_questions(&p);
    let key = key_in(&at, &second);
    let mut body: Value = serde_json::from_slice(&p.s3.object(&key).unwrap()).unwrap();
    body["v"] = json!(body["v"].as_u64().unwrap() + 1);
    p.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    let part = part(&second, &at);
    let parts = [[part.as_str(), "machine-b", "format version"]];
    names(&p.a, &[], &p.top, &parts, &[&first]);
    says_newer(&p.a.fleet_read(&p.top), &part);
}

/// A child on another machine whose records can't be listed is named whole.
#[test]
fn a_child_whose_records_the_bucket_wont_list_is_named_whole() {
    let p = pair();
    let (at, ..) = two_questions(&p);
    p.s3.fail("LIST", &format!("{at}/ctx/koto/decisions/"), 500);
    let parts = [[at.as_str(), "machine-b", "500"]];
    names(&p.a, &[], &p.top, &parts, &[]);
}

/// `read` names `part`, and its reason says a newer koto may have written it.
fn says_newer(read: &Value, part: &str) {
    let named = unread(read).iter().find(|u| u["part"] == part);
    let reason = named.unwrap_or_else(|| panic!("{part} not named: {read}"))["reason"].clone();
    let reason = reason.as_str().unwrap();
    assert!(
        reason.contains("a newer koto may have written it"),
        "{reason}"
    );
}

/// `wf` on A, held by the anchor `at` when one is given, asks the owner a
/// question, and asks one it withdraws and one that is answered; B then
/// imports it under its child with `extra`. The open question's identity
/// and the name the import has.
fn asked_then_imported(p: &Pair, at: Option<&str>, extra: &[&str]) -> (String, String) {
    let template = p.a.ws.join("waiting.md");
    std::fs::write(&template, waiting()).unwrap();
    let init = ["init", "wf", "--template", template.to_str().unwrap()];
    match at {
        Some(anchor) => under(&p.a, anchor, &init),
        None => drop(p.a.ok(&init)),
    }
    let open = p.a.ask("wf", "which-way", "person:owner");
    let moot = p.a.ask("wf", "moot", "person:owner");
    let reason = ["--outcome", "withdrawn", "--reason", "moot"];
    let answer = ["decisions", "answer", "wf", id_of(&moot), "--by", "session"];
    p.a.ok(&[&answer[..], &["--in", "wf"], &reason].concat());
    let asked = p.a.raise("wf", "answered", &format!("session:{}", p.top));
    let answer = [
        "decisions",
        "answer",
        "wf",
        id_of(&asked),
        "--by",
        "session",
    ];
    p.a.ok(&[&answer[..], &["--in", &p.top, "--text", "yes"]].concat());

    let from = p.a.ws.to_str().unwrap();
    let import = [
        "session",
        "import",
        "wf",
        "--trust-template",
        "--from",
        from,
    ];
    under(&p.b, &p.child, &[&import[..], extra].concat());
    let name = extra.last().copied().unwrap_or("wf");
    under(&p.b, &p.child, &["next", name, "--no-cleanup"]);
    (open, name.to_string())
}

/// An imported session's earlier questions are read where it was imported:
/// at the import, at its anchor and above it on another machine, beside the
/// ones asked since. One closed before the import stays closed.
#[test]
fn an_imported_sessions_earlier_questions_are_read_where_it_was_imported() {
    for extra in [&[][..], &["--as", "wf-b"]] {
        let p = pair();
        let (earlier, name) = asked_then_imported(&p, None, extra);
        let later = p.b.ask(&name, "since", "person:owner");
        let mut both = [earlier, later];
        both.sort();
        for (home, at) in [(&p.b, &name), (&p.b, &p.child), (&p.a, &p.top)] {
            let read = home.fleet_read(at);
            let mut listed = identities(&read);
            listed.sort();
            assert_eq!(listed, both, "{extra:?} at {at}: {read}");
            assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
            for i in read["items"].as_array().unwrap() {
                assert_eq!(i["machine"], "machine-b", "{i}");
                assert_eq!(i["raised_by_now"], name.as_str(), "{i}");
            }
            let (code, v) = gate(home, at);
            assert_eq!(code, Some(1), "{extra:?} at {at}: {v}");
            assert_eq!(v["open"].as_array().unwrap().len(), 2, "{v}");
        }
    }
}

/// With the session it was imported from in the tree too, each question is
/// listed once.
#[test]
fn a_question_of_a_session_and_its_import_is_listed_once() {
    for extra in [&[][..], &["--as", "wf-b"]] {
        let p = pair();
        let (open, _) = asked_then_imported(&p, Some(&p.top), extra);
        let read = p.a.fleet_read(&p.top);
        assert_eq!(identities(&read), std::slice::from_ref(&open), "{read}");
        assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
    }
}

/// A replaced session's question that is still listed is raised, now, by the
/// session that replaced it.
#[test]
fn a_replaced_sessions_listed_question_names_its_successor() {
    for extra in [&[][..], &["--as", "wf-next"]] {
        let p = pair();
        worked(&p.a, &p.top);
        let id = p.a.ask("wf", "which-way", "person:owner");
        let settle = ["decisions", "settle-on-intent", "wf", id_of(&id)];
        let words = ["--words", "go with the smaller change"];
        let link = ["--source-link", "https://example.invalid/m/1"];
        let by = ["--in", &p.top, "--by", "session"];
        p.a.ok(&[&settle[..], &by, &words, &link].concat());
        floor(&p);
        replace(&p.a, extra);
        let read = p.a.fleet_read(&p.top);
        assert_eq!(identities(&read), std::slice::from_ref(&id), "{read}");
        assert_eq!(unread(&read), &Vec::<Value>::new(), "{read}");
        let name = extra.last().copied().unwrap_or("wf");
        assert_eq!(read["items"][0]["raised_by_now"], name, "{read}");
    }
}
