//! The reads leave the workspace's fleet migration, and the owed-pointer
//! repair, to the next cloud command in the workspace that isn't one of them.
//!
//! The migration writes the children pointer of every anchor homed in the
//! workspace that names a dispatcher, one request after another, and leaves
//! its marker only once every anchor has been tried. A caller that stops a
//! read at a time limit (`shirabe question pending` gives `decisions open`
//! 25 seconds) killed the read before the marker landed, so on a store with
//! many such anchors every later read in that workspace ran the whole
//! migration again and was killed again. Here the reads run with the marker
//! gone and the pointers missing: none of them writes to the bucket or
//! leaves the marker, and the first other command afterwards (`koto status`,
//! itself read-only to the store) migrates.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use fleet_home::*;

#[test]
fn reads_leave_the_workspace_migration_to_the_next_other_command() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let kids: Vec<String> = (0..4)
        .map(|i| a.child_of(&format!("kid{i}"), &top, &a, &s3))
        .collect();
    a.held("work", &kids[0]);
    let identity = a.raise("work", "which-way", "person:owner");
    let id = identity.rsplit('/').next().unwrap().to_string();
    let note = a.ws.join("note.md");
    std::fs::write(&note, "a note").unwrap();
    let out = a.run(&[
        "context",
        "add",
        "work",
        "note.md",
        "--from-file",
        note.to_str().unwrap(),
    ]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);

    // As a workspace is before its migration: no marker, and none of its
    // anchors' pointers in the bucket.
    let pointers: Vec<String> = s3
        .keys()
        .into_iter()
        .filter(|k| {
            k.contains("/ctx/koto/dispatched/") && kids.iter().any(|kid| k.ends_with(kid.as_str()))
        })
        .collect();
    assert_eq!(pointers.len(), kids.len(), "{:?}", s3.keys());
    for key in &pointers {
        s3.remove(key);
    }
    let markers = a.home.join(".koto/fleet/migrated-v1");
    std::fs::remove_dir_all(&markers).unwrap();
    let marker = markers.join(workspace_prefix(&a.ws));

    let reads: Vec<Vec<&str>> = vec![
        vec![
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            "work",
            "--format",
            "v1",
        ],
        vec!["decisions", "open", "--at", "work"],
        vec!["decisions", "list", "work"],
        vec!["decisions", "list", "work", "--format", "v1"],
        vec!["decisions", "show", "work", &id],
        vec!["decisions", "chain", "work"],
        vec!["decisions", "history", &identity],
        vec!["decisions", "attempts", "--at", "work"],
        vec![
            "decisions",
            "precedent",
            "--person",
            "owner",
            "--chain",
            "work",
        ],
        vec!["session", "chain", "work"],
        vec!["session", "identity", "work"],
        vec!["session", "origin", "work"],
        vec!["context", "get", "work", "note.md"],
        vec!["context", "exists", "work", "note.md"],
        vec!["context", "list", "work"],
        vec!["context", "history", "work", "note.md"],
    ];
    for args in &reads {
        s3.clear_requests();
        let out = a.run(args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        let writes: Vec<String> = s3
            .requests()
            .into_iter()
            .filter(|r| r.method != "GET" && r.method != "HEAD")
            .map(|r| format!("{} {}", r.method, r.key))
            .collect();
        assert!(
            writes.is_empty(),
            "{args:?} wrote to the bucket: {writes:?}"
        );
        assert!(!marker.exists(), "{args:?} ran the workspace migration");
    }

    // The next command outside the reads migrates the workspace.
    let out = a.run(&["status", "work"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(marker.exists(), "koto status didn't migrate the workspace");
    for key in &pointers {
        assert!(s3.object(key).is_some(), "the migration didn't write {key}");
    }
}

/// A manager's combined read lists a worker's question on its own host
/// while the worker's pointer is still owed: the read adds this host's
/// sessions below the position from its own store, not only from the
/// pointers in the bucket.
#[test]
fn a_read_lists_a_question_below_it_on_its_own_host_without_the_pointer() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let kid = a.child_of("kid", &top, &a, &s3);
    a.held("work", &kid);
    let id = a.raise("work", "which-way", "person:owner");
    let pointers = pointers_of(&s3, &kid);
    assert_eq!(pointers.len(), 1, "{:?}", s3.keys());
    for key in &pointers {
        s3.remove(key);
    }
    std::fs::remove_dir_all(a.home.join(".koto/fleet/migrated-v1")).unwrap();

    let read = a.fleet_read(&top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert!(
        !a.home.join(".koto/fleet/migrated-v1").exists(),
        "the read ran the workspace migration"
    );
    for key in &pointers {
        assert!(s3.object(key).is_none(), "the read wrote {key}");
    }
}

/// The same, with the worker in a second workspace on the manager's koto
/// root: the read still finds it from this host's store.
#[test]
fn a_read_lists_a_question_from_another_workspace_on_its_own_host_without_the_pointer() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let a2 = second_workspace(&a, &s3);
    let top = a.anchor("top", &[]);
    let kid = a2.child_of("kid", &top, &a, &s3);
    a2.held("work", &kid);
    let id = a2.raise("work", "which-way", "person:owner");
    let pointers = pointers_of(&s3, &kid);
    assert_eq!(pointers.len(), 1, "{:?}", s3.keys());
    for key in &pointers {
        s3.remove(key);
    }
    std::fs::remove_dir_all(a.home.join(".koto/fleet/migrated-v1")).unwrap();

    let read = a.fleet_read(&top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert!(
        !a.home.join(".koto/fleet/migrated-v1").exists(),
        "the read ran the workspace migration"
    );
    for key in &pointers {
        assert!(s3.object(key).is_none(), "the read wrote {key}");
    }
}

/// The children pointers in the bucket that name `kid`.
fn pointers_of(s3: &FakeS3, kid: &str) -> Vec<String> {
    s3.keys()
        .into_iter()
        .filter(|k| k.contains("/ctx/koto/dispatched/") && k.ends_with(kid))
        .collect()
}

/// A second workspace on `home`'s machine, sharing its `HOME` and cache.
fn second_workspace(home: &Home, s3: &FakeS3) -> Home {
    let other = Home::new(s3, &home.machine);
    Home {
        home: home.home.clone(),
        cache: home.cache.clone(),
        ..other
    }
}

/// Another host finds the worker only through its pointer, so a pointer
/// still owed in the worker's workspace leaves its question off that host's
/// listing until a command in that workspace other than the reads writes
/// it. Reads in the worker's workspace leave it owed; the worker's next
/// other command (a running workflow's `koto next`, or `koto status`)
/// writes it.
#[test]
fn another_host_lists_the_worker_once_its_workspace_runs_another_command() {
    let p = pair();
    p.b.held("wf", &p.child);
    let id = p.b.raise("wf", "in-wf", "person:owner");
    let pointer = pointer_key(
        &workspace_prefix(&p.a.ws),
        &p.top,
        &workspace_prefix(&p.b.ws),
        &p.child,
    );
    assert!(p.s3.object(&pointer).is_some(), "{:?}", p.s3.keys());
    p.s3.remove(&pointer);
    std::fs::remove_dir_all(p.b.home.join(".koto/fleet/migrated-v1")).unwrap();

    p.b.ok(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        "wf",
        "--format",
        "v1",
    ]);
    let read = p.a.fleet_read(&p.top);
    assert!(identities(&read).is_empty(), "{read}");

    let out = p.b.run(&["status", "wf"]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(
        p.s3.object(&pointer).is_some(),
        "koto status didn't migrate"
    );
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
}
