//! A person's answer read on other machines: the machine key `koto owner
//! trust` makes, the attestation `koto decisions answer` signs with it, and
//! the reading every other machine gives it against its own trust list.
//!
//! The tests run scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`: the answer is recorded on machine B, under an
//! anchor dispatched from machine A, and read on A and on a third home.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use fake_s3::FakeS3;
use fleet_home::*;
use prompt_fixture as fx;
use serde_json::{json, Value};

// --- Helpers ---------------------------------------------------------------

/// A root anchor.
fn root(home: &Home, harness: &str) -> String {
    home.anchor_with(harness, &[], &["--observed-key", "k"])
}

/// The anchor for `harness` on `home`, dispatched by `dispatcher` on `on`.
fn child(home: &Home, harness: &str, dispatcher: &str, on: &Home, s3: &FakeS3) -> String {
    let prefix = prefix_of(s3, on, dispatcher);
    home.anchor_with(
        harness,
        &[
            ("KOTO_DISPATCHER_ANCHOR", dispatcher),
            ("KOTO_DISPATCHER_PREFIX", &prefix),
        ],
        &["--observed-key", "k"],
    )
}

fn id_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().1
}

fn sid_of(identity: &str) -> &str {
    identity.split_once('/').unwrap().0
}

/// A fresh call id for one more question-tool call in this test's record.
fn next_call() -> String {
    static N: AtomicU32 = AtomicU32::new(100);
    format!(
        "toolu_ZQXMARKERcall{:012}",
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Install a question-tool call showing `ask` (as `koto owner trust`
/// prints it) whose result is the owner's pick of `pick`, and return the
/// pointer to it.
fn owner_reply(ask: &Value, pick: &str) -> String {
    owner_card(ask, |result, question| {
        result["answers"][question] = json!(pick);
    })
}

/// [`owner_reply`] with the card's result, picked `Yes`, changed by `edit`,
/// which gets the result and the question's text.
fn owner_card(ask: &Value, edit: impl Fn(&mut Value, &str)) -> String {
    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let call = next_call();
    let mut lines = fx::with_call(&lines, &call);
    let wanted = ask["question"].as_str().unwrap();
    let text = serde_json::to_string(&lines)
        .unwrap()
        .replace(&question, wanted)
        .replace(&labels[0], "Yes")
        .replace(&labels[1], "No");
    lines = serde_json::from_str(&text).unwrap();
    edit(&mut lines[1]["toolUseResult"], wanted);
    let header = ask["header"].as_str().unwrap();
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[header]),
    );
    format!("{}/{call}/1", fx::harness())
}

/// `koto owner trust <args>` on `home` in this test's harness session.
fn trust_run(home: &Home, args: &[&str]) -> Out {
    let mut all = vec!["owner", "trust"];
    all.extend_from_slice(args);
    home.run_env(&[("CLAUDE_CODE_SESSION_ID", fx::harness().as_str())], &all)
}

/// `koto owner trust <args>` on `home`, allowed by the owner: refused
/// first with the question to ask, then run with the owner's `Yes`.
fn trust(home: &Home, args: &[&str]) -> Value {
    let first = trust_run(home, args);
    if first.code == Some(0) {
        return first.json();
    }
    let refusal = first.json();
    assert_eq!(first.code, Some(2), "{}\n{}", first.stdout, first.stderr);
    assert_eq!(refusal["code"], "owner_turn_required", "{refusal}");
    let pointer = owner_reply(&refusal["ask"], "Yes");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(home, &with);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()
}

/// Create `home`'s key; its public key.
fn make_key(home: &Home) -> String {
    let made = trust(home, &[]);
    assert_eq!(made["machine"], home.machine.as_str(), "{made}");
    made["public_key"].as_str().unwrap().to_string()
}

/// On `reader`, trust `signer`'s key under `signer`'s alias.
fn add(reader: &Home, signer: &Home, key: &str) -> Value {
    trust(reader, &["--add", &signer.machine, "--key", key])
}

fn trust_file(home: &Home) -> PathBuf {
    home.home.join(".koto/owner/trusted-machines.json")
}

fn key_file(home: &Home) -> PathBuf {
    home.home.join(".koto/owner/signing-key")
}

/// Raise `question` to the owner in `session` on `home`, with question
/// content the accepted fixture shows; its identity and the prompt header.
fn raise_person(home: &Home, session: &str, question: &str) -> (String, String) {
    let lines = fx::lines("accepted");
    let (text, labels) = fx::shown(&lines, 1);
    let content = fx::content(&text, &labels);
    let packet = format!("packet={}", fx::packet(&content));
    // An ask reaching a person cites the raiser's own undecided attempt
    // (DESIGN-typed-needs.md, Decision 6).
    let attempt = home.ok(&[
        "decisions",
        "record",
        session,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        &format!("what=could not decide {question}"),
        "--subject",
        "result=undecided",
        "--by",
        "session",
    ]);
    let basis = format!("{session}:{}", attempt["id"].as_str().unwrap());
    let q = home.ok(&[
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
        "recipient=person:owner",
        "--subject",
        &packet,
        "--basis",
        &basis,
        "--by",
        "session",
    ]);
    let id = q["id"].as_str().unwrap().to_string();
    let identity = format!("{}/{id}", q["decision"]["session"]["id"].as_str().unwrap());
    let file = home.ws.join(format!("content-{id}.json"));
    std::fs::write(&file, &content).unwrap();
    let wrote = home.ok(&[
        "decisions",
        "content",
        "write",
        session,
        &id,
        "--file",
        file.to_str().unwrap(),
    ]);
    (
        identity,
        wrote["prompt_header"].as_str().unwrap().to_string(),
    )
}

/// The owner answers question `identity` (raised in `raiser`, prompt
/// header `header`) from session `answerer` on `home`; the stored answer.
fn person_answer(home: &Home, raiser: &str, identity: &str, header: &str, answerer: &str) -> Value {
    let lines = fx::lines("accepted");
    let call = next_call();
    let lines = fx::with_call(&lines, &call);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[header]),
    );
    let pointer = format!("{}/{call}/1", fx::harness());
    let out = home.run_env(
        &[("CLAUDE_CODE_SESSION_ID", fx::harness().as_str())],
        &[
            "decisions",
            "answer",
            raiser,
            id_of(identity),
            "--in",
            answerer,
            "--by",
            "person:owner",
            "--prompt",
            &pointer,
        ],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()
}

