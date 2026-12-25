//! `koto session origin`'s `ties` through the CLI: which sessions stand
//! above an anchor, what kind of tie each one is, and since when.
//!
//! The names are the ones the design uses: `lead` starts `manager`,
//! `manager` starts `worker`, and `manager-1`, `manager-2` and `manager-3`
//! are the manager's anchors, each opened by a `/clear` after the one
//! before. Every test runs in a scratch home.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::Path;

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::Value;

// ===== Harness =====

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    for var in [
        "CLAUDE_CODE_SESSION_ID",
        "KOTO_SESSION_BACKEND",
        "KOTO_ANCHOR",
        "KOTO_DISPATCHER_ANCHOR",
        "KOTO_DISPATCHER_PREFIX",
        "KOTO_RETENTION_IDLE_PERIOD",
        "KOTO_WORKFLOWS_DIR",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    cmd
}

/// Run koto in `dir`, which must exit 0, and return what it printed.
fn koto(dir: &Path, args: &[&str]) -> String {
    let out = koto_cmd(dir).args(args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The token of an agent process with id `pid`, started 30 seconds ago.
fn token(pid: u32) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!("host:{pid}:{}", now - 30)
}

/// Open the anchor of conversation `name`, as the start hook does.
fn open(dir: &Path, name: &str, source: &str, process: &str, by: Option<&str>) -> String {
    let harness = format!("--harness-session={name}");
    let source = format!("--source={source}");
    let process = format!("--process={process}");
    let by = by.map(|b| format!("--dispatched-by={b}"));
    let mut args = vec![
        "session",
        "anchor",
        "open",
        harness.as_str(),
        source.as_str(),
        process.as_str(),
    ];
    args.extend(by.as_deref());
    koto(dir, &args)
}

fn correct(dir: &Path, anchor: &str, old: &str, new: &str) {
    koto(
        dir,
        &[
            "session",
            "anchor",
            "correct",
            &format!("--anchor={anchor}"),
            &format!("--old={old}"),
            &format!("--new={new}"),
        ],
    );
}

/// The predecessor the event that created `anchor` records.
fn recorded_predecessor(dir: &Path, anchor: &str) -> Option<String> {
    let log = dir
        .join("sessions")
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"));
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["type"] == "anchor_started")
        .and_then(|v| v["payload"]["predecessor"].as_str().map(str::to_string))
}

/// `lead`, `other` and `manager-1`, then a `/clear` to `manager-2`. Returns
/// the manager's process token.
fn cleared_once(dir: &Path) -> String {
    let manager = token(200);
    open(dir, "lead", "startup", &token(100), None);
    open(dir, "other", "startup", &token(101), None);
    open(dir, "manager-1", "startup", &manager, Some("anchor-lead"));
    open(dir, "manager-2", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-2").as_deref(),
        Some("anchor-manager-1")
    );
    manager
}

// ===== The anchor a `/clear` continues from =====

/// Resuming the first conversation writes to its anchor's log after the
/// second was opened. The next `/clear` still follows the second.
#[test]
fn a_clear_after_a_resume_of_the_first_conversation_follows_the_anchor_opened_last() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    open(dir, "manager-1", "resume", &manager, Some("anchor-lead"));
    open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-3").as_deref(),
        Some("anchor-manager-2")
    );
}

/// The same with a correction of the first anchor's dispatcher.
#[test]
fn a_clear_after_a_correction_of_the_first_anchor_follows_the_anchor_opened_last() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    correct(dir, "anchor-manager-1", "anchor-lead", "anchor-other");
    open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        recorded_predecessor(dir, "anchor-manager-3").as_deref(),
        Some("anchor-manager-2")
    );
}

// ===== The ties of an anchor =====

/// `koto session origin <name>`'s `ties`, which must be there.
fn ties(dir: &Path, name: &str) -> Vec<Value> {
    let v: Value = serde_json::from_str(&koto(dir, &["session", "origin", name])).unwrap();
    v["ties"]
        .as_array()
        .unwrap_or_else(|| panic!("no ties: {v}"))
        .clone()
}

/// Each tie as `kind peer reason replaced`, with `-` for what is absent.
fn shown(ties: &[Value]) -> Vec<String> {
    ties.iter()
        .map(|t| {
            let field = |f: &str| match t.get(f) {
                None => "-".to_string(),
                Some(Value::Null) => "null".to_string(),
                Some(v) => v.as_str().unwrap().replace("anchor-", ""),
            };
            let [kind, peer, reason, replaced] = ["kind", "peer", "reason", "replaced"].map(field);
            format!("{kind} {peer} {reason} {replaced}")
        })
        .collect()
}

/// Every anchor reached from `anchor` by following succession ties alone,
/// nearest first.
fn earlier(dir: &Path, anchor: &str) -> Vec<String> {
    let mut reached: Vec<String> = Vec::new();
    let mut at = 0;
    let mut next = vec![anchor.to_string()];
    while at < next.len() {
        for tie in ties(dir, &next[at]) {
            let peer = tie["peer"].as_str().unwrap_or_default().to_string();
            if tie["kind"] == "succession" && !next.contains(&peer) {
                next.push(peer.clone());
                reached.push(peer);
            }
        }
        at += 1;
    }
    reached
}

/// A two-state workflow's template.
fn template(dir: &Path) -> std::path::PathBuf {
    let template = dir.join("work.md");
    std::fs::write(
        &template,
        "---\nname: work\nversion: \"1.0\"\ninitial_state: work\nstates:\n  work:\n    \
         transitions:\n      - target: done\n  done:\n    terminal: true\n---\n\n## work\n\n\
         Work.\n\n## done\n\nDone.\n",
    )
    .unwrap();
    template
}

/// Start workflow `name` under `anchor`, taking over `continues` when given.
fn start(dir: &Path, name: &str, anchor: &str, continues: Option<&str>) {
    let template = template(dir);
    let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
    if let Some(run) = continues {
        args.extend(["--continues", run, "--supersede"]);
    }
    under(dir, anchor, &args);
}

/// Run koto as the agent session whose anchor is `anchor`.
fn under(dir: &Path, anchor: &str, args: &[&str]) {
    let out = koto_cmd(dir)
        .env("KOTO_ANCHOR", anchor)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Takeover,
    Adoption,
    Correction,
}

const CHANGES: [Change; 3] = [Change::Takeover, Change::Adoption, Change::Correction];

impl Change {
    /// Move `anchor` from under `lead` to under `other`, in this way.
    /// `run-mate` belongs to a worker of `other`, so taking it over does.
    fn make(self, dir: &Path, anchor: &str) {
        match self {
            Change::Takeover => start(dir, "run-mate-2", anchor, Some("run-mate")),
            Change::Adoption => {
                let args = ["session", "link", anchor, "--adopted-by", "anchor-other"];
                koto(dir, &args);
            }
            Change::Correction => correct(dir, anchor, "anchor-lead", "anchor-other"),
        }
    }

    fn shown(self) -> String {
        let kind = match self {
            Change::Takeover => "continues",
            Change::Adoption => "adopted",
            Change::Correction => "correction",
        };
        format!("{kind} other - lead")
    }
}

