//! The person-turn check: whether a session's latest input was a person's
//! own fresh typing (DESIGN-session-mode.md, Decision 4).
//!
//! A set with setter `person` made from inside an agent session counts only
//! when the session's transcript shows its latest input was the person's.
//! koto finds the transcript with the helpers the answer checks use
//! ([`crate::transcript`]), takes its length once at open and refuses one
//! over [`MAX_TRANSCRIPT_BYTES`] before reading a byte, then reads every
//! complete line forward into a typed struct that keeps only a line's type,
//! its labels, its flags, its session id and its time. Message content is
//! visited only to learn whether it is entirely tool results; no message
//! text is kept, and no `serde_json::Value` is built. A trailing line with
//! no newline is still being written and isn't parsed.
//!
//! An input is a user line that isn't entirely tool results and isn't a
//! label-free turn companion, a queued-command attachment (how a peer's
//! message or a task notification enters mid-turn), or any line carrying an
//! origin, turn origin, prompt source or wake-up source. Only the last one
//! counts, and it must match the one shape a person's typing has: in the
//! session's own conversation, not meta, not a compaction replay, carrying
//! the asked session id, dated no more than [`MAX_AGE_SECS`] before koto's
//! clock, origin kind `human`, turn origin absent or `human`, prompt source
//! absent or one of [`PERSON_PROMPT_SOURCES`], and no wake-up source. Any
//! other value, a label koto doesn't know included, refuses.
//!
//! The check is as strong as the user's control of their own transcript
//! files and process environment; see the design's security section.

use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::transcript::{find_record, open_plain, BoundedLines, LineError};

/// The largest transcript read; a larger one refuses before any byte is.
pub const MAX_TRANSCRIPT_BYTES: u64 = 8 * 1024 * 1024;

/// How long before koto's clock the person's input may have been made.
pub const MAX_AGE_SECS: u64 = 600;

/// How far ahead of koto's clock the input's time may sit and still count.
///
/// The criteria bound only the input's age, so something has to decide a
/// time ahead of the clock. Refusing every such time would refuse a person
/// whose runner stamped the line a moment before koto read its own clock on
/// another core or after a clock step; accepting any would let a future
/// stamp stay "fresh" for longer than 600 seconds. koto already allows one
/// minute of skew for the same reason wherever it takes a time it didn't
/// make ([`crate::session::mode::CALLER_AHEAD_SECS`] for a caller's times,
/// `crate::decisions::typed::CLOCK_SKEW` for a typed turn), so the
/// person-turn check uses the same bound: at most 60 seconds ahead, which
/// stretches the freshness window by at most a minute.
pub const AHEAD_SECS: u64 = crate::session::mode::CALLER_AHEAD_SECS;

/// The prompt sources a person's own entry carries: typed, typed while a
/// turn ran, and an accepted suggestion.
pub const PERSON_PROMPT_SOURCES: [&str; 3] = ["typed", "queued", "suggestion_accepted"];

/// The check that refused a person's turn. Each names the check, never
/// transcript text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No transcript root koto trusts, or not exactly one transcript for
    /// the session.
    Record,
    /// The transcript can't be opened or read.
    Unreadable,
    /// The transcript is larger than [`MAX_TRANSCRIPT_BYTES`].
    TooLarge,
    /// A complete line isn't a JSON object with a string `type`, or a field
    /// koto reads has a shape the runner's format doesn't give it.
    Format,
    /// The transcript holds no input.
    NoInput,
    /// The last input was made in a side conversation.
    Sidechain,
    /// The last input is a meta entry.
    Meta,
    /// The last input is a compaction replay.
    Compact,
    /// The last input names another session, or none.
    Session,
    /// The last input's time is missing, unparseable or ahead of koto's
    /// clock.
    Time,
    /// The last input is older than [`MAX_AGE_SECS`].
    Stale,
    /// The last input isn't labelled as a person's typing.
    NotPerson,
}

