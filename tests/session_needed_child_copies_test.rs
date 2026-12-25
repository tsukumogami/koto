//! `koto session needed` keeps a path while a session under it holds the
//! only copy of a removed child's undecided item, on either backend (issue
//! 1106). Under the cloud backend that copy is in the bucket alone, so the
//! verb reads it there, and a copy it can't read leaves the path undecided.
//!
//! Every test runs the real binary in throwaway homes, the cloud backend
//! against the stand-in bucket of `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/copied_records.rs"]
mod copied_records;
#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use fleet_home::{pointer_key, workspace_prefix, Home, Out, BUCKET, TEMPLATE};
use serde_json::Value;

/// Longer than any command here may take: a reply held this long never
/// comes as far as the command can tell.
const NEVER: Duration = Duration::from_secs(120);

/// `koto session needed`'s exit code and answer line.
type Verdict = (Option<i32>, String);

fn not_needed() -> Verdict {
    (Some(0), "not needed".to_string())
}

/// One koto home on one backend.
struct Host<'s> {
    s3: &'s FakeS3,
    home: Home,
    cloud: bool,
}

impl<'s> Host<'s> {
    fn new(s3: &'s FakeS3, machine: &str, cloud: bool) -> Self {
        Host {
            s3,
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

    fn ok_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.run_env(env, args);
        assert_eq!(
            out.code,
            Some(0),
            "cloud={} {args:?}\n{}\n{}",
            self.cloud,
            out.stdout,
            out.stderr
        );
        out
    }

    fn ok(&self, args: &[&str]) -> Out {
        self.ok_env(&[], args)
    }

    fn prefix(&self) -> String {
        workspace_prefix(&self.home.ws)
    }

    /// Start `name` in this home's workspace, with `env` set.
    fn init(&self, env: &[(&str, &str)], name: &str) {
        let template = self.home.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        self.ok_env(
            env,
            &["init", name, "--template", template.to_str().unwrap()],
        );
    }

    /// Open the anchor `<harness>` dispatched by `parent`, a session of
    /// `of`'s workspace, or by nobody; its name.
    fn anchor(&self, harness: &str, parent: Option<(&str, &Host)>) -> String {
        let prefix = parent.map(|(_, of)| of.prefix()).unwrap_or_default();
        self.anchor_under(harness, parent.map(|(p, _)| (p, prefix.as_str())))
    }

    /// Open the anchor `<harness>` dispatched by `parent`, a session's name
    /// and workspace prefix, or by nobody; its name.
    fn anchor_under(&self, harness: &str, parent: Option<(&str, &str)>) -> String {
        let harness = format!("--harness-session={harness}");
        let mut env = Vec::new();
        if let Some((parent, prefix)) = parent {
            env.push(("KOTO_DISPATCHER_ANCHOR", parent));
            env.push(("KOTO_DISPATCHER_PREFIX", prefix));
        }
        let opened = self.ok_env(
            &env,
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        opened
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout))
            .to_string()
    }

    /// Start `name` under an anchor that `parent`, of `of`'s workspace,
    /// dispatched.
    fn child_of(&self, name: &str, parent: &str, of: &Host) {
        let anchor = self.anchor(&format!("h-{name}"), Some((parent, of)));
        self.init(&[("KOTO_ANCHOR", &anchor)], name);
    }

    fn child(&self, name: &str, parent: &str) {
        self.child_of(name, parent, self);
    }

    /// Record an escalation in `session`; its identity.
    fn escalate(&self, session: &str, question: &str, extra: &[&str]) -> String {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let mut args = vec![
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
        ];
        args.extend_from_slice(extra);
        let out = self.ok(&args).json();
        format!(
            "{}/{}",
            out["decision"]["session"]["id"].as_str().unwrap(),
            out["id"].as_str().unwrap()
        )
    }

    /// Raise a question in `session` to whoever is responsible for it.
    fn raise(&self, session: &str) -> String {
        self.escalate(session, "q1", &[])
    }

