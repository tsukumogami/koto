use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::decisions::body::KINDS;
use crate::decisions::children::tests::{is_root, Tree};
use crate::decisions::read::Entry;
use crate::decisions::standing::Index;
use crate::engine::persistence::SupersedeFence;
use crate::engine::types::{EventPayload, SupersedeActor};
use crate::session::anchor::close_name;
use crate::session::links::link_key;
use crate::session::state_file_name;

/// A record `id` of `kind` that `holder` aims at `raiser`'s question.
fn record(id: &str, kind: &str, outcome: &str) -> DecisionBody {
    let observed = |v: &str| json!({"value": v, "source": "observed"});
    serde_json::from_value(json!({
        "v": 1,
        "id": id,
        "session": {"name": "holder", "id": "0e0fd616-b639-42bb-8bba-2dc0379dffbe"},
        "time": "2026-12-17T04:10:00.000Z",
        "state": "work",
        "log_seq": 3,
        "kind": kind,
        "outcome": outcome,
        "subject": {},
        "decider": {
            "kind": "session",
            "session": observed("holder"),
            "harness": observed(""),
            "anchor": observed(""),
            "agent": observed("unknown"),
            "defaulted": false,
        },
        "authority": {
            "kind": "dispatch",
            "level": null,
            "grants": [],
            "source": "handed",
            "dispatcher": "none",
            "run_mode": observed("unknown"),
        },
        "chain": {"links": [], "incomplete": false},
        "target": {
            "name": "raiser",
            "id": "ec7edc9b-977e-4de4-8350-4be248384024",
            "decision": "000000000001",
        },
        "written_by": "holder",
    }))
    .unwrap()
}

/// What became of `e` when `holder` holds it alone, superseded with its
/// decisions counting through `through` when that is given.
fn fate_of(e: &DecisionBody, through: Option<&str>) -> Fate {
    let entries = vec![Entry::Decision(Box::new(e.clone()))];
    let sessions = BTreeMap::from([("holder".to_string(), entries)]);
    let cut = through.map(|t| (e.session.id.clone(), Some(t.to_string())));
    fate(
        &Index::from_sessions_cut(sessions, cut.into_iter().collect()),
        e,
    )
}

/// Every kind and outcome koto stores, aimed at a question. One the rules
/// don't take up is reported, so a kind added to koto and not to the rules
/// is noticed here and can't release a path.
#[test]
fn a_record_the_rules_never_see_is_reported() {
    for (kind, outcomes) in KINDS {
        for outcome in outcomes {
            let want = match kind {
                "answer" | "readdress" | "reverse" => Fate::Weighed,
                "carried" | "moot" | "settled-on-intent" => Fate::Weighed,
                "accept" | "merge" | "gate-pass" | "escalate" | "decline-escalation" => {
                    Fate::Unread
                }
                "judgment" | "verdict" => Fate::Unread,
                "refused" => Fate::TurnedDown,
                other => panic!("what do the question rules make of a {other}?"),
            };
            let e = record("000000000005", kind, outcome);
            assert_eq!(fate_of(&e, None), want, "{kind} {outcome}");
        }
    }
    let odd = record("000000000005", "readdress", "elsewhere");
    assert_eq!(fate_of(&odd, None), Fate::Unread);
}

/// A record made after its session was superseded can't count, and is told
/// from one made before by the marker's cutoff.
#[test]
fn a_record_after_the_cutoff_is_late() {
    for kind in ["answer", "carried", "reverse", "verdict"] {
        let e = record("000000000005", kind, kind);
        assert_eq!(fate_of(&e, Some("000000000004")), Fate::Late, "{kind}");
        assert_ne!(fate_of(&e, Some("000000000005")), Fate::Late, "{kind}");
    }
}

/// The second copy of a record is the first one.
#[test]
fn a_second_copy_is_weighed_with_the_first() {
    let e = record("000000000005", "answer", "answered");
    let one = || vec![Entry::Decision(Box::new(e.clone()))];
    let sessions = BTreeMap::from([("holder".to_string(), one()), ("other".to_string(), one())]);
    let index = Index::from_sessions_cut(sessions, BTreeMap::new());
    assert_eq!(
        index
            .answers_of(&e.target.as_ref().unwrap().id, "000000000001")
            .len(),
        2
    );
    assert_eq!(fate(&index, &e), Fate::Weighed);
}

