//! The typed-turn evidence behind a person's answer.
//!
//! A person who answers a question in their own words, typed in the session
//! they're working in, gives no question-prompt call to point at. Their
//! answer is recorded as theirs only when the harness's own record of the
//! answering session holds the turn they typed, and koto reads that turn
//! itself: the caller hands in `<harness session id>/<turn id>` and the
//! SHA-256 of the turn's text, and koto takes what was typed from the
//! record, never from the caller.
//!
//! The record is found exactly as for a prompt ([`super::prompt`]): the one
//! file under the account home's projects directory, for the harness
//! session the answering command runs in. The turn must be the record's
//! latest, in the session's own conversation (not a subagent's), started by
//! an entry labelled as typed by a person, placed after the session's
//! opening turn (so never a dispatch brief, which carries the same label),
//! dated within [`TURN_WINDOW`] of now and after the question was raised,
//! and its text must hash to the digest given. The session's message the
//! person replied to, the assistant text between the entry before the turn
//! and the turn, must name the question by its prompt header (`#` and
//! eleven hex digits, [`super::prompt::tag`]) or its full identity: a reply
//! answers only a question put to the person in the message they replied
//! to, and one reply answers several questions only when that message named
//! each. A turn carrying any label
//! the harness gives to text no person typed (a background notice, a
//! scheduled wake-up, another session's message, a hook's row, a harness
//! notice) is refused.
//!
//! In a session another program hosts, the harness labels every message
//! that program hands it `sdk`, whoever wrote it. Such a turn counts only
//! when the program states that a person sent it: `turnOrigin` is `human`
//! and `origin.kind` is `human`, both present. koto believes the statement.
//! It prevents mistakes and doesn't prove who typed. In a session that reads
//! as unattended no other turn counts ([`stated`]).
//!
//! What the record alone can't show is a prompt another program delivered
//! with the typed label after the opening turn. Telling those apart needs
//! the delivering program's own ledger, which the calling skill reads
//! before it calls koto; koto doesn't read it.
//!
//! No refusal message carries text from the record.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::prompt::{find_record, open_plain, MAX_RECORD_BYTES, MAX_RECORD_LINE_BYTES};
use crate::transcript::{BoundedLines, LineError};

/// How long before the answering command the typed turn may have started.
pub const TURN_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How far ahead of this host's clock the turn's time may sit.
pub const CLOCK_SKEW: Duration = Duration::from_secs(60);

/// The prompt sources a captured record shows on text a person entered:
/// typed, typed while a turn ran, and an accepted suggestion.
const TYPED_PROMPT_SOURCES: [&str; 3] = ["typed", "queued", "suggestion_accepted"];

/// The prompt source of a message the program hosting the session handed in.
const HOSTED_PROMPT_SOURCE: &str = "sdk";

/// The turn labels a captured record shows on turns no person typed.
const NOT_TYPED_TURN_ORIGINS: [&str; 4] = ["task_notification", "scheduled", "peer", "system"];

/// A pointer the caller hands in with `--typed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    pub harness: String,
    pub turn: String,
}

impl Pointer {
    /// Parse `<harness session id>/<turn id>`, each id-shaped (1 to 128
    /// characters from `A-Z a-z 0-9 . _ : -`).
    pub fn parse(s: &str) -> Result<Self, String> {
        let shape = "--typed is <harness session id>/<turn id>, each 1 to 128 characters from \
                     A-Z a-z 0-9 . _ : -";
        let mut parts = s.split('/');
        let (Some(h), Some(t), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(shape.to_string());
        };
        if !crate::names::is_id(h) || !crate::names::is_id(t) {
            return Err(shape.to_string());
        }
        Ok(Self {
            harness: h.to_string(),
            turn: t.to_string(),
        })
    }

    pub fn display(&self) -> String {
        format!("{}/{}", self.harness, self.turn)
    }

    /// The prompt an accepted answer stores: the turn id in place of a
    /// call id, position 1, and the turn's time, digest and text.
    pub fn verified(&self, found: &Found) -> super::prompt::Prompt {
        super::prompt::Prompt {
            harness: self.harness.clone(),
            call: self.turn.clone(),
            position: 1,
            mark: super::decider::Sourced::observed(super::prompt::VERIFIED),
            typed: Some(super::prompt::TypedTurn {
                at: found.at.clone(),
                digest: digest(&found.text),
                text: found.text.clone(),
            }),
        }
    }

