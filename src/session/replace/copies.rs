//! Where a replace files its copy of another session's record.
//!
//! A successor keeps the records other sessions aimed at its source in
//! `koto/copies/<session id>/<record id>`, and a read takes one only when
//! the folder is the session id the record itself names. A session that was
//! itself replaced has a new id and still holds its earlier records, which
//! name the old one, so the folder comes from the record, not from its
//! recorder's present id (koto#1234).
//!
//! A record a read wouldn't take is carried all the same, unchanged, into
//! the folder of its recorder's present id, where the successor's listing
//! names it as unreadable. Two records that differ and belong at one place
//! are both kept: the sound one there, the other beside it under a name no
//! read takes for a record's.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use koto_session_reader::decisions::entry::{
    is_target_id, read_listed_owned, Area, Entry, Found, Listing, OwnIds,
};
use serde_json::Value;

use crate::decisions::body::DecisionBody;
use crate::decisions::read::Carried;
use crate::session::state_file_name;
use crate::session::sync_stamp::sha256_hex;

/// How much of a record's SHA-256 the name of a copy kept beside another
/// carries.
const BESIDE_HEX: usize = 12;

/// A session that may hold records aimed at the source.
#[derive(Debug, Clone)]
pub struct Recorder {
    /// Its directory, or a scratch directory shaped as one.
    pub dir: PathBuf,
    pub name: String,
    /// Its header's session id.
    pub id: String,
    /// The ids it holds as its own; `None` reads them from the log in
    /// `dir` when a record needs them.
    pub own: Option<OwnIds>,
    /// Records of it that `dir` lacks because they couldn't be read.
    pub missed: Vec<Missed>,
}

/// A record found in another session that couldn't be carried.
#[derive(Debug, Clone)]
pub struct Missed {
    pub(super) recorder: String,
    pub(super) record: String,
    /// Where it was found.
    pub(super) at: String,
    pub(super) why: String,
    /// Whether it was there when the folder was listed and isn't now.
    pub(super) gone: bool,
    /// The folders under `koto/copies/` a copy of it can have.
    pub(super) folders: Vec<String>,
}