    /// Raise an action need in `session` to the owner.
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
        self.escalate(
            session,
            "Ship the new cache default",
            &[
                "--subject",
                "recipient=person:owner",
                "--need-file",
                file.to_str().unwrap(),
            ],
        )
    }

    fn finish(&self, name: &str) {
        self.ok(&["next", name, "--no-cleanup"]);
    }

    fn remove(&self, name: &str) {
        self.ok(&["session", "cleanup", name, "--force"]);
    }

    /// Dismiss `identity` in `at`.
    fn dismiss(&self, identity: &str, at: &str) {
        self.ok(&[
            "decisions",
            "dismiss",
            identity,
            "--in",
            at,
            "--by",
            "session",
            "--disposition",
            "obsolete",
            "--reason",
            "gone stale",
        ]);
    }

    /// `koto session needed [flags] <workspace>`: its exit code and answer,
    /// the last line of stderr on exit 2 and of stdout otherwise. Checks
    /// that it only listed and read the bucket, and wrote nothing here.
    /// The requests it made are left on the stand-in.
    fn needed(&self, flags: &[&str]) -> Verdict {
        self.needed_env(&[], flags)
    }

    fn needed_env(&self, env: &[(&str, &str)], flags: &[&str]) -> Verdict {
        let mut args = vec!["session", "needed"];
        args.extend_from_slice(flags);
        args.push(self.home.ws.to_str().unwrap());
        let before = files(&self.home.home);
        self.s3.clear_requests();
        let out = self.run_env(env, &args);
        for r in self.s3.requests() {
            assert!(self.cloud, "a request under the local backend: {}", r.key);
            assert_eq!(r.method, "GET", "{}", r.key);
        }
        assert!(files(&self.home.home) == before, "the verb wrote");
        let text = if out.code == Some(2) {
            &out.stderr
        } else {
            &out.stdout
        };
        let line = text.lines().last().unwrap_or("").to_string();
        assert!(line.len() <= 200, "{line}");
        (out.code, line)
    }

    /// The bucket prefix of the copies `name`, of this workspace, holds.
    fn area(&self, name: &str) -> String {
        format!("{}/{name}/ctx/koto/children/", self.prefix())
    }

    /// The one copy `name` holds.
    fn only_copy(&self, name: &str) -> String {
        let keys = self.s3.keys_under(&self.area(name));
        assert_eq!(keys.len(), 1, "{keys:?}");
        keys[0].clone()
    }
}

/// Take koto's `stood_for` stamp off each answer `holder` recorded about
/// another session's question, here and in the bucket; how many had one.
fn unstamp_answers(host: &Host, holder: &str) -> usize {
    let unstamped = |bytes: &[u8]| {
        let mut body: Value = serde_json::from_slice(bytes).ok()?;
        body["subject"].as_object_mut()?.remove("stood_for")?;
        Some(body.to_string().into_bytes())
    };
    let aimed = format!("/{holder}/ctx/koto/aimed/");
    let mut count = 0;
    for key in host.s3.keys_under(&host.prefix()) {
        if !key.contains(&aimed) {
            continue;
        }
        if let Some(new) = unstamped(&host.s3.object(&key).unwrap()) {
            host.s3.put(&key, &new);
            count += 1;
        }
    }
    for (path, bytes) in files(&host.home.home) {
        if !path.to_string_lossy().contains(&aimed) {
            continue;
        }
        if let Some(new) = unstamped(&bytes) {
            std::fs::write(&path, new).unwrap();
            count += 1;
        }
    }
    count
}

/// Every file under `root`, with its bytes.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                let bytes = std::fs::read(entry.path()).unwrap_or_default();
                out.insert(entry.path(), bytes);
            }
        }
    }
    out
}

fn kept_for(session: &str, what: &str, identity: &str) -> Verdict {
    (
        Some(1),
        format!(
            "needed: session {session} has undecided {what} {identity} for no reachable session"
        ),
    )
}