/// [`cleared_once`], with the runs of the cases below: `run` is held by a
/// worker `manager-1` started, `run-mate` by a worker `other` started.
fn tree(dir: &Path) -> String {
    let manager = token(200);
    open(dir, "lead", "startup", &token(100), None);
    open(dir, "other", "startup", &token(101), Some("anchor-lead"));
    open(dir, "mate", "startup", &token(102), Some("anchor-other"));
    start(dir, "run-mate", "anchor-mate", None);
    open(dir, "manager-1", "startup", &manager, Some("anchor-lead"));
    open(
        dir,
        "worker",
        "startup",
        &token(201),
        Some("anchor-manager-1"),
    );
    start(dir, "run", "anchor-worker", None);
    open(dir, "manager-2", "clear", &manager, Some("anchor-lead"));
    manager
}

/// The second worker, which the manager starts between two `/clear`s.
fn second_worker(dir: &Path) {
    open(
        dir,
        "worker-b",
        "startup",
        &token(202),
        Some("anchor-manager-2"),
    );
    start(dir, "run-b", "anchor-worker-b", None);
}

fn tick(dir: &Path, anchor: &str, run: &str) {
    under(dir, anchor, &["next", run, "--no-cleanup"]);
}

/// One `/clear`, then a change of dispatcher, with the manager ticking the
/// worker's run before or after it. The succession stays as it was.
#[test]
fn after_one_clear_the_succession_stands_whatever_changes_the_dispatcher() {
    for change in CHANGES {
        for tick_first in [true, false] {
            let tmp = TempDir::new().unwrap();
            let dir = tmp.path();
            tree(dir);
            let before = ties(dir, "anchor-manager-2");
            assert_eq!(
                shown(&before),
                ["succession manager-1 clear -", "dispatch lead - -"]
            );
            assert!(before.iter().all(|t| t["since"].is_string()), "{before:?}");

            if tick_first {
                tick(dir, "anchor-manager-2", "run");
            }
            change.make(dir, "anchor-manager-2");
            if !tick_first {
                tick(dir, "anchor-manager-2", "run");
            }

            let after = ties(dir, "anchor-manager-2");
            assert_eq!(after[..2], before[..], "{change:?} {tick_first}");
            assert_eq!(shown(&after[2..]), [change.shown()], "{change:?}");
            assert!(
                after[2]["since"].as_str() > after[1]["since"].as_str(),
                "{after:?}"
            );
            assert_eq!(earlier(dir, "anchor-manager-2"), ["anchor-manager-1"]);
        }
    }
}

/// The manager starts a second worker between two `/clear`s, then takes over
/// that worker's run (or only ticks it) and the first worker's.
#[test]
fn after_two_clears_and_two_takeovers_the_ties_lead_back_through_each_anchor() {
    for takes_over_second in [true, false] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manager = tree(dir);
        second_worker(dir);
        open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
        let mut want = vec!["succession manager-2 clear -", "dispatch lead - -"];
        if takes_over_second {
            start(dir, "run-b-2", "anchor-manager-3", Some("run-b"));
            start(dir, "run-2", "anchor-manager-3", Some("run"));
            want.extend([
                "continues manager-2 - lead",
                "continues manager-1 - manager-2",
            ]);
        } else {
            tick(dir, "anchor-manager-3", "run-b");
            start(dir, "run-2", "anchor-manager-3", Some("run"));
            want.push("continues manager-1 - lead");
        }
        assert_eq!(shown(&ties(dir, "anchor-manager-3")), want);
        assert_eq!(
            earlier(dir, "anchor-manager-3"),
            ["anchor-manager-2", "anchor-manager-1"]
        );
    }
}

/// The manager's dispatcher changes between two `/clear`s, in each of the
/// three ways, and it takes over its first worker's run after the second.
#[test]
fn a_change_between_two_clears_leaves_the_ties_leading_back_through_each_anchor() {
    for change in CHANGES {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manager = tree(dir);
        change.make(dir, "anchor-manager-2");
        open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
        start(dir, "run-2", "anchor-manager-3", Some("run"));
        assert_eq!(
            shown(&ties(dir, "anchor-manager-3")),
            [
                "succession manager-2 clear -",
                "dispatch lead - -",
                "continues manager-1 - lead"
            ],
            "{change:?}"
        );
        assert_eq!(
            earlier(dir, "anchor-manager-3"),
            ["anchor-manager-2", "anchor-manager-1"],
            "{change:?}"
        );
    }
}

/// The dispatcher named at the start stays a dispatch when its link is gone
/// after a change, and a link to the new dispatcher adds no second tie.
#[test]
fn a_change_keeps_the_dispatch_and_lists_the_new_dispatcher_once() {
    for change in CHANGES {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        tree(dir);
        change.make(dir, "anchor-manager-2");
        let before = ties(dir, "anchor-manager-2");
        let changed = change.shown();
        let want = [
            "succession manager-1 clear -",
            "dispatch lead - -",
            changed.as_str(),
        ];
        assert_eq!(shown(&before), want, "{change:?}");

        let args = ["--dispatched-by", "anchor-other"];
        koto(
            dir,
            &[&["session", "link", "anchor-manager-2"][..], &args].concat(),
        );
        remove_link(dir, "anchor-manager-2", "anchor-lead");
        assert_eq!(ties(dir, "anchor-manager-2"), before, "{change:?}");
    }
}

/// A manager ticks a run that a worker of another session holds, and adopts
/// that worker after one `/clear` or two. Each later anchor leads back to
/// the one that ticked the run.
#[test]
fn an_adopter_leads_back_to_its_anchor_that_worked_on_the_run() {
    for clears in [1, 2] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let manager = token(200);
        open(dir, "lead", "startup", &token(100), None);
        open(dir, "worker", "startup", &token(201), Some("anchor-lead"));
        start(dir, "run", "anchor-worker", None);
        open(dir, "manager-1", "startup", &manager, None);
        tick(dir, "anchor-manager-1", "run");
        let mut want = vec!["anchor-manager-1".to_string()];
        for n in 2..clears + 2 {
            open(dir, &format!("manager-{n}"), "clear", &manager, None);
            want.insert(0, format!("anchor-manager-{n}"));
        }
        let last = want.remove(0);
        koto(
            dir,
            &["session", "link", "anchor-worker", "--adopted-by", &last],
        );

        assert_eq!(earlier(dir, &last), want);
        let adopted = format!("adopted {} - lead", last.replace("anchor-", ""));
        for name in ["anchor-worker", "run"] {
            assert_eq!(
                shown(&ties(dir, name)),
                ["dispatch lead - -", adopted.as_str()]
            );
        }
    }
}

/// A run's own session adopts the anchor that holds the run, after one
/// `/clear` or two. The adopter still reads as a later anchor of the session.
#[test]
fn a_session_that_adopts_its_own_earlier_anchor_leads_back_to_it() {
    for clears in [1, 2] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let worker = token(201);
        open(dir, "lead", "startup", &token(100), None);
        open(dir, "worker-1", "startup", &worker, Some("anchor-lead"));
        start(dir, "run", "anchor-worker-1", None);
        let mut want = vec!["anchor-worker-1".to_string()];
        for n in 2..clears + 2 {
            open(
                dir,
                &format!("worker-{n}"),
                "clear",
                &worker,
                Some("anchor-lead"),
            );
            want.insert(0, format!("anchor-worker-{n}"));
        }
        let last = want.remove(0);
        let before = ties(dir, &last);
        koto(
            dir,
            &["session", "link", "anchor-worker-1", "--adopted-by", &last],
        );

        assert_eq!(ties(dir, &last), before);
        assert_eq!(earlier(dir, &last), want);
        let adopted = format!("adopted {} - lead", last.replace("anchor-", ""));
        assert_eq!(
            shown(&ties(dir, "run")),
            ["dispatch lead - -", adopted.as_str()]
        );
        // One more `/clear`: the adoption wrote to the first anchor's log.
        open(dir, "worker-9", "clear", &worker, Some("anchor-lead"));
        want.insert(0, last);
        assert_eq!(earlier(dir, "anchor-worker-9"), want);
    }
}

