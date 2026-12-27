//! A writing command whose push the bucket doesn't confirm
//! (DESIGN-koto-cloud-write-integrity, Decision 3), driven through the
//! binary against the in-process endpoint in `tests/support/fake_s3.rs`.
//!
//! The write lands on this host first. If the bucket then doesn't confirm a
//! required object, the command exits 3 with one JSON object on stdout in
//! place of its answer: `push_owed` (`koto session flush` pushes it later)
//! or `session_conflict` (`koto session resolve` settles it). A command
//! that finds something still owed from an earlier one pushes it before it
//! writes, and if that fails it changes nothing (`applied: false`).
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/push_fixture.rs"]
mod push_fixture;

use fake_s3::FakeS3;
use koto::session::owed::{self, OwedClass, OwedObject};
use push_fixture::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

const STAY: &str = r#"{"choice":"stay"}"#;

fn class(c: OwedClass) -> OwedObject {
    OwedObject::class(c)
}

/// The required objects `owed` lists, as parsed from a push object.
fn required_in(object: &Value) -> Vec<OwedObject> {
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    owed.into_iter().filter(|o| o.object.required()).collect()
}

/// `o` exited 3 with a `push_owed` object: `applied` as given, a push
/// command, and exactly `required` among the owed objects.
fn assert_push_owed(o: &std::process::Output, applied: bool, required: &[OwedObject]) -> Value {
    assert_eq!(o.status.code(), Some(3), "{}", describe(o));
    let object = only_object(o);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], applied, "{object}");
    assert!(
        object["push_command"]
            .as_str()
            .is_some_and(|c| c.starts_with("koto session flush ")),
        "{object}"
    );
    let mut got = required_in(&object);
    got.sort();
    let mut want = required.to_vec();
    want.sort();
    assert_eq!(got, want, "{object}");
    object
}

fn log_and_version() -> Vec<OwedObject> {
    vec![class(OwedClass::StateLog), class(OwedClass::VersionRecord)]
}

#[test]
fn init_against_a_bucket_refusing_every_write_fails_with_what_is_owed() {
    let f = Fixture::new();
    f.prefix();
    f.s3.fail_writes(500);
    let out = f.koto(&["init", "s", "--template", "demo.md"]);
    let object = assert_push_owed(
        &out,
        true,
        &[
            class(OwedClass::StateLog),
            class(OwedClass::Template),
            class(OwedClass::VersionRecord),
        ],
    );
    assert_eq!(object["state"], "start", "{object}");
    assert_eq!(object["session"], "s", "{object}");
    // The session is there locally.
    assert!(Fixture::session_dir_on(&f.host, "s")
        .join("koto-s.state.jsonl")
        .is_file());
}

#[test]
fn init_whose_template_alone_fails_owes_the_template_and_version_record() {
    let f = Fixture::new();
    f.s3.fail("PUT", &f.key("s", "template.json"), 500);
    let out = f.koto(&["init", "s", "--template", "demo.md"]);
    assert_push_owed(
        &out,
        true,
        &[class(OwedClass::Template), class(OwedClass::VersionRecord)],
    );
}

#[test]
fn each_writing_verb_fails_when_its_state_log_push_fails() {
    // `koto next` with evidence.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "middle");
    assert!(String::from_utf8_lossy(&f.local_log("s")).contains("\"middle\""));

    // `koto rewind`, after a tick that went up.
    let f = Fixture::new();
    f.init("s");
    assert!(f.next("s", GO).status.success());
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let out = f.koto(&["rewind", "s"]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");

    // `koto cancel`.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&["cancel", "s"]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert!(object["state"].is_string(), "{object}");
    assert!(f.local_log("s").len() > before.len(), "the cancel is kept");

    // A decision record.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&[
        "decisions",
        "record",
        "s",
        "--with-data",
        r#"{"choice":"keep","rationale":"because"}"#,
    ]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");
    assert!(
        f.local_log("s").len() > before.len(),
        "the decision is kept"
    );

    // An override record.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&[
        "overrides",
        "record",
        "s",
        "--gate",
        "ci",
        "--rationale",
        "checked by hand",
        "--by",
        "session",
    ]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");
    assert!(
        f.local_log("s").len() > before.len(),
        "the override is kept"
    );
}

#[test]
fn context_writes_fail_when_their_objects_fail() {
    let f = Fixture::new();
    f.init("s");
    let owed = |key: &str| {
        vec![
            OwedObject::context(key),
            class(OwedClass::ContextManifest),
            class(OwedClass::StateLog),
            class(OwedClass::VersionRecord),
        ]
    };
    f.s3.fail("PUT", &f.key("s", "ctx/notes.md"), 500);
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_push_owed(&out, true, &owed("notes.md"));

    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    f.s3.fail("DELETE", &f.key("s", "ctx/gone.md"), 500);
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    let out = f.koto(&["context", "remove", "s", "gone.md"]);
    let object = only_object(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(object["code"], "push_owed", "{object}");
    assert!(
        required_in(&object).contains(&class(OwedClass::ContextManifest)),
        "{object}"
    );
}

#[test]
fn a_tick_reports_why_its_push_failed() {
    // Refused connections.
    let f = Fixture::new();
    f.init("s");
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[("KOTO_SESSION_CLOUD_ENDPOINT", REFUSING_ENDPOINT)],
    );
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["reason"], "unreachable", "{object}");

    // A 403 on every write.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail_writes(403);
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["reason"], "credentials_rejected", "{object}");
}

#[test]
fn a_tick_meeting_another_hosts_write_fails_with_a_conflict() {
    let f = Fixture::new();
    f.init("s");
    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", STAY], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert!(
        object["resolve_command"]
            .as_str()
            .is_some_and(|c| c.starts_with("koto session resolve s")),
        "{object}"
    );
}

#[test]
fn a_failed_tick_is_flushed_later_and_not_applied_twice() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let failed = f.next("s", GO);
    assert_push_owed(&failed, true, &log_and_version());

    f.s3.clear_faults();
    let flush = f.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&flush)["flushed"], true);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));

    // No evidence: the state the failed tick reached answers.
    let again = f.ok(&["next", "s"]);
    assert_eq!(only_object(&again)["state"], "middle");
    // The same evidence again is taken in the reached state.
    let second = f.ok(&["next", "s", "--with-data", STAY]);
    assert_eq!(only_object(&second)["state"], "middle");
    let third = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&third)["state"], "done");
}

#[test]
fn a_later_write_settles_what_a_failed_tick_left_owed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());

    // Still failing: nothing is applied.
    let before = f.local_log("s");
    let out = f.next("s", GO);
    assert_push_owed(&out, false, &log_and_version());
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");

    // Restored: the settle pushes the earlier tick, then this one goes up.
    f.s3.clear_faults();
    let out = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&out)["state"], "middle");
    let log = f.bucket_log("s").expect("the bucket holds the log");
    assert_eq!(log, f.local_log("s"));
    let text = String::from_utf8_lossy(&log);
    assert!(
        text.matches("\"transitioned\"").count() >= 2,
        "both transitions are in the bucket's log: {text}"
    );
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_write_after_another_host_advanced_the_bucket_fails_with_a_conflict() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_faults();

    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", GO], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert!(
        object["resolve_command"]
            .as_str()
            .is_some_and(|c| c.contains("koto session resolve")),
        "{object}"
    );
}

#[test]
fn flush_fails_while_anything_is_owed_and_says_when_nothing_was() {
    let f = Fixture::new();
    f.init("s");
    let clean = f.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&clean)["flushed"], false);

    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    let out = f.koto(&["session", "flush", "s"]);
    assert_push_owed(&out, false, &log_and_version());

    // An optional class alone still fails the flush.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "summary.json"), 500);
    assert!(f.next("s", STAY).status.success());
    let out = f.koto(&["session", "flush", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert!(required_in(&object).is_empty(), "{object}");
}

#[test]
fn status_lists_what_is_owed_and_writes_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_requests();
    let out = f.ok(&["status", "s"]);
    let object = only_object(&out);
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
    assert!(f.write_requests().is_empty(), "{:?}", f.write_requests());
}