    /// Whether `prompt` cites this turn.
    pub fn cites(&self, prompt: &super::prompt::Prompt) -> bool {
        prompt.typed.is_some() && prompt.harness == self.harness && prompt.call == self.turn
    }
}

/// The checks a typed turn must pass, each named in its refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The pointer names a harness session other than the command's own.
    Session,
    /// No single record exists for the harness session.
    Record,
    /// The record holds no turn with the pointer's id in the session's own
    /// conversation.
    Turn,
    /// The turn was started in a side conversation (a subagent's).
    Sidechain,
    /// A later turn has started since.
    Latest,
    /// The turn isn't labelled as typed by a person nor stated by the
    /// session's host to be a person's, or carries a label the harness gives
    /// to text no person typed.
    NotTyped,
    /// The turn is the session's opening turn, or opened a copy of another
    /// session.
    Opening,
    /// The turn started outside [`TURN_WINDOW`] of now.
    Window,
    /// The turn started before the question was raised.
    Time,
    /// The message the person replied to doesn't name the question.
    Unnamed,
    /// The message the person replied to doesn't put the option picked.
    Unoffered,
    /// The turn's text doesn't hash to the digest given.
    Digest,
    /// The words given aren't the turn's whole typed text.
    Words,
    /// The option given isn't one of the question's option labels.
    Option,
    /// The question has no stored content holding its option labels.
    Content,
    /// The record isn't in a shape koto recognizes.
    Shape,
    /// An earlier answer to this question already cites this turn.
    Reused,
    /// The typed text holds something shaped like a secret.
    Secret,
}

impl Check {
    pub fn name(self) -> &'static str {
        match self {
            Check::Session => "session",
            Check::Record => "record",
            Check::Turn => "turn",
            Check::Sidechain => "sidechain",
            Check::Latest => "latest",
            Check::NotTyped => "typed",
            Check::Opening => "opening",
            Check::Window => "window",
            Check::Time => "time",
            Check::Unnamed => "named",
            Check::Unoffered => "offered",
            Check::Digest => "digest",
            Check::Words => "words",
            Check::Option => "option",
            Check::Content => "content",
            Check::Shape => "shape",
            Check::Reused => "turn-reused",
            Check::Secret => "secret",
        }
    }

    pub fn meaning(self) -> &'static str {
        match self {
            Check::Session => {
                "the pointer must name the harness session the answering command runs in"
            }
            Check::Record => "there is no single record for that harness session",
            Check::Turn => {
                "the record holds no turn with that id in the session's own conversation"
            }
            Check::Sidechain => {
                "the turn was started in a side conversation, not the session's own"
            }
            Check::Latest => "a later turn has started since; only the turn in progress is cited",
            Check::NotTyped => {
                "the turn was not started by text a person typed (a notice, a wake-up, another \
                 session's message, a harness row, or a hosting program's message it doesn't \
                 state a person sent)"
            }
            Check::Opening => {
                "the turn is the session's opening turn, which a dispatch brief shares the typed \
                 label with"
            }
            Check::Window => "the turn did not start within the last 15 minutes",
            Check::Time => "the turn started before the question was raised",
            Check::Unnamed => {
                "the session's message the person replied to doesn't name the question by its \
                 prompt header (#<11 hex digits>) or its identity, so the reply isn't shown to \
                 answer it"
            }
            Check::Unoffered => {
                "the session's message the person replied to doesn't name the option picked, \
                 so the reply isn't shown to choose it; ask the person again, naming the \
                 question's #header and each option's label word for word, and record their \
                 reply to that message"
            }
            Check::Digest => "the turn's typed text does not hash to the digest given",
            Check::Words => {
                "the words given are not the turn's whole typed text; give the person's own \
                 words exactly as typed, or pick one of the question's options with --option"
            }
            Check::Option => "the option given is not one of the question's option labels",
            Check::Content => "the question has no stored content holding its option labels",
            Check::Shape => "the record's shape is not recognized",
            Check::Reused => "an earlier answer to this question already cites this turn",
            Check::Secret => {
                "the typed text holds something shaped like a secret (a token or a private key), \
                 which an answer would store and sync"
            }
        }
    }

    /// The refusal for `pointer`: code `prompt_unverified`, field `typed`.
    pub fn error(self, pointer: &str) -> super::DecisionError {
        super::DecisionError {
            code: super::codes::PROMPT_UNVERIFIED,
            field: Some("typed".to_string()),
            message: format!(
                "the typed-turn evidence {pointer} fails the '{}' check: {}",
                self.name(),
                self.meaning()
            ),
            lock_held: None,
            details: Vec::new(),
        }
    }
}