/// A worker started after a `/clear` has its manager's anchor as its
/// dispatcher, never as an earlier anchor of its own.
#[test]
fn a_worker_started_after_a_clear_has_no_succession() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    tree(dir);
    second_worker(dir);
    let worker = ties(dir, "anchor-worker-b");
    assert_eq!(shown(&worker), ["dispatch manager-2 - -"]);
    // The run it holds is answered through it.
    assert_eq!(ties(dir, "run-b"), worker);
}

/// The earlier anchor named as the dispatcher too: two ties, one peer.
#[test]
fn an_anchor_opened_under_its_own_earlier_anchor_has_that_peer_twice() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "manager-1", "startup", &manager, None);
    open(
        dir,
        "manager-2",
        "clear",
        &manager,
        Some("anchor-manager-1"),
    );
    assert_eq!(
        shown(&ties(dir, "anchor-manager-2")),
        ["succession manager-1 clear -", "dispatch manager-1 - -"]
    );
}

// ===== Nothing above, and not known =====

/// An anchor that had none before it has an empty list. One opened by a
/// `/clear` for which koto settled on no anchor says that it isn't known.
#[test]
fn no_predecessor_and_an_unsettled_one_read_differently() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "first", "startup", &token(300), None);
    open(dir, "cleared", "clear", &token(301), None);
    assert_eq!(ties(dir, "anchor-first"), Vec::<Value>::new());
    assert_eq!(
        shown(&ties(dir, "anchor-cleared")),
        ["unknown null predecessor not recorded -"]
    );
}

/// The change event an anchor's dispatcher never had, beside one koto can't
/// read: the first list has no change and nothing unknown in it.
#[test]
fn a_dispatcher_that_never_changed_and_a_change_not_known_read_differently() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "lead", "startup", &token(100), None);
    open(dir, "worker", "startup", &token(201), Some("anchor-lead"));
    assert_eq!(shown(&ties(dir, "anchor-worker")), ["dispatch lead - -"]);

    append(
        dir,
        "anchor-worker",
        &serde_json::json!({
            "timestamp": "2099-01-01T00:00:00.000Z",
            "type": "dispatcher_corrected",
            "payload": {"old": "anchor-lead", "new": "anchor-lead", "cause": "moved"},
        }),
    );
    assert_eq!(
        shown(&ties(dir, "anchor-worker")),
        [
            "dispatch lead - -",
            "unknown lead dispatcher change not readable -"
        ]
    );

    // One whose payload koto can't parse at all.
    append(
        dir,
        "anchor-worker",
        &serde_json::json!({
            "timestamp": "2099-01-02T00:00:00.000Z",
            "type": "dispatcher_corrected",
            "payload": {"old": 7},
        }),
    );
    assert_eq!(
        shown(&ties(dir, "anchor-worker"))[2..],
        ["unknown null dispatcher change not readable -"]
    );
}

/// A link written by hand is a tie of unknown kind, with the time its body
/// carries, and without one when the body has none koto can read.
#[test]
fn a_link_written_by_hand_is_a_tie_of_unknown_kind() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "worker", "startup", &token(201), None);
    let args = [
        "session",
        "link",
        "anchor-worker",
        "--dispatched-by",
        "anchor-hand",
    ];
    koto(dir, &args);
    let got = ties(dir, "anchor-worker");
    assert_eq!(shown(&got), ["unknown hand link of unknown kind -"]);
    assert!(got[0]["since"].is_string(), "{got:?}");

    let body = dir.join("sessions/anchor-worker/ctx/koto/links/dispatched-by/anchor-hand");
    let mut link: Value = serde_json::from_slice(&std::fs::read(&body).unwrap()).unwrap();
    link["at"] = serde_json::json!("some time ago");
    std::fs::write(&body, link.to_string()).unwrap();
    let got = ties(dir, "anchor-worker");
    assert_eq!(shown(&got), ["unknown hand link of unknown kind -"]);
    assert!(got[0].get("since").is_none(), "{got:?}");
}

/// A workflow session's own link: a dispatch when `koto init` wrote it, of
/// unknown kind when a person did, and an empty list with no link at all.
#[test]
fn a_workflow_sessions_own_links_are_its_ties() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    for (name, extra) in [("plain", None), ("child", Some("coordinator"))] {
        let template = template(dir);
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend(extra.iter().flat_map(|d| ["--dispatched-by", *d]));
        koto(dir, &args);
    }
    assert_eq!(ties(dir, "plain"), Vec::<Value>::new());
    assert_eq!(shown(&ties(dir, "child")), ["dispatch coordinator - -"]);
    koto(
        dir,
        &["session", "link", "plain", "--dispatched-by", "hand"],
    );
    assert_eq!(
        shown(&ties(dir, "plain")),
        ["unknown hand link of unknown kind -"]
    );
}

// ===== A store that already holds a gap =====

/// `anchor`'s log on this machine.
fn log(dir: &Path, anchor: &str) -> std::path::PathBuf {
    dir.join("sessions")
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"))
}

/// The body of `anchor`'s dispatched-by link to `peer`.
fn link_path(dir: &Path, anchor: &str, peer: &str) -> std::path::PathBuf {
    dir.join("sessions")
        .join(anchor)
        .join("ctx/koto/links/dispatched-by")
        .join(peer)
}

/// Take `anchor`'s dispatched-by link to `peer` out of its store, body and
/// manifest entry, and return the body.
fn remove_link(dir: &Path, anchor: &str, peer: &str) -> String {
    let path = link_path(dir, anchor, peer);
    let body = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let manifest = dir.join("sessions").join(anchor).join("ctx/manifest.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    let key = format!("koto/links/dispatched-by/{peer}");
    v["keys"].as_object_mut().unwrap().remove(&key).unwrap();
    std::fs::write(&manifest, v.to_string()).unwrap();
    body
}

/// Append `event` to `session`'s log, with the next sequence number.
fn append(dir: &Path, session: &str, event: &Value) {
    let path = log(dir, session);
    let mut text = std::fs::read_to_string(&path).unwrap();
    let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    let mut event = event.clone();
    event["seq"] = serde_json::json!(last["seq"].as_u64().unwrap() + 1);
    text.push_str(&format!("{event}\n"));
    std::fs::write(&path, text).unwrap();
}

/// Make `anchor`'s creating event name `predecessor`, or none, as a koto
/// that chose by the last write recorded it, and leave the link such a koto
/// writes in place of the one there.
fn record_predecessor(dir: &Path, anchor: &str, was: &str, now: &str) {
    let path = log(dir, anchor);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace(was, now)).unwrap();
    let body = remove_link(dir, anchor, was);
    let peer = format!("--dispatched-by={now}");
    koto(dir, &["session", "link", anchor, &peer]);
    let link = link_path(dir, anchor, now);
    std::fs::write(link, body.replace(was, now)).unwrap();
}