impl Missed {
    /// The file at `path`, a record of the session `recorder`.
    pub(super) fn file(recorder: &str, folders: Vec<String>, path: &Path, why: String) -> Self {
        let gone = std::fs::symlink_metadata(path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        Missed {
            recorder: recorder.to_string(),
            record: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            at: path.display().to_string(),
            why,
            gone,
            folders,
        }
    }

    /// Name it on stderr, once the successor at `succ` has everything else,
    /// so the line can say whether it holds a copy: `has` answers for a
    /// path under the session directory.
    pub(super) fn say(&self, succ: &str, has: impl Fn(&str) -> bool) {
        let Missed {
            recorder,
            record,
            at,
            ..
        } = self;
        let why = if self.gone {
            "it was listed and is gone"
        } else {
            self.why.as_str()
        };
        let held = self
            .folders
            .iter()
            .map(|folder| format!("ctx/koto/copies/{folder}/{record}"))
            .find(|rel| has(rel));
        say(match held {
            Some(rel) => format!(
                "koto session replace: the successor holds a copy of record {record} of session \
                 '{recorder}' ({succ}/{rel}), but the one in '{recorder}' ({at}) couldn't be \
                 carried or compared with it: {why}. The two can differ, and the replace goes on"
            ),
            None => {
                let stays = if self.gone {
                    String::new()
                } else {
                    format!("; it stays in '{recorder}'")
                };
                format!(
                    "koto session replace: record {record} of session '{recorder}' couldn't be \
                     carried into {succ}: {why}{stays} ({at}), and the replace goes on"
                )
            }
        });
    }
}

/// The folders under `koto/copies/` a record of the session whose present id
/// is `id` can have: `id`, and every other id it holds as its `own`.
pub(super) fn folders(id: &str, own: &OwnIds) -> Vec<String> {
    let ids: BTreeSet<&String> = own
        .header
        .iter()
        .chain(own.imported.iter())
        .chain(own.absorbed.iter().map(|(_, id)| id))
        .collect();
    std::iter::once(id)
        .chain(ids.into_iter().map(String::as_str).filter(|i| *i != id))
        .map(str::to_string)
        .collect()
}

impl Recorder {
    /// The ids this session's records may name.
    pub(super) fn own_ids(&self) -> OwnIds {
        self.own.clone().unwrap_or_else(|| {
            let log = self.dir.join(state_file_name(&self.name));
            own_ids_of(&std::fs::read(log).unwrap_or_default())
        })
    }
}

/// The ids the session whose log is `log` holds as its own: its header's,
/// each absorbed one with its name, and the id an import carried.
pub(super) fn own_ids_of(log: &[u8]) -> OwnIds {
    let end = log.iter().position(|b| *b == b'\n').unwrap_or(log.len());
    let header: Value = serde_json::from_slice(&log[..end]).unwrap_or_default();
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let imported = crate::engine::persistence::parse_state_log(log)
        .ok()
        .and_then(|(_, events)| match Carried::of(&events) {
            Carried::From(id) => Some(id),
            Carried::Nothing | Carried::Unsaid => None,
        });
    OwnIds {
        header: text(&header["session_id"]),
        absorbed: header["absorbed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some((text(&a["name"])?, text(&a["session_id"])?)))
            .collect(),
        imported,
    }
}

/// Whether a read of a session holding `held` takes `bytes`, filed as
/// `record` under `koto/copies/<folder>/`.
fn is_sound(folder: &str, record: &str, bytes: &[u8], held: &[String]) -> bool {
    let listing = Listing {
        found: vec![Found {
            area: Area::Copies(folder.to_string()),
            name: record.to_string(),
            bytes: Some(Ok(bytes.to_vec())),
        }],
        problem: None,
    };
    let own = || OwnIds {
        absorbed: held.iter().map(|id| (String::new(), id.clone())).collect(),
        ..OwnIds::default()
    };
    matches!(
        read_listed_owned("", listing, own).as_slice(),
        [Entry::Decision(_)]
    )
}

/// The ids a successor whose log is `log` holds, for [`place`] and
/// [`file`].
pub(super) fn held_ids(log: &[u8]) -> Vec<String> {
    let own = own_ids_of(log);
    own.header
        .into_iter()
        .chain(own.absorbed.into_iter().map(|(_, id)| id))
        .collect()
}

/// Where one record goes in a successor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    /// The folder under `koto/copies/`.
    pub(super) folder: String,
    pub(super) record: String,
    /// The file's name there: the record's id, or one no read takes.
    pub(super) name: String,
    /// Whether the successor's reads take it there.
    pub(super) sound: bool,
}

impl Place {
    /// Its path under the session directory.
    pub(super) fn rel(&self) -> String {
        format!("ctx/koto/copies/{}/{}", self.folder, self.name)
    }
}

/// The place of `record`, found under `koto/aimed/<target>/` in the session
/// whose present id is `id`, in a successor that holds the ids `held`: under
/// the session id it names when that is one of the recorder's `own` and a
/// read takes it there, else under the recorder's present id. A record
/// aimed at another id than `target`, which its recorder lists as
/// unreadable, gets a name the successor's reads don't take either.
pub(super) fn place(
    id: &str,
    own: &OwnIds,
    target: &str,
    record: &str,
    bytes: &[u8],
    held: &[String],
) -> Place {
    let named = DecisionBody::parse(bytes)
        .ok()
        .filter(|b| b.target.as_ref().is_some_and(|t| t.id == target))
        .map(|b| b.session)
        .filter(|s| {
            id == s.id
                || own.header.as_deref() == Some(s.id.as_str())
                || own.imported.as_deref() == Some(s.id.as_str())
                || own.absorbed.iter().any(|(n, i)| *n == s.name && *i == s.id)
        })
        .map(|s| s.id)
        .filter(|folder| is_target_id(folder) && is_sound(folder, record, bytes, held));
    let name = if named.is_none() && is_sound(id, record, bytes, held) {
        beside(record, bytes)
    } else {
        record.to_string()
    };
    Place {
        sound: named.is_some(),
        folder: named.unwrap_or_else(|| id.to_string()),
        record: record.to_string(),
        name,
    }
}

/// What [`file`] found to do with a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Filed {
    /// The successor holds these bytes already.
    Held,
    /// Write them at this path.
    At(String),
    /// Move what is at the record's place to this path, then write them
    /// there. In that order, a stop between the two loses neither.
    Swap(String),
}