fn history(home: &Home, identity: &str) -> Value {
    home.ok(&["decisions", "history", identity])
}

fn listed(read: &Value, identity: &str) -> Option<Value> {
    read["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {read}"))
        .iter()
        .find(|i| i["identity"] == identity)
        .cloned()
}

fn gate(home: &Home, at: &str) -> (Option<i32>, Value) {
    let out = home.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        at,
        "--gate",
    ]);
    let v = out.json();
    (out.code, v)
}

/// The bucket key of the answer `answer_id` to question `identity`.
fn answer_key(s3: &FakeS3, identity: &str, answer_id: &str) -> String {
    let suffix = format!("/ctx/koto/aimed/{}/{answer_id}", sid_of(identity));
    let found: Vec<String> = s3
        .keys()
        .into_iter()
        .filter(|k| k.ends_with(&suffix))
        .collect();
    assert_eq!(found.len(), 1, "{suffix}: {found:?}");
    found.into_iter().next().unwrap()
}

/// Rewrite the answer `answer_id` wherever it is stored: in the bucket and
/// under each of `homes`.
fn rewrite(
    s3: &FakeS3,
    homes: &[&Home],
    identity: &str,
    answer_id: &str,
    change: impl Fn(&mut Value),
) {
    let apply = |bytes: &[u8]| -> Vec<u8> {
        let mut body: Value = serde_json::from_slice(bytes).unwrap();
        change(&mut body);
        let mut out = serde_json::to_vec(&body).unwrap();
        out.push(b'\n');
        out
    };
    let key = answer_key(s3, identity, answer_id);
    s3.put(&key, &apply(&s3.object(&key).unwrap()));
    let rel = format!("ctx/koto/aimed/{}/{answer_id}", sid_of(identity));
    for home in homes {
        for path in files_under(&home.home.join(".koto/sessions")) {
            if path.to_string_lossy().ends_with(&rel) {
                let bytes = std::fs::read(&path).unwrap();
                std::fs::write(&path, apply(&bytes)).unwrap();
            }
        }
    }
}

fn files_under(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && !p.is_symlink() {
            out.extend(files_under(&p));
        } else if p.is_file() {
            out.push(p);
        }
    }
    out
}

/// Machine A holds the root anchor and reads; machine B holds the worker
/// that raises the question and the session `ans` the owner answers from;
/// machine C holds another worker under the same root and trusts nobody.
struct Scene {
    s3: FakeS3,
    a: Home,
    b: Home,
    c: Home,
    top: String,
    worker: String,
    other: String,
}

fn scene() -> Scene {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let c = Home::new(&s3, "machine-c");
    let top = root(&a, "top");
    let worker = child(&b, "worker", &top, &a, &s3);
    let other = child(&c, "other", &top, &a, &s3);
    b.held("ans", &worker);
    Scene {
        s3,
        a,
        b,
        c,
        top,
        worker,
        other,
    }
}

