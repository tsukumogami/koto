//! The cost bound on questions: on a generated store of 1,000 sessions in
//! dispatcher chains four deep, holding 200 open questions (some waiting on
//! `person:owner`, some on a session, some passed up once or twice) beside
//! questions already answered, `koto decisions open --person`, `koto
//! decisions open --at <top coordinator>`, the owner's scoped read `koto
//! decisions open --person owner --at <top coordinator>` and `koto next` on
//! a session holding answered, uncited questions each finish within five
//! seconds and return the count the generator intended. So do the terminal
//! tick of a session holding an open question, which keeps it, and the
//! refused `koto session cleanup` of it. The terminal tick of a lone
//! session with no question still removes it.
//!
//! The three reads other than the scoped one then run again with the same
//! store as the cloud backend's local copy, against the in-process endpoint in
//! `support/fake_s3.rs`. The endpoint must record no request from the two
//! open reads. `koto next` under the cloud backend syncs the session it
//! ticks, question or not, so for it the test asserts that the requests
//! are exactly those the tick of a same-shaped session holding no question
//! makes: the questions read itself adds none.
//!
//! Settling a need costs within a bound too. On the same 1,000-session
//! store, a program-route answer (`koto decisions answer <raiser> <id> --by
//! person:owner --program <name> --option <label>`) to a need with options,
//! and then the raiser's own settle by option of another need with the
//! same label (`--in <raiser> --outcome settled --basis <session>:<id>
//! --option <label>`, citing that answer), each finish within five
//! seconds. On a second store of 100 sessions in two unrelated trees
//! holding 200 open needs, three program-route answers in a row and then
//! three settles by option in a row each finish within two seconds. Every
//! one of those runs prints at most 4096 bytes on standard output, as one
//! JSON object, and is checked for its result: `koto decisions raised`
//! reads the need as settled with the option and meaning the run passed,
//! and the raiser's open count drops by one, so a run that fails fast does
//! not pass.
//!
//! The stores are generated through the binary, so every file is in the
//! format koto writes. The bounds hold for a release build, which CI runs
//! in the `retention-cost` entry of its `release-suites` job, right after
//! the retention cost test (`cargo test --release --test questions_cost`). A debug
//! build runs the same code on stores a tenth (the 1,000-session one) and a
//! fifth (the 100-session one) the size and checks only the counts,
//! results and output sizes, the way `tests/retention_cost.rs` does.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use serde_json::Value;

const RELEASE: bool = !cfg!(debug_assertions);

/// The bound on every timed operation on the 1,000-session store, on a
/// release build.
const BOUND: Duration = Duration::from_secs(5);

/// The bound on every timed settle on the 100-session store, on a release
/// build.
const SETTLE_BOUND: Duration = Duration::from_secs(2);

/// The most a settle may print on standard output.
const MAX_STDOUT: usize = 4096;

/// The program the program-route answers name.
const PROGRAM: &str = "owner-app";

/// The person every need waits on.
const OWNER: &str = "person:owner";

/// The trees of the 100-session store: unrelated, side by side.
const TREES: [&str; 2] = ["x", "y"];

/// Mid-level sessions under each tree's root.
const MIDS: usize = if RELEASE { 7 } else { 3 };

/// Leaves under each mid-level session: 1 + 7 * (1 + 6) is 50 sessions a
/// tree; 1 + 3 * (1 + 2) is 10.
const LEAVES: usize = if RELEASE { 6 } else { 2 };

/// Open needs with options in the 100-session store, across both trees.
const OPEN_NEEDS: usize = if RELEASE { 200 } else { 40 };

/// Consecutive settles of each kind on the 100-session store.
const SETTLE_RUNS: usize = 3;

/// Ten sessions each: 100 hierarchies make the 1,000-session store.
const HIERARCHIES: usize = if RELEASE { 100 } else { 10 };

/// Threads generating hierarchies at once.
const THREADS: usize = 8;

/// Answered, uncited questions the `koto next` target holds.
const ANSWERED_AT_TARGET: usize = 3;

/// The `koto next` target: the session holding them.
const ANSWERED_HOLDER: &str = "w0-2";

