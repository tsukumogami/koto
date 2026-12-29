//! What a state's `title:` may hold.
//!
//! A title is the readable name a template gives a state. Readers show it
//! beside the state's own name; nothing routes on it. It reaches terminals
//! and other programs' screens, so the compiler refuses text that would be
//! invisible, run over one line or reorder what stands around it.

use crate::decisions::body::hidden_char;

/// The most characters a title may take. Long enough for a short sentence,
/// short enough to stand on one line of a list beside the state's name.
pub const MAX_TITLE_CHARS: usize = 60;

/// Check the title of `state_name`, naming the state in the refusal: not
/// empty or all whitespace, no character a reader can't see
/// ([`hidden_char`], the line and paragraph separators and the tag
/// characters), and at most [`MAX_TITLE_CHARS`] characters.
pub(super) fn check_title(state_name: &str, title: &str) -> Result<(), String> {
    if title.trim().is_empty() {
        return Err(empty_title(state_name));
    }
    let unseen = |c: &char| {
        hidden_char(*c)
            || matches!(c, '\u{2028}' | '\u{2029}')
            || ('\u{E0000}'..='\u{E007F}').contains(c)
    };
    if let Some(c) = title.chars().find(unseen) {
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

/// The refusal of a title that is empty, all whitespace or given no value.
pub(super) fn empty_title(state_name: &str) -> String {
    format!(
        "state {:?}: title is empty\n  \
         remedy: write a title, or remove the field",
        state_name
    )
}