/// Three anchors of the manager, the third recorded as an older koto did
/// after the first was resumed: it names the first and passes over the
/// second.
fn store_with_a_gap(dir: &Path) -> String {
    let manager = cleared_once(dir);
    open(dir, "manager-1", "resume", &manager, Some("anchor-lead"));
    open(dir, "manager-3", "clear", &manager, Some("anchor-lead"));
    record_predecessor(
        dir,
        "anchor-manager-3",
        "anchor-manager-2",
        "anchor-manager-1",
    );
    manager
}

/// The gap is shown on the anchor that has it, and only there, and a
/// `/clear` after it leads back through every anchor.
#[test]
fn an_anchor_an_older_koto_passed_over_is_shown_as_skipped() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = store_with_a_gap(dir);
    let gap = [
        "succession manager-1 clear -",
        "succession manager-2 skipped -",
        "dispatch lead - -",
    ];
    assert_eq!(shown(&ties(dir, "anchor-manager-3")), gap);
    open(dir, "manager-4", "clear", &manager, Some("anchor-lead"));
    assert_eq!(
        shown(&ties(dir, "anchor-manager-4")),
        ["succession manager-3 clear -", "dispatch lead - -"]
    );
    let mut all = earlier(dir, "anchor-manager-4");
    all.sort();
    assert_eq!(
        all,
        ["anchor-manager-1", "anchor-manager-2", "anchor-manager-3"]
    );
    // What came later doesn't change what the third anchor shows.
    correct(dir, "anchor-manager-3", "anchor-lead", "anchor-other");
    assert_eq!(shown(&ties(dir, "anchor-manager-3"))[..3], gap);
}

/// The anchor passed over can't be read, so nothing says whose it is.
#[test]
fn a_log_that_cant_be_read_leaves_the_gap_unknown() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    store_with_a_gap(dir);
    std::fs::write(log(dir, "anchor-manager-2"), [0xff, 0xfe, b'\n']).unwrap();
    assert_eq!(
        shown(&ties(dir, "anchor-manager-3")),
        [
            "succession manager-1 clear -",
            "unknown null skipped anchors not checked -",
            "dispatch lead - -"
        ]
    );
}

/// Two anchors created at the same instant can't be ordered: the `/clear`
/// names neither, and its ties say so and still list both. Each of the two
/// says that it may have had one before it.
#[test]
fn two_anchors_created_together_leave_the_predecessor_unknown() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "twin", "startup", &manager, None);
    for anchor in ["anchor-manager-1", "anchor-twin"] {
        let path = log(dir, anchor);
        let mut lines: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        for line in lines.iter_mut().skip(1) {
            line["timestamp"] = serde_json::json!("2026-01-01T10:00:00.000Z");
        }
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, text).unwrap();
    }
    for anchor in ["anchor-manager-1", "anchor-twin"] {
        assert_eq!(shown(&ties(dir, anchor)), [NOT_CHECKED], "{anchor}");
    }
    open(dir, "manager-2", "clear", &manager, None);
    assert_eq!(recorded_predecessor(dir, "anchor-manager-2"), None);
    let mut got = shown(&ties(dir, "anchor-manager-2"));
    got.sort();
    assert_eq!(
        got,
        [
            "succession manager-1 skipped -",
            "succession twin skipped -",
            "unknown null predecessor not recorded -"
        ]
    );
}

/// An anchor's log that changed since the process started and can't be read
/// may be the one opened last, so the `/clear` names nobody.
#[test]
fn a_clear_beside_a_log_that_cant_be_read_names_no_predecessor() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    std::fs::write(log(dir, "anchor-manager-2"), [0xff, 0xfe, b'\n']).unwrap();
    open(dir, "manager-3", "clear", &manager, None);
    assert_eq!(recorded_predecessor(dir, "anchor-manager-3"), None);
    assert_eq!(
        shown(&ties(dir, "anchor-manager-3")),
        [
            "unknown null predecessor not recorded -",
            "succession manager-1 skipped -",
            "unknown null skipped anchors not checked -"
        ]
    );
}

/// The same when the log already names the process and its last start is
/// still being written: what that line says isn't known yet.
#[test]
fn a_clear_beside_a_start_being_written_names_no_predecessor() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = cleared_once(dir);
    let path = log(dir, "anchor-manager-2");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(
        "{\"seq\":4,\"timestamp\":\"2099-01-01T00:00:00.000Z\",\"type\":\"anchor_started\",\"payl",
    );
    std::fs::write(&path, text).unwrap();
    open(dir, "manager-3", "clear", &manager, None);
    assert_eq!(recorded_predecessor(dir, "anchor-manager-3"), None);
}

/// Resuming a conversation another process opened, inside a process that
/// already had an anchor, puts both in one agent session: the resumed one
/// leads back to the other, and so does what a `/clear` opens after it.
#[test]
fn a_conversation_resumed_in_a_process_leads_back_to_its_earlier_anchor() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "lead", "startup", &token(100), None);
    open(dir, "other", "startup", &token(101), None);
    open(dir, "old", "startup", &token(150), Some("anchor-lead"));
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "old", "resume", &manager, Some("anchor-lead"));
    correct(dir, "anchor-old", "anchor-lead", "anchor-other");
    assert_eq!(
        shown(&ties(dir, "anchor-old")),
        [
            "dispatch lead - -",
            "succession manager-1 skipped -",
            "correction other - lead"
        ]
    );
    assert!(ties(dir, "anchor-manager-1").is_empty());
    open(dir, "manager-2", "clear", &manager, None);
    assert_eq!(
        shown(&ties(dir, "anchor-manager-2")),
        ["succession manager-1 clear -", "succession old skipped -"]
    );
}

/// The times of `anchor`'s starts, in its log's order.
fn start_times(dir: &Path, anchor: &str) -> Vec<Value> {
    std::fs::read_to_string(log(dir, anchor))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["type"] == "anchor_started")
        .map(|v| v["timestamp"].clone())
        .collect()
}

/// A skipped anchor has been above this one since this one joined its
/// process: since the resume that brought it there, or since it was created.
/// Neither is the time the skipped anchor itself was created.
#[test]
fn a_skipped_anchor_is_shown_since_the_other_joined_its_process() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "old", "startup", &token(150), None);
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "old", "resume", &manager, None);
    open(dir, "manager-2", "clear", &manager, None);

    let old = start_times(dir, "anchor-old");
    let manager_1 = start_times(dir, "anchor-manager-1");
    let manager_2 = start_times(dir, "anchor-manager-2");
    assert_eq!((old.len(), manager_1.len(), manager_2.len()), (2, 1, 1));
    assert!(!old.contains(&manager_1[0]) && !old.contains(&manager_2[0]));

    let resumed = ties(dir, "anchor-old");
    assert_eq!(shown(&resumed), ["succession manager-1 skipped -"]);
    assert_eq!(resumed[0]["since"], old[1]);
    let cleared = ties(dir, "anchor-manager-2");
    assert_eq!(shown(&cleared)[1], "succession old skipped -");
    assert_eq!(cleared[1]["since"], manager_2[0]);
}

/// The first anchor of a name was removed and its close session is still
/// there. One opened again under that name at `startup` says that it may
/// have had one before it, which a plain `startup` doesn't.
#[test]
fn an_anchor_opened_again_after_its_first_was_removed_isnt_complete() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let closed = [
        "session",
        "anchor",
        "close",
        "--key=talk-key",
        "--harness-session=talk",
    ];
    koto(
        dir,
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=talk",
            "--source=startup",
            &format!("--process={}", token(200)),
            "--observed-key=talk-key",
        ],
    );
    assert!(ties(dir, "anchor-talk").is_empty());
    koto(dir, &closed);
    std::fs::remove_dir_all(dir.join("sessions/anchor-talk")).unwrap();

    open(dir, "talk", "startup", &token(201), None);
    assert_eq!(
        shown(&ties(dir, "anchor-talk")),
        ["unknown null predecessor not recorded -"]
    );
}

