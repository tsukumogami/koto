//! A successor's start-copy (issue 1052). `koto init <S> --continues <P>
//! --supersede` copies every accepted entry of P's reserved decision-copy
//! area into S, nested under P's name, writes
//! `koto/children-start-complete/<P-session-id>` in S, and clears the owed
//! mark `<koto root>/fleet/owed-start-copy/<S>` it wrote first. A copy
//! written for P once S exists goes to S. Until the completion marker is
//! there, `koto session needed` keeps P.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, and every variable koto reads an identity from
//! removed. The local backend puts every session under one workspace
//! prefix.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
];

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

const AREA: &str = "ctx/koto/children";

struct Env {
    _tmp: TempDir,
    root: PathBuf,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions", "account"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env { _tmp: tmp, root }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn ws(&self) -> String {
        self.root.join("ws").to_string_lossy().into_owned()
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.env("KOTO_TEST_ACCOUNT_HOME", self.root.join("account"));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let output = cmd.args(args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(args, &[])
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(
            out.code, 0,
            "expected success from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    /// A session `name`, dispatched by `by` when given.
    fn init(&self, name: &str, by: Option<&str>) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        if let Some(by) = by {
            args.extend_from_slice(&["--dispatched-by", by]);
        }
        self.ok(&args);
    }

    fn supersede_args(&self, succ: &str, pred: &str) -> Vec<String> {
        let template = self.root.join("work.md");
        [
            "init",
            succ,
            "--template",
            template.to_str().unwrap(),
            "--continues",
            pred,
            "--supersede",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    /// `koto init <succ> --continues <pred> --supersede`, as it ran.
    fn supersede_env(&self, succ: &str, pred: &str, env: &[(&str, &str)]) -> Out {
        let args = self.supersede_args(succ, pred);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_env(&args, env)
    }

    /// `koto init <succ> --continues <pred> --supersede`, which must pass.
    fn supersede(&self, succ: &str, pred: &str) -> Value {
        let out = self.supersede_env(succ, pred, &[]);
        assert_eq!(
            out.code, 0,
            "supersede failed\n{}\n{}",
            out.stdout, out.stderr
        );
        out.json()
    }

    /// Raise a question in `raiser` to `recipient`; its decision id.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient=session:{recipient}");
        let out = self
            .ok(&[
                "decisions",
                "record",
                raiser,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                &q,
                "--subject",
                &t,
                "--subject",
                &r,
                "--by",
                "session",
            ])
            .json();
        out["id"].as_str().unwrap().to_string()
    }

    fn moot(&self, raiser: &str, id: &str) {
        self.ok(&[
            "decisions",
            "moot",
            "--in",
            raiser,
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            raiser,
            id,
        ]);
    }

    fn session_id(&self, name: &str) -> String {
        let state = std::fs::read_to_string(
            self.sessions()
                .join(name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap();
        let header: Value = serde_json::from_str(state.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    /// The store's workspace prefix: the one directory under `holder`'s
    /// reserved area.
    fn prefix_in(&self, holder: &str) -> String {
        let dir = self.sessions().join(holder).join(AREA);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        names.remove(0)
    }

    /// The files in `holder`'s reserved area, by path.
    fn area(&self, holder: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        files(&self.sessions().join(holder).join(AREA))
    }

    /// The entries `holder` holds nested under `carrier`, as
    /// `<decider sid>/<id>`, and their bytes.
    fn nested(&self, holder: &str, carrier: &str) -> BTreeMap<String, Vec<u8>> {
        let root = self.sessions().join(holder).join(AREA);
        self.area(holder)
            .into_iter()
            .filter_map(|(p, bytes)| {
                let rel = p
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let parts: Vec<&str> = rel.split('/').collect();
                match parts.as_slice() {
                    [_, c, _, "carried", d, id] if *c == carrier => {
                        Some((format!("{d}/{id}"), bytes))
                    }
                    _ => None,
                }
            })
            .collect()
    }

    fn marker(&self, succ: &str, pred_sid: &str) -> PathBuf {
        self.sessions()
            .join(succ)
            .join("ctx/koto/children-start-complete")
            .join(pred_sid)
    }

    /// The start-copy owed record `init --supersede` writes in `pred`.
    fn record(&self, pred: &str) -> PathBuf {
        self.sessions().join(pred).join("ctx/koto/start-copy-owed")
    }

    fn owed_mark(&self, succ: &str) -> PathBuf {
        self.root.join("fleet/owed-start-copy").join(succ)
    }

    /// Write `succ`'s owed mark for `pred` back, as a crash before its
    /// removal leaves it.
    fn write_owed_mark(&self, succ: &str, pred: &str) {
        let body = serde_json::json!({
            "v": 1,
            "pred_prefix": self.prefix_in(pred),
            "pred": pred,
            "pred_session_id": self.session_id(pred),
            "successor_session_id": self.session_id(succ),
        });
        let path = self.owed_mark(succ);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    fn needed(&self) -> Out {
        self.run(&["session", "needed", "--owner-ended", &self.ws()])
    }
}

/// Every regular file under `dir`, by path.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

fn is_root() -> bool {
    std::fs::metadata("/proc/self")
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0)
        .unwrap_or(false)
}

/// `coord` dispatched `worker`, which raised `n` questions to it. Returns
/// the worker's session id and the question ids.
fn a_coordinator(env: &Env, n: usize) -> (String, Vec<String>) {
    env.init("coord", None);
    env.init("worker", Some("coord"));
    let ids = (0..n)
        .map(|i| env.raise("worker", &format!("q{i}"), "coord"))
        .collect();
    (env.session_id("worker"), ids)
}

/// The successor's area holds each of the predecessor's entries as an
/// envelope under the predecessor's name, `via` naming it and the bundle's
/// bytes the predecessor's file's bytes; the completion marker is written,
/// the owed mark is gone, and the successor lists the copies as accepted.
#[test]
fn init_supersede_copies_the_predecessors_area_as_envelopes() {
    let env = Env::new();
    let (wsid, ids) = a_coordinator(&env, 2);
    let csid = env.session_id("coord");
    let originals = env.area("coord");
    assert_eq!(originals.len(), 2, "{originals:?}");

    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["start_copy"]["entries"], 2, "{out}");
    assert_eq!(out["start_copy"]["written"], 2, "{out}");

    let nested = env.nested("coord-s2", "coord");
    assert_eq!(nested.len(), 2, "{nested:?}");
    for id in &ids {
        let bytes = &nested[&format!("{wsid}/{id}")];
        let envelope: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(envelope["via"][0]["name"], "coord", "{envelope}");
        assert_eq!(envelope["via"][0]["session_id"], csid.as_str());
        assert_eq!(envelope["via"].as_array().unwrap().len(), 1);
        let text = String::from_utf8(bytes.clone()).unwrap();
        let original = originals
            .iter()
            .find(|(p, _)| p.ends_with(id))
            .map(|(_, b)| String::from_utf8(b.clone()).unwrap())
            .unwrap();
        assert!(text.contains(&original), "the bundle isn't byte for byte");
    }
    // Every key is nested under the predecessor's own segments.
    let prefix = env.prefix_in("coord-s2");
    let dir = env.sessions().join("coord-s2").join(AREA).join(&prefix);
    assert!(dir.join("coord").join(&csid).join("carried").is_dir());

    assert!(env.marker("coord-s2", &csid).is_file());
    assert!(!env.owed_mark("coord-s2").exists());
    let doc = env
        .ok(&["decisions", "copies", "--in", "coord-s2", "--json"])
        .json();
    let accepted = doc["accepted"].as_array().unwrap();
    assert_eq!(accepted.len(), 2, "{doc}");
    for a in accepted {
        assert_eq!(a["decider"]["name"], "worker", "{a}");
    }
}

/// An entry the predecessor doesn't vouch for (its delivery link names
/// another session) isn't copied, and the rest are.
#[test]
fn init_supersede_skips_an_entry_its_pointer_doesnt_name() {
    let env = Env::new();
    env.init("coord", None);
    env.init("worker", Some("coord"));
    env.init("other", Some("coord"));
    env.raise("worker", "q1", "coord");
    env.raise("other", "q2", "coord");
    let wsid = env.session_id("worker");
    let osid = env.session_id("other");
    let prefix = env.prefix_in("coord");
    let link = env
        .sessions()
        .join("coord/ctx/koto/child-links")
        .join(&prefix)
        .join("worker")
        .join(&wsid);
    let mut body: Value = serde_json::from_slice(&std::fs::read(&link).unwrap()).unwrap();
    body["holder_session_id"] = Value::from("someone-else");
    std::fs::write(&link, serde_json::to_vec(&body).unwrap()).unwrap();

    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["start_copy"]["entries"], 1, "{out}");
    let nested = env.nested("coord-s2", "coord");
    assert_eq!(nested.len(), 1, "{nested:?}");
    assert!(nested.keys().all(|k| k.starts_with(&osid)), "{nested:?}");
}

/// The start-copy writes nothing in the predecessor: a re-run of init that
/// has the whole copy to put again leaves every file of the predecessor as
/// it was, and the first run changes only its log, its start-copy owed
/// record and its supersede marker there.
#[test]
fn init_supersede_changes_only_the_marker_and_log_in_the_predecessor() {
    let env = Env::new();
    a_coordinator(&env, 2);
    let coord = env.sessions().join("coord");
    let before = files(&coord);
    let csid = env.session_id("coord");
    env.supersede("coord-s2", "coord");
    let after = files(&coord);
    let changed: Vec<String> = after
        .iter()
        .filter(|(p, b)| before.get(*p) != Some(*b))
        .map(|(p, _)| {
            p.strip_prefix(&coord)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .chain(before.keys().filter(|p| !after.contains_key(*p)).map(|p| {
            p.strip_prefix(&coord)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        }))
        .filter(|p| !p.ends_with(".lock"))
        .collect();
    // The fence's log line, the owed record and the marker, and the
    // continued-by back-reference the create records beside the
    // predecessor: all written before the start-copy runs.
    let expected = [
        "ctx/koto/start-copy-owed",
        "ctx/koto/superseded-by",
        "koto-coord.state.jsonl",
    ];
    assert!(
        changed
            .iter()
            .all(|p| expected.contains(&p.as_str()) || p.starts_with("ctx/koto/continued-by/")),
        "{changed:?}"
    );

    // Owed again, with nothing in the successor: the re-run copies it all
    // and the predecessor is byte for byte what it was.
    std::fs::remove_dir_all(env.sessions().join("coord-s2").join(AREA)).unwrap();
    std::fs::remove_dir_all(env.sessions().join("coord-s2/ctx/koto/child-links")).unwrap();
    std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
    env.write_owed_mark("coord-s2", "coord");
    let fenced = files(&coord);
    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["start_copy"]["written"], 2, "{out}");
    assert_eq!(files(&coord), fenced);
}

/// A crash anywhere between the owed mark and its removal is finished by
/// running init again: only what is missing is put, what is there keeps
/// its bytes and its time, and the run ends with the marker and no mark.
#[test]
fn init_supersede_rerun_finishes_a_crashed_start_copy() {
    for state in ["mark only", "half the entries", "every entry", "marker"] {
        let env = Env::new();
        a_coordinator(&env, 4);
        let csid = env.session_id("coord");
        env.supersede("coord-s2", "coord");
        let s2 = env.sessions().join("coord-s2");
        let entries: Vec<PathBuf> = env.area("coord-s2").into_keys().collect();
        assert_eq!(entries.len(), 4);
        match state {
            "mark only" => {
                std::fs::remove_dir_all(s2.join(AREA)).unwrap();
                std::fs::remove_dir_all(s2.join("ctx/koto/child-links")).unwrap();
                std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
            }
            "half the entries" => {
                for p in &entries[2..] {
                    std::fs::remove_file(p).unwrap();
                }
                std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
            }
            "every entry" => std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap(),
            _ => {}
        }
        env.write_owed_mark("coord-s2", "coord");
        let survivors: BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> = env
            .area("coord-s2")
            .into_iter()
            .map(|(p, b)| {
                let t = std::fs::metadata(&p).unwrap().modified().unwrap();
                (p, (b, t))
            })
            .collect();

        let out = env.supersede("coord-s2", "coord");
        assert_eq!(out["outcome"], "unchanged", "{state}: {out}");
        let now = env.area("coord-s2");
        assert_eq!(now.len(), 4, "{state}: {now:?}");
        for (p, (bytes, time)) in &survivors {
            assert_eq!(&now[p], bytes, "{state}: {p:?} changed");
            let t = std::fs::metadata(p).unwrap().modified().unwrap();
            assert_eq!(&t, time, "{state}: {p:?} was written again");
        }
        let written = out["start_copy"]["written"].as_u64().unwrap() as usize;
        assert_eq!(written, 4 - survivors.len(), "{state}: {out}");
        // A run that found the copy already finished says so, rather than
        // reading as a copy of an empty area.
        let already = state == "marker";
        assert_eq!(
            out["start_copy"]["already_complete"]
                .as_bool()
                .unwrap_or(false),
            already,
            "{state}: {out}"
        );
        assert!(env.marker("coord-s2", &csid).is_file(), "{state}");
        assert!(!env.owed_mark("coord-s2").exists(), "{state}");
    }
}

/// Past the cap the start-copy is refused, naming the cap: no completion
/// marker, and the owed mark stays so the refusal stays visible. The test
/// seam lowers the cap to two entries.
#[test]
fn init_supersede_refuses_over_the_cap() {
    let env = Env::new();
    a_coordinator(&env, 3);
    let csid = env.session_id("coord");
    let out = env.supersede_env(
        "coord-s2",
        "coord",
        &[("KOTO_TEST_DECISIONS_FAULT", "start_copy_cap_small")],
    );
    assert_eq!(out.code, 3, "{}\n{}", out.stdout, out.stderr);
    let body: Value = serde_json::from_str(
        out.stdout
            .lines()
            .chain(out.stderr.lines())
            .find(|l| l.contains("start_copy_over_cap"))
            .unwrap_or_else(|| panic!("no refusal\n{}\n{}", out.stdout, out.stderr)),
    )
    .unwrap();
    assert_eq!(body["code"], "start_copy_over_cap");
    assert_eq!(body["cap"], 2);
    assert_eq!(body["entries"], 3);
    assert!(
        body["error"].as_str().unwrap().contains("cap of 2"),
        "{body}"
    );
    assert!(!env.marker("coord-s2", &csid).exists());
    assert!(env.owed_mark("coord-s2").is_file());
    assert!(env.area("coord-s2").is_empty());
}

/// The owed mark is written before anything is listed: with the
/// predecessor's area unreadable the listing fails, the command still
/// succeeds with the copy owed, the mark names the line, and the successor
/// holds no entry.
#[test]
fn init_supersede_writes_the_owed_mark_before_listing() {
    if is_root() {
        return;
    }
    let env = Env::new();
    a_coordinator(&env, 1);
    let area = env.sessions().join("coord").join(AREA);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = env.supersede_env("coord-s2", "coord", &[]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["start_copy"], "owed");
    assert!(out.stderr.contains("start-copy"), "{}", out.stderr);
    let mark: Value =
        serde_json::from_slice(&std::fs::read(env.owed_mark("coord-s2")).unwrap()).unwrap();
    assert_eq!(mark["pred"], "coord");
    assert_eq!(mark["pred_session_id"], env.session_id("coord").as_str());
    assert_eq!(
        mark["successor_session_id"],
        env.session_id("coord-s2").as_str()
    );
    assert!(env.area("coord-s2").is_empty());
}

/// When the owed signal can't be written, no mark is written either, and
/// the copy fails with it: nothing would record the copy as owed, so
/// `koto session needed` would clear `coord` with its entries never copied.
/// init refuses `start_copy_unrecorded`, exit 1, with `coord` fenced and
/// `coord-s2` created; the same command run again records and finishes the
/// copy. The test seam makes every write of the signal fail.
#[test]
fn init_supersede_refuses_a_start_copy_it_cant_record_and_a_rerun_finishes_it() {
    let env = Env::new();
    a_coordinator(&env, 2);
    let csid = env.session_id("coord");
    let out = env.supersede_env(
        "coord-s2",
        "coord",
        &[("KOTO_TEST_DECISIONS_FAULT", "start_copy_owed_unwritable")],
    );
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    let body = out.json();
    assert_eq!(body["code"], "start_copy_unrecorded", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Run the same command again"),
        "{body}"
    );
    assert!(out.stderr.contains("owed signal"), "{}", out.stderr);
    assert!(!env.marker("coord-s2", &csid).exists());
    assert!(!env.owed_mark("coord-s2").exists());
    assert!(env.area("coord-s2").is_empty());
    let signal = env
        .sessions()
        .join("coord-s2/ctx/koto/children-start-owed")
        .join(&csid);
    assert!(!signal.exists());

    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["outcome"], "unchanged", "{out}");
    assert_eq!(out["start_copy"]["entries"], 2, "{out}");
    assert_eq!(out["start_copy"]["written"], 2, "{out}");
    assert!(env.marker("coord-s2", &csid).is_file());
    assert!(signal.is_file());
    assert!(!env.owed_mark("coord-s2").exists());
    assert_eq!(env.area("coord-s2").len(), 2);
}

/// When the owed signal is written but the owed mark isn't, and the copy
/// fails with it, the copy is owed in `coord-s2` but queued nowhere: the
/// tick and `koto session ensure` act on the mark alone, so nothing would
/// finish it. init refuses `start_copy_unrecorded`, exit 1, rather than
/// exit 0 with the copy owed; the same command run again finishes it. The
/// test seam makes every write of the mark fail.
#[test]
fn init_supersede_refuses_a_start_copy_it_cant_queue_and_a_rerun_finishes_it() {
    let env = Env::new();
    a_coordinator(&env, 2);
    let csid = env.session_id("coord");
    let out = env.supersede_env(
        "coord-s2",
        "coord",
        &[("KOTO_TEST_DECISIONS_FAULT", "start_copy_mark_unwritable")],
    );
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    let body = out.json();
    assert_eq!(body["code"], "start_copy_unrecorded", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("queued for retry"), "{body}");
    assert!(message.contains("Run the same command again"), "{body}");
    assert!(
        out.stderr.contains("owed start-copy mark"),
        "{}",
        out.stderr
    );
    let signal = env
        .sessions()
        .join("coord-s2/ctx/koto/children-start-owed")
        .join(&csid);
    assert!(signal.is_file(), "the signal went in");
    assert!(!env.owed_mark("coord-s2").exists());
    assert!(!env.marker("coord-s2", &csid).exists());
    assert!(env.area("coord-s2").is_empty());

    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["outcome"], "unchanged", "{out}");
    assert_eq!(out["start_copy"]["entries"], 2, "{out}");
    assert_eq!(out["start_copy"]["written"], 2, "{out}");
    assert!(env.marker("coord-s2", &csid).is_file());
    assert!(!env.owed_mark("coord-s2").exists());
    assert_eq!(env.area("coord-s2").len(), 2);
}

/// `coord-s2` superseding `coord`, with four entries, left as a crash
/// after two puts leaves it: half the entries, no completion marker, the
/// owed mark. Returns `coord`'s session id.
fn a_half_done_start_copy(env: &Env) -> String {
    a_coordinator(env, 4);
    let csid = env.session_id("coord");
    env.supersede("coord-s2", "coord");
    let entries: Vec<PathBuf> = env.area("coord-s2").into_keys().collect();
    assert_eq!(entries.len(), 4);
    for p in &entries[2..] {
        std::fs::remove_file(p).unwrap();
    }
    std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
    env.write_owed_mark("coord-s2", "coord");
    csid
}

/// The successor's next tick finishes a start-copy init left owed.
#[test]
fn start_copy_tick_finishes_a_half_done_copy() {
    let env = Env::new();
    let csid = a_half_done_start_copy(&env);
    let out = env.ok(&["next", "coord-s2"]);
    assert!(!out.stderr.contains("start-copy"), "{}", out.stderr);
    assert_eq!(env.area("coord-s2").len(), 4);
    assert!(env.marker("coord-s2", &csid).is_file());
    assert!(!env.owed_mark("coord-s2").exists());
}

/// A tick whose start-copy fails again warns and still runs: the mark
/// stays for the next one.
#[test]
fn start_copy_tick_that_fails_warns_and_keeps_the_mark() {
    if is_root() {
        return;
    }
    let env = Env::new();
    a_half_done_start_copy(&env);
    let area = env.sessions().join("coord").join(AREA);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = env.run(&["next", "coord-s2"]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("start-copy"), "{}", out.stderr);
    assert!(env.owed_mark("coord-s2").is_file());
    assert_eq!(env.area("coord-s2").len(), 2);
}

/// `koto session ensure` finishes an owed start-copy of a successor that
/// reports to no one, which its walk alone never visits.
#[test]
fn start_copy_ensure_finishes_an_owed_copy() {
    let env = Env::new();
    let csid = a_half_done_start_copy(&env);
    let out = env.run(&["session", "ensure", "--owner-ended", &env.ws()]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    // One file per record: the four nested under the predecessor, and no
    // second copy of any at the worker's own position.
    assert_eq!(env.nested("coord-s2", "coord").len(), 4);
    assert_eq!(
        env.area("coord-s2").len(),
        4,
        "{:?}",
        env.area("coord-s2").keys()
    );
    assert!(env.marker("coord-s2", &csid).is_file());
    assert!(!env.owed_mark("coord-s2").exists());
}

/// The successor holds each of the worker's records nested under its
/// predecessor; ensure, which now sends the worker's copies to the
/// successor, writes no second copy of any at the worker's own position.
#[test]
fn ensure_writes_no_direct_copy_of_a_record_held_nested() {
    let env = Env::new();
    a_coordinator(&env, 3);
    env.supersede("coord-s2", "coord");
    for _ in 0..2 {
        let out = env.run(&["session", "ensure", "--owner-ended", &env.ws()]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        assert_eq!(env.nested("coord-s2", "coord").len(), 3);
        assert_eq!(
            env.area("coord-s2").len(),
            3,
            "{:?}",
            env.area("coord-s2").keys()
        );
    }
}

/// A record the start-copy didn't put under the predecessor is still a
/// gap: ensure writes it into the successor exactly once, and a second run
/// writes nothing.
#[test]
fn ensure_writes_a_record_missing_from_the_nested_copy_once() {
    let env = Env::new();
    let (wsid, ids) = a_coordinator(&env, 3);
    env.supersede("coord-s2", "coord");
    let prefix = env.prefix_in("coord-s2");
    let csid = env.session_id("coord");
    let gap = env
        .sessions()
        .join("coord-s2")
        .join(AREA)
        .join(&prefix)
        .join("coord")
        .join(&csid)
        .join("carried")
        .join(&wsid)
        .join(&ids[1]);
    std::fs::remove_file(&gap).unwrap();
    for _ in 0..2 {
        let out = env.run(&["session", "ensure", "--owner-ended", &env.ws()]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        let area = env.area("coord-s2");
        assert_eq!(area.len(), 3, "{:?}", area.keys());
        let direct: Vec<&PathBuf> = area
            .keys()
            .filter(|p| p.to_string_lossy().contains("/worker/"))
            .collect();
        assert_eq!(direct.len(), 1, "{direct:?}");
        assert!(direct[0].ends_with(&ids[1]), "{direct:?}");
    }
}

/// `coord` dispatched `worker`, which raised one question to it and mooted
/// it, so no item is open anywhere; `coord-s2` then superseded `coord`.
/// Returns `coord`'s session id.
fn a_settled_handover(env: &Env) -> String {
    env.init("coord", None);
    env.init("worker", Some("coord"));
    let id = env.raise("worker", "q1", "coord");
    env.moot("worker", &id);
    let csid = env.session_id("coord");
    env.supersede("coord-s2", "coord");
    csid
}

const KEPT: &str = "decision copies aren't copied into its successor coord-s2 yet";

/// The predecessor keeps the path while its successor lacks the completion
/// marker, and stops keeping it once the start-copy lands.
#[test]
fn session_needed_keeps_a_predecessor_until_its_start_copy_lands() {
    let env = Env::new();
    let csid = a_settled_handover(&env);
    let released = env.needed();
    assert!(!released.stdout.contains(KEPT), "{}", released.stdout);

    std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
    env.write_owed_mark("coord-s2", "coord");
    let before = files(&env.sessions());
    let kept = env.needed();
    assert_eq!(kept.code, 1, "{}\n{}", kept.stdout, kept.stderr);
    assert!(
        kept.stdout
            .contains(&format!("needed: session coord's {KEPT}")),
        "{}",
        kept.stdout
    );
    assert_eq!(files(&env.sessions()), before, "a read wrote something");

    env.ok(&["next", "coord-s2"]);
    let after = env.needed();
    assert!(!after.stdout.contains(KEPT), "{}", after.stdout);
}

/// A session no one superseded, and one whose marker names a successor
/// this host doesn't hold, with no owed record (as a koto with no
/// start-copy leaves it), aren't kept by the start-copy rule.
#[test]
fn session_needed_ignores_a_session_with_no_successor() {
    let env = Env::new();
    env.init("coord", None);
    let plain = env.needed();
    assert!(!plain.stdout.contains("successor"), "{}", plain.stdout);

    let env = Env::new();
    a_settled_handover(&env);
    std::fs::remove_dir_all(env.sessions().join("coord-s2")).unwrap();
    std::fs::remove_file(env.record("coord")).unwrap();
    let out = env.needed();
    assert!(!out.stdout.contains("successor"), "{}", out.stdout);
}

/// What can't be read is undecided: a successor whose header can't be
/// read, and a supersede marker that doesn't check out.
#[test]
fn session_needed_is_undecided_when_the_successor_cant_be_read() {
    let env = Env::new();
    let csid = a_settled_handover(&env);
    // A completion marker that isn't a regular file can't say the copy is
    // there.
    let complete = env.marker("coord-s2", &csid);
    std::fs::remove_file(&complete).unwrap();
    std::fs::create_dir(&complete).unwrap();
    let out = env.needed();
    std::fs::remove_dir(&complete).unwrap();
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(
        said.contains("whether session coord's decision copies are in its successor"),
        "{said}"
    );

    // With no owed record, the marker is what `coord` is judged by; one
    // that doesn't parse is undecided.
    std::fs::remove_file(env.record("coord")).unwrap();
    let marker = env.sessions().join("coord/ctx/koto/superseded-by");
    std::fs::write(&marker, b"{not json").unwrap();
    let out = env.needed();
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);

    // So is an owed record that doesn't parse.
    std::fs::write(env.record("coord"), b"{not json").unwrap();
    let out = env.needed();
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
}

/// `coord` dispatched `worker`, which raised one question to it and mooted
/// it, so no item is open anywhere. Returns `coord`'s session id.
fn a_settled_coordinator(env: &Env) -> String {
    env.init("coord", None);
    env.init("worker", Some("coord"));
    let id = env.raise("worker", "q1", "coord");
    env.moot("worker", &id);
    env.session_id("coord")
}

/// A line a koto from before the supersede marker made: the predecessor is
/// fenced with neither the owed record nor the marker, and the successor the
/// fence names exists under the fence's session id. That koto owed no copy,
/// so the predecessor isn't kept or left undecided.
#[test]
fn session_needed_clears_an_older_kotos_fence_whose_successor_exists() {
    let env = Env::new();
    a_settled_handover(&env);
    std::fs::remove_file(env.record("coord")).unwrap();
    std::fs::remove_file(env.sessions().join("coord/ctx/koto/superseded-by")).unwrap();
    let log = std::fs::read_to_string(env.sessions().join("coord/koto-coord.state.jsonl")).unwrap();
    assert!(log.contains("session_superseded"), "coord isn't fenced");
    let out = env.needed();
    assert_ne!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(!said.contains("successor"), "{said}");
    assert!(!said.contains("supersede"), "{said}");
}

/// A fence whose successor's name isn't one koto gives a session is
/// undecided, and nothing is looked up under that name: the answer is the
/// same whether or not a folder is there, and suggests no command.
#[test]
fn session_needed_looks_nothing_up_under_a_fence_name_that_isnt_a_sessions() {
    let env = Env::new();
    a_settled_handover(&env);
    std::fs::remove_file(env.record("coord")).unwrap();
    std::fs::remove_file(env.sessions().join("coord/ctx/koto/superseded-by")).unwrap();
    let path = env.sessions().join("coord/koto-coord.state.jsonl");
    let log = std::fs::read_to_string(&path).unwrap();
    let named = log.replace(r#""by":"coord-s2""#, r#""by":"../../outside""#);
    assert_ne!(named, log, "the fence names coord-s2");
    std::fs::write(&path, named).unwrap();

    let absent = env.needed();
    std::fs::create_dir_all(env.sessions().join("../../outside")).unwrap();
    let present = env.needed();
    for out in [&absent, &present] {
        assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
        assert!(
            out.stderr.contains("isn't a name koto gives a session"),
            "{}",
            out.stderr
        );
        assert!(!out.stderr.contains("koto init"), "{}", out.stderr);
    }
    assert_eq!(absent.stderr, present.stderr);
}

/// The `copies` ties `koto session replace coord-s2` refuses with, by area.
fn copies_ties(out: &Out) -> Vec<String> {
    let refusal: Value = serde_json::from_str(out.stdout.trim())
        .or_else(|_| serde_json::from_str(out.stderr.lines().last().unwrap_or_default()))
        .unwrap_or_else(|_| panic!("no refusal object:\n{}\n{}", out.stdout, out.stderr));
    let error = refusal.get("error").unwrap_or(&refusal);
    error["ties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["kind"] == "copies")
        .map(|t| t["area"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Every file under `dir`, moved to the same place under `aside`.
fn move_aside(dir: &Path, aside: &Path) {
    if dir.exists() {
        std::fs::create_dir_all(aside.parent().unwrap()).unwrap();
        std::fs::rename(dir, aside).unwrap();
    }
}

/// A replace carries none of the areas a start-copy writes, so it refuses a
/// session holding any of them (`replace_not_alone`, a `copies` tie naming
/// the area) and writes nothing: the owed signal, the completion marker and
/// the children's area each refuse alone. With none held the replace goes
/// ahead, and `needed` follows the successor through it: the new session
/// has its own id and lists the old one in `absorbed`, so a line an older
/// koto made, fenced with no marker or record, still clears instead of
/// reading undecided.
#[test]
fn session_replace_refuses_a_session_holding_start_copy_state() {
    let env = Env::new();
    let csid = a_settled_handover(&env);
    let ctx = env.sessions().join("coord-s2/ctx/koto");
    let aside = env.sessions().join("../aside");
    let complete = ctx.join("children-start-complete");
    let owed = ctx.join("children-start-owed");
    let children = ctx.join("children");
    assert!(env.marker("coord-s2", &csid).is_file());
    move_aside(&complete, &aside.join("complete"));
    move_aside(&owed, &aside.join("owed"));
    move_aside(&children, &aside.join("children"));

    let refuse = |area: &str| {
        let log = env.sessions().join("coord-s2/koto-coord-s2.state.jsonl");
        let before = std::fs::read(&log).unwrap();
        let out = env.run(&["session", "replace", "coord-s2"]);
        assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
        assert!(
            out.stdout.contains("replace_not_alone") || out.stderr.contains("replace_not_alone")
        );
        assert_eq!(copies_ties(&out), [area], "{}\n{}", out.stdout, out.stderr);
        assert_eq!(std::fs::read(&log).unwrap(), before, "the replace wrote");
    };

    std::fs::create_dir_all(&complete).unwrap();
    std::fs::write(complete.join(&csid), b"{}").unwrap();
    refuse("koto/children-start-complete");
    std::fs::remove_dir_all(&complete).unwrap();

    std::fs::create_dir_all(&owed).unwrap();
    std::fs::write(owed.join(&csid), b"{}").unwrap();
    refuse("koto/children-start-owed");
    std::fs::remove_dir_all(&owed).unwrap();

    std::fs::create_dir_all(children.join("p/coord")).unwrap();
    std::fs::write(children.join("p/coord/entry"), b"{}").unwrap();
    refuse("koto/children");
    std::fs::remove_dir_all(&children).unwrap();

    // None held: the line an older koto made, with the owed record and the
    // marker gone too.
    std::fs::remove_file(env.record("coord")).unwrap();
    std::fs::remove_file(env.sessions().join("coord/ctx/koto/superseded-by")).unwrap();
    let old = env.session_id("coord-s2");
    let out = env.run(&["session", "replace", "coord-s2"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let new = env.session_id("coord-s2");
    assert_ne!(new, old, "replace kept the id");

    // `coord` neither waits on its copy nor reads as a supersede that
    // stopped. The replaced copy, `coord-s2_r1`, is removed first, as a
    // prune of it would: while it is there, `needed` is undecided on its own
    // account (it refuses a replaced session's areas), before this read.
    std::fs::remove_dir_all(env.sessions().join("coord-s2_r1")).unwrap();
    let out = env.needed();
    let said = format!("{}{}", out.stdout, out.stderr);
    assert_ne!(out.code, 2, "{said}");
    assert!(!kept_for_the_copy(&out), "{said}");
    assert!(!said.contains("supersede"), "{said}");
    assert!(!said.contains("session coord's"), "{said}");
}

/// Whether `out` says `coord` is kept for its start-copy.
fn kept_for_the_copy(out: &Out) -> bool {
    out.code == 1
        && out
            .stdout
            .contains(&format!("needed: session coord's {KEPT}"))
}

/// A crash after the owed record and the marker and before the successor
/// exists keeps the predecessor: the record says its copies are owed, and a
/// successor that doesn't exist can't hold them. The same command run again
/// creates the successor and finishes the copy, and the predecessor is
/// released once the completion marker is there. The sessions directory,
/// read-only, stops the create where a crash would.
#[test]
fn session_needed_keeps_a_predecessor_whose_successor_isnt_created_yet() {
    if is_root() {
        return;
    }
    let env = Env::new();
    let csid = a_settled_coordinator(&env);
    let sessions = env.sessions();
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = env.supersede_env("coord-s2", "coord", &[]);
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(env.record("coord").is_file(), "no owed record");
    assert!(env
        .sessions()
        .join("coord/ctx/koto/superseded-by")
        .is_file());
    assert!(!env.sessions().join("coord-s2").exists());
    let record: Value =
        serde_json::from_slice(&std::fs::read(env.record("coord")).unwrap()).unwrap();
    assert_eq!(record["successor"]["name"], "coord-s2");

    let kept = env.needed();
    assert!(kept_for_the_copy(&kept), "{}\n{}", kept.stdout, kept.stderr);

    let out = env.supersede("coord-s2", "coord");
    assert_eq!(out["outcome"], "unchanged", "{out}");
    assert_eq!(
        record["successor"]["id"],
        env.session_id("coord-s2").as_str()
    );
    assert!(env.marker("coord-s2", &csid).is_file());
    let released = env.needed();
    assert!(
        !released.stdout.contains(KEPT),
        "{}\n{}",
        released.stdout,
        released.stderr
    );
}

/// A re-run over a fenced predecessor whose marker has no owed record
/// beside it (a run stopped before the record, or made by a koto that wrote
/// none) writes the record while the copy isn't complete, so the
/// predecessor is kept until it is, even with no owed signal in the
/// successor. Here the re-run's copy can't read the predecessor's area, so
/// it stays owed; the successor's next tick finishes it.
#[test]
fn init_supersede_rerun_writes_a_missing_owed_record() {
    if is_root() {
        return;
    }
    let env = Env::new();
    let csid = a_settled_coordinator(&env);
    env.supersede("coord-s2", "coord");
    let s2 = env.sessions().join("coord-s2");
    std::fs::remove_dir_all(s2.join(AREA)).unwrap();
    std::fs::remove_dir_all(s2.join("ctx/koto/child-links")).unwrap();
    std::fs::remove_dir_all(s2.join("ctx/koto/children-start-owed")).unwrap();
    std::fs::remove_file(env.marker("coord-s2", &csid)).unwrap();
    std::fs::remove_file(env.record("coord")).unwrap();
    // As a koto with no record leaves it: nothing keeps `coord`.
    let before = env.needed();
    assert!(!before.stdout.contains(KEPT), "{}", before.stdout);

    let area = env.sessions().join("coord").join(AREA);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = env.supersede_env("coord-s2", "coord", &[]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["start_copy"], "owed");
    let record: Value =
        serde_json::from_slice(&std::fs::read(env.record("coord")).unwrap()).unwrap();
    assert_eq!(record["successor"]["name"], "coord-s2");
    assert_eq!(
        record["successor"]["id"],
        env.session_id("coord-s2").as_str()
    );
    let kept = env.needed();
    assert!(kept_for_the_copy(&kept), "{}\n{}", kept.stdout, kept.stderr);

    env.ok(&["next", "coord-s2"]);
    assert!(env.marker("coord-s2", &csid).is_file());
    let released = env.needed();
    assert!(!released.stdout.contains(KEPT), "{}", released.stdout);
}

/// A run whose owed signal couldn't be written (the test seam fails every
/// write of it) no longer leaves the predecessor clear: its owed record
/// went in before the marker, so `koto session needed` keeps it while the
/// successor holds no completion marker and no signal. The signal comes
/// before the owed mark, so with it failed the copy isn't queued and init
/// refuses `start_copy_unrecorded`; the same command run again finishes the
/// copy and releases the predecessor.
#[test]
fn session_needed_keeps_a_predecessor_whose_owed_signal_failed() {
    let env = Env::new();
    let csid = a_settled_coordinator(&env);
    let out = env.supersede_env(
        "coord-s2",
        "coord",
        &[("KOTO_TEST_DECISIONS_FAULT", "start_copy_owed_unwritable")],
    );
    assert_eq!(out.code, 1, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["code"], "start_copy_unrecorded");
    let signal = env
        .sessions()
        .join("coord-s2/ctx/koto/children-start-owed")
        .join(&csid);
    assert!(!signal.exists());
    assert!(env.record("coord").is_file());
    let kept = env.needed();
    assert!(kept_for_the_copy(&kept), "{}\n{}", kept.stdout, kept.stderr);

    env.supersede("coord-s2", "coord");
    assert!(env.marker("coord-s2", &csid).is_file());
    let released = env.needed();
    assert!(!released.stdout.contains(KEPT), "{}", released.stdout);
}

/// An owed record that can't be written refuses `persistence_error`, exit
/// 3, with the predecessor fenced and neither its marker nor the successor
/// written. `koto session needed` can't release a predecessor fenced with
/// neither record nor marker: it is undecided, exit 2, and the line names
/// the command to run again. That run writes both; here its copy can't read
/// the predecessor's area, so the copy stays owed and the predecessor kept
/// until the successor's next tick finishes it, and then it is released.
#[test]
fn init_supersede_refuses_an_owed_record_it_cant_write() {
    if is_root() {
        return;
    }
    let env = Env::new();
    let csid = a_settled_coordinator(&env);
    let out = env.supersede_env(
        "coord-s2",
        "coord",
        &[("KOTO_TEST_DECISIONS_FAULT", "start_copy_record_unwritable")],
    );
    assert_eq!(out.code, 3, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["code"], "persistence_error");
    assert!(!env.record("coord").exists());
    assert!(!env.sessions().join("coord/ctx/koto/superseded-by").exists());
    assert!(!env.sessions().join("coord-s2").exists());
    let log = std::fs::read_to_string(env.sessions().join("coord/koto-coord.state.jsonl")).unwrap();
    assert!(log.contains("session_superseded"), "coord isn't fenced");

    let stopped = env.needed();
    assert_eq!(stopped.code, 2, "{}\n{}", stopped.stdout, stopped.stderr);
    let said = format!("{}{}", stopped.stdout, stopped.stderr);
    assert!(
        said.contains("koto init coord-s2 --continues coord --supersede again"),
        "{said}"
    );

    let area = env.sessions().join("coord").join(AREA);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = env.supersede_env("coord-s2", "coord", &[]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let body = out.json();
    assert_eq!(body["outcome"], "unchanged", "{body}");
    assert_eq!(body["marker"], "written", "{body}");
    assert_eq!(body["start_copy"], "owed", "{body}");
    assert!(env.record("coord").is_file());
    let kept = env.needed();
    assert!(kept_for_the_copy(&kept), "{}\n{}", kept.stdout, kept.stderr);

    env.ok(&["next", "coord-s2"]);
    assert!(env.marker("coord-s2", &csid).is_file());
    let released = env.needed();
    assert!(!released.stdout.contains(KEPT), "{}", released.stdout);
    assert_ne!(released.code, 2, "{}\n{}", released.stdout, released.stderr);
}

/// `coord-s2`'s own start-copy is left owed when `coord-s3` supersedes it:
/// `coord-s3`'s start-copy waits, owed and with no completion marker, so
/// `coord-s2` is kept. One `koto session ensure` then finishes both, oldest
/// first, and `coord-s3` holds `coord`'s entry nested under `coord-s2`.
#[test]
fn start_copy_waits_for_an_owed_predecessor_copy_and_ensure_finishes_the_line() {
    if is_root() {
        return;
    }
    let env = Env::new();
    let (wsid, ids) = a_coordinator(&env, 1);
    let area = env.sessions().join("coord").join(AREA);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = env.supersede_env("coord-s2", "coord", &[]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["start_copy"], "owed");
    let s2sid = env.session_id("coord-s2");

    let out = env.supersede_env("coord-s3", "coord-s2", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["start_copy"], "owed");
    assert!(out.stderr.contains("coord-s2"), "{}", out.stderr);
    assert!(!env.marker("coord-s3", &s2sid).exists());
    assert!(env.owed_mark("coord-s3").is_file());
    assert!(env.area("coord-s3").is_empty());
    let kept = env.needed();
    assert_eq!(kept.code, 1, "{}\n{}", kept.stdout, kept.stderr);

    let out = env.run(&["session", "ensure", "--owner-ended", &env.ws()]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(env.marker("coord-s2", &env.session_id("coord")).is_file());
    assert!(env.marker("coord-s3", &s2sid).is_file());
    assert!(!env.owed_mark("coord-s2").exists());
    assert!(!env.owed_mark("coord-s3").exists());
    let nested = env.nested("coord-s3", "coord-s2");
    assert_eq!(nested.len(), 1, "{nested:?}");
    let first: Value = serde_json::from_slice(&nested[&format!("{wsid}/{}", ids[0])]).unwrap();
    let names: Vec<&str> = first["via"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["coord-s2", "coord"]);
}

/// A line made by a koto with no start-copy: `coord` holds no owed record
/// and `coord-s2` neither an owed signal nor a completion marker for
/// `coord`. `koto session needed` doesn't keep `coord` for it, and
/// `coord-s3`'s start-copy doesn't wait on it: it finishes and writes its
/// completion marker.
#[test]
fn start_copy_and_needed_pass_a_line_never_owed_a_copy() {
    let env = Env::new();
    let csid = a_settled_handover(&env);
    let ctx = env.sessions().join("coord-s2").join("ctx/koto");
    assert!(ctx.join("children-start-owed").join(&csid).is_file());
    std::fs::remove_dir_all(ctx.join("children-start-owed")).unwrap();
    std::fs::remove_dir_all(ctx.join("children-start-complete")).unwrap();
    std::fs::remove_file(env.record("coord")).unwrap();
    let out = env.needed();
    assert!(
        !out.stdout.contains("aren't copied into its successor"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );

    let s2sid = env.session_id("coord-s2");
    let out = env.supersede("coord-s3", "coord-s2");
    assert!(out["start_copy"].is_object(), "{out}");
    assert!(env.marker("coord-s3", &s2sid).is_file());
    assert!(!env.owed_mark("coord-s3").exists());
}

/// A line of three runs: `coord-s3`'s area lists the copies first written
/// into `coord` and into `coord-s2`, every one nested under `coord-s2`,
/// the nearest predecessor, with flat keys; `coord`'s carry `via` both.
#[test]
fn start_copy_three_run_line_reaches_s3() {
    let env = Env::new();
    let (wsid, ids) = a_coordinator(&env, 1);
    env.supersede("coord-s2", "coord");
    env.init("worker2", Some("coord-s2"));
    let id2 = env.raise("worker2", "q2", "coord-s2");
    let w2sid = env.session_id("worker2");
    env.supersede("coord-s3", "coord-s2");

    let nested = env.nested("coord-s3", "coord-s2");
    assert_eq!(nested.len(), 2, "{nested:?}");
    let first: Value = serde_json::from_slice(&nested[&format!("{wsid}/{}", ids[0])]).unwrap();
    let names: Vec<&str> = first["via"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["coord-s2", "coord"]);
    let second: Value = serde_json::from_slice(&nested[&format!("{w2sid}/{id2}")]).unwrap();
    assert_eq!(second["via"].as_array().unwrap().len(), 1);
    for p in env.area("coord-s3").keys() {
        let text = p.to_string_lossy().into_owned();
        assert_eq!(text.matches("/carried/").count(), 1, "nested: {text}");
    }
    let doc = env
        .ok(&["decisions", "copies", "--in", "coord-s3", "--json"])
        .json();
    let mut deciders: Vec<&str> = doc["accepted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["decider"]["name"].as_str().unwrap())
        .collect();
    deciders.sort();
    assert_eq!(deciders, vec!["worker", "worker2"], "{doc}");
}
