//! Settling a child's item from the copy its parent holds, when the parent
//! was moved aside by `--replace-terminal` or the child is on another
//! machine (issues 1094, 1095 and 1096).
//!
//! Every test runs the real binary in throwaway homes: on the local
//! backend, and on the cloud backend against the stand-in bucket of
//! `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use fake_s3::FakeS3;
use fleet_home::{workspace_prefix, Home, Out, BUCKET, TEMPLATE};
use serde_json::Value;

/// What a refusal says when the bucket could not be read.
const UNREAD: &str = "--owner-ended doesn't help with that; nothing was written";

/// One koto home on one backend.
struct Host {
    home: Home,
    cloud: bool,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str, cloud: bool) -> Self {
        Host {
            home: Home::new(s3, machine),
            cloud,
        }
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut all = env.to_vec();
        if !self.cloud {
            all.push(("KOTO_SESSION_BACKEND", "local"));
        }
        self.home.run_env(&all, args)
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_ok(&out, &format!("cloud={} {args:?}", self.cloud));
        out
    }

    fn init_env(&self, env: &[(&str, &str)], name: &str, extra: &[&str]) {
        let template = self.home.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        assert_ok(&self.run_env(env, &args), &format!("{args:?}"));
    }

    fn init(&self, name: &str, extra: &[&str]) {
        self.init_env(&[], name, extra);
    }

    /// `name`, a child of `parent` in `parent_home`'s workspace: under an
    /// anchor `parent` dispatched, or with no anchor at all.
    fn child(&self, name: &str, parent: &str, parent_home: &Host, anchored: bool) {
        if !anchored {
            self.init(name, &["--dispatched-by", parent]);
            return;
        }
        let harness = format!("--harness-session=h-{}", name.replace('.', "-"));
        let prefix = workspace_prefix(&parent_home.home.ws);
        let out = self.run_env(
            &[
                ("KOTO_DISPATCHER_ANCHOR", parent),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ],
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        assert_ok(&out, "anchor open");
        let anchor = out
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", out.stdout));
        self.init_env(&[("KOTO_ANCHOR", anchor)], name, &[]);
    }

    /// Raise a question to whoever is responsible for `session`; its
    /// identity.
    fn raise(&self, session: &str, question: &str) -> String {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let out = self.ok(&[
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
            "--by",
            "session",
        ]);
        identity_of(&out.json())
    }

    /// Raise an action need to the owner; its identity.
    fn raise_need(&self, session: &str) -> String {
        let need = serde_json::json!({
            "need_kind": "action",
            "context": "The release is cut from main tonight.",
            "problem": "The new default changes every user's cache path.",
            "options": [
                {"label": "yes", "meaning": "done", "reason": "The note covers it."},
                {"label": "no", "meaning": "declined", "reason": "Users lose their caches."}
            ]
        });
        let file = self.home.ws.join("need.json");
        std::fs::write(&file, serde_json::to_vec(&need).unwrap()).unwrap();
        let out = self.ok(&[
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Ship the new cache default?",
            "--subject",
            "text=cache default",
            "--subject",
            "recipient=person:owner",
            "--need-file",
            file.to_str().unwrap(),
            "--by",
            "session",
        ]);
        identity_of(&out.json())
    }

    fn settle(&self, verb: &str, identity: &str, at: &str, extra: &[&str]) -> Out {
        let mut args = vec!["decisions", verb, identity, "--in", at, "--by", "session"];
        if verb == "dismiss" {
            args.extend(["--disposition", "obsolete", "--reason", "gone stale"]);
        }
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn settled(&self, verb: &str, identity: &str, at: &str, extra: &[&str]) -> Out {
        let out = self.settle(verb, identity, at, extra);
        assert_ok(
            &out,
            &format!("{verb} --in {at} {extra:?}, cloud={}", self.cloud),
        );
        out
    }

    /// `verb` at `at` is refused with a message holding `want`, and no
    /// session in this home changed.
    fn refused(&self, verb: &str, identity: &str, at: &str, extra: &[&str], want: &str) {
        let before = self.contents();
        let out = self.settle(verb, identity, at, extra);
        let what = format!("{verb} --in {at} {extra:?}, cloud={}", self.cloud);
        assert_eq!(out.code, Some(2), "{what}\n{}\n{}", out.stdout, out.stderr);
        let text = format!("{}{}", out.stdout, out.stderr);
        assert!(text.contains(want), "{what}: wanted {want:?} in\n{text}");
        assert_eq!(self.contents(), before, "{what} wrote something");
    }

    fn finish(&self, name: &str) {
        self.ok(&["next", name, "--no-cleanup"]);
    }

    /// Finish `name` and start a new session of that name, which moves the
    /// old one to `<name>_r1`.
    fn replace(&self, name: &str) {
        self.finish(name);
        self.init(name, &["--replace-terminal"]);
    }

    fn remove(&self, name: &str) {
        self.ok(&["session", "cleanup", name, "--force"]);
    }

    fn cleanup(&self, name: &str) -> Out {
        self.run(&["session", "cleanup", name])
    }

    /// An ordinary cleanup of `name` is refused for an open item.
    fn kept(&self, name: &str) -> String {
        let out = self.cleanup(name);
        let text = format!("{}{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(2), "{name} wasn't kept: {text}");
        assert!(text.contains("holds_question"), "{text}");
        text
    }

    fn open_copies(&self, at: &str) -> Vec<String> {
        let doc = self
            .ok(&["decisions", "copies", "--in", at, "--open", "--json"])
            .json();
        doc["items"]
            .as_array()
            .unwrap_or_else(|| panic!("no items: {doc}"))
            .iter()
            .map(|i| i["identity"].as_str().unwrap().to_string())
            .collect()
    }

    /// Every file a session in this home keeps: its log and its context.
    fn contents(&self) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        files(&self.home.home, &mut out);
        out.retain(|path, _| path.contains("/ctx/") || path.ends_with(".state.jsonl"));
        assert!(!out.is_empty(), "no session files found");
        out
    }
}

fn files(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.insert(path.to_string_lossy().into_owned(), bytes);
        }
    }
}

