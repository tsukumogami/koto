//! What `koto session prune` and `koto session cleanup` remove of what a
//! replace leaves behind (DESIGN-session-replace.md, Decision 3's deletion
//! rule and Decision 1's tombstone), through the real binary.
//!
//! The cloud cases run against an in-process stand-in bucket
//! (`support/fake_s3.rs`), the local ones on the local backend. Every koto
//! process runs under a scratch `HOME`, `KOTO_HOME`, `KOTO_WORKFLOWS_DIR` and
//! cache inside the test's temporary directory, with every inherited `KOTO_*`
//! variable removed, so nothing reaches a real store, a real bucket or the
//! real Claude projects folder.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use fake_s3::FakeS3;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: replace-prune
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: middle
        when:
          go: "yes"
  middle:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## middle

Middle.

## done

Done.
"#;

const BUCKET: &str = "koto-replace-prune";
const FLOOR_KEY: &str = "koto-floor.v1.0.1.0";
const FLOOR: &str = "0.1.0";
const PACKS_MARKER: &str = "ctx/koto/packs/replaced";

fn text(out: &std::process::Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn parse(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        let t = String::from_utf8_lossy(&out.stdout);
        t.lines()
            .last()
            .and_then(|l| l.find('{').and_then(|i| serde_json::from_str(&l[i..]).ok()))
            .unwrap_or_else(|| panic!("no JSON: {}", text(out)))
    })
}

fn prefix_of(dir: &Path) -> String {
    hex::encode(Sha256::digest(dir.to_string_lossy().as_bytes()))[..16].to_string()
}

fn synthetic(sid: &str) -> String {
    hex::encode(Sha256::digest(sid.as_bytes()))[..16].to_string()
}

// ---------------------------------------------------------------- cloud

struct Cloud {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    w: PathBuf,
    template: PathBuf,
}

