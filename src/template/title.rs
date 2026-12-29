//! What a state's `title:` may hold.
//!
//! A title is the readable name a template gives a state. Readers show it
//! beside the state's own name; nothing routes on it. It reaches terminals
//! and other programs' screens, so the compiler refuses text that would be
//! invisible, run over one line or reorder what stands around it.

use crate::session_view::needs_escape;

/// The most characters a title may take. Long enough for a short sentence,
/// short enough to stand on one line of a list beside the state's name.
pub const MAX_TITLE_CHARS: usize = 60;

/// Whether a title may not hold `c`: a character the phase list would
/// escape ([`needs_escape`], which lets a newline and a tab through because
/// other text may hold them), or one that draws nothing or a blank.
///
/// Variation selectors aren't here, since emoji are written with them;
/// [`check_title`] refuses a title that has nothing else.
fn unseen(c: char) -> bool {
    match c {
        '\n' | '\t' => true,
        '\u{034F}' => true,              // combining grapheme joiner
        '\u{115F}' | '\u{1160}' => true, // Hangul jamo fillers
        '\u{206A}'..='\u{206F}' => true, // deprecated format characters
        '\u{2800}' => true,              // blank Braille pattern
        '\u{3164}' | '\u{FFA0}' => true, // Hangul fillers
        _ => needs_escape(c),
    }
}

/// Check the title of `state_name`, naming the state in the refusal: not
/// empty (whitespace and variation selectors alone show nothing), no
/// character [`unseen`] names, and at most [`MAX_TITLE_CHARS`] characters.
pub(super) fn check_title(state_name: &str, title: &str) -> Result<(), String> {
    let shows_nothing = |c: char| c.is_whitespace() || ('\u{FE00}'..='\u{FE0F}').contains(&c);
    if title.chars().all(shows_nothing) {
        return Err(empty_title(state_name));
    }
    if let Some(c) = title.chars().find(|c| unseen(*c)) {
        return Err(format!(
            "state {:?}: title holds the character U+{:04X}, {}\n  \
             remedy: write the title as one line of visible text",
            state_name,
            c as u32,
            if matches!(c, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}') {
                "a line break"
            } else {
                "which a reader can't see"
            }
        ));
    }
    let length = title.chars().count();
    if length > MAX_TITLE_CHARS {
        return Err(format!(
            "state {:?}: title is {} characters long, and the limit is {}\n  \
             remedy: shorten the title; the directive is the place for detail",
            state_name, length, MAX_TITLE_CHARS
        ));
    }
    Ok(())
}

/// The refusal of a title that is empty, shows nothing or is given no value.
pub(super) fn empty_title(state_name: &str) -> String {
    format!(
        "state {:?}: title is empty\n  \
         remedy: write a title, or remove the field",
        state_name
    )
}
