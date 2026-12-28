//! Known-credential redaction for captured command output
//! (DESIGN-koto-failure-reporting.md, Decision 5).
//!
//! A tick builds one [`Redactor`] beside its command environment. It holds
//! the values koto knows are secret -- the live credential-carrying
//! variables, the `pass_env:` values that reach a command, and koto's own
//! decider and cloud keys -- each tagged with the name of where it came from.
//! [`redact_capture`] runs once per stream, on raw bytes, before anything is
//! decoded, cut or handed to a consumer, and replaces every occurrence with
//! a marker `[REDACTED:<source>]`. The only way to get a [`RedactedText`] is
//! through this module, so code outside it can't reach raw capture.
//!
//! Values shorter than [`MIN_VALUE_LEN`] bytes are never searched for: they
//! match ordinary text too easily. Every other one is searched for without
//! its closing white space if that leaves [`MIN_VALUE_LEN`] or more bytes
//! ([`searched_value`]), since a command that prints it often leaves the white
//! space out. With an empty known set every step is skipped and the output is
//! byte-identical to a plain capture.

use aho_corasick::{AhoCorasick, MatchKind};

/// Shortest value searched for, and the shortest start of one masked at the
/// end of a text that may stop mid-value. A shorter fragment is accepted.
pub const MIN_VALUE_LEN: usize = 8;

/// Opening of every marker. ASCII, safe inside a JSON string, and outside
/// the variable-value allowlist, so a capture holding one can't be delivered.
const MARKER_OPEN: &str = "[REDACTED:";

/// Longest source name a marker carries, in bytes. A longer run of name
/// bytes after `[REDACTED:` isn't a marker, so text a command printed to
/// look like one can't make a cut back off over most of a stream.
pub const MAX_SOURCE_LEN: usize = 64;

/// `source` cut to at most [`MAX_SOURCE_LEN`] bytes, at a character
/// boundary, so every marker koto writes is one it recognizes.
fn bounded_source(source: &str) -> &str {
    if source.len() <= MAX_SOURCE_LEN {
        return source;
    }
    let mut end = MAX_SOURCE_LEN;
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    &source[..end]
}

/// The marker that replaces a value from `source`.
fn marker(source: &str) -> String {
    format!("{}{}]", MARKER_OPEN, bounded_source(source))
}

/// Whether `b` may appear in a source name: a variable name, or a
/// configuration setting name (which contains a dot).
fn is_source_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.'
}

/// Byte spans `[start, end)` of every marker in `bytes`, in order.
fn marker_spans(bytes: &[u8]) -> Vec<(usize, usize)> {
    let open = MARKER_OPEN.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i + open.len() < bytes.len() {
        if &bytes[i..i + open.len()] != open {
            i += 1;
            continue;
        }
        let name_start = i + open.len();
        let name_limit = bytes.len().min(name_start + MAX_SOURCE_LEN);
        let mut j = name_start;
        while j < name_limit && is_source_byte(bytes[j]) {
            j += 1;
        }
        if j > name_start && j < bytes.len() && bytes[j] == b']' {
            spans.push((i, j + 1));
            i = j + 1;
        } else {
            i += 1;
        }
    }
    spans
}

/// The source named by the first marker in `text`, if it holds one.
///
/// Used to refuse a capture that would store a marker as a variable value.
pub fn first_marker_source(text: &str) -> Option<&str> {
    marker_spans(text.as_bytes())
        .first()
        .map(|&(s, e)| &text[s + MARKER_OPEN.len()..e - 1])
}

/// The length of the longest prefix of `bytes`, at most `max` bytes long,
/// that neither splits a marker nor a UTF-8 character.
///
/// This is the one cut every bounded copy of redacted text goes through:
/// the capture bound itself, the log copies and the per-field caps. A cut
/// that would land inside a marker backs off to the marker's start, so a
/// reader never sees half a marker; it then backs off over continuation
/// bytes to the start of a character.
pub fn safe_cut_len(bytes: &[u8], max: usize) -> usize {
    if bytes.len() <= max {
        return bytes.len();
    }
    let mut cut = max;
    for (s, e) in marker_spans(bytes) {
        if s >= cut {
            break;
        }
        if cut < e {
            cut = s;
            break;
        }
    }
    // A UTF-8 character has at most three continuation bytes, so backing off
    // more than three can only mean the bytes aren't UTF-8; stop there.
    let mut backed = 0;
    while cut > 0 && backed < 3 && (bytes[cut] & 0xC0) == 0x80 {
        cut -= 1;
        backed += 1;
    }
    cut
}

/// Fold `raw` onto one line and bound it: every run of whitespace, line
/// breaks included, becomes one space, and text longer than `max_chars`
/// characters is cut to that many, the last three replaced by `...`, never
/// inside a redaction marker (one that would straddle the cut is dropped
/// whole). Empty or all-whitespace text is `None`.
///
/// `max_chars` must be at least 3.
pub fn fold_one_line(raw: &str, max_chars: usize) -> Option<String> {
    debug_assert!(max_chars >= 3, "fold_one_line needs room for its `...`");
    let folded = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.is_empty() {
        return None;
    }
    if folded.chars().count() <= max_chars {
        return Some(folded);
    }
    let at = folded
        .char_indices()
        .nth(max_chars - 3)
        .map(|(byte, _)| byte)
        .unwrap_or(folded.len());
    let end = safe_cut_len(folded.as_bytes(), at);
    let mut cut = folded[..end].to_string();
    cut.push_str("...");
    Some(cut)
}

/// Text that has been through redaction, or that koto wrote itself.
///
/// The field is private and the only constructors are this module's
/// redaction functions and the crate-private [`RedactedText::koto_note`]
/// (with [`RedactedText::push_koto_note`] to append), so a consumer that
/// holds one knows every known value in it has been replaced, and code
/// outside koto can't wrap text of its own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedactedText(String);

