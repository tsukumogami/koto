//! Find the sessions the old-layout migration had to set aside.
//!
//! The migration flattens `base/<repo-id>/<name>/` into `base/<name>/`. A name
//! reused across repositories therefore has several sources and one
//! destination, and only the first source can have it. The rest are moved to
//! `base/.migration-conflicts/<repo-id>/<name>/`, where nothing is lost but
//! nothing is reachable either: `list()` does not report them and `koto next`
//! cannot name them.
//!
//! `koto session recover` reports them through [`scan`], each with the name
//! it would answer to in the flat namespace, `r<repo-id>-<name>`
//! ([`recovered_id`]): a prefix rather than a suffix, because a session's
//! parent is the dotted prefix of its own id, and prefixing keeps
//! `deploy.stage-2` a child of its own `deploy`. The leading `r` is there
//! because a session id must start with a letter and a repo-id may start with
//! a digit. Nothing here moves, writes or deletes anything.

use std::fs;
use std::path::{Path, PathBuf};

use crate::session::local::MIGRATION_CONFLICT_DIR;
use crate::session::state_file_name;
use crate::session::validate::validate_session_id;

/// One directory sitting in the migration quarantine.
#[derive(Debug, Clone)]
pub struct Quarantined {
    /// The repo-id whose old-layout directory this session came out of.
    pub repo_id: String,

    /// Where the directory is right now.
    pub path: PathBuf,

    /// The session id the directory's state file is named for, or `None`
    /// when the directory holds no state file and so is not a session.
    ///
    /// Read from the state file rather than from the directory name because
    /// the two can differ: a directory quarantined a second time lands at
    /// `<name>.1` while its state file keeps the original `<name>`.
    pub session_id: Option<String>,
}

impl Quarantined {
    /// The id this session would be restored under, before checking whether
    /// anything already holds that name.
    ///
    /// `None` when the directory is not a session, or when the name it would
    /// produce is not a legal session id.
    pub fn proposed_id(&self) -> Option<String> {
        let session_id = self.session_id.as_deref()?;
        let candidate = recovered_id(&self.repo_id, session_id);
        validate_session_id(&candidate).ok()?;
        Some(candidate)
    }
}

/// The flat-namespace id a quarantined session is restored under.
///
/// See the module docs for why the repo-id leads.
pub fn recovered_id(repo_id: &str, session_id: &str) -> String {
    format!("r{repo_id}-{session_id}")
}

/// The quarantine container under `base`.
pub fn quarantine_root(base: &Path) -> PathBuf {
    base.join(MIGRATION_CONFLICT_DIR)
}

/// Every directory currently in the quarantine, sorted by repo-id and then
/// by directory name so two runs report the same order.
///
/// Returns an empty vector when there is no quarantine, which is the normal
/// case for an install that never hit a collision.
pub fn scan(base: &Path) -> Vec<Quarantined> {
    let root = quarantine_root(base);
    let Ok(repos) = fs::read_dir(&root) else {
        return Vec::new();
    };

    let mut found = Vec::new();
    for repo in repos.flatten() {
        if !repo.path().is_dir() {
            continue;
        }
        let Ok(repo_id) = repo.file_name().into_string() else {
            continue;
        };
        let Ok(sessions) = fs::read_dir(repo.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            let path = session.path();
            if !path.is_dir() {
                continue;
            }
            found.push(Quarantined {
                repo_id: repo_id.clone(),
                session_id: session_id_of(&path),
                path,
            });
        }
    }

    found.sort_by(|a, b| (&a.repo_id, &a.path).cmp(&(&b.repo_id, &b.path)));
    found
}

/// The session id a directory's state file is named for.
///
/// Prefers the state file that matches the directory's own name, and falls
/// back to a lone `koto-*.state.jsonl` when the two have drifted apart.
/// Returns `None` for a directory holding no state file, or holding several
/// with no way to tell which one names it.
fn session_id_of(dir: &Path) -> Option<String> {
    if let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()) {
        if dir.join(state_file_name(dir_name)).is_file() {
            return Some(dir_name.to_string());
        }
    }

    let mut ids = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| id_from_state_file_name(&e.file_name().to_string_lossy()));

    let first = ids.next()?;
    match ids.next() {
        Some(_) => None,
        None => Some(first),
    }
}

/// Invert [`state_file_name`]: `koto-<id>.state.jsonl` -> `<id>`.
fn id_from_state_file_name(file_name: &str) -> Option<String> {
    let id = file_name
        .strip_prefix("koto-")?
        .strip_suffix(".state.jsonl")?;
    (!id.is_empty()).then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Write a quarantined session: `base/.migration-conflicts/<repo>/<dir>/`
    /// holding a state file named for `session_id`.
    fn quarantine(
        base: &Path,
        repo_id: &str,
        dir: &str,
        session_id: &str,
        header: &str,
    ) -> PathBuf {
        let path = quarantine_root(base).join(repo_id).join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(state_file_name(session_id)), header).unwrap();
        path
    }

    /// A parseable header line for `workflow`, with an optional parent.
    fn header_line(workflow: &str, parent: Option<&str>) -> String {
        let parent = match parent {
            Some(p) => format!(r#","parent_workflow":"{p}""#),
            None => String::new(),
        };
        format!(
            r#"{{"schema_version":1,"workflow":"{workflow}","template_hash":"abc","created_at":"2026-01-01T00:00:00Z"{parent}}}
"#
        )
    }

    #[test]
    fn scan_finds_nothing_when_there_is_no_quarantine() {
        let tmp = TempDir::new().unwrap();
        assert!(scan(tmp.path()).is_empty());
    }

    #[test]
    fn scan_reads_the_session_id_from_the_state_file() {
        let tmp = TempDir::new().unwrap();
        quarantine(
            tmp.path(),
            "abcdef1234567890",
            "deploy",
            "deploy",
            &header_line("deploy", None),
        );

        let found = scan(tmp.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].repo_id, "abcdef1234567890");
        assert_eq!(found[0].session_id.as_deref(), Some("deploy"));
        assert_eq!(
            found[0].proposed_id().as_deref(),
            Some("rabcdef1234567890-deploy")
        );
    }

    #[test]
    fn scan_reads_through_a_renumbered_quarantine_directory() {
        // A second quarantine of the same name lands at `<name>.1`, but the
        // state file inside still carries the original name.
        let tmp = TempDir::new().unwrap();
        quarantine(
            tmp.path(),
            "abcdef1234567890",
            "deploy.1",
            "deploy",
            &header_line("deploy", None),
        );

        let found = scan(tmp.path());
        assert_eq!(found[0].session_id.as_deref(), Some("deploy"));
    }

    #[test]
    fn a_directory_with_no_state_file_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        let path = quarantine_root(tmp.path())
            .join("abcdef1234567890")
            .join("not-a-session");
        fs::create_dir_all(&path).unwrap();

        let found = scan(tmp.path());
        assert_eq!(found.len(), 1);
        assert!(found[0].session_id.is_none());
        assert!(path.exists());
    }

    #[test]
    fn id_inversion_round_trips() {
        assert_eq!(
            id_from_state_file_name(&state_file_name("deploy.stage-2")).as_deref(),
            Some("deploy.stage-2")
        );
        assert_eq!(id_from_state_file_name("notes.md"), None);
        assert_eq!(id_from_state_file_name("koto-.state.jsonl"), None);
    }
}
