use super::*;
use crate::decisions::body::{SessionRef, Target};
use crate::decisions::chain::ChainSnapshot;
use crate::decisions::decider::{Authority, Decider, Source, Sourced};

const QUESTION: &str = "0f3c00000000000a/000000000001";
const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn claims(sequence: u64) -> Attestation {
    Attestation {
        machine: "machine-a".into(),
        harness_session: "h-1".into(),
        question: QUESTION.into(),
        option: "Left".into(),
        content_digest: DIGEST.into(),
        at: "2026-12-04T10:00:00.000Z".into(),
        sequence,
        signature: String::new(),
        typed: None,
    }
}

/// A person's answer to [`QUESTION`] carrying `att`, and the question with
/// its content digest.
fn answer_with(att: &Attestation) -> (DecisionBody, DecisionBody) {
    let mut answer = DecisionBody {
        v: crate::decisions::FORMAT_VERSION,
        id: "000000000002".into(),
        session: SessionRef {
            name: "ans".into(),
            id: "aaaa000000000000".into(),
        },
        time: "2026-12-04T10:00:00.000Z".into(),
        state: String::new(),
        log_seq: 0,
        kind: "answer".into(),
        outcome: "answered".into(),
        subject: [("text".to_string(), json!("Left"))].into(),
        decider: Decider::Check {
            name: Sourced::handed("x"),
            session: Sourced::observed("ans"),
        },
        authority: Authority {
            kind: "dispatch".into(),
            level: None,
            grants: Vec::new(),
            source: Source::Handed,
            dispatcher: "none".into(),
            run_mode: Sourced::observed("unknown"),
        },
        chain: ChainSnapshot {
            links: Vec::new(),
            incomplete: false,
        },
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: None,
        tool_call: None,
        target: None,
        standing: None,
        path: None,
        compensating: None,
        replacement: None,
        refusal: None,
        prompt: None,
        attestation: None,
        unsigned: None,
        raised_in: None,
        written_by: None,
    };
    answer.target = Some(Target {
        name: "raiser".into(),
        id: "0f3c00000000000a".into(),
        decision: "000000000001".into(),
    });
    answer.attestation = Some(serde_json::to_value(att).unwrap());
    let mut question = answer.clone();
    question.kind = "escalate".into();
    question.id = "000000000001".into();
    question.session = SessionRef {
        name: "raiser".into(),
        id: "0f3c00000000000a".into(),
    };
    question.attestation = None;
    question.target = None;
    question.subject = [("packet".to_string(), json!(DIGEST))].into();
    (answer, question)
}

fn keys_trusting(own: Option<&SigningKey>, trusted: &[(&str, &SigningKey)]) -> Keys {
    Keys {
        own: own.map(|k| ("machine-b".to_string(), k.verifying_key())),
        trusted: trusted
            .iter()
            .map(|(a, k)| (a.to_string(), k.verifying_key()))
            .collect(),
        removed: Vec::new(),
    }
}

#[test]
fn a_signed_attestation_verifies_against_the_signers_key_only() {
    let a = key(1);
    let att = claims(1).sign(&a);
    assert_eq!(att.signature.len(), 128);
    assert!(att.signed_by(&a.verifying_key()));
    assert!(!att.signed_by(&key(2).verifying_key()));
}

#[test]
fn the_signed_bytes_are_fixed_by_the_fields_and_their_order() {
    let one = claims(7);
    assert_eq!(one.signed_bytes(), claims(7).signed_bytes());
    // Moving bytes between neighbouring fields changes the bytes, so no
    // two field sets share them.
    let mut moved = claims(7);
    moved.machine = "machine-ah".into();
    moved.harness_session = "-1".into();
    assert_ne!(one.signed_bytes(), moved.signed_bytes());
    // The layout: the domain, then length-prefixed fields, then the
    // sequence.
    let bytes = one.signed_bytes();
    assert_eq!(&bytes[..8], &(SIGNED_DOMAIN.len() as u64).to_be_bytes());
    assert_eq!(&bytes[8..8 + SIGNED_DOMAIN.len()], SIGNED_DOMAIN.as_bytes());
    assert_eq!(&bytes[bytes.len() - 8..], &7u64.to_be_bytes());
    // The signature isn't covered.
    let mut signed = claims(7);
    signed.signature = "ff".into();
    assert_eq!(one.signed_bytes(), signed.signed_bytes());
}