/// `cp`, finished, holding the copy of removed child `cpw`'s question; the
/// question's identity.
fn finished_parent_of_a_removed_child(host: &Host) -> String {
    host.init(&[], "cp");
    host.child("cpw", "cp");
    let question = host.raise("cpw");
    host.remove("cpw");
    host.finish("cp");
    question
}

/// A removed child's undecided question or need, left only as its parent's
/// copy, keeps the path on both backends: while the parent runs, which only
/// `--owner-ended` would release, and once it has finished.
#[test]
fn a_removed_childs_question_keeps_the_path_on_either_backend() {
    for cloud in [false, true] {
        for what in ["question", "need"] {
            let s3 = FakeS3::start(BUCKET);
            let host = Host::new(&s3, "machine-a", cloud);
            host.init(&[], "cp");
            host.child("cpw", "cp");
            let item = match what {
                "need" => host.raise_need("cpw"),
                _ => host.raise("cpw"),
            };
            host.remove("cpw");

            let kept = kept_for("cp", what, &item);
            assert_eq!(
                host.needed(&["--owner-ended"]),
                kept,
                "cloud={cloud}, cp running, --owner-ended"
            );
            host.finish("cp");
            for flags in [&[][..], &["--owner-ended"][..]] {
                assert_eq!(
                    host.needed(flags),
                    kept,
                    "cloud={cloud}, cp finished, {flags:?}"
                );
            }
        }
    }
}

/// The copy another machine wrote keeps the path here, though this one
/// never saw the child.
#[test]
fn a_copy_another_machine_wrote_keeps_the_path() {
    let s3 = FakeS3::start(BUCKET);
    let here = Host::new(&s3, "machine-a", true);
    let there = Host::new(&s3, "machine-b", true);
    here.init(&[], "cp");
    there.child_of("cpw", "cp", &here);
    let question = there.raise("cpw");
    there.remove("cpw");
    here.finish("cp");
    assert_eq!(here.needed(&[]), kept_for("cp", "question", &question));
}

/// An anchor holds its children's copies as a workflow session does.
#[test]
fn an_anchor_holding_a_copy_keeps_the_path() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        let anchor = host.anchor("h-top", None);
        host.child("cpw", &anchor);
        let question = host.raise("cpw");
        host.remove("cpw");
        let (code, line) = host.needed(&["--owner-ended"]);
        assert_eq!(code, Some(1), "cloud={cloud}: {line}");
        assert!(line.contains(&format!("question {question}")), "{line}");
        assert!(line.contains(&format!("session {anchor} ")), "{line}");
    }
}

/// A dismissal closes the copy's item, and so does an inherit, whose own
/// new item then keeps the path until it is settled.
#[test]
fn a_settled_copy_lets_the_path_go() {
    for cloud in [false, true] {
        for inherit in [false, true] {
            let s3 = FakeS3::start(BUCKET);
            let host = Host::new(&s3, "machine-a", cloud);
            // `top` is responsible for `cp`, so it can settle what `cp` takes.
            host.init(&[], "top");
            host.child("cp", "top");
            host.child("cpw", "cp");
            let question = host.raise("cpw");
            host.remove("cpw");
            if inherit {
                let out = host
                    .ok(&[
                        "decisions",
                        "inherit",
                        &question,
                        "--in",
                        "cp",
                        "--by",
                        "session",
                    ])
                    .json();
                let id = out["item"]["id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{out}"));
                let (code, line) = host.needed(&["--owner-ended"]);
                assert_eq!(code, Some(1), "{line}");
                assert!(line.contains(id), "{id}: {line}");
                host.finish("cp");
                host.dismiss(out["item_identity"].as_str().unwrap(), "top");
            } else {
                host.dismiss(&question, "cp");
                host.finish("cp");
            }
            host.finish("top");
            for flags in [&[][..], &["--owner-ended"][..]] {
                assert_eq!(
                    host.needed(flags),
                    not_needed(),
                    "cloud={cloud}, inherit={inherit}, {flags:?}"
                );
            }
        }
    }
}