impl Refusal {
    /// The check's name.
    pub fn name(self) -> &'static str {
        match self {
            Refusal::Record => "record",
            Refusal::Unreadable => "unreadable",
            Refusal::TooLarge => "size",
            Refusal::Format => "format",
            Refusal::NoInput => "no_input",
            Refusal::Sidechain => "sidechain",
            Refusal::Meta => "meta",
            Refusal::Compact => "compact",
            Refusal::Session => "session",
            Refusal::Time => "time",
            Refusal::Stale => "stale",
            Refusal::NotPerson => "not_person",
        }
    }

    /// What failing the check means.
    pub fn meaning(self) -> &'static str {
        match self {
            Refusal::Record => "there is no single transcript for this session",
            Refusal::Unreadable => "the session's transcript can't be read",
            Refusal::TooLarge => "the session's transcript is larger than 8 MiB",
            Refusal::Format => "the session's transcript isn't in the runner's format",
            Refusal::NoInput => "the session's transcript holds no input",
            Refusal::Sidechain => "the latest input came from a side conversation",
            Refusal::Meta => "the latest input is a meta entry",
            Refusal::Compact => "the latest input is a compaction replay",
            Refusal::Session => "the latest input names another session",
            Refusal::Time => "the latest input carries no usable time",
            Refusal::Stale => "the latest input is more than 600 seconds old",
            Refusal::NotPerson => "the latest input isn't a person's own typing",
        }
    }

    /// The refusal as a message: the check's name and meaning, and the way
    /// that always works.
    pub fn message(self) -> String {
        format!(
            "a set as person from inside an agent session needs the session's latest input to be \
             the person's own; check '{}' failed: {}. Type the command yourself as the next \
             input, or run it from a shell outside the session",
            self.name(),
            self.meaning()
        )
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// Where the transcripts are: [`crate::transcript::projects_root`].
#[cfg(not(test))]
pub(crate) fn transcripts_root() -> Option<PathBuf> {
    crate::transcript::projects_root()
}

/// In unit tests the real account home is never read; a test that wants a
/// transcript sets the root with [`set_transcripts_root_for_test`].
#[cfg(test)]
pub(crate) fn transcripts_root() -> Option<PathBuf> {
    TEST_ROOT.with(|r| r.borrow().clone())
}

#[cfg(test)]
thread_local! {
    static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Set (or with `None`, clear) this thread's transcript root.
#[cfg(test)]
pub(crate) fn set_transcripts_root_for_test(root: Option<&Path>) {
    TEST_ROOT.with(|r| *r.borrow_mut() = root.map(Path::to_path_buf));
}

/// Whether session `id`'s latest input, in its transcript under `root`, was
/// a person's own typing made no more than [`MAX_AGE_SECS`] before `now`.
pub fn latest_input_is_person(
    root: Option<&Path>,
    id: &str,
    now: SystemTime,
) -> Result<(), Refusal> {
    let path = find_record(root.ok_or(Refusal::Record)?, id).ok_or(Refusal::Record)?;
    let input = last_input(&path)?.ok_or(Refusal::NoInput)?;
    decide(&input, id, now)
}

/// The last input of the transcript at `path`.
fn last_input(path: &Path) -> Result<Option<Input>, Refusal> {
    let file = open_plain(path).ok_or(Refusal::Unreadable)?;
    let len = file.metadata().map_err(|_| Refusal::Unreadable)?.len();
    if len > MAX_TRANSCRIPT_BYTES {
        return Err(Refusal::TooLarge);
    }
    let mut reader = BoundedLines::new(file.take(len), len as usize);
    let mut line = Vec::new();
    let mut last = None;
    loop {
        let n = match reader.next_into(&mut line) {
            Ok(n) => n,
            Err(LineError::Io) => return Err(Refusal::Unreadable),
            // Every line ends within the length taken at open.
            Err(LineError::TooLong) => return Err(Refusal::Format),
        };
        if n == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            // A trailing fragment the runner is still writing.
            break;
        }
        let entry: Line = serde_json::from_slice(&line).map_err(|_| Refusal::Format)?;
        if let Some(input) = entry.input() {
            last = Some(input);
        }
    }
    Ok(last)
}

/// Refuse `input` unless it is a person's own typing in session `id`, made
/// no more than [`MAX_AGE_SECS`] before `now`.
fn decide(input: &Input, id: &str, now: SystemTime) -> Result<(), Refusal> {
    // The runner writes `isSidechain` on every line of a conversation, so a
    // missing flag means a line koto can't place and refuses; `isMeta` and
    // `isCompactSummary` appear only when set, so their absence means false.
    if input.sidechain != Flag::False {
        return Err(Refusal::Sidechain);
    }
    if input.meta != Flag::Absent && input.meta != Flag::False {
        return Err(Refusal::Meta);
    }
    if input.compact != Flag::Absent && input.compact != Flag::False {
        return Err(Refusal::Compact);
    }
    if input.session.as_str() != Some(id) {
        return Err(Refusal::Session);
    }
    let at = input
        .timestamp
        .as_str()
        .and_then(crate::engine::wake::parse_rfc3339_millis)
        .ok_or(Refusal::Time)?;
    match now.duration_since(at) {
        Ok(age) if age > Duration::from_secs(MAX_AGE_SECS) => return Err(Refusal::Stale),
        Ok(_) => {}
        Err(ahead) if ahead.duration() > Duration::from_secs(AHEAD_SECS) => {
            return Err(Refusal::Time)
        }
        Err(_) => {}
    }
    let person = input.origin_kind.as_str() == Some("human")
        && (input.turn_origin.is_unset() || input.turn_origin.as_str() == Some("human"))
        && (input.prompt_source.is_unset()
            || input
                .prompt_source
                .as_str()
                .is_some_and(|s| PERSON_PROMPT_SOURCES.contains(&s)))
        && input.wakeup_source.is_unset();
    if !person {
        return Err(Refusal::NotPerson);
    }
    Ok(())
}

/// What the decision reads of the last input.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Input {
    sidechain: Flag,
    meta: Flag,
    compact: Flag,
    session: Tag,
    timestamp: Tag,
    origin_kind: Tag,
    turn_origin: Tag,
    prompt_source: Tag,
    wakeup_source: Tag,
}