impl RedactedText {
    /// Text koto composed itself -- a timeout, polling or `working_dir` note --
    /// that holds no captured output.
    #[doc(hidden)]
    pub fn koto_note(text: impl Into<String>) -> Self {
        RedactedText(text.into())
    }

    /// Append koto-written `note` exactly as given.
    #[doc(hidden)]
    pub fn push_koto_note(&mut self, note: &str) {
        self.0.push_str(note);
    }

    /// The text as a `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The text as an owned `String`, for a consumer that stores it.
    pub fn into_string(self) -> String {
        self.0
    }

    /// At most `max_bytes` bytes of this text, cut at a character boundary
    /// and never inside a marker, with whether anything was dropped.
    pub fn cut_bytes(&self, max_bytes: usize) -> (RedactedText, bool) {
        let n = safe_cut_len(self.0.as_bytes(), max_bytes);
        (RedactedText(self.0[..n].to_string()), n < self.0.len())
    }

    /// At most `max_chars` characters of this text, never inside a marker,
    /// with whether anything was dropped.
    pub fn cut_chars(&self, max_chars: usize) -> (RedactedText, bool) {
        match self.0.char_indices().nth(max_chars) {
            Some((byte, _)) => self.cut_bytes(byte),
            None => (self.clone(), false),
        }
    }
}

impl std::ops::Deref for RedactedText {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RedactedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl serde::Serialize for RedactedText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl PartialEq<str> for RedactedText {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for RedactedText {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// The known values for one tick, and the automaton that finds them.
///
/// Holds credentials, so it is never serialized and its `Debug` form prints
/// source names only. Nothing that contains it derives `Debug`.
pub struct Redactor {
    /// Every searched spelling, as bytes, parallel to `pattern_source`.
    values: Vec<Vec<u8>>,
    /// Index into `sources` for each entry of `values`.
    pattern_source: Vec<usize>,
    /// Source names, in first-seen order.
    sources: Vec<String>,
    /// `None` when the set is empty.
    automaton: Option<AhoCorasick>,
    /// Length of the longest searched spelling.
    longest: usize,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("sources", &self.sources)
            .finish()
    }
}

/// The part of a known value to search for: `value` without its closing line
/// breaks, spaces and tabs, or all of it when fewer than [`MIN_VALUE_LEN`]
/// bytes would be left. White space at its start is part of the value.
pub fn searched_value(value: &str) -> &str {
    let bare = value.trim_end_matches(['\n', '\r', ' ', '\t']);
    if bare.len() < MIN_VALUE_LEN {
        value
    } else {
        bare
    }
}

/// The JSON string spellings of `value` that differ from it: as `serde_json`
/// escapes it, and again with `/` written as `\/`.
fn json_spellings(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let quoted = serde_json::to_string(value).unwrap_or_default();
    if quoted.len() < 2 {
        return out;
    }
    let escaped = quoted[1..quoted.len() - 1].to_string();
    let slashed = escaped.replace('/', "\\/");
    if escaped != value {
        out.push(escaped.clone());
    }
    if slashed != escaped && slashed != value {
        out.push(slashed);
    }
    out
}

impl Redactor {
    /// A redactor that knows nothing and changes nothing.
    pub fn empty() -> Self {
        Redactor {
            values: Vec::new(),
            pattern_source: Vec::new(),
            sources: Vec::new(),
            automaton: None,
            longest: 0,
        }
    }

    /// Build from `(source, value)` pairs in priority order.
    ///
    /// A value shorter than [`MIN_VALUE_LEN`] bytes is dropped. Each other one
    /// is cut to its [`searched_value`], so white space after it stays in the
    /// text, and is also searched in its JSON string spellings. When two
    /// sources carry the same value after that, the first one names it.
    pub fn new<I>(entries: I) -> Self
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut r = Self::empty();
        for (source, value) in entries {
            if value.len() < MIN_VALUE_LEN {
                continue;
            }
            let value = searched_value(&value);
            let mut spellings = vec![value.to_string()];
            spellings.extend(json_spellings(value));
            for spelling in spellings {
                if r.values.iter().any(|v| v.as_slice() == spelling.as_bytes()) {
                    continue;
                }
                let idx = match r.sources.iter().position(|s| *s == source) {
                    Some(i) => i,
                    None => {
                        r.sources.push(source.clone());
                        r.sources.len() - 1
                    }
                };
                r.longest = r.longest.max(spelling.len());
                r.values.push(spelling.into_bytes());
                r.pattern_source.push(idx);
            }
        }
        if !r.values.is_empty() {
            r.automaton = AhoCorasick::builder()
                .match_kind(MatchKind::Standard)
                .build(&r.values)
                .ok();
        }
        r
    }

    /// True when there is nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The source names this redactor knows, for diagnostics.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Every searched spelling with its source, in the order [`Redactor::new`]
    /// takes them. Passing these back to [`Redactor::new`] builds a redactor
    /// that finds at least the credentials this one does: it is how a
    /// background action's runner, a separate process, gets the tick's known
    /// set without it being written anywhere, and how a command's environment
    /// is copied. A value kept as it is stored, with fewer than
    /// [`MIN_VALUE_LEN`] bytes before a closing space, can have a JSON
    /// spelling with that many; the second redactor also searches for that
    /// spelling without the space, so it can mask more than this one.
    pub fn entries(&self) -> Vec<(String, String)> {
        self.values
            .iter()
            .zip(&self.pattern_source)
            .map(|(value, &source)| {
                (
                    self.sources[source].clone(),
                    String::from_utf8_lossy(value).into_owned(),
                )
            })
            .collect()
    }