/// `--replace-terminal` moves a parent aside with the copy it holds, and the
/// session that takes its name becomes responsible for the child. That
/// session's dismissal releases the moved one's copy too, and until then
/// the copy keeps the path.
#[test]
fn a_copy_its_replacement_settled_lets_the_path_go() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init(&[], "cp");
        host.child("cpw", "cp");
        let question = host.raise("cpw");
        host.finish("cp");
        let template = host.home.ws.join("work.md");
        host.ok(&[
            "init",
            "cp",
            "--template",
            template.to_str().unwrap(),
            "--replace-terminal",
        ]);
        // Gives the new `cp` a copy of its own.
        host.run_env(&[], &["session", "ensure", host.home.ws.to_str().unwrap()]);
        host.remove("cpw");
        host.finish("cp");

        let (code, line) = host.needed(&[]);
        assert_eq!(code, Some(1), "cloud={cloud}: {line}");
        assert!(line.starts_with("needed (2 items): "), "{line}");
        assert!(line.contains(&question), "cloud={cloud}: {line}");

        host.dismiss(&question, "cp");
        assert_eq!(host.needed(&[]), not_needed(), "cloud={cloud}");
    }
}

/// A copy, its listing or its pointer that can't be read leaves the path
/// undecided, a throttled request like any other failure, and the line
/// counts the sessions not checked. One failure that passes is asked again.
#[test]
fn what_cant_be_read_leaves_the_path_undecided() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    let question = finished_parent_of_a_removed_child(&host);
    let prefix = host.prefix();
    let reads = [
        ("LIST", host.area("cp")),
        ("GET", host.only_copy("cp")),
        ("GET", pointer_key(&prefix, "cp", &prefix, "anchor-h-cpw")),
    ];
    // The path's two sessions are `cp` and the child's anchor.
    let unchecked = "can't decide: 1 of 2 sessions' bucket copies weren't checked; session cp: ";
    for (method, key) in &reads {
        for status in [429, 500, 503] {
            s3.fail(method, key, status);
            let (code, line) = host.needed(&[]);
            assert_eq!(code, Some(2), "{method} {key} {status}: {line}");
            assert!(line.starts_with(unchecked), "{method} {status}: {line}");
            assert!(line.contains(&status.to_string()), "{method}: {line}");
            s3.clear_faults();

            s3.fail_times(method, key, status, 1);
            assert_eq!(
                host.needed(&[]),
                kept_for("cp", "question", &question),
                "{method} {status}, once"
            );
            s3.clear_faults();
        }
    }
    s3.garble_listing(&host.area("cp"));
    let (code, line) = host.needed(&[]);
    assert_eq!(code, Some(2), "{line}");
    assert!(line.starts_with(unchecked), "{line}");
}

/// An open copy that was read keeps the path by name, though another
/// session's couldn't be.
#[test]
fn an_open_copy_is_named_before_what_couldnt_be_read() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    host.init(&[], "a-other");
    host.finish("a-other");
    let question = finished_parent_of_a_removed_child(&host);
    s3.fail("LIST", &host.area("a-other"), 500);
    assert_eq!(host.needed(&[]), kept_for("cp", "question", &question));
}