#[test]
fn an_owed_summary_never_fails_a_command() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "summary.json"), 500);
    assert!(f.next("s", STAY).status.success());
    let status = f.ok(&["status", "s"]);
    let owed: Vec<OwedObject> =
        serde_json::from_value(only_object(&status)["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::Summary)), "{owed:?}");
    assert!(f.next("s", STAY).status.success());
    f.s3.clear_faults();
    f.ok(&["session", "flush", "s"]);
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_last_tick_whose_push_failed_keeps_the_session_and_deletes_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["next", "s", "--with-data", GO]);
    f.s3.fail("PUT", &f.log_key("s"), 500);
    f.s3.clear_requests();
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "done");
    assert!(Fixture::session_dir_on(&f.host, "s")
        .join("koto-s.state.jsonl")
        .is_file());
    let deletes: Vec<String> =
        f.s3.requests()
            .iter()
            .filter(|r| r.method == "DELETE" && !r.key.ends_with("batch-open.json"))
            .map(|r| r.key.clone())
            .collect();
    assert!(deletes.is_empty(), "{deletes:?}");
}

/// Every request since the last clear, as `METHOD key`.
fn all_requests(s3: &FakeS3) -> Vec<String> {
    s3.requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.key))
        .collect()
}

/// The `store_exception_recorded` events in a log, by payload.
fn exception_events(log: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(log)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["type"] == "store_exception_recorded")
        .map(|e| e["payload"].clone())
        .collect()
}

#[test]
fn an_offline_tick_writes_here_only_and_sends_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.s3.clear_requests();
    let out = f.koto(&["--offline", "next", "s", "--with-data", GO]);
    assert!(out.status.success(), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["state"], "middle", "{object}");
    assert_eq!(object["store"]["local_only"], true, "{object}");
    assert_eq!(object["store"]["exception"], "offline", "{object}");
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
    assert_eq!(f.owed("s"), owed);
    let events = exception_events(&f.local_log("s"));
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "offline");
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    // The answer lists what is owed, so stderr doesn't say it again.
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("still owes its bucket a push"),
        "{}",
        describe(&out)
    );
}

#[test]
fn offline_init_creates_the_session_here_with_everything_owed() {
    let f = Fixture::new();
    f.prefix();
    f.s3.fail_all(500);
    f.s3.clear_requests();
    let out = f.koto(&["--offline", "init", "s", "--template", "demo.md"]);
    assert!(out.status.success(), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["store"]["exception"], "offline", "{object}");
    // No request at all, the existence check included.
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    let mut required: Vec<OwedObject> = f
        .owed("s")
        .into_iter()
        .filter(|o| o.object.required())
        .collect();
    required.sort();
    assert_eq!(
        required,
        vec![
            class(OwedClass::StateLog),
            class(OwedClass::Template),
            class(OwedClass::VersionRecord),
        ]
    );
    let events = exception_events(&f.local_log("s"));
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "offline");

    // The next command without the flag pushes all of it.
    f.s3.clear_faults();
    f.ok(&["next", "s", "--with-data", STAY]);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(f.s3.object(&f.key("s", "template.json")).is_some());
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
}

#[test]
fn offline_ticks_go_up_with_the_next_normal_tick() {
    let f = Fixture::new();
    f.init("s");
    f.s3.clear_requests();
    for _ in 0..2 {
        let out = f.koto(&["--offline", "next", "s", "--with-data", STAY]);
        assert!(out.status.success(), "{}", describe(&out));
    }
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    assert_eq!(exception_events(&f.local_log("s")).len(), 2);

    let out = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&out)["state"], "middle");
    assert!(only_object(&out).get("store").is_none());
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
}

#[test]
fn an_offline_tick_behind_another_hosts_write_meets_a_conflict_that_resolve_settles() {
    let f = Fixture::new();
    f.init("s");
    let out = f.koto(&["--offline", "next", "s", "--with-data", STAY]);
    assert!(out.status.success(), "{}", describe(&out));

    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", GO], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");

    // Keeping this host's copy settles it: the bucket holds it, and
    // nothing required is owed.
    f.ok(&["session", "resolve", "s", "--keep", "local"]);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
    f.ok(&["next", "s", "--with-data", GO]);
}

#[test]
fn the_flags_in_configuration_or_environment_change_nothing() {
    let f = Fixture::new();
    f.init("s");
    // A user configuration naming both, at the top and under `[session]`.
    let config_dir = f.host.home.join(".koto");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    let before = std::fs::read_to_string(&config).unwrap_or_default();
    std::fs::write(
        &config,
        format!(
            "offline = true\nallow_store_mismatch = true\n{before}\n[session]\noffline = true\n\
             allow_store_mismatch = true\n"
        ),
    )
    .unwrap();
    f.s3.fail_writes(500);
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[
            ("KOTO_OFFLINE", "1"),
            ("KOTO_ALLOW_STORE_MISMATCH", "1"),
            ("KOTO_SESSION_OFFLINE", "1"),
            ("KOTO_SESSION_ALLOW_STORE_MISMATCH", "1"),
        ],
    );
    // The loader ignores keys it doesn't know, so the command fails as it
    // does with no flag.
    let object = assert_push_owed(&out, true, &log_and_version());
    assert!(object.get("store").is_none(), "{object}");
    assert!(exception_events(&f.local_log("s")).is_empty());
}

/// `koto` on `f`'s host with every cloud setting removed: a process that
/// resolves the local store.
fn koto_local(f: &Fixture, args: &[&str]) -> std::process::Output {
    let mut cmd = koto_command::koto();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    cmd.current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn allow_store_mismatch_writes_this_hosts_copy_and_records_both_stores() {
    const OTHER: &str = "koto-push-owed-other";
    for second_bucket in [false, true] {
        let f = Fixture::new();
        f.init("s");
        let other = FakeS3::start(OTHER);
        let run = |args: &[&str]| {
            if second_bucket {
                f.koto_on(
                    &f.host,
                    args,
                    &[
                        ("KOTO_SESSION_CLOUD_ENDPOINT", &other.endpoint()),
                        ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
                    ],
                )
            } else {
                koto_local(&f, args)
            }
        };
        let resolved = if second_bucket {
            serde_json::json!({"kind": "cloud", "bucket": OTHER})
        } else {
            serde_json::json!({"kind": "local"})
        };
        let recorded = serde_json::json!({"kind": "cloud", "bucket": BUCKET});

        // `--offline` alone doesn't let a mismatch through.
        let before = f.local_log("s");
        let refused = run(&["--offline", "next", "s", "--with-data", GO]);
        assert_eq!(refused.status.code(), Some(3), "{}", describe(&refused));
        assert_eq!(only_object(&refused)["code"], "store_mismatch");
        assert_eq!(f.local_log("s"), before);

        f.s3.clear_requests();
        other.clear_requests();
        let out = run(&["--allow-store-mismatch", "next", "s", "--with-data", GO]);
        assert!(out.status.success(), "{}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["state"], "middle", "{object}");
        assert_eq!(object["store"]["local_only"], true, "{object}");
        assert_eq!(object["store"]["exception"], "store_mismatch", "{object}");
        assert_eq!(object["store"]["recorded"], recorded, "{object}");
        assert_eq!(object["store"]["resolved"], resolved, "{object}");
        let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
        assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
        let events = exception_events(&f.local_log("s"));
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["kind"], "store_mismatch");
        assert_eq!(events[0]["recorded"], recorded);
        assert_eq!(events[0]["resolved"], resolved);
        assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
        assert!(
            all_requests(&other).is_empty(),
            "{:#?}",
            all_requests(&other)
        );

        // The session's own store pushes it with its next write.
        f.ok(&["next", "s", "--with-data", STAY]);
        assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    }
}

#[test]
fn a_mismatched_store_named_in_configuration_or_environment_is_still_refused() {
    let f = Fixture::new();
    f.init("s");
    let config_dir = f.host.home.join(".koto");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    let before = std::fs::read_to_string(&config).unwrap_or_default();
    std::fs::write(
        &config,
        format!("allow_store_mismatch = true\n{before}\n[session]\nallow_store_mismatch = true\n"),
    )
    .unwrap();
    let mut cmd = koto_command::koto();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    let out = cmd
        .current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .env("KOTO_ALLOW_STORE_MISMATCH", "1")
        .env("KOTO_OFFLINE", "1")
        .args(["next", "s", "--with-data", GO])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("store_mismatch"),
        "{}",
        describe(&out)
    );
}

