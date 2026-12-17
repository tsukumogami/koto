//! The cost bound on the needs reads: on a generated store of two unrelated
//! dispatcher trees of 50 sessions each, every tree holding 200 open needs
//! to `person:owner` (asks, actions, checks and reviews raised with options,
//! and untyped questions) beside needs already withdrawn or answered by
//! option, three consecutive runs of `koto decisions open --person owner
//! --at <root>` each finish within two seconds and list exactly the reading
//! tree's open needs, and `koto decisions raised <session>` on a session
//! holding needs in every state finishes within two seconds and gives each
//! need the state the generator put it in.
//!
//! One run in each tree holds twenty-one open needs to the owner. The write
//! path refuses the twenty-first, so it is planted: raised to a session,
//! then rewritten to wait on the owner. Every timed scoped read names that
//! run in `limits` with its count and still lists each of its needs.
//!
//! An answer by option is planted too. A person's answer needs a harness
//! record, which a release build of koto reads only under the real account
//! home (`support/prompt_fixture.rs`), so the generator raises the need to
//! the session that dispatched its raiser, has that session answer it, and
//! then writes the need's kind and options onto the question and the chosen
//! option onto the answer. The read takes an answer's option and meaning
//! from those two records whoever answered.
//!
//! Everything else is written through the binary, so every file is in the
//! format koto writes. The bounds hold for a release build, which CI runs
//! in the `retention-cost` entry of its `release-suites` job, right after
//! `tests/questions_cost.rs` (`cargo test --release --test needs_cost`). A
//! debug build runs the same code on two trees of ten sessions holding 40
//! open needs each and checks only the counts and states, the way the
//! sibling cost tests do.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const RELEASE: bool = !cfg!(debug_assertions);

/// The bound on every timed read, on a release build.
const BOUND: Duration = Duration::from_secs(2);

/// Mid-level sessions under each tree's root.
const MIDS: usize = if RELEASE { 7 } else { 3 };

/// Leaves under each mid-level session: 1 + 7 * (1 + 6) is 50 sessions a
/// tree; 1 + 3 * (1 + 2) is 10.
const LEAVES: usize = if RELEASE { 6 } else { 2 };

/// Open needs to the owner in each tree, the planted one included.
const OPEN: usize = if RELEASE { 200 } else { 40 };

/// The limit of open needs to a person a run may raise.
const LIMIT: usize = 20;

/// Consecutive runs of the scoped read.
const RUNS: usize = 3;

/// Threads generating sessions at once.
const THREADS: usize = 8;

/// The trees: `x` is read, `y` is the unrelated one beside it.
const TREES: [&str; 2] = ["x", "y"];

/// Variables koto reads an identity, a run mode, an authority, a store or a
/// session backend from.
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

/// The kinds the generator cycles through; `None` is an untyped question.
const KINDS: [Option<&str>; 5] = [
    Some("ask"),
    Some("action"),
    Some("check"),
    Some("review"),
    None,
];

/// The need file of a typed need of `kind`, with two options whose meanings
/// the kind allows, each with a reason, and the context and problem a
/// person reads.
fn need_of_kind(kind: &str) -> Value {
    let options = match kind {
        "ask" => json!([
            {"label": "yes", "meaning": "confirmed", "reason": "r"},
            {"label": "no", "meaning": "declined", "reason": "r"},
        ]),
        "action" => json!([
            {"label": "done", "meaning": "done", "reason": "r"},
            {"label": "skip", "meaning": "declined", "reason": "r"},
        ]),
        "check" => json!([
            {"label": "right", "meaning": "confirmed", "reason": "r"},
            {"label": "wrong", "meaning": "overturned", "reason": "r"},
        ]),
        "review" => json!([
            {"label": "approve", "meaning": "confirmed", "reason": "r"},
            {"label": "reject", "meaning": "declined", "reason": "r"},
        ]),
        other => panic!("no need kind {other}"),
    };
    json!({"need_kind": kind, "context": "c", "problem": "p", "options": options})
}

/// The content a person answers an untyped `question` from: its context,
/// problem, the question and two options, each with a reason.
fn shaped_content(question: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "context": "c",
        "problem": "p",
        "question": question,
        "options": [
            {"label": "a", "description": "d", "reason": "r"},
            {"label": "b", "description": "d", "reason": "r"},
        ],
    }))
    .unwrap()
}

/// The `sha256:<hex>` a packet subject names for `bytes`.
fn packet_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn root(t: &str) -> String {
    format!("{t}-root")
}

