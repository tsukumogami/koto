//! Signed attestations on a person's answers, the machine key that signs
//! them, and the local list of machines whose signatures this machine
//! trusts.
//!
//! A person's answer is checked against the harness's record on the machine
//! where the person picked it ([`super::prompt`]). No other machine can see
//! that record, so when the check passes and the machine has a key, koto
//! signs an [`Attestation`] and stores it on the answer. Any reader then
//! counts the answer as the person's only when the signature checks against
//! a key on the reader's own trust list and the attestation is bound to the
//! question, the option and the question content the reader holds now.
//!
//! The key and the trust list live under the koto root, in `owner/`, never
//! in the bucket. `koto owner trust` is the only thing that creates the key
//! or changes the list, and it does so only with a question-prompt reply
//! from the owner ([`owner_turn`]).
//!
//! # The signed bytes
//!
//! The signature is Ed25519 over [`Attestation::signed_bytes`]: the domain
//! string [`SIGNED_DOMAIN`], then each of `machine`, `harness_session`,
//! `question`, `option`, `content_digest` and `at`, in that order, then
//! `sequence`. Each string is written as its length in bytes (8 bytes,
//! big-endian) followed by its UTF-8 bytes, with no normalization; the
//! sequence is written as 8 bytes, big-endian. Field names aren't written:
//! the order fixes them. The same fields always give the same bytes, on any
//! machine, and no two different sets of fields give the same bytes.
//!
//! An answer whose evidence is a turn the person typed signs more: the
//! domain string is [`SIGNED_DOMAIN_TYPED`] instead, and after `sequence`
//! come the attestation's `typed` part's `evidence`, `turn` and `digest`,
//! written the same way. Stripping the answer's `typed` evidence or
//! rewriting its text then breaks the signature or the binding, and an
//! older koto, which knows only the first domain, reads the answer
//! unverified.

use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::body::DecisionBody;

/// What the signed bytes start with: names the format, so a signature over
/// anything else koto might sign later never reads as one of these.
pub const SIGNED_DOMAIN: &str = "koto-answer-attestation-v1";

/// What the signed bytes of an answer citing a typed turn start with.
pub const SIGNED_DOMAIN_TYPED: &str = "koto-answer-attestation-v2";

/// The evidence kind an attestation's `typed` part names.
pub const TYPED_EVIDENCE: &str = "typed-turn";

/// The directory under the koto root holding the key and the trust list.
pub const OWNER_DIR: &str = "owner";

/// The machine's signing key: the 32-byte Ed25519 seed as 64 hex digits,
/// mode 0600.
pub const KEY_FILE: &str = "signing-key";

/// The machines this machine trusts, as JSON, mode 0600.
pub const TRUST_FILE: &str = "trusted-machines.json";

/// Why an answer reads unverified on this machine. Each names the one check
/// that failed.
pub mod reasons {
    /// The answering machine had no key (recorded on the answer).
    pub const NO_KEY: &str = "no_key";
    /// The answering machine's key file couldn't be used (recorded on the
    /// answer).
    pub const KEY_UNUSABLE: &str = "key_unusable";
    /// The answer carries no attestation and names no reason: written by a
    /// koto before attestations.
    pub const NO_ATTESTATION: &str = "no_attestation";
    /// The attestation isn't in the shape koto writes.
    pub const MALFORMED: &str = "malformed";
    /// The attestation names a question other than the one the answer is
    /// aimed at.
    pub const QUESTION: &str = "question";
    /// The attestation names an option other than the answer's.
    pub const OPTION: &str = "option";
    /// The question content's digest isn't the one the attestation signed,
    /// or this machine can't read the question to compare.
    pub const CONTENT_DIGEST: &str = "content_digest";
    /// The signature doesn't check against the key this machine trusts for
    /// the machine the attestation names.
    pub const SIGNATURE: &str = "signature";
    /// No key on this machine's trust list is the attestation's signer.
    pub const UNTRUSTED: &str = "untrusted_key";
    /// The signer was removed from this machine's trust list.
    pub const REMOVED: &str = "removed_signer";
    /// The answer's typed-turn evidence doesn't match what the attestation
    /// signed, or one carries it and the other doesn't.
    pub const EVIDENCE: &str = "evidence";
}

