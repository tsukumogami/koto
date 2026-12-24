/// Validate a session ID against the allowlist pattern.
///
/// Valid IDs must start with a letter and contain only alphanumeric
/// characters, dots, underscores, hyphens, and tildes:
/// `^[a-zA-Z][a-zA-Z0-9._~-]*$`.
///
/// The tilde (`~`) is reserved for internal epoch-branch naming
/// (e.g., `parent~1.task-a` after a batch rewind). User-facing
/// workflow names are validated separately by
/// [`crate::discover::validate_workflow_name`], which rejects `~`.
///
/// This rejects `.` and `..` (path traversal) without a separate check
/// since those don't start with a letter.
pub fn validate_session_id(id: &str) -> anyhow::Result<()> {
    if id.is_empty() {
        anyhow::bail!("session ID must not be empty");
    }

    let mut chars = id.chars();

    let first = chars.next().unwrap();
    if !first.is_ascii_alphabetic() {
        anyhow::bail!("session ID must start with a letter, got '{}'", first);
    }

    for ch in chars {
        if !ch.is_ascii_alphanumeric() && ch != '.' && ch != '_' && ch != '-' && ch != '~' {
            anyhow::bail!(
                "session ID contains invalid character '{}'; allowed: letters, digits, '.', '_', '-', '~'",
                ch
            );
        }
    }

    Ok(())
}

/// A session name that can't be a folder's name, met where one is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableSessionName {
    pub name: String,
}

impl std::fmt::Display for UnusableSessionName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} isn't a name koto gives a session, so no file or object was looked up under it",
            shown_name(&self.name)
        )
    }
}

impl std::error::Error for UnusableSessionName {}

/// `name` for a message: on one line, quoted, with every character that
/// doesn't print escaped ([`printed_start`]) and a long one cut.
pub fn shown_name(name: &str) -> String {
    const SHOWN: usize = 120;
    let start = printed_start(name, SHOWN);
    let more = if name.chars().nth(SHOWN).is_some() {
        "..."
    } else {
        ""
    };
    format!("'{start}{more}'")
}

/// The first `most` characters of `text` for a message. One that doesn't
/// print, such as a line end or a mark that turns the text's direction, is
/// escaped: the text can come from a log or a bucket.
#[doc(hidden)]
pub fn printed_start(text: &str, most: usize) -> String {
    let mut shown = String::new();
    for c in text.chars().take(most) {
        match c {
            '\'' | '"' | '\\' => shown.push(c),
            c => shown.extend(c.escape_debug()),
        }
    }
    shown
}

/// Refuse `name` unless it is one koto gives a session
/// ([`validate_session_id`]).
///
/// A name can come from a log or a listing another machine wrote, so every
/// function that can fail asks this before it uses one. A function that
/// can't builds its path with [`session_folder`].
pub fn check_session_name(name: &str) -> Result<(), UnusableSessionName> {
    validate_session_id(name).map_err(|_| UnusableSessionName {
        name: name.to_string(),
    })
}

/// What stands for a name that isn't a session's in a path or an object
/// name. It holds a NUL, which no file system takes in a name, so a file
/// call on such a path fails and reaches nothing.
#[doc(hidden)]
pub const NO_SESSION: &str = "not-a-session\0";

/// `name` as one part of a path or of an object name: itself when it is a
/// session's name, else [`NO_SESSION`].
///
/// The builders of paths and object names go through this, so a caller that
/// passes on a recorded name unchecked gets a path that leads nowhere
/// instead of one outside the store.
#[doc(hidden)]
pub fn session_part(name: &str) -> &str {
    match validate_session_id(name) {
        Ok(()) => name,
        Err(_) => NO_SESSION,
    }
}

/// The folder of the session `name` in the sessions directory `base`. For a
/// name that isn't a session's, a path in `base` that no file call accepts.
#[doc(hidden)]
pub fn session_folder(base: &std::path::Path, name: &str) -> std::path::PathBuf {
    base.join(session_part(name))
}

/// Longest context key the grammar accepts, in bytes.
pub const MAX_CONTEXT_KEY_LEN: usize = 255;