/// A question raised in B's worker and answered by the owner on B; the
/// question's identity, its header and the answer.
fn answered(s: &Scene, question: &str) -> (String, String, Value) {
    let (identity, header) = raise_person(&s.b, &s.worker, question);
    let answer = person_answer(&s.b, &s.worker, &identity, &header, "ans");
    (identity, header, answer)
}

/// The scene with B's key made and trusted on A.
fn trusted_scene() -> (Scene, String) {
    let s = scene();
    let key = make_key(&s.b);
    add(&s.a, &s.b, &key);
    (s, key)
}

fn att(h: &Value) -> &Value {
    &h["answer"]["attestation"]
}

/// `koto decisions show ans <answer>` on `reader`.
fn read_on(reader: &Home, s: &Scene, answer: &Value) -> Value {
    show_from(reader, &s.b, "ans", answer["id"].as_str().unwrap())
}

/// Question `identity` as `reader`'s combined read at the root lists it,
/// when it lists it open. `reader` holds the root.
fn open_on(reader: &Home, s: &Scene, identity: &str) -> Option<Value> {
    listed(&reader.fleet_read(&s.top), identity)
}

// --- Key and trust list ----------------------------------------------------

#[test]
fn the_key_is_made_once_and_the_trust_list_adds_removes_and_lists() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");

    let made = trust(&b, &[]);
    assert_eq!(made["machine"], "machine-b");
    assert_eq!(made["created"], true);
    let key = made["public_key"].as_str().unwrap().to_string();
    assert_eq!(key.len(), 64, "{made}");
    assert!(made["fingerprint"].as_str().unwrap().starts_with("sha256:"));
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(key_file(&b))
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode & 0o777, 0o600);

    // A second run shows the same key and needs no turn.
    let again = trust_run(&b, &[]);
    assert_eq!(again.code, Some(0), "{}", again.stdout);
    let again = again.json();
    assert_eq!(again["public_key"], key.as_str());
    assert_eq!(again["created"], false);

    let added = add(&a, &b, &key);
    assert_eq!(added["changed"], true, "{added}");
    let list = a.ok(&["owner", "trust", "--list"]);
    let trusted = list["trusted"].as_array().unwrap();
    assert_eq!(trusted.len(), 1, "{list}");
    assert_eq!(trusted[0]["alias"], "machine-b");
    assert_eq!(trusted[0]["public_key"], key.as_str());
    assert_eq!(trusted[0]["fingerprint"], made["fingerprint"]);
    assert_eq!(list["own"], Value::Null, "A made no key: {list}");

    trust(&a, &["--remove", "machine-b"]);
    let list = a.ok(&["owner", "trust", "--list"]);
    assert_eq!(list["trusted"], json!([]), "{list}");
    assert_eq!(list["removed"][0]["alias"], "machine-b", "{list}");
}

#[test]
fn the_private_key_never_leaves_the_machine() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, _, answer) = answered(&s, "which-way");
    let seed_hex = std::fs::read_to_string(key_file(&s.b)).unwrap();
    let seed_hex = seed_hex.trim().to_string();
    assert_eq!(seed_hex.len(), 64);
    let seed = hex::decode(&seed_hex).unwrap();

    let mut outputs = vec![answer.to_string()];
    for home in [&s.a, &s.b, &s.c] {
        for args in [
            vec!["owner", "trust"],
            vec!["owner", "trust", "--list"],
            vec!["decisions", "history", identity.as_str()],
        ] {
            let out = home.run_env(&[("CLAUDE_CODE_SESSION_ID", fx::harness().as_str())], &args);
            outputs.push(out.stdout);
            outputs.push(out.stderr);
        }
    }
    outputs.push(s.a.fleet_read(&s.top).to_string());
    let upper = seed_hex.to_uppercase();
    for o in &outputs {
        assert!(!o.contains(&seed_hex) && !o.contains(&upper), "{o}");
    }
    for key in s.s3.keys() {
        let bytes = s.s3.object(&key).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(&seed_hex), "{key}");
        assert!(
            !bytes.windows(seed.len()).any(|w| w == seed.as_slice()),
            "{key}"
        );
        assert!(!key.contains("owner/"), "{key}");
    }
    // Nothing else under the homes holds the seed but the key file.
    for home in [&s.a, &s.b, &s.c] {
        for path in files_under(&home.home) {
            if path == key_file(&s.b) {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(&seed_hex), "{}", path.display());
            assert!(
                !bytes.windows(seed.len()).any(|w| w == seed.as_slice()),
                "{}",
                path.display()
            );
        }
    }
}

