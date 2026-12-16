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
//! and its text must hash to the digest given. A turn carrying any label
//! the harness gives to text no person typed (a background notice, a
//! scheduled wake-up, another session's message, a hook's row, a harness
//! notice) is refused.
//!
//! What the record alone can't show is a prompt another program delivered
//! with the typed label after the opening turn. Telling those apart needs
//! the delivering program's own ledger, which the calling skill reads
//! before it calls koto; koto doesn't read it.
//!
//! No refusal message carries text from the record.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::prompt::{find_record, open_plain, MAX_RECORD_BYTES, MAX_RECORD_LINE_BYTES};

/// How long before the answering command the typed turn may have started.
pub const TURN_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How far ahead of this host's clock the turn's time may sit.
pub const CLOCK_SKEW: Duration = Duration::from_secs(60);

/// The prompt sources a captured record shows on text a person entered:
/// typed, typed while a turn ran, and an accepted suggestion.
const TYPED_PROMPT_SOURCES: [&str; 3] = ["typed", "queued", "suggestion_accepted"];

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
    /// The turn isn't labelled as typed by a person, or carries a label
    /// the harness gives to text no person typed.
    NotTyped,
    /// The turn is the session's opening turn, or opened a copy of another
    /// session.
    Opening,
    /// The turn started outside [`TURN_WINDOW`] of now.
    Window,
    /// The turn started before the question was raised.
    Time,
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
            Check::Digest => "digest",
            Check::Words => "words",
            Check::Option => "option",
            Check::Content => "content",
            Check::Shape => "shape",
            Check::Reused => "turn-reused",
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
                 session's message or a harness row)"
            }
            Check::Opening => {
                "the turn is the session's opening turn, which a dispatch brief shares the typed \
                 label with"
            }
            Check::Window => "the turn did not start within the last 15 minutes",
            Check::Time => "the turn started before the question was raised",
            Check::Digest => "the turn's typed text does not hash to the digest given",
            Check::Words => {
                "the words given are not the turn's whole typed text; give the person's own \
                 words exactly as typed, or pick one of the question's options with --option"
            }
            Check::Option => "the option given is not one of the question's option labels",
            Check::Content => "the question has no stored content holding its option labels",
            Check::Shape => "the record's shape is not recognized",
            Check::Reused => "an earlier answer to this question already cites this turn",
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
        }
    }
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

/// How an entry of the turn is labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    /// Carries no origin labels (a tool result, a skill's expanded text).
    None,
    /// Labelled as typed by a person.
    Typed,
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
}

/// Check `pointer` for a person's answer recorded by a command running in
/// harness session `observed` at `now`, against the record under `root`,
/// and return the turn's time and typed text. `recorded` is the harness
/// session koto last recorded driving the answering koto session, when it
/// holds one; `asked` is when the question was raised.
pub fn verify(
    root: Option<&Path>,
    observed: Option<&str>,
    recorded: Option<&str>,
    pointer: &Pointer,
    digest_given: &str,
    asked: Option<SystemTime>,
    now: SystemTime,
) -> Result<Found, Check> {
    if observed != Some(pointer.harness.as_str()) {
        return Err(Check::Session);
    }
    if recorded.is_some_and(|r| r != pointer.harness) {
        return Err(Check::Session);
    }
    let record =
        find_record(root.ok_or(Check::Record)?, &pointer.harness).map_err(|_| Check::Record)?;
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
    for e in &scan.entries {
        let restated =
            str_field(e, "turnPromptId").is_some_and(|t| Some(t) != str_field(e, "promptId"));
        match label(e) {
            Label::None => {}
            Label::Other => return Err(Check::NotTyped),
            Label::Typed if restated => return Err(Check::Opening),
            Label::Typed => typed.push(e),
        }
    }
    let start = match typed.as_slice() {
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
    Ok(Found {
        at: at.to_string(),
        text,
    })
}

/// What one pass over the record finds.
struct Scan {
    /// The user entries of the turn in the session's own conversation.
    entries: Vec<Value>,
    /// Whether a subagent's entry carries the turn's id.
    sidechain: bool,
    /// The id of the record's latest turn.
    latest: Option<String>,
}

/// Stream the record once: every user entry outside a sidechain and a
/// compaction summary moves the latest turn, and those of `turn` are kept.
/// A line holding a user entry that isn't valid JSON, and a line or record
/// past the limits a prompt's read keeps, fail the `shape` check.
fn scan(path: &Path, turn: &str) -> Result<Scan, Check> {
    let file = open_plain(path).ok_or(Check::Record)?;
    if file.metadata().map_err(|_| Check::Record)?.len() > MAX_RECORD_BYTES {
        return Err(Check::Shape);
    }
    let mut reader = BufReader::new(file.take(MAX_RECORD_BYTES + 1));
    let mut line = Vec::new();
    let mut out = Scan {
        entries: Vec::new(),
        sidechain: false,
        latest: None,
    };
    let needle: &[u8] = br#""type":"user""#;
    loop {
        line.clear();
        let n = (&mut reader)
            .take(MAX_RECORD_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| Check::Record)?;
        if n == 0 {
            break;
        }
        if line.len() > MAX_RECORD_LINE_BYTES && line.last() != Some(&b'\n') {
            return Err(Check::Shape);
        }
        if !line.windows(needle.len()).any(|w| w == needle) {
            continue;
        }
        let Ok(e) = serde_json::from_slice::<Value>(&line) else {
            return Err(Check::Shape);
        };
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
        let Some(id) = id.filter(|i| !i.is_empty()) else {
            continue;
        };
        out.latest = Some(id.to_string());
        if ours {
            out.entries.push(e);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