/// Validate a context key against the hierarchical key format.
///
/// Valid keys use `/` as a namespace separator with these rules:
/// - Allowed characters: `[a-zA-Z0-9._-/]`
/// - Must not start or end with `/`
/// - No consecutive slashes (`//`)
/// - No `.` or `..` path components
/// - Each component must match `^[a-zA-Z0-9][a-zA-Z0-9._-]*$`
/// - Maximum total length: [`MAX_CONTEXT_KEY_LEN`] bytes
/// - Empty string rejected
pub fn validate_context_key(key: &str) -> anyhow::Result<()> {
    if key.is_empty() {
        anyhow::bail!("context key must not be empty");
    }

    if key.len() > MAX_CONTEXT_KEY_LEN {
        anyhow::bail!(
            "context key exceeds maximum length of {} bytes (got {})",
            MAX_CONTEXT_KEY_LEN,
            key.len()
        );
    }

    if key.starts_with('/') {
        anyhow::bail!("context key must not start with '/'");
    }

    if key.ends_with('/') {
        anyhow::bail!("context key must not end with '/'");
    }

    if key.contains("//") {
        anyhow::bail!("context key must not contain consecutive slashes");
    }

    for component in key.split('/') {
        if component == "." || component == ".." {
            anyhow::bail!("context key must not contain '.' or '..' path components");
        }

        if component.is_empty() {
            // Shouldn't happen given the checks above, but be defensive.
            anyhow::bail!("context key contains empty component");
        }

        let first = component.chars().next().unwrap();
        if !first.is_ascii_alphanumeric() {
            anyhow::bail!(
                "each component must start with a letter or digit, got '{}' in component '{}'",
                first,
                component
            );
        }

        for ch in component.chars().skip(1) {
            if !ch.is_ascii_alphanumeric() && ch != '.' && ch != '_' && ch != '-' {
                anyhow::bail!(
                    "context key contains invalid character '{}' in component '{}'; \
                     allowed: letters, digits, '.', '_', '-'",
                    ch,
                    component
                );
            }
        }
    }

    Ok(())
}