/// A conversation resumed by a process of its own has nothing before it.
#[test]
fn a_conversation_resumed_in_a_new_process_gains_no_tie() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "manager-1", "startup", &token(200), None);
    let resumed = token(201);
    open(dir, "manager-1", "resume", &resumed, None);
    open(dir, "manager-1", "compact", &resumed, None);
    assert!(ties(dir, "anchor-manager-1").is_empty());
}

/// `--source startup` says the process just began. Another anchor it opened
/// before says otherwise, and is shown.
#[test]
fn an_earlier_anchor_of_the_process_is_shown_whatever_the_source_says() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "manager-1", "startup", &manager, None);
    open(
        dir,
        "manager-2",
        "startup",
        &manager,
        Some("anchor-manager-1"),
    );
    assert_eq!(
        shown(&ties(dir, "anchor-manager-2")),
        ["succession manager-1 skipped -", "dispatch manager-1 - -"]
    );
}

/// A resume under a new id is linked to the anchor of the conversation that
/// was written to last. One opened after that anchor is still shown.
#[test]
fn a_resume_under_a_new_id_shows_the_anchor_it_passed_over() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let resume = |name: &str, source: &str, pid: u32| {
        koto(
            dir,
            &[
                "session",
                "anchor",
                "open",
                &format!("--harness-session={name}"),
                &format!("--source={source}"),
                &format!("--process={}", token(pid)),
                "--transcript-path=/scratch/talk.jsonl",
                "--observed-key=talk-key",
            ],
        );
    };
    resume("talk", "startup", 200);
    koto(
        dir,
        &[
            "session",
            "anchor",
            "close",
            "--key=talk-key",
            "--harness-session=talk",
        ],
    );
    resume("talk", "resume", 201);
    append(
        dir,
        "anchor-talk",
        &serde_json::json!({
            "type": "context_added",
            "payload": {"key": "note", "hash": "x", "size": 1},
        }),
    );
    resume("talk-again", "resume", 202);
    assert_eq!(
        shown(&ties(dir, "anchor-talk-again")),
        ["succession talk resume -", "succession talk-s2 skipped -"]
    );
}

// ===== What the list needs before it reads as complete =====

/// Open an anchor with no process, as a program that isn't the start hook
/// does, or a hook that couldn't work it out.
fn open_without_process(dir: &Path, name: &str, source: &str) {
    let harness = format!("--harness-session={name}");
    let source = format!("--source={source}");
    koto(dir, &["session", "anchor", "open", &harness, &source]);
}

const NOT_CHECKED: &str = "unknown null skipped anchors not checked -";

/// With no process there is nothing to look for the session's earlier
/// anchors by, whichever start left it out.
#[test]
fn a_start_with_no_process_says_that_skipped_anchors_werent_checked() {
    // Created without one.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "manager-1", "startup", &token(200), None);
    open_without_process(dir, "manager-2", "startup");
    assert_eq!(shown(&ties(dir, "anchor-manager-2")), [NOT_CHECKED]);

    // Resumed without one.
    open(dir, "worker", "startup", &token(201), None);
    assert!(ties(dir, "anchor-worker").is_empty());
    open_without_process(dir, "worker", "resume");
    assert_eq!(shown(&ties(dir, "anchor-worker")), [NOT_CHECKED]);
}

/// Two starts that name no process aren't known to be in the same one.
#[test]
fn a_resume_with_no_process_isnt_taken_for_the_start_that_had_none() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open_without_process(dir, "manager-1", "startup");
    open_without_process(dir, "manager-1", "resume");
    assert_eq!(shown(&ties(dir, "anchor-manager-1")), [NOT_CHECKED]);
}

/// A program that opens a running session's anchor again adds nothing to its
/// list, whether that is complete or not. One in a process the anchor hasn't
/// named is a start like any other.
#[test]
fn a_program_opening_the_anchor_again_leaves_its_list_as_it_was() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    // Made once: a token carries the time it was made.
    let lead = token(100);
    open(dir, "lead", "startup", &lead, None);
    open(dir, "worker", "startup", &token(201), Some("anchor-lead"));
    let complete = ties(dir, "anchor-worker");
    assert_eq!(shown(&complete), ["dispatch lead - -"]);
    open_without_process(dir, "worker", "other");
    assert_eq!(ties(dir, "anchor-worker"), complete);

    open(dir, "cleared", "clear", &token(202), None);
    let unknown = ties(dir, "anchor-cleared");
    assert_eq!(shown(&unknown), ["unknown null predecessor not recorded -"]);
    open_without_process(dir, "cleared", "other");
    assert_eq!(ties(dir, "anchor-cleared"), unknown);

    open(dir, "worker", "other", &lead, None);
    assert_eq!(
        shown(&ties(dir, "anchor-worker")),
        ["dispatch lead - -", "succession lead skipped -"]
    );
}

/// An anchor opened with the source `other` and no process says both that no
/// anchor before it was recorded and that none was looked for.
#[test]
fn an_anchor_a_program_opened_doesnt_read_as_having_none_before_it() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open_without_process(dir, "tool", "other");
    assert_eq!(
        shown(&ties(dir, "anchor-tool")),
        ["unknown null predecessor not recorded -", NOT_CHECKED]
    );
}

/// `koto session origin <name>`'s ties and its stderr.
fn ties_and_stderr(dir: &Path, name: &str) -> (Vec<String>, String) {
    let out = koto_cmd(dir)
        .args(["session", "origin", name])
        .output()
        .unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    (shown(v["ties"].as_array().unwrap()), stderr)
}

/// A damaged log may be that of an earlier anchor, so not even an anchor
/// created at `startup` reads as complete beside one, and stderr names it.
#[test]
fn a_damaged_log_is_named_and_leaves_no_list_complete() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "manager-2", "startup", &manager, None);
    open(dir, "worker", "startup", &token(201), None);
    let path = log(dir, "anchor-manager-1");
    let whole = std::fs::read_to_string(&path).unwrap();
    let (header, events) = whole.split_once('\n').unwrap();
    let skipped = "succession manager-1 skipped -";
    assert_eq!(shown(&ties(dir, "anchor-manager-2")), [skipped]);

    let damaged = [
        ("not UTF-8", vec![0xff, 0xfe, b'\n']),
        ("empty", Vec::new()),
        ("not a log", b"not a log\n".to_vec()),
        ("no events", format!("{header}\n").into_bytes()),
        ("no header", events.as_bytes().to_vec()),
        (
            "a broken start",
            whole
                .replace("\"payload\":{\"source\"", "\"payload\":{source\"")
                .into_bytes(),
        ),
        (
            "a line cut short",
            format!("{header}\n{{\"seq\":1,\"ti\n{events}").into_bytes(),
        ),
    ];
    for (what, bytes) in damaged {
        assert_ne!(bytes, whole.as_bytes(), "{what}");
        std::fs::write(&path, bytes).unwrap();
        for anchor in ["anchor-manager-2", "anchor-worker"] {
            let (got, stderr) = ties_and_stderr(dir, anchor);
            assert!(got.iter().any(|t| t == NOT_CHECKED), "{what}: {got:?}");
            let named: Vec<&str> = stderr
                .lines()
                .filter(|l| l.contains("anchor-manager-1"))
                .collect();
            assert_eq!(named.len(), 1, "{what}: {stderr}");
        }
    }
}

