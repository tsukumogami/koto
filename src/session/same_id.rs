//! Whether a file kept under a session's id is that session's to change.
//!
//! koto keeps two kinds of file outside a session's folder and names them by
//! the id in the session's header: the `/workflows` entry and the owed
//! decision copies. A header can come from another machine, and its id can
//! be another session's. Each of these files also holds the name of the
//! session that wrote it, so a file that names another session is changed
//! only when no session of that name and id is here.
//!
//! koto itself gives two sessions in one store the same id at no time: an
//! import, a takeover, a replace and a supersede each make a new one, and a
//! session that is renamed or moved aside takes its id with it, so its old
//! name has no folder, or holds a session with another id.
//!
//! The check reads this machine's store only. Of two sessions with one id,
//! the first to write such a file is the one that keeps it.

use std::path::PathBuf;

use crate::session::state_file_name;
use crate::session::validate::{check_session_name, shown_name};

/// `Ok` when `session`, whose header holds the id `id`, may change a file
/// kept under that id which names `named` as its writer; else why not.
/// `folder` gives the folder a session has on this machine.
pub(crate) fn may_change(
    folder: impl Fn(&str) -> PathBuf,
    session: &str,
    id: &str,
    named: &str,
) -> Result<(), String> {
    if named == session {
        return Ok(());
    }
    check_session_name(named)
        .map_err(|_| "it names a session no session can be called".to_string())?;
    let log = folder(named).join(state_file_name(named));
    let shown = shown_name(named);
    match std::fs::symlink_metadata(&log) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("it names {shown}, whose log can't be read: {e}")),
        Ok(_) => {}
    }
    match crate::engine::persistence::read_header(&log) {
        Ok(header) if header.session_id != id => Ok(()),
        Ok(_) => Err(format!(
            "it belongs to {shown}, a session here with the same session id"
        )),
        Err(_) => Err(format!("it names {shown}, whose log can't be read")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, impl Fn(&str) -> PathBuf) {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path().to_path_buf();
        (tmp, move |name: &str| base.join(name))
    }

    fn log(folder: &impl Fn(&str) -> PathBuf, name: &str, text: &str) {
        std::fs::create_dir_all(folder(name)).unwrap();
        std::fs::write(folder(name).join(state_file_name(name)), text).unwrap();
    }

    fn header(name: &str, id: &str) -> String {
        format!(
            "{{\"schema_version\":1,\"workflow\":\"{name}\",\"template_hash\":\"h\",\
             \"created_at\":\"2026-01-01T00:00:00Z\",\"session_id\":\"{id}\"}}\n"
        )
    }

    #[test]
    fn a_file_is_its_own_sessions_or_one_no_session_here_holds() {
        let (_tmp, folder) = store();
        log(&folder, "mine", &header("mine", "id-1"));
        log(&folder, "newer", &header("newer", "id-2"));
        std::fs::create_dir_all(folder("empty")).unwrap();
        for named in ["mine", "gone", "newer", "empty"] {
            assert_eq!(may_change(&folder, "mine", "id-1", named), Ok(()));
        }
    }

    #[test]
    fn a_file_of_another_session_with_the_same_id_is_left() {
        let (_tmp, folder) = store();
        log(&folder, "other", &header("other", "id-1"));
        let why = may_change(&folder, "mine", "id-1", "other").unwrap_err();
        assert!(why.contains("belongs to 'other'"), "{why}");
    }

    #[test]
    fn a_file_whose_writer_cant_be_checked_is_left() {
        let (tmp, folder) = store();
        log(&folder, "broken", "not a header\n");
        let why = may_change(&folder, "mine", "id-1", "broken").unwrap_err();
        assert!(why.contains("'broken', whose log can't be read"), "{why}");
        let inside = tmp.path().join("inside");
        std::fs::create_dir_all(&inside).unwrap();
        for named in ["", "..", "../other", "a/b", "a\nb"] {
            let folder = |name: &str| inside.join(name);
            let why = may_change(folder, "mine", "id-1", named).unwrap_err();
            assert!(why.contains("no session can be called"), "{named:?}: {why}");
        }
    }
}