fn mid(t: &str, m: usize) -> String {
    format!("{t}-m{m}")
}

fn leaf(t: &str, m: usize, l: usize) -> String {
    format!("{t}-l{m}-{l}")
}

/// The run past the limit: the first leaf.
fn busy(t: &str) -> String {
    leaf(t, 0, 0)
}

/// The `raised` target: the second leaf, holding a need in every state.
fn target(t: &str) -> String {
    leaf(t, 0, 1)
}

/// Every session of tree `t` with the session that dispatched it, the root
/// first, then each mid before its leaves.
fn sessions_of(t: &str) -> Vec<(String, Option<String>)> {
    let mut out = vec![(root(t), None)];
    for m in 0..MIDS {
        out.push((mid(t, m), Some(root(t))));
        for l in 0..LEAVES {
            out.push((leaf(t, m, l), Some(mid(t, m))));
        }
    }
    out
}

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

/// A raised need: the session it was raised in, its id, and its identity.
struct Rec {
    session: String,
    id: String,
    identity: String,
}

/// What the generator put in one tree.
#[derive(Default)]
struct Tree {
    /// The identities of the open needs to the owner.
    open: Vec<String>,
    /// The target's needs, by identity, with the state each is in and the
    /// option chosen for the one answered by option.
    target: Vec<(String, &'static str, Option<&'static str>)>,
}