/// The secret shapes a typed reply is refused for: the same list
/// shirabe refuses question content for. The match is never returned.
const SECRET_SHAPES: [&str; 6] = [
    r"gh[pousr]_[A-Za-z0-9]{20,}",
    r"github_pat_[A-Za-z0-9_]{20,}",
    r"sk-ant-[A-Za-z0-9_-]{10,}",
    r"AKIA[0-9A-Z]{16}",
    r"xox[abprs]-[A-Za-z0-9-]{10,}",
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
];

/// Whether `text` holds something shaped like a secret.
pub fn holds_secret(text: &str) -> bool {
    use std::sync::OnceLock;
    static SHAPES: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    SHAPES
        .get_or_init(|| {
            SECRET_SHAPES
                .iter()
                .map(|p| regex::Regex::new(p).expect("a secret shape compiles"))
                .collect()
        })
        .iter()
        .any(|re| re.is_match(text))
}

/// The digest of a turn's typed text: `sha256:` and the hex SHA-256 of its
/// UTF-8 bytes.
pub fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
}

/// Text with its whitespace normalized: trimmed, every run of whitespace
/// one space. The words given and the typed text are compared this way.
pub fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The typed text of a record entry: its `message.content` when that is a
/// string, or the `text` of each text item, joined by newlines, when it is
/// a list. `None` when it holds no text.
pub fn entry_text(e: &Value) -> Option<String> {
    let content = e.get("message")?.get("content")?;
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|i| i.get("text").and_then(Value::as_str))
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => None,
    }
}

/// Whether `message` names the question `identity`: holds its prompt
/// header or the identity itself, with no id character running on either
/// side.
pub fn names(message: &str, identity: &str) -> bool {
    let header = super::prompt::tag(identity);
    bounded(message, &header) || bounded(message, identity)
}

/// Whether `message` names the option `label`: holds it, compared without
/// regard to case, as whole words (no letter or digit running on either
/// side), so the message put that option to the person.
pub fn offers(message: &str, label: &str) -> bool {
    let (hay, needle) = (message.to_lowercase(), label.trim().to_lowercase());
    !needle.is_empty()
        && hay.match_indices(needle.as_str()).any(|(i, _)| {
            !hay[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
                && !hay[i + needle.len()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric)
        })
}

fn bounded(hay: &str, needle: &str) -> bool {
    let joins = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/');
    !needle.is_empty()
        && hay.match_indices(needle).any(|(i, _)| {
            !hay[..i].chars().next_back().is_some_and(joins)
                && !hay[i + needle.len()..].chars().next().is_some_and(joins)
        })
}

/// How an entry of the turn is labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    /// Carries no origin labels (a tool result, a skill's expanded text).
    None,
    /// Labelled as typed by a person.
    Typed,
    /// Handed in by the program hosting the session, which states that a
    /// person sent it.
    Stated,
    /// Labelled as something no person typed, or in a way the captures
    /// never showed for a person.
    Other,
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn is_true(v: &Value, key: &str) -> bool {
    v.get(key) == Some(&Value::Bool(true))
}

fn label(e: &Value) -> Label {
    if str_field(e, "rowSource") == Some("hook") || is_true(e, "hookText") || is_true(e, "isMeta") {
        return Label::Other;
    }
    let turn = e.get("turnOrigin").filter(|v| !v.is_null());
    let origin = e.get("origin").filter(|v| !v.is_null());
    if turn.is_none() && origin.is_none() {
        return Label::None;
    }
    let turn = turn.and_then(Value::as_str);
    if turn.is_some_and(|t| NOT_TYPED_TURN_ORIGINS.contains(&t)) {
        return Label::Other;
    }
    let kind_human = origin.is_none_or(|o| str_field(o, "kind") == Some("human"));
    if str_field(e, "promptSource") == Some(HOSTED_PROMPT_SOURCE) {
        // A host that leaves `origin` out has stated nothing.
        return if turn == Some("human") && origin.is_some() && kind_human {
            Label::Stated
        } else {
            Label::Other
        };
    }
    let source_typed = match e.get("promptSource").filter(|v| !v.is_null()) {
        None => true,
        Some(s) => s
            .as_str()
            .is_some_and(|s| TYPED_PROMPT_SOURCES.contains(&s)),
    };
    if turn == Some("human") && kind_human && source_typed {
        Label::Typed
    } else {
        Label::Other
    }
}

/// The typed turn as koto found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The `timestamp` of the entry that started the turn.
    pub at: String,
    /// The turn's typed text.
    pub text: String,
    /// The session's message the person replied to.
    pub replied: String,
}

