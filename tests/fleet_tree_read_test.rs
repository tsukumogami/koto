//! The fleet tree across koto homes: the children pointer an anchor writes
//! under its dispatcher, and `koto decisions open --person owner --at
//! <position>` reading owner questions down those pointers from another
//! home sharing the bucket.
//!
//! Every test runs two (or three) scratch homes against one in-process
//! endpoint from `support/fake_s3.rs`. Each home has its own `HOME`,
//! template cache, workspace directory (and so its own workspace prefix)
//! and machine name.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use serde_json::Value;

const BUCKET: &str = "koto-fleet-tree";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// One simulated koto home: its own `HOME`, template cache, workspace and
/// machine name.
struct Home {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    machine: String,
    endpoint: String,
}

impl Home {
    fn new(s3: &FakeS3, machine: &str) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let home = mk(root.path().join("home"));
        let cache = mk(root.path().join("cache"));
        let ws = mk(root.path().join(format!("ws-{machine}")));
        Home {
            _root: root,
            home,
            cache,
            ws,
            machine: machine.to_string(),
            endpoint: s3.endpoint(),
        }
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_MACHINE_NAME", &self.machine)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let o = cmd.output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out.json()
    }

    /// Open the anchor for harness session `harness` with `env` set, and
    /// return its name.
    fn anchor(&self, harness: &str, env: &[(&str, &str)]) -> String {
        let out = self.run_env(
            env,
            &[
                "session",
                "anchor",
                "open",
                &format!("--harness-session={harness}"),
                "--source=startup",
            ],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor= line: {}", out.stdout))
            .to_string()
    }

    /// The anchor `harness` dispatched by `dispatcher` on `on`.
    fn child_of(&self, harness: &str, dispatcher: &str, on: &Home, s3: &FakeS3) -> String {
        let prefix = prefix_of(s3, on, dispatcher);
        self.anchor(
            harness,
            &[
                ("KOTO_DISPATCHER_ANCHOR", dispatcher),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ],
        )
    }

    /// Raise a question to `recipient` in `session`; its identity.
    fn raise(&self, session: &str, question: &str, recipient: &str) -> String {
        let q = self.ok(&[
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &format!("question={question}"),
            "--subject",
            &format!("text={question}?"),
            "--subject",
            &format!("recipient={recipient}"),
            "--by",
            "session",
        ]);
        format!(
            "{}/{}",
            q["decision"]["session"]["id"].as_str().unwrap(),
            q["id"].as_str().unwrap()
        )
    }

    fn fleet_read(&self, at: &str) -> Value {
        self.ok(&[
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            at,
            "--format",
            "v1",
        ])
    }
}

/// The workspace prefix `session` of `home` lives under in the bucket: the
/// one its state file was pushed to from `home`'s workspace.
fn prefix_of(s3: &FakeS3, home: &Home, session: &str) -> String {
    let suffix = format!("/{session}/koto-{session}.state.jsonl");
    let found: Vec<String> = s3
        .keys()
        .into_iter()
        .filter_map(|k| k.strip_suffix(&suffix).map(str::to_string))
        .collect();
    let own = workspace_prefix(&home.ws);
    assert!(
        found.contains(&own),
        "{session} isn't in the bucket under {own}: {found:?}"
    );
    own
}

/// The prefix koto derives for workspace `ws`: the first 16 hex digits of
/// the SHA-256 of its canonical path.
fn workspace_prefix(ws: &Path) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(ws.to_str().unwrap().as_bytes()))[..16].to_string()
}

fn pointer_key(dp: &str, d: &str, cp: &str, c: &str) -> String {
    format!("{dp}/{d}/ctx/koto/dispatched/{cp}/{c}")
}

fn identities(read: &Value) -> Vec<String> {
    read["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {read}"))
        .iter()
        .map(|i| i["identity"].as_str().unwrap().to_string())
        .collect()
}

fn unread(read: &Value) -> &Vec<Value> {
    read["unread"]
        .as_array()
        .unwrap_or_else(|| panic!("no unread: {read}"))
}

/// A on home A, B dispatched by A on home B.
struct Pair {
    s3: FakeS3,
    a: Home,
    b: Home,
    top: String,
    child: String,
}

fn pair() -> Pair {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let child = b.child_of("child", &top, &a, &s3);
    Pair {
        s3,
        a,
        b,
        top,
        child,
    }
}