fn assert_ok(out: &Out, what: &str) {
    assert_eq!(out.code, Some(0), "{what}\n{}\n{}", out.stdout, out.stderr);
}

/// `<session id>/<decision id>` of the record `decisions record` printed.
fn identity_of(out: &Value) -> String {
    format!(
        "{}/{}",
        out["decision"]["session"]["id"].as_str().unwrap(),
        out["id"].as_str().unwrap()
    )
}

/// Run `case` on both backends, with the child under an anchor and with
/// none.
fn each_case(case: impl Fn(&Host, bool)) {
    for cloud in [false, true] {
        for anchored in [true, false] {
            let s3 = FakeS3::start(BUCKET);
            println!("cloud={cloud} anchored={anchored}");
            case(&Host::new(&s3, "machine-a", cloud), anchored);
        }
    }
}

/// `cp` holds the copy of a question its child `cpw` raised, and was moved
/// aside to `cp_r1`; the question.
fn moved_parent(host: &Host, anchored: bool) -> String {
    host.init("cp", &[]);
    host.child("cpw", "cp", host, anchored);
    let question = host.raise("cpw", "q1");
    assert_eq!(host.open_copies("cp"), std::slice::from_ref(&question));
    host.replace("cp");
    question
}

// ---- 1094: a moved-aside parent settles a removed child's item ----

#[test]
fn a_moved_aside_parent_dismisses_a_removed_childs_question() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", false);
    let question = moved_parent(&host, true);
    host.remove("cpw");
    host.settled("dismiss", &question, "cp_r1", &[]);
    assert_ok(&host.cleanup("cp_r1"), "cleanup once dismissed");
}

#[test]
fn a_moved_parent_settles_and_can_then_be_removed() {
    each_case(|host, anchored| {
        host.init("cp", &[]);
        host.child("cpw", "cp", host, anchored);
        let dismissed = [host.raise("cpw", "q1"), host.raise_need("cpw")];
        host.replace("cp");
        host.remove("cpw");
        let text = host.kept("cp_r1");
        assert!(
            text.contains("--in cp_r1"),
            "names a working command: {text}"
        );
        for item in &dismissed {
            host.settled("dismiss", item, "cp_r1", &[]);
        }
        assert_ok(&host.cleanup("cp_r1"), "cleanup once dismissed");
    });
}