/// Every file under `dir`, by relative path, with its bytes.
fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// Either flag on a verb that doesn't take it is a usage error, exit 2, and
/// changes nothing here or in the bucket. `koto session prune` takes
/// `--allow-store-mismatch` (it judges a candidate on another store under
/// it) and refuses `--offline`, since its removals need the bucket.
#[test]
fn the_flags_on_a_verb_that_doesnt_take_them_are_a_usage_error() {
    let f = Fixture::new();
    f.init("s");
    // Something owed, so a flush or resolve that ran would change things.
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_faults();
    let dir = Fixture::session_dir_on(&f.host, "s");
    let verbs: &[&[&str]] = &[
        &["status", "s"],
        &["context", "list", "s"],
        &["session", "cleanup", "s"],
        &["session", "flush", "s"],
        &["session", "resolve", "s", "--keep", "local"],
    ];
    for flag in ["--offline", "--allow-store-mismatch"] {
        for verb in verbs {
            let before = snapshot(&dir);
            let keys = f.s3.keys();
            let mut args = vec![flag];
            args.extend_from_slice(verb);
            let out = f.koto(&args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", describe(&out));
            let object = only_object(&out);
            assert_eq!(object["code"], "invalid_usage", "{args:?}: {object}");
            assert_eq!(snapshot(&dir), before, "{args:?} changed the local copy");
            assert_eq!(f.s3.keys(), keys, "{args:?} changed the bucket");
        }
    }
    // Prune: `--offline` refused, `--allow-store-mismatch` taken.
    let before = snapshot(&dir);
    let out = f.koto(&["--offline", "session", "prune", "--all"]);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    assert_eq!(only_object(&out)["code"], "invalid_usage");
    assert_eq!(snapshot(&dir), before);
    let out = f.koto(&["--allow-store-mismatch", "session", "prune", "--all"]);
    assert_ne!(out.status.code(), Some(2), "{}", describe(&out));
}

/// Asserts `out`'s stdout, one failure object with `code`, carries nothing
/// credential-shaped (an access key id, a secret, a signed query's parts, a
/// URL with user info) and names neither exception flag as a next step.
fn assert_no_credentials(what: &str, out: &std::process::Output, code: &str) {
    assert_eq!(out.status.code(), Some(3), "{what}: {}", describe(out));
    let object = only_object(out);
    assert_eq!(object["code"], code, "{what}: {}", describe(out));
    let text = String::from_utf8_lossy(&out.stdout);
    let shapes = [
        r"AKIA[0-9A-Z]{12,}",
        r"(?i)secret",
        r"(?i)access-key",
        r"Signature=",
        r"Credential=",
        r"(?i)x-amz-",
        r#"://[^/\s"]*@"#,
        r"--offline",
        r"--allow-store-mismatch",
    ];
    for shape in shapes {
        let re = regex::Regex::new(shape).unwrap();
        assert!(
            !re.is_match(&text),
            "{what}: stdout matches {shape:?}: {text}"
        );
    }
}

/// The `push_owed`, `session_conflict` and `store_mismatch` objects carry no
/// credential-shaped string, whatever went wrong with the bucket: a 403, a
/// reply that never comes, a TLS failure, a name that doesn't resolve, and
/// an endpoint URL that carries credentials of its own. The cause goes to
/// stderr; stdout is fixed text and the session's own fields.
///
/// A conflict needs a bucket that answers, so `session_conflict` is checked
/// on the endpoints that do: the plain one and the one whose URL carries
/// credentials.
#[test]
fn the_failure_objects_carry_no_credentials() {
    const OTHER: &str = "koto-push-owed-other";
    let f = Fixture::new();
    let plain = f.s3.endpoint();
    let port = plain.rsplit(':').next().unwrap().to_string();
    let credentialed = format!(
        "http://AKIAIOSFODNN7EXAMPLE:wJalrXUtnFEMIK7MDENGbPxRfiCYsecretKEY@127.0.0.1:{port}"
    );
    let tls = plain.replacen("http://", "https://", 1);
    let unresolvable = "http://koto-push-owed.invalid:9000".to_string();

    // Each mode: a name, the endpoint, and the fault the bucket shows.
    type Fault = fn(&Fixture, &str);
    let modes: Vec<(&str, String, Fault)> = vec![
        ("a 403", plain.clone(), |f, _| f.s3.fail_writes(403)),
        ("a timeout", plain.clone(), |f, name| {
            f.s3.stall("PUT", &f.log_key(name), std::time::Duration::from_secs(120))
        }),
        ("a TLS failure", tls, |_, _| {}),
        ("a name that doesn't resolve", unresolvable, |_, _| {}),
        (
            "an endpoint with credentials",
            credentialed.clone(),
            |f, _| f.s3.fail_writes(500),
        ),
    ];
    for (i, (what, endpoint, fault)) in modes.into_iter().enumerate() {
        let name = format!("c{i}");
        f.init(&name);
        fault(&f, &name);
        let env = [("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str())];
        let out = f.koto_on(&f.host, &["next", &name, "--with-data", GO], &env);
        assert_no_credentials(what, &out, "push_owed");

        // The same endpoint, with another bucket: refused before any
        // request.
        let out = f.koto_on(
            &f.host,
            &["next", &name, "--with-data", GO],
            &[
                ("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str()),
                ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
            ],
        );
        assert_no_credentials(what, &out, "store_mismatch");
        f.s3.clear_faults();
    }

    for (what, endpoint) in [
        ("the plain endpoint", plain),
        ("an endpoint with credentials", credentialed),
    ] {
        let name = format!("k{}", what.len());
        f.init(&name);
        let other = f.other_host(&format!("b{}", what.len()));
        let pulled = f.koto_on(
            &other,
            &["session", "resolve", &name, "--keep", "remote"],
            &[],
        );
        assert!(pulled.status.success(), "{}", describe(&pulled));
        let moved = f.koto_on(&other, &["next", &name, "--with-data", STAY], &[]);
        assert!(moved.status.success(), "{}", describe(&moved));
        let out = f.koto_on(
            &f.host,
            &["next", &name, "--with-data", GO],
            &[("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str())],
        );
        assert_no_credentials(what, &out, "session_conflict");
    }
}

/// A last tick under either exception flag reaches a terminal koto would
/// remove the session after. Nothing is sent, so the bucket's copy can't be
/// deleted, and the tick's own transition is owed: this host's copy is the
/// only whole one, so it is kept and the answer says the removal wasn't
/// confirmed. The session's own store finishes it later.
#[test]
fn a_last_tick_under_an_exception_flag_keeps_the_session() {
    const OTHER: &str = "koto-push-owed-other";
    for flag in ["--offline", "--allow-store-mismatch"] {
        let f = Fixture::new();
        f.prefix();
        f.init("s");
        f.ok(&["next", "s", "--with-data", GO]);
        let other = FakeS3::start(OTHER);
        let other_endpoint = other.endpoint();
        let extra: Vec<(&str, &str)> = if flag == "--allow-store-mismatch" {
            vec![
                ("KOTO_SESSION_CLOUD_ENDPOINT", other_endpoint.as_str()),
                ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
            ]
        } else {
            Vec::new()
        };
        f.s3.clear_requests();
        let out = f.koto_on(&f.host, &[flag, "next", "s", "--with-data", GO], &extra);
        assert!(out.status.success(), "{flag}: {}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["state"], "done", "{flag}: {object}");
        assert_eq!(
            object["retention"],
            serde_json::json!({"retained": true, "reason": "removal_unconfirmed"}),
            "{flag}: {object}"
        );
        let dir = Fixture::session_dir_on(&f.host, "s");
        assert!(dir.join("koto-s.state.jsonl").is_file(), "{flag}: removed");
        assert!(
            f.owed("s").contains(&class(OwedClass::StateLog)),
            "{flag}: {:?}",
            f.owed("s")
        );
        assert!(f.bucket_log("s").is_some(), "{flag}");
        assert!(
            all_requests(&f.s3).is_empty(),
            "{flag}: {:#?}",
            f.s3.requests()
        );
        assert!(
            all_requests(&other).is_empty(),
            "{flag}: {:#?}",
            all_requests(&other)
        );

        // The session's own store pushes what is owed, then removes it.
        let flushed = f.koto(&["session", "flush", "s"]);
        assert!(flushed.status.success(), "{flag}: {}", describe(&flushed));
        assert_eq!(f.bucket_log("s"), Some(f.local_log("s")), "{flag}");
    }
}

/// A tick whose push finds the session imported elsewhere since the tick
/// read it: the bucket refuses the push, so the write is never confirmed and
/// the command fails with the refusal's code instead of its answer.
#[test]
fn a_tick_whose_push_finds_a_migration_marker_fails_with_the_refusal() {
    let f = Fixture::new();
    f.init("s");
    let listing = format!("{}/s/", f.prefix());
    f.s3.put_after(
        "LIST",
        &listing,
        &f.key("s", "migrated.json"),
        br#"{"target":{"prefix":"elsewhere","session":"s","workspace":"/elsewhere"}}"#,
    );
    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("session_migrated: session 's' was migrated to 's' in /elsewhere"),
        "{}",
        describe(&out)
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("\"state\":\"start\""),
        "the answer printed as if the write were confirmed: {}",
        describe(&out)
    );
}

/// A context removal whose manifest the bucket doesn't confirm keeps the
/// version record owed: the bucket's record must not say this host's
/// version is synced while its manifest still names the removed key.
#[test]
fn a_context_remove_whose_manifest_fails_keeps_the_version_record_owed() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    let version_before = f.s3.object(&f.key("s", "version.json"));
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    f.s3.clear_requests();
    let out = f.koto(&["context", "remove", "s", "gone.md"]);
    assert_push_owed(
        &out,
        true,
        &[
            class(OwedClass::ContextManifest),
            class(OwedClass::VersionRecord),
        ],
    );
    let version_puts: Vec<String> = all_requests(&f.s3)
        .into_iter()
        .filter(|r| r.starts_with("PUT ") && r.ends_with("/version.json"))
        .collect();
    assert!(version_puts.is_empty(), "{version_puts:?}");
    assert_eq!(f.s3.object(&f.key("s", "version.json")), version_before);
}

/// A context removal stopped after the key left this host and before its
/// manifest went up still owes the manifest: the mark is made before the
/// local removal, as an add's is before its write.
#[test]
fn a_context_remove_stopped_before_its_manifest_push_leaves_the_manifest_owed() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    let object_key = f.key("s", "ctx/gone.md");
    f.s3.hold("DELETE", &object_key, std::time::Duration::from_secs(30));
    let mut cmd = koto_command::koto_std();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", f.s3.endpoint())
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "push-owed-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "push-owed-secret-key")
        .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
        .args(["context", "remove", "s", "gone.md"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !f
        .s3
        .requests()
        .iter()
        .any(|r| r.method == "DELETE" && r.key == object_key)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the removal never sent its DELETE"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let dir = Fixture::session_dir_on(&f.host, "s");
    assert!(
        !dir.join("ctx").join("gone.md").exists(),
        "not removed here"
    );
    assert!(
        f.owed("s").contains(&class(OwedClass::ContextManifest)),
        "{:?}",
        f.owed("s")
    );
}

/// A version record in the bucket that doesn't parse is unknown, not
/// absent: the write is kept here, owed, and the record isn't overwritten.
#[test]
fn an_unparseable_bucket_version_record_is_unknown_and_never_overwritten() {
    let f = Fixture::new();
    f.init("s");
    let version_key = f.key("s", "version.json");
    f.s3.put(&version_key, b"not a version record");
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    let object = only_object(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert_eq!(object["reason"], "unreachable", "{object}");
    assert_eq!(
        f.s3.object(&version_key).as_deref(),
        Some(&b"not a version record"[..])
    );
}

// ---------------------------------------------------------------------
// A command that fails while another writer of the session still owes
// ---------------------------------------------------------------------

/// `o` is the refusal of `command` itself: exit 3 and one object naming the
/// command, with `text` in its error and nothing about a push.
fn assert_own_refusal(o: &std::process::Output, command: &str, text: &str) {
    assert_eq!(o.status.code(), Some(3), "{}", describe(o));
    let object = only_object(o);
    assert_eq!(object["command"], command, "{}", describe(o));
    let error = object["error"].as_str().unwrap_or_default();
    assert!(error.contains(text), "{}", describe(o));
    assert!(
        error.ends_with("; nothing was written, run the command again"),
        "{}",
        describe(o)
    );
    for absent in ["applied", "code", "owed", "push_command"] {
        assert!(object.get(absent).is_none(), "{absent}: {}", describe(o));
    }
}

/// Nothing of context key `key` is in session `name`, on this host or in
/// the bucket: no file, manifest entry, log event, owed key or object.
fn assert_nothing_of(f: &Fixture, name: &str, key: &str) {
    let dir = Fixture::session_dir_on(&f.host, name);
    assert!(!dir.join("ctx").join(key).exists(), "{key} is stored here");
    let names_key = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(key);
    let manifest = std::fs::read(dir.join("ctx").join("manifest.json")).unwrap_or_default();
    assert!(!names_key(&manifest), "{key} is in the manifest here");
    assert!(!names_key(&f.local_log(name)), "{key} is in the log here");
    assert!(
        !f.owed(name).contains(&OwedObject::context(key)),
        "{key} is owed: {:?}",
        f.owed(name)
    );
    assert!(
        f.s3.object(&f.key(name, &format!("ctx/{key}"))).is_none(),
        "{key} is in the bucket"
    );
    let manifest = f.s3.object(&f.key(name, "ctx/manifest.json"));
    assert!(
        !names_key(&manifest.unwrap_or_default()),
        "{key} is in the bucket's manifest"
    );
    assert!(
        !names_key(&f.bucket_log(name).unwrap_or_default()),
        "{key} is in the bucket's log"
    );
}

/// A `context add` that never got the session's version record wrote
/// nothing: it says so in its own words, whatever another writer of the
/// session still owes.
#[test]
fn a_refused_context_add_reports_its_own_error_not_another_writers_push() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    let _other = OtherWriter::start(&f, "s");
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("version.lock"));
    let out = f.koto_on(
        &f.host,
        &["context", "add", "s", "notes.md", "--from-file", "note.txt"],
        &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "200")],
    );
    assert_own_refusal(
        &out,
        "context add",
        "the session's version record is locked: another koto process holds",
    );
    assert_owed_line_last(&out, "s");
    assert_nothing_of(&f, "s", "notes.md");
    let mut owed = f.owed("s");
    owed.sort();
    let mut others = OtherWriter::owes();
    others.sort();
    assert_eq!(owed, others, "only the other writer owes anything");
}

/// An add whose content couldn't be put in place, here because a folder of
/// keys has its name, gives that as its answer, and still says on stderr
/// what another writer owes.
#[test]
fn a_context_add_that_stored_nothing_reports_its_own_error_and_what_is_owed() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "n/x.md", "--from-file", "note.txt"]);
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(&["context", "add", "s", "n", "--from-file", "note.txt"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_failed_with(&out, "failed to write content file");
    assert_eq!(only_object(&out)["command"], "context add");
    assert_owed_line_last(&out, "s");
    let dir = Fixture::session_dir_on(&f.host, "s");
    assert_eq!(std::fs::read(dir.join("ctx/n/x.md")).unwrap(), b"note");
    let mut owed = f.owed("s");
    owed.sort();
    let mut others = OtherWriter::owes();
    others.sort();
    assert_eq!(owed, others, "only the other writer owes anything");
}

/// The same for an add that waited out the state log's lock. The wait has
/// no shorter setting, so this test takes its ten seconds.
#[test]
fn a_context_add_refused_by_a_busy_log_reports_its_own_error() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    let _other = OtherWriter::start(&f, "s");
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("append.lock"));
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_own_refusal(
        &out,
        "context add",
        "is busy: another koto process is writing it",
    );
    assert_owed_line_last(&out, "s");
    assert_nothing_of(&f, "s", "notes.md");
}

