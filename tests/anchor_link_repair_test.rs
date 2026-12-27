//! An anchor whose opening was cut off before its dispatched-by link: the
//! next open writes the link (koto#1111). An anchor whose open recorded its
//! link write as failed: the next open, or `koto session link`, writes it
//! too, and until then the lists place the anchor under the dispatcher its
//! log names (koto#1126).
//!
//! A creating open writes the event that names the dispatcher, then the
//! link. Each test here that needs an anchor with only the first gets it by
//! killing a real open between the two, with no store file edited: the open
//! is made to wait at its link write, on a lock the test holds under the
//! local backend and on a held reply under the cloud one, and is killed
//! there. One test needs an open killed inside the link's write, where no
//! wait can be placed: it kills the open just before and puts in place the
//! link's file that a finished open in another home wrote. Homes and stores
//! are scratch ones, and the bucket is the in-process endpoint in
//! `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::*;
use serde_json::{json, Value};

const LOCAL: (&str, &str) = ("KOTO_SESSION_BACKEND", "local");
const REACH: Duration = Duration::from_secs(30);

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + REACH;
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn kill(mut open: Child) {
    open.kill().unwrap();
    open.wait().unwrap();
}

fn open_args(harness: &str, source: &str, by: &str) -> Vec<String> {
    ["session", "anchor", "open"]
        .map(String::from)
        .into_iter()
        .chain([
            format!("--harness-session={harness}"),
            format!("--source={source}"),
            format!("--dispatched-by={by}"),
        ])
        .collect()
}

/// A home whose store is local.
struct Local {
    home: Home,
    _s3: FakeS3,
}

impl Local {
    /// With the anchors `anchor-C` and `anchor-D` open.
    fn new() -> Self {
        // Never asked anything: every command runs on the local backend.
        let s3 = FakeS3::start(BUCKET);
        let l = Local {
            home: Home::new(&s3, "machine-a"),
            _s3: s3,
        };
        for harness in ["C", "D"] {
            l.home.anchor(harness, &[LOCAL]);
        }
        l
    }