#[test]
fn the_trust_list_changes_only_in_a_turn_the_owner_typed() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let key = make_key(&b);
    let other_key = {
        let other = Home::new(&s3, "machine-x");
        make_key(&other)
    };
    add(&a, &b, &key);
    let before = std::fs::read(trust_file(&a)).unwrap();
    let unchanged = || assert_eq!(std::fs::read(trust_file(&a)).unwrap(), before);
    let args = ["--add", "machine-x", "--key", other_key.as_str()];

    // No turn at all.
    let out = trust_run(&a, &args);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    let refusal = out.json();
    assert_eq!(refusal["code"], "owner_turn_required");
    assert!(
        refusal["error"]
            .as_str()
            .unwrap()
            .contains("needs a turn the owner typed"),
        "{refusal}"
    );
    unchanged();
    let ask = refusal["ask"].clone();

    // A background session: no harness session drives the command.
    let pointer = owner_reply(&ask, "Yes");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = a.run(
        &["owner", "trust"]
            .iter()
            .chain(&with)
            .copied()
            .collect::<Vec<_>>(),
    );
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    assert_eq!(out.json()["code"], "owner_turn_required");
    unchanged();

    // An agent's own tool call: the result didn't come from the owner.
    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let call = next_call();
    let text = serde_json::to_string(&fx::with_call(&lines, &call))
        .unwrap()
        .replace(&question, ask["question"].as_str().unwrap())
        .replace(&labels[0], "Yes")
        .replace(&labels[1], "No")
        .replace("user_temporary", "ZQX-MARKER agent");
    let lines: Vec<Value> = serde_json::from_str(&text).unwrap();
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[ask["header"].as_str().unwrap()]),
    );
    let pointer = format!("{}/{call}/1", fx::harness());
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(&a, &with);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    assert!(out.stdout.contains("'result' check"), "{}", out.stdout);
    unchanged();

    // The owner said no.
    let pointer = owner_reply(&ask, "No");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(&a, &with);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    unchanged();

    // A reply to another change doesn't allow this one.
    let remove = trust_run(&a, &["--remove", "machine-b"]).json();
    let pointer = owner_reply(&remove["ask"], "Yes");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(&a, &with);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    unchanged();

    // The owner's yes, once; the same reply can't allow a second change.
    let pointer = owner_reply(&ask, "Yes");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(&a, &with);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let after = std::fs::read(trust_file(&a)).unwrap();
    assert_ne!(after, before);
    let out = trust_run(&a, &["--remove", "machine-x", "--prompt", pointer.as_str()]);
    assert_eq!(out.code, Some(2), "{}", out.stdout);
    assert_eq!(std::fs::read(trust_file(&a)).unwrap(), after);
}

/// A card that ended without an answer allows no change, whatever text its
/// result holds.
#[test]
fn a_card_without_an_answer_changes_no_trust() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let key = make_key(&b);
    let args = ["--add", "machine-b", "--key", key.as_str()];
    let ask = trust_run(&a, &args).json()["ask"].clone();
    let before = std::fs::read(trust_file(&a)).ok();

    type Edit = fn(&mut Value, &str);
    let cases: [(&str, Edit); 4] = [
        ("marked", |r, q| {
            r["annotations"][q] = json!({"unanswered": "skipped"});
        }),
        ("closed after a wait", |r, _| {
            r["afkTimeoutMs"] = json!(60_000);
        }),
        ("no preference", |r, q| {
            r["answers"][q] = json!("[No preference]");
        }),
        ("no answer", |r, _| r["answers"] = json!({})),
    ];
    for (what, edit) in cases {
        let pointer = owner_card(&ask, edit);
        let mut with = args.to_vec();
        with.extend(["--prompt", pointer.as_str()]);
        let out = trust_run(&a, &with);
        assert_eq!(out.code, Some(2), "{what}: {}", out.stdout);
        let refusal = out.json();
        assert_eq!(refusal["code"], "owner_turn_required", "{what}: {refusal}");
        let message = refusal["error"].as_str().unwrap();
        assert!(
            message.contains("ended without an answer"),
            "{what}: {message}"
        );
        // No question of a session is open here.
        assert!(!message.contains("still open"), "{what}: {message}");
        assert_eq!(std::fs::read(trust_file(&a)).ok(), before, "{what}");
    }

    // The same card with the owner's pick allows it.
    let pointer = owner_reply(&ask, "Yes");
    let mut with = args.to_vec();
    with.extend(["--prompt", pointer.as_str()]);
    let out = trust_run(&a, &with);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
}

