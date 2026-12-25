//! The decision record's types and pure helpers, as koto stores them.
//!
//! koto re-exports each item at the path it had before the move, so
//! `koto::decisions::body::DecisionBody` and this module's `DecisionBody`
//! are one type. Nothing here touches the filesystem: the store's file
//! reads and writes stay in koto, and the reader's own listing lives in
//! `session_questions`.
//!
//! - [`body`]: the decision body, its kinds, outcomes and subjects, and its
//!   size caps.
//! - [`decider`]: the decider, its source labels and the authority.
//! - [`chain`]: the chain snapshot and the steps of a standing path.
//! - [`prompt`]: the question prompt a person's answer cites, and the seal
//!   over a note line.
//! - [`entry`]: the areas, a listing of them and the integrity checks a
//!   read applies to it.
//! - [`marker`]: the supersede marker.
//! - [`index`]: the index's maps, the lookups over them and R19's race.
//! - [`questions`]: the question rules, over an index and a host.

pub mod body;
pub mod chain;
pub mod claims;
pub mod decider;
pub mod entry;
pub mod index;
pub mod marker;
pub mod prompt;
pub mod questions;

/// The area holding every decision not aimed at another session's decision.
pub const DECISIONS_AREA: &str = "koto/decisions";

/// The area holding decisions aimed at another session's decision, one
/// directory per target session id.
pub const AIMED_AREA: &str = "koto/aimed";

/// The area holding entries another session recorded aimed at an id this
/// session absorbed, copied in by `koto session replace`, one directory per
/// recorder's session id: `koto/copies/<recorder id>/<record id>`. Kept
/// apart from `koto/aimed/` so a copied record's id never collides with an
/// id of the session's own.
pub const COPIES_AREA: &str = "koto/copies";

/// Reserved for a later bulk format; guarded and held empty, but for
/// [`REPLACED_MARKER`].
pub const PACKS_AREA: &str = "koto/packs";

/// The marker `koto session replace` writes in the session it replaced,
/// create-only, after the seal. Decision verbs meet it through the listing
/// they already make and refuse; readers say the session was replaced
/// instead of reading its areas as damaged.
pub const REPLACED_MARKER: &str = "koto/packs/replaced";

/// How every replaced session's problem starts. A reader tells a replaced
/// session's areas from damaged ones by it, so every detail koto writes for
/// one, [`REPLACED_PROBLEM`] and the one naming the successor alike, begins
/// with it.
pub const REPLACED_DETAIL_PREFIX: &str = "the session was replaced";

/// The listing problem a session holding [`REPLACED_MARKER`] reads with.
/// koto names the successor after it, from the session's seal.
pub const REPLACED_PROBLEM: &str =
    "the session was replaced, so its decisions are read in its successor";

/// How many digits a decision id has.
pub const ID_WIDTH: usize = 12;

/// The format version every body and every new output carries.
pub const FORMAT_VERSION: u32 = 1;

/// The most entries one area (or one aimed target directory) may hold. A
/// reader treats a larger area as unreadable and a writer refuses to grow
/// one past it, so a runaway session can't make itself unreadable to the
/// sessions below it.
pub const MAX_AREA_ENTRIES: usize = 100_000;

/// Whether `key` lies in one of the three decision areas or the question
/// content area, or names an area root itself. The first component is compared case-insensitively, as
/// [`crate::session::links::is_reserved_key`] does, so `KOTO/decisions/...`
/// can't reach the same directory on a case-insensitive filesystem; the
/// area component is compared the same way.
pub fn is_decision_area_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto")
        && ["decisions", "aimed", "copies", "packs", "packets"]
            .iter()
            .any(|area| second.eq_ignore_ascii_case(area))
}

/// Whether `key` is one no writer may change or remove through a context
/// store, koto's own included: a key in a decision area
/// ([`is_decision_area_key`]), the children area
/// ([`is_children_area_key`]), the child-links area
/// ([`is_child_links_key`]), the adopted-history area
/// ([`is_adopted_area_key`]), a successor's start-copy completion marker
/// ([`is_start_complete_key`]) or owed signal ([`is_start_owed_key`]), a
/// fenced session's owed record ([`is_start_record_key`]), or the
/// supersede marker ([`marker::is_marker_key`]), each compared
/// case-insensitively.
pub fn is_write_once_key(key: &str) -> bool {
    is_decision_area_key(key)
        || is_children_area_key(key)
        || is_child_links_key(key)
        || is_adopted_area_key(key)
        || is_start_complete_key(key)
        || is_start_owed_key(key)
        || is_start_record_key(key)
        || marker::is_marker_key(key)
}