impl Store {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let home = base.join("home");
        let ws = base.join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("work.md"), TEMPLATE).unwrap();
        Store { tmp, home, ws }
    }

    fn sessions(&self) -> PathBuf {
        self.home.join(".koto/sessions")
    }

    fn run(&self, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .args(args);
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

    /// Record an undecided attempt in `name`; the `--basis` naming it.
    fn attempt(&self, name: &str) -> String {
        let out = self.ok(&[
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide it",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ]);
        format!("{name}:{}", out.json()["id"].as_str().unwrap())
    }

    /// Raise a need in `name` to `recipient`: typed with options when `kind`
    /// names one, an untyped question otherwise. A need to a person other
    /// than an action cites an undecided attempt recorded first, and an
    /// untyped one carries the shaped content a person answers from,
    /// written after the raise.
    fn raise(&self, name: &str, question: &str, kind: Option<&str>, recipient: &str) -> Rec {
        let to_person = recipient.starts_with("person:");
        let basis = (to_person && kind != Some("action")).then(|| self.attempt(name));
        let content = shaped_content(question);
        let packet = format!("packet={}", packet_of(&content));
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let file = self.home.join(format!("need-{name}-{question}.json"));
        let path = file.to_str().unwrap().to_string();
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
            "--by",
            "session",
        ];
        if let Some(kind) = kind {
            std::fs::write(&file, serde_json::to_vec(&need_of_kind(kind)).unwrap()).unwrap();
            args.extend_from_slice(&["--need-file", &path]);
        } else if to_person {
            args.extend_from_slice(&["--subject", &packet]);
        }
        if let Some(basis) = &basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        let out = self.ok(&args).json();
        if kind.is_some() {
            std::fs::remove_file(&file).unwrap();
        }
        let id = out["id"].as_str().unwrap().to_string();
        if kind.is_none() && to_person {
            std::fs::write(&file, &content).unwrap();
            self.ok(&["decisions", "content", "write", name, &id, "--file", &path]);
            std::fs::remove_file(&file).unwrap();
        }
        let sid = out["decision"]["session"]["id"].as_str().unwrap();
        Rec {
            session: name.to_string(),
            identity: format!("{sid}/{id}"),
            id,
        }
    }

    /// The raiser withdraws `q`.
    fn withdraw(&self, q: &Rec) {
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "withdrawn",
            "--reason",
            "no longer needed",
            "--by",
            "session",
        ]);
    }

    /// The raiser settles `q`, a question waiting on a session, itself.
    fn settle(&self, q: &Rec) {
        let evidence = format!("event:{}:1", q.session);
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "settled",
            "--text",
            "settled",
            "--evidence",
            &evidence,
            "--by",
            "session",
        ]);
    }

    /// Session `by` answers `q` in free text; the answer's id.
    fn answer(&self, q: &Rec, by: &str) -> String {
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            by,
            "--text",
            "settled",
            "--by",
            "session",
        ])
        .json()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Rewrite the stored record at `path` with `edit`: a record the write
    /// path would refuse.
    fn plant(&self, path: &std::path::Path, edit: impl FnOnce(&mut Value)) {
        let mut body: Value = serde_json::from_slice(&std::fs::read(path).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        edit(&mut body);
        std::fs::write(path, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    /// Where the question `q` is stored.
    fn question_path(&self, q: &Rec) -> PathBuf {
        self.sessions()
            .join(&q.session)
            .join("ctx/koto/decisions")
            .join(&q.id)
    }

    /// Where answer `id`, recorded in `by` for a question of another
    /// session, is stored: in `by`'s aimed area under the raiser's id.
    fn answer_path(&self, q: &Rec, by: &str, id: &str) -> PathBuf {
        let raiser_id = q.identity.split('/').next().unwrap();
        self.sessions()
            .join(by)
            .join("ctx/koto/aimed")
            .join(raiser_id)
            .join(id)
    }

    /// An ask need `question` in `name` answered by its option `yes`: raised
    /// to the session `answerer`, answered there, then given the ask's
    /// options and the option.
    fn answered_by_option(&self, name: &str, question: &str, answerer: &str) -> Rec {
        let q = self.raise(name, question, None, &format!("session:{answerer}"));
        let a = self.answer(&q, answerer);
        let need = need_of_kind("ask");
        self.plant(&self.question_path(&q), |body| {
            body["subject"]["need_kind"] = need["need_kind"].clone();
            body["subject"]["options"] = need["options"].clone();
        });
        self.plant(&self.answer_path(&q, answerer, &a), |body| {
            body["subject"]["option"] = json!("yes");
        });
        q
    }

    /// The jobs of one session of tree `t`: the open needs it raises to the
    /// owner (`open` of them, from `first` on in the kind cycle) and,
    /// when `closed`, one withdrawn and one answered by option beside them.
    fn session_needs(
        &self,
        t: &str,
        name: &str,
        dispatcher: Option<&str>,
        open: usize,
        first: usize,
        closed: bool,
    ) -> Tree {
        let mut got = Tree::default();
        for k in 0..open {
            let kind = KINDS[(first + k) % KINDS.len()];
            let q = self.raise(name, &format!("n{k}"), kind, "person:owner");
            got.open.push(q.identity);
        }
        let is_target = name == target(t);
        // The busy run is at the limit, so the write path would refuse the
        // need it then withdraws.
        if (closed && name != busy(t)) || is_target {
            let w = self.raise(name, "gone", Some("check"), "person:owner");
            self.withdraw(&w);
            // The root has no dispatcher; its first mid answers instead.
            let answerer = dispatcher.map_or_else(|| mid(t, 0), str::to_string);
            let o = self.answered_by_option(name, "chosen", &answerer);
            if is_target {
                got.target.push((w.identity, "withdrawn", None));
                got.target.push((o.identity, "settled", Some("yes")));
            }
        }
        if is_target {
            let s = self.raise(name, "mine", None, &format!("session:{}", root(t)));
            self.settle(&s);
            got.target.push((s.identity, "settled", None));
        }
        if name == busy(t) {
            // The twenty-first, planted: the write path refuses it.
            let q = self.raise(name, "over", None, &format!("session:{}", root(t)));
            self.plant(&self.question_path(&q), |body| {
                body["subject"]["recipient"] = json!("person:owner");
            });
            got.open.push(q.identity);
        }
        got
    }
}

/// How many open needs each session of a tree raises through the write
/// path: twenty in the busy run (which gets a planted twenty-first), the
/// rest of `OPEN` spread over the other sessions.
fn spread(t: &str) -> Vec<(String, Option<String>, usize)> {
    let sessions = sessions_of(t);
    let others = sessions.len() - 1;
    let rest = OPEN - (LIMIT + 1);
    let mut out = Vec::new();
    let mut i = 0;
    for (name, dispatcher) in sessions {
        let n = if name == busy(t) {
            LIMIT
        } else {
            let n = rest / others + usize::from(i < rest % others);
            i += 1;
            n
        };
        assert!(name == busy(t) || n < LIMIT, "{name} would pass the limit");
        out.push((name, dispatcher, n));
    }
    out
}

fn build(store: &Store) -> Vec<Tree> {
    let mut trees = Vec::new();
    for t in TREES {
        // Every session first, each after its dispatcher: the root, then
        // each mid with its leaves on threads of their own.
        store.init(&root(t), None);
        std::thread::scope(|s| {
            for m in 0..MIDS {
                s.spawn(move || {
                    store.init(&mid(t, m), Some(&root(t)));
                    for l in 0..LEAVES {
                        store.init(&leaf(t, m, l), Some(&mid(t, m)));
                    }
                });
            }
        });

        let jobs = spread(t);
        let mut parts: Vec<Tree> = Vec::new();
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..THREADS)
                .map(|th| {
                    let jobs = &jobs;
                    s.spawn(move || {
                        (th..jobs.len())
                            .step_by(THREADS)
                            .map(|j| {
                                let (name, dispatcher, n) = &jobs[j];
                                store.session_needs(
                                    t,
                                    name,
                                    dispatcher.as_deref(),
                                    *n,
                                    j,
                                    j % 5 == 2,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for h in handles {
                parts.extend(h.join().unwrap());
            }
        });
        let mut tree = Tree::default();
        for p in parts {
            tree.open.extend(p.open);
            tree.target.extend(p.target);
        }
        tree.open.sort();
        trees.push(tree);
    }
    trees
}

/// Print a read's time, and hold it to the bound on a release build.
fn timed(what: &str, took: Duration) {
    println!("needs cost: {what}: {took:?}");
    if RELEASE {
        assert!(took < BOUND, "{what} took {took:?}");
    }
}

#[test]
fn the_needs_reads_answer_within_their_bounds_on_two_trees() {
    let store = Store::new();

    let started = Instant::now();
    let trees = build(&store);
    let generation = started.elapsed();
    let sessions = std::fs::read_dir(store.sessions())
        .unwrap()
        .filter(|e| {
            let e = e.as_ref().unwrap();
            e.path().is_dir() && !e.file_name().to_string_lossy().starts_with('.')
        })
        .count();
    println!(
        "needs cost: generated {sessions} sessions in two trees, {} and {} open needs, in \
         {generation:?}",
        trees[0].open.len(),
        trees[1].open.len(),
    );
    assert_eq!(sessions, 2 * (1 + MIDS * (1 + LEAVES)));
    for tree in &trees {
        assert_eq!(tree.open.len(), OPEN);
    }

    // A first run of a freshly built binary can pay for the OS checking
    // it, which isn't the read's cost.
    store.ok(&["version"]);

    // The scoped read from the first tree's root, three times in a row:
    // exactly that tree's open needs, the busy run named in `limits`.
    let x = &trees[0];
    let at = root(TREES[0]);
    for run in 1..=RUNS {
        let out = store.ok(&["decisions", "open", "--person", "owner", "--at", &at]);
        let read = out.json();
        let items = read["items"].as_array().unwrap();
        let mut listed: Vec<String> = items
            .iter()
            .map(|i| i["identity"].as_str().unwrap().to_string())
            .collect();
        listed.sort();
        assert_eq!(listed.len(), OPEN, "run {run}");
        assert_eq!(listed, x.open, "run {run}");
        assert!(
            items
                .iter()
                .all(|i| i["raised_by"].as_str().unwrap().starts_with("x-")),
            "run {run} listed another tree's need"
        );
        assert_eq!(
            read["limits"],
            json!([{"session": busy(TREES[0]), "open": LIMIT + 1, "limit": LIMIT}]),
            "run {run}"
        );
        assert_eq!(read["unread"], json!([]), "run {run}");
        timed(
            &format!("decisions open --person owner --at {at}, run {run}"),
            out.took,
        );
    }

    // The needs read of the session holding a need in every state.
    let name = target(TREES[0]);
    let out = store.ok(&["decisions", "raised", &name, "--format", "v1"]);
    let read = out.json();
    let needs = read["needs"].as_array().unwrap();
    let open_here = needs.iter().filter(|n| n["state"] == "open").count();
    assert!(open_here > 0, "{read}");
    assert_eq!(needs.len(), open_here + x.target.len(), "{read}");
    for (identity, state, option) in &x.target {
        let n = needs
            .iter()
            .find(|n| n["identity"] == identity.as_str())
            .unwrap_or_else(|| panic!("{identity} not listed: {read}"));
        assert_eq!(n["state"], *state, "{n}");
        match option {
            Some(label) => {
                assert_eq!(n["option"], *label, "{n}");
                assert_eq!(n["meaning"], "confirmed", "{n}");
            }
            None => assert!(n.get("option").is_none(), "{n}"),
        }
    }
    for n in needs.iter().filter(|n| n["state"] == "open") {
        assert!(
            x.open
                .contains(&n["identity"].as_str().unwrap().to_string()),
            "{n}"
        );
    }
    timed(&format!("decisions raised {name}"), out.took);

    store.tmp.close().unwrap();
}