#[test]
fn keys_planted_in_the_bucket_change_nothing_and_their_answers_read_unverified() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let before = std::fs::read(trust_file(&s.a)).unwrap();
    // A key planted where another machine might look for one.
    let planted = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
    let planted_pub = hex::encode(planted.verifying_key().to_bytes());
    let entry = json!({"v": 1, "trusted": [{"alias": "machine-z", "public_key": planted_pub, "at": "x"}], "removed": []});
    for key in s.s3.keys() {
        if let Some(prefix) = key.split('/').next() {
            s.s3.put(
                &format!("{prefix}/owner/trusted-machines.json"),
                entry.to_string().as_bytes(),
            );
            s.s3.put(
                &format!("{prefix}/trusted-machines.json"),
                entry.to_string().as_bytes(),
            );
        }
    }
    let (identity, _, answer) = answered(&s, "which-way");
    // Re-signed with the planted key, as machine-z and as machine-b.
    for machine in ["machine-z", "machine-b"] {
        rewrite(
            &s.s3,
            &[&s.a],
            &identity,
            answer["id"].as_str().unwrap(),
            |b| {
                let mut a: koto::decisions::attest::Attestation =
                    serde_json::from_value(b["attestation"].clone()).unwrap();
                a.machine = machine.to_string();
                b["attestation"] = serde_json::to_value(a.sign(&planted)).unwrap();
            },
        );
        let r = read_on(&s.a, &s, &answer);
        assert_ne!(r["reading"], "verified", "{r}");
        assert_eq!(r["attestation"]["reading"], "unverified", "{r}");
        let want = if machine == "machine-b" {
            "signature"
        } else {
            "untrusted_key"
        };
        assert_eq!(r["attestation"]["reason"], want, "{r}");
    }
    assert!(open_on(&s.a, &s, &identity).is_some());
    assert_eq!(std::fs::read(trust_file(&s.a)).unwrap(), before);
    let list = s.a.ok(&["owner", "trust", "--list"]);
    assert_eq!(list["trusted"].as_array().unwrap().len(), 1, "{list}");
}

// --- Signing and reading ---------------------------------------------------

#[test]
fn with_no_key_the_answer_is_unsigned_and_every_reader_says_why() {
    let _records = fx::Records::new();
    let s = scene();
    let (identity, _, answer) = answered(&s, "which-way");
    let body = &answer["decision"];
    assert_eq!(body.get("attestation"), None, "{body}");
    assert_eq!(body["unsigned"], "no_key", "{body}");
    for reader in [&s.a, &s.c] {
        let r = read_on(reader, &s, &answer);
        assert_ne!(r["reading"], "verified", "{r}");
        assert_eq!(r["attestation"]["reading"], "unverified", "{r}");
        assert_eq!(r["attestation"]["reason"], "no_key", "{r}");
    }
    let it = open_on(&s.a, &s, &identity).expect("listed");
    assert_eq!(
        it["unverified_answers"][0]["attestation"]["reason"], "no_key",
        "{it}"
    );
    // The recording machine's own check still applies there.
    let h = history(&s.b, &identity);
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    assert_eq!(att(&h)["reason"], "no_key", "{h}");
}

#[test]
fn a_prompt_that_fails_the_check_signs_nothing_even_with_a_key() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, header) = raise_person(&s.b, &s.worker, "which-way");
    // The call showed a question other than the stored content.
    let mut lines = fx::lines("accepted");
    fx::questions_mut(&mut lines)[0]["question"] = json!("ZQX-MARKER another question");
    let call = next_call();
    let lines = fx::with_call(&lines, &call);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&header]),
    );
    let pointer = format!("{}/{call}/1", fx::harness());
    let out = s.b.run_env(
        &[("CLAUDE_CODE_SESSION_ID", fx::harness().as_str())],
        &[
            "decisions",
            "answer",
            &s.worker,
            id_of(&identity),
            "--in",
            "ans",
            "--by",
            "person:owner",
            "--prompt",
            &pointer,
        ],
    );
    assert_eq!(out.code, Some(2), "{}\n{}", out.stdout, out.stderr);
    assert!(!out.stdout.contains("\"attestation\""), "{}", out.stdout);
    // Nothing aimed at the question was written, signed or not.
    let aimed = format!("/ctx/koto/aimed/{}/", sid_of(&identity));
    assert!(
        !s.s3.keys().iter().any(|k| k.contains(&aimed)),
        "{:?}",
        s.s3.keys()
    );
    assert!(open_on(&s.a, &s, &identity).is_some());
}