/// Whether `key` is a fenced session's start-copy owed record,
/// `koto/start-copy-owed`, or lies under it, compared case-insensitively.
/// `koto init --supersede` writes the record in the predecessor before its
/// supersede marker, naming the successor that owes itself the
/// predecessor's decision copies, and the predecessor is kept on its word
/// until the successor's completion marker lands, so no writer may change
/// or remove it. A key under it is covered too, so nothing can put a
/// directory where the record goes.
pub fn is_start_record_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("start-copy-owed")
}

/// Whether `key` lies in the area a successor's start-copy owed signals
/// land in, `koto/children-start-owed/`, compared case-insensitively. A
/// signal says the successor's start-copy of the predecessor it names was
/// owed; the completion marker for the same predecessor supersedes it. A
/// later successor waits on its word, so no writer may change or remove
/// one.
pub fn is_start_owed_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("children-start-owed")
}

/// Whether `key` lies in the area a successor's start-copy completion
/// markers land in, `koto/children-start-complete/`, compared
/// case-insensitively. A marker says every entry of the predecessor's area
/// is in the successor, and the predecessor is released on its word, so no
/// writer may change or remove one.
pub fn is_start_complete_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("children-start-complete")
}

/// Whether `key` lies in the area an inherit freezes the original's history
/// in, `koto/adopted/`, compared case-insensitively.
pub fn is_adopted_area_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("adopted")
}

/// Whether `key` lies in the reserved area a child's decision copies land
/// in, `koto/children/`, compared case-insensitively.
pub fn is_children_area_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("children")
}

/// Whether `key` lies in the reserved area a child's delivery links land
/// in, `koto/child-links/`, compared case-insensitively. A link is written
/// once for one child session and never changed, so a pull may not replace
/// one either.
pub fn is_child_links_key(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    first.eq_ignore_ascii_case("koto") && second.eq_ignore_ascii_case("child-links")
}

/// Whether `id` is a decision id: exactly [`ID_WIDTH`] ASCII digits.
pub fn is_decision_id(id: &str) -> bool {
    id.len() == ID_WIDTH && id.bytes().all(|b| b.is_ascii_digit())
}

/// Maximum allowed workflow name length.
const MAX_NAME_LENGTH: usize = 255;

/// Validate a workflow name against a strict pattern.
///
/// Security: workflow names are interpolated into state file paths
/// (`koto-<name>.state.jsonl`). An unvalidated name could write files
/// outside the intended directory via path traversal (e.g., `../../etc/passwd`).
/// This function rejects any name that doesn't match the safe pattern.
///
/// Rules:
/// - Must start with an alphanumeric character
/// - May contain alphanumeric characters, hyphens, dots, and underscores
/// - Must not be empty or exceed 255 characters
/// - Must not contain path separators, null bytes, or leading dots
pub fn validate_workflow_name(name: &str) -> Result<(), String> {
    let Some(problem) = name_problem(name) else {
        return Ok(());
    };
    Err(match problem {
        NameProblem::Empty => "workflow name must not be empty".to_string(),
        NameProblem::TooLong => format!(
            "workflow name must not exceed {} characters",
            MAX_NAME_LENGTH
        ),
        NameProblem::NullByte => "workflow name must not contain null bytes".to_string(),
        NameProblem::Tilde => format!(
            "workflow name '{}' contains '~', which is reserved for internal epoch branching",
            name_start(name)
        ),
        NameProblem::InvalidChars => format!(
            "workflow name '{}' contains invalid characters; allowed pattern: \
             starts with [a-zA-Z0-9], followed by [a-zA-Z0-9._-]",
            name_start(name)
        ),
    })
}

/// The first 50 characters of `name`, so a long one doesn't fill the
/// message that refuses it.
fn name_start(name: &str) -> String {
    crate::session::validate::printed_start(name, 50)
}

/// Whether `name` passes [`validate_workflow_name`], without building its
/// message: for a reader that only skips names that fail.
pub fn valid_workflow_name(name: &str) -> bool {
    name_problem(name).is_none()
}

/// The first rule of [`validate_workflow_name`] that `name` breaks.
enum NameProblem {
    Empty,
    TooLong,
    NullByte,
    Tilde,
    InvalidChars,
}

fn name_problem(name: &str) -> Option<NameProblem> {
    if name.is_empty() {
        return Some(NameProblem::Empty);
    }

    if name.len() > MAX_NAME_LENGTH {
        return Some(NameProblem::TooLong);
    }

    // Check for null bytes (not caught by the regex)
    if name.bytes().any(|b| b == 0) {
        return Some(NameProblem::NullByte);
    }

    // Tilde is reserved for epoch-branch naming (e.g., `parent~1.task-a`
    // after a batch rewind). Reject it with a specific error before the
    // general character check so the message is clear.
    if name.contains('~') {
        return Some(NameProblem::Tilde);
    }

    // Validate against strict pattern: starts with alphanumeric, then
    // alphanumeric, hyphens, dots, or underscores.
    let valid = name.chars().enumerate().all(|(i, c)| {
        if i == 0 {
            c.is_ascii_alphanumeric()
        } else {
            c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_'
        }
    });

    if !valid {
        return Some(NameProblem::InvalidChars);
    }

    None
}