    fn run(&self, args: &[&str]) -> Out {
        self.home.run_env(&[LOCAL], args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out
    }

    fn dir(&self, session: &str) -> PathBuf {
        self.home.home.join(".koto/sessions").join(session)
    }

    fn link(&self, anchor: &str, peer: &str) -> PathBuf {
        self.dir(anchor)
            .join("ctx/koto/links/dispatched-by")
            .join(peer)
    }

    fn spawn_open(&self, harness: &str, by: &str) -> Child {
        let args = open_args(harness, "startup", by);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.home
            .command_env(&[LOCAL], &args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Kill the open of `anchor-<harness>`, dispatched by `anchor-C`, after
    /// its creating event is in the log and before its link: the link's
    /// write waits for the manifest lock, which is held here.
    fn cut(&self, harness: &str) -> String {
        self.cut_by(harness, "anchor-C")
    }

    /// [`Local::cut`], dispatched by `by`.
    fn cut_by(&self, harness: &str, by: &str) -> String {
        let anchor = format!("anchor-{harness}");
        let ctx = self.dir(&anchor).join("ctx");
        std::fs::create_dir_all(&ctx).unwrap();
        let lock = std::fs::File::create(ctx.join("manifest.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let open = self.spawn_open(harness, by);
        let log = self.dir(&anchor).join(format!("koto-{anchor}.state.jsonl"));
        wait_for("the open never created its anchor", || {
            std::fs::read_to_string(&log).is_ok_and(|l| l.contains("anchor_started"))
        });
        kill(open);
        assert_eq!(
            self.origin(&anchor),
            json!({"state": "unrecorded", "named": by, "reason": "link not found"})
        );
        assert!(self.events(&anchor, "origin_unrecorded").is_empty());
        anchor
    }

    fn assert_lost(&self, anchor: &str) {
        assert_eq!(
            self.origin(anchor),
            json!({"state": "unrecorded", "named": "anchor-C", "reason": "link not found"})
        );
        assert!(self.events(anchor, "origin_unrecorded").is_empty());
    }

    /// A file where the anchor's dispatched-by links directory has to go,
    /// which fails that one write; the returned path removes it.
    fn block_link(&self, anchor: &str) -> PathBuf {
        let links = self.dir(anchor).join("ctx/koto/links");
        std::fs::create_dir_all(&links).unwrap();
        let file = links.join("dispatched-by");
        std::fs::write(&file, "not a directory").unwrap();
        file
    }

    /// Open `anchor-<harness>`, dispatched by `by`, with its link's write
    /// failing: the open records the failure in an `origin_unrecorded`
    /// event, as it does for a store error.
    fn fail_by(&self, harness: &str, by: &str) -> String {
        let anchor = format!("anchor-{harness}");
        let block = self.block_link(&anchor);
        let args = open_args(harness, "startup", by);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.ok(&args);
        assert!(out.stdout.contains("opened=new\n"), "{}", out.stdout);
        std::fs::remove_file(block).unwrap();
        self.assert_failed(&anchor, by);
        anchor
    }

    fn assert_failed(&self, anchor: &str, by: &str) {
        assert_eq!(
            self.origin(anchor),
            json!({"state": "unrecorded", "named": by, "reason": "link write failed: store error"})
        );
        assert_eq!(self.events(anchor, "origin_unrecorded").len(), 1);
    }

    /// Start workflow `name` held by `anchor`.
    fn held(&self, name: &str, anchor: &str) {
        let template = self.home.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let out = self.home.run_env(
            &[LOCAL, ("KOTO_ANCHOR", anchor)],
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    /// The sessions whose questions `decisions open --at` lists at `at`.
    fn at_list(&self, at: &str) -> Vec<String> {
        let mut v: Vec<String> = self.ok(&["decisions", "open", "--at", at]).json()["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| q["session"].as_str().unwrap_or("?").to_string())
            .collect();
        v.sort();
        v
    }

    /// The sessions whose attempts `decisions attempts --at` lists at `at`.
    fn attempts_at(&self, at: &str) -> Vec<String> {
        let mut v: Vec<String> = self.ok(&["decisions", "attempts", "--at", at]).json()["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["session"].as_str().unwrap_or("?").to_string())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// Continue the anchor of `harness` from an environment that names `by`.
    fn reopen_out(&self, harness: &str, by: &str) -> Out {
        let args = open_args(harness, "resume", by);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.ok(&args);
        assert!(out.stdout.contains("opened=continued\n"), "{}", out.stdout);
        out
    }

    /// [`Local::reopen_out`]'s stdout.
    fn reopen(&self, harness: &str, by: &str) -> String {
        self.reopen_out(harness, by).stdout
    }

    fn origin(&self, session: &str) -> Value {
        self.ok(&["session", "origin", session]).json()["origin"].clone()
    }

    fn events(&self, session: &str, ty: &str) -> Vec<Value> {
        let log = self
            .dir(session)
            .join(format!("koto-{session}.state.jsonl"));
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e["type"] == ty)
            .collect()
    }

    fn links(&self, anchor: &str) -> Vec<Value> {
        self.events(anchor, "context_added")
            .into_iter()
            .filter(|e| {
                e["payload"]["key"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("koto/links/dispatched-by/"))
            })
            .collect()
    }

    /// Ask the owner `question` in `session`.
    fn ask(&self, session: &str, question: &str) {
        let what = format!("what={question}");
        let basis = self
            .ok(&[
                "decisions",
                "record",
                session,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                &what,
                "--subject",
                "result=undecided",
                "--by",
                "session",
            ])
            .json();
        let basis = format!("{session}:{}", basis["id"].as_str().unwrap());
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let packet = packet_subject(question);
        self.ok(&[
            "decisions",
            "record",
            session,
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
            "--by",
            "session",
        ]);
    }

    /// The sessions whose questions to the owner are listed at `at`, and
    /// whether the gate there passes.
    fn owner_list(&self, at: &str) -> (Vec<String>, bool) {
        let read = ["decisions", "open", "--person", "owner", "--at", at];
        let listed = self.ok(&read).json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["raised_by"].as_str().unwrap().to_string())
            .collect();
        let gate = self.run(&[&read[..], &["--gate"]].concat()).json();
        (listed, gate["pass"].as_bool().unwrap())
    }
}

fn dispatched(by: &str) -> Value {
    json!({"state": "dispatched", "dispatcher": by, "dispatcher_kind": "anchor"})
}

fn changed(to: &str, by: &str) -> Value {
    json!({
        "state": "dispatched", "dispatcher": to, "dispatcher_kind": "anchor",
        "changed_by": by,
    })
}

/// The issue itself: the next open writes the link to the dispatcher the
/// creating event names, not the one this open's environment names. The
/// anchor's open question is in that dispatcher's list and gate before the
/// repair as well as after it (koto#1126).
#[test]
fn the_next_open_writes_the_link_a_killed_open_left_out() {
    let l = Local::new();
    let w = l.cut("w");
    l.ask(&w, "ship-it");
    assert_eq!(l.owner_list("anchor-C"), (vec![w.clone()], false));

    let out = l.reopen("w", "anchor-D");
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
    assert!(out.contains("origin=dispatched\n"), "{out}");
    assert!(!l.link(&w, "anchor-D").exists());
    assert_eq!(l.owner_list("anchor-C"), (vec![w.clone()], false));

    // The open after that has nothing left to write.
    let out = l.reopen("w", "anchor-C");
    assert!(!out.contains("origin="), "{out}");
    assert_eq!(l.links(&w).len(), 1);
}

/// An open killed inside the link's write, after the link's file and before
/// the manifest entry listing it, leaves a link no reader sees. The next
/// open writes it whole.
#[test]
fn the_next_open_finishes_a_link_the_manifest_does_not_list() {
    // The link's file, from the same open in another home, which finished.
    let whole = Local::new();
    let args = open_args("w", "startup", "anchor-C");
    whole.ok(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let written = std::fs::read(whole.link("anchor-w", "anchor-C")).unwrap();

    let l = Local::new();
    let ctx = l.dir("anchor-w").join("ctx");
    std::fs::create_dir_all(&ctx).unwrap();
    // Reading a FIFO waits for a writer, so the open stops where it reads
    // the manifest to add the link's entry. Opening the FIFO to write, with
    // no wait, works only once the open is there.
    let manifest = ctx.join("manifest.json");
    let path = std::ffi::CString::new(manifest.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let open = l.spawn_open("w", "anchor-C");
    let mut held = None;
    wait_for("the open never read the manifest", || {
        held = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&manifest)
            .ok();
        held.is_some()
    });
    kill(open);
    drop(held);
    std::fs::remove_file(&manifest).unwrap();
    // The open reads the manifest, puts the link's file in place and then
    // replaces the manifest. Nothing can stop it between the last two, so
    // the file is put there here, into the folder the open made for it.
    std::fs::write(l.link("anchor-w", "anchor-C"), written).unwrap();
    l.assert_lost("anchor-w");

    l.reopen("w", "anchor-C");
    assert_eq!(l.origin("anchor-w"), dispatched("anchor-C"));
}

/// A dispatcher changed while the link was missing stays changed: no open
/// puts the creating event's dispatcher back, or links to it.
#[test]
fn a_dispatcher_changed_since_the_cut_open_is_kept() {
    let l = Local::new();
    let corrected = l.cut("corrected");
    l.ok(&[
        "session", "anchor", "correct", "--anchor", &corrected, "--old", "anchor-C", "--new",
        "anchor-D",
    ]);
    let adopted = l.cut("adopted");
    l.ok(&["session", "link", &adopted, "--adopted-by", "anchor-D"]);

    // `continues`: a successor held by the cut anchor takes over a workflow
    // whose own anchor `anchor-D` dispatched.
    let continued = l.cut("continues");
    let holder = l
        .home
        .anchor("holder", &[LOCAL, ("KOTO_DISPATCHER_ANCHOR", "anchor-D")]);
    let template = l.home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let template = template.to_str().unwrap();
    for (anchor, args) in [
        (&holder, vec!["init", "old", "--template", template]),
        (
            &continued,
            vec![
                "init",
                "next",
                "--template",
                template,
                "--continues",
                "old",
                "--supersede",
            ],
        ),
    ] {
        let out = l.home.run_env(&[LOCAL, ("KOTO_ANCHOR", anchor)], &args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    for (harness, anchor, by) in [
        ("corrected", &corrected, "correction"),
        ("adopted", &adopted, "adopted"),
        ("continues", &continued, "continues"),
    ] {
        assert_eq!(l.origin(anchor), changed("anchor-D", by));
        let out = l.reopen(harness, "anchor-C");
        assert!(!out.contains("origin="), "{out}");
        assert_eq!(l.origin(anchor), changed("anchor-D", by));
        assert!(!l.link(anchor, "anchor-C").exists(), "{by}: linked back");
    }
}

/// A correction made at the same moment as the repairing open wins,
/// whichever of the two takes the anchor's lock first. Both are made to
/// wait on that lock, held here, and each goes first in half the rounds.
#[test]
fn a_correction_racing_the_repairing_open_wins() {
    let l = Local::new();
    for i in 0..6 {
        let harness = format!("race{i}");
        let anchor = l.cut(&harness);
        let reopen = || {
            l.reopen(&harness, "anchor-C");
        };
        let correct = || {
            l.ok(&[
                "session", "anchor", "correct", "--anchor", &anchor, "--old", "anchor-C", "--new",
                "anchor-D",
            ]);
        };
        let lock = std::fs::File::open(l.dir(&anchor).join(".anchor-open.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        std::thread::scope(|s| {
            let queue = || std::thread::sleep(Duration::from_millis(300));
            if i % 2 == 0 {
                s.spawn(correct);
                queue();
                s.spawn(reopen);
            } else {
                s.spawn(reopen);
                queue();
                s.spawn(correct);
            }
            queue();
            drop(lock);
        });
        assert_eq!(l.origin(&anchor), changed("anchor-D", "correction"));
        // The old dispatcher's link may be there only from before the
        // correction: a repair that ran after it had nothing to write.
        let corrected = &l.events(&anchor, "dispatcher_corrected")[0]["seq"];
        let links = l.links(&anchor);
        assert_eq!(l.link(&anchor, "anchor-C").exists(), !links.is_empty());
        for link in links {
            assert!(link["seq"].as_u64() < corrected.as_u64(), "{link}");
        }
    }
}

/// Opens of one anchor at the same time write its link once.
#[test]
fn opens_at_once_write_one_link() {
    let l = Local::new();
    let w = l.cut("w");
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| l.reopen("w", "anchor-C"));
        }
    });
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
    assert_eq!(l.links(&w).len(), 1);
    let body: Value =
        serde_json::from_slice(&std::fs::read(l.link(&w, "anchor-C")).unwrap()).unwrap();
    assert_eq!(body["session"], "anchor-C");
    assert_eq!(body["via"], "anchor");
}

/// A repair whose link can't be written fails nothing and settles nothing:
/// the open warns, the log gains no `origin_unrecorded`, and the first open
/// that can write the link does.
#[test]
fn a_repair_that_fails_is_tried_again_at_the_next_open() {
    let l = Local::new();
    let w = l.cut("w");
    // A file where the links directory has to go fails that one write.
    let links = l.dir(&w).join("ctx/koto/links");
    std::fs::create_dir_all(&links).unwrap();
    std::fs::write(links.join("dispatched-by"), "not a directory").unwrap();
    for _ in 0..2 {
        let out = l.reopen_out("w", "anchor-C");
        assert!(!out.stdout.contains("origin="), "{}", out.stdout);
        assert!(
            out.stderr.contains("dispatched-by link; the next open"),
            "{}",
            out.stderr
        );
        l.assert_lost(&w);
    }

    std::fs::remove_file(links.join("dispatched-by")).unwrap();
    l.reopen("w", "anchor-C");
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
}

/// A context manifest that can't be read at one open says nothing of the
/// link: neither an anchor whose link is there nor one that lost it is
/// changed, and both read right once the manifest does.
#[test]
fn an_open_that_cannot_read_the_manifest_settles_nothing() {
    let l = Local::new();
    l.home
        .anchor("whole", &[LOCAL, ("KOTO_DISPATCHER_ANCHOR", "anchor-C")]);
    assert_eq!(l.origin("anchor-whole"), dispatched("anchor-C"));
    l.cut("cut");

    for harness in ["whole", "cut"] {
        let anchor = format!("anchor-{harness}");
        let manifest = l.dir(&anchor).join("ctx/manifest.json");
        let held = std::fs::read(&manifest).ok();
        let links = l.links(&anchor).len();
        std::fs::write(&manifest, "{").unwrap();
        let out = l.reopen(harness, "anchor-C");
        assert!(!out.contains("origin="), "{out}");
        assert!(l.events(&anchor, "origin_unrecorded").is_empty());
        assert_eq!(l.links(&anchor).len(), links);
        match held {
            Some(bytes) => std::fs::write(&manifest, bytes).unwrap(),
            None => std::fs::remove_file(&manifest).unwrap(),
        }
        l.reopen(harness, "anchor-C");
        assert_eq!(l.origin(&anchor), dispatched("anchor-C"), "{harness}");
    }
}

/// `koto session link` on a link already there writes nothing and exits 0,
/// with a manifest it can't read too.
#[test]
fn linking_again_under_an_unreadable_manifest_changes_nothing() {
    let l = Local::new();
    let link = ["session", "link", "anchor-D", "--dispatched-by", "anchor-C"];
    assert_eq!(l.ok(&link).json()["written"], true);
    let manifest = l.dir("anchor-D").join("ctx/manifest.json");
    std::fs::write(&manifest, "{").unwrap();
    assert_eq!(l.ok(&link).json()["written"], false);
    assert_eq!(std::fs::read(&manifest).unwrap(), b"{");
}

// ===== A link recorded as failed (koto#1126) =====

/// An open that recorded its link write as failed is repaired by the next
/// open, as a cut one is: the link to the creating event's dispatcher is
/// written, no event is added, and the origin reads `dispatched`.
#[test]
fn the_next_open_writes_a_link_recorded_as_failed() {
    let l = Local::new();
    let w = l.fail_by("w", "anchor-C");
    let out = l.reopen("w", "anchor-D");
    assert!(out.contains("origin=dispatched\n"), "{out}");
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
    assert!(!l.link(&w, "anchor-D").exists());
    assert_eq!(l.events(&w, "origin_unrecorded").len(), 1);
    assert_eq!(l.links(&w).len(), 1);

    let out = l.reopen("w", "anchor-C");
    assert!(!out.contains("origin="), "{out}");
    assert_eq!(l.links(&w).len(), 1);
}

/// `koto session link` writing the missing link is a repair too: the origin
/// reads `dispatched` once it is there.
#[test]
fn linking_by_hand_repairs_a_link_recorded_as_failed() {
    let l = Local::new();
    let w = l.fail_by("w", "anchor-C");
    let out = l.ok(&["session", "link", &w, "--dispatched-by", "anchor-C"]);
    assert_eq!(out.json()["written"], true);
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
    assert_eq!(l.events(&w, "origin_unrecorded").len(), 1);
}

/// A retry that fails records nothing: the origin keeps the recorded
/// reason, the log gains no second event, and the next open that can write
/// the link does.
#[test]
fn a_failed_retry_leaves_a_recorded_failure_as_it_was() {
    let l = Local::new();
    let w = l.fail_by("w", "anchor-C");
    let block = l.block_link(&w);
    let out = l.reopen_out("w", "anchor-C");
    assert!(!out.stdout.contains("origin="), "{}", out.stdout);
    assert!(
        out.stderr.contains("dispatched-by link; the next open"),
        "{}",
        out.stderr
    );
    l.assert_failed(&w, "anchor-C");

    std::fs::remove_file(block).unwrap();
    l.reopen("w", "anchor-C");
    assert_eq!(l.origin(&w), dispatched("anchor-C"));
}

/// A dispatcher changed after the failure wins: no open links the creating
/// event's dispatcher, and the lists place the anchor under the new one.
#[test]
fn a_changed_dispatcher_wins_over_a_link_recorded_as_failed() {
    let l = Local::new();
    let w = l.fail_by("w", "anchor-C");
    l.ask(&w, "ship-it");
    l.ok(&["session", "link", &w, "--adopted-by", "anchor-D"]);
    assert_eq!(l.origin(&w), changed("anchor-D", "adopted"));
    let out = l.reopen("w", "anchor-C");
    assert!(!out.contains("origin="), "{out}");
    assert!(!l.link(&w, "anchor-C").exists());
    assert_eq!(l.owner_list("anchor-D"), (vec![w.clone()], false));
    assert_eq!(l.owner_list("anchor-C"), (vec![], true));
}

/// Before any repair, a question below an anchor whose link is missing is
/// in every list above it, two missing links down: the owner's list and
/// its gate, `decisions open --at` and `decisions attempts --at`. The
/// origin still reads `unrecorded`.
#[test]
fn questions_below_a_missing_link_are_listed_above_it() {
    let l = Local::new();
    let f = l.fail_by("f", "anchor-C");
    let g = l.cut_by("g", &f);
    l.held("work", &g);
    l.ask("work", "ship-it");

    for at in ["anchor-C", f.as_str(), g.as_str()] {
        assert_eq!(l.owner_list(at), (vec!["work".to_string()], false), "{at}");
        assert_eq!(l.at_list(at), vec!["work".to_string()], "{at}");
        assert_eq!(l.attempts_at(at), vec!["work".to_string()], "{at}");
    }
    // Not under a session outside the tree.
    assert_eq!(l.owner_list("anchor-D"), (vec![], true));
    assert_eq!(
        l.origin("work"),
        json!({"state": "unrecorded", "named": f, "reason": "link not found"})
    );
    l.assert_failed(&f, "anchor-C");
}

// ===== The cloud backend =====

/// Kill the open of `anchor-<harness>` on `p.b`, dispatched by `p.top`,
/// once its state file is in the bucket and before its link.
fn cut_on_cloud(p: &Pair, harness: &str) -> String {
    let anchor = format!("anchor-{harness}");
    let ap = workspace_prefix(&p.a.ws);
    let state = format!(
        "{}/{anchor}/koto-{anchor}.state.jsonl",
        workspace_prefix(&p.b.ws)
    );
    p.s3.hold("PUT", &state, 2 * REACH);
    let args = open_args(harness, "startup", &p.top);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let open =
        p.b.command_env(&[("KOTO_DISPATCHER_PREFIX", &ap)], &args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
    wait_for("the open never pushed its anchor", || {
        p.s3.object(&state).is_some()
    });
    kill(open);
    anchor
}

fn reopen_on_cloud(home: &Home, harness: &str, by: &str) -> Out {
    let args = open_args(harness, "resume", by);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = home.run(&args);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out
}

/// Under the cloud backend the repaired link is in the bucket, and the
/// origin and the dispatcher's list read it.
#[test]
fn on_the_cloud_backend_the_next_open_writes_the_link() {
    let p = pair();
    let w = cut_on_cloud(&p, "cut");
    let origin = |home: &Home| home.ok(&["session", "origin", &w])["origin"].clone();
    assert_eq!(origin(&p.b)["reason"], "link not found");
    let asked = p.b.ask(&w, "ship-it", "person:owner");

    reopen_on_cloud(&p.b, "cut", "anchor-someone-else");
    assert_eq!(origin(&p.b), dispatched(&p.top));
    let key = format!(
        "{}/{w}/ctx/koto/links/dispatched-by/{}",
        workspace_prefix(&p.b.ws),
        p.top
    );
    assert!(p.s3.object(&key).is_some(), "the link isn't in the bucket");
    assert!(identities(&p.a.fleet_read(&p.top)).contains(&asked));
}

/// Another machine's newer `version.json` refuses the repair's write. The
/// open has already done its own work, so it still exits 0, records nothing
/// about the link, and leaves it to the next open.
#[test]
fn a_version_conflict_at_the_repair_does_not_fail_the_open() {
    let p = pair();
    let w = cut_on_cloud(&p, "cut");
    let version = format!("{}/{w}/version.json", workspace_prefix(&p.b.ws));
    let before = p.s3.object(&version);
    p.s3.put(
        &version,
        br#"{"version":9,"last_sync_base":9,"machine_id":"otherhost"}"#,
    );
    let out = reopen_on_cloud(&p.b, "cut", &p.top);
    assert!(out.stdout.contains("opened=continued\n"), "{}", out.stdout);
    assert!(
        out.stderr.contains("dispatched-by link; the next open"),
        "{}",
        out.stderr
    );
    let log =
        p.b.home
            .join(format!(".koto/sessions/{w}/koto-{w}.state.jsonl"));
    let log = std::fs::read_to_string(log).unwrap();
    assert!(!log.contains("origin_unrecorded"), "{log}");

    match before {
        Some(bytes) => p.s3.put(&version, &bytes),
        None => p.s3.remove(&version),
    }
    reopen_on_cloud(&p.b, "cut", &p.top);
    assert_eq!(
        p.b.ok(&["session", "origin", &w])["origin"],
        dispatched(&p.top)
    );
}

/// The open prints its answer before it repairs, so a start hook that kills
/// one whose repair waits on a slow bucket still has the anchor's name.
#[test]
fn the_anchor_is_printed_before_a_slow_repair() {
    let p = pair();
    let w = cut_on_cloud(&p, "cut");
    let link = format!(
        "{}/{w}/ctx/koto/links/dispatched-by/{}",
        workspace_prefix(&p.b.ws),
        p.top
    );
    p.s3.hold("PUT", &link, 2 * REACH);
    let args = open_args("cut", "resume", &p.top);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let open =
        p.b.command_env(&[], &args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
    wait_for("the open never reached its repair", || {
        p.s3.object(&link).is_some()
    });
    let mut open = open;
    open.kill().unwrap();
    let out = String::from_utf8(open.wait_with_output().unwrap().stdout).unwrap();
    assert!(out.starts_with(&format!("anchor={w}\n")), "{out}");
    assert!(out.contains("\nprefix="), "{out}");
    assert!(!out.contains("origin="), "{out}");
}

fn requests_of(s3: &FakeS3, f: impl FnOnce()) -> Vec<String> {
    s3.clear_requests();
    f();
    s3.requests()
        .into_iter()
        .map(|r| match r.list_prefix {
            Some(p) => format!("LIST {p}"),
            None => format!("{} {}", r.method, r.key),
        })
        .collect()
}

fn strip(requests: &[String], anchor: &str) -> Vec<String> {
    requests.iter().map(|r| r.replace(anchor, "<a>")).collect()
}

/// Continuing an anchor whose link is there sends the bucket exactly what
/// continuing one with no dispatcher sends, so checking for the link costs
/// no request.
#[test]
fn continuing_a_linked_anchor_costs_no_extra_request() {
    let p = pair();
    let root = p.b.anchor("root", &[]);
    let baseline = requests_of(&p.s3, || {
        reopen_on_cloud(&p.b, "root", "");
    });
    let linked = requests_of(&p.s3, || {
        reopen_on_cloud(&p.b, "child", &p.top);
    });
    println!("continue, {} requests: {linked:#?}", linked.len());
    assert_eq!(strip(&linked, &p.child), strip(&baseline, &root));

    cut_on_cloud(&p, "cut");
    let repaired = requests_of(&p.s3, || {
        reopen_on_cloud(&p.b, "cut", &p.top);
    });
    println!("repair, {} requests: {repaired:#?}", repaired.len());
}

/// Under the cloud backend an open whose link write fails on this host
/// records it as failed (a bucket that refuses the push leaves the link
/// owed instead). The next open writes it into the bucket, another
/// machine's list then reads the anchor's question, and later opens cost
/// what continuing a linked anchor costs.
#[test]
fn on_the_cloud_backend_the_next_open_writes_a_link_recorded_as_failed() {
    let p = pair();
    let w = "anchor-failed".to_string();
    let link = format!(
        "{}/{w}/ctx/koto/links/dispatched-by/{}",
        workspace_prefix(&p.b.ws),
        p.top
    );
    let links = p.b.home.join(format!(".koto/sessions/{w}/ctx/koto/links"));
    std::fs::create_dir_all(&links).unwrap();
    std::fs::write(links.join("dispatched-by"), "not a directory").unwrap();
    let ap = workspace_prefix(&p.a.ws);
    let args = open_args("failed", "startup", &p.top);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // The failed write's owed record makes this open exit 3 after its
    // answer, as on main; only what it recorded matters here.
    let out = p.b.run_env(&[("KOTO_DISPATCHER_PREFIX", &ap)], &args);
    assert!(
        out.stdout.contains("origin=unrecorded\n"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    std::fs::remove_file(links.join("dispatched-by")).unwrap();
    let origin = |home: &Home| home.ok(&["session", "origin", &w])["origin"].clone();
    assert_eq!(
        origin(&p.b)["reason"],
        "link write failed: store error",
        "{}",
        out.stdout
    );
    let asked = p.b.ask(&w, "ship-it", "person:owner");

    reopen_on_cloud(&p.b, "failed", &p.top);
    assert_eq!(origin(&p.b), dispatched(&p.top));
    assert!(p.s3.object(&link).is_some(), "the link isn't in the bucket");
    assert!(identities(&p.a.fleet_read(&p.top)).contains(&asked));

    let baseline = requests_of(&p.s3, || {
        reopen_on_cloud(&p.b, "child", &p.top);
    });
    let after = requests_of(&p.s3, || {
        reopen_on_cloud(&p.b, "failed", &p.top);
    });
    assert_eq!(strip(&after, &w), strip(&baseline, &p.child));
}