#[test]
fn a_refused_context_remove_reports_its_own_error() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "kept.md", "--from-file", "note.txt"]);
    let _other = OtherWriter::start(&f, "s");
    let dir = Fixture::session_dir_on(&f.host, "s");
    let _lock = hold_exclusive(&dir.join("version.lock"));
    let before = f.local_log("s");
    let out = f.koto_on(
        &f.host,
        &["context", "remove", "s", "kept.md"],
        &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "200")],
    );
    assert_own_refusal(
        &out,
        "context remove",
        "the session's version record is locked: another koto process holds",
    );
    assert_owed_line_last(&out, "s");
    assert_eq!(
        std::fs::read(dir.join("ctx").join("kept.md")).unwrap(),
        b"note"
    );
    assert_eq!(f.local_log("s"), before, "the removal is not in the log");
}

/// `o` failed with `text` in what it printed, and says nothing of a write
/// that was applied or of a push it owes.
fn assert_failed_with(o: &std::process::Output, text: &str) {
    assert!(!o.status.success(), "{}", describe(o));
    let stdout = String::from_utf8_lossy(&o.stdout);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stdout.contains(text) || stderr.contains(text),
        "{text}: {}",
        describe(o)
    );
    for absent in ["\"applied\"", "\"owed\"", "\"push_command\""] {
        assert!(!stdout.contains(absent), "{absent}: {}", describe(o));
    }
}

