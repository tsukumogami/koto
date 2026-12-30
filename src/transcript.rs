//! Finding and reading a Claude Code session's transcript: the one file
//! `<account home>/.claude/projects/<project>/<harness session id>.jsonl`.
//!
//! Two readers share these helpers: the question-prompt and typed-turn
//! checks behind a person's answer (`crate::decisions::prompt` and
//! `crate::decisions::typed`), and the person-turn check behind a person's
//! mode set from inside their own session (`crate::session::person_turn`).
//! Each reader keeps its own refusals; nothing here names a check.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The prompt sources a captured record shows on text a person entered:
/// typed, typed while a turn ran, and an accepted suggestion.
pub(crate) const TYPED_PROMPT_SOURCES: [&str; 3] = ["typed", "queued", "suggestion_accepted"];

/// The prompt source of a message the program hosting the session handed in.
pub(crate) const HOSTED_PROMPT_SOURCE: &str = "sdk";

/// Whether `entry`'s prompt source shows a program hosting the session:
/// `None` when it has none, or one koto doesn't know.
pub(crate) fn source_hosted(entry: &Value) -> Option<bool> {
    match entry.get("promptSource")?.as_str()? {
        HOSTED_PROMPT_SOURCE => Some(true),
        s if TYPED_PROMPT_SOURCES.contains(&s) => Some(false),
        _ => None,
    }
}

/// Open `path` for reading without following a final symlink, and only
/// when it is a regular file.
pub(crate) fn open_plain(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().is_ok_and(|m| m.is_file()).then_some(file)
}

/// The effective user's home directory from the account database, never
/// from `$HOME`. `None` when there is no entry or it names no absolute
/// directory.
///
/// A debug build reads `KOTO_TEST_ACCOUNT_HOME` first. It exists so the
/// test suites (koto's and shirabe's) put the harness records they make in a
/// temporary directory instead of the real `~/.claude/projects`, which other
/// tools read. It counts only when it names an existing absolute directory,
/// and is ignored otherwise; nothing falls back to `$HOME`. Release builds
/// compile it out, so an installed koto trusts only the account database.
/// No other code reads the variable.
pub fn account_home() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("KOTO_TEST_ACCOUNT_HOME").map(PathBuf::from) {
        if dir.is_absolute() && std::fs::metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return Some(dir);
        }
    }
    account_database_home()
}

#[cfg(unix)]
fn account_database_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: geteuid has no preconditions and can't fail.
    let uid = unsafe { libc::geteuid() };
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: getpwuid_r writes only `pwd`, `result` and `buf`, which
        // is live for the length passed; every pointer read from `pwd`
        // afterwards points into `buf`.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: pw_dir is a NUL-terminated string inside `buf`.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let path = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
        return path.is_absolute().then_some(path);
    }
}

/// Without an account database there is no home koto trusts.
#[cfg(not(unix))]
fn account_database_home() -> Option<PathBuf> {
    None
}

/// Where Claude Code keeps each project's session records:
/// `<account home>/.claude/projects`.
pub fn projects_root() -> Option<PathBuf> {
    Some(account_home()?.join(".claude").join("projects"))
}

/// The one record `<root>/<project>/<harness>.jsonl`: a regular file, not
/// a symlink, in a project directory that isn't one either, whose real
/// path lies under `root`'s. `None` when there is none, more than one, or
/// the root can't be read.
pub(crate) fn find_record(root: &Path, harness: &str) -> Option<PathBuf> {
    let real_root = std::fs::canonicalize(root).ok()?;
    let name = format!("{harness}.jsonl");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&real_root).ok()?.flatten() {
        let dir = entry.path();
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let candidate = dir.join(&name);
        if std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file()) {
            found.push(candidate);
        }
    }
    if found.len() != 1 {
        return None;
    }
    let record = std::fs::canonicalize(found.remove(0)).ok()?;
    record.starts_with(&real_root).then_some(record)
}

/// Why [`BoundedLines::next_into`] read no line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineError {
    /// The underlying read failed.
    Io,
    /// A line ran past the bound without ending.
    TooLong,
}

/// A reader of newline-terminated lines that never holds more than
/// `max_line` bytes of a line plus one.
pub(crate) struct BoundedLines<R> {
    reader: BufReader<R>,
    max_line: usize,
}

impl<R: Read> BoundedLines<R> {
    pub(crate) fn new(inner: R, max_line: usize) -> Self {
        Self {
            reader: BufReader::new(inner),
            max_line,
        }
    }

    /// Read the next line into `line`, cleared first, newline included when
    /// there is one, and return how many bytes it took: 0 at the end. A
    /// line longer than `max_line` bytes before its newline is
    /// [`LineError::TooLong`]; a last line with no newline within the bound
    /// is returned as it is, so the caller can tell it from a complete one.
    pub(crate) fn next_into(&mut self, line: &mut Vec<u8>) -> Result<usize, LineError> {
        line.clear();
        let n = (&mut self.reader)
            .take(self.max_line as u64 + 1)
            .read_until(b'\n', line)
            .map_err(|_| LineError::Io)?;
        if line.len() > self.max_line && line.last() != Some(&b'\n') {
            return Err(LineError::TooLong);
        }
        Ok(n)
    }
}