#[test]
fn a_trusted_machines_answer_reads_verified_and_unverified_where_it_isnt_trusted() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, _, answer) = answered(&s, "which-way");
    let signed = &answer["decision"]["attestation"];
    assert_eq!(signed["machine"], "machine-b", "{answer}");
    assert_eq!(signed["question"], identity.as_str());
    assert_eq!(signed["sequence"], 1);
    assert_eq!(signed["signature"].as_str().unwrap().len(), 128);
    assert_eq!(answer["decision"].get("unsigned"), None);

    let r = read_on(&s.a, &s, &answer);
    assert_eq!(r["reading"], "verified", "{r}");
    assert_eq!(r["attestation"]["reading"], "verified", "{r}");
    assert_eq!(r["attestation"]["signer"], "machine-b", "{r}");
    assert!(open_on(&s.a, &s, &identity).is_none());

    let r = read_on(&s.c, &s, &answer);
    assert_eq!(r["reading"], "a remote session's answer", "{r}");
    assert_eq!(r["attestation"]["reading"], "unverified", "{r}");
    assert_eq!(r["attestation"]["reason"], "untrusted_key", "{r}");

    // On B, which signed it, it reads verified by its own key.
    let h = history(&s.b, &identity);
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    assert_eq!(att(&h)["signer"], "machine-b", "{h}");
}

/// `koto decisions show session id` on `reader`, run from `holder`'s
/// workspace so the session is found under its prefix.
fn show_from(reader: &Home, holder: &Home, session: &str, id: &str) -> Value {
    let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
    let o = koto_command::koto_std()
        .env_clear()
        .current_dir(&holder.ws)
        .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
        .env("HOME", &reader.home)
        .env(
            koto_command::TEST_ACCOUNT_HOME,
            koto_command::test_account_home(),
        )
        .env("XDG_CACHE_HOME", &reader.cache)
        .env("KOTO_MACHINE_NAME", &reader.machine)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", &reader.endpoint)
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
        .args(["decisions", "show", session, id])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_str(stdout.trim()).unwrap()
}

#[test]
fn forged_attestations_are_refused_with_the_check_that_failed() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, _, answer) = answered(&s, "which-way");
    let aid = answer["id"].as_str().unwrap().to_string();
    let original = answer["decision"].clone();
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "signature",
            Box::new(|b| {
                let sig = b["attestation"]["signature"].as_str().unwrap().to_string();
                let flipped = if sig.starts_with('0') { "1" } else { "0" };
                b["attestation"]["signature"] = json!(format!("{flipped}{}", &sig[1..]));
            }),
        ),
        (
            "option",
            Box::new(|b| b["subject"]["text"] = json!("ZQX-MARKER q1 option b")),
        ),
        (
            "content_digest",
            Box::new(|b| {
                b["attestation"]["content_digest"] = json!(format!("sha256:{}", "0".repeat(64)))
            }),
        ),
        (
            "option",
            Box::new(|b| b["attestation"]["option"] = json!("ZQX-MARKER q1 option b")),
        ),
        (
            "signature",
            Box::new(|b| {
                b["subject"]["text"] = json!("ZQX-MARKER q1 option b");
                b["attestation"]["option"] = json!("ZQX-MARKER q1 option b");
            }),
        ),
        (
            "signature",
            Box::new(|b| b["attestation"]["sequence"] = json!(9)),
        ),
    ];
    for (want, change) in cases {
        rewrite(&s.s3, &[&s.a], &identity, &aid, |b| {
            *b = original.clone();
            change(b);
        });
        let r = read_on(&s.a, &s, &answer);
        assert_ne!(r["reading"], "verified", "{want}: {r}");
        assert_eq!(r["attestation"]["reason"], want, "{r}");
        assert!(open_on(&s.a, &s, &identity).is_some(), "{want}");
    }
    // Restored, it reads verified again.
    rewrite(&s.s3, &[&s.a], &identity, &aid, |b| *b = original.clone());
    assert_eq!(read_on(&s.a, &s, &answer)["reading"], "verified");
}

#[test]
fn an_attestation_replayed_to_another_question_fails() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (first, _, one) = answered(&s, "first");
    let (second, _, two) = answered(&s, "second");
    let signed = one["decision"]["attestation"].clone();
    rewrite(&s.s3, &[&s.a], &second, two["id"].as_str().unwrap(), |b| {
        b["attestation"] = signed.clone();
    });
    let r = read_on(&s.a, &s, &two);
    assert_eq!(r["attestation"]["reason"], "question", "{r}");
    assert!(open_on(&s.a, &s, &second).is_some());
    assert_eq!(read_on(&s.a, &s, &one)["reading"], "verified");
    assert!(open_on(&s.a, &s, &first).is_none());
}