/// Check `pointer` for a person's answer recorded by a command running in
/// harness session `observed` at `now`, against the record under `root`,
/// and return the turn's time and typed text. `recorded` is the harness
/// session koto last recorded driving the answering koto session, when it
/// holds one. For an answer in the anchor that asked it is `None`, and the
/// caller checks the anchor's log instead. `identity` is the question's and
/// `asked` is when it was raised.
#[allow(clippy::too_many_arguments)]
pub fn verify(
    root: Option<&Path>,
    observed: Option<&str>,
    recorded: Option<&str>,
    pointer: &Pointer,
    digest_given: &str,
    identity: &str,
    asked: Option<SystemTime>,
    now: SystemTime,
) -> Result<Found, Check> {
    if observed != Some(pointer.harness.as_str()) {
        return Err(Check::Session);
    }
    if recorded.is_some_and(|r| r != pointer.harness) {
        return Err(Check::Session);
    }
    let record = find_record(root.ok_or(Check::Record)?, &pointer.harness).ok_or(Check::Record)?;
    let scan = scan(&record, &pointer.turn)?;
    if scan.entries.is_empty() {
        return Err(if scan.sidechain {
            Check::Sidechain
        } else {
            Check::Turn
        });
    }
    if scan.latest.as_deref() != Some(pointer.turn.as_str()) {
        return Err(Check::Latest);
    }
    let mut typed = Vec::new();
    for (e, replied) in &scan.entries {
        let restated =
            str_field(e, "turnPromptId").is_some_and(|t| Some(t) != str_field(e, "promptId"));
        match label(e) {
            Label::None => {}
            Label::Other => return Err(Check::NotTyped),
            Label::Typed | Label::Stated if restated => return Err(Check::Opening),
            Label::Typed | Label::Stated => typed.push((e, replied)),
        }
    }
    let (start, replied) = match typed.as_slice() {
        [] => return Err(Check::NotTyped),
        [one] => *one,
        _ => return Err(Check::Shape),
    };
    match str_field(start, "sessionId") {
        Some(s) if s == pointer.harness => {}
        Some(_) => return Err(Check::Session),
        None => return Err(Check::Shape),
    }
    let index = start
        .get("turnPosition")
        .and_then(|p| p.get("turnIndex"))
        .and_then(Value::as_u64);
    if index.is_none_or(|i| i < 2) {
        return Err(Check::Opening);
    }
    let at = str_field(start, "timestamp").ok_or(Check::Shape)?;
    let when = crate::engine::wake::parse_rfc3339_millis(at).ok_or(Check::Shape)?;
    let recent = match now.duration_since(when) {
        Ok(age) => age <= TURN_WINDOW,
        Err(ahead) => ahead.duration() <= CLOCK_SKEW,
    };
    if !recent {
        return Err(Check::Window);
    }
    match asked {
        Some(a) if when >= a => {}
        _ => return Err(Check::Time),
    }
    let text = entry_text(start).ok_or(Check::Shape)?;
    if digest(&text) != digest_given {
        return Err(Check::Digest);
    }
    if !names(replied, identity) {
        return Err(Check::Unnamed);
    }
    Ok(Found {
        at: at.to_string(),
        text,
        replied: replied.clone(),
    })
}