/// An inherited item becomes the moved session's own, so that session is
/// kept until it's settled there.
#[test]
fn a_moved_parent_inherits_and_is_kept_for_the_inherited_item() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.remove("cpw");
        let out = host.settled("inherit", &question, "cp_r1", &[]).json();
        host.kept("cp_r1");
        let own = out["item"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("no id: {out}"));
        host.ok(&[
            "decisions",
            "moot",
            "cp_r1",
            own,
            "--in",
            "cp_r1",
            "--reason",
            "settled here",
            "--by",
            "session",
        ]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup once settled");
    });
}

#[test]
fn a_moved_parent_settles_once_its_replacement_is_gone() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.remove("cpw");
        host.remove("cp");
        host.settled("dismiss", &question, "cp_r1", &[]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup once dismissed");
    });
}

/// When the replacement holds a copy too, it decides. Its settlement
/// releases the moved session by what koto reads there, with nothing
/// written into it, and stops counting once the replacement is removed.
#[test]
fn a_replacement_holding_a_copy_decides_and_releases_the_moved_parent() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        let ws = host.home.ws.to_str().unwrap().to_string();
        host.run(&["session", "ensure", &ws]);
        host.raise("cpw", "q2");
        assert!(host.open_copies("cp").contains(&question), "cp has no copy");
        host.remove("cpw");
        for verb in ["dismiss", "inherit"] {
            host.refused(verb, &question, "cp_r1", &[], "'cp' also holds");
        }
        host.kept("cp_r1");

        let moved = |host: &Host| {
            let mut all = host.contents();
            all.retain(|path, _| path.contains("/cp_r1/"));
            all
        };
        let before = moved(host);
        assert!(!before.is_empty());
        host.settled("dismiss", &question, "cp", &[]);
        assert_eq!(moved(host), before, "the settlement wrote into cp_r1");

        let needed = host.run(&["session", "needed", &ws]);
        let text = format!("{}{}", needed.stdout, needed.stderr);
        assert!(!text.contains("session cp_r1 has"), "still held: {text}");

        host.remove("cp");
        host.kept("cp_r1");
        host.settled("dismiss", &question, "cp_r1", &[]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup once settled there");
    });
}

#[test]
fn a_replacements_settlement_lets_the_moved_parent_be_removed() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.raise("cpw", "q2");
        let ws = host.home.ws.to_str().unwrap().to_string();
        host.run(&["session", "ensure", &ws]);
        host.remove("cpw");
        host.settled("dismiss", &question, "cp", &[]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup once cp settled it");
    });
}

/// A plain moot from the moved session is no way round the rule. With the
/// child gone it is refused; one recorded while the child was there leaves
/// the replacement's copy open, for the replacement to decide.
#[test]
fn a_moved_parents_moot_doesnt_decide_for_its_replacement() {
    for early in [false, true] {
        each_case(|host, anchored| {
            println!("early={early}");
            let question = moved_parent(host, anchored);
            let ws = host.home.ws.to_str().unwrap().to_string();
            host.run(&["session", "ensure", &ws]);
            host.raise("cpw", "q2");
            assert!(host.open_copies("cp").contains(&question), "cp has no copy");
            let id = question.split_once('/').unwrap().1;
            let moot = || {
                host.run(&[
                    "decisions",
                    "moot",
                    "cpw",
                    id,
                    "--in",
                    "cp_r1",
                    "--reason",
                    "gone stale",
                    "--by",
                    "session",
                ])
            };
            if early {
                moot();
            }
            host.remove("cpw");
            let before = host.contents();
            let out = moot();
            let text = format!("{}{}", out.stdout, out.stderr);
            assert_ne!(out.code, Some(0), "the moot was taken: {text}");
            assert_eq!(host.contents(), before, "the moot wrote something: {text}");
            assert!(host.open_copies("cp").contains(&question), "closed in cp");
            host.kept("cp");
            host.settled("dismiss", &question, "cp", &[]);
        });
    }
}

#[test]
fn a_session_without_a_copy_is_still_refused() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.init("other", &[]);
        host.remove("cpw");
        for verb in ["dismiss", "inherit"] {
            host.refused(verb, &question, "other", &[], "'other' holds no copy");
        }
    });
}