/// The attestation an answer carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    /// The answering machine's alias.
    pub machine: String,
    /// The harness session whose record held the question-prompt call.
    pub harness_session: String,
    /// The question's identity, `<raiser's session id>/<decision id>`.
    pub question: String,
    /// The option picked: the answer's `text`.
    pub option: String,
    /// The SHA-256 of the question content, as the question's `packet`
    /// field carries it (`sha256:<hex>`).
    pub content_digest: String,
    /// When the answer was signed, as the answering machine's clock read.
    pub at: String,
    /// The answer's position among the answers to its question, from 1.
    pub sequence: u64,
    /// The Ed25519 signature over [`Attestation::signed_bytes`], as 128 hex
    /// digits.
    pub signature: String,
    /// Present when the answer's evidence is a turn the person typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<AttestedTurn>,
}

/// The typed-turn evidence an attestation signs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestedTurn {
    /// [`TYPED_EVIDENCE`].
    pub evidence: String,
    /// The turn's id: the answer's `prompt.call`.
    pub turn: String,
    /// The SHA-256 of the turn's typed text: the answer's
    /// `prompt.typed.digest`.
    pub digest: String,
}

impl AttestedTurn {
    /// The part signed for an answer citing `prompt`, when it cites a typed
    /// turn.
    pub fn of(prompt: &super::prompt::Prompt) -> Option<Self> {
        prompt.typed.as_ref().map(|t| AttestedTurn {
            evidence: TYPED_EVIDENCE.to_string(),
            turn: prompt.call.clone(),
            digest: t.digest.clone(),
        })
    }
}

fn push(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}

impl Attestation {
    /// The bytes the signature covers (see the module docs).
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let domain = match self.typed {
            Some(_) => SIGNED_DOMAIN_TYPED,
            None => SIGNED_DOMAIN,
        };
        push(&mut out, domain.as_bytes());
        for field in [
            &self.machine,
            &self.harness_session,
            &self.question,
            &self.option,
            &self.content_digest,
            &self.at,
        ] {
            push(&mut out, field.as_bytes());
        }
        out.extend_from_slice(&self.sequence.to_be_bytes());
        if let Some(t) = &self.typed {
            for field in [&t.evidence, &t.turn, &t.digest] {
                push(&mut out, field.as_bytes());
            }
        }
        out
    }

    /// Sign the attestation with `key`, replacing any signature it held.
    pub fn sign(mut self, key: &SigningKey) -> Self {
        self.signature = hex::encode(key.sign(&self.signed_bytes()).to_bytes());
        self
    }

    /// Whether the signature checks against `key`.
    pub fn signed_by(&self, key: &VerifyingKey) -> bool {
        let Ok(bytes) = hex::decode(&self.signature) else {
            return false;
        };
        let Ok(bytes) = <[u8; 64]>::try_from(bytes.as_slice()) else {
            return false;
        };
        key.verify(&self.signed_bytes(), &Signature::from_bytes(&bytes))
            .is_ok()
    }
}

// ---------------------------------------------------------------------
// Keys and the trust list
// ---------------------------------------------------------------------

/// `<koto root>/owner`.
pub fn owner_dir(home: &Path) -> PathBuf {
    home.join(OWNER_DIR)
}

/// A public key as stored and printed: 64 hex digits.
pub fn public_hex(key: &VerifyingKey) -> String {
    hex::encode(key.to_bytes())
}

/// A public key's fingerprint: `sha256:` and the first 16 hex digits of the
/// SHA-256 of its 32 bytes.
pub fn fingerprint(key: &VerifyingKey) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "sha256:{}",
        &hex::encode(Sha256::digest(key.to_bytes()))[..16]
    )
}

/// Parse a public key given as 64 hex digits.
pub fn parse_public(hex_key: &str) -> Result<VerifyingKey, String> {
    let bytes = hex::decode(hex_key.trim())
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .ok_or_else(|| "a public key is 64 hex digits".to_string())?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| "the public key isn't a valid Ed25519 key".into())
}

/// Open `path` for reading without following a final symlink, only when it
/// is a regular file.
fn open_plain(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().is_ok_and(|m| m.is_file()).then_some(file)
}

/// Whether `file`'s mode lets anyone but its owner do what `mask` covers.
#[cfg(unix)]
fn open_to_others(file: &std::fs::File, mask: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    file.metadata()
        .map(|m| m.permissions().mode() & mask != 0)
        .unwrap_or(true)
}

