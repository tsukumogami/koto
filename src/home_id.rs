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
//! `koto init`, `koto next`, `koto session import` and raising a question
//! make the id when there is none ([`ensure`]). `koto session start` and
//! `koto session anchor open` write the one there is and never make it, and
//! a command that only reads doesn't either ([`here`]). An id that can't be
//! made or read never fails a command: what it writes carries no id.
//!
//! A session's version record names the home that last created, imported or
//! ticked the session, or moved it from the local store into the bucket. The
//! id may be missing there, but it never names a home when another one has
//! ticked that copy of the session since. So on a session in the bucket only
//! the `koto next` process puts its home's id in: a command it runs, which
//! may outlive it, only takes the id out, and `koto session resolve` keeps
//! the winning side's. Only a `koto next` on the session itself counts:
//! `koto rewind`, and the retry of a failed child by its parent's `next`,
//! leave the id as it is.
//!
//! The id proves nothing. Anyone who can write the file can write any value
//! into it, a copy of a whole disk brings the system's identifier along and
//! isn't noticed, and a home made on a system with no identifier has
//! nothing to be checked against.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;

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
    let bytes = match std::fs::read(root.join(HOME_ID_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HomeId::None,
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

/// This home's id for a command about to write it, made now when the home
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
            "warning: the koto home {} is a copy of another one, so nothing koto writes names \
             the home; a person can give it an id of its own with `koto session new-home-id`",
            root.display()
        ),
        // The file is in order, and a new id would cost the good one.
        HomeId::Unreadable(Some(_)) => eprintln!(
            "warning: this system gives no identifier to check {} against, so nothing koto \
             writes names the koto home; it does again once the identifier is back",
            root.join(HOME_ID_FILE).display()
        ),
        HomeId::None | HomeId::Unreadable(None) => eprintln!(
            "warning: koto can't read {}, so nothing it writes names the koto home; a \
             person can give the home a new id with `koto session new-home-id`",
            root.join(HOME_ID_FILE).display()
        ),
        HomeId::Ok(_) | HomeId::NoSystemIdentifier(_) => {}
    }
    found.usable().map(str::to_string)
}

/// The session this `koto next` ticks, with the id its version record
/// takes: `None` when the home has none to write.
static CARRIED: Mutex<Option<(String, Option<String>)>> = Mutex::new(None);

/// Mark `session` as the one this command ticks, making the home's id when
/// it has none. The commands the tick runs are processes of their own: a
/// write of theirs takes the id out of the record, and the tick puts it in
/// when it sends the writes. Every other command that counts a write in a
/// session's version record leaves the id there as it is.
pub fn carry(session: &str) {
    let home_id = ensure();
    *CARRIED.lock().unwrap_or_else(|e| e.into_inner()) = Some((session.to_string(), home_id));
}

/// What `session`'s version record takes as its `home_id` when this command
/// ticks it ([`carry`]), or `None` when the record keeps what it has.
pub fn carried(session: &str) -> Option<Option<String>> {
    match &*CARRIED.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((ticked, home_id)) if ticked == session => Some(home_id.clone()),
        _ => None,
    }
}

/// Make `root`'s id file unless there is one. Two commands at once each
/// write a file of their own and move it into place with a move that fails
/// when one is there, so the first stays and the other reads it.
fn create(root: &Path) -> Result<()> {
    use crate::engine::atomic_fs::{atomic_create_rename_strict, AtomicCreateError};

    crate::koto_home::ensure_private_root(root)
        .with_context(|| format!("creating {}", root.display()))?;
    let path = root.join(HOME_ID_FILE);
    let written = write_beside(root, &new_stored()?)?;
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
    /// The home's id is in order, or the home has none yet.
    NotNeeded(HomeId),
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

/// Give `root` a new id in place of one that was copied or can't be read.
/// Refused in every other state, so a second run changes nothing.
pub fn renew(root: &Path) -> std::result::Result<Renewed, RenewError> {
    let old_home_id = match read(root) {
        HomeId::Copied(id) => Some(id),
        HomeId::Unreadable(id) => id,
        other => return Err(RenewError::NotNeeded(other)),
    };
    let replace = || -> Result<String> {
        let stored = new_stored()?;
        let path = root.join(HOME_ID_FILE);
        write_beside(root, &stored)?
            .persist(&path)
            .map_err(|e| e.error)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(stored.home_id)
    };
    Ok(Renewed {
        old_home_id,
        home_id: replace().map_err(RenewError::Failed)?,
    })
}

/// A new random id with its check against this system.
fn new_stored() -> Result<Stored> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("reading /dev/urandom")?;
    let home_id = hex::encode(bytes);
    let check = match system_id() {
        Some(system) => Check::System {
            value: check_value(&home_id, &system),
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
        let root = root_with(&checked("a system no machine is"));
        // Made elsewhere, or uncheckable where the system has no identifier.
        let renewed = renew(root.path()).unwrap();
        assert_eq!(renewed.old_home_id.as_deref(), Some(ID));
        assert_ne!(renewed.home_id, ID);
        let now = read(root.path());
        assert_eq!(now.usable(), Some(renewed.home_id.as_str()));
        match renew(root.path()) {
            Err(RenewError::NotNeeded(state)) => assert_eq!(state, now),
            other => panic!("{other:?}"),
        }
        assert_eq!(read(root.path()), now);

        let root = root_with("damaged");
        assert_eq!(renew(root.path()).unwrap().old_home_id, None);

        let root = TempDir::new().unwrap();
        assert!(matches!(
            renew(root.path()),
            Err(RenewError::NotNeeded(HomeId::None))
        ));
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
