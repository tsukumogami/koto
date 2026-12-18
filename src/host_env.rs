//! Variables a hosting Claude Code session hands koto.
//!
//! Every read of a host variable goes through [`host_env`], so the
//! `/workflows` renderer and the run journal see the same value and a unit
//! test controls both through one seam.
//!
//! Integration tests link the library without `cfg(test)`, so they read the
//! real environment. `HOST_SESSION_ENV` in `tests/support/host_session.rs`
//! lists every variable read here and removes each from a test process as
//! it loads; `tests/host_session_env.rs` fails when a `host_env` read names
//! a variable that list doesn't.

/// The id of the Claude Code session driving this process, set by Claude
/// Code in every subprocess it starts.
pub(crate) const CLAUDE_SESSION_ID_ENV: &str = "CLAUDE_CODE_SESSION_ID";

/// A variable the hosting Claude Code session hands koto.
#[cfg(not(test))]
pub(crate) fn host_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// In unit tests the host's variables are never read from the process
/// environment: a test run inside a Claude Code session would otherwise
/// discover that session's real `/workflows` directory and record its id in
/// a run journal. A test that wants a host variable sets it with
/// [`set_host_env_for_test`].
#[cfg(test)]
pub(crate) fn host_env(name: &str) -> Option<String> {
    HOST_ENV.with(|m| m.borrow().get(name).cloned())
}

#[cfg(test)]
thread_local! {
    static HOST_ENV: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Set (or with `None`, clear) a host variable for this thread's unit tests.
#[cfg(test)]
pub(crate) fn set_host_env_for_test(name: &str, value: Option<&str>) {
    HOST_ENV.with(|m| {
        let mut m = m.borrow_mut();
        match value {
            Some(v) => m.insert(name.to_string(), v.to_string()),
            None => m.remove(name),
        };
    });
}

use crate::session::mode::SessionScope;

/// The scope this process runs in, read from `CLAUDE_CODE_SESSION_ID`
/// (through [`host_env`]) and `KOTO_ANCHOR`.
pub(crate) fn session_scope() -> SessionScope {
    let anchor = std::env::var(crate::session::anchor::ANCHOR_ENV).ok();
    session_scope_from(
        host_env(CLAUDE_SESSION_ID_ENV).as_deref(),
        anchor.as_deref(),
    )
}

/// [`session_scope`] from the two values. A `KOTO_ANCHOR` names the
/// runner id of the anchor family it names: `anchor-<id>` or a successor
/// `anchor-<id>-s<n>`.
pub(crate) fn session_scope_from(claude: Option<&str>, koto_anchor: Option<&str>) -> SessionScope {
    use crate::session::anchor::{family_base, valid_token, ANCHOR_PREFIX};
    let claude = claude.map(str::trim).filter(|v| valid_token(v));
    let koto_anchor = koto_anchor.map(str::trim).filter(|v| !v.is_empty());
    if claude.is_none() && koto_anchor.is_none() {
        return SessionScope::Outside;
    }
    let named = koto_anchor
        .and_then(|a| family_base(a).strip_prefix(ANCHOR_PREFIX))
        .filter(|id| valid_token(id));
    match (claude, named) {
        (Some(c), Some(a)) if c != a => SessionScope::Conflict,
        (c, a) => SessionScope::Inside {
            own: c.or(a).map(str::to_string),
        },
    }
}