/// One transcript line, as far as the check reads it. Every other field is
/// skipped without being kept.
#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "isSidechain", default)]
    sidechain: Flag,
    #[serde(rename = "isMeta", default)]
    meta: Flag,
    #[serde(rename = "isCompactSummary", default)]
    compact: Flag,
    #[serde(rename = "turnCompanion", default)]
    companion: Flag,
    #[serde(rename = "sessionId", default)]
    session: Tag,
    #[serde(default)]
    timestamp: Tag,
    #[serde(default)]
    origin: OriginTag,
    #[serde(rename = "turnOrigin", default)]
    turn_origin: Tag,
    #[serde(rename = "promptSource", default)]
    prompt_source: Tag,
    #[serde(rename = "wakeupSource", default)]
    wakeup_source: Tag,
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    attachment: Option<Attachment>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    content: Content,
}

#[derive(Deserialize)]
struct Attachment {
    #[serde(rename = "type", default)]
    kind: Tag,
    #[serde(default)]
    origin: OriginTag,
    #[serde(rename = "isMeta", default)]
    meta: Flag,
}

impl Line {
    /// The line as an input, or `None` when it isn't one.
    fn input(self) -> Option<Input> {
        let labelled = !self.origin.is_unset()
            || !self.turn_origin.is_unset()
            || !self.prompt_source.is_unset()
            || !self.wakeup_source.is_unset();
        let queued = self.kind == "attachment"
            && self
                .attachment
                .as_ref()
                .is_some_and(|a| a.kind.as_str() == Some("queued_command"));
        let user_input = self.kind == "user"
            && !self
                .message
                .as_ref()
                .is_some_and(|m| m.content == Content::ToolResults)
            && self.companion != Flag::True;
        if !(labelled || queued || user_input) {
            return None;
        }
        let (mut origin, mut meta) = (self.origin, self.meta);
        if queued {
            let a = self
                .attachment
                .expect("a queued command has its attachment");
            if origin.is_unset() {
                origin = a.origin;
            }
            if meta == Flag::Absent || meta == Flag::False {
                meta = a.meta;
            }
        }
        let origin_kind = match origin {
            OriginTag::Absent | OriginTag::Null => Tag::Absent,
            OriginTag::Kind(kind) => kind,
            OriginTag::Other => Tag::Other,
        };
        let input = Input {
            sidechain: self.sidechain,
            meta,
            compact: self.compact,
            session: self.session,
            timestamp: self.timestamp,
            origin_kind,
            turn_origin: self.turn_origin,
            prompt_source: self.prompt_source,
            wakeup_source: self.wakeup_source,
        };
        if !(self.kind == "user" || queued) {
            // An origin on a line of any other kind is never a person's
            // typing.
            return Some(Input {
                origin_kind: Tag::Other,
                ..input
            });
        }
        Some(input)
    }
}

// The field types below decode with hand-written visitors rather than
// `#[derive(Deserialize)]` on plain types or `#[serde(untagged)]`: a plain
// `String` or `bool` fails the whole line on a value of another type, which
// would refuse a transcript over a field the check never decides on, and
// `untagged` buffers the value, message text included, before choosing a
// variant. Each visitor maps an unexpected type to `Other` and skips nested
// values with `IgnoredAny`, so nothing is kept but what `decide` reads.

/// A string field: absent, `null`, a string, or something else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Tag {
    #[default]
    Absent,
    Null,
    Str(String),
    Other,
}