/// A key koto stores nothing under.
const UNUSABLE_KEY: &str = "not a key";

/// A removal checks its key before it marks the manifest owed: refused, it
/// wrote nothing and leaves nothing more owed, whether or not another writer
/// owes a push.
#[test]
fn a_context_remove_with_an_unusable_key_reports_its_own_error() {
    for others_owe in [false, true] {
        let f = Fixture::new();
        f.init("s");
        let _other = others_owe.then(|| OtherWriter::start(&f, "s"));
        let before = f.owed("s");
        let out = f.koto(&["context", "remove", "s", UNUSABLE_KEY]);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        assert_eq!(only_object(&out)["command"], "context remove");
        assert_failed_with(&out, "context key contains invalid character");
        if others_owe {
            assert_owed_line_last(&out, "s");
        }
        assert_eq!(f.owed("s"), before, "others owe: {others_owe}");
    }
}

/// In a write window a key is checked before the window's journal names it,
/// so the flush that closes the window never meets one it can't use.
#[test]
fn an_unusable_key_in_a_write_window_is_not_journaled() {
    let f = Fixture::new();
    f.init("s");
    let journal = Fixture::session_dir_on(&f.host, "s").join("cloud-batch.jsonl");
    for args in [
        &[
            "context",
            "add",
            "s",
            UNUSABLE_KEY,
            "--from-file",
            "note.txt",
        ][..],
        &["context", "remove", "s", UNUSABLE_KEY][..],
    ] {
        let out = f.koto_on(&f.host, args, &[("KOTO_WRITE_WINDOW", "s")]);
        assert_failed_with(&out, "context key contains invalid character");
        assert_eq!(
            std::fs::read_to_string(&journal).unwrap_or_default(),
            "",
            "{args:?}"
        );
    }
}

/// A removal that waited for the manifest lock while another session took the
/// name is refused under the lock, after it marked the manifest owed. The
/// mark alone is no write.
#[test]
fn a_context_remove_refused_because_the_session_was_replaced_reports_its_own_error() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "kept.md", "--from-file", "note.txt"]);
    let dir = Fixture::session_dir_on(&f.host, "s");
    let log = dir.join("koto-s.state.jsonl");
    let marked = OwedObject::class(OwedClass::ContextManifest);
    let out = std::thread::scope(|scope| {
        // Held in here, so a failed assertion lets the removal end.
        let lock = hold_exclusive(&dir.join("ctx").join("manifest.lock"));
        let remove = scope.spawn(|| f.koto(&["context", "remove", "s", "kept.md"]));
        let started = std::time::Instant::now();
        while !owed::owed(&dir).contains(&marked) {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60) && !remove.is_finished(),
                "the removal never marked the manifest owed"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = std::fs::read_to_string(&log).unwrap();
        let (header, events) = text.split_once('\n').unwrap();
        let mut header: Value = serde_json::from_str(header).unwrap();
        header["session_id"] = "00000000-0000-4000-8000-000000000000".into();
        std::fs::write(&log, format!("{header}\n{events}")).unwrap();
        drop(lock);
        remove.join().unwrap()
    });
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_failed_with(&out, "session_changed: session 's' is another session now");
    assert_owed_line_last(&out, "s");
    assert_eq!(
        std::fs::read(dir.join("ctx").join("kept.md")).unwrap(),
        b"note"
    );
}

/// A write whose mark can't be recorded isn't made, so the command reports
/// that instead of the pushes others owe.
#[test]
fn a_write_whose_mark_cannot_be_recorded_reports_its_own_error() {
    for args in [
        &["context", "add", "s", "new.md", "--from-file", "note.txt"][..],
        &["context", "remove", "s", "kept.md"][..],
        &["next", "s", "--with-data", GO][..],
        &["cancel", "s"][..],
        &["session", "update", "s", "--intent", "ship it"][..],
    ] {
        let f = Fixture::new();
        f.init("s");
        f.ok(&["context", "add", "s", "kept.md", "--from-file", "note.txt"]);
        let _other = OtherWriter::start(&f, "s");
        let dir = Fixture::session_dir_on(&f.host, "s");
        // A folder in the lock's place, so no command can take it.
        let lock = dir.join(owed::OWED_RECORD_LOCK_FILE);
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        let before = f.local_log("s");
        let out = f.koto(args);
        assert_failed_with(&out, "as owed to the bucket before");
        assert_owed_line_last(&out, "s");
        assert_eq!(f.local_log("s"), before, "{args:?}");
        assert!(dir.join("ctx").join("kept.md").exists(), "{args:?}");
        assert!(!dir.join("ctx").join("new.md").exists(), "{args:?}");
    }
}