#[cfg(test)]
mod write_once_tests {
    use super::*;

    #[test]
    fn is_write_once_key_covers_children_area() {
        assert!(is_write_once_key("koto/children/x/y/z/000000000001"));
        assert!(is_write_once_key("KOTO/Children/x/y/z/000000000001"));
        assert!(is_write_once_key("koto/decisions/000000000001"));
        assert!(!is_write_once_key("koto/links/held-by/a"));
        assert!(!is_write_once_key("koto/childrenx/a"));
        assert!(!is_write_once_key("notes/koto/children/a"));
    }

    #[test]
    fn is_write_once_key_covers_start_complete_markers() {
        assert!(is_start_complete_key("koto/children-start-complete/s-1"));
        assert!(is_write_once_key("koto/children-start-complete/s-1"));
        assert!(is_write_once_key("KOTO/Children-Start-Complete/s-1"));
        assert!(!is_write_once_key("koto/children-start-completex/a"));
        assert!(!is_write_once_key("notes/koto/children-start-complete/a"));
    }

    #[test]
    fn is_write_once_key_covers_start_owed_signals() {
        assert!(is_start_owed_key("koto/children-start-owed/s-1"));
        assert!(is_write_once_key("koto/children-start-owed/s-1"));
        assert!(is_write_once_key("KOTO/Children-Start-Owed/s-1"));
        assert!(!is_write_once_key("koto/children-start-owedx/a"));
        assert!(!is_write_once_key("notes/koto/children-start-owed/a"));
    }

    #[test]
    fn is_write_once_key_covers_the_owed_record() {
        assert!(is_start_record_key("koto/start-copy-owed"));
        assert!(is_write_once_key("koto/start-copy-owed"));
        assert!(is_write_once_key("KOTO/Start-Copy-Owed"));
        assert!(is_write_once_key("koto/start-copy-owed/x"));
        assert!(!is_write_once_key("koto/start-copy-owedx"));
        assert!(!is_write_once_key("notes/koto/start-copy-owed"));
    }

    #[test]
    fn is_write_once_key_covers_child_links_area() {
        assert!(is_child_links_key("koto/child-links/p/cp/s-1"));
        assert!(is_write_once_key("koto/child-links/p/cp/s-1"));
        assert!(is_write_once_key("KOTO/Child-Links/p/cp/s-1"));
        assert!(!is_write_once_key("koto/child-linksx/a"));
        assert!(!is_write_once_key("notes/koto/child-links/a"));
    }

    #[test]
    fn is_write_once_key_covers_adopted_area() {
        assert!(is_adopted_area_key(
            "koto/adopted/000000000003/history.json"
        ));
        assert!(is_adopted_area_key(
            "KOTO/Adopted/000000000003/history.json"
        ));
        assert!(is_write_once_key("koto/adopted/000000000003/history.json"));
        assert!(is_write_once_key("Koto/ADOPTED/x"));
        assert!(!is_write_once_key("koto/adoptedx/a"));
        assert!(!is_write_once_key("notes/koto/adopted/a"));
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    /// A refused name can hold a wide character anywhere, across the 50th
    /// byte included. The message still names its start.
    fn refused_at_byte_50(rest: &str, says: &str) {
        let start = "a".repeat(49);
        let message = validate_workflow_name(&format!("{start}\u{e9}{rest}")).unwrap_err();
        assert!(message.contains(says), "{message}");
        assert!(message.contains(&format!("'{start}\u{e9}'")), "{message}");
    }

    #[test]
    fn a_long_name_with_a_tilde_and_a_wide_character_gets_its_message() {
        refused_at_byte_50("~1", "reserved for internal epoch");
    }

    #[test]
    fn a_long_name_with_a_wide_character_gets_its_message() {
        refused_at_byte_50(" b", "invalid characters");
    }

    #[test]
    fn a_refused_name_is_shown_with_its_control_characters_escaped() {
        for name in ["a\u{1b}[2Jb", "a\nb~1", "a\u{202e}b"] {
            let message = validate_workflow_name(name).unwrap_err();
            assert!(
                !message.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{message:?}"
            );
            assert!(message.contains("'a\\"), "{message}");
        }
    }

    #[test]
    fn a_long_refused_name_is_cut_at_50_characters() {
        let long = format!("{}!", "b".repeat(60));
        let message = validate_workflow_name(&long).unwrap_err();
        assert!(
            message.contains(&format!("'{}'", "b".repeat(50))),
            "{message}"
        );
    }
}