impl Tag {
    fn as_str(&self) -> Option<&str> {
        match self {
            Tag::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Absent or `null`.
    fn is_unset(&self) -> bool {
        matches!(self, Tag::Absent | Tag::Null)
    }
}

impl<'de> Deserialize<'de> for Tag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Tag;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Tag, E> {
                Ok(Tag::Str(v.to_string()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Tag, E> {
                Ok(Tag::Null)
            }
            fn visit_none<E: de::Error>(self) -> Result<Tag, E> {
                Ok(Tag::Null)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Tag, E> {
                Ok(Tag::Other)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Tag, E> {
                Ok(Tag::Other)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Tag, E> {
                Ok(Tag::Other)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Tag, E> {
                Ok(Tag::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Tag, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Tag::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tag, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Tag::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// A boolean flag: absent, `true`, `false`, or something else (`null`
/// included).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Flag {
    #[default]
    Absent,
    True,
    False,
    Other,
}

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Tag::deserialize_flag(d)? {
            Some(true) => Flag::True,
            Some(false) => Flag::False,
            None => Flag::Other,
        })
    }
}

impl Tag {
    /// A boolean, or `None` for any other value.
    fn deserialize_flag<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<bool>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Option<bool>, E> {
                Ok(Some(v))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_none<E: de::Error>(self) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Option<bool>, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<bool>, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<bool>, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        d.deserialize_any(V)
    }
}

/// A line's `origin`: absent, `null`, an object (whose `kind` is read and
/// every other member skipped), or something else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum OriginTag {
    #[default]
    Absent,
    Null,
    Kind(Tag),
    Other,
}

impl OriginTag {
    fn is_unset(&self) -> bool {
        matches!(self, OriginTag::Absent | OriginTag::Null)
    }
}

impl<'de> Deserialize<'de> for OriginTag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Object {
            #[serde(default)]
            kind: Tag,
        }
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OriginTag;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OriginTag, A::Error> {
                let o = Object::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(OriginTag::Kind(o.kind))
            }
            fn visit_unit<E: de::Error>(self) -> Result<OriginTag, E> {
                Ok(OriginTag::Null)
            }
            fn visit_none<E: de::Error>(self) -> Result<OriginTag, E> {
                Ok(OriginTag::Null)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<OriginTag, E> {
                Ok(OriginTag::Other)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<OriginTag, E> {
                Ok(OriginTag::Other)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<OriginTag, E> {
                Ok(OriginTag::Other)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<OriginTag, E> {
                Ok(OriginTag::Other)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<OriginTag, E> {
                Ok(OriginTag::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OriginTag, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(OriginTag::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// A message's content, as far as the check reads it: entirely tool
/// results, or anything else. Text is visited and dropped, never kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Content {
    ToolResults,
    #[default]
    Other,
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Item {
            #[serde(rename = "type", default)]
            kind: Tag,
        }
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Content;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content, A::Error> {
                let mut count = 0usize;
                let mut all = true;
                while let Some(item) = seq.next_element::<ItemOrOther>()? {
                    count += 1;
                    all &= matches!(item, ItemOrOther::Item(Item { kind: Tag::Str(ref k) }) if k == "tool_result");
                }
                Ok(if all && count > 0 {
                    Content::ToolResults
                } else {
                    Content::Other
                })
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_none<E: de::Error>(self) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Content, E> {
                Ok(Content::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Content, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Content::Other)
            }
        }
        /// A content item: an object whose `type` is read, or anything else.
        enum ItemOrOther {
            Item(Item),
            Other,
        }
        impl<'de> Deserialize<'de> for ItemOrOther {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct IV;
                impl<'de> Visitor<'de> for IV {
                    type Value = ItemOrOther;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str("any value")
                    }
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ItemOrOther, A::Error> {
                        Ok(ItemOrOther::Item(Item::deserialize(
                            de::value::MapAccessDeserializer::new(map),
                        )?))
                    }
                    fn visit_str<E: de::Error>(self, _: &str) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_unit<E: de::Error>(self) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_bool<E: de::Error>(self, _: bool) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_i64<E: de::Error>(self, _: i64) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_u64<E: de::Error>(self, _: u64) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_f64<E: de::Error>(self, _: f64) -> Result<ItemOrOther, E> {
                        Ok(ItemOrOther::Other)
                    }
                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<ItemOrOther, A::Error> {
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        Ok(ItemOrOther::Other)
                    }
                }
                d.deserialize_any(IV)
            }
        }
        d.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests;