/// The reason a context key is unusable, or `None` when it is usable.
///
/// Two callers ask this question about the same key and used to answer it in
/// different words -- a context gate before it hands the key to the store, and
/// `koto context exists` before it does the same. One wording is the whole point
/// of this function: the two surfaces print the same string for the same key, so
/// an operator learns what is wrong rather than which surface they are on, and a
/// third caller gets the answer by calling rather than by paraphrasing.
///
/// The message is therefore surface-neutral. It says nothing about gates,
/// because it is not always about a gate; [`validate_context_key`]'s own error
/// already names the offending character and the component it sits in, so the
/// reason carries that verbatim and adds only the part the caller cannot know:
/// that the two character sets do not line up, and that a `{{KEY}}` reference is
/// the usual way a key ends up holding something a key may not hold.
///
/// The asymmetry it describes is deliberate on both sides. A variable value is
/// content -- it reaches a directive, a command argument, a pattern -- and it
/// admits a space, a `:`, an `@` and a `+` so it can hold a title, a filter
/// expression or a path. A context key is an address: it becomes a path component on disk,
/// a key in the store's manifest, and an argument in the `koto context add` and
/// `koto context get` commands templates run. Widening the key grammar to close
/// the gap would legalize keys that word-split at that third use, so the two
/// stay apart and this function is how the boundary gets reported. The design
/// doc filed under Issue #227 records the reasoning and the alternatives.
pub fn unusable_context_key_reason(key: &str) -> Option<String> {
    let err = validate_context_key(key).err()?;
    Some(format!(
        "context key {:?} is not usable: {}\n  \
         remedy: a variable value may hold a space, ':', '@' or '+'; a context \
         key may not. Where the key comes from a {{{{KEY}}}} reference, check what \
         that reference resolved to -- an unset optional variable leaves nothing \
         behind",
        key, err
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_in_a_message_is_one_short_quoted_line() {
        assert_eq!(shown_name("a\n\u{1b}[2Jb"), "'a\\n\\u{1b}[2Jb'");
        assert_eq!(shown_name("a\u{202e}b"), "'a\\u{202e}b'");
        let long = shown_name(&"x".repeat(500));
        assert!(long.len() < 130 && long.ends_with("...'"), "{long}");
    }

    #[test]
    fn accepts_simple_name() {
        assert!(validate_session_id("myworkflow").is_ok());
    }

    #[test]
    fn accepts_name_with_hyphens() {
        assert!(validate_session_id("my-workflow").is_ok());
    }

    #[test]
    fn accepts_name_with_dots() {
        assert!(validate_session_id("my.workflow").is_ok());
    }

    #[test]
    fn accepts_name_with_underscores() {
        assert!(validate_session_id("my_workflow").is_ok());
    }

    #[test]
    fn accepts_mixed_case_and_digits() {
        assert!(validate_session_id("MyWorkflow2").is_ok());
    }

    #[test]
    fn accepts_single_letter() {
        assert!(validate_session_id("a").is_ok());
    }

    #[test]
    fn rejects_empty() {
        assert!(validate_session_id("").is_err());
    }

    #[test]
    fn rejects_starting_with_digit() {
        assert!(validate_session_id("1abc").is_err());
    }

    #[test]
    fn rejects_starting_with_dot() {
        assert!(validate_session_id(".hidden").is_err());
    }

    #[test]
    fn rejects_starting_with_hyphen() {
        assert!(validate_session_id("-flag").is_err());
    }

    #[test]
    fn rejects_starting_with_underscore() {
        assert!(validate_session_id("_private").is_err());
    }

    #[test]
    fn rejects_dot_dot() {
        assert!(validate_session_id("..").is_err());
    }

    #[test]
    fn rejects_single_dot() {
        assert!(validate_session_id(".").is_err());
    }

    #[test]
    fn rejects_slash() {
        assert!(validate_session_id("a/b").is_err());
    }

    #[test]
    fn rejects_space() {
        assert!(validate_session_id("a b").is_err());
    }

    #[test]
    fn rejects_null_byte() {
        assert!(validate_session_id("a\0b").is_err());
    }

    #[test]
    fn accepts_tilde_for_epoch_branches() {
        assert!(validate_session_id("parent~1.task-a").is_ok());
    }

    // -- context key validation --

    #[test]
    fn ctx_key_accepts_flat_key() {
        assert!(validate_context_key("scope.md").is_ok());
    }

    #[test]
    fn ctx_key_accepts_hierarchical_key() {
        assert!(validate_context_key("research/r1/lead-cli-ux.md").is_ok());
    }

    #[test]
    fn ctx_key_accepts_alphanumeric_start() {
        assert!(validate_context_key("1file.txt").is_ok());
        assert!(validate_context_key("a").is_ok());
    }

    #[test]
    fn ctx_key_accepts_dots_hyphens_underscores() {
        assert!(validate_context_key("my_file.v2-final.md").is_ok());
    }

    #[test]
    fn ctx_key_rejects_empty() {
        assert!(validate_context_key("").is_err());
    }

    #[test]
    fn ctx_key_rejects_leading_slash() {
        assert!(validate_context_key("/scope.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_trailing_slash() {
        assert!(validate_context_key("scope.md/").is_err());
    }

    #[test]
    fn ctx_key_rejects_consecutive_slashes() {
        assert!(validate_context_key("research//r1.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_dot_component() {
        assert!(validate_context_key("research/./r1.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_dotdot_component() {
        assert!(validate_context_key("research/../secret.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_dotdot_standalone() {
        assert!(validate_context_key("..").is_err());
    }

    #[test]
    fn ctx_key_rejects_dot_standalone() {
        assert!(validate_context_key(".").is_err());
    }

    #[test]
    fn ctx_key_rejects_component_starting_with_dot() {
        assert!(validate_context_key(".hidden/file.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_component_starting_with_hyphen() {
        assert!(validate_context_key("-flag/file.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_space() {
        assert!(validate_context_key("my file.md").is_err());
    }

    #[test]
    fn ctx_key_rejects_over_255_chars() {
        let long_key = "a".repeat(256);
        assert!(validate_context_key(&long_key).is_err());
    }

    #[test]
    fn ctx_key_accepts_exactly_255_chars() {
        let key = "a".repeat(255);
        assert!(validate_context_key(&key).is_ok());
    }

    #[test]
    fn ctx_key_rejects_special_characters() {
        assert!(validate_context_key("file@name.md").is_err());
        assert!(validate_context_key("file name.md").is_err());
        assert!(validate_context_key("file\tname.md").is_err());
    }

    // -- unusable_context_key_reason --
    //
    // The four characters below are the whole of the gap between what a
    // variable value may hold and what a context key may hold, so each gets its
    // own case: a reason that stopped naming one of them would leave an operator
    // with the same silence the function exists to end.

    /// The part of a reason before its remedy. The remedy lists every
    /// character a value may hold and a key may not, so a check that the
    /// reason names one must not look there.
    fn before_remedy(reason: &str) -> &str {
        reason.split("remedy:").next().unwrap_or_default()
    }

    #[test]
    fn reason_is_none_for_a_usable_key() {
        assert_eq!(unusable_context_key_reason("research/r1/lead.md"), None);
    }

    #[test]
    fn reason_names_a_space_and_the_component_it_sits_in() {
        let reason = unusable_context_key_reason("Weekly Planning-note")
            .expect("a space is not a legal context key character");
        assert!(
            before_remedy(&reason).contains("' '"),
            "the reason should quote the offending character; got {reason}"
        );
        assert!(
            reason.contains("Weekly Planning-note"),
            "the reason should name the component; got {reason}"
        );
    }

    #[test]
    fn reason_names_a_colon() {
        let reason = unusable_context_key_reason("newer_than:90d-note")
            .expect("a colon is not a legal context key character");
        assert!(
            before_remedy(&reason).contains("':'"),
            "the reason should quote the colon; got {reason}"
        );
    }

    #[test]
    fn reason_names_an_at_sign() {
        let reason = unusable_context_key_reason("user@example.com-note")
            .expect("an at-sign is not a legal context key character");
        assert!(
            before_remedy(&reason).contains("'@'"),
            "the reason should quote the at-sign; got {reason}"
        );
    }

    #[test]
    fn reason_names_a_plus() {
        let reason = unusable_context_key_reason("workspace+instance-note")
            .expect("a plus is not a legal context key character");
        assert!(
            before_remedy(&reason).contains("'+'"),
            "the reason should quote the plus; got {reason}"
        );
    }

    /// A key one character away from a working one: a component must start with
    /// an alphanumeric, so `{{PREFIX}}-note` with nothing in `PREFIX` leaves
    /// `-note` while `{{PREFIX}}note` leaves `note` and works.
    #[test]
    fn reason_names_a_leading_hyphen() {
        let reason =
            unusable_context_key_reason("-note").expect("a component may not start with a hyphen");
        assert!(
            reason.contains("letter"),
            "the reason should say a component starts with a letter or digit; got {reason}"
        );
    }

    #[test]
    fn reason_says_a_key_that_resolved_to_nothing_is_empty() {
        let reason = unusable_context_key_reason("").expect("an empty key is not usable");
        assert!(
            reason.contains("empty"),
            "the reason should say the key is empty; got {reason}"
        );
    }

    /// Every reason ends with the same remedy, because the caller that prints it
    /// has no idea whether a reference produced the key and cannot add one.
    #[test]
    fn every_reason_carries_the_remedy() {
        for key in ["Weekly Planning-note", "a:b", "a@b", "a+b", "-note", ""] {
            let reason = unusable_context_key_reason(key)
                .unwrap_or_else(|| panic!("{key:?} should be unusable"));
            assert!(
                reason.contains("remedy:"),
                "the reason for {key:?} should say what to change; got {reason}"
            );
            assert!(
                reason.contains("a context key may not"),
                "the reason for {key:?} should name the two grammars; got {reason}"
            );
        }
    }
}