/// A folder whose name koto gives no session, such as a copy a person made of
/// an anchor's, is no anchor, so it leaves the lists beside it complete. A
/// damaged log under a session's name still counts beside it.
#[test]
fn a_folder_that_isnt_named_like_a_session_is_passed_over() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "manager", "startup", &token(200), None);
    let anchor = log(dir, "anchor-manager");
    let copy = anchor
        .parent()
        .unwrap()
        .with_file_name("anchor-manager (copy)");
    std::fs::create_dir(&copy).unwrap();
    std::fs::copy(&anchor, copy.join(anchor.file_name().unwrap())).unwrap();
    assert_eq!(
        ties_and_stderr(dir, "anchor-manager"),
        (Vec::new(), String::new())
    );

    open(dir, "worker", "startup", &token(201), None);
    std::fs::write(log(dir, "anchor-worker"), "not a log\n").unwrap();
    let (got, stderr) = ties_and_stderr(dir, "anchor-manager");
    assert_eq!(got, [NOT_CHECKED]);
    assert!(stderr.contains("anchor-worker"), "{stderr}");
    assert!(!stderr.contains("(copy)"), "{stderr}");
}

/// A last line with no newline yet is an append in progress, which koto's
/// own reader passes over too.
#[test]
fn a_log_being_written_isnt_damaged() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "manager-2", "clear", &manager, None);
    open(dir, "worker", "startup", &token(201), None);
    let path = log(dir, "anchor-manager-1");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(
        "{\"seq\":4,\"timestamp\":\"2099-01-01T00:00:00.000Z\",\"type\":\"anchor_started\",\"payl",
    );
    std::fs::write(&path, text).unwrap();
    let want = ["succession manager-1 clear -".to_string()];
    let none = String::new();
    assert_eq!(
        ties_and_stderr(dir, "anchor-manager-2"),
        (want.to_vec(), none.clone())
    );
    assert_eq!(ties_and_stderr(dir, "anchor-worker"), (Vec::new(), none));
}

/// A resume the log doesn't hold, then a compaction in that process: the
/// compaction is the first event to name it, and the anchors the process had
/// before are shown.
#[test]
fn a_process_first_seen_at_a_compaction_is_one_the_anchor_joined() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let manager = token(200);
    open(dir, "old", "startup", &token(150), None);
    open(dir, "manager-1", "startup", &manager, None);
    open(dir, "old", "compact", &manager, None);
    assert_eq!(
        shown(&ties(dir, "anchor-old")),
        ["succession manager-1 skipped -"]
    );
}

/// A change on an anchor that had no dispatcher replaced none, which is
/// `null` and not a field left out.
#[test]
fn a_change_from_no_dispatcher_says_that_it_replaced_none() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "other", "startup", &token(101), None);
    open(dir, "worker", "startup", &token(201), None);
    koto(
        dir,
        &[
            "session",
            "link",
            "anchor-worker",
            "--adopted-by",
            "anchor-other",
        ],
    );
    assert_eq!(shown(&ties(dir, "anchor-worker")), ["adopted other - null"]);
}

/// The link a request's leg gives the session that answers it is a dispatch
/// by the requester.
#[test]
fn a_session_that_answers_a_leg_was_dispatched_by_the_requester() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let request = r#"{"legs":[{"name":"scope","role":"scope","template":"work.md","inputs":{}}]}"#;
    let created: Value = serde_json::from_str(&koto(
        dir,
        &[
            "request",
            "create",
            "--with-data",
            request,
            "--requested-by",
            "asker",
            "--coordinator-of-record",
            "asker",
        ],
    ))
    .unwrap();
    let leg = format!("{}:scope", created["request_id"].as_str().unwrap());
    let template = template(dir);
    let template = template.to_str().unwrap();
    koto(
        dir,
        &["init", "answer", "--template", template, "--koto-leg", &leg],
    );
    let link = std::fs::read_to_string(link_path(dir, "answer", "asker")).unwrap();
    assert!(link.contains("\"via\":\"leg\""), "{link}");
    assert_eq!(shown(&ties(dir, "answer")), ["dispatch asker - -"]);
}

/// An anchor that doesn't say which machine it was created on may have been
/// created on any, where this one's logs show nothing.
#[test]
fn an_anchor_of_no_known_machine_isnt_complete() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    open(dir, "manager-1", "startup", &token(200), None);
    assert!(ties(dir, "anchor-manager-1").is_empty());
    let path = log(dir, "anchor-manager-1");
    let mut lines: Vec<Value> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let machine = lines[1]["payload"]
        .as_object_mut()
        .unwrap()
        .remove("machine");
    assert!(machine.is_some(), "{}", lines[1]);
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, text).unwrap();
    assert_eq!(shown(&ties(dir, "anchor-manager-1")), [NOT_CHECKED]);
}

// ===== From a second machine =====

/// The two homes share a bucket and a workspace prefix; the second holds no
/// copy of the anchors.
mod second_machine {
    use super::{shown, token, Value};
    use crate::fake_s3::FakeS3;
    use crate::fleet_home::{Home, Out, BUCKET};

    fn open(home: &Home, name: &str, source: &str, by: Option<&str>) {
        open_in(home, name, source, &process(), by);
    }

