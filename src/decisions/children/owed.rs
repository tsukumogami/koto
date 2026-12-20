//! What a session still owes the session responsible for it: the copies
//! spooled but not put, the mark that says its copies were never checked,
//! and the entries of its reserved area not carried up yet
//! ([`super::carry`], filled in by [`super::orphaned`], which reads the
//! area).
//!
//! Removing a session that owes a copy loses the copy's way to the parent,
//! so every place that decides whether a session may go asks here: the
//! hierarchy judge, the terminal tick, a parent's sweep, `koto session
//! cleanup` and the bucket check through
//! [`super::orphaned::HeldCopies::owed`], and `koto session needed` through
//! [`read`] itself.
//!
//! Both facts are this host's alone, the spool keyed by session id and the
//! mark in the session's directory, so nothing here asks the bucket.

use super::carry::Pending;
use super::orphaned::HeldCopies;
use super::{spool, unchecked};
use crate::decisions::store::is_target_id;
use crate::session::hierarchy::display_text;
use crate::session::local::LocalBackend;
use crate::session::SessionBackend;

/// What one read of a session found owed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OwedRead {
    /// The session id its spool directory is named by; empty when it wasn't
    /// needed or couldn't be read.
    pub session_id: String,
    /// The ids of the records whose copies are spooled, in order.
    pub records: Vec<String>,
    /// Whether the session carries [`unchecked::MARK`].
    pub unchecked: bool,
    /// What couldn't be read to tell, one line each.
    pub unread: Vec<String>,
    /// The directory the session is anchored at, read only when it owes
    /// something.
    anchor: Option<String>,
}

impl OwedRead {
    /// The rule: whether the session owes a copy or may, its copies never
    /// having been checked.
    pub fn owes(&self) -> bool {
        !self.records.is_empty() || self.unchecked
    }
}

/// Read what `session` owes. A session that isn't in the store owes
/// nothing, and nor does any while no copy was ever spooled on this host,
/// which costs no read of its header.
pub(crate) fn read(local: &LocalBackend, session: &str) -> OwedRead {
    let mut out = OwedRead::default();
    if !local.exists(session) {
        return out;
    }
    match spooled(local, session) {
        Ok((sid, records)) => {
            out.session_id = sid;
            out.records = records;
        }
        Err(why) => out.unread.push(format!(
            "session {session}'s owed copies can't be read: {why}"
        )),
    }
    match unchecked::is_marked(local, session) {
        Ok(marked) => out.unchecked = marked,
        Err(why) => out.unread.push(why),
    }
    if out.owes() {
        out.anchor = local
            .read_header(session)
            .ok()
            .and_then(|h| h.execution_dir)
            .map(|dir| dir.to_string_lossy().into_owned());
    }
    out
}

/// `session`'s session id and the records its spool directory holds.
fn spooled(local: &LocalBackend, session: &str) -> Result<(String, Vec<String>), String> {
    if !listable(&spool::root(local))? {
        return Ok(Default::default());
    }
    let sid = local
        .read_header(session)
        .map_err(|e| format!("{e:#}"))?
        .session_id;
    // No spool is ever written under an id that can't name one.
    if !is_target_id(&sid) || !listable(&spool::dir(local, &sid))? {
        return Ok((sid, Vec::new()));
    }
    let records = spool::list(local, &sid);
    Ok((sid, records))
}

/// Whether the directory `dir` is there; `Err` when it can't be listed.
fn listable(dir: &std::path::Path) -> Result<bool, String> {
    match std::fs::read_dir(dir) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// [`read`]'s answer as what keeps the session.
pub(crate) fn held(local: &LocalBackend, session: &str) -> HeldCopies {
    let read = read(local, session);
    HeldCopies {
        owed: Owed {
            copies: read
                .records
                .iter()
                .map(|r| format!("{}/{r}", read.session_id))
                .collect(),
            unchecked: read.unchecked,
            anchor: read.anchor,
            carry: None,
        },
        unreadable: read.unread,
        ..HeldCopies::EMPTY
    }
}

/// What keeps a session for the copies it owes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Owed {
    /// The records whose copies are spooled, as `<session id>/<decision
    /// id>`.
    pub copies: Vec<String>,
    /// Whether its copies were never checked ([`unchecked`]).
    pub unchecked: bool,
    /// The directory it is anchored at, when its header records one.
    pub anchor: Option<String>,
    /// The entries of its reserved area not carried up yet to the session
    /// responsible for it ([`super::carry::pending`]).
    pub carry: Option<Pending>,
}

impl Owed {
    pub const EMPTY: Owed = Owed {
        copies: Vec::new(),
        unchecked: false,
        anchor: None,
        carry: None,
    };

    /// Whether the session is kept for them.
    pub fn keeps(&self) -> bool {
        !self.copies.is_empty() || self.unchecked || self.carry.is_some()
    }

    /// Add `other`'s: both are reads of one session.
    pub(super) fn merge(&mut self, other: Owed) {
        self.copies.extend(other.copies);
        self.copies.sort();
        self.copies.dedup();
        self.unchecked |= other.unchecked;
        self.anchor = self.anchor.take().or(other.anchor);
        self.carry = self.carry.take().or(other.carry);
    }

    /// The command that delivers them: `koto session ensure <path>`. `None`
    /// when the session has no recorded directory for it to find it by.
    pub fn command(&self) -> Option<String> {
        self.anchor
            .as_deref()
            .map(|dir| format!("koto session ensure {}", quoted(dir)))
    }

    /// What is owed, as a clause that follows the session's name.
    pub fn clause(&self) -> String {
        let mut each = Vec::new();
        if !self.copies.is_empty() {
            let ids: Vec<String> = self.copies.iter().map(|c| display_text(c)).collect();
            each.push(format!("owes its parent a copy of {}", ids.join(", ")));
        }
        if self.unchecked {
            each.push(format!(
                "may owe copies that were never checked ({})",
                unchecked::MARK
            ));
        }
        if let Some(carry) = &self.carry {
            each.push(carry.text());
        }
        each.join(" and ")
    }

    /// [`Owed::clause`] with the command that delivers them.
    pub fn text(&self) -> String {
        let way = match self.command() {
            Some(command) => format!("deliver with: {command}"),
            None => "it records no directory, so koto session ensure can't reach it".to_string(),
        };
        format!("{} ({way})", self.clause())
    }
}

/// `dir` as a shell word: bare when nothing in it needs quoting, else in
/// single quotes, with anything a terminal would act on escaped.
fn quoted(dir: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@:,=".contains(c);
    if !dir.is_empty() && dir.chars().all(plain) {
        return dir.to_string();
    }
    let dir = if dir.chars().any(char::is_control) {
        display_text(dir)
    } else {
        dir.to_string()
    };
    format!("'{}'", dir.replace('\'', "'\\''"))
}

#[cfg(test)]
pub(crate) mod tests;