#[test]
fn any_changed_field_fails_the_signature() {
    let a = key(1);
    let att = claims(3).sign(&a);
    type Change = Box<dyn Fn(&mut Attestation)>;
    let changes: Vec<Change> = vec![
        Box::new(|x| x.machine = "machine-z".into()),
        Box::new(|x| x.harness_session = "h-2".into()),
        Box::new(|x| x.question = "0f3c00000000000a/000000000009".into()),
        Box::new(|x| x.option = "Right".into()),
        Box::new(|x| x.content_digest = format!("sha256:{}", "2".repeat(64))),
        Box::new(|x| x.at = "2026-12-04T10:00:00.001Z".into()),
        Box::new(|x| x.sequence = 4),
        Box::new(|x| {
            let mut s = x.signature.clone().into_bytes();
            s[0] = if s[0] == b'0' { b'1' } else { b'0' };
            x.signature = String::from_utf8(s).unwrap();
        }),
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut tampered = att.clone();
        change(&mut tampered);
        assert!(
            !tampered.signed_by(&a.verifying_key()),
            "change {i} still verifies"
        );
    }
}

#[test]
fn a_reader_verifies_only_against_its_own_trust_list() {
    let a = key(1);
    let att = claims(1).sign(&a);
    let (answer, question) = answer_with(&att);
    let trusting = keys_trusting(Some(&key(9)), &[("machine-a", &a)]);
    assert_eq!(
        check(&answer, Some(&question), None, &trusting),
        Verdict::Verified {
            signer: "machine-a".into()
        }
    );
    // A reader whose list doesn't hold A.
    let stranger = keys_trusting(Some(&key(9)), &[]);
    assert_eq!(
        check(&answer, Some(&question), None, &stranger),
        Verdict::Unverified {
            reason: reasons::UNTRUSTED,
            removed_signer: None
        }
    );
    // A key trusted under A's alias that isn't the signer's.
    let wrong = keys_trusting(None, &[("machine-a", &key(2))]);
    assert_eq!(
        check(&answer, Some(&question), None, &wrong),
        Verdict::Unverified {
            reason: reasons::SIGNATURE,
            removed_signer: None
        }
    );
    // The reader's own key is trusted without a list entry.
    let own = keys_trusting(Some(&a), &[]);
    assert!(check(&answer, Some(&question), None, &own).verified());
}

#[test]
fn a_removed_signer_is_named() {
    let a = key(1);
    let att = claims(1).sign(&a);
    let (answer, question) = answer_with(&att);
    let keys = Keys {
        own: None,
        trusted: Vec::new(),
        removed: vec![("machine-a".into(), a.verifying_key())],
    };
    assert_eq!(
        check(&answer, Some(&question), None, &keys),
        Verdict::Unverified {
            reason: reasons::REMOVED,
            removed_signer: Some("machine-a".into())
        }
    );
}

#[test]
fn the_binding_to_question_option_and_content_is_checked() {
    let a = key(1);
    let keys = keys_trusting(None, &[("machine-a", &a)]);
    let att = claims(1).sign(&a);
    let (answer, question) = answer_with(&att);
    // Copied onto an answer to another question.
    let mut other = answer.clone();
    other.target.as_mut().unwrap().decision = "000000000005".into();
    assert_eq!(
        check(&other, Some(&question), None, &keys),
        Verdict::unverified(reasons::QUESTION)
    );
    // Onto another option of the same question.
    let mut option = answer.clone();
    option.subject.insert("text".into(), json!("Right"));
    assert_eq!(
        check(&option, Some(&question), None, &keys),
        Verdict::unverified(reasons::OPTION)
    );
    // The question's content changed, in its digest or on disk here.
    let mut changed = question.clone();
    changed
        .subject
        .insert("packet".into(), json!(format!("sha256:{}", "3".repeat(64))));
    assert_eq!(
        check(&answer, Some(&changed), None, &keys),
        Verdict::unverified(reasons::CONTENT_DIGEST)
    );
    assert_eq!(
        check(&answer, Some(&question), Some("sha256:other"), &keys),
        Verdict::unverified(reasons::CONTENT_DIGEST)
    );
    assert_eq!(
        check(&answer, None, None, &keys),
        Verdict::unverified(reasons::CONTENT_DIGEST)
    );
    assert!(check(&answer, Some(&question), Some(DIGEST), &keys).verified());
}