/// An open copy in the bucket keeps the path by name though something here
/// can't be read: a session's links, which leave its items unknown, or its
/// header, which leaves unknown where it is anchored. A bucket that can't
/// say changes nothing about the line for what is here.
#[test]
fn an_open_copy_is_named_before_what_cant_be_read_here() {
    for damaged in ["links", "header"] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", true);
        host.init(&[], "a-other");
        host.finish("a-other");
        let question = finished_parent_of_a_removed_child(&host);
        // Nothing listens on this port. While all here can be read, the line
        // says the bucket wasn't checked, so the setting itself is accepted.
        let unreachable = [("KOTO_SESSION_CLOUD_ENDPOINT", "http://127.0.0.1:1")];
        let (code, line) = host.needed_env(&unreachable, &[]);
        assert_eq!(code, Some(2), "{line}");
        let unchecked = "sessions' bucket copies weren't checked";
        assert!(line.contains(unchecked), "{line}");
        let log = files(&host.home.home)
            .into_keys()
            .find(|p| p.ends_with("a-other/koto-a-other.state.jsonl"))
            .expect("a-other's state file");
        if damaged == "links" {
            let links = log.with_file_name("ctx/koto/links");
            std::fs::create_dir_all(&links).unwrap();
            std::fs::remove_dir_all(links.join("continues")).ok();
            std::fs::write(links.join("continues"), "").unwrap();
        } else {
            std::fs::write(&log, "{").unwrap();
        }
        let (code, line) = host.needed(&[]);
        assert_eq!(code, Some(1), "{damaged}: {line}");
        let kept = format!("needed: session cp has undecided question {question} for ");
        assert!(line.starts_with(&kept), "{damaged}: {line}");

        s3.fail("LIST", &host.area("cp"), 500);
        let here = host.needed(&[]);
        s3.clear_faults();
        assert_eq!(here.0, Some(2), "{damaged}: {}", here.1);
        assert!(here.1.starts_with("can't decide"), "{damaged}: {}", here.1);
        assert!(here.1.contains("session a-other's"), "{}", here.1);
        assert_eq!(host.needed_env(&unreachable, &[]), here, "{damaged}");
        if damaged == "links" {
            // With the copy dismissed the bucket has nothing to add.
            host.dismiss(&question, "cp");
            assert_eq!(host.needed(&[]), here, "dismissed");
        }
        s3.set_latency(NEVER);
        let started = Instant::now();
        assert_eq!(host.needed(&[]), here, "{damaged}, no answer in time");
        let judged = started.elapsed();
        assert!(judged < Duration::from_secs(6), "{damaged}: {judged:?}");
    }
}

/// Several copies, some with no pointer or link to vouch for them: the
/// absent objects are asked for once each, not again a second later, and
/// the vouched-for copies are all counted.
#[test]
fn several_copies_with_missing_objects_are_read_once_each() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    let prefix = host.prefix();
    host.init(&[], "cp");
    let mut first = None;
    let mut unvouched = Vec::new();
    for i in 0..8 {
        let child = format!("cpw{i}");
        host.child(&child, "cp");
        let question = host.raise(&child);
        host.remove(&child);
        if i % 2 == 0 {
            first.get_or_insert(question);
        } else {
            unvouched.push(child);
        }
    }
    host.finish("cp");
    // Last, since a later command may write a pointer again.
    for child in &unvouched {
        let pointer = pointer_key(&prefix, "cp", &prefix, &format!("anchor-h-{child}"));
        assert!(s3.object(&pointer).is_some(), "{pointer}");
        s3.remove(&pointer);
    }
    s3.set_latency(Duration::from_millis(100));
    let (code, line) = host.needed(&[]);
    assert_eq!(code, Some(1), "{line}");
    let first = first.unwrap();
    assert!(line.starts_with("needed (4 items): session cp "), "{line}");
    assert!(line.contains(&first), "{first}: {line}");
    let mut asked: BTreeMap<String, usize> = BTreeMap::new();
    for r in s3.requests() {
        if r.key.contains("/ctx/koto/") {
            *asked.entry(r.key).or_default() += 1;
        }
    }
    assert!(asked.len() >= 8 + 8 + 4, "{asked:?}");
    assert!(asked.values().all(|n| *n == 1), "{asked:?}");
}