/// The session `name` has a `kind` link to `peer`.
fn link(t: &Tree, name: &str, kind: LinkKind, peer: &str) {
    let path = t.ctx(name).join(link_key(kind, peer));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "{}").unwrap();
}

/// `name` was superseded by `by`, which continues it.
fn hand_over(t: &Tree, name: &str, by: &str) {
    let fence = SupersedeFence {
        by: by.to_string(),
        by_session_id: "1a304ea0-f1ad-4779-acef-105b4dface95".to_string(),
        actor: SupersedeActor::default(),
        at: "2026-12-02T00:00:00.000Z".to_string(),
        replaced: false,
        place: None,
        root: None,
        attempt: None,
        package: None,
    };
    let event = EventPayload::SessionSuperseded {
        by: fence.by.clone(),
        by_session_id: fence.by_session_id.clone(),
        actor: SupersedeActor::default(),
        at: fence.at.clone(),
        replaced: false,
        place: None,
        root: None,
        attempt: None,
        package: None,
    };
    t.local().append_event(name, &event, &fence.at).unwrap();
    std::fs::create_dir_all(t.ctx(name).join("koto")).unwrap();
    let body = marker::SupersedeMarker::new(&fence, None);
    marker::write_local(&t.session_dir(name), &t.ctx(name), &body).unwrap();
    link(t, by, LinkKind::Continues, name);
}

/// `above` sits over `raiser`. `old` held `run`, handed over to `run2`, and
/// `held`, handed over to `held2`. `elsewhere` has nothing to do with them.
/// `raiser` asked one question.
fn store() -> Tree {
    let t = Tree::new();
    for name in ["above", "old", "run", "run2", "held", "held2", "elsewhere"] {
        t.anchor(name, None);
    }
    t.anchor("raiser", Some("above"));
    link(&t, "run", LinkKind::HeldBy, "old");
    link(&t, "held", LinkKind::HeldBy, "old");
    hand_over(&t, "run", "run2");
    hand_over(&t, "held", "held2");
    let mut question = record("000000000001", "escalate", "escalated");
    question.target = None;
    question.session.name = "raiser".to_string();
    question.session.id = noted_id(&t, "raiser");
    let bytes = serde_json::to_vec(&question).unwrap();
    std::fs::create_dir_all(question_of(&t).parent().unwrap()).unwrap();
    std::fs::write(question_of(&t), bytes).unwrap();
    t
}

/// Where `raiser`'s question is stored.
fn question_of(t: &Tree) -> std::path::PathBuf {
    t.ctx("raiser").join("koto/decisions/000000000001")
}

/// What the rules can ask of the store.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Runs,
    Tree,
    Within,
    Takeovers,
    Verified,
    Attested,
}

/// What `broken` makes of `t` once the rules asked `asked`.
fn broken(t: &Tree, asked: Asked) -> Option<Broken> {
    let noted = Noted::new(&t.backend);
    let mut answer = record("000000000005", "answer", "answered");
    let target = answer.target.as_mut().unwrap();
    target.id = noted_id(t, "raiser");
    match asked {
        Asked::Runs => drop(noted.run_predecessors("run2")),
        Asked::Tree => drop(noted.raiser_tree("raiser")),
        Asked::Within => drop(noted.in_raiser_tree("raiser", "run2")),
        Asked::Takeovers => drop(noted.takeovers()),
        Asked::Verified => assert!(!noted.verified_in("raiser", &answer)),
        Asked::Attested => assert!(!noted.attestation_verified(&answer, None)),
    }
    let got = noted.broken(&BTreeSet::from(["old".to_string()]));
    assert_eq!(noted.broken(&BTreeSet::new()), None, "{asked:?} asked once");
    got
}

fn noted_id(t: &Tree, name: &str) -> String {
    let log = t.session_dir(name).join(state_file_name(name));
    let header = crate::engine::persistence::read_header(&log);
    header.map_or_else(|_| "gone".to_string(), |h| h.session_id)
}

fn log_of(t: &Tree, name: &str) -> std::path::PathBuf {
    t.session_dir(name).join(state_file_name(name))
}

