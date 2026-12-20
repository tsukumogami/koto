//! An anchor whose opening was cut off before its dispatched-by link: the
//! next open writes the link (koto#1111).
//!
//! A creating open writes the event that names the dispatcher, then the
//! link. Each test here that needs an anchor with only the first gets it by
//! killing a real open between the two, with no store file edited: the open
//! is made to wait at its link write, on a lock the test holds under the
//! local backend and on a held reply under the cloud one, and is killed
//! there. Homes and stores are scratch ones, and the bucket is the
//! in-process endpoint in `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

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
        let anchor = format!("anchor-{harness}");
        let ctx = self.dir(&anchor).join("ctx");
        std::fs::create_dir_all(&ctx).unwrap();
        let lock = std::fs::File::create(ctx.join("manifest.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let open = self.spawn_open(harness, "anchor-C");
        let log = self.dir(&anchor).join(format!("koto-{anchor}.state.jsonl"));
        wait_for("the open never created its anchor", || {
            std::fs::read_to_string(&log).is_ok_and(|l| l.contains("anchor_started"))
        });
        kill(open);
        self.assert_lost(&anchor);
        anchor
    }

    fn assert_lost(&self, anchor: &str) {
        assert_eq!(
            self.origin(anchor),
            json!({"state": "unrecorded", "named": "anchor-C", "reason": "link not found"})
        );
        assert!(self.events(anchor, "origin_unrecorded").is_empty());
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
/// creating event names, not the one this open's environment names, and the
/// anchor's open question shows up in that dispatcher's list and gate.
#[test]
fn the_next_open_writes_the_link_a_killed_open_left_out() {
    let l = Local::new();
    let w = l.cut("w");
    l.ask(&w, "ship-it");
    assert_eq!(l.owner_list("anchor-C"), (vec![], true));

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
    let l = Local::new();
    let ctx = l.dir("anchor-w").join("ctx");
    std::fs::create_dir_all(&ctx).unwrap();
    // Reading a FIFO waits for a writer, so the open stops where it reads
    // the manifest to add the link's entry.
    let manifest = ctx.join("manifest.json");
    let path = std::ffi::CString::new(manifest.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let open = l.spawn_open("w", "anchor-C");
    let link = l.link("anchor-w", "anchor-C");
    wait_for("the open never wrote its link's file", || {
        std::fs::read(&link).is_ok_and(|b| serde_json::from_slice::<Value>(&b).is_ok())
    });
    kill(open);
    std::fs::remove_file(&manifest).unwrap();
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
