//! What a state's `title:` may hold.
//!
//! A title is the readable name a template gives a state. Readers show it
//! beside the state's own name; nothing routes on it. It reaches terminals
//! and other programs' screens, so the compiler refuses text that would run
//! over one line or reorder what stands around it, and text that by
//! Unicode's own property shows nothing.

use regex::Regex;

use crate::session_view::needs_escape;

/// The most characters a title may take. Long enough for a short sentence,
/// short enough to stand on one line of a list beside the state's name.
pub const MAX_TITLE_CHARS: usize = 60;

/// A text that shows nothing: only whitespace, characters with Unicode's
/// property Default_Ignorable_Code_Point (variation selectors are among
/// them) and the blank Braille pattern, which doesn't have the property. The
/// property's characters come with the regex crate, at Unicode 16.0.0 in the
/// version `Cargo.lock` names.
const SHOWS_NOTHING: &str = r"^[\s\p{Default_Ignorable_Code_Point}\x{2800}]*$";

/// Check the title of `state_name`, naming the state in the refusal: not
/// empty ([`SHOWS_NOTHING`]), no line break, no tab and no character the
/// phase list would escape ([`needs_escape`]), and at most
/// [`MAX_TITLE_CHARS`] characters.
///
/// A visible title may hold the other ignorable characters, since emoji and
/// several scripts are written with them. The joiners U+200C and U+200D are
/// refused all the same: the phase list would print them as an escape.
pub(super) fn check_title(state_name: &str, title: &str) -> Result<(), String> {
    let shows_nothing = Regex::new(SHOWS_NOTHING).expect("SHOWS_NOTHING is a valid regex");
    if shows_nothing.is_match(title) {
        return Err(empty_title(state_name));
    }
    let refused = |c: &char| matches!(c, '\n' | '\t') || needs_escape(*c);
    if let Some(c) = title.chars().find(refused) {
        return Err(format!(
            "state {:?}: title holds the character U+{:04X}, {}\n  \
             remedy: leave the character out, and write the title as one line",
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