    fn open_in(home: &Home, name: &str, source: &str, process: &str, by: Option<&str>) {
        let harness = format!("--harness-session={name}");
        let source = format!("--source={source}");
        let process = format!("--process={process}");
        let by = by.map(|b| format!("--dispatched-by={b}"));
        let mut args = vec!["session", "anchor", "open", &harness, &source, &process];
        args.extend(by.as_deref());
        let out = home.run(&args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    /// One token for the whole test: it carries the time it was made.
    fn process() -> String {
        static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TOKEN.get_or_init(|| token(200)).clone()
    }

    /// Two homes, the second working in the first one's workspace.
    fn homes(s3: &FakeS3) -> (Home, Home) {
        let a = Home::new(s3, "machine-a");
        let mut b = Home::new(s3, "machine-b");
        b.ws = a.ws.clone();
        (a, b)
    }

    fn ties(home: &Home, name: &str) -> Vec<Value> {
        home.ok(&["session", "origin", name])["ties"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn origin(home: &Home, name: &str) -> Out {
        home.run(&["session", "origin", name])
    }

    #[test]
    fn it_reads_the_same_ties_through_the_bucket() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", Some("anchor-lead"));
        open(&a, "manager-2", "clear", Some("anchor-lead"));
        let here = ties(&a, "anchor-manager-2");
        assert_eq!(
            shown(&here),
            ["succession manager-1 clear -", "dispatch lead - -"]
        );
        assert!(!b.home.join(".koto/sessions/anchor-manager-2").exists());
        // The same two, and that it couldn't look for others.
        let mut there = ties(&b, "anchor-manager-2");
        assert_eq!(
            shown(&there)[1],
            "unknown null skipped anchors not checked -"
        );
        there.remove(1);
        assert_eq!(there, here);
        assert_eq!(ties(&b, "anchor-manager-1"), ties(&a, "anchor-manager-1"));
    }

    /// The conversation resumed before the `/clear` is shown where it
    /// happened. Its log isn't on the second machine, which says that one
    /// may be missing.
    #[test]
    fn it_says_that_skipped_anchors_werent_checked() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open_in(&a, "old", "startup", &token(150), None);
        open(&a, "manager-1", "startup", None);
        open(&a, "old", "resume", None);
        open(&a, "manager-2", "clear", None);
        assert_eq!(
            shown(&ties(&a, "anchor-manager-2")),
            ["succession manager-1 clear -", "succession old skipped -"]
        );
        for (anchor, first) in [
            ("anchor-manager-2", Some("succession manager-1 clear -")),
            ("anchor-old", None),
        ] {
            let mut want: Vec<&str> = first.into_iter().collect();
            want.push("unknown null skipped anchors not checked -");
            assert_eq!(shown(&ties(&b, anchor)), want, "{anchor}");
        }
    }

    /// An anchor opened by hand under its own earlier one, whose log the
    /// second machine reads because the anchor names it.
    #[test]
    fn it_recognises_a_dispatcher_of_the_same_process() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", None);
        open(&a, "manager-2", "startup", Some("anchor-manager-1"));
        assert_eq!(
            shown(&ties(&b, "anchor-manager-2")),
            ["succession manager-1 skipped -", "dispatch manager-1 - -"]
        );
        assert_eq!(ties(&b, "anchor-manager-2"), ties(&a, "anchor-manager-2"));
    }

    const NOT_CHECKED: &str = "unknown null skipped anchors not checked -";

    /// As [`it_recognises_a_dispatcher_of_the_same_process`], when the
    /// earlier anchor became the dispatcher later.
    #[test]
    fn it_recognises_a_later_dispatcher_of_the_same_process() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open_in(&a, "lead", "startup", &token(100), None);
        open(&a, "manager-1", "startup", None);
        open(&a, "manager-2", "startup", Some("anchor-lead"));
        let corrected = a.run(&[
            "session",
            "anchor",
            "correct",
            "--anchor=anchor-manager-2",
            "--old=anchor-lead",
            "--new=anchor-manager-1",
        ]);
        assert_eq!(corrected.code, Some(0), "{}", corrected.stderr);
        assert_eq!(
            shown(&ties(&b, "anchor-manager-2")),
            [
                "succession manager-1 skipped -",
                "dispatch lead - -",
                "correction manager-1 - lead"
            ]
        );
    }

    /// The log of the dispatcher an anchor names can't be read there, so it
    /// may be the anchor's own earlier one. One that isn't in the store any
    /// more was removed, and leaves an ordinary worker's list as it was.
    #[test]
    fn it_tells_a_dispatcher_it_cant_read_from_one_that_is_gone() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", None);
        open_in(
            &a,
            "worker",
            "startup",
            &token(201),
            Some("anchor-manager-1"),
        );
        open_in(&a, "stray", "startup", &token(202), Some("anchor-gone"));
        assert_eq!(
            shown(&ties(&b, "anchor-worker")),
            ["dispatch manager-1 - -"]
        );
        assert_eq!(shown(&ties(&b, "anchor-stray")), ["dispatch gone - -"]);