/// `runs` started together, all held where they mark what they are about to
/// write to session `name`, which isn't there yet, and let go once `ready`
/// says that they got that far: they go for the name together. The one that
/// makes the session waits for the bucket while the others answer. A run
/// that comes later finds the session there and has to give the same answer.
fn racing_for(
    f: &Fixture,
    name: &str,
    runs: &[Vec<&str>],
    ready: impl Fn() -> bool,
) -> Vec<std::process::Output> {
    let dir = Fixture::session_dir_on(&f.host, name);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = hold_exclusive(&dir.join(owed::OWED_RECORD_LOCK_FILE));
    let answer_after = std::time::Duration::from_secs(4);
    f.s3.hold("PUT", &f.log_key(name), answer_after);
    std::thread::scope(|scope| {
        let runs: Vec<_> = runs
            .iter()
            .map(|args| scope.spawn(|| f.koto(args)))
            .collect();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !ready() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(700));
        drop(lock);
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    })
}

/// How often `text` is in the log of session `name` on this host.
fn logged(f: &Fixture, name: &str, text: &str) -> usize {
    String::from_utf8_lossy(&f.local_log(name))
        .matches(text)
        .count()
}

/// Inits that run for one name at the same moment: one makes the session,
/// and each of the others says that the name is taken, not that it was
/// applied.
#[test]
fn inits_racing_for_a_name_report_that_it_is_taken() {
    const RUNS: usize = 4;
    let f = Fixture::new();
    let init = vec!["init", "s", "--template", "demo.md"];
    let outs = racing_for(&f, "s", &vec![init; RUNS], || true);
    let (made, refused): (Vec<_>, Vec<_>) = outs.iter().partition(|o| o.status.success());
    let all: Vec<_> = outs.iter().map(describe).collect();
    assert_eq!((made.len(), refused.len()), (1, RUNS - 1), "{all:#?}");
    for out in refused {
        assert_failed_with(out, "already exists");
    }
}

/// The same under a parent, whose log each of them wrote its registration
/// to before it went for the name: the ones that lost say so.
#[test]
fn an_init_that_lost_its_name_names_the_parent_it_registered_with() {
    const RUNS: usize = 3;
    const REGISTERED: &str = "\"child_registered\"";
    let f = Fixture::new();
    f.init("p");
    let init = vec!["init", "s", "--template", "demo.md", "--parent", "p"];
    let outs = racing_for(&f, "s", &vec![init; RUNS], || {
        logged(&f, "p", REGISTERED) == RUNS
    });
    let all: Vec<_> = outs.iter().map(describe).collect();
    assert_eq!(logged(&f, "p", REGISTERED), RUNS, "{all:#?}");
    let (made, refused): (Vec<_>, Vec<_>) = outs.iter().partition(|o| o.status.success());
    assert_eq!((made.len(), refused.len()), (1, RUNS - 1), "{all:#?}");
    for out in refused {
        assert_failed_with(out, "already exists");
        assert_failed_with(
            out,
            "the log of parent 'p' keeps the child registration this command wrote for it",
        );
    }
}

/// The same for sessions that each fenced a predecessor of their own first:
/// the ones that lost name it.
#[test]
fn an_init_that_lost_its_name_names_the_session_it_fenced() {
    const FENCED: &str = "\"session_superseded\"";
    let f = Fixture::new();
    let preds = ["p1", "p2", "p3"];
    let runs: Vec<Vec<&str>> = preds
        .iter()
        .map(|pred| {
            f.init(pred);
            let template = ["init", "s", "--template", "demo.md"];
            [&template[..], &["--supersede", "--continues", pred]].concat()
        })
        .collect();
    let all_fenced = || preds.iter().all(|pred| logged(&f, pred, FENCED) > 0);
    let outs = racing_for(&f, "s", &runs, all_fenced);
    let all: Vec<_> = outs.iter().map(describe).collect();
    assert!(all_fenced(), "{all:#?}");
    let lost: Vec<_> = preds
        .iter()
        .zip(&outs)
        .filter(|(_, out)| !out.status.success())
        .collect();
    assert_eq!(lost.len(), preds.len() - 1, "{all:#?}");
    for (pred, out) in lost {
        assert_failed_with(out, "session 's' already exists");
        assert_failed_with(out, &format!("'{pred}' was fenced before that"));
        assert_eq!(only_object(out)["fenced"], **pred, "{}", describe(out));
    }
}

/// Opens an anchor for the harness session `harness` and gives its name.
fn open_anchor(f: &Fixture, harness: &str, env: &[(&str, &str)]) -> String {
    let harness = format!("--harness-session={harness}");
    let args = [
        "session",
        "anchor",
        "open",
        harness.as_str(),
        "--source=startup",
    ];
    let out = f.koto_on(&f.host, &args, env);
    assert!(out.status.success(), "{}", describe(&out));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.lines()
        .find_map(|l| l.strip_prefix("anchor="))
        .unwrap_or_else(|| panic!("{}", describe(&out)))
        .to_string()
}

/// A decision of kind `judgment` recorded in session `s`.
const RECORD: &[&str] = &[
    "decisions",
    "record",
    "s",
    "--kind",
    "judgment",
    "--outcome",
    "settled",
    "--subject",
    "what=w",
    "--subject",
    "result=undecided",
    "--by",
    "session",
];

/// A decision, a pin and a replace each write an object of their own to the
/// bucket first. One the bucket refused was not written, and nothing is on
/// this host: the command says what the bucket answered.
#[test]
fn an_object_the_bucket_refused_is_not_the_commands_write() {
    let pin = &["session", "pin", "s", "--reason", "kept"][..];
    let replace = &["session", "replace", "s"][..];
    for (args, status) in [
        (RECORD, 403),
        (RECORD, 412),
        (RECORD, 501),
        (pin, 403),
        (pin, 501),
        (replace, 501),
    ] {
        let f = Fixture::new();
        f.init("s");
        // The bucket is asked once per host whether it honours conditional
        // writes, by the first of these commands.
        f.init("first");
        let first: Vec<&str> = RECORD
            .iter()
            .map(|a| if *a == "s" { "first" } else { a })
            .collect();
        f.ok(&first);
        let _other = OtherWriter::start(&f, "s");
        let before = f.local_log("s");
        f.s3.fail_writes(status);
        f.s3.clear_requests();
        let out = f.koto(args);
        let case = format!("{} {status}: {}", args[1], describe(&out));
        assert!(!f.write_requests().is_empty(), "nothing was sent: {case}");
        assert_failed_with(&out, "");
        assert_eq!(f.local_log("s"), before, "{case}");
    }
}