/// A bucket that never answers holds the call no longer than its limit: the
/// path is undecided, with the limit named.
#[test]
fn a_bucket_that_never_answers_ends_at_the_limit() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    finished_parent_of_a_removed_child(&host);
    s3.set_latency(NEVER);
    let started = Instant::now();
    let (code, line) = host.needed(&[]);
    let judged = started.elapsed();
    assert_eq!(code, Some(2), "{line}");
    assert!(
        line.starts_with(
            "can't decide: 2 of 2 sessions' bucket copies weren't checked (the 3500 ms limit was \
             reached); session "
        ),
        "{line}"
    );
    assert!(judged < Duration::from_secs(6), "{judged:?}");
}

/// The copies are listed only when nothing else keeps the path, and not
/// for a session a successor walk of the same call already listed.
#[test]
fn no_listing_is_made_that_cant_change_the_answer() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    host.init(&[], "cp");
    let listed = |name: &str| {
        let area = host.area(name);
        s3.requests()
            .iter()
            .any(|r| r.list_prefix.as_deref() == Some(area.as_str()))
    };
    let (code, line) = host.needed(&[]);
    assert_eq!(code, Some(1), "{line}");
    assert!(line.contains("has an unfinished run"), "{line}");
    assert!(!listed("cp"));

    assert_eq!(host.needed(&["--owner-ended"]), not_needed());
    assert!(!listed("cp"), "its walk had listed it");

    host.finish("cp");
    assert_eq!(host.needed(&[]), not_needed());
    assert!(listed("cp"));
}

/// A session from before headers recorded where the bucket keeps it is
/// looked for under its own directory's prefix.
#[test]
fn a_header_with_no_recorded_prefix_is_placed_by_its_directory() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    let question = finished_parent_of_a_removed_child(&host);
    let state = files(&host.home.home)
        .into_keys()
        .find(|p| p.ends_with("cp/koto-cp.state.jsonl"))
        .expect("cp's state file");
    let log = std::fs::read_to_string(&state).unwrap();
    let (header, rest) = log.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    assert!(header["origin"]["store"]["prefix"].is_string(), "{header}");
    header.as_object_mut().unwrap().remove("origin");
    std::fs::write(&state, format!("{header}\n{rest}")).unwrap();
    assert_eq!(host.needed(&[]), kept_for("cp", "question", &question));
}

/// A cloud backend whose bucket can't even be addressed can't say no copy
/// is open.
#[test]
fn a_bucket_that_cant_be_addressed_leaves_the_path_undecided() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    finished_parent_of_a_removed_child(&host);
    let (code, line) = host.needed_env(&[("KOTO_SESSION_CLOUD_BUCKET", "")], &[]);
    assert_eq!(code, Some(2), "{line}");
    assert!(line.starts_with("can't decide: "), "{line}");
    assert!(line.contains("no bucket is set"), "{line}");
}

/// A record koto refuses counts for the question it names when its session
/// holds that question only as a removed child's copy, on either backend.
/// A refused record about anything else doesn't.
#[test]
fn a_refused_record_about_a_copied_question_leaves_the_path_undecided() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init(&[], "cp");
        host.child("cpw", "cp");
        let question = host.escalate("cpw", "q1", &["--subject", "recipient=session:cp"]);
        let (sid, id) = question.split_once('/').unwrap();
        host.ok(&[
            "decisions",
            "answer",
            "cpw",
            id,
            "--in",
            "cp",
            "--text",
            "yes",
            "--by",
            "session",
        ]);
        host.remove("cpw");
        host.finish("cp");
        assert_eq!(host.needed(&[]), not_needed(), "cloud={cloud}");

        let aimed = format!("/cp/ctx/koto/aimed/{sid}/");
        let (path, bytes) = files(&host.home.home)
            .into_iter()
            .find(|(path, _)| path.to_string_lossy().contains(&aimed))
            .expect("the answer");
        let mut body: Value = serde_json::from_slice(&bytes).unwrap();
        body["id"] = "000000000090".into();
        body["kind"] = "future-kind".into();
        let mut plant = |decision: &str| {
            body["target"]["decision"] = decision.into();
            let at = path.with_file_name("000000000090");
            std::fs::write(at, serde_json::to_vec(&body).unwrap()).unwrap();
        };
        plant("000000000091");
        assert_eq!(host.needed(&[]), not_needed(), "cloud={cloud}");
        plant(id);
        let want = format!(
            "can't decide: decision 000000000090 in session cp on question {question} has a kind \
             this koto doesn't know; a newer koto may"
        );
        assert_eq!(host.needed(&[]), (Some(2), want), "cloud={cloud}");
    }
}