#[test]
fn a_moved_parent_cant_settle_one_item_twice() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.remove("cpw");
        host.settled("dismiss", &question, "cp_r1", &[]);
        host.refused("inherit", &question, "cp_r1", &[], "already closed");
    });
}

/// The replacement's copy is there and can't be read, so koto can't tell
/// whether the replacement decides.
#[test]
fn a_replacement_whose_copy_cant_be_read_settles_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", false);
    let question = moved_parent(&host, true);
    let ws = host.home.ws.to_str().unwrap().to_string();
    host.run(&["session", "ensure", &ws]);
    host.raise("cpw", "q2");
    host.remove("cpw");
    let (sid, id) = question.split_once('/').unwrap();
    let copy = host
        .contents()
        .into_keys()
        .find(|f| f.contains("/cp/ctx/koto/children/") && f.ends_with(&format!("{sid}/{id}")))
        .expect("cp has a copy");
    std::fs::write(&copy, b"not a copy").unwrap();
    for extra in [&[][..], &["--owner-ended"][..]] {
        host.refused(
            "dismiss",
            &question,
            "cp_r1",
            extra,
            "can't tell whether it holds",
        );
    }
}

/// A later session that took the removed child's name, under another
/// parent, doesn't change who decides for the child.
#[test]
fn a_later_session_of_the_childs_name_decides_nothing() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        let question = moved_parent(&host, false);
        host.remove("cpw");
        host.init("other", &[]);
        host.init("cpw", &["--dispatched-by", "other"]);
        host.refused("dismiss", &question, "other", &[], "'other' holds no copy");
        host.settled("dismiss", &question, "cp_r1", &[]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup once dismissed");
    }
}

#[test]
fn the_replacement_stays_responsible_while_the_child_exists() {
    each_case(|host, anchored| {
        let question = moved_parent(host, anchored);
        host.refused("dismiss", &question, "cp_r1", &[], "'cp' is responsible");
        host.refused("dismiss", &question, "cp", &[], "still running");
        host.settled("dismiss", &question, "cp", &["--owner-ended"]);
    });
}

/// `--replace-terminal` also renames a finished koto child named after its
/// parent. The child is still there under the new name, so its own record
/// decides, and its dispatcher `cp` is the new session of that name. Once
/// the renamed child is removed, the moved parent's copy decides.
#[test]
fn a_child_renamed_with_its_parent_isnt_gone() {
    for cloud in [false, true] {
        for removed in [false, true] {
            println!("cloud={cloud} removed={removed}");
            let s3 = FakeS3::start(BUCKET);
            let host = Host::new(&s3, "machine-a", cloud);
            host.init("cp", &[]);
            host.init("cp.w", &["--parent", "cp", "--dispatched-by", "cp"]);
            let question = host.raise("cp.w", "q1");
            assert_eq!(host.open_copies("cp"), std::slice::from_ref(&question));
            host.finish("cp.w");
            host.replace("cp");
            assert_ok(&host.run(&["status", "cp_r1.w"]), "cp.w was renamed");
            // It still reads its own open question, and is kept for it.
            host.kept("cp_r1.w");

            host.refused("dismiss", &question, "cp_r1", &[], "'cp' is responsible");
            if removed {
                host.remove("cp_r1.w");
                host.settled("dismiss", &question, "cp_r1", &[]);
            } else {
                let out = host.settled("dismiss", &question, "cp", &[]).json();
                assert_eq!(out["moot"]["subject"]["released"], "terminal", "{out}");
            }
            assert_ok(&host.cleanup("cp_r1"), "cleanup once dismissed");
        }
    }
}

// ---- 1095: a moved session's own decisions ----

#[test]
fn a_moved_session_keeps_its_own_decisions() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init("cp", &[]);
        let choice = host.ok(&[
            "decisions",
            "record",
            "cp",
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=a choice",
            "--by",
            "session",
        ]);
        let id = choice.json()["id"].as_str().unwrap().to_string();
        host.replace("cp");
        let listed = host.ok(&["decisions", "list", "cp_r1", "--format", "v1"]);
        assert!(
            listed.stdout.contains(&id),
            "cloud={cloud} {}",
            listed.stdout
        );
        assert_ok(&host.cleanup("cp_r1"), &format!("cleanup, cloud={cloud}"));
    }
}