/// Decide where `bytes`, a record of the session `recorder`, goes when the
/// successor holds what `there` answers for a path, and name on stderr a
/// record it can't read and two that differ. `succ` is where the successor
/// lives, for the paths those lines give.
pub(super) fn file<E>(
    recorder: &str,
    place: &Place,
    bytes: &[u8],
    held: &[String],
    succ: &str,
    there: impl Fn(&str) -> Result<Option<Vec<u8>>, E>,
) -> Result<Filed, E> {
    let rel = place.rel();
    let other = match there(&rel)? {
        Some(other) if other != bytes => other,
        same => {
            if !place.sound {
                say(format!(
                    "koto session replace: record {} of session '{recorder}' can't be read; it \
                     is carried over unchanged and stays listed as unreadable ({succ}/{rel})",
                    place.record
                ));
            }
            return Ok(match same {
                Some(_) => Filed::Held,
                None => Filed::At(rel),
            });
        }
    };
    let other_is_sound = is_sound(&place.folder, &place.name, &other, held);
    if place.sound && !other_is_sound {
        let moved = beside(&rel, &other);
        say_two(place, succ, &moved, true);
        return Ok(Filed::Swap(moved));
    }
    let at = beside(&rel, bytes);
    say_two(place, succ, &at, other_is_sound);
    Ok(match there(&at)? {
        Some(_) => Filed::Held,
        None => Filed::At(at),
    })
}

/// The path of a copy of `bytes` kept beside the one at `rel`. It depends
/// on nothing else, so a later run finds the copy an earlier one left.
fn beside(rel: &str, bytes: &[u8]) -> String {
    format!("{rel}.{}", &sha256_hex(bytes)[..BESIDE_HEX])
}

/// Say that two copies of one record differ and are both kept, the second
/// at `second`, and what that does until a person settles it. `first_used`
/// is whether koto can read the first. No command settles it: a record in
/// `koto/copies/` is write-once.
fn say_two(place: &Place, succ: &str, second: &str, first_used: bool) {
    let first = place.rel();
    let (used, listed) = if first_used {
        (
            "koto uses the first",
            "The second is listed as unreadable, and",
        )
    } else {
        (
            "koto can read neither",
            "Both are listed as unreadable, and",
        )
    };
    say(format!(
        "koto session replace: two copies of record {} of session id {} differ, and both are \
         kept: {succ}/{first} and {succ}/{second}; {used}. {listed} checks that read this \
         session, such as `koto session needed`, may say they can't decide. koto can refuse to \
         replace the session again while both are there, and koto has no command that settles \
         it: a person has to compare the two copies",
        place.record, place.folder
    ));
}

/// Say that the folder `at`, where the session `recorder` keeps records
/// aimed at the source, couldn't be listed for the successor at `succ`.
pub(super) fn say_not_listed(recorder: &str, at: &str, succ: &str, why: &str) {
    say(format!(
        "koto session replace: a folder of records of session '{recorder}' couldn't be listed: \
         {why}. koto can't tell which of its records are missing from {succ}; they stay in \
         '{recorder}' ({at}), and the replace goes on"
    ));
}

/// Why a file that isn't a regular one isn't carried.
pub(super) fn not_a_file(kind: std::fs::FileType) -> &'static str {
    if kind.is_symlink() {
        "it is a symbolic link, which koto doesn't follow"
    } else {
        "it isn't a regular file"
    }
}

/// Print `line` once: the build and the late carry meet the same records.
fn say(line: String) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&line) {
        eprintln!("{line}");
        said.insert(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filed(bytes: &[u8], there: &[(&str, &[u8])]) -> Filed {
        let place = Place {
            folder: "id".to_string(),
            record: "000000000001".to_string(),
            name: "000000000001".to_string(),
            sound: false,
        };
        file("m", &place, bytes, &[], "n", |rel| {
            Ok::<_, std::io::Error>(
                there
                    .iter()
                    .find(|(r, _)| *r == rel)
                    .map(|(_, b)| b.to_vec()),
            )
        })
        .unwrap()
    }

    /// Of two damaged copies the first keeps its place and the second goes
    /// beside it, under the same name each time.
    #[test]
    fn two_damaged_copies_that_differ_are_both_kept() {
        let first = "ctx/koto/copies/id/000000000001";
        let second = beside(first, b"two");
        assert_eq!(filed(b"one", &[]), Filed::At(first.to_string()));
        assert_eq!(filed(b"one", &[(first, b"one")]), Filed::Held);
        assert_eq!(filed(b"two", &[(first, b"one")]), Filed::At(second.clone()));
        assert_eq!(
            filed(b"two", &[(first, b"one"), (&second, b"two")]),
            Filed::Held
        );
    }

    #[test]
    fn bytes_that_arent_a_record_go_under_the_recorders_present_id() {
        let own = OwnIds::default();
        let place = place("now", &own, "target", "000000000001", b"damaged", &[]);
        assert_eq!(place.rel(), "ctx/koto/copies/now/000000000001");
        assert!(!place.sound);
    }
}