    /// How many bytes a capture reader must keep for a `limit`-byte bound so
    /// that a value starting before `limit` is seen whole:
    /// `limit + max(L, 1) - 1`, where L is the longest searched spelling.
    pub fn retention(&self, limit: usize) -> usize {
        limit + self.longest.max(1) - 1
    }

    /// Every occurrence of a known value in `hay`, overlapping ones included,
    /// as `(start, end, source index)`.
    fn matches(&self, hay: &[u8]) -> Vec<(usize, usize, usize)> {
        match &self.automaton {
            Some(ac) => ac
                .find_overlapping_iter(hay)
                .map(|m| {
                    (
                        m.start(),
                        m.end(),
                        self.pattern_source[m.pattern().as_usize()],
                    )
                })
                .collect(),
            // The automaton only fails to build past internal size limits a
            // handful of values can't reach. It isn't provably unreachable
            // (a config file can hold a value of any size), so fail closed:
            // search directly rather than letting a value through.
            None => {
                let mut out = Vec::new();
                for (p, v) in self.values.iter().enumerate() {
                    if v.is_empty() || v.len() > hay.len() {
                        continue;
                    }
                    for start in 0..=hay.len() - v.len() {
                        if &hay[start..start + v.len()] == v.as_slice() {
                            out.push((start, start + v.len(), self.pattern_source[p]));
                        }
                    }
                }
                out
            }
        }
    }

    /// The longest suffix of `hay`, at least [`MIN_VALUE_LEN`] bytes, that is
    /// a prefix of a known value: what a stream cut off mid-value leaves.
    fn kill_tail(&self, hay: &[u8]) -> Option<(usize, usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for (p, v) in self.values.iter().enumerate() {
            let max_k = v.len().min(hay.len());
            let floor = best.map_or(MIN_VALUE_LEN, |(k, _)| k + 1);
            let mut k = max_k;
            while k >= floor {
                if hay.ends_with(&v[..k]) {
                    best = Some((k, p));
                    break;
                }
                k -= 1;
            }
        }
        best.map(|(k, p)| (hay.len() - k, hay.len(), self.pattern_source[p]))
    }

