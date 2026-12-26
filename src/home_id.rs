//! The koto home's id: a random value that names this koto root
//! ([`crate::koto_home`]) and says nothing about the machine it is on.
//!
//! It lives in [`HOME_ID_FILE`] in the koto root, beside a `check`: a hash
//! of the operating system's own identifier, or a note that the system had
//! none when the id was made. A home copied to another machine brings the
//! file along, the hash no longer matches, and the id reads as
//! [`HomeId::Copied`]: koto then writes no id from it, and
//! `koto session new-home-id`, a command for a person, gives the copy one
//! of its own.
//!
//! The id is written to two places: a question's record says which home the
//! question was raised in, and a step in a session's log which home it was
//! taken in ([`crate::engine::step_home`]). Raising a question makes the id
//! when there is none ([`ensure`]), and so does raising one again with
//! `koto decisions inherit`; so do `koto init`, `koto next`, `koto rewind`
//! and `koto session import` when they write a step ([`for_step`]). Every
//! other command but `koto session new-home-id` only reads it ([`here`]). An
//! id that can't be made or read never fails a command: the question or the
//! step then carries no id. A question's command says so on stderr, a step's
//! doesn't.
//!
//! The id proves nothing. Anyone who can write the file can write any value
//! into it, a copy of a whole disk brings the system's identifier along and
//! isn't noticed, and a home made on a system with no identifier has
//! nothing to be checked against. A home copied on the same machine isn't
//! noticed either, since the system is the same: a person gives that copy
//! an id of its own with `koto session new-home-id --replace`.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The file in the koto root that holds the id.
pub const HOME_ID_FILE: &str = "home-id.json";

/// The variable that stands in for the system's identifier in a debug
/// build: its value, or a system with none when it is empty.
const SYSTEM_ID_ENV: &str = "KOTO_TEST_SYSTEM_ID";

/// The file as it is stored. Both fields are required: a file without
/// `check` can't be read, which isn't the same as one whose check says the
/// system had no identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    home_id: String,
    check: Check,
}

/// What the id was made beside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Check {
    /// The hash of the system's identifier.
    System { value: String },
    /// The system had no identifier.
    None,
}

/// What a koto root's id file says now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeId {
    /// The id, checked against the system's identifier.
    Ok(String),
    /// The id of a home made on a system with no identifier, so a copy of
    /// it can't be noticed. It stays that way when the system has one later.
    NoSystemIdentifier(String),
    /// No id has been made here yet.
    None,
    /// The file can't be read, or it has a hash and the system gives no
    /// identifier now to compare it with. The id is the one the file names,
    /// when it could be read.
    Unreadable(Option<String>),
    /// The file was made on another system: the id is the original home's.
    Copied(String),
}

impl HomeId {
    /// The id koto may write, or `None` when there is none or it isn't
    /// known to be this home's.
    pub fn usable(&self) -> Option<&str> {
        match self {
            HomeId::Ok(id) | HomeId::NoSystemIdentifier(id) => Some(id),
            HomeId::None | HomeId::Unreadable(_) | HomeId::Copied(_) => None,
        }
    }

    /// The state's name in `koto session dir --json`.
    pub fn state(&self) -> &'static str {
        match self {
            HomeId::Ok(_) => "ok",
            HomeId::NoSystemIdentifier(_) => "no_system_identifier",
            HomeId::None => "none",
            HomeId::Unreadable(_) => "unreadable",
            HomeId::Copied(_) => "copied",
        }
    }
}

/// What this process's koto root says. Reads only.
pub fn here() -> HomeId {
    match crate::koto_home::koto_home() {
        Some(root) => read(&root),
        None => HomeId::None,
    }
}

/// What the id file in `root` says. Reads only.
pub fn read(root: &Path) -> HomeId {
    read_beside(root, system_id().as_deref())
}

fn read_beside(root: &Path, system: Option<&str>) -> HomeId {
    let path = root.join(HOME_ID_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        // A link whose target is missing isn't a home with no id: its place
        // is taken, so `create` could never make one there.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
            return HomeId::None
        }
        Err(_) => return HomeId::Unreadable(None),
    };
    let stored = match serde_json::from_slice::<Stored>(&bytes) {
        Ok(stored) if is_home_id(&stored.home_id) => stored,
        _ => return HomeId::Unreadable(None),
    };
    let id = stored.home_id;
    match (stored.check, system) {
        (Check::None, _) => HomeId::NoSystemIdentifier(id),
        (Check::System { .. }, None) => HomeId::Unreadable(Some(id)),
        (Check::System { value }, Some(system)) if value == check_value(&id, system) => {
            HomeId::Ok(id)
        }
        (Check::System { .. }, Some(_)) => HomeId::Copied(id),
    }
}