/// `cp`, which took over a run an anchor held, answered a removed child's
/// question for that anchor. The child asked the anchor itself, or asked `cp`,
/// which passed the question up to it. `other` still runs under the anchor, so
/// `cp` doesn't answer for it, and the answer lacks koto's stamp that it did:
/// the question is open. With `other`'s links unreadable the anchor looks
/// taken over and the question closed, wherever its copy is kept.
#[test]
fn an_unreadable_link_behind_a_copied_question_leaves_the_path_undecided() {
    for (cloud, passed_up) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("cloud={cloud} passed_up={passed_up}");
        let s3 = FakeS3::start(BUCKET);
        let mut host = Host::new(&s3, "machine-a", cloud);
        // Both anchors have one dispatcher, so `cp` may pass a question to
        // either. It works elsewhere, so what it holds isn't asked about.
        let elsewhere = host.home.ws.with_file_name("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let ws = std::mem::replace(&mut host.home.ws, elsewhere);
        let (top, prefix) = (host.anchor("h-top", None), host.prefix());
        host.home.ws = ws;
        let under = Some((top.as_str(), prefix.as_str()));
        let old = host.anchor_under("h-old", under);
        let new = host.anchor_under("h-new", under);
        host.init(&[("KOTO_ANCHOR", &old)], "cp0");
        let template = host.home.ws.join("work.md");
        let start = ["init", "cp", "--template", template.to_str().unwrap()];
        let on = ["--continues", "cp0", "--supersede"];
        host.ok_env(&[("KOTO_ANCHOR", &new)], &[&start[..], &on].concat());
        host.child("cpw", "cp");
        let anchor = format!("anchor:{old}");
        let asked = if passed_up { "session:cp" } else { &anchor };
        let to = format!("recipient={asked}");
        let question = host.escalate("cpw", "q1", &["--subject", &to]);
        let id = question.split_once('/').unwrap().1;
        if passed_up {
            let on = ["--in", "cp", "--to", &anchor, "--by", "session"];
            host.ok(&[&["decisions", "readdress", "cpw", id][..], &on].concat());
        }
        let answer = ["--in", "cp", "--text", "yes", "--by", "session"];
        host.ok(&[&["decisions", "answer", "cpw", id][..], &answer].concat());
        host.init(&[("KOTO_ANCHOR", &old)], "other");
        host.remove("cpw");
        host.finish("cp");
        assert!(unstamp_answers(&host, "cp") > 0, "{case}");
        let (code, line) = host.needed(&["--owner-ended"]);
        assert_eq!(code, Some(1), "{case}: {line}");

        let log = files(&host.home.home).into_keys();
        let log = log.filter(|p| p.ends_with("other/koto-other.state.jsonl"));
        let links = log.max().unwrap().with_file_name("ctx/koto/links");
        std::fs::remove_dir_all(links.join("held-by")).unwrap();
        std::fs::write(links.join("held-by"), "").unwrap();
        // The anchors under the path hold copies too, so there may be more
        // reads than one that can't be made.
        let want = "session other's links can't be read, so who may close a question it holds \
                    a copy of isn't known";
        let (code, line) = host.needed(&["--owner-ended"]);
        assert_eq!(code, Some(2), "{case}: {line}");
        assert!(line.starts_with("can't decide"), "{case}: {line}");
        assert!(line.ends_with(want), "{case}: {line}");
    }
}