#[test]
fn a_missing_or_malformed_attestation_reads_unverified_with_its_reason() {
    let a = key(1);
    let keys = keys_trusting(Some(&a), &[]);
    let (mut answer, question) = answer_with(&claims(1).sign(&a));
    answer.attestation = Some(json!({"by": "person:owner", "signature": "x"}));
    assert_eq!(
        check(&answer, Some(&question), None, &keys),
        Verdict::unverified(reasons::MALFORMED)
    );
    answer.attestation = None;
    assert_eq!(
        check(&answer, Some(&question), None, &keys),
        Verdict::unverified(reasons::NO_ATTESTATION)
    );
    answer.unsigned = Some(reasons::NO_KEY.into());
    assert_eq!(
        check(&answer, Some(&question), None, &keys),
        Verdict::unverified(reasons::NO_KEY)
    );
}

#[test]
fn the_reading_names_the_claimed_machine_and_sequence() {
    let a = key(1);
    let (answer, _) = answer_with(&claims(4).sign(&a));
    let r = reading_json(
        &answer,
        &Verdict::Unverified {
            reason: reasons::REMOVED,
            removed_signer: Some("machine-a".into()),
        },
    );
    assert_eq!(r["reading"], "unverified");
    assert_eq!(r["reason"], "removed_signer");
    assert_eq!(r["removed_signer"], "machine-a");
    assert_eq!(r["machine"], "machine-a");
    assert_eq!(r["sequence"], 4);
}

#[test]
fn a_created_key_is_private_kept_and_never_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("koto");
    assert!(matches!(load_key(&home), KeyState::Missing));
    let first = create_key(&home).unwrap();
    let path = owner_dir(&home).join(KEY_FILE);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let second = create_key(&home).unwrap();
    assert_eq!(first.verifying_key(), second.verifying_key());
    // Open to others: unusable, and never replaced by a new one.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(matches!(load_key(&home), KeyState::Unusable(_)));
    assert!(create_key(&home).is_err());
}

#[test]
fn the_trust_list_round_trips_and_a_list_others_may_write_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("koto");
    assert_eq!(load_trust(&home).unwrap().trusted, Vec::new());
    let list = TrustFile {
        v: 1,
        trusted: vec![TrustEntry {
            alias: "machine-a".into(),
            public_key: public_hex(&key(1).verifying_key()),
            at: "2026-12-04T10:00:00.000Z".into(),
        }],
        removed: Vec::new(),
    };
    save_trust(&home, &list).unwrap();
    assert_eq!(load_trust(&home).unwrap(), list);
    let keys = Keys::load(Some(&home), "machine-b");
    assert_eq!(keys.trusted.len(), 1);
    std::fs::set_permissions(trust_path(&home), std::fs::Permissions::from_mode(0o620)).unwrap();
    assert!(load_trust(&home).is_err());
    assert!(Keys::load(Some(&home), "machine-b").trusted.is_empty());
}

#[test]
fn a_public_key_parses_from_hex_and_has_a_short_fingerprint() {
    let k = key(5).verifying_key();
    assert_eq!(parse_public(&public_hex(&k)).unwrap(), k);
    assert!(parse_public("abc").is_err());
    let f = fingerprint(&k);
    assert!(f.starts_with("sha256:") && f.len() == 7 + 16, "{f}");
}

#[test]
fn answers_order_by_their_signed_sequence_and_not_by_time() {
    use crate::decisions::questions::{order_key, sequence_of};
    let a = key(1);
    let (mut older, _) = answer_with(&claims(1).sign(&a));
    let (mut newer, _) = answer_with(&claims(2).sign(&a));
    newer.id = "000000000003".into();
    // The older answer carries a later time than the newer one.
    older.time = "2999-01-01T00:00:00.000Z".into();
    let rank = |b: &DecisionBody| (sequence_of(b), order_key(b).0.to_string());
    assert!(rank(&newer) > rank(&older));
    assert_eq!(sequence_of(&newer), 2);
    // An answer with no attestation ranks below any attested one.
    let mut bare = older.clone();
    bare.attestation = None;
    assert_eq!(sequence_of(&bare), 0);
    assert!(rank(&bare) < rank(&newer));
}

const REPLY: &str = "yes, take the left one";