#[test]
fn a_child_anchor_writes_its_pointer_under_the_dispatcher() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    assert_ne!(ap, bp, "the two homes share a prefix");
    let key = pointer_key(&ap, &p.top, &bp, &p.child);
    let body: Value = serde_json::from_slice(
        &p.s3
            .object(&key)
            .unwrap_or_else(|| panic!("no pointer at {key}: {:?}", p.s3.keys())),
    )
    .unwrap();
    assert_eq!(body["v"], 1);
    assert_eq!(body["machine"], "machine-b");
    assert!(body["at"].as_str().is_some_and(|s| !s.is_empty()), "{body}");
    let header = std::fs::read_to_string(
        p.b.home
            .join(".koto/sessions")
            .join(&p.child)
            .join(format!("koto-{}.state.jsonl", p.child)),
    )
    .unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    assert_eq!(body["holder_session_id"], header["session_id"]);
}

#[test]
fn with_no_dispatcher_prefix_the_childs_own_prefix_is_used() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let child = b.anchor("child", &[("KOTO_DISPATCHER_ANCHOR", &top)]);
    let bp = prefix_of(&s3, &b, &child);
    let key = pointer_key(&bp, &top, &bp, &child);
    assert!(
        s3.object(&key).is_some(),
        "no pointer at {key}: {:?}",
        s3.keys()
    );
    let ap = prefix_of(&s3, &a, &top);
    assert!(s3.object(&pointer_key(&ap, &top, &bp, &child)).is_none());
}

#[test]
fn the_dispatched_by_flag_and_prefix_flag_win_over_the_environment() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    let out = b.run_env(
        &[
            ("KOTO_DISPATCHER_ANCHOR", "anchor-elsewhere"),
            ("KOTO_DISPATCHER_PREFIX", "0000000000000000"),
        ],
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=child",
            "--source=startup",
            &format!("--dispatched-by={top}"),
            &format!("--dispatcher-prefix={ap}"),
        ],
    );
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let bp = prefix_of(&s3, &b, "anchor-child");
    assert!(s3
        .object(&pointer_key(&ap, &top, &bp, "anchor-child"))
        .is_some());
}

#[test]
fn a_pointer_already_there_is_never_overwritten() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let ap = prefix_of(&s3, &a, &top);
    // B's prefix, learned from an anchor B opens with no dispatcher.
    let other = b.anchor("other", &[]);
    let bp = prefix_of(&s3, &b, &other);
    let key = pointer_key(&ap, &top, &bp, "anchor-child");
    let planted = br#"{"v":1,"holder_session_id":"planted","machine":"m","at":"x"}"#;
    s3.put(&key, planted);
    let child = b.child_of("child", &top, &a, &s3);
    assert_eq!(child, "anchor-child");
    assert_eq!(s3.object(&key).as_deref(), Some(&planted[..]));
}

#[test]
fn a_second_create_of_the_same_pointer_keeps_the_first() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    let key = pointer_key(&ap, &p.top, &bp, &p.child);
    let first = p.s3.object(&key).unwrap();
    // A third home in B's workspace path is in B's prefix. With the child's
    // own objects gone from the bucket, opening the same harness session
    // there creates the anchor, and so its pointer, a second time.
    for k in p.s3.keys_under(&format!("{bp}/{}/", p.child)) {
        p.s3.remove(&k);
    }
    p.s3.clear_requests();
    let c = Home {
        ws: mk(p.b.ws.clone()),
        machine: "machine-c".to_string(),
        ..Home::new(&p.s3, "machine-c")
    };
    let out = c.run_env(
        &[
            ("KOTO_DISPATCHER_ANCHOR", &p.top),
            ("KOTO_DISPATCHER_PREFIX", &ap),
        ],
        &[
            "session",
            "anchor",
            "open",
            "--harness-session=child",
            "--source=startup",
        ],
    );
    assert!(
        out.stdout.contains("anchor=anchor-child"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        p.s3.requests()
            .iter()
            .any(|r| r.method == "PUT" && r.key == key && r.if_none_match.is_some()),
        "the second create never tried the pointer"
    );
    assert_eq!(p.s3.object(&key), Some(first));
}