/// A session of the same shape as [`ANSWERED_HOLDER`] (dispatched by a
/// middle session, dispatching one below it) that holds no question and is
/// addressed by none.
const PLAIN_PEER: &str = "w4-0";

const BUCKET: &str = "koto-questions-cost";

/// Variables koto reads an identity, a run mode, an authority, a store or
/// a session backend from.
const CLEARED_ENV: [&str; 11] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_HOME",
    "KOTO_SESSIONS_BASE",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
    "KOTO_RETENTION_KEEP",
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

/// A scratch home holding the store. koto's root is `home/.koto`, so the
/// local backend and the cloud backend's local copy are the same
/// `home/.koto/sessions`.
struct Store {
    tmp: tempfile::TempDir,
    home: PathBuf,
    ws: PathBuf,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
    took: Duration,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// A need with options, raised in `session`.
struct Need {
    session: String,
    id: String,
    identity: String,
}

/// What the generator intends the reads to return.
#[derive(Default)]
struct Intended {
    open: usize,
    owner: usize,
    at_top0: usize,
    answered: usize,
    passed_once: usize,
    passed_twice: usize,
}

impl Store {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let ws = root.join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("work.md"), TEMPLATE).unwrap();
        Store { tmp, home, ws }
    }

    fn sessions(&self) -> PathBuf {
        self.home.join(".koto/sessions")
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .args(args);
        cmd
    }

    fn output(cmd: &mut std::process::Command) -> Out {
        let started = Instant::now();
        let o = cmd.output().unwrap();
        let took = started.elapsed();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            took,
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        Self::output(&mut self.command(args))
    }

    /// Run under the cloud backend, against `endpoint`.
    fn run_cloud(&self, endpoint: &str, args: &[&str]) -> Out {
        let mut cmd = self.command(args);
        cmd.env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key");
        Self::output(&mut cmd)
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

    fn init(&self, name: &str, dispatched_by: Option<&str>) {
        let mut args = vec!["init", name, "--template", "work.md"];
        if let Some(parent) = dispatched_by {
            args.extend_from_slice(&["--dispatched-by", parent]);
        }
        self.ok(&args);
    }

    /// Record an undecided attempt to decide in `name`, citing `basis`;
    /// returns it as a basis, `<session>:<id>`.
    fn attempt(&self, name: &str, basis: Option<&str>) -> String {
        let mut args = vec![
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=try to decide it",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ];
        if let Some(b) = basis {
            args.extend_from_slice(&["--basis", b]);
        }
        let out = self.ok(&args);
        format!("{name}:{}", out.json()["id"].as_str().unwrap())
    }

    /// Record a question in `name`, carrying the packet of shaped content
    /// so it can reach a person; returns its id. A question to a person
    /// cites an undecided attempt recorded in `name` first.
    fn escalate(&self, name: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let content = prompt_fixture::content(
            &format!("what about {question}?"),
            &["yes".to_string(), "no".to_string()],
        );
        let packet = format!("packet={}", prompt_fixture::packet(&content));
        let attempt = recipient
            .starts_with("person:")
            .then(|| self.attempt(name, None));
        let mut args = vec![
            "decisions",
            "record",
            name,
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
            "--subject",
            &packet,
            "--by",
            "session",
        ];
        if let Some(a) = &attempt {
            args.extend_from_slice(&["--basis", a]);
        }
        let out = self.ok(&args);
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// Pass `raiser`'s question `id` up from `in_session` to `to`. A
    /// pass-up to a person cites an undecided attempt recorded in
    /// `in_session` first, naming the question.
    fn readdress(&self, raiser: &str, id: &str, in_session: &str, to: &str) {
        let attempt = to
            .starts_with("person:")
            .then(|| self.attempt(in_session, Some(&format!("{raiser}:{id}"))));
        let mut args = vec![
            "decisions",
            "readdress",
            raiser,
            id,
            "--in",
            in_session,
            "--to",
            to,
            "--by",
            "session",
        ];
        if let Some(a) = &attempt {
            args.extend_from_slice(&["--basis", a]);
        }
        self.ok(&args);
    }

    fn answer(&self, raiser: &str, id: &str, in_session: &str) {
        self.ok(&[
            "decisions",
            "answer",
            raiser,
            id,
            "--in",
            in_session,
            "--text",
            "settled",
            "--by",
            "session",
        ]);
    }

    /// Raise in `name` an `ask` need to the owner, with two options (`yes`
    /// meaning confirmed, `no` meaning declined) and labelled `label`,
    /// citing an undecided attempt recorded in `name` first. The typed-needs
    /// flags `escalate` doesn't pass.
    fn raise_need(&self, name: &str, question: &str, label: &str) -> Need {
        let attempt = self.attempt(name, None);
        let body = serde_json::json!({
            "need_kind": "ask",
            "context": "c",
            "problem": "p",
            "options": [
                {"label": "yes", "meaning": "confirmed", "reason": "r"},
                {"label": "no", "meaning": "declined", "reason": "r"},
            ],
        });
        let file = self.home.join(format!("need-{name}-{question}.json"));
        std::fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={OWNER}");
        let l = format!("label={label}");
        let out = self.ok(&[
            "decisions",
            "record",
            name,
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
            "--subject",
            &l,
            "--need-file",
            file.to_str().unwrap(),
            "--by",
            "session",
            "--basis",
            &attempt,
        ]);
        std::fs::remove_file(&file).unwrap();
        let v = out.json();
        let id = v["id"].as_str().unwrap().to_string();
        let sid = v["decision"]["session"]["id"].as_str().unwrap();
        Need {
            session: name.to_string(),
            identity: format!("{sid}/{id}"),
            id,
        }
    }

    /// The program route: the owner's choice of `option` on `need`, entered
    /// by [`PROGRAM`]. `CLEARED_ENV` removes the agent signals the route
    /// refuses.
    fn program(&self, need: &Need, option: &str) -> Out {
        self.run(&[
            "decisions",
            "answer",
            &need.session,
            &need.id,
            "--by",
            OWNER,
            "--program",
            PROGRAM,
            "--option",
            option,
        ])
    }

    /// The raiser's own settle of `need` by `option`, citing `basis`
    /// (`<session>:<id>`).
    fn settle_option(&self, need: &Need, basis: &str, option: &str) -> Out {
        self.run(&[
            "decisions",
            "answer",
            &need.session,
            &need.id,
            "--in",
            &need.session,
            "--outcome",
            "settled",
            "--basis",
            basis,
            "--option",
            option,
            "--by",
            "session",
        ])
    }

    /// The needs `name` raised, as `koto decisions raised` reads them.
    fn raised(&self, name: &str) -> Vec<Value> {
        self.ok(&["decisions", "raised", name, "--format", "v1"])
            .json()["needs"]
            .as_array()
            .unwrap_or_else(|| panic!("no needs array for {name}"))
            .clone()
    }

    /// The needs `name` raised that read open.
    fn open_raised(&self, name: &str) -> usize {
        self.raised(name)
            .iter()
            .filter(|n| n["state"] == "open")
            .count()
    }

    /// One timed settle of `need`: `run` makes it, `open_before` is the
    /// raiser's open count just before. The run succeeds, prints one JSON
    /// object of at most [`MAX_STDOUT`] bytes, leaves the need settled with
    /// `option` and `meaning`, and drops the raiser's open count by one;
    /// its time is held to `bound` on a release build. Returns the answer's
    /// id.
    #[allow(clippy::too_many_arguments)]
    fn timed_settle(
        &self,
        what: &str,
        need: &Need,
        option: &str,
        meaning: &str,
        open_before: usize,
        bound: Duration,
        out: Out,
    ) -> String {
        assert_eq!(out.code, 0, "{what}\n{}\n{}", out.stdout, out.stderr);
        assert!(
            out.stdout.len() <= MAX_STDOUT,
            "{what} printed {} bytes",
            out.stdout.len()
        );
        let v = out.json();
        assert!(v.is_object(), "{what} printed no JSON object: {v}");
        assert_eq!(v["option"], option, "{what}: {v}");
        assert_eq!(v["meaning"], meaning, "{what}: {v}");
        let needs = self.raised(&need.session);
        let entry = needs
            .iter()
            .find(|n| n["identity"] == need.identity.as_str())
            .unwrap_or_else(|| panic!("{what}: {} not raised in {needs:?}", need.identity));
        assert_eq!(entry["state"], "settled", "{what}: {entry}");
        assert_eq!(entry["option"], option, "{what}: {entry}");
        assert_eq!(entry["meaning"], meaning, "{what}: {entry}");
        let open_after = needs.iter().filter(|n| n["state"] == "open").count();
        assert_eq!(open_after + 1, open_before, "{what}: open count");
        timed_within(what, out.took, bound);
        v["id"].as_str().unwrap().to_string()
    }

    /// One hierarchy of ten sessions: a top coordinator `t<h>` dispatching
    /// `m<h>-<c>`, each dispatching `w<h>-<c>`, each dispatching `l<h>-<c>`.
    /// Two open questions and at least one answered one.
    fn hierarchy(&self, h: usize) -> Intended {
        let top = format!("t{h}");
        self.init(&top, None);
        for c in 0..3 {
            let (m, w, l) = (
                format!("m{h}-{c}"),
                format!("w{h}-{c}"),
                format!("l{h}-{c}"),
            );
            self.init(&m, Some(&top));
            self.init(&w, Some(&m));
            self.init(&l, Some(&w));
        }
        let mut got = Intended::default();

        // Open at the bottom of the first chain: for the owner on even
        // hierarchies, for the session above on odd ones.
        let a = format!("l{h}-0");
        if h.is_multiple_of(2) {
            self.escalate(&a, "qa", "person:owner");
            got.owner += 1;
        } else {
            self.escalate(&a, "qa", &format!("session:w{h}-0"));
        }

        // Open at the bottom of the second chain, for the session above,
        // then passed up once to the next session, or twice and on to the
        // owner.
        let (l1, w1, m1) = (format!("l{h}-1"), format!("w{h}-1"), format!("m{h}-1"));
        let b = self.escalate(&l1, "qb", &format!("session:{w1}"));
        match h % 3 {
            1 => {
                self.readdress(&l1, &b, &w1, &format!("session:{m1}"));
                got.passed_once += 1;
            }
            2 => {
                self.readdress(&l1, &b, &w1, &format!("session:{m1}"));
                self.readdress(&l1, &b, &m1, "person:owner");
                got.owner += 1;
                got.passed_twice += 1;
            }
            _ => {}
        }
        got.open += 2;
        if h == 0 {
            got.at_top0 = 2;
        }

        // Answered and uncited in the third chain's middle.
        let (w2, m2) = (format!("w{h}-2"), format!("m{h}-2"));
        let answered = if h == 0 { ANSWERED_AT_TARGET } else { 1 };
        for i in 0..answered {
            // A session's answer closes only a question waiting on it.
            let id = self.escalate(&w2, &format!("qc{i}"), &format!("session:{m2}"));
            self.answer(&w2, &id, &m2);
        }
        got.answered += answered;
        got
    }
}

fn build(store: &Store) -> Intended {
    let mut parts: Vec<Intended> = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                s.spawn(move || {
                    (t..HIERARCHIES)
                        .step_by(THREADS)
                        .map(|h| store.hierarchy(h))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            parts.extend(handle.join().unwrap());
        }
    });
    let mut total = Intended::default();
    for p in parts {
        total.open += p.open;
        total.owner += p.owner;
        total.at_top0 += p.at_top0;
        total.answered += p.answered;
        total.passed_once += p.passed_once;
        total.passed_twice += p.passed_twice;
    }
    total
}

fn session_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        // koto's own bookkeeping (`.finished`) is no session.
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn session_count(dir: &Path) -> usize {
    session_names(dir).len()
}

fn count(v: &Value, key: &str) -> usize {
    v[key]
        .as_array()
        .unwrap_or_else(|| panic!("no {key} array in {v}"))
        .len()
}

/// Print an operation's time, and hold it to the bound on a release build.
fn timed(what: &str, took: Duration) {
    timed_within(what, took, BOUND);
}

/// Print an operation's time, and hold it to `bound` on a release build.
fn timed_within(what: &str, took: Duration, bound: Duration) {
    println!("questions cost: {what}: {took:?}");
    if RELEASE {
        assert!(took < bound, "{what} took {took:?}, over {bound:?}");
    }
}

/// The two open reads, under whichever backend `run` uses.
fn open_reads(label: &str, intended: &Intended, run: &dyn Fn(&[&str]) -> Out) {
    let out = run(&["decisions", "open", "--person", "owner"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(count(&out.json(), "questions"), intended.owner);
    timed(&format!("{label} decisions open --person owner"), out.took);

    let out = run(&["decisions", "open", "--at", "t0"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(count(&out.json(), "questions"), intended.at_top0);
    timed(&format!("{label} decisions open --at t0"), out.took);
}

/// The owner's scoped read, `koto decisions open --person owner --at t0`:
/// the open questions in the tree under `t0` that wait on the owner or on a
/// session of that tree, the same count as `--at t0`. It runs under the
/// local backend only: under the cloud backend it walks the bucket's
/// pointers, which the open reads above must not touch.
fn scoped_read(intended: &Intended, run: &dyn Fn(&[&str]) -> Out) {
    let out = run(&["decisions", "open", "--person", "owner", "--at", "t0"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(count(&v, "items"), intended.at_top0, "{v}");
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["waiting_on"] == "person:owner"));
    timed("local decisions open --person owner --at t0", out.took);
}

/// `koto next` on the session holding answered, uncited questions.
fn next_read(label: &str, run: &dyn Fn(&[&str]) -> Out) {
    let out = run(&["next", ANSWERED_HOLDER, "--no-cleanup"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(count(&v, "questions"), ANSWERED_AT_TARGET);
    assert!(v["questions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|q| q["state"] == "answered"));
    timed(
        &format!("{label} next {ANSWERED_HOLDER} (answered, uncited)"),
        out.took,
    );
}

/// The requests `s3` recorded, sorted, with `session`'s name replaced so
/// the requests two sessions' ticks make can be compared.
fn requests_of(s3: &FakeS3, session: &str) -> Vec<String> {
    let mut out: Vec<String> = s3
        .requests()
        .iter()
        .map(|r| {
            let list = r.list_prefix.as_deref().unwrap_or("");
            format!(
                "{} {} {}",
                r.method,
                r.key.replace(session, "<session>"),
                list.replace(session, "<session>")
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn the_questions_reads_answer_within_their_bounds_on_a_large_store() {
    let store = Store::new();

    let started = Instant::now();
    let intended = build(&store);
    let generation = started.elapsed();
    let sessions = session_count(&store.sessions());
    println!(
        "questions cost: generated {sessions} sessions, {} open questions ({} for the owner, \
         {} passed up once, {} twice), {} answered, in {generation:?}",
        intended.open,
        intended.owner,
        intended.passed_once,
        intended.passed_twice,
        intended.answered,
    );
    assert_eq!(sessions, HIERARCHIES * 10);
    assert_eq!(intended.open, HIERARCHIES * 2);
    assert!(intended.passed_once > 0 && intended.passed_twice > 0);

    // A first run of a freshly built binary can pay for the OS checking
    // it, which isn't the operation's cost.
    store.ok(&["version"]);

    // Every open question, read whole, once.
    let all: usize = (0..HIERARCHIES)
        .map(|h| {
            let v = store
                .ok(&["decisions", "open", "--at", &format!("t{h}")])
                .json();
            count(&v, "questions")
        })
        .sum();
    assert_eq!(all, intended.open);

    open_reads("local", &intended, &|args| store.run(args));
    scoped_read(&intended, &|args| store.run(args));
    next_read("local", &|args| store.run(args));

    // The same reads with the store as the cloud backend's local copy. The
    // open reads read only the local store, so the endpoint sees nothing
    // from them.
    let s3 = FakeS3::start(BUCKET);
    let endpoint = s3.endpoint();
    let cloud = |args: &[&str]| store.run_cloud(&endpoint, args);
    s3.clear_requests();
    open_reads("cloud", &intended, &cloud);
    let requests = requests_of(&s3, ANSWERED_HOLDER);
    assert!(
        requests.is_empty(),
        "an open read reached the bucket: {requests:?}"
    );

    // `koto next` under the cloud backend syncs the session it ticks
    // whether or not it holds a question, so it is never silent. The
    // questions read adds nothing to that: the tick of the session holding
    // answered questions makes exactly the requests the tick of a session
    // of the same shape holding none makes. The first tick of each pushes
    // a session the bucket hasn't seen; the comparison is of the second.
    for name in [ANSWERED_HOLDER, PLAIN_PEER] {
        let out = cloud(&["next", name, "--no-cleanup"]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        println!(
            "questions cost: cloud first next {name} (pushes the session): {:?}",
            out.took
        );
    }
    s3.clear_requests();
    next_read("cloud", &cloud);
    let with_questions = requests_of(&s3, ANSWERED_HOLDER);
    s3.clear_requests();
    let out = cloud(&["next", PLAIN_PEER, "--no-cleanup"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(out.json().get("questions").is_none());
    let without = requests_of(&s3, PLAIN_PEER);
    println!(
        "questions cost: cloud next requests: {} holding questions {with_questions:?}, \
         {} holding none",
        with_questions.len(),
        without.len()
    );
    assert_eq!(
        with_questions, without,
        "the questions read reached the bucket"
    );
    drop(s3);

    // Settling a need on the large store: a program-route answer, then the
    // raiser's own settle by option of a need with the same label, citing
    // that answer as its basis.
    let raiser = "l5-2";
    let answered = store.raise_need(raiser, "large-program", "large");
    let settled = store.raise_need(raiser, "large-settle", "large");
    let before = store.open_raised(raiser);
    let out = store.program(&answered, "yes");
    let basis = store.timed_settle(
        "local program-route answer on the 1,000-session store",
        &answered,
        "yes",
        "confirmed",
        before,
        BOUND,
        out,
    );
    let before = store.open_raised(raiser);
    let out = store.settle_option(&settled, &format!("{raiser}:{basis}"), "no");
    store.timed_settle(
        "local settle by option on the 1,000-session store",
        &settled,
        "no",
        "declined",
        before,
        BOUND,
        out,
    );

    // The terminal tick of a session holding an open question keeps it.
    let holder = "l1-0";
    let out = store.ok(&["next", holder, "--with-data", r#"{"go":"go"}"#]);
    let v = out.json();
    assert_eq!(v["state"], "done", "{v}");
    assert_eq!(v["retention"]["retained"], true, "{v}");
    assert_eq!(v["retention"]["reason"], "open_question", "{v}");
    assert_eq!(count(&v["retention"], "open_questions"), 1);
    assert!(store.sessions().join(holder).is_dir());
    timed(
        "terminal tick of a session holding an open question",
        out.took,
    );

    // Its explicit removal is refused.
    let out = store.run(&["session", "cleanup", holder]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v: Value = serde_json::from_str(out.stdout.trim())
        .or_else(|_| serde_json::from_str(out.stderr.trim()))
        .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", out.stdout, out.stderr));
    assert_eq!(v["error"]["code"], "holds_question", "{v}");
    assert!(store.sessions().join(holder).is_dir());
    timed("refused session cleanup of it", out.took);

    // A lone session with no question pays nothing new: its terminal tick
    // removes it.
    store.init("lone", None);
    let out = store.ok(&["next", "lone", "--with-data", r#"{"go":"go"}"#]);
    let v = out.json();
    assert_eq!(v["state"], "done", "{v}");
    assert_eq!(v["retention"]["retained"], false, "{v}");
    assert!(!store.sessions().join("lone").exists());
    timed("terminal tick of a lone session with no question", out.took);
    let left = session_names(&store.sessions());
    assert_eq!(left.len(), HIERARCHIES * 10, "{left:?}");

    store.tmp.close().unwrap();
}

/// The 100-session store's sessions: `<t>`, `<t>-m<m>` and `<t>-m<m>-l<l>`
/// for each tree, parents before children, with the session that
/// dispatched each.
fn small_sessions() -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for t in TREES {
        out.push((t.to_string(), None));
        for m in 0..MIDS {
            let mid = format!("{t}-m{m}");
            out.push((mid.clone(), Some(t.to_string())));
            for l in 0..LEAVES {
                out.push((format!("{mid}-l{l}"), Some(mid.clone())));
            }
        }
    }
    out
}

/// Build the 100-session store: both trees, then [`OPEN_NEEDS`] open needs
/// to the owner spread round robin over the sessions other than the roots.
/// Need `k` is labelled `n<k mod OPEN_NEEDS/2>`, so each label is on two
/// needs: `k` and `k + OPEN_NEEDS/2`. Returns the needs by `k`.
fn build_small(store: &Store) -> Vec<Need> {
    let sessions = small_sessions();
    // Roots first, then mids, then leaves, so a parent exists before its
    // children; each level in parallel.
    for depth in 0..3 {
        let level: Vec<&(String, Option<String>)> = sessions
            .iter()
            .filter(|(name, _)| name.matches('-').count() == depth)
            .collect();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let level = &level;
                s.spawn(move || {
                    for (name, parent) in level.iter().skip(t).step_by(THREADS) {
                        store.init(name, parent.as_deref());
                    }
                });
            }
        });
    }
    let raisers: Vec<&str> = sessions
        .iter()
        .filter(|(_, parent)| parent.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    let half = OPEN_NEEDS / 2;
    let mut needs: Vec<(usize, Need)> = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let raisers = &raisers;
                s.spawn(move || {
                    // One thread owns each raiser, so no session is written
                    // by two threads at once.
                    (0..OPEN_NEEDS)
                        .filter(|k| (k % raisers.len()) % THREADS == t)
                        .map(|k| {
                            let raiser = raisers[k % raisers.len()];
                            let label = format!("n{}", k % half);
                            (k, store.raise_need(raiser, &format!("q{k}"), &label))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            needs.extend(handle.join().unwrap());
        }
    });
    needs.sort_by_key(|(k, _)| *k);
    needs.into_iter().map(|(_, n)| n).collect()
}

#[test]
fn settling_a_need_answers_within_its_bound_on_two_trees() {
    let store = Store::new();

    let started = Instant::now();
    let needs = build_small(&store);
    let sessions = session_count(&store.sessions());
    println!(
        "questions cost: generated {sessions} sessions in two trees, {} open needs, in {:?}",
        needs.len(),
        started.elapsed()
    );
    assert_eq!(sessions, TREES.len() * (1 + MIDS * (1 + LEAVES)));
    assert_eq!(needs.len(), OPEN_NEEDS);
    let open: usize = TREES
        .iter()
        .map(|t| {
            let v = store
                .ok(&["decisions", "open", "--person", "owner", "--at", t])
                .json();
            count(&v, "items")
        })
        .sum();
    assert_eq!(open, OPEN_NEEDS);

    // A first run of a freshly built binary can pay for the OS checking
    // it, which isn't the operation's cost.
    store.ok(&["version"]);

    // Three program-route answers in a row, to needs 0, 1 and 2.
    let half = OPEN_NEEDS / 2;
    let mut bases = Vec::new();
    for (i, need) in needs.iter().take(SETTLE_RUNS).enumerate() {
        let before = store.open_raised(&need.session);
        let out = store.program(need, "yes");
        let id = store.timed_settle(
            &format!("local program-route answer {i} on the 100-session store"),
            need,
            "yes",
            "confirmed",
            before,
            SETTLE_BOUND,
            out,
        );
        bases.push(format!("{}:{id}", need.session));
    }

    // Three settles by option in a row, of needs half, half + 1 and
    // half + 2, each citing the program answer to the need with its label.
    for (i, basis) in bases.iter().enumerate() {
        let need = &needs[half + i];
        let before = store.open_raised(&need.session);
        let out = store.settle_option(need, basis, "no");
        store.timed_settle(
            &format!("local settle by option {i} on the 100-session store"),
            need,
            "no",
            "declined",
            before,
            SETTLE_BOUND,
            out,
        );
    }

    let open: usize = TREES
        .iter()
        .map(|t| {
            let v = store
                .ok(&["decisions", "open", "--person", "owner", "--at", t])
                .json();
            count(&v, "items")
        })
        .sum();
    assert_eq!(open, OPEN_NEEDS - 2 * SETTLE_RUNS);

    store.tmp.close().unwrap();
}