        let key = s3
            .keys()
            .into_iter()
            .find(|k| k.ends_with("/koto-anchor-manager-1.state.jsonl"))
            .unwrap();
        s3.put(&key, b"not a log\n");
        let mut c = Home::new(&s3, "machine-c");
        c.ws = a.ws.clone();
        let out = origin(&c, "anchor-worker");
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        assert_eq!(
            shown(out.json()["ties"].as_array().unwrap()),
            [NOT_CHECKED, "dispatch manager-1 - -"]
        );
        assert!(out.stderr.contains("anchor-manager-1"), "{}", out.stderr);
    }

    /// A program that opens the anchor again leaves its list complete there
    /// too.
    #[test]
    fn it_reads_a_complete_list_after_a_program_opened_the_anchor_again() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "worker", "startup", Some("anchor-lead"));
        let again = a.run(&[
            "session",
            "anchor",
            "open",
            "--harness-session=worker",
            "--source=other",
        ]);
        assert_eq!(again.code, Some(0), "{}", again.stderr);
        for home in [&a, &b] {
            assert_eq!(shown(&ties(home, "anchor-worker")), ["dispatch lead - -"]);
        }
    }

    /// A conversation resumed under a new id on a machine that never held
    /// its anchor: koto finds none to continue from and says so, there and on
    /// the first machine.
    #[test]
    fn a_resume_of_a_conversation_it_never_held_isnt_complete() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "talk", "startup", None);
        let process = format!("--process={}", token(300));
        let out = b.run(&[
            "session",
            "anchor",
            "open",
            "--harness-session=talk-again",
            "--source=resume",
            &process,
            "--transcript-path=/scratch/talk.jsonl",
        ]);
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        let not_recorded = "unknown null predecessor not recorded -";
        assert_eq!(shown(&ties(&b, "anchor-talk-again")), [not_recorded]);
        assert_eq!(
            shown(&ties(&a, "anchor-talk-again")),
            [not_recorded, NOT_CHECKED]
        );
    }

    /// An anchor whose log can't be read is a failed command, never an
    /// anchor with nothing above it.
    #[test]
    fn an_anchor_it_cant_read_is_an_error() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", None);
        let key = s3
            .keys()
            .into_iter()
            .find(|k| k.ends_with("/koto-anchor-manager-1.state.jsonl"))
            .unwrap();
        s3.put(&key, b"not a log\n");
        let out = origin(&b, "anchor-manager-1");
        assert_eq!(out.code, Some(3), "{}\n{}", out.stdout, out.stderr);
        assert!(!out.stdout.contains("ties"), "{}", out.stdout);
    }

    // ===== When the bucket's answers fail =====

    const NOT_READ: &str = "unknown null bucket not read -";

    /// Start workflow `name` on `home`, under `anchor` when given.
    fn init(home: &Home, name: &str, anchor: Option<&str>, extra: &[&str]) {
        let template = super::template(&home.ws);
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend(extra);
        let env: Vec<(&str, &str)> = anchor.iter().map(|a| ("KOTO_ANCHOR", *a)).collect();
        let out = home.run_env(&env, &args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    /// The one object whose key ends with `end`.
    fn key(s3: &FakeS3, end: &str) -> String {
        let keys = s3.keys();
        let mut found = keys.iter().filter(|k| k.ends_with(end));
        let key = found.next().unwrap_or_else(|| panic!("{end}: {keys:?}"));
        assert_eq!(found.next(), None, "{end}");
        key.clone()
    }

    fn manifest(s3: &FakeS3, session: &str) -> String {
        key(s3, &format!("/{session}/ctx/manifest.json"))
    }

    /// The bucket shows the manifest that lists a session's links, and the
    /// read of it breaks off: a failed command, never a list without them.
    #[test]
    fn a_list_of_links_that_breaks_off_is_an_error() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", None);
        let linked = a.run(&[
            "session",
            "link",
            "anchor-manager-1",
            "--dispatched-by",
            "hand",
        ]);
        assert_eq!(linked.code, Some(0), "{}", linked.stderr);
        init(&a, "child", None, &["--dispatched-by", "coordinator"]);
        init(&a, "held", Some("anchor-manager-1"), &[]);

        let by_hand = "unknown hand link of unknown kind -";
        // The session asked about, the one whose manifest is cut, and the
        // ties the bucket holds.
        for (asked, cut, whole) in [
            ("child", "child", "dispatch coordinator - -"),
            ("held", "held", by_hand),
            ("held", "anchor-manager-1", by_hand),
            ("anchor-manager-1", "anchor-manager-1", by_hand),
        ] {
            // A machine that never read them.
            let mut fresh = Home::new(&s3, "machine-fresh");
            fresh.ws = b.ws.clone();
            s3.cut_body(&manifest(&s3, cut), 0, 10);
            let out = origin(&fresh, asked);
            let said = format!("{asked}, {cut} cut: {}\n{}", out.stdout, out.stderr);
            assert_eq!(out.code, Some(3), "{said}");
            assert!(!out.stdout.contains("ties"), "{said}");
            assert!(out.stdout.contains("run the command again"), "{said}");

            s3.clear_faults();
            assert_eq!(shown(&ties(&fresh, asked)), [whole], "{asked}");
        }
    }

    /// A log cut where a line ends reads as a whole, shorter one. It's a
    /// failed command, not a list without the change the last line holds.
    #[test]
    fn a_log_that_breaks_off_is_an_error() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "other", "startup", None);
        open(&a, "manager-1", "startup", Some("anchor-lead"));
        let corrected = a.run(&[
            "session",
            "anchor",
            "correct",
            "--anchor=anchor-manager-1",
            "--old=anchor-lead",
            "--new=anchor-other",
        ]);
        assert_eq!(corrected.code, Some(0), "{}", corrected.stderr);
        let log = key(&s3, "/koto-anchor-manager-1.state.jsonl");
        let text = String::from_utf8(s3.object(&log).unwrap()).unwrap();
        let last = text.lines().last().unwrap();
        assert!(last.contains("dispatcher_corrected"), "{last}");
        s3.cut_body(&log, 0, text.len() - last.len() - 1);
        let out = origin(&b, "anchor-manager-1");
        assert_eq!(out.code, Some(3), "{}\n{}", out.stdout, out.stderr);
        assert!(!out.stdout.contains("ties"), "{}", out.stdout);
    }

    /// With no answer from the bucket the ties are those of this machine's
    /// copy, and say so, also where that copy shows none.
    #[test]
    fn a_bucket_that_doesnt_answer_leaves_the_list_unknown() {
        let s3 = FakeS3::start(BUCKET);
        let (a, _) = homes(&s3);
        open(&a, "manager-1", "startup", Some("anchor-lead"));
        init(&a, "plain", None, &[]);
        init(&a, "child", None, &["--dispatched-by", "coordinator"]);
        init(&a, "held", Some("anchor-manager-1"), &[]);
        s3.fail_all(503);
        for (name, known) in [
            ("plain", None),
            ("child", Some("dispatch coordinator - -")),
            ("held", Some("dispatch lead - -")),
            ("anchor-manager-1", Some("dispatch lead - -")),
        ] {
            // No listing another command made a moment ago stands in.
            let out = a.run_env(
                &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")],
                &["session", "origin", name],
            );
            assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
            let mut want: Vec<&str> = known.into_iter().collect();
            want.push(NOT_READ);
            let got = out.json();
            assert_eq!(shown(got["ties"].as_array().unwrap()), want, "{name}");
            let state = if known.is_some() {
                "dispatched"
            } else {
                "none"
            };
            assert_eq!(got["origin"]["state"], state, "{name}");
        }
    }

    /// One of the two sessions read is enough to leave the list unknown: the
    /// run asked about, or the anchor that holds it.
    #[test]
    fn a_bucket_that_answers_for_one_of_two_leaves_the_list_unknown() {
        let s3 = FakeS3::start(BUCKET);
        let (a, _) = homes(&s3);
        open(&a, "manager-1", "startup", Some("anchor-lead"));
        init(&a, "held", Some("anchor-manager-1"), &[]);
        let known = "dispatch lead - -";
        for (failing, want) in [
            (None, vec![known]),
            (Some("held"), vec![known, NOT_READ]),
            (Some("anchor-manager-1"), vec![known, NOT_READ]),
        ] {
            if let Some(session) = failing {
                let manifest = manifest(&s3, session);
                let listed = manifest.strip_suffix("ctx/manifest.json").unwrap();
                s3.fail("LIST", listed, 503);
            }
            // No listing another command made a moment ago stands in.
            let out = a.run_env(
                &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")],
                &["session", "origin", "held"],
            );
            assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
            let got = out.json();
            let got = shown(got["ties"].as_array().unwrap());
            assert_eq!(got, want, "{failing:?} fails");
            s3.clear_faults();
        }
    }

    /// A session that records no workspace and that the bucket doesn't hold,
    /// read from another directory: koto can't tell where to ask, so an
    /// answer about the directory's own workspace doesn't count.
    #[test]
    fn a_session_of_no_known_workspace_leaves_the_list_unknown() {
        let s3 = FakeS3::start(BUCKET);
        let (mut a, b) = homes(&s3);
        init(&a, "child", None, &["--dispatched-by", "coordinator"]);
        let log = a
            .home
            .join(".koto/sessions/child")
            .join("koto-child.state.jsonl");
        let text = std::fs::read_to_string(&log).unwrap();
        let (header, events) = text.split_once('\n').unwrap();
        let mut header: Value = serde_json::from_str(header).unwrap();
        let origin = header.as_object_mut().unwrap().remove("origin");
        assert!(origin.is_some(), "{header}");
        std::fs::write(&log, format!("{header}\n{events}")).unwrap();
        for key in s3.keys().iter().filter(|k| k.contains("/child/")) {
            s3.remove(key);
        }
        a.ws = b._root.path().join("ws-elsewhere");
        std::fs::create_dir_all(&a.ws).unwrap();
        let out = a.run_env(
            &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")],
            &["session", "origin", "child"],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        assert_eq!(
            shown(out.json()["ties"].as_array().unwrap()),
            ["dispatch coordinator - -", NOT_READ]
        );
    }

    /// `--offline` is for verbs that write, so it gives no list at all.
    #[test]
    fn offline_is_refused_rather_than_answered_with_an_empty_list() {
        let s3 = FakeS3::start(BUCKET);
        let (a, _) = homes(&s3);
        init(&a, "plain", None, &[]);
        let out = a.run(&["--offline", "session", "origin", "plain"]);
        assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["code"], "invalid_usage");
        assert!(!out.stdout.contains("ties"), "{}", out.stdout);
    }

    /// A bucket that answers and shows no link leaves the list empty. Asking
    /// whether it answered adds no request: these are the numbers from before
    /// the command asked.
    #[test]
    fn a_bucket_that_answers_gets_no_further_request() {
        let s3 = FakeS3::start(BUCKET);
        let (a, b) = homes(&s3);
        open(&a, "manager-1", "startup", Some("anchor-lead"));
        init(&a, "plain", None, &[]);
        init(&a, "child", None, &["--dispatched-by", "coordinator"]);
        init(&a, "held", Some("anchor-manager-1"), &[]);
        for (name, want, count) in [
            ("plain", None, 3),
            ("child", Some("dispatch coordinator - -"), 6),
            ("anchor-manager-1", Some("dispatch lead - -"), 6),
            ("held", Some("dispatch lead - -"), 10),
        ] {
            // A machine that never read them.
            let mut fresh = Home::new(&s3, "machine-fresh");
            fresh.ws = b.ws.clone();
            s3.clear_requests();
            let got = ties(&fresh, name);
            assert_eq!(shown(&got), Vec::from_iter(want), "{name}");
            let asked = s3.requests();
            assert_eq!(asked.len(), count, "{name}: {asked:#?}");
        }
    }
}