/// A record inside a copy counts the same way: one this koto refuses may be
/// what keeps the copied question open, wherever the copy is kept.
#[test]
fn a_refused_record_inside_a_copy_leaves_the_path_undecided() {
    for cloud in [false, true] {
        let s3 = FakeS3::start(BUCKET);
        let host = Host::new(&s3, "machine-a", cloud);
        host.init(&[], "cp");
        host.child("cpw", "cp");
        let question = host.escalate("cpw", "q1", &["--subject", "recipient=session:cp"]);
        let id = question.split_once('/').unwrap().1;
        let answer = ["--in", "cp", "--text", "yes", "--by", "session"];
        let args = [&["decisions", "answer", "cpw", id][..], &answer].concat();
        host.ok(&args);
        host.remove("cpw");
        host.finish("cp");
        assert_eq!(host.needed(&[]), not_needed(), "cloud={cloud}");

        let refuse = |bytes: &[u8]| {
            copied_records::changed(bytes, "escalate", &|b| b["kind"] = "future-kind".into())
        };
        let mut changed = 0;
        for key in s3.keys_under(&host.area("cp")) {
            if let Some(new) = refuse(&s3.object(&key).unwrap()) {
                s3.put(&key, &new);
                changed += 1;
            }
        }
        for (path, bytes) in files(&host.home.home) {
            if !path.to_string_lossy().contains("/cp/ctx/koto/children/") {
                continue;
            }
            if let Some(new) = refuse(&bytes) {
                std::fs::write(&path, new).unwrap();
                changed += 1;
            }
        }
        assert!(changed > 0, "cloud={cloud}");
        // A question names no other it is about, so it isn't taken at its
        // word.
        let (code, line) = host.needed(&[]);
        assert_eq!(code, Some(2), "cloud={cloud}: {line}");
        let want = format!("can't decide: decision {id} of session cp can't be read");
        assert!(line.starts_with(&want), "cloud={cloud}: {line}");
    }
}

/// A copy only the bucket holds that is damaged itself or sits at a key koto
/// can't read is no reason to let the path go, even when only a delivery link
/// vouches for the child.
#[test]
fn a_damaged_bucket_copy_leaves_the_path_undecided() {
    let s3 = FakeS3::start(BUCKET);
    let host = Host::new(&s3, "machine-a", true);
    let question = finished_parent_of_a_removed_child(&host);
    let id = question.split_once('/').unwrap().1;
    let key = host.only_copy("cp");
    let sound = s3.object(&key).unwrap();
    let pointers = format!("{}/cp/ctx/koto/dispatched/", host.prefix());
    let pointer = s3.keys_under(&pointers).pop().unwrap();
    let link = pointer.replace("/koto/dispatched/", "/koto/child-links/");
    let body = s3.object(&pointer).unwrap();
    let named: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let child = named["holder_session_id"].as_str().unwrap();
    s3.put(&format!("{link}/{child}"), &body);
    s3.remove(&pointer);
    assert_eq!(
        host.needed(&[]),
        kept_for("cp", "question", &question),
        "the link vouches for the sound copy"
    );

    let mut newer: serde_json::Value = serde_json::from_slice(&sound).unwrap();
    newer["v"] = 2.into();
    for (how, bytes) in [
        ("cut", sound[..sound.len() / 2].to_vec()),
        ("empty", Vec::new()),
        ("version", serde_json::to_vec(&newer).unwrap()),
    ] {
        s3.put(&key, &bytes);
        let (code, line) = host.needed(&[]);
        assert_eq!(code, Some(2), "{how}: {line}");
        let want = format!("can't decide: decision {id} of session cp can't be read");
        assert!(line.starts_with(&want), "{how}: {line}");
    }

    s3.remove(&key);
    s3.put(&key.replace(id, "note.json"), &sound);
    let (code, line) = host.needed(&[]);
    assert_eq!(code, Some(2), "renamed: {line}");
    let want = "can't decide: a decision of session cp can't be read";
    assert!(line.starts_with(want), "renamed: {line}");
}
