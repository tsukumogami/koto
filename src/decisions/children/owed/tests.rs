use super::super::orphaned::tests::parent;
use super::super::read::tests::Host;
use super::*;

const ID: &str = "000000000001";

/// Leave a file where the record-time writer spools the copy of `session`'s
/// decision `id`; the identity it is reported by.
pub(crate) fn plant_owed(local: &LocalBackend, session: &str, id: &str) -> String {
    let sid = local.read_header(session).unwrap().session_id;
    let dir = spool::dir(local, &sid);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(id), b"{}").unwrap();
    format!("{sid}/{id}")
}

/// Rewrite `session`'s header to record `dir` as its directory.
fn anchored_at(host: &Host, session: &str, dir: &str) {
    let path = host.local().state_path(session);
    let text = std::fs::read_to_string(&path).unwrap();
    let (head, rest) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(head).unwrap();
    header["execution_dir"] = serde_json::json!(dir);
    std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
}

#[test]
fn a_session_owing_nothing_is_not_kept() {
    let (host, _) = parent();
    assert_eq!(read(host.local(), "parent"), OwedRead::default());
    assert_eq!(held(host.local(), "parent"), HeldCopies::EMPTY);

    // Another session's copy is not its own.
    host.anchor("other");
    plant_owed(host.local(), "other", ID);
    assert!(!held(host.local(), "parent").keeps());
    // A session that isn't there owes nothing either.
    assert_eq!(read(host.local(), "gone"), OwedRead::default());
}

#[test]
fn a_spooled_copy_and_the_mark_each_keep_the_session() {
    let (host, _) = parent();
    let identity = plant_owed(host.local(), "parent", ID);
    let copy = held(host.local(), "parent");
    assert!(copy.keeps() && copy.unreadable.is_empty());
    assert_eq!(copy.owed.copies, vec![identity.clone()]);
    assert!(!copy.owed.unchecked);

    unchecked::mark(host.local(), "parent").unwrap();
    let both = held(host.local(), "parent").owed;
    assert!(both.unchecked);
    for part in [identity.as_str(), unchecked::MARK] {
        assert!(both.text().contains(part), "{}", both.text());
    }

    let spool = spool::dir(host.local(), identity.split('/').next().unwrap());
    std::fs::remove_dir_all(spool).unwrap();
    let mark = held(host.local(), "parent");
    assert!(mark.keeps() && mark.owed.copies.is_empty());

    unchecked::clear(host.local(), "parent").unwrap();
    assert!(!held(host.local(), "parent").keeps());
}

#[test]
fn a_spool_that_cant_be_read_keeps_the_session_and_says_why() {
    let (host, _) = parent();
    let identity = plant_owed(host.local(), "parent", ID);
    let spool = spool::dir(host.local(), identity.split('/').next().unwrap());
    std::fs::remove_dir_all(&spool).unwrap();
    std::fs::write(&spool, b"a file").unwrap();
    let got = held(host.local(), "parent");
    assert!(got.keeps() && !got.owed.keeps());
    assert_eq!(got.unreadable.len(), 1, "{got:?}");
    assert!(
        got.unreadable[0].starts_with("session parent's owed copies can't be read: "),
        "{got:?}"
    );
}

#[test]
fn the_command_names_the_sessions_directory_as_one_shell_word() {
    for (dir, word) in [
        ("/work/repo-1", "/work/repo-1"),
        ("/work/my repo", "'/work/my repo'"),
        ("/work/it's", "'/work/it'\\''s'"),
        ("/work/$(id)", "'/work/$(id)'"),
    ] {
        let (host, _) = parent();
        anchored_at(&host, "parent", dir);
        plant_owed(host.local(), "parent", ID);
        let owed = held(host.local(), "parent").owed;
        let command = format!("koto session ensure {word}");
        assert_eq!(owed.command(), Some(command.clone()));
        assert!(owed.text().contains(&command), "{}", owed.text());
    }
}

#[test]
fn a_session_with_no_directory_says_the_command_cant_reach_it() {
    let (host, _) = parent();
    plant_owed(host.local(), "parent", ID);
    let owed = held(host.local(), "parent").owed;
    assert_eq!(owed.command(), None);
    assert!(
        owed.text().contains("records no directory"),
        "{}",
        owed.text()
    );
}