/// Why `root`'s id file can't be opened, or `None` when it can: such a file
/// may hold a good id, which a new one would cost.
pub(crate) fn open_error(root: &Path) -> Option<std::io::Error> {
    std::fs::read(root.join(HOME_ID_FILE)).err()
}

/// This home's id for a step about to be written to a session's log
/// ([`crate::engine::step_home`]), made now when the home has none and `make`
/// says so. `None` when there is no id to write, which the step passes over
/// in silence.
pub fn for_step(make: bool) -> Option<String> {
    let root = crate::koto_home::koto_home()?;
    let mut found = read(&root);
    if make && found == HomeId::None {
        create(&root).ok()?;
        found = read(&root);
    }
    found.usable().map(str::to_string)
}

/// This home's id for a question about to be raised, made now when the home
/// has none. `None` when there is no id to write; the reason goes to
/// stderr as one line, and the command goes on without it.
pub fn ensure() -> Option<String> {
    let Some(root) = crate::koto_home::koto_home() else {
        eprintln!(
            "warning: this koto home has no id: {}",
            koto_session_reader::koto_root::KOTO_ROOT_UNRESOLVED
        );
        return None;
    };
    let mut found = read(&root);
    if found == HomeId::None {
        if let Err(e) = create(&root) {
            eprintln!(
                "warning: koto couldn't make an id for this koto home, so nothing it writes \
                 names the home: {e:#}"
            );
            return None;
        }
        found = read(&root);
    }
    match &found {
        HomeId::Copied(_) => eprintln!(
            "warning: the koto home {} was copied from another machine, or this machine's \
             identifier changed, so nothing koto writes names the home; a person can give it \
             an id of its own with `koto session new-home-id`",
            root.display()
        ),
        // The file is in order, and a new id would cost the good one.
        HomeId::Unreadable(Some(_)) => eprintln!(
            "warning: this system gives no identifier to check {} against, so nothing koto \
             writes names the koto home; it does again once the identifier is back",
            root.join(HOME_ID_FILE).display()
        ),
        HomeId::None | HomeId::Unreadable(None) => {
            let path = root.join(HOME_ID_FILE);
            match open_error(&root) {
                Some(e) => eprintln!(
                    "warning: koto can't open {}, so nothing it writes names the koto home; it \
                     does again once koto can read the file: {e}",
                    path.display()
                ),
                None => eprintln!(
                    "warning: {} is damaged, so nothing koto writes names the koto home; a \
                     person can give the home a new id with `koto session new-home-id`",
                    path.display()
                ),
            }
        }
        HomeId::Ok(_) | HomeId::NoSystemIdentifier(_) => {}
    }
    found.usable().map(str::to_string)
}

/// Make `root`'s id file unless there is one. Two commands at once each
/// write a file of their own and move it into place with a move that fails
/// when one is there, so the first stays and the other reads it.
fn create(root: &Path) -> Result<()> {
    use crate::engine::atomic_fs::{atomic_create_rename_strict, AtomicCreateError};

    crate::koto_home::ensure_private_root(root)
        .with_context(|| format!("creating {}", root.display()))?;
    let path = root.join(HOME_ID_FILE);
    let written = write_beside(root, &new_stored(system_id().as_deref())?)?;
    match atomic_create_rename_strict(&written, &path) {
        // Another command was first: `written` is removed as it drops.
        Ok(()) | Err(AtomicCreateError::Collision) => Ok(()),
        Err(AtomicCreateError::Io(e)) => {
            Err(e).with_context(|| format!("writing {}", path.display()))
        }
    }
}

/// Why [`renew`] gave no new id.
#[derive(Debug)]
pub enum RenewError {
    /// The home has no id yet, or one whose file is in order and that is
    /// only replaced when asked for.
    NotNeeded(HomeId),
    /// The id file can't be opened, so it may hold a good id. It is only
    /// replaced when asked for.
    CantOpen(std::io::Error),
    /// The new file couldn't be written; the old one is as it was.
    Failed(anyhow::Error),
}

/// A home's new id, and the one its file named before, when that could be
/// read.
#[derive(Debug)]
pub struct Renewed {
    pub old_home_id: Option<String>,
    pub home_id: String,
}

/// Give `root` a new id in place of one that was copied or whose file is
/// damaged. A file in order is refused, one the system gives no identifier
/// to check against included, and so is a file koto can't open, unless
/// `replace` asks for a new id all the same; a home with no id is always
/// refused. A second run without `replace` changes nothing.
pub fn renew(root: &Path, replace: bool) -> std::result::Result<Renewed, RenewError> {
    renew_beside(root, system_id().as_deref(), replace)
}