#[cfg(not(unix))]
fn open_to_others(_file: &std::fs::File, _mask: u32) -> bool {
    false
}

/// The machine key as found under the koto root.
pub enum KeyState {
    /// No key file.
    Missing,
    /// A key file koto won't use, and why. The reason never holds key
    /// bytes.
    Unusable(&'static str),
    /// The key, boxed so the enum stays small.
    Ready(Box<SigningKey>),
}

/// Read the machine key under `home`. A key file anyone but its owner can
/// read or write is unusable, as is one that isn't 64 hex digits.
pub fn load_key(home: &Path) -> KeyState {
    use std::io::Read;
    let path = owner_dir(home).join(KEY_FILE);
    if path.symlink_metadata().is_err() {
        return KeyState::Missing;
    }
    let Some(file) = open_plain(&path) else {
        return KeyState::Unusable("the key file isn't a regular file koto can read");
    };
    if open_to_others(&file, 0o077) {
        return KeyState::Unusable("the key file is open to accounts other than its owner's");
    }
    let mut buf = Vec::with_capacity(65);
    let read = file.take(65).read_to_end(&mut buf);
    let seed = read.ok().and_then(|_| {
        let text = buf.strip_suffix(b"\n").unwrap_or(&buf);
        hex::decode(text)
            .ok()
            .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
    });
    buf.iter_mut().for_each(|b| *b = 0);
    match seed {
        Some(mut seed) => {
            let key = SigningKey::from_bytes(&seed);
            seed.iter_mut().for_each(|b| *b = 0);
            KeyState::Ready(Box::new(key))
        }
        None => KeyState::Unusable("the key file doesn't hold a key in koto's format"),
    }
}

/// 32 bytes from the system's random source.
fn random_seed() -> std::io::Result<[u8; 32]> {
    use std::io::Read;
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// Create the machine key under `home`, create-only and mode 0600: the
/// seed is written whole to a file of its own and linked into place, so no
/// reader sees a partial key and of two racing creations one wins. Returns
/// the key now in place.
pub fn create_key(home: &Path) -> std::io::Result<SigningKey> {
    use std::io::Write;
    let dir = owner_dir(home);
    crate::koto_home::ensure_private_root(home)?;
    crate::koto_home::ensure_private_root(&dir)?;
    let target = dir.join(KEY_FILE);
    if target.symlink_metadata().is_err() {
        let mut seed = random_seed()?;
        let mut text = hex::encode(seed).into_bytes();
        seed.iter_mut().for_each(|b| *b = 0);
        text.push(b'\n');
        let tmp = dir.join(format!(".{KEY_FILE}.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let written = options.open(&tmp).and_then(|mut f| {
            f.write_all(&text)?;
            f.sync_all()
        });
        text.iter_mut().for_each(|b| *b = 0);
        let linked = written.and_then(|()| std::fs::hard_link(&tmp, &target));
        let _ = std::fs::remove_file(&tmp);
        match linked {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    match load_key(home) {
        KeyState::Ready(k) => Ok(*k),
        KeyState::Missing => Err(std::io::Error::other("the key file went missing")),
        KeyState::Unusable(why) => Err(std::io::Error::other(why)),
    }
}

/// One machine on the trust list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustEntry {
    /// The machine's alias, as its own koto names it.
    pub alias: String,
    /// Its public key, 64 hex digits.
    pub public_key: String,
    /// When it was added, or removed.
    pub at: String,
}

/// The trust list file: the machines trusted now, and those removed, kept
/// so a read can name a removed signer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustFile {
    pub v: u32,
    #[serde(default)]
    pub trusted: Vec<TrustEntry>,
    #[serde(default)]
    pub removed: Vec<TrustEntry>,
}

/// The most bytes the trust list file may hold.
const MAX_TRUST_BYTES: u64 = 1 << 20;

/// `<koto root>/owner/trusted-machines.json`.
pub fn trust_path(home: &Path) -> PathBuf {
    owner_dir(home).join(TRUST_FILE)
}

/// Read the trust list under `home`: empty when there is no file. A file
/// that others may write, or that doesn't parse, is refused: nothing on it
/// is trusted.
pub fn load_trust(home: &Path) -> Result<TrustFile, String> {
    use std::io::Read;
    let path = trust_path(home);
    if path.symlink_metadata().is_err() {
        return Ok(TrustFile {
            v: 1,
            ..TrustFile::default()
        });
    }
    let file = open_plain(&path).ok_or("the trust list isn't a regular file koto can read")?;
    if open_to_others(&file, 0o022) {
        return Err("the trust list may be written by accounts other than its owner's".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_TRUST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("the trust list can't be read: {e}"))?;
    if bytes.len() as u64 > MAX_TRUST_BYTES {
        return Err("the trust list is larger than koto reads".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "the trust list isn't in koto's format".into())
}

/// Write the trust list under `home`, whole, mode 0600: to a file of its
/// own, then renamed into place.
pub fn save_trust(home: &Path, trust: &TrustFile) -> std::io::Result<()> {
    use std::io::Write;
    let dir = owner_dir(home);
    crate::koto_home::ensure_private_root(home)?;
    crate::koto_home::ensure_private_root(&dir)?;
    let tmp = dir.join(format!(".{TRUST_FILE}.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut bytes = serde_json::to_vec_pretty(trust).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    let written = options.open(&tmp).and_then(|mut f| {
        f.write_all(&bytes)?;
        f.sync_all()
    });
    let renamed = written.and_then(|()| std::fs::rename(&tmp, trust_path(home)));
    if renamed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    renamed
}

/// The keys a reader checks signatures against: its own (always trusted),
/// the machines on its trust list, and those removed from it.
#[derive(Default)]
pub struct Keys {
    pub own: Option<(String, VerifyingKey)>,
    pub trusted: Vec<(String, VerifyingKey)>,
    pub removed: Vec<(String, VerifyingKey)>,
}

impl Keys {
    /// The keys under `home`, with `machine` as this machine's alias. A
    /// trust list koto refuses gives no trusted machine but this one.
    pub fn load(home: Option<&Path>, machine: &str) -> Self {
        let Some(home) = home else {
            return Self::default();
        };
        let own = match load_key(home) {
            KeyState::Ready(k) => Some((machine.to_string(), k.verifying_key())),
            _ => None,
        };
        let parse = |entries: &[TrustEntry]| -> Vec<(String, VerifyingKey)> {
            entries
                .iter()
                .filter_map(|e| Some((e.alias.clone(), parse_public(&e.public_key).ok()?)))
                .collect()
        };
        let (trusted, removed) = match load_trust(home) {
            Ok(t) => (parse(&t.trusted), parse(&t.removed)),
            Err(_) => (Vec::new(), Vec::new()),
        };
        Keys {
            own,
            trusted,
            removed,
        }
    }

    /// This process's keys, read once from the koto root.
    pub fn here() -> &'static Keys {
        static KEYS: std::sync::OnceLock<Keys> = std::sync::OnceLock::new();
        KEYS.get_or_init(|| {
            Keys::load(
                crate::koto_home::koto_home().as_deref(),
                &crate::session::version::machine_name(),
            )
        })
    }
}

// ---------------------------------------------------------------------
// Checking an answer
// ---------------------------------------------------------------------

/// What this machine makes of an answer's attestation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Signed by `signer`, a machine this one trusts, and bound to the
    /// question, the option and the question content as read here.
    Verified { signer: String },
    /// Not the person's here, and why. `removed_signer` names the machine
    /// when the signature is by a key removed from the trust list.
    Unverified {
        reason: &'static str,
        removed_signer: Option<String>,
    },
}

impl Verdict {
    pub fn verified(&self) -> bool {
        matches!(self, Verdict::Verified { .. })
    }

    fn unverified(reason: &'static str) -> Self {
        Verdict::Unverified {
            reason,
            removed_signer: None,
        }
    }
}

/// Check `answer`'s attestation against `keys`. `question` is the question
/// as this machine reads it now, `None` when it holds no copy;
/// `local_digest` is the digest of the question content this machine holds
/// on disk, when it holds any. Both must match the signed digest. An answer
/// with no attestation is unverified with the reason it recorded.
pub fn check(
    answer: &DecisionBody,
    question: Option<&DecisionBody>,
    local_digest: Option<&str>,
    keys: &Keys,
) -> Verdict {
    let Some(raw) = &answer.attestation else {
        return Verdict::unverified(match answer.unsigned.as_deref() {
            Some(reasons::NO_KEY) => reasons::NO_KEY,
            Some(_) => reasons::KEY_UNUSABLE,
            None => reasons::NO_ATTESTATION,
        });
    };
    let Ok(att) = serde_json::from_value::<Attestation>(raw.clone()) else {
        return Verdict::unverified(reasons::MALFORMED);
    };
    let Some(target) = &answer.target else {
        return Verdict::unverified(reasons::QUESTION);
    };
    if att.question != format!("{}/{}", target.id, target.decision) {
        return Verdict::unverified(reasons::QUESTION);
    }
    let text = answer.subject.get("text").and_then(Value::as_str);
    if text != Some(att.option.as_str()) {
        return Verdict::unverified(reasons::OPTION);
    }
    // The typed-turn evidence the answer stores must be what was signed,
    // and its text must still hash to the signed digest.
    let stored = answer.prompt.as_ref().and_then(AttestedTurn::of);
    let text_holds = answer
        .prompt
        .as_ref()
        .and_then(|p| p.typed.as_ref())
        .is_none_or(|t| super::typed::digest(&t.text) == t.digest);
    if stored != att.typed || !text_holds {
        return Verdict::unverified(reasons::EVIDENCE);
    }
    let packet = question
        .filter(|q| q.session.id == target.id && q.id == target.decision)
        .and_then(|q| q.subject.get("packet"))
        .and_then(Value::as_str);
    if packet != Some(att.content_digest.as_str())
        || local_digest.is_some_and(|d| d != att.content_digest)
    {
        return Verdict::unverified(reasons::CONTENT_DIGEST);
    }
    let by = |list: &[(String, VerifyingKey)]| {
        list.iter()
            .find(|(_, k)| att.signed_by(k))
            .map(|(a, _)| a.clone())
    };
    let trusted: Vec<(String, VerifyingKey)> =
        keys.own.iter().chain(&keys.trusted).cloned().collect();
    if let Some(signer) = by(&trusted) {
        return Verdict::Verified { signer };
    }
    if let Some(signer) = by(&keys.removed) {
        return Verdict::Unverified {
            reason: reasons::REMOVED,
            removed_signer: Some(signer),
        };
    }
    if trusted.iter().any(|(a, _)| *a == att.machine) {
        Verdict::unverified(reasons::SIGNATURE)
    } else {
        Verdict::unverified(reasons::UNTRUSTED)
    }
}

/// The attestation reading a read prints on a person's answer:
/// `{reading, reason?, signer?, removed_signer?, machine?, sequence?}`.
/// `machine` and `sequence` are what the attestation claims; `signer` is
/// the trusted machine whose key checked.
pub fn reading_json(answer: &DecisionBody, verdict: &Verdict) -> Value {
    let claimed = answer
        .attestation
        .as_ref()
        .and_then(|a| serde_json::from_value::<Attestation>(a.clone()).ok());
    let mut out = match verdict {
        Verdict::Verified { signer } => json!({"reading": "verified", "signer": signer}),
        Verdict::Unverified {
            reason,
            removed_signer,
        } => {
            let mut v = json!({"reading": "unverified", "reason": reason});
            if let Some(r) = removed_signer {
                v["removed_signer"] = json!(r);
            }
            v
        }
    };
    if let Some(a) = claimed {
        out["machine"] = json!(a.machine);
        out["sequence"] = json!(a.sequence);
    }
    out
}

/// This machine's verdict on `answer`, with the question found in `index`
/// when it holds it.
pub fn verdict_in(
    index: &(dyn super::standing::QuestionIndex + 'static),
    backend: &crate::session::Backend,
    answer: &DecisionBody,
) -> Verdict {
    let question = answer
        .target
        .as_ref()
        .and_then(|t| super::questions::question_of(index, t));
    verdict(backend, answer, question)
}

/// Whether `answer` reads as the person's on this machine: by its
/// attestation when it carries one, else by this machine's note in
/// `holder`'s directory (an answer written before attestations, or on a
/// machine with no key, read where it was recorded).
pub fn person_verified(
    index: &(dyn super::standing::QuestionIndex + 'static),
    backend: &crate::session::Backend,
    holder: &str,
    answer: &DecisionBody,
) -> bool {
    match &answer.attestation {
        Some(_) => verdict_in(index, backend, answer).verified(),
        None => super::standing::verified_in(backend, holder, answer),
    }
}

/// Who settled `answer` and the `reading` a read prints for it on this
/// machine ([`super::questions::settled_by`]): a program answer reads
/// `program`, counted or not; a person's prompt or typed answer reads
/// verified only where [`person_verified`] holds for one of its holders,
/// and the remote reading otherwise; a session's entry has no reading.
pub fn settled_fields<'a>(
    index: &(dyn super::standing::QuestionIndex + 'static),
    backend: &crate::session::Backend,
    answer: &'a DecisionBody,
) -> (super::questions::SettledBy<'a>, Option<&'static str>) {
    use super::questions::settled;
    let by = super::questions::settled_by(answer);
    let reading = match by.settled_by {
        settled::PERSON_PROGRAM => by.reading,
        settled::PERSON if answer.prompt.is_some() => {
            let here = index
                .holders(answer)
                .iter()
                .any(|h| person_verified(index, backend, h, answer));
            Some(if here {
                super::prompt::VERIFIED
            } else {
                super::prompt::REMOTE_READING
            })
        }
        _ => None,
    };
    (by, reading)
}

/// Add `settled_by`, and `reading` and `program` where they apply, to a
/// read's object for `answer` ([`settled_fields`]).
pub fn add_settled(
    out: &mut Value,
    index: &(dyn super::standing::QuestionIndex + 'static),
    backend: &crate::session::Backend,
    answer: &DecisionBody,
) {
    let (by, reading) = settled_fields(index, backend, answer);
    out["settled_by"] = json!(by.settled_by);
    if let Some(r) = reading {
        out["reading"] = json!(r);
    }
    if let Some(p) = by.program {
        out["program"] = json!(p);
    }
}

/// This machine's verdict on `answer`, reading the question content it
/// holds on disk for the question the answer is aimed at. `question` is the
/// question as the caller's read found it; without one, the question is
/// read from the raiser's session here.
pub fn verdict(
    backend: &crate::session::Backend,
    answer: &DecisionBody,
    question: Option<&DecisionBody>,
) -> Verdict {
    let read;
    let question = match (question, &answer.target) {
        (Some(q), _) => Some(q),
        (None, Some(t)) if answer.attestation.is_some() => {
            let name = super::read::holder_now(backend, &t.name, &t.id);
            read = super::read::read_session(backend, &name);
            read.iter().find_map(|e| match e {
                super::read::Entry::Decision(b) if b.session.id == t.id && b.id == t.decision => {
                    Some(&**b)
                }
                _ => None,
            })
        }
        _ => None,
    };
    let local = answer.target.as_ref().and_then(|t| {
        // The raiser may have been moved aside since.
        let name = super::read::holder_now(backend, &t.name, &t.id);
        let held = super::read::local_session_id(backend, &name);
        if held.as_deref() != Some(t.id.as_str()) {
            return None;
        }
        super::packets::read(backend, &name, &t.decision)
            .ok()
            .flatten()
            .map(|b| super::packets::hash(&b))
    });
    check(answer, question, local.as_deref(), Keys::here())
}

// ---------------------------------------------------------------------
// The owner's turn
// ---------------------------------------------------------------------

/// A change `koto owner trust` makes, which needs the owner's reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Create this machine's key.
    Create,
    /// Trust `alias` with `key`.
    Add { alias: String, key: VerifyingKey },
    /// Stop trusting `alias`, whose key is `key`.
    Remove { alias: String, key: VerifyingKey },
}

/// The option the owner picks to allow a change.
pub const ALLOW: &str = "Yes";

/// The option the owner picks to refuse it.
pub const REFUSE: &str = "No";

/// How long before the command a question-prompt call may have been made.
pub const TURN_WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl Change {
    /// The identity the prompt header is derived from: one per change.
    fn identity(&self, machine: &str) -> String {
        match self {
            Change::Create => format!("owner-trust/create/{machine}"),
            Change::Add { alias, key } => {
                format!("owner-trust/add/{machine}/{alias}/{}", public_hex(key))
            }
            Change::Remove { alias, key } => {
                format!("owner-trust/remove/{machine}/{alias}/{}", public_hex(key))
            }
        }
    }

    /// The question the owner must be shown.
    pub fn question(&self, machine: &str) -> String {
        match self {
            Change::Create => format!(
                "Create a signing key on machine '{machine}' so the answers you give here can be \
                 verified on your other machines?"
            ),
            Change::Add { alias, key } => format!(
                "On machine '{machine}', trust answers signed by machine '{alias}' (key {})?",
                fingerprint(key)
            ),
            Change::Remove { alias, key } => format!(
                "On machine '{machine}', stop trusting answers signed by machine '{alias}' (key \
                 {})?",
                fingerprint(key)
            ),
        }
    }

    /// The question-prompt content to show: the header, the question and
    /// the two options, as `koto owner trust` prints it.
    pub fn ask_json(&self, machine: &str) -> Value {
        json!({
            "header": super::prompt::tag(&self.identity(machine)),
            "question": self.question(machine),
            "options": [{"label": ALLOW}, {"label": REFUSE}],
        })
    }

    fn expected(&self, machine: &str) -> super::prompt::Expected {
        super::prompt::Expected {
            question: self.question(machine),
            labels: vec![ALLOW.to_string(), REFUSE.to_string()],
            header: super::prompt::tag(&self.identity(machine)),
            asked: std::time::SystemTime::now().checked_sub(TURN_WINDOW),
        }
    }
}

/// Why a change was refused for want of the owner's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRefusal {
    /// No `--prompt` was given.
    NoPrompt,
    /// The pointer isn't a pointer.
    Pointer(String),
    /// The prompt failed one of the checks a person's answer's prompt
    /// passes.
    Check(super::prompt::Check),
    /// The owner picked the option that refuses the change.
    Declined,
    /// The call position was already used for a change on this machine.
    Reused,
    /// The marker holding the call position couldn't be written.
    Marker(String),
}

impl TurnRefusal {
    pub fn message(&self) -> String {
        let lead = "changing the machine key or the trust list needs a turn the owner typed: \
                    ask the question this response carries with the question tool and run the \
                    command again with --prompt <harness session id>/<call id>/<position>";
        match self {
            TurnRefusal::NoPrompt => lead.to_string(),
            TurnRefusal::Pointer(m) => format!("{lead}; {m}"),
            TurnRefusal::Check(c) => format!("{lead}; {}", c.message("given")),
            TurnRefusal::Declined => format!("{lead}; the owner picked '{REFUSE}'"),
            TurnRefusal::Reused => {
                format!(
                    "{lead}; {}",
                    super::prompt::Check::CallPositionReused.message("given")
                )
            }
            TurnRefusal::Marker(e) => format!("{lead}; {e}"),
        }
    }
}

/// Check that the owner allowed `change` in a reply this command can see:
/// `pointer` names a question-tool call in the harness session the command
/// runs in, made within [`TURN_WINDOW`], that showed the change's question,
/// header and options and returned the owner's own pick of [`ALLOW`]. The
/// checks are the ones a person's answer passes ([`super::prompt::verify`]).
/// Each call position allows one change on this machine; the marker that
/// holds it is returned, to keep once the change is written.
pub fn owner_turn(
    home: &Path,
    machine: &str,
    change: &Change,
    pointer: Option<&str>,
) -> Result<super::prompt::UseMarker, TurnRefusal> {
    let pointer = pointer.ok_or(TurnRefusal::NoPrompt)?;
    let pointer = super::prompt::Pointer::parse(pointer).map_err(TurnRefusal::Pointer)?;
    let observed = crate::telemetry::driver::driver();
    let root = super::prompt::projects_root();
    let picked = super::prompt::verify(
        root.as_deref(),
        observed.as_deref(),
        None,
        &pointer,
        &change.expected(machine),
    )
    .map_err(TurnRefusal::Check)?;
    if picked.text != ALLOW {
        return Err(TurnRefusal::Declined);
    }
    // A marker left by an earlier change is never taken over: the change it
    // allowed may have been written, and nothing else records that.
    match super::prompt::take_use(home, &pointer, || true) {
        Ok(Some(m)) => Ok(m),
        Ok(None) => Err(TurnRefusal::Reused),
        Err(e) => Err(TurnRefusal::Marker(format!(
            "koto couldn't record that this call position was used: {e}"
        ))),
    }
}

#[cfg(test)]
mod tests;