#[test]
fn an_owner_question_on_another_home_is_listed_from_the_dispatcher() {
    let p = pair();
    let id = p.b.raise(&p.child, "which-way", "person:owner");
    // A question to someone else is not an owner item.
    p.b.raise(&p.child, "ask-top", &format!("anchor:{}", p.top));
    let read = p.a.fleet_read(&p.top);
    assert_eq!(read["v"], 1);
    assert_eq!(identities(&read), vec![id.clone()]);
    assert!(unread(&read).is_empty(), "{read}");
    let item = &read["items"][0];
    assert_eq!(item["question"], "which-way?");
    assert_eq!(item["raised_by"], p.child.as_str());
    assert_eq!(item["machine"], "machine-b");
    assert!(item["age_seconds"].as_u64().is_some(), "{item}");
    assert_eq!(item["waiting_on"], "person:owner");
    assert_eq!(item["raiser_ended"], false);
    for field in ["kind", "key", "links"] {
        assert!(item.get(field).is_some(), "{field} missing: {item}");
    }
}

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

#[test]
fn a_run_held_by_the_position_on_this_host_is_listed_too() {
    let p = pair();
    let template = p.a.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let out = p.a.run_env(
        &[("KOTO_ANCHOR", &p.top)],
        &["init", "held", "--template", template.to_str().unwrap()],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let held = p.a.raise("held", "held-q", "person:owner");
    let far = p.b.raise(&p.child, "far-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    let ids = identities(&read);
    assert!(ids.contains(&held) && ids.contains(&far), "{read}");
    let item = read["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["identity"] == held.as_str())
        .unwrap();
    assert_eq!(item["machine"], "machine-a");
    assert_eq!(item["raised_by"], "held");
}

#[test]
fn a_sibling_root_does_not_list_the_childs_question() {
    let p = pair();
    p.b.raise(&p.child, "which-way", "person:owner");
    let sibling = p.a.anchor("sibling", &[]);
    let read = p.a.fleet_read(&sibling);
    assert!(identities(&read).is_empty(), "{read}");
}

#[test]
fn a_session_with_no_pointer_is_not_in_the_tree() {
    let p = pair();
    let loose = p.b.anchor("loose", &[]);
    let id = p.b.raise(&loose, "loose-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert!(!identities(&read).contains(&id), "{read}");
    let local = p.b.ok(&["decisions", "open", "--person", "owner"]);
    let listed: Vec<&str> = local["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["identity"].as_str().unwrap())
        .collect();
    assert!(listed.contains(&id.as_str()), "{local}");
}

#[test]
fn a_pointer_the_childs_record_doesnt_back_is_ignored() {
    let p = pair();
    // An anchor on B whose record names no dispatcher, with a pointer
    // planted under A naming it.
    let stray = p.b.anchor("stray", &[]);
    let id = p.b.raise(&stray, "stray-q", "person:owner");
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &stray);
    let header = std::fs::read_to_string(
        p.b.home
            .join(".koto/sessions")
            .join(&stray)
            .join(format!("koto-{stray}.state.jsonl")),
    )
    .unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    let body = serde_json::json!({
        "v": 1, "holder_session_id": header["session_id"], "machine": "machine-b", "at": "x",
    });
    p.s3.put(
        &pointer_key(&ap, &p.top, &bp, &stray),
        body.to_string().as_bytes(),
    );
    // And one whose record names another dispatcher.
    let other_top = p.a.anchor("other-top", &[]);
    let elsewhere = p.b.child_of("elsewhere", &other_top, &p.a, &p.s3);
    let id2 = p.b.raise(&elsewhere, "elsewhere-q", "person:owner");
    let elsewhere_body =
        p.s3.object(&pointer_key(&ap, &other_top, &bp, &elsewhere))
            .unwrap();
    p.s3.put(&pointer_key(&ap, &p.top, &bp, &elsewhere), &elsewhere_body);

    let read = p.a.fleet_read(&p.top);
    let ids = identities(&read);
    assert!(!ids.contains(&id), "{read}");
    assert!(!ids.contains(&id2), "{read}");
    assert!(unread(&read).is_empty(), "{read}");
    // From its real dispatcher it is listed.
    assert_eq!(identities(&p.a.fleet_read(&other_top)), vec![id2]);
}

#[test]
fn a_pointer_that_fails_validation_is_named_unread() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let root = format!("{ap}/{}/ctx/koto/dispatched/", p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    p.s3.put(&format!("{root}NOT-A-PREFIX/anchor-x"), b"{}");
    p.s3.put(&format!("{root}{bp}/-bad-name"), b"{}");
    p.s3.put(&format!("{root}{bp}/anchor-ctl\u{7}x"), b"{}");
    p.s3.put(&format!("{root}{bp}/anchor-big"), &vec![b' '; 8192]);
    p.s3.put(&format!("{root}{bp}/anchor-json"), b"not json");
    let id = p.b.raise(&p.child, "which-way", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    let unread = unread(&read);
    assert_eq!(unread.len(), 5, "{read}");
    for u in unread {
        for field in ["machine", "part", "reason"] {
            assert!(
                u[field].as_str().is_some_and(|s| !s.is_empty()),
                "{field}: {u}"
            );
        }
        assert_eq!(u["machine"], "machine not known");
    }
    let reasons: Vec<&str> = unread
        .iter()
        .map(|u| u["reason"].as_str().unwrap())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("size cap")),
        "{reasons:?}"
    );
    assert!(reasons.iter().any(|r| r.contains("JSON")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("control")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("hex")), "{reasons:?}");
    assert!(
        reasons.iter().any(|r| r.contains("session-name")),
        "{reasons:?}"
    );
}

#[test]
fn the_walk_follows_pointers_level_by_level_across_homes() {
    let p = pair();
    // The child on B dispatches a grandchild back on A.
    let grandchild = p.a.child_of("grand", &p.child, &p.b, &p.s3);
    let id = p.a.raise(&grandchild, "deep-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
    assert_eq!(read["items"][0]["machine"], "machine-a");
    assert!(unread(&read).is_empty(), "{read}");
}

#[test]
fn a_pointer_cycle_does_not_loop() {
    let p = pair();
    let ap = prefix_of(&p.s3, &p.a, &p.top);
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    // A pointer under the child naming the top: the top's record names no
    // dispatcher, so it is ignored, and the walk ends.
    let body =
        p.s3.object(&pointer_key(&ap, &p.top, &bp, &p.child))
            .unwrap();
    p.s3.put(&pointer_key(&bp, &p.child, &ap, &p.top), &body);
    // Two anchors on B, each dispatched by the other's name: a real cycle
    // of records below the child.
    let x = p.b.child_of("x", &p.child, &p.b, &p.s3);
    let y = p.b.child_of("y", &x, &p.b, &p.s3);
    let bx = p.s3.object(&pointer_key(&bp, &p.child, &bp, &x)).unwrap();
    p.s3.put(&pointer_key(&bp, &y, &bp, &x), &bx);
    let id = p.b.raise(&y, "cycle-q", "person:owner");
    let read = p.a.fleet_read(&p.top);
    assert_eq!(identities(&read), vec![id], "{read}");
}

#[test]
fn the_single_forms_keep_their_shapes_and_neither_refuses() {
    let p = pair();
    let person = p.a.ok(&["decisions", "open", "--person", "owner"]);
    assert_eq!(person["person"], "owner");
    assert!(person["questions"].is_array());
    assert!(person.get("items").is_none());
    let at = p.a.ok(&["decisions", "open", "--at", &p.top]);
    assert_eq!(at["at"], p.top.as_str());
    assert!(at["questions"].is_array());
    assert!(at.get("items").is_none());
    let neither = p.a.run(&["decisions", "open"]);
    assert_eq!(neither.code, Some(2), "{}", neither.stderr);
}

#[test]
fn an_unknown_position_refuses_with_the_existing_message() {
    let p = pair();
    let out = p.a.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        "anchor-nowhere",
        "--format",
        "v1",
    ]);
    assert_ne!(out.code, Some(0));
    assert!(
        out.stdout
            .contains("no session or anchor named 'anchor-nowhere' in the local store"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
}

#[test]
fn with_the_bucket_unreachable_the_read_names_what_it_didnt_read() {
    let p = pair();
    p.b.raise(&p.child, "which-way", "person:owner");
    p.s3.fail_all(503);
    let read = p.a.fleet_read(&p.top);
    assert!(identities(&read).is_empty(), "{read}");
    let unread = unread(&read);
    assert!(!unread.is_empty(), "an empty read: {read}");
    assert!(
        unread
            .iter()
            .any(|u| u["part"].as_str().unwrap().contains(&p.top)),
        "{read}"
    );
    for u in unread {
        for field in ["machine", "part", "reason"] {
            assert!(
                u[field].as_str().is_some_and(|s| !s.is_empty()),
                "{field}: {u}"
            );
        }
    }
}