fn renew_beside(
    root: &Path,
    system: Option<&str>,
    replace: bool,
) -> std::result::Result<Renewed, RenewError> {
    let old_home_id = match read_beside(root, system) {
        HomeId::Copied(id) => Some(id),
        HomeId::Unreadable(None) => match open_error(root) {
            Some(e) if !replace => return Err(RenewError::CantOpen(e)),
            _ => None,
        },
        HomeId::Ok(id) | HomeId::NoSystemIdentifier(id) | HomeId::Unreadable(Some(id))
            if replace =>
        {
            Some(id)
        }
        other => return Err(RenewError::NotNeeded(other)),
    };
    let write = || -> Result<String> {
        let stored = new_stored(system)?;
        let path = root.join(HOME_ID_FILE);
        write_beside(root, &stored)?
            .persist(&path)
            .map_err(|e| e.error)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(stored.home_id)
    };
    Ok(Renewed {
        old_home_id,
        home_id: write().map_err(RenewError::Failed)?,
    })
}

/// A new random id with its check against `system`.
fn new_stored(system: Option<&str>) -> Result<Stored> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("reading /dev/urandom")?;
    let home_id = hex::encode(bytes);
    let check = match system {
        Some(system) => Check::System {
            value: check_value(&home_id, system),
        },
        None => Check::None,
    };
    Ok(Stored { home_id, check })
}

/// `stored`, whole and flushed, in a file of its own in `root` that only
/// its owner can read, removed when the path drops.
fn write_beside(root: &Path, stored: &Stored) -> Result<tempfile::TempPath> {
    let write = || -> Result<tempfile::TempPath> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&serde_json::to_vec(stored)?)?;
        file.as_file().sync_all()?;
        Ok(file.into_temp_path())
    };
    write().with_context(|| format!("writing a file in {}", root.display()))
}

/// Whether `s` is an id as koto makes them: 32 lowercase hex characters.
fn is_home_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The hash kept beside `home_id` for a system whose identifier is
/// `system`. The id is part of it, so two homes on one machine hold
/// different values.
fn check_value(home_id: &str, system: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in ["koto-home-id-check", home_id, system] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hex::encode(hash.finalize())
}

/// The operating system's own identifier, or `None` when it has none.
fn system_id() -> Option<String> {
    if cfg!(debug_assertions) {
        if let Some(value) = std::env::var_os(SYSTEM_ID_ENV) {
            return stated(&value.to_string_lossy());
        }
    }
    platform_system_id()
}

/// An identifier as the system states it: an empty one, or systemd's
/// `uninitialized`, is none.
fn stated(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text != "uninitialized").then(|| text.to_string())
}

#[cfg(target_os = "linux")]
fn platform_system_id() -> Option<String> {
    stated(&std::fs::read_to_string("/etc/machine-id").ok()?)
}