/// Whether the program hosting harness session `observed` states that a
/// person sent the turn `pointer` names. That takes a record under `root`
/// that can be read and holds the turn in the session's own conversation,
/// with an entry labelled so and none labelled otherwise. Only this lets an
/// unattended session record a reply; [`verify`] still checks the turn.
pub fn stated(root: Option<&Path>, observed: Option<&str>, pointer: &Pointer) -> bool {
    if observed != Some(pointer.harness.as_str()) {
        return false;
    }
    let Some(record) = root.and_then(|r| find_record(r, &pointer.harness)) else {
        return false;
    };
    let Ok(scan) = scan(&record, &pointer.turn) else {
        return false;
    };
    let labels: Vec<Label> = scan.entries.iter().map(|(e, _)| label(e)).collect();
    labels.contains(&Label::Stated)
        && labels
            .iter()
            .all(|l| matches!(l, Label::Stated | Label::None))
}

/// What one pass over the record finds.
struct Scan {
    /// The user entries of the turn in the session's own conversation, each
    /// with the assistant text between the entry before it and it.
    entries: Vec<(Value, String)>,
    /// Whether a subagent's entry carries the turn's id.
    sidechain: bool,
    /// The id of the record's latest turn.
    latest: Option<String>,
}

/// Stream the record once: every user entry outside a sidechain and a
/// compaction summary moves the latest turn, and those of `turn` are kept
/// with the assistant text the session wrote since the user entry before
/// (a harness row or a meta entry doesn't count as one).
/// A line holding a user entry that isn't valid JSON, and a line or record
/// past the limits a prompt's read keeps, fail the `shape` check.
fn scan(path: &Path, turn: &str) -> Result<Scan, Check> {
    let file = open_plain(path).ok_or(Check::Record)?;
    if file.metadata().map_err(|_| Check::Record)?.len() > MAX_RECORD_BYTES {
        return Err(Check::Shape);
    }
    let mut reader = BoundedLines::new(file.take(MAX_RECORD_BYTES + 1), MAX_RECORD_LINE_BYTES);
    let mut line = Vec::new();
    let mut out = Scan {
        entries: Vec::new(),
        sidechain: false,
        latest: None,
    };
    let needle: &[u8] = br#""type":"user""#;
    let spoke: &[u8] = br#""type":"assistant""#;
    let mut since: Vec<String> = Vec::new();
    loop {
        let n = match reader.next_into(&mut line) {
            Ok(n) => n,
            Err(LineError::Io) => return Err(Check::Record),
            Err(LineError::TooLong) => return Err(Check::Shape),
        };
        if n == 0 {
            break;
        }
        let user = line.windows(needle.len()).any(|w| w == needle);
        if !user && !line.windows(spoke.len()).any(|w| w == spoke) {
            continue;
        }
        let Ok(e) = serde_json::from_slice::<Value>(&line) else {
            if user {
                return Err(Check::Shape);
            }
            continue;
        };
        if str_field(&e, "type") == Some("assistant") {
            if !is_true(&e, "isSidechain") {
                since.extend(entry_text(&e));
            }
            continue;
        }
        if str_field(&e, "type") != Some("user") || is_true(&e, "isCompactSummary") {
            continue;
        }
        let pid = str_field(&e, "promptId");
        let id = str_field(&e, "turnPromptId").or(pid);
        let ours = id == Some(turn) || pid == Some(turn);
        if is_true(&e, "isSidechain") {
            out.sidechain |= ours;
            continue;
        }
        if e.get("isSidechain") != Some(&Value::Bool(false)) {
            return Err(Check::Shape);
        }
        let replied = since.join("\n");
        let row = str_field(&e, "rowSource") == Some("hook")
            || is_true(&e, "hookText")
            || is_true(&e, "isMeta");
        if !row {
            since.clear();
        }
        let Some(id) = id.filter(|i| !i.is_empty()) else {
            continue;
        };
        out.latest = Some(id.to_string());
        if ours {
            out.entries.push((e, replied));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