/// What a session still owes from an earlier command goes up at the start of
/// the next one: the pointer beside the session it continues, its hold by an
/// anchor, and the copies of its predecessor's questions. None of it is the
/// write of a command that is then refused.
#[test]
fn what_an_earlier_command_left_owed_is_not_the_commands_write() {
    let bad = r#"{"choice":"neither"}"#;
    // The pointer beside the session it continues.
    let f = Fixture::new();
    f.init("p");
    let successor = [
        "init",
        "s",
        "--template",
        "demo.md",
        "--supersede",
        "--continues",
        "p",
    ];
    f.ok(&successor);
    let dir = Fixture::session_dir_on(&f.host, "s");
    std::fs::remove_file(dir.join(".continues-pointer")).unwrap();
    let _other = OtherWriter::start(&f, "s");
    f.s3.clear_requests();
    let out = f.koto(&["rewind", "s"]);
    let sent = f.write_requests();
    assert!(
        sent.iter().any(|r| r.contains("/koto/continued-by/")),
        "the pointer wasn't pushed: {sent:?}"
    );
    assert_failed_with(&out, "initial state");

    // The hold by the anchor that ticks it.
    let f = Fixture::new();
    f.init("s");
    let anchor = open_anchor(&f, "one", &[]);
    let env = [("KOTO_ANCHOR", anchor.as_str())];
    let tick = |data: &str| f.koto_on(&f.host, &["next", "s", "--with-data", data], &env);
    let out = tick(STAY);
    assert!(out.status.success(), "{}", describe(&out));
    let holds = Fixture::session_dir_on(&f.host, &anchor).join("ctx/koto/holds");
    std::fs::remove_dir_all(&holds).unwrap();
    let _other = OtherWriter::start(&f, "s");
    f.s3.clear_requests();
    let out = tick(bad);
    let sent = f.write_requests();
    assert!(
        sent.iter().any(|r| r.contains("/koto/holds/")),
        "the hold wasn't pushed: {sent:?}"
    );
    assert_failed_with(&out, "neither");

    // The copies of its predecessor's questions.
    let f = Fixture::new();
    f.init("p");
    let complete = {
        let header: Value =
            serde_json::from_slice(f.local_log("p").split(|b| *b == b'\n').next().unwrap())
                .unwrap();
        let id = header["session_id"].as_str().unwrap().to_string();
        f.key("s", &format!("ctx/koto/children-start-complete/{id}"))
    };
    f.s3.fail("PUT", &complete, 403);
    let out = f.ok(&successor);
    assert_eq!(
        only_object(&out)["start_copy"],
        "owed",
        "{}",
        describe(&out)
    );
    f.s3.clear_faults();
    let _other = OtherWriter::start(&f, "s");
    f.s3.clear_requests();
    let out = f.koto(&["next", "s", "--with-data", bad]);
    let sent = f.write_requests();
    assert!(
        sent.contains(&format!("PUT {complete}")),
        "the copies weren't finished: {sent:?}"
    );
    assert_failed_with(&out, "neither");
}