/// Put `bytes` where `path` is, whatever is there.
fn spoil(path: &Path, bytes: &[u8]) {
    std::fs::remove_dir_all(path).ok();
    std::fs::remove_file(path).ok();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

type Spoil = fn(&Tree);

/// Each part of a session the rules' answers rest on, with what asks for it
/// and how it stops reading. A part added to [`Part`] doesn't compile here
/// without an entry of its own.
fn spoilt(part: Part) -> Vec<(Asked, &'static str, Spoil)> {
    fn marker_of(t: &Tree) {
        spoil(&t.ctx("run").join("koto/superseded-by"), b"{");
    }
    fn events(t: &Tree, name: &str) {
        let text = std::fs::read_to_string(log_of(t, name)).unwrap();
        let header = text.lines().next().unwrap();
        spoil(&log_of(t, name), format!("{header}\n{{\n{{}}\n").as_bytes());
    }
    fn header(t: &Tree, name: &str) {
        let text = std::fs::read_to_string(log_of(t, name)).unwrap();
        let newer = text.replacen("\"schema_version\":1", "\"schema_version\":99", 1);
        assert_ne!(text, newer);
        spoil(&log_of(t, name), newer.as_bytes());
    }
    fn links(t: &Tree, name: &str, kind: &str) {
        spoil(&t.ctx(name).join(LINKS_PREFIX).join(kind), b"");
    }

    match part {
        // The store can't be entered, so nothing in it is known.
        Part::Directory => vec![(Asked::Takeovers, "old", |t| {
            let store = t.local().base_dir().to_path_buf();
            std::fs::remove_dir_all(&store).unwrap();
        })],
        Part::Log => vec![
            (Asked::Runs, "run2", |t| header(t, "run2")),
            (Asked::Runs, "run", |t| header(t, "run")),
            (Asked::Runs, "run", |t| events(t, "run")),
            (Asked::Tree, "above", |t| header(t, "above")),
            (Asked::Tree, "above", |t| events(t, "above")),
            (Asked::Within, "run", |t| events(t, "run")),
            (Asked::Takeovers, "run", |t| header(t, "run")),
            (Asked::Takeovers, "run", |t| events(t, "run")),
            (Asked::Takeovers, "run2", |t| header(t, "run2")),
        ],
        Part::Marker => vec![
            (Asked::Runs, "run", marker_of),
            (Asked::Within, "run", marker_of),
            (Asked::Takeovers, "run", marker_of),
        ],
        Part::Links => vec![
            (Asked::Runs, "run2", |t| links(t, "run2", "continues")),
            (Asked::Runs, "run", |t| links(t, "run", "continues")),
            (Asked::Tree, "above", |t| links(t, "above", "dispatched-by")),
            (Asked::Tree, "above", |t| links(t, "above", "held-by")),
            (Asked::Within, "run2", |t| links(t, "run2", "continues")),
            // It may name `old` too, whoever it belongs to.
            (Asked::Takeovers, "elsewhere", |t| {
                links(t, "elsewhere", "held-by")
            }),
            (Asked::Takeovers, "held", |t| links(t, "held", "held-by")),
        ],
        Part::CloseRecord => vec![(Asked::Takeovers, "old", |t| {
            spoil(&log_of(t, &close_name("old")), b"{");
        })],
        // `old` holds a third session, of a template nobody has: it may be
        // running still.
        Part::Template => vec![(Asked::Takeovers, "elsewhere", |t| {
            link(t, "elsewhere", LinkKind::HeldBy, "old");
        })],
        Part::Note => vec![(Asked::Verified, "raiser", |t| {
            let note = t.session_dir("raiser").join(prompt::VERIFIED_HERE_FILE);
            std::fs::create_dir(note).unwrap();
        })],
        Part::Packet => vec![(Asked::Attested, "raiser", |t| {
            let packet = packets::path(&t.backend, "raiser", "000000000001");
            std::fs::create_dir_all(packet).unwrap();
        })],
        Part::Question => vec![(Asked::Attested, "raiser", |t| {
            std::fs::remove_file(question_of(t)).unwrap();
        })],
        // Files of the koto home, which a test in this process can't have to
        // itself: `tests/session_needed_damage_sweep_test.rs` damages them.
        Part::HostId | Part::Key | Part::Trust => Vec::new(),
    }
}

/// Every file the rules may have passed over is found and named.
#[test]
fn each_file_that_cant_be_read_behind_an_answer_is_reported() {
    for asked in [
        Asked::Runs,
        Asked::Tree,
        Asked::Within,
        Asked::Takeovers,
        Asked::Verified,
        Asked::Attested,
    ] {
        assert_eq!(
            broken(&store(), asked),
            None,
            "{asked:?} with nothing broken"
        );
    }
    for part in [
        Part::Directory,
        Part::Log,
        Part::Marker,
        Part::Links,
        Part::CloseRecord,
        Part::Template,
        Part::Note,
        Part::Packet,
        Part::Question,
    ] {
        for (i, (asked, session, spoil)) in spoilt(part).into_iter().enumerate() {
            let t = store();
            spoil(&t);
            let got = broken(&t, asked);
            assert_eq!(got, Some(Broken::new(session, part)), "{asked:?} {i}");
        }
    }
}

/// A broken file nothing asked for changes nothing, and neither do the
/// links of a session no anchor was asked about.
#[test]
fn a_broken_session_elsewhere_isnt_reported() {
    let t = store();
    spoil(&t.ctx("elsewhere").join("koto/links/held-by"), b"");
    spoil(&log_of(&t, "elsewhere"), b"{");
    for asked in [Asked::Runs, Asked::Tree, Asked::Within, Asked::Attested] {
        assert_eq!(broken(&t, asked), None, "{asked:?}");
    }
    let noted = Noted::new(&t.backend);
    noted.takeovers();
    assert_eq!(noted.broken(&BTreeSet::new()), None, "no anchor named");
}

/// A koto from before the supersede marker handed `run` over: its log says
/// so and no marker does. All of it can be read, and no hop from it counts.
#[test]
fn a_handover_from_before_the_marker_isnt_reported() {
    let t = store();
    std::fs::remove_file(t.ctx("run").join("koto/superseded-by")).unwrap();
    assert!(t.backend.run_predecessors("run2").is_empty());
    for asked in [Asked::Runs, Asked::Within, Asked::Takeovers] {
        assert_eq!(broken(&t, asked), None, "{asked:?}");
    }
}

/// What koto puts beside its links isn't damage: a lock and a hidden file.
/// A directory is, since koto never makes one there.
#[test]
fn an_odd_entry_among_the_links_is_no_link() {
    let t = store();
    let dir = t.ctx("run2").join("koto/links/continues");
    std::fs::write(dir.join(".hidden"), "").unwrap();
    std::fs::write(dir.join("aab.lock"), "").unwrap();
    assert_eq!(broken(&t, Asked::Runs), None);
    let noted = Noted::new(&t.backend);
    assert_eq!(
        noted.links("run2", LinkKind::Continues),
        Ok(vec!["run".to_string()])
    );
    std::fs::create_dir(dir.join("aaa")).unwrap();
    let want = Some(Broken::new("run2", Part::Links));
    assert_eq!(broken(&t, Asked::Runs), want);
}

/// The store itself can't be listed.
#[test]
fn a_store_that_cant_be_entered_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    if is_root() {
        return;
    }
    let t = store();
    let lock = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(t.local().base_dir(), mode).unwrap();
    };
    lock(0o000);
    let noted = Noted::new(&t.backend);
    let got = noted.run("raiser");
    lock(0o700);
    assert_eq!(got, Some(Broken::new("raiser", Part::Directory)));
}

/// The question a signed answer is to is named whole in both lines, within
/// what `needed` prints.
#[test]
fn a_missing_question_is_named_whole() {
    let id = "ec7edc9b-977e-4de4-8350-4be248384024/000000000001";
    let broken = Broken::Question(id.to_string());
    let own = broken.line("anything");
    let copied = broken.copy_line();
    assert_eq!(
        own,
        format!("question {id} isn't here, so whether a signed answer to it counts isn't known")
    );
    assert_eq!(
        copied,
        format!(
            "question {id} isn't here under its own session's name, so whether a signed answer \
             to it counts isn't known"
        )
    );
    let before = "can't decide (99 reads): ".len();
    assert!(before + copied.len() <= crate::session::needed::MAX_LINE_BYTES);
}

/// An answer that isn't signed isn't passed over for want of its question.
#[test]
fn an_unsigned_answer_wants_no_question() {
    let t = store();
    std::fs::remove_dir_all(t.session_dir("raiser")).unwrap();
    assert_eq!(broken(&t, Asked::Attested), None);
}