    /// Matches merged into disjoint spans, each named by its earliest match.
    fn spans(&self, hay: &[u8], killed: bool) -> Vec<(usize, usize, usize)> {
        let mut found = self.matches(hay);
        if killed {
            // A value can hold line breaks itself, so both ends count: the
            // last byte, and the last byte before the closing line breaks.
            // The ends between them don't. A start of a value that ends in a
            // line break of its own, with one more after it, is masked only
            // when 8 bytes are left without its closing line breaks.
            found.extend(self.kill_tail(hay));
            let end = hay
                .iter()
                .rposition(|b| !matches!(b, b'\n' | b'\r'))
                .map_or(0, |last| last + 1);
            if end < hay.len() {
                found.extend(self.kill_tail(&hay[..end]));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut spans: Vec<(usize, usize, usize)> = Vec::new();
        for m in found {
            match spans.last_mut() {
                Some(last) if m.0 < last.1 => last.1 = last.1.max(m.1),
                _ => spans.push(m),
            }
        }
        spans
    }
}

/// Decode captured bytes, dropping a trailing partial UTF-8 sequence.
///
/// A cut at a byte count can split a multi-byte character. An incomplete
/// tail is dropped; any other invalid byte is replaced, so a command
/// emitting binary still yields readable output rather than nothing.
fn decode_capture(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        // `error_len() == None` means the input ended mid-character.
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Redact one captured stream and bound it to `limit` bytes.
///
/// `raw` is what the reader kept (at most [`Redactor::retention`] bytes),
/// `raw_total` how many bytes the stream carried in all, and `killed`
/// whether the stream may end mid-value, because koto killed the command,
/// ended a process the command left behind that could still write to the
/// stream, or stopped waiting for the stream.
/// Returns the text and whether it was cut: the stream carried more than
/// `limit` bytes, or its markers pushed it past `limit`.
///
/// Every known value is found on the raw bytes, overlapping matches merge
/// into one span, and each span becomes one marker. When the whole stream
/// was kept and `killed` is set, a trailing suffix of at least
/// [`MIN_VALUE_LEN`] bytes that begins a known value is masked too, and so
/// is one right before the closing line breaks. Those stay, unless they are
/// part of a masked value themselves. Output is emitted by raw offset up to
/// `limit`, a span that starts before `limit` emitted whole as its marker; a
/// final cut at `limit` backs off to the start of any marker it would split
/// and to a character boundary.
///
/// The result equals redacting the whole stream and then cutting it in raw
/// coordinates, with one exception: when closing line breaks run past what
/// the reader kept, the start of a value before them isn't masked.
pub fn redact_capture(
    raw: &[u8],
    raw_total: usize,
    killed: bool,
    limit: usize,
    redactor: &Redactor,
) -> (RedactedText, bool) {
    if redactor.is_empty() {
        let kept = &raw[..raw.len().min(limit)];
        return (RedactedText(decode_capture(kept)), raw_total > limit);
    }

    // The stream's true end is inside `raw` only when nothing was dropped.
    // The tail is masked only when the stream may end mid-value, which is
    // what `killed` says. A stream that ended on its own and happens to end
    // with the start of a known value (`ghp_...`, `https://...`) printed
    // ordinary text, and masking it would put a marker where no credential
    // was. The condition is on what the reader kept (`raw.len()`), not on
    // `limit`: past the retention bound the true end isn't seen at all.
    let whole = raw_total <= raw.len();
    let spans = redactor.spans(raw, killed && whole);

    let mut out: Vec<u8> = Vec::with_capacity(raw.len().min(limit));
    let mut pos = 0;
    for &(start, end, source) in &spans {
        if start >= limit {
            break;
        }
        out.extend_from_slice(&raw[pos..start]);
        out.extend_from_slice(marker(&redactor.sources[source]).as_bytes());
        pos = end;
    }
    let end = raw.len().min(limit);
    if pos < end {
        out.extend_from_slice(&raw[pos..end]);
    }

    let cut = safe_cut_len(&out, limit);
    let truncated = raw_total > limit || cut < out.len();
    (RedactedText(decode_capture(&out[..cut])), truncated)
}

/// Replace every known value in text koto composed from other inputs.
pub fn redact_str(text: &str, redactor: &Redactor) -> RedactedText {
    if redactor.is_empty() {
        return RedactedText(text.to_string());
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (start, end, source) in redactor.spans(bytes, false) {
        out.push_str(&String::from_utf8_lossy(&bytes[pos..start]));
        out.push_str(&marker(&redactor.sources[source]));
        pos = end;
    }
    out.push_str(&String::from_utf8_lossy(&bytes[pos..]));
    RedactedText(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(pairs: &[(&str, &str)]) -> Redactor {
        Redactor::new(pairs.iter().map(|(s, v)| (s.to_string(), v.to_string())))
    }

    /// Capture `stream` as the reader would: keep `retention` bytes, count
    /// the rest.
    fn capture(stream: &[u8], killed: bool, limit: usize, red: &Redactor) -> (RedactedText, bool) {
        let keep = stream.len().min(red.retention(limit));
        redact_capture(&stream[..keep], stream.len(), killed, limit, red)
    }

    /// Every run of `MIN_VALUE_LEN` or more bytes of `value` found in `text`.
    fn fragment_of(text: &str, value: &str) -> Option<String> {
        let v = value.as_bytes();
        for len in (MIN_VALUE_LEN..=v.len()).rev() {
            for start in 0..=v.len() - len {
                let frag = &value[start..start + len];
                if text.contains(frag) {
                    return Some(frag.to_string());
                }
            }
        }
        None
    }

    #[test]
    fn a_value_is_replaced_by_a_marker_naming_its_source() {
        let red = r(&[("GH_TOKEN", "ghp_secretvalue123")]);
        let (text, cut) = capture(b"token=ghp_secretvalue123 ok\n", false, 1024, &red);
        assert_eq!(text, "token=[REDACTED:GH_TOKEN] ok\n");
        assert!(!cut);
    }

    #[test]
    fn seven_bytes_is_not_searched_and_eight_is() {
        let red = r(&[("GH_TOKEN", "abcdefg")]);
        assert!(red.is_empty());
        let (text, _) = capture(b"x abcdefg y", false, 64, &red);
        assert_eq!(text, "x abcdefg y");
        let red = r(&[("GH_TOKEN", "abcdefgh")]);
        let (text, _) = capture(b"x abcdefgh y", false, 64, &red);
        assert_eq!(text, "x [REDACTED:GH_TOKEN] y");
    }

    #[test]
    fn overlapping_values_merge_into_one_marker() {
        let red = r(&[("A_TOKEN", "aaaabbbbcccc"), ("B_TOKEN", "bbbbccccdddd")]);
        let (text, _) = capture(b"<aaaabbbbccccdddd>", false, 64, &red);
        assert_eq!(text, "<[REDACTED:A_TOKEN]>");
        // A value inside another is covered by the outer one.
        let red = r(&[("OUTER", "0123456789abcdef"), ("INNER", "456789ab")]);
        let (text, _) = capture(b"-0123456789abcdef-", false, 64, &red);
        assert_eq!(text, "-[REDACTED:OUTER]-");
    }

    #[test]
    fn the_first_source_wins_a_duplicate_value() {
        let red = r(&[
            ("GH_TOKEN", "same-value-123"),
            ("GITHUB_TOKEN", "same-value-123"),
        ]);
        assert_eq!(red.sources(), &["GH_TOKEN".to_string()]);
        assert_eq!(redact_str("same-value-123", &red), "[REDACTED:GH_TOKEN]");
    }

    #[test]
    fn json_escaped_spellings_are_caught() {
        let value = "pa\"ss/wo\\rd-1";
        let red = r(&[("GH_DB", value)]);
        let escaped = serde_json::to_string(value).unwrap();
        let inner = &escaped[1..escaped.len() - 1];
        let text = redact_str(&format!("{{\"m\":\"{}\"}}", inner), &red);
        assert_eq!(text, "{\"m\":\"[REDACTED:GH_DB]\"}");
        let slashed = inner.replace('/', "\\/");
        let text = redact_str(&format!("x {} y", slashed), &red);
        assert_eq!(text, "x [REDACTED:GH_DB] y");
        let text = redact_str(value, &red);
        assert_eq!(text, "[REDACTED:GH_DB]");
    }

    #[test]
    fn a_value_is_found_without_its_closing_white_space() {
        let value = "ghp_0123456789abcdefghij";
        for closing in ["\n", "\r", "\r\n", "\n\n", " ", "\t", " \n", "\t \r\n"] {
            let red = r(&[("GH_TOKEN", &format!("{value}{closing}"))]);
            let text = redact_str(&format!("{{\"token\":\"{value}\"}}"), &red);
            assert_eq!(
                text, "{\"token\":\"[REDACTED:GH_TOKEN]\"}",
                "stored with {closing:?}"
            );
        }
    }

    #[test]
    fn white_space_after_a_value_stays_in_the_text() {
        let value = "ghp_0123456789abcdefghij";
        let endings = ["\n", "\r\n", "\n\n", " ", "\t", " \n"];
        for closing in endings {
            let red = r(&[("GH_TOKEN", &format!("{value}{closing}"))]);
            for after in endings {
                let text = redact_str(&format!("token {value}{after}next"), &red);
                assert_eq!(
                    text.as_str(),
                    format!("token [REDACTED:GH_TOKEN]{after}next"),
                    "stored with {closing:?}"
                );
            }
        }
    }

    #[test]
    fn closing_white_space_is_line_breaks_spaces_and_tabs() {
        let value = "ghp_0123456789abcdefghij";
        for closing in ['\n', '\r', ' ', '\t'] {
            let red = r(&[("GH_TOKEN", &format!("{value}{closing}"))]);
            assert_eq!(
                redact_str(value, &red),
                "[REDACTED:GH_TOKEN]",
                "{closing:?}"
            );
        }
        // Any other character is part of the value.
        for closing in ['\u{c}', '\u{b}', '\u{a0}'] {
            let stored = format!("{value}{closing}");
            let red = r(&[("GH_TOKEN", &stored)]);
            assert_eq!(redact_str(value, &red), value, "{closing:?}");
            assert_eq!(
                redact_str(&stored, &red),
                "[REDACTED:GH_TOKEN]",
                "{closing:?}"
            );
        }
    }

    #[test]
    fn a_value_with_under_eight_bytes_before_its_closing_white_space_is_searched_as_stored() {
        // Eight bytes are left: they are searched for.
        let red = r(&[("GH_TOKEN", "abcdefgh\n")]);
        assert_eq!(redact_str("x abcdefgh y", &red), "x [REDACTED:GH_TOKEN] y");
        // Seven are left: only the value with its line break is.
        let red = r(&[("GH_TOKEN", "abcdefg\n")]);
        assert_eq!(redact_str("x abcdefg y", &red), "x abcdefg y");
        assert_eq!(redact_str("x abcdefg\ny", &red), "x [REDACTED:GH_TOKEN]y");
        // Nothing is left: text without the ten line breaks is unchanged.
        let breaks = "\n".repeat(10);
        let red = r(&[("GH_TOKEN", &breaks)]);
        assert_eq!(redact_str("one\n\ntwo\n", &red), "one\n\ntwo\n");
        assert_eq!(
            redact_str(&format!("one{breaks}two"), &red),
            "one[REDACTED:GH_TOKEN]two"
        );
    }

    #[test]
    fn white_space_at_the_start_of_a_value_is_part_of_it() {
        for opening in [" ", "\n"] {
            let stored = format!("{opening}abcdefghijkl");
            let red = r(&[("GH_TOKEN", &stored)]);
            assert_eq!(redact_str("x-abcdefghijkl", &red), "x-abcdefghijkl");
            assert_eq!(
                redact_str(&format!("x{stored}"), &red),
                "x[REDACTED:GH_TOKEN]"
            );
            // It counts toward the eight bytes at the end of a cut text.
            let stream = format!("x{}", &stored[..8]);
            let (text, _) = capture(stream.as_bytes(), true, 1024, &red);
            assert_eq!(text, "x[REDACTED:GH_TOKEN]");
        }
    }

    #[test]
    fn a_json_spelling_is_found_without_the_values_closing_white_space() {
        let stored = "pa\"ss/word-1\n";
        let red = r(&[("GH_DB", stored)]);
        let bare = serde_json::to_string(stored.trim_end()).unwrap();
        assert_eq!(redact_str(&bare, &red), "\"[REDACTED:GH_DB]\"");
        // The line break written as an escape stays in the text.
        let whole = serde_json::to_string(stored).unwrap();
        assert_eq!(redact_str(&whole, &red), "\"[REDACTED:GH_DB]\\n\"");
    }

    #[test]
    fn a_value_of_several_lines_is_found_whole_without_its_closing_line_break() {
        let red = r(&[("SIGNING_KEY", "made-up-line\nsecond-line\n")]);
        assert_eq!(
            redact_str("<made-up-line\nsecond-line>", &red),
            "<[REDACTED:SIGNING_KEY]>"
        );
        // One line of it isn't the value.
        assert_eq!(redact_str("<made-up-line>", &red), "<made-up-line>");
    }

    #[test]
    fn values_that_differ_only_in_closing_white_space_are_named_by_the_first_source() {
        let red = r(&[
            ("GH_TOKEN", "same-value-123\n"),
            ("GITHUB_TOKEN", "same-value-123"),
        ]);
        assert_eq!(
            redact_str("<same-value-123>", &red),
            "<[REDACTED:GH_TOKEN]>"
        );
    }

    #[test]
    fn a_redactor_built_from_entries_finds_the_same_credentials() {
        let pairs = [
            ("GH_TOKEN", "ghp_0123456789\n"),
            ("GH_DB", "pa\"ss/word-1 \t"),
            ("SHORT", "abcdefg\n"),
            ("PLAIN", "plain-value-1"),
        ];
        let first = r(&pairs);
        let second = Redactor::new(first.entries());
        assert_eq!(
            redact_str("<ghp_0123456789> <pa\"ss/word-1> <abcdefg\n>", &second),
            "<[REDACTED:GH_TOKEN]> <[REDACTED:GH_DB]> <[REDACTED:SHORT]>"
        );
        for (_, value) in pairs {
            for text in [value.to_string(), serde_json::to_string(value).unwrap()] {
                assert_eq!(
                    redact_str(&text, &first),
                    redact_str(&text, &second).as_str()
                );
            }
        }
    }

    #[test]
    fn an_empty_set_is_byte_identical_including_exactly_the_bound() {
        let red = Redactor::empty();
        assert_eq!(red.retention(65_536), 65_536);
        let stream = vec![b'x'; 65_536];
        let (text, cut) = capture(&stream, false, 65_536, &red);
        assert_eq!(text.len(), 65_536);
        assert!(!cut);
        let stream = vec![b'x'; 65_537];
        let (text, cut) = capture(&stream, false, 65_536, &red);
        assert_eq!(text.len(), 65_536);
        assert!(cut);
        // Invalid and split characters decode as a plain capture does.
        let (text, _) = capture(&[b'a', 0xFF, b'b', 0xC3], false, 64, &red);
        assert_eq!(text.as_str(), "a\u{FFFD}b\u{FFFD}");
    }

    #[test]
    fn a_value_at_every_offset_near_the_bound_leaves_no_fragment() {
        let value = "ghp_0123456789abcdefghij";
        let red = r(&[("GH_TOKEN", value)]);
        let limit = 256;
        let l = value.len();
        for offset in (limit - l)..=limit {
            let mut stream = "x".repeat(offset);
            stream.push_str(value);
            stream.push_str(&"y".repeat(300));
            let (text, cut) = capture(stream.as_bytes(), false, limit, &red);
            assert!(cut, "offset {offset}");
            assert!(text.len() <= limit, "offset {offset}");
            assert_eq!(fragment_of(&text, value), None, "offset {offset}: {text}");
            assert!(!text.contains("[REDACTED:GH_TOKE") || text.contains("[REDACTED:GH_TOKEN]"));
        }
    }

    #[test]
    fn a_kill_mid_value_masks_its_head() {
        let value = "ghp_0123456789abcdefghij";
        let red = r(&[("GH_TOKEN", value)]);
        let stream = format!("partial {}", &value[..12]);
        let (text, cut) = capture(stream.as_bytes(), true, 1024, &red);
        assert_eq!(text, "partial [REDACTED:GH_TOKEN]");
        assert!(!cut);
        // Not killed: an ordinary ending is left alone.
        let (text, _) = capture(stream.as_bytes(), false, 1024, &red);
        assert_eq!(text.as_str(), stream);
        // Seven bytes of head is below the floor.
        let stream = format!("partial {}", &value[..7]);
        let (text, _) = capture(stream.as_bytes(), true, 1024, &red);
        assert_eq!(text.as_str(), stream);
    }

    #[test]
    fn closing_line_breaks_after_the_head_of_a_value_stay_and_the_head_is_masked() {
        let value = "ghp_0123456789abcdefghij";
        let red = r(&[("GH_TOKEN", value)]);
        for breaks in ["\n", "\r", "\r\n", "\n\n", "\r\n\r\n"] {
            let stream = format!("partial {}{breaks}", &value[..12]);
            let (text, cut) = capture(stream.as_bytes(), true, 1024, &red);
            assert_eq!(
                text.as_str(),
                format!("partial [REDACTED:GH_TOKEN]{breaks}")
            );
            assert!(!cut);
            // Not killed: an ordinary ending is left alone.
            let (text, _) = capture(stream.as_bytes(), false, 1024, &red);
            assert_eq!(text.as_str(), stream);
        }
    }

    #[test]
    fn only_a_head_of_eight_or_more_bytes_right_before_the_closing_line_breaks_is_masked() {
        let value = "ghp_0123456789abcdefghij";
        let red = r(&[("GH_TOKEN", value)]);
        for stream in [
            // Seven bytes are below the floor.
            format!("partial {}\n", &value[..7]),
            // Something other than a line break follows the head.
            format!("partial {} \n", &value[..12]),
            format!("partial {}\"\n", &value[..12]),
            // The head is on an earlier line.
            format!("partial {}\ndone\n", &value[..12]),
        ] {
            let (text, _) = capture(stream.as_bytes(), true, 1024, &red);
            assert_eq!(text.as_str(), stream);
        }
        let stream = format!("partial {}\n", &value[..8]);
        let (text, _) = capture(stream.as_bytes(), true, 1024, &red);
        assert_eq!(text.as_str(), "partial [REDACTED:GH_TOKEN]\n");
    }

    #[test]
    fn a_value_with_a_line_break_in_it_is_masked_when_cut_right_after_the_break() {
        let red = r(&[("SIGNING_KEY", "made-up-line\nsecond-line")]);
        let (text, _) = capture(b"key made-up-line\n", true, 1024, &red);
        assert_eq!(text.as_str(), "key [REDACTED:SIGNING_KEY]");
        // With a second break the text ends in no head of the value, so only
        // the part before the breaks counts, and both breaks stay.
        let (text, _) = capture(b"key made-up-line\n\n", true, 1024, &red);
        assert_eq!(text.as_str(), "key [REDACTED:SIGNING_KEY]\n\n");
    }

    /// The text ends in the head of one value with its closing line break,
    /// and in the head of another without it. Both are masked, whichever is
    /// longer, and what overlaps becomes one marker.
    #[test]
    fn heads_of_two_values_with_and_without_the_closing_line_break_are_both_masked() {
        let stream = b"text made-up-line-one\n";

        let broken = ("SIGNING_KEY", "line-one\nline-two");
        let plain = ("GH_TOKEN", "made-up-line-one-more");
        for pairs in [[broken, plain], [plain, broken]] {
            let (text, _) = capture(stream, true, 1024, &r(&pairs));
            assert_eq!(text.as_str(), "text [REDACTED:GH_TOKEN]");
        }

        let broken = ("SIGNING_KEY", "made-up-line-one\nline-two");
        let plain = ("GH_TOKEN", "line-one-more");
        for pairs in [[broken, plain], [plain, broken]] {
            let (text, _) = capture(stream, true, 1024, &r(&pairs));
            assert_eq!(text.as_str(), "text [REDACTED:SIGNING_KEY]");
        }
    }

    #[test]
    fn the_head_of_a_value_stored_with_closing_white_space_is_masked_in_cut_text() {
        let value = "ghp_0123456789abcdefghij";
        for closing in ["\n", "\r\n", " ", "\t", " \n"] {
            let red = r(&[("GH_TOKEN", &format!("{value}{closing}"))]);
            for (head, after) in [(12, ""), (12, "\n"), (value.len(), ""), (value.len(), "\n")] {
                let stream = format!("partial {}{after}", &value[..head]);
                let (text, _) = capture(stream.as_bytes(), true, 1024, &red);
                assert_eq!(
                    text.as_str(),
                    format!("partial [REDACTED:GH_TOKEN]{after}"),
                    "stored with {closing:?}, {head} bytes"
                );
            }
        }
    }

    #[test]
    fn a_marker_is_never_split_by_the_final_cut() {
        let red = r(&[("A_VERY_LONG_SOURCE_NAME_FOR_THE_TOKEN", "short123")]);
        // The value starts just before the bound; its marker is longer than
        // the room left, so the cut drops it whole rather than splitting it.
        let stream = format!("{}short123", "x".repeat(60));
        let (text, cut) = capture(stream.as_bytes(), false, 64, &red);
        assert_eq!(text.as_str(), "x".repeat(60));
        assert!(cut);
    }

    #[test]
    fn cut_helpers_respect_markers_and_characters() {
        let red = r(&[("GH_TOKEN", "ghp_secretvalue123")]);
        let text = redact_str("ab ghp_secretvalue123 é", &red);
        let (cut, dropped) = text.cut_bytes(8);
        assert_eq!(cut, "ab ");
        assert!(dropped);
        let (whole, dropped) = text.cut_bytes(1000);
        assert_eq!(whole, text);
        assert!(!dropped);
        let (cut, _) = text.cut_bytes(text.len() - 1);
        assert_eq!(cut, "ab [REDACTED:GH_TOKEN] ");
        let (cut, dropped) = text.cut_chars(4);
        assert_eq!(cut, "ab ");
        assert!(dropped);
        assert_eq!(first_marker_source(&text), Some("GH_TOKEN"));
        assert_eq!(first_marker_source("[REDACTED:] [REDACTED:x"), None);
        assert_eq!(
            first_marker_source("a [REDACTED:session.cloud.access_key] b"),
            Some("session.cloud.access_key")
        );
    }

    #[test]
    fn a_marker_source_name_is_bounded() {
        // A fake marker with a huge source name, printed across the bound,
        // isn't a marker: the cut stays at the bound instead of backing off
        // to its start.
        let fake = format!("[REDACTED:{}]", "A".repeat(10_000));
        let text = redact_str(
            &format!("head {}", fake),
            &r(&[("GH_TOKEN", "unused-value")]),
        );
        let (cut, dropped) = text.cut_bytes(1000);
        assert_eq!(cut.len(), 1000);
        assert!(dropped);
        assert_eq!(first_marker_source(&fake), None);
        // One byte over the bound isn't a marker; exactly the bound is.
        let over = format!("[REDACTED:{}]", "B".repeat(MAX_SOURCE_LEN + 1));
        assert_eq!(first_marker_source(&over), None);
        let at = "C".repeat(MAX_SOURCE_LEN);
        assert_eq!(
            first_marker_source(&format!("x [REDACTED:{}] y", at)),
            Some(at.as_str())
        );
        // A source name koto knows that is longer than the bound is written
        // shortened, so its marker is still recognized and never split.
        let long = format!("LONG_{}", "N".repeat(100));
        let red = r(&[(long.as_str(), "long-source-secret")]);
        let text = redact_str("a long-source-secret b", &red);
        let shown = &long[..MAX_SOURCE_LEN];
        assert_eq!(text, format!("a [REDACTED:{}] b", shown).as_str());
        assert_eq!(first_marker_source(&text), Some(shown));
        let (cut, _) = text.cut_bytes(10);
        assert_eq!(cut, "a ");
    }

    #[test]
    fn debug_prints_source_names_only() {
        let red = r(&[("GH_TOKEN", "ghp_secretvalue123")]);
        let shown = format!("{:?}", red);
        assert!(shown.contains("GH_TOKEN"));
        assert!(!shown.contains("secretvalue"));
    }

    /// Redact the whole stream with an independent search, then cut in raw
    /// coordinates: the definition `redact_capture` must match, except when
    /// closing line breaks run past what the reader kept. Without
    /// `before_breaks`, only the end of the stream counts as a place where a
    /// value may have been cut, so a test can tell what the other place adds.
    fn reference(
        stream: &[u8],
        killed: bool,
        limit: usize,
        values: &[(&str, &str)],
        before_breaks: bool,
    ) -> (String, bool) {
        let mut spellings: Vec<(Vec<u8>, String)> = Vec::new();
        for (s, v) in values {
            if v.len() < MIN_VALUE_LEN {
                continue;
            }
            // Without its closing white space, if that leaves enough of it.
            let mut kept = v.len();
            while kept > 0 && b"\n\r \t".contains(&v.as_bytes()[kept - 1]) {
                kept -= 1;
            }
            let v: &str = if kept < MIN_VALUE_LEN { v } else { &v[..kept] };
            let mut all = vec![v.to_string()];
            all.extend(json_spellings(v));
            for sp in all {
                if !spellings.iter().any(|(b, _)| b == sp.as_bytes()) {
                    spellings.push((sp.into_bytes(), s.to_string()));
                }
            }
        }
        let mut found: Vec<(usize, usize, String)> = Vec::new();
        for (v, s) in &spellings {
            for start in 0..stream.len() {
                if stream[start..].starts_with(v) {
                    found.push((start, start + v.len(), s.clone()));
                }
            }
        }
        // The two places a value may have been cut: the end of the stream,
        // and the end of what comes before its closing line breaks.
        let mut ends = Vec::new();
        if killed {
            ends.push(stream.len());
            let mut end = stream.len();
            while end > 0 && matches!(stream[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            if before_breaks && end < stream.len() {
                ends.push(end);
            }
        }
        for end in ends {
            let text = &stream[..end];
            let mut best: Option<(usize, String)> = None;
            for (v, s) in &spellings {
                for k in (MIN_VALUE_LEN..=v.len().min(end)).rev() {
                    if text.ends_with(&v[..k]) {
                        if best.as_ref().is_none_or(|(bk, _)| k > *bk) {
                            best = Some((k, s.clone()));
                        }
                        break;
                    }
                }
            }
            if let Some((k, s)) = best {
                found.push((end - k, end, s));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut spans: Vec<(usize, usize, String)> = Vec::new();
        for m in found {
            match spans.last_mut() {
                Some(last) if m.0 < last.1 => last.1 = last.1.max(m.1),
                _ => spans.push(m),
            }
        }
        let mut out = Vec::new();
        let mut pos = 0;
        for (s, e, src) in &spans {
            if *s >= limit {
                break;
            }
            out.extend_from_slice(&stream[pos..*s]);
            out.extend_from_slice(marker(src).as_bytes());
            pos = *e;
        }
        let end = stream.len().min(limit);
        if pos < end {
            out.extend_from_slice(&stream[pos..end]);
        }
        let cut = safe_cut_len(&out, limit);
        let truncated = stream.len() > limit || cut < out.len();
        (decode_capture(&out[..cut]), truncated)
    }

    #[test]
    fn redact_capture_equals_redacting_the_whole_stream_then_cutting() {
        // A small fixed-seed generator: the cases are the same on every run.
        let mut seed: u64 = 0x5eed_c0de_1234_5678;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let values: &[(&str, &str)] = &[
            ("GH_TOKEN", "abcabcabXY"),
            ("HTTPS_PROXY", "bcabXYzz/q"),
            ("GH_DB", "pw\"q/ab12"),
            ("SHORT", "abc"),
            ("decider.api_key", "zzzzzzzzzzzz"),
            ("GITHUB_TOKEN", "Xqzcab/ab\n"),
            ("AWS_ACCESS_KEY_ID", "qbca\"Xzab \r\n"),
        ];
        let red = r(values);
        let alphabet: &[&[u8]] = &[
            b"a",
            b"b",
            b"c",
            b"X",
            b"Y",
            b"z",
            b"/",
            b"\\",
            b"\"",
            b"q",
            b"\n",
            "é".as_bytes(),
        ];
        let compare = |case: usize, stream: &[u8], killed: bool, limit: usize| {
            let (got, got_cut) = capture(stream, killed, limit, &red);
            let (want, want_cut) = reference(stream, killed, limit, values, true);
            assert_eq!(
                (got.as_str(), got_cut),
                (want.as_str(), want_cut),
                "case {case}: stream {:?} limit {limit} killed {killed}",
                String::from_utf8_lossy(stream)
            );
        };
        let text = |next: &mut dyn FnMut(u64) -> u64, len: usize| {
            let mut stream: Vec<u8> = Vec::new();
            while stream.len() < len {
                if next(6) == 0 {
                    let (_, v) = values[next(values.len() as u64) as usize];
                    let mut sp = vec![v.to_string()];
                    sp.extend(json_spellings(v));
                    let pick = &sp[next(sp.len() as u64) as usize];
                    // Sometimes only a head of the value, as a kill leaves.
                    let take = if next(3) == 0 {
                        1 + next(pick.len() as u64) as usize
                    } else {
                        pick.len()
                    };
                    stream.extend_from_slice(&pick.as_bytes()[..take]);
                } else {
                    stream.extend_from_slice(alphabet[next(alphabet.len() as u64) as usize]);
                }
            }
            stream
        };
        for case in 0..3000 {
            let len = next(90) as usize;
            let stream = text(&mut next, len);
            let limit = 1 + next(60) as usize;
            let killed = next(2) == 0;
            compare(case, &stream, killed, limit);
        }

        // Texts that end in the head of a value and closing line breaks, which
        // the cases above hardly ever do. One head in eight is a byte too
        // short to be masked, and one stream in four ended by itself.
        let long: Vec<&str> = values
            .iter()
            .map(|(_, v)| *v)
            .filter(|v| v.len() > MIN_VALUE_LEN)
            .collect();
        let breaks = ["\n", "\r\n", "\n\n"];
        let (mut decided, mut too_short, mut ended) = (0, 0, 0);
        for case in 3000..3400 {
            let len = next(40) as usize;
            let mut stream = text(&mut next, len);
            let value = long[next(long.len() as u64) as usize];
            let head = if next(8) == 0 {
                MIN_VALUE_LEN - 1
            } else {
                MIN_VALUE_LEN + next((value.len() - MIN_VALUE_LEN) as u64) as usize
            };
            stream.extend_from_slice(&value.as_bytes()[..head]);
            stream.extend_from_slice(breaks[next(breaks.len() as u64) as usize].as_bytes());
            let limit = 40 + next(60) as usize;
            let killed = next(4) != 0;
            compare(case, &stream, killed, limit);

            let with = reference(&stream, killed, limit, values, true);
            let without = reference(&stream, killed, limit, values, false);
            if with != without {
                decided += 1;
            } else if !killed {
                ended += 1;
            } else if head < MIN_VALUE_LEN {
                too_short += 1;
            }
        }
        // Each kind of case has to come up: a head masked because of the rule
        // for closing line breaks, one too short for it, and one in a stream
        // that ended by itself.
        assert!(
            decided > 0 && too_short > 0 && ended > 0,
            "decided {decided}, too short {too_short}, ended by themselves {ended}"
        );
    }
}