/// A command that stopped between a decision's event and its record leaves
/// the record to the next one, and one whose copy didn't reach the session
/// responsible for it leaves the copy. Neither is the write of the command
/// that finishes it and is then refused.
#[test]
fn a_decision_an_earlier_command_left_is_not_the_commands_write() {
    // The record of a decision that is in the log.
    let f = Fixture::new();
    f.init("s");
    let stopped = f.koto_on(
        &f.host,
        &[
            "overrides",
            "record",
            "s",
            "--gate",
            "ci",
            "--rationale",
            "checked by hand",
            "--by",
            "session",
        ],
        &[("KOTO_TEST_DECISION_FAULT", "after-event")],
    );
    assert_eq!(stopped.status.code(), Some(86), "{}", describe(&stopped));
    let _other = OtherWriter::start(&f, "s");
    f.s3.clear_requests();
    let out = f.koto(&["next", "s", "--with-data", r#"{"choice":"neither"}"#]);
    let sent = f.write_requests();
    assert!(
        sent.iter().any(|r| r.contains("/s/ctx/koto/decisions/")),
        "the record wasn't published: {sent:?}"
    );
    assert_failed_with(&out, "neither");

    // The copy for the session it was dispatched by.
    let f = Fixture::new();
    f.init("p");
    let init = ["init", "s", "--template", "demo.md", "--dispatched-by", "p"];
    f.ok(&init);
    f.s3.clear_requests();
    f.ok(RECORD);
    let sent = f.write_requests();
    let key_of = |part: &str| {
        let put = sent
            .iter()
            .filter_map(|r| r.strip_prefix("PUT "))
            .find(|key| key.contains(part) && key.ends_with("000000000001"));
        let key = put.unwrap_or_else(|| panic!("no {part} in {sent:?}"));
        move |n: u32| key.replace("000000000001", &format!("{n:012}"))
    };
    let copy = key_of("/p/ctx/koto/children/");
    let record = key_of("/s/ctx/koto/decisions/");
    f.s3.fail("PUT", &copy(2), 500);
    f.koto(RECORD);
    assert!(f.s3.object(&record(2)).is_some());
    assert!(f.s3.object(&copy(2)).is_none());
    f.s3.clear_faults();
    f.s3.fail("PUT", &record(3), 403);
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(RECORD);
    assert!(f.s3.object(&copy(2)).is_some(), "{}", describe(&out));
    assert_failed_with(&out, "403");
}

/// The pointer to a dispatched anchor that this host still owes goes up at
/// the start of any command. That isn't the command's own write, whether
/// the pointer is listed as owed or found by the workspace's migration, and
/// whether or not its push succeeds.
#[test]
fn an_owed_pointer_pushed_on_the_way_is_not_the_commands_write() {
    for migrating in [false, true] {
        for refused in [false, true] {
            let f = Fixture::new();
            f.init("s");
            let parent = open_anchor(&f, "one", &[]);
            let prefix = f.prefix();
            let child = open_anchor(
                &f,
                "two",
                &[
                    ("KOTO_DISPATCHER_ANCHOR", &parent),
                    ("KOTO_DISPATCHER_PREFIX", &prefix),
                ],
            );
            let pointer =
                f.s3.keys()
                    .into_iter()
                    .find(|k| k.contains("/koto/dispatched/") && k.ends_with(&child))
                    .expect("the pointer to the dispatched anchor");
            let _other = OtherWriter::start(&f, "s");
            // As if its first push had failed, or no koto here had known
            // pointers yet.
            f.s3.remove(&pointer);
            let fleet = f.host.home.join(".koto").join("fleet");
            if migrating {
                std::fs::remove_dir_all(fleet.join("migrated-v1")).unwrap();
            } else {
                std::fs::create_dir_all(fleet.join("owed")).unwrap();
                let mark = serde_json::json!({"v": 1, "anchor": child, "key": pointer});
                std::fs::write(fleet.join("owed").join(&child), mark.to_string()).unwrap();
            }
            if refused {
                f.s3.fail("PUT", &pointer, 403);
            }
            f.s3.clear_requests();
            let out = f.koto(&[
                "context",
                "add",
                "s",
                UNUSABLE_KEY,
                "--from-file",
                "note.txt",
            ]);
            let case = format!("migrating: {migrating}, refused: {refused}");
            assert!(
                f.write_requests().contains(&format!("PUT {pointer}")),
                "{case}: the pointer wasn't pushed: {:?}",
                f.write_requests()
            );
            assert_eq!(f.s3.object(&pointer).is_some(), !refused, "{case}");
            assert_failed_with(&out, "context key contains invalid character");
            assert_owed_line_last(&out, "s");
        }
    }
}

/// A command that reports its failure on stderr keeps stdout empty and its
/// own exit code.
#[test]
fn a_refusal_on_stderr_stays_on_stderr() {
    let f = Fixture::new();
    f.init("s");
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(&[
        "session",
        "update",
        "s",
        "--execution-dir",
        "/no/such/directory",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(out.stdout.is_empty(), "{}", describe(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr
            .lines()
            .next()
            .is_some_and(|l| l.contains("no such directory on this machine")),
        "{}",
        describe(&out)
    );
    assert_owed_line_last(&out, "s");
}

/// A bucket another host moved on refuses the write before it lands, so
/// the conflict says nothing was applied, whatever else is still owed.
#[test]
fn another_hosts_version_refuses_a_write_with_other_marks_pending() {
    let f = Fixture::new();
    f.init("s");
    let key = f.key("s", "version.json");
    let local = Fixture::session_dir_on(&f.host, "s").join("version.json");
    let version: Value = serde_json::from_slice(&std::fs::read(local).unwrap()).unwrap();
    let ahead = version["version"].as_u64().unwrap() + 5;
    f.s3.put(
        &key,
        serde_json::json!({
            "version": ahead,
            "last_sync_base": ahead,
            "machine_id": "another-host",
        })
        .to_string()
        .as_bytes(),
    );
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert_nothing_of(&f, "s", "notes.md");
}

/// A command that settles an earlier write first and can't says
/// `applied: false`, and nothing of its own write is anywhere. Run again
/// once the bucket answers, it lands once.
#[test]
fn nothing_of_a_write_answered_applied_false_is_anywhere() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.fail_writes(500);
    let add = ["context", "add", "s", "notes.md", "--from-file", "note.txt"];
    let out = f.koto(&add);
    assert_push_owed(&out, false, &log_and_version());
    assert_nothing_of(&f, "s", "notes.md");

    f.s3.clear_faults();
    f.ok(&["session", "flush", "s"]);
    assert_nothing_of(&f, "s", "notes.md");
    f.ok(&add);
    assert_eq!(
        f.s3.object(&f.key("s", "ctx/notes.md")).as_deref(),
        Some(&b"note"[..])
    );
    let log = f.local_log("s");
    assert_eq!(f.bucket_log("s"), Some(log.clone()));
    let added = String::from_utf8_lossy(&log)
        .lines()
        .filter(|l| l.contains("\"context_added\"") && l.contains("\"key\":\"notes.md\""))
        .count();
    assert_eq!(added, 1, "the add is in the log once");
}

/// The same for a tick: the evidence it answered `applied: false` for is in
/// no log, not after a flush either, and submitted again it is there once.
#[test]
fn evidence_answered_applied_false_is_in_no_log() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.fail_writes(500);
    let before = f.local_log("s");
    assert_push_owed(&f.next("s", GO), false, &log_and_version());
    assert_eq!(f.local_log("s"), before, "nothing of the tick is here");

    f.s3.clear_faults();
    f.ok(&["session", "flush", "s"]);
    assert_eq!(f.local_log("s"), before);
    assert_eq!(f.bucket_log("s"), Some(before));
    let out = f.next("s", GO);
    assert!(out.status.success(), "{}", describe(&out));
    let log = f.local_log("s");
    assert_eq!(f.bucket_log("s"), Some(log.clone()));
    let submitted = String::from_utf8_lossy(&log)
        .lines()
        .filter(|l| l.contains("\"evidence_submitted\"") && l.contains("\"choice\":\"go\""))
        .count();
    assert_eq!(submitted, 1, "the evidence is in the log once");
}

/// A tick whose gate wrote and which then fails still answers for that
/// write: the tick can't tell what a command it ran wrote.
#[test]
fn an_error_after_a_gate_wrote_still_says_applied() {
    let f = Fixture::new();
    let koto = koto_command::koto_bin();
    let log = Fixture::session_dir_on(&f.host, "s").join("koto-s.state.jsonl");
    let template = format!(
        r#"---
name: gate-writes-demo
version: "1.0"
initial_state: start
states:
  start:
    gates:
      writes:
        type: command
        command: '{koto} context add s made.md --from-file note.txt && echo damaged >> {log}'
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#,
        koto = koto.display(),
        log = log.display(),
    );
    std::fs::write(f.host.ws.join("writes.md"), template).unwrap();
    f.ok(&["init", "s", "--template", "writes.md"]);
    f.s3.fail_writes(500);
    let out = f.koto(&["next", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{}", describe(&out));
    assert_eq!(object["applied"], true, "{}", describe(&out));
    assert!(
        required_in(&object).contains(&OwedObject::context("made.md")),
        "{}",
        describe(&out)
    );
}

/// `s` has dispatched `child`, asked for by `requested_by`, and `child` has
/// finished: the next tick of `s` records in its log that the requester was
/// woken.
fn a_finished_child(f: &Fixture, requested_by: &str) {
    use koto::engine::persistence::{append_event, read_header};
    use koto::engine::terminal_index::{append_terminal_index_entry, TerminalIndexEntry};
    use koto::engine::types::EventPayload;

    f.init("s");
    f.init("child");
    let log = |name: &str| {
        Fixture::session_dir_on(&f.host, name).join(format!("koto-{name}.state.jsonl"))
    };
    let mut header = read_header(&log("child")).unwrap();
    header.requested_by = Some(requested_by.to_string());
    let old = std::fs::read_to_string(log("child")).unwrap();
    let (_, events) = old.split_once('\n').unwrap();
    let header = serde_json::to_string(&header).unwrap();
    std::fs::write(log("child"), format!("{header}\n{events}")).unwrap();

    let dispatched = EventPayload::EvidenceSubmitted {
        state: "request_store.dispatch".to_string(),
        fields: [
            ("kind", serde_json::json!("ChildDispatched")),
            ("child_session_id", serde_json::json!("child")),
            ("coord_id", serde_json::json!("s")),
            ("dispatch_epoch", serde_json::json!(0)),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into(),
        submitter_cwd: None,
        source: None,
        exported_fields: None,
    };
    append_event(&log("s"), &dispatched, "2026-05-24T00:00:00Z").unwrap();
    append_terminal_index_entry(
        &f.host.home.join(".koto"),
        &TerminalIndexEntry {
            session_id: "child".to_string(),
            terminal_at: "2026-05-24T00:00:05.000Z".to_string(),
            header_mtime_ns: 1_000_000,
            terminal_state: "done".to_string(),
            has_result: false,
        },
    )
    .unwrap();
}

/// A tick that recorded a finished child's wake and then refuses its
/// evidence answers for that record. So does one whose wake failed after the
/// record was written.
#[test]
fn a_tick_refused_after_it_recorded_a_wake_says_applied() {
    // "not a session id" can't be woken, which is found after the record.
    for requested_by in ["s", "not a session id"] {
        let f = Fixture::new();
        a_finished_child(&f, requested_by);
        let _other = OtherWriter::start(&f, "s");
        let woken = || {
            String::from_utf8(f.local_log("s"))
                .unwrap()
                .matches("RequesterWoken")
                .count()
        };
        assert_eq!(woken(), 0);
        let out = f.next("s", r#"{"choice":"neither"}"#);
        assert_eq!(woken(), 1, "{requested_by}: {}", describe(&out));
        assert_eq!(
            out.status.code(),
            Some(3),
            "{requested_by}: {}",
            describe(&out)
        );
        let object = only_object(&out);
        assert_eq!(object["code"], "push_owed", "{requested_by}: {object}");
        assert_eq!(object["applied"], true, "{requested_by}: {object}");

        // The next tick has no wake to record, so it wrote nothing.
        let out = f.next("s", r#"{"choice":"neither"}"#);
        assert_eq!(woken(), 1, "{requested_by}: {}", describe(&out));
        assert_eq!(
            out.status.code(),
            Some(2),
            "{requested_by}: {}",
            describe(&out)
        );
        assert!(
            only_object(&out).get("applied").is_none(),
            "{requested_by}: {}",
            describe(&out)
        );
        assert_owed_line_last(&out, "s");
    }
}

/// A command that succeeded while another writer still owes exits 3 for
/// that push. The template is the one marked, since an add doesn't send it;
/// the version record then waits for it.
///
/// This is the part of koto#1199 that is still open: an add whose own writes
/// are confirmed is to exit 0. Whoever builds that changes this test.
#[test]
fn a_successful_add_still_answers_for_another_writers_push() {
    let f = Fixture::new();
    f.init("s");
    let _other = OtherWriter::start(&f, "s");
    owed::mark(&Fixture::session_dir_on(&f.host, "s"), OwedClass::Template).unwrap();
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_push_owed(
        &out,
        true,
        &[class(OwedClass::Template), class(OwedClass::VersionRecord)],
    );
    assert_eq!(
        f.s3.object(&f.key("s", "ctx/notes.md")).as_deref(),
        Some(&b"note"[..]),
        "the add itself is in the bucket"
    );
}