#[cfg(target_os = "macos")]
fn platform_system_id() -> Option<String> {
    let mut uuid = [0u8; 16];
    let wait = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: `uuid` is the 16 bytes a `uuid_t` holds and `wait` a valid
    // timespec; both outlive the call.
    let ret = unsafe { libc::gethostuuid(uuid.as_mut_ptr(), &wait) };
    (ret == 0 && uuid != [0u8; 16]).then(|| hex::encode(uuid))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_system_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn root_with(text: &str) -> TempDir {
        let root = TempDir::new().unwrap();
        std::fs::write(root.path().join(HOME_ID_FILE), text).unwrap();
        root
    }

    fn checked(system: &str) -> String {
        format!(
            r#"{{"home_id":"{ID}","check":{{"kind":"system","value":"{}"}}}}"#,
            check_value(ID, system)
        )
    }

    #[test]
    fn the_check_decides_whether_an_id_is_this_home_s() {
        let root = root_with(&checked("this-system"));
        let read = |system| read_beside(root.path(), system);
        assert_eq!(read(Some("this-system")), HomeId::Ok(ID.into()));
        assert_eq!(read(Some("another")), HomeId::Copied(ID.into()));
        // The system's identifier is gone: that isn't a copy.
        assert_eq!(read(None), HomeId::Unreadable(Some(ID.into())));
    }

    #[test]
    fn a_home_made_with_no_system_identifier_stays_that_way() {
        let text = format!(r#"{{"home_id":"{ID}","check":{{"kind":"none"}}}}"#);
        let root = root_with(&text);
        for system in [None, Some("this-system")] {
            let read = read_beside(root.path(), system);
            assert_eq!(read, HomeId::NoSystemIdentifier(ID.into()));
            assert_eq!(read.usable(), Some(ID));
        }
        let after = std::fs::read_to_string(root.path().join(HOME_ID_FILE)).unwrap();
        assert_eq!(after, text);
    }

    #[test]
    fn a_file_koto_cant_read_is_never_a_home_with_no_identifier() {
        for text in [
            String::new(),
            "not json".to_string(),
            format!(r#"{{"home_id":"{ID}"}}"#),
            format!(r#"{{"home_id":"{ID}","check":null}}"#),
            format!(r#"{{"home_id":"{ID}","check":{{"kind":"later"}}}}"#),
            format!(r#"{{"home_id":"{ID}","check":{{"kind":"system"}}}}"#),
            r#"{"home_id":"short","check":{"kind":"none"}}"#.to_string(),
            r#"{"home_id":"0123456789ABCDEF0123456789ABCDEF","check":{"kind":"none"}}"#.to_string(),
        ] {
            let root = root_with(&text);
            assert_eq!(
                read_beside(root.path(), Some("this-system")),
                HomeId::Unreadable(None),
                "{text}"
            );
        }
    }

    #[test]
    fn no_file_is_no_id_and_reading_makes_none() {
        let root = TempDir::new().unwrap();
        assert_eq!(read(root.path()), HomeId::None);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn many_first_commands_leave_one_whole_file() {
        let root = TempDir::new().unwrap();
        let start = std::sync::Barrier::new(8);
        let seen: std::collections::BTreeSet<String> = std::thread::scope(|threads| {
            let made: Vec<_> = (0..8)
                .map(|_| {
                    threads.spawn(|| {
                        start.wait();
                        create(root.path()).unwrap();
                        read(root.path()).usable().unwrap().to_string()
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(seen.len(), 1, "{seen:?}");
        let names: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [HOME_ID_FILE]);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new().unwrap();
        create(root.path()).unwrap();
        let mode = std::fs::metadata(root.path().join(HOME_ID_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_new_id_replaces_only_one_that_cant_be_used() {
        let here = Some("this-system");
        let root = root_with(&checked("another"));
        let renewed = renew_beside(root.path(), here, false).unwrap();
        assert_eq!(renewed.old_home_id.as_deref(), Some(ID));
        assert_ne!(renewed.home_id, ID);
        let now = HomeId::Ok(renewed.home_id);
        assert_eq!(read_beside(root.path(), here), now);
        match renew_beside(root.path(), here, false) {
            Err(RenewError::NotNeeded(state)) => assert_eq!(state, now),
            other => panic!("{other:?}"),
        }
        assert_eq!(read_beside(root.path(), here), now);

        let root = root_with("damaged");
        let renewed = renew_beside(root.path(), here, false).unwrap();
        assert_eq!(renewed.old_home_id, None);
    }

    #[test]
    fn a_file_in_order_is_replaced_only_when_asked_for() {
        let none = format!(r#"{{"home_id":"{ID}","check":{{"kind":"none"}}}}"#);
        for (text, system) in [
            (checked("this-system"), Some("this-system")),
            (checked("this-system"), None),
            (none, Some("this-system")),
        ] {
            let root = root_with(&text);
            let before = read_beside(root.path(), system);
            match renew_beside(root.path(), system, false) {
                Err(RenewError::NotNeeded(state)) => assert_eq!(state, before),
                other => panic!("{other:?}"),
            }
            assert_eq!(read_beside(root.path(), system), before);

            let renewed = renew_beside(root.path(), system, true).unwrap();
            assert_eq!(renewed.old_home_id.as_deref(), Some(ID));
            let now = read_beside(root.path(), system);
            assert_eq!(now.usable(), Some(renewed.home_id.as_str()));
            assert_ne!(now.usable(), Some(ID));
        }
    }

    #[test]
    fn a_home_with_no_id_has_none_to_replace() {
        let root = TempDir::new().unwrap();
        for replace in [false, true] {
            assert!(matches!(
                renew(root.path(), replace),
                Err(RenewError::NotNeeded(HomeId::None))
            ));
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_empty_or_uninitialized_identifier_is_none() {
        assert_eq!(stated(""), None);
        assert_eq!(stated("\n"), None);
        assert_eq!(stated("uninitialized\n"), None);
        assert_eq!(stated("abc\n").as_deref(), Some("abc"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_gives_the_same_identifier_each_time() {
        let first = platform_system_id().expect("macOS has a host UUID");
        assert_eq!(first.len(), 32);
        assert_eq!(platform_system_id(), Some(first));
    }
}