/// A person's answer citing typed turn `T2` whose text is [`REPLY`],
/// signed by `key`, and the question.
fn typed_answer(key: &SigningKey) -> (DecisionBody, DecisionBody) {
    let prompt = crate::decisions::prompt::Prompt {
        harness: "h-1".into(),
        call: "T2".into(),
        position: 1,
        mark: Sourced::observed(crate::decisions::prompt::VERIFIED),
        typed: Some(crate::decisions::prompt::TypedTurn {
            at: "2026-12-04T09:59:00.000Z".into(),
            digest: crate::decisions::typed::digest(REPLY),
            text: REPLY.into(),
        }),
    };
    let mut att = claims(1);
    att.typed = AttestedTurn::of(&prompt);
    let att = att.sign(key);
    let (mut answer, question) = answer_with(&att);
    answer.prompt = Some(prompt);
    (answer, question)
}

#[test]
fn a_typed_answer_signs_its_evidence_under_its_own_domain() {
    let a = key(1);
    let keys = keys_trusting(None, &[("machine-a", &a)]);
    let (answer, question) = typed_answer(&a);
    assert!(check(&answer, Some(&question), Some(DIGEST), &keys).verified());
    let att: Attestation = serde_json::from_value(answer.attestation.clone().unwrap()).unwrap();
    let t = att.typed.clone().unwrap();
    assert_eq!(t.evidence, TYPED_EVIDENCE);
    assert_eq!(t.turn, "T2");
    assert_eq!(t.digest, crate::decisions::typed::digest(REPLY));
    let bytes = att.signed_bytes();
    assert_eq!(
        &bytes[8..8 + SIGNED_DOMAIN_TYPED.len()],
        SIGNED_DOMAIN_TYPED.as_bytes()
    );
    // Each signed part of the evidence is covered.
    for change in [
        |t: &mut AttestedTurn| t.evidence = "prompt".into(),
        |t: &mut AttestedTurn| t.turn = "T3".into(),
        |t: &mut AttestedTurn| t.digest = format!("sha256:{}", "0".repeat(64)),
    ] {
        let mut moved = att.clone();
        change(moved.typed.as_mut().unwrap());
        assert!(!moved.signed_by(&a.verifying_key()));
    }
    // A reader that knows only the first domain drops the typed part and
    // recomputes bytes the signature doesn't cover: it reads unverified.
    let mut older = att.clone();
    older.typed = None;
    assert!(!older.signed_by(&a.verifying_key()));
}

#[test]
fn stripping_or_rewriting_the_typed_evidence_reads_unverified() {
    let a = key(1);
    let keys = keys_trusting(None, &[("machine-a", &a)]);
    let (answer, question) = typed_answer(&a);
    // The answer's typed evidence stripped, the attestation left.
    let mut stripped = answer.clone();
    stripped.prompt.as_mut().unwrap().typed = None;
    assert_eq!(
        check(&stripped, Some(&question), Some(DIGEST), &keys),
        Verdict::unverified(reasons::EVIDENCE)
    );
    // Both stripped: the signature no longer checks.
    let mut both = stripped.clone();
    both.attestation
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("typed");
    assert_eq!(
        check(&both, Some(&question), Some(DIGEST), &keys),
        Verdict::unverified(reasons::SIGNATURE)
    );
    // The stored text rewritten.
    let mut rewritten = answer.clone();
    rewritten
        .prompt
        .as_mut()
        .unwrap()
        .typed
        .as_mut()
        .unwrap()
        .text = "no, the right one".into();
    assert_eq!(
        check(&rewritten, Some(&question), Some(DIGEST), &keys),
        Verdict::unverified(reasons::EVIDENCE)
    );
    // The stored turn moved.
    let mut moved = answer.clone();
    moved.prompt.as_mut().unwrap().call = "T9".into();
    assert_eq!(
        check(&moved, Some(&question), Some(DIGEST), &keys),
        Verdict::unverified(reasons::EVIDENCE)
    );
    // A prompt pick's attestation copied onto a typed answer.
    let plain = claims(1).sign(&a);
    let mut copied = answer.clone();
    copied.attestation = Some(serde_json::to_value(&plain).unwrap());
    assert_eq!(
        check(&copied, Some(&question), Some(DIGEST), &keys),
        Verdict::unverified(reasons::EVIDENCE)
    );
}