impl Cloud {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let w = root.join("w");
        for d in ["w", "home", "koto-home", "cache", "workflows"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("koto-home/config.toml"),
            "[session]\nbackend = \"cloud\"\n\n[machine]\nid = \"host1000\"\n",
        )
        .unwrap();
        let template = root.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let c = Cloud {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            w,
            template,
        };
        c.s3.put(FLOOR_KEY, b"{}");
        c.s3.set_last_modified(FLOOR_KEY, SystemTime::now() - Duration::from_secs(3600));
        let out = c.run(&["session", "dir"]);
        assert!(out.status.success(), "{}", text(&out));
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(resolved, c.root.join("koto-home"));
        c
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.w)
            .env("HOME", self.root.join("home"))
            .env("KOTO_HOME", self.root.join("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", self.root.join("workflows"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .env("KOTO_TEST_REPLACE_FLOOR", FLOOR)
            .env("KOTO_RETENTION_IDLE_PERIOD", "1h")
            .env("KOTO_RETENTION_STALE_AFTER", "2h")
            .timeout(Duration::from_secs(120));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.run(args);
        assert!(out.status.success(), "koto {args:?}: {}", text(&out));
        out
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    fn advance(&self, name: &str) {
        self.ok(&[
            "next",
            name,
            "--no-cleanup",
            "--with-data",
            r#"{"go":"yes"}"#,
        ]);
    }

    fn add(&self, name: &str, key: &str, value: &str) {
        let out = self
            .cmd()
            .args(["context", "add", name, key])
            .write_stdin(value.to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }

    fn get(&self, name: &str, key: &str) -> String {
        String::from_utf8(self.ok(&["context", "get", name, key]).stdout).unwrap()
    }

    fn state(&self, name: &str) -> String {
        parse(&self.ok(&["status", name]))["current_state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// `koto session replace <args>`; the successor's id.
    fn replaced(&self, args: &[&str]) -> String {
        let mut all = vec!["session", "replace"];
        all.extend_from_slice(args);
        let out = self.run(&all);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        parse(&out)["successor"]["id"].as_str().unwrap().to_string()
    }

    /// `koto session prune` with `retention.keep` at `keep` and `args`.
    fn prune(&self, keep: &str, args: &[&str]) -> std::process::Output {
        let mut all = vec!["session", "prune"];
        all.extend_from_slice(args);
        self.cmd()
            .args(&all)
            .env("KOTO_RETENTION_KEEP", keep)
            .output()
            .unwrap()
    }

    fn pruned(&self, keep: &str) -> Value {
        let out = self.prune(keep, &["--apply", "--all", "--confirm-short-retention"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        parse(&out)
    }

    fn p(&self) -> String {
        prefix_of(&self.w)
    }

    fn log_key(prefix: &str, name: &str) -> String {
        format!("{prefix}/{name}/koto-{name}.state.jsonl")
    }

    fn lines(&self, key: &str) -> Vec<Value> {
        let bytes = self.s3.object(key).unwrap_or_else(|| panic!("no {key}"));
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn id_at(&self, prefix: &str, name: &str) -> String {
        self.lines(&Self::log_key(prefix, name))[0]["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn last_seq(&self, prefix: &str, name: &str) -> u64 {
        self.lines(&Self::log_key(prefix, name))
            .iter()
            .filter_map(|e| e["seq"].as_u64())
            .max()
            .unwrap()
    }

    /// The keys under `<prefix>/<name>/`, relative to it.
    fn place(&self, prefix: &str, name: &str) -> Vec<String> {
        let at = format!("{prefix}/{name}/");
        let mut keys: Vec<String> = self
            .s3
            .keys_under(&at)
            .into_iter()
            .map(|k| k[at.len()..].to_string())
            .collect();
        keys.sort();
        keys
    }

    fn tombstone(name: &str) -> Vec<String> {
        let mut keys = vec![PACKS_MARKER.to_string(), format!("koto-{name}.state.jsonl")];
        keys.sort();
        keys
    }

    fn bucket(&self) -> Vec<(String, Vec<u8>)> {
        let mut keys = self.s3.keys();
        keys.retain(|k| !k.starts_with("koto-floor."));
        keys.sort();
        keys.into_iter()
            .map(|k| {
                let b = self.s3.object(&k).unwrap_or_default();
                (k, b)
            })
            .collect()
    }

    /// Put an attempt record beside `n` at P, in the shape a replace
    /// writes.
    #[allow(clippy::too_many_arguments)]
    fn plant_record(
        &self,
        key_sid: &str,
        sid: &str,
        source_id: &str,
        target: &str,
        place: (&str, &str),
        through_seq: u64,
    ) -> String {
        let key = format!("{}/n/replace/{key_sid}.json", self.p());
        let body = json!({
            "v": 1,
            "sid": sid,
            "source": "n",
            "source_prefix": self.p(),
            "source_id": source_id,
            "target": target,
            "place": {"prefix": place.0, "name": place.1},
            "machine": "host1000",
            "actor": {},
            "at": "2026-01-01T00:00:00.000Z",
            "through_seq": through_seq,
            "events_sha256": "",
            "options": "",
            "restart": false,
            "claim": false,
            "place_clean": true,
        });
        self.s3.put(&key, &serde_json::to_vec(&body).unwrap());
        key
    }

    /// A pending log at `<prefix>/<name>/`, with a part beside it.
    fn plant_pending(&self, prefix: &str, name: &str, sid: &str, root: Value) {
        let header = json!({
            "schema_version": 2,
            "session_id": sid,
            "workflow": name,
            "root": root,
        });
        let mut log = serde_json::to_vec(&header).unwrap();
        log.push(b'\n');
        self.s3.put(&Self::log_key(prefix, name), &log);
        self.s3
            .put(&format!("{prefix}/{name}/ctx/notes/a"), b"theirs");
    }
}

fn uuid(n: u8) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

/// A replaced place past retention keeps exactly its tombstone, the name
/// index entry stays, the successor is untouched, and a second prune costs
/// one listing of the place and deletes nothing.
#[test]
fn a_replaced_place_past_retention_is_cut_to_its_tombstone_once() {
    let c = Cloud::new();
    c.init("n");
    c.advance("n");
    c.add("n", "notes/a", "alpha");
    let p = c.p();
    let new_id = c.replaced(&["n"]);
    let pp = synthetic(&new_id);
    assert!(c.place(&p, "n").len() > 2, "{:?}", c.place(&p, "n"));
    let successor = c.place(&pp, "n");
    std::thread::sleep(Duration::from_millis(1100));

    // The preview names the place and sends no request to it.
    c.s3.clear_requests();
    let out = c.prune("1s", &["--all"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let preview = parse(&out);
    let at = format!("{p}/n/");
    assert!(
        !c.s3.requests().iter().any(|r| r.key.starts_with(&at)
            || r.list_prefix.as_deref().is_some_and(|l| l.starts_with(&at))),
        "{:#?}",
        c.s3.requests()
    );
    let named = preview["tombstones"].as_array().expect("tombstones");
    assert_eq!(named.len(), 1, "{preview:#}");
    assert_eq!(named[0]["prefix"], p.as_str(), "{preview:#}");
    assert_eq!(named[0]["successor_id"], new_id.as_str(), "{preview:#}");

    // The plan cuts the place it named.
    let token = preview["plan"].as_str().unwrap().to_string();
    let out = c.prune("1s", &["--apply", "--plan", &token]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let v = parse(&out);
    assert_eq!(v["tombstones"][0]["outcome"], "stripped", "{v:#}");
    assert_eq!(c.place(&p, "n"), Cloud::tombstone("n"));
    assert!(c
        .lines(&Cloud::log_key(&p, "n"))
        .iter()
        .any(|e| e["type"] == "session_superseded"));
    assert!(
        c.s3.keys()
            .iter()
            .any(|k| k.starts_with("koto-names/") && k.ends_with(&pp)),
        "{:#?}",
        c.s3.keys()
    );
    assert_eq!(c.place(&pp, "n"), successor);
    assert_eq!(c.state("n"), "middle");
    assert_eq!(c.get("n", "notes/a"), "alpha");

    // Already cut: one listing, nothing deleted.
    c.s3.clear_requests();
    let v = c.pruned("1s");
    assert_eq!(v["tombstones"][0]["outcome"], "tombstone", "{v:#}");
    let at_place: Vec<_> = c
        .s3
        .requests()
        .into_iter()
        .filter(|r| {
            r.key.starts_with(&at) || r.list_prefix.as_deref().is_some_and(|l| l.starts_with(&at))
        })
        .collect();
    assert_eq!(at_place.len(), 1, "{at_place:#?}");
    assert!(at_place[0].list_prefix.is_some(), "{at_place:#?}");
    assert!(
        !c.s3.requests().iter().any(|r| r.method == "DELETE"),
        "{:#?}",
        c.s3.requests()
    );
}

/// A long-lived successor: after three replaces that keep the name, the
/// live session is finished but inside retention, and every place it
/// absorbed is past it. One prune keeps the live session and leaves only
/// tombstones at every older place.
#[test]
fn a_live_session_inside_retention_still_has_its_older_places_cut() {
    let c = Cloud::new();
    c.init("n");
    c.add("n", "notes/a", "alpha");
    let mut places = vec![(c.p(), c.id_at(&c.p(), "n"))];
    for _ in 0..3 {
        let id = c.replaced(&["n"]);
        places.push((synthetic(&id), id));
    }
    let (live_prefix, live_id) = places.pop().unwrap();
    std::thread::sleep(Duration::from_millis(3100));
    c.advance("n");
    c.advance("n");
    assert_eq!(c.state("n"), "done");
    let live = c.place(&live_prefix, "n");

    let v = c.pruned("2s");
    assert!(
        v["kept"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["name"] == "n"),
        "{v:#}"
    );
    let cut = v["tombstones"].as_array().expect("tombstones");
    assert_eq!(cut.len(), 3, "{v:#}");
    for (i, (prefix, id)) in places.iter().enumerate() {
        assert_eq!(c.place(prefix, "n"), Cloud::tombstone("n"), "place {i}");
        let entry = cut.iter().find(|e| e["session_id"] == id.as_str()).unwrap();
        assert_eq!(entry["outcome"], "stripped", "{v:#}");
    }
    assert_eq!(c.place(&live_prefix, "n"), live);
    assert_eq!(c.id_at(&live_prefix, "n"), live_id);
    assert_eq!(c.get("n", "notes/a"), "alpha");
}

/// A pending pair (sealed source, successor not yet released) is never
/// touched, by prune or by cleanup.
#[test]
fn a_pending_pair_is_left_alone_by_prune_and_cleanup() {
    let c = Cloud::new();
    c.init("n");
    c.advance("n");
    c.advance("n");
    let out = c
        .cmd()
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let before = c.bucket();
    std::thread::sleep(Duration::from_millis(1100));
    let out = c.prune("1s", &["--apply", "--all", "--confirm-short-retention"]);
    assert!(out.status.code().is_some(), "{}", text(&out));
    assert_eq!(c.bucket(), before, "{}", text(&out));
    let out = c.run(&["session", "cleanup", "n", "--force"]);
    assert!(out.status.code().is_some(), "{}", text(&out));
    assert_eq!(c.bucket(), before, "{}", text(&out));
}

/// An attempt cut behind the source's last event goes with the source,
/// place and all.
#[test]
fn an_attempt_cut_behind_the_last_event_goes_with_its_source() {
    let c = Cloud::new();
    c.init("n");
    let out = c
        .cmd()
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-pending")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let p = c.p();
    let records = c.s3.keys_under(&format!("{p}/n/replace/"));
    assert_eq!(records.len(), 1, "{records:?}");
    let sid = records[0]
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".json")
        .to_string();
    assert!(!c.place(&synthetic(&sid), "n").is_empty());
    c.advance("n");
    c.advance("n");
    std::thread::sleep(Duration::from_millis(1100));
    let v = c.pruned("1s");
    assert!(
        v["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "n"),
        "{v:#}"
    );
    assert!(c.place(&p, "n").is_empty(), "{:?}", c.place(&p, "n"));
    assert!(c.place(&synthetic(&sid), "n").is_empty());
}

/// An attempt cut at the source's last event may still seal: prune keeps
/// the source for it, and cleanup, which takes the source away, removes it.
#[test]
fn an_attempt_at_the_last_event_keeps_the_source_from_prune_but_not_from_cleanup() {
    let c = Cloud::new();
    c.init("n");
    c.advance("n");
    c.advance("n");
    let p = c.p();
    let sid = uuid(1);
    let record = c.plant_record(
        &sid,
        &sid,
        &c.id_at(&p, "n"),
        "n",
        (&synthetic(&sid), "n"),
        c.last_seq(&p, "n"),
    );
    std::thread::sleep(Duration::from_millis(1100));
    let out = c.prune("1s", &["--apply", "--all", "--confirm-short-retention"]);
    let v = parse(&out);
    let skipped = v["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|s| s["name"] == "n" && s["reason"].as_str().unwrap().contains("hasn't finished")),
        "{v:#}"
    );
    assert!(c.s3.object(&record).is_some());
    assert!(c.place(&p, "n").len() > 1);

    c.ok(&["session", "cleanup", "n"]);
    assert!(c.place(&p, "n").is_empty(), "{:?}", c.place(&p, "n"));
}

/// The sealing attempt's own record, still there after its successor was
/// released, goes when the place is cut; the successor stays whole.
#[test]
fn the_seals_own_record_goes_once_its_successor_is_released() {
    let c = Cloud::new();
    c.init("n");
    let p = c.p();
    let old_id = c.id_at(&p, "n");
    let new_id = c.replaced(&["n"]);
    let pp = synthetic(&new_id);
    let record = c.plant_record(&new_id, &new_id, &old_id, "n", (&pp, "n"), 0);
    let successor = c.place(&pp, "n");
    std::thread::sleep(Duration::from_millis(1100));
    let v = c.pruned("1s");
    assert_eq!(v["tombstones"][0]["outcome"], "stripped", "{v:#}");
    assert!(c.s3.object(&record).is_none());
    assert_eq!(c.place(&p, "n"), Cloud::tombstone("n"));
    assert_eq!(c.place(&pp, "n"), successor);
}

/// Records nothing koto wrote can steer a removal: one not named as an
/// attempt, one whose body names another attempt, one whose place koto
/// would never choose, and ones whose place holds a released log or a
/// pending log of another chain. The source still goes; nothing those
/// records name is touched.
#[test]
fn planted_records_never_lead_a_removal_anywhere() {
    let c = Cloud::new();
    c.init("other");
    c.init("n");
    c.advance("n");
    c.advance("n");
    let p = c.p();
    let id = c.id_at(&p, "n");
    let last = c.last_seq(&p, "n");
    let behind = last - 1;
    let foreign = "0123456789abcdef";

    // Not named as an attempt record.
    let odd = format!("{p}/n/replace/notes.json");
    c.s3.put(&odd, b"{}");
    // Its body names another attempt than its key.
    c.plant_record(
        &uuid(2),
        &uuid(3),
        &id,
        "x",
        (&synthetic(&uuid(3)), "x"),
        behind,
    );
    // A place koto would never choose for it.
    c.s3.put(&format!("{foreign}/x/ctx/notes/a"), b"keep");
    c.plant_record(&uuid(4), &uuid(4), &id, "x", (foreign, "x"), behind);
    // Another session's place, released.
    let other = c.place(&p, "other");
    c.plant_record(&uuid(5), &uuid(5), &id, "other", (&p, "other"), behind);
    // A pending log of another chain at the attempt's own prefix.
    let sp = synthetic(&uuid(6));
    c.plant_pending(&sp, "y", &uuid(6), json!({"prefix": foreign, "name": "y"}));
    c.plant_record(&uuid(6), &uuid(6), &id, "y", (&sp, "y"), behind);
    let pending_place = c.place(&sp, "y");

    std::thread::sleep(Duration::from_millis(1100));
    let v = c.pruned("1s");
    assert!(
        v["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "n"),
        "{v:#}"
    );
    assert_eq!(
        c.s3.object(&format!("{foreign}/x/ctx/notes/a")).unwrap(),
        b"keep"
    );
    assert_eq!(c.place(&p, "other"), other);
    assert_eq!(c.place(&sp, "y"), pending_place);
    assert!(c.s3.object(&odd).is_some());
    assert_eq!(c.state("other"), "start");
}

/// An `--as` attempt that can't seal loses the claim on its new name only
/// while that claim holds its own id: a claim another attempt holds stays.
#[test]
fn an_attempts_claim_goes_only_while_it_holds_that_attempt() {
    let c = Cloud::new();
    c.init("n");
    c.advance("n");
    c.advance("n");
    let p = c.p();
    let id = c.id_at(&p, "n");
    let behind = c.last_seq(&p, "n") - 1;
    let claimed = |key: String| {
        let mut body: Value = serde_json::from_slice(&c.s3.object(&key).unwrap()).unwrap();
        body["claim"] = json!(true);
        c.s3.put(&key, &serde_json::to_vec(&body).unwrap());
    };
    let claim_at = |sid: &str, name: &str| format!("{}/{name}/replace-target.json", synthetic(sid));

    let (own, taken, holder) = (uuid(7), uuid(8), uuid(9));
    claimed(c.plant_record(&own, &own, &id, "m", (&synthetic(&own), "m"), behind));
    c.s3.put(
        &claim_at(&own, "m"),
        &serde_json::to_vec(&json!({"sid": own})).unwrap(),
    );
    claimed(c.plant_record(&taken, &taken, &id, "k", (&synthetic(&taken), "k"), behind));
    c.s3.put(
        &claim_at(&taken, "k"),
        &serde_json::to_vec(&json!({"sid": holder})).unwrap(),
    );

    std::thread::sleep(Duration::from_millis(1100));
    let v = c.pruned("1s");
    assert!(
        v["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "n"),
        "{v:#}"
    );
    assert!(
        c.s3.object(&claim_at(&own, "m")).is_none(),
        "own claim left"
    );
    assert!(
        c.s3.object(&claim_at(&taken, "k")).is_some(),
        "another's claim went"
    );
    for sid in [&own, &taken] {
        assert!(c.s3.object(&format!("{p}/n/replace/{sid}.json")).is_none());
    }
}

/// An absorbed place whose prefix isn't one a replace would use, or whose
/// log is another session's, is skipped and reported, and nothing there is
/// touched.
#[test]
fn an_absorbed_place_koto_cant_vouch_for_is_skipped() {
    let c = Cloud::new();
    c.init("other");
    c.init("n");
    let p = c.p();
    let _ = c.replaced(&["n"]);
    let foreign = "0123456789abcdef";
    c.s3.put(&format!("{foreign}/n/ctx/notes/a"), b"keep");
    let other = c.place(&p, "other");
    // Point the live session's absorbed entry somewhere else twice over:
    // once at a foreign prefix, once at another session at the root
    // prefix.
    let log = c.root.join("koto-home/sessions/n/koto-n.state.jsonl");
    let body = std::fs::read_to_string(&log).unwrap();
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    let mut header: Value = serde_json::from_str(&lines[0]).unwrap();
    let entry = header["absorbed"][0].clone();
    let mut at_foreign = entry.clone();
    at_foreign["store"]["prefix"] = json!(foreign);
    let mut at_other = entry.clone();
    at_other["name"] = json!("other");
    header["absorbed"] = json!([at_foreign, at_other]);
    lines[0] = serde_json::to_string(&header).unwrap();
    std::fs::write(&log, lines.join("\n") + "\n").unwrap();

    std::thread::sleep(Duration::from_millis(1100));
    let v = c.pruned("1s");
    let cut = v["tombstones"].as_array().expect("tombstones");
    assert_eq!(cut.len(), 2, "{v:#}");
    assert!(cut.iter().all(|e| e["outcome"] == "skipped"), "{v:#}");
    assert_eq!(
        c.s3.object(&format!("{foreign}/n/ctx/notes/a")).unwrap(),
        b"keep"
    );
    assert_eq!(c.place(&p, "other"), other);
}

/// A session never replaced costs what it did before: prune and cleanup
/// list it once, read nothing in a record area, and delete what they
/// listed.
#[test]
fn a_session_never_replaced_makes_the_same_requests() {
    let c = Cloud::new();
    // `a` is finished and goes by prune; `b` is still running, so prune
    // keeps it and cleanup removes it.
    c.init("a");
    c.advance("a");
    c.advance("a");
    c.init("b");
    let p = c.p();
    std::thread::sleep(Duration::from_millis(1100));
    c.s3.clear_requests();
    let v = c.pruned("1s");
    assert!(v.get("tombstones").is_none(), "{v:#}");
    c.ok(&["session", "cleanup", "b"]);
    for name in ["a", "b"] {
        let at = format!("{p}/{name}/");
        let requests: Vec<_> =
            c.s3.requests()
                .into_iter()
                .filter(|r| {
                    r.key.starts_with(&at)
                        || r.list_prefix.as_deref().is_some_and(|l| l.starts_with(&at))
                })
                .collect();
        assert!(
            !requests.iter().any(|r| r.key.contains("/replace/")),
            "{requests:#?}"
        );
        // The delete: its one listing, a ranged read of the log's header,
        // then only deletes.
        let listed = requests
            .iter()
            .rposition(|r| r.list_prefix.as_deref() == Some(at.as_str()))
            .unwrap_or_else(|| panic!("{name}: {requests:#?}"));
        let log = Cloud::log_key(&p, name);
        let (reads, deletes): (Vec<_>, Vec<_>) = requests[listed + 1..]
            .iter()
            .partition(|r| r.method != "DELETE");
        assert_eq!(reads.len(), 1, "{name}: {reads:#?}");
        assert_eq!(reads[0].key, log, "{name}: {reads:#?}");
        assert!(reads[0].range.is_some(), "{name}: {reads:#?}");
        assert!(!deletes.is_empty(), "{name}");
        assert!(c.place(&p, name).is_empty(), "{name}");
    }
}

// ---------------------------------------------------------------- local

struct Local {
    _tmp: TempDir,
    root: PathBuf,
    template: PathBuf,
}

impl Local {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["home", "koto-home", "workflows", "cache", "work"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let template = root.join("replace-prune.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let l = Local {
            _tmp: tmp,
            root,
            template,
        };
        let out = l.run(&["session", "dir"]);
        assert!(out.status.success(), "{}", text(&out));
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(resolved, l.root.join("koto-home"));
        l
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(self.root.join("work"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("HOME", self.root.join("home"))
            .env("KOTO_HOME", self.root.join("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", self.root.join("workflows"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("KOTO_RETENTION_KEEP", "1s")
            .env("KOTO_RETENTION_IDLE_PERIOD", "1h")
            .env("KOTO_RETENTION_STALE_AFTER", "2h")
            .timeout(Duration::from_secs(90));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.run(args);
        assert!(out.status.success(), "koto {args:?}: {}", text(&out));
        out
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("koto-home/sessions")
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    fn faulted(&self, fault: &str) {
        let out = self
            .cmd()
            .args(["session", "replace", "n"])
            .env("KOTO_TEST_REPLACE_FAULT", fault)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    }

    fn staged(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.sessions())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".replace-n-"))
            .filter(|e| e.path().is_dir())
            .map(|e| e.path())
            .collect()
    }

    fn prune(&self) -> Value {
        let out = self.run(&["session", "prune", "--apply", "--all"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        parse(&out)
    }
}

/// The staging of a replace that died before its seal goes at the next
/// prune, though the session itself is kept, and at cleanup.
#[test]
fn dead_staging_goes_at_prune_and_at_cleanup() {
    let l = Local::new();
    l.init("n");
    l.faulted("during-copy");
    assert_eq!(l.staged().len(), 1);
    l.prune();
    assert!(l.staged().is_empty(), "{:?}", l.staged());
    assert!(l.sessions().join("n").is_dir());

    l.faulted("during-copy");
    assert_eq!(l.staged().len(), 1);
    l.ok(&["session", "cleanup", "n"]);
    assert!(l.staged().is_empty(), "{:?}", l.staged());
}

/// A sealed attempt not yet finished keeps its staging and its source; a
/// re-run then finishes it.
#[test]
fn a_sealed_unfinished_attempt_keeps_its_staging_and_its_source() {
    let l = Local::new();
    l.init("n");
    l.faulted("after-seal");
    let staged = l.staged();
    assert_eq!(staged.len(), 1);
    std::thread::sleep(Duration::from_millis(1100));
    let v = l.prune();
    assert!(
        !v["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "n"),
        "{v:#}"
    );
    assert_eq!(l.staged(), staged);
    assert!(l.sessions().join("n").is_dir());
    let out = l.run(&["session", "replace", "n"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(parse(&out)["resumed"], true, "{}", text(&out));
    assert!(l.staged().is_empty());
}

/// What a cloud replace or a follow keeps beside the sessions is never
/// touched by a local prune or cleanup.
#[test]
fn cloud_staging_and_kept_follow_copies_are_never_touched() {
    let l = Local::new();
    l.init("n");
    let swap = l.sessions().join(format!(".replace-n-{}", uuid(7)));
    std::fs::create_dir_all(&swap).unwrap();
    std::fs::write(swap.join(".swap.json"), b"{}").unwrap();
    let copy = l.sessions().join(format!(".replace-n-{}", uuid(8)));
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join("record.json"), b"{}").unwrap();
    let kept = l.sessions().join(".kept-follow/n-x");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(kept.join("koto-n.state.jsonl"), b"{}\n").unwrap();
    l.prune();
    l.ok(&["session", "cleanup", "n"]);
    assert!(swap.join(".swap.json").exists());
    assert!(copy.join("record.json").exists());
    assert!(kept.join("koto-n.state.jsonl").exists());
}