#[test]
fn changed_question_content_fails_the_digest() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, _, answer) = answered(&s, "which-way");
    // The question's stored digest changed after the answer was signed.
    let suffix = format!("/ctx/koto/decisions/{}", id_of(&identity));
    let key =
        s.s3.keys()
            .into_iter()
            .find(|k| k.ends_with(&suffix) && k.contains(&format!("/{}/", s.worker)))
            .unwrap_or_else(|| panic!("no question object {suffix}: {:?}", s.s3.keys()));
    let mut q: Value = serde_json::from_slice(&s.s3.object(&key).unwrap()).unwrap();
    q["subject"]["packet"] = json!(format!("sha256:{}", "1".repeat(64)));
    let mut bytes = serde_json::to_vec(&q).unwrap();
    bytes.push(b'\n');
    s.s3.put(&key, &bytes);
    let r = read_on(&s.a, &s, &answer);
    assert_eq!(r["attestation"]["reason"], "content_digest", "{r}");
    assert_ne!(r["reading"], "verified", "{r}");
}

/// The run that asked was moved aside and then replaced (koto#1482). The
/// signed answer reads as it does after the replace alone: verified, and not
/// once the question no longer names the content that was signed.
#[test]
fn a_signed_answer_reads_after_a_move_aside_and_a_replace_as_after_the_replace() {
    let _records = fx::Records::new();
    for changed in [false, true] {
        let readings = [false, true].map(|moved| {
            let (s, _) = trusted_scene();
            let floor = "koto-floor.v1.0.1.0";
            s.s3.put(floor, b"");
            let day = std::time::Duration::from_secs(24 * 60 * 60);
            let yesterday = std::time::SystemTime::now() - day;
            s.s3.set_last_modified(floor, yesterday);
            let env = [
                ("KOTO_ANCHOR", s.worker.as_str()),
                ("KOTO_TEST_REPLACE_FLOOR", "0.1.0"),
            ];
            let run = |args: &[&str]| {
                let o = s.b.run_env(&env, args);
                assert_eq!(o.code, Some(0), "{args:?}\n{}\n{}", o.stdout, o.stderr);
            };
            s.b.held("w", &s.worker);
            let (identity, header) = raise_person(&s.b, "w", "which-way");
            let answer = person_answer(&s.b, "w", &identity, &header, "ans");
            run(&["next", "w", "--no-cleanup"]);
            let mut name = "w";
            if moved {
                let template = s.b.ws.join("work.md");
                let init = ["init", "w", "--template", template.to_str().unwrap()];
                run(&[&init[..], &["--replace-terminal"]].concat());
                name = "w_r1";
            }
            run(&["session", "replace", name]);
            if changed {
                let at = s.b.home.join(".koto/sessions").join(name);
                let file = at.join("ctx/koto/decisions").join(id_of(&identity));
                let mut q: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
                q["subject"]["packet"] = json!(format!("sha256:{}", "1".repeat(64)));
                std::fs::write(&file, serde_json::to_vec(&q).unwrap()).unwrap();
            }
            let h = history(&s.b, &identity);
            let shown =
                s.b.ok(&["decisions", "show", "ans", answer["id"].as_str().unwrap()]);
            json!({
                "standing": h["standing"],
                "reading": h["answer"]["reading"],
                "stored": h["question"]["content_stored"],
                "attestation": shown["attestation"],
            })
        });
        let [replaced, moved] = readings;
        assert_eq!(moved, replaced);
        let expected = if changed {
            ("open", "unverified")
        } else {
            ("answered", "verified")
        };
        assert_eq!(moved["standing"], expected.0, "{moved}");
        assert_eq!(moved["attestation"]["reading"], expected.1, "{moved}");
    }
}

#[test]
fn the_highest_sequence_wins_and_a_newer_timestamp_doesnt_displace_it() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, header, first) = answered(&s, "which-way");
    let second = person_answer(&s.b, &s.worker, &identity, &header, "ans");
    assert_eq!(second["decision"]["attestation"]["sequence"], 2, "{second}");
    let h = history(&s.b, &identity);
    assert_eq!(h["answer"]["id"], second["id"], "{h}");
    // The older answer re-written with a later time: the sequence is
    // signed and the time isn't, so the signature still checks and the
    // later sequence still wins.
    rewrite(
        &s.s3,
        &[&s.a, &s.b],
        &identity,
        first["id"].as_str().unwrap(),
        |b| b["time"] = json!("2999-01-01T00:00:00.000Z"),
    );
    let h = history(&s.b, &identity);
    assert_eq!(h["answer"]["id"], second["id"], "{h}");
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    for a in [&first, &second] {
        let r = read_on(&s.a, &s, a);
        assert_eq!(r["reading"], "verified", "{r}");
    }
    assert_eq!(read_on(&s.a, &s, &first)["attestation"]["sequence"], 1);
    assert_eq!(read_on(&s.a, &s, &second)["attestation"]["sequence"], 2);
}