#[test]
fn a_dismissal_before_the_move_still_counts_after_it() {
    each_case(|host, anchored| {
        host.init("cp", &[]);
        host.child("cpw", "cp", host, anchored);
        let question = host.raise("cpw", "q1");
        host.remove("cpw");
        host.settled("dismiss", &question, "cp", &[]);
        host.replace("cp");
        assert_eq!(host.open_copies("cp_r1"), [""; 0]);
        assert_ok(&host.cleanup("cp_r1"), "cleanup of the moved session");
    });
}

/// A session's own open question keeps it under its name, so a moved
/// session never holds one of its own.
#[test]
fn a_session_with_its_own_open_question_isnt_moved_aside() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init("cp", &[]);
        host.raise_need("cp");
        host.finish("cp");
        let template = host.home.ws.join("work.md");
        let moved = host.run(&[
            "init",
            "cp",
            "--template",
            template.to_str().unwrap(),
            "--replace-terminal",
        ]);
        let text = format!("{}{}", moved.stdout, moved.stderr);
        assert_ne!(moved.code, Some(0), "cloud={cloud} {text}");
        assert!(text.contains("holds_question"), "cloud={cloud} {text}");
    }
}

// ---- 1096: a child on another machine ----

/// `cp` on one machine and its child `cpw` on another, sharing a bucket;
/// the child's question.
fn two_machines() -> (FakeS3, Host, Host, String) {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "machine-a", true);
    let b = Host::new(&s3, "machine-b", true);
    a.init("cp", &[]);
    b.child("cpw", "cp", &a, true);
    let question = b.raise("cpw", "q1");
    assert_eq!(a.open_copies("cp"), std::slice::from_ref(&question));
    (s3, a, b, question)
}

#[test]
fn a_child_running_on_another_machine_isnt_gone() {
    for verb in ["dismiss", "inherit"] {
        let (_s3, a, _b, question) = two_machines();
        a.refused(verb, &question, "cp", &[], "still running");
        let out = a.settled(verb, &question, "cp", &["--owner-ended"]).json();
        assert_eq!(out["moot"]["subject"]["released"], "owner-ended", "{out}");
    }
}

#[test]
fn a_child_that_finished_on_another_machine_is_settled_like_a_local_one() {
    let (_s3, a, b, question) = two_machines();
    b.finish("cpw");
    a.settled("dismiss", &question, "cp", &[]);

    let (_s3, a, b, question) = two_machines();
    b.ok(&["cancel", "cpw"]);
    a.settled("dismiss", &question, "cp", &[]);
}

#[test]
fn a_child_removed_on_another_machine_is_settled_from_the_copy() {
    let (_s3, a, b, question) = two_machines();
    b.remove("cpw");
    a.settled("dismiss", &question, "cp", &[]);
}

/// The child's log is in the bucket but can't be read: nothing is written,
/// with or without `--owner-ended`, and the refusal says the read failed
/// rather than that the child is running.
#[test]
fn a_bucket_that_cant_be_read_settles_nothing() {
    let (s3, a, b, question) = two_machines();
    let log = format!("{}/cpw/koto-cpw.state.jsonl", workspace_prefix(&b.home.ws));
    for extra in [&[][..], &["--owner-ended"][..]] {
        s3.fail("GET", &log, 503);
        s3.fail("HEAD", &log, 503);
        a.refused("dismiss", &question, "cp", extra, UNREAD);
        s3.clear_faults();
    }
}

/// A read of the child's log that doesn't answer in time is a failed read,
/// never an absent child.
#[test]
fn a_bucket_read_that_times_out_settles_nothing() {
    let (s3, a, b, question) = two_machines();
    let log = format!("{}/cpw/koto-cpw.state.jsonl", workspace_prefix(&b.home.ws));
    s3.stall("GET", &log, Duration::from_secs(60));
    for extra in [&[][..], &["--owner-ended"][..]] {
        a.refused("dismiss", &question, "cp", extra, UNREAD);
    }
}