#[test]
fn removing_a_machine_makes_all_its_answers_unverified_and_names_it() {
    let _records = fx::Records::new();
    let (s, _) = trusted_scene();
    let (identity, _, answer) = answered(&s, "which-way");
    // A backdated copy among them.
    rewrite(
        &s.s3,
        &[&s.a],
        &identity,
        answer["id"].as_str().unwrap(),
        |b| b["time"] = json!("2001-01-01T00:00:00.000Z"),
    );
    assert_eq!(read_on(&s.a, &s, &answer)["reading"], "verified");
    trust(&s.a, &["--remove", "machine-b"]);
    let r = read_on(&s.a, &s, &answer);
    assert_ne!(r["reading"], "verified", "{r}");
    assert_eq!(r["attestation"]["reason"], "removed_signer", "{r}");
    assert_eq!(r["attestation"]["removed_signer"], "machine-b", "{r}");
    let it = open_on(&s.a, &s, &identity).expect("listed again");
    assert_eq!(
        it["unverified_answers"][0]["attestation"]["removed_signer"], "machine-b",
        "{it}"
    );
}

#[test]
fn the_gate_closes_a_question_only_on_a_verified_answer() {
    let _records = fx::Records::new();
    let s = scene();
    // Unsigned: A's gate keeps the question open.
    let (unsigned, header, _) = answered(&s, "unsigned");
    let (code, v) = gate(&s.a, &s.top);
    assert_ne!(code, Some(0), "{v}");
    assert_eq!(v["pass"], false, "{v}");
    let key = make_key(&s.b);
    add(&s.a, &s.b, &key);
    // Still open: that answer carries no attestation.
    let read = s.a.fleet_read(&s.top);
    let it = listed(&read, &unsigned).unwrap_or_else(|| panic!("{read}"));
    assert_eq!(
        it["unverified_answers"][0]["attestation"]["reason"], "no_key",
        "{it}"
    );
    // A signed answer closes it.
    person_answer(&s.b, &s.worker, &unsigned, &header, "ans");
    let (code, v) = gate(&s.a, &s.top);
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["pass"], true, "{v}");
}

#[test]
fn an_answer_from_an_older_koto_reads_unverified_without_failing_the_read() {
    let _records = fx::Records::new();
    let s = scene();
    let (identity, _, answer) = answered(&s, "which-way");
    // As a koto before attestations wrote it: no attestation, no reason.
    // B's own copy stays as recorded: its host note is sealed to those
    // bytes, the way an older koto's note is sealed to its own.
    rewrite(
        &s.s3,
        &[&s.a],
        &identity,
        answer["id"].as_str().unwrap(),
        |b| {
            b.as_object_mut().unwrap().remove("unsigned");
        },
    );
    let r = read_on(&s.a, &s, &answer);
    assert_eq!(r["attestation"]["reading"], "unverified", "{r}");
    assert_eq!(r["attestation"]["reason"], "no_attestation", "{r}");
    assert!(open_on(&s.a, &s, &identity).is_some());
    // The recording machine's harness check still holds.
    let h = history(&s.b, &identity);
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    assert_eq!(h["open"], false, "{h}");
}

#[test]
fn the_combined_read_lists_until_a_trusted_answer_and_says_why() {
    let _records = fx::Records::new();
    let s = scene();
    let key = make_key(&s.b);
    let (identity, _, answer) = answered(&s, "which-way");
    // Not trusted yet on A: listed, with the answer and why it doesn't count.
    let read = s.a.fleet_read(&s.top);
    let it = listed(&read, &identity).unwrap_or_else(|| panic!("{read}"));
    let un = &it["unverified_answers"][0];
    assert_eq!(un["id"], answer["id"], "{it}");
    assert_eq!(un["session"], "ans");
    assert_eq!(un["attestation"]["reason"], "untrusted_key", "{it}");
    assert_eq!(un["attestation"]["machine"], "machine-b");
    // Trusted: answered, so no longer listed.
    add(&s.a, &s.b, &key);
    let read = s.a.fleet_read(&s.top);
    assert!(listed(&read, &identity).is_none(), "{read}");
    let _ = (&s.c, &s.other);
}
