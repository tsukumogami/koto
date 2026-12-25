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
use std::path::PathBuf;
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
    /// Records of it that `dir` lacks because they couldn't be read: the
    /// id each is aimed at, and its path under the session directory.
    pub missed: Vec<(String, String)>,
}

/// What a replace has to say about a record of another session. It is
/// collected while the records are filed and said once they are written, so
/// a line claims only what this run knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Note {
    recorder: String,
    /// The record's or folder's path under the recorder's directory.
    at: String,
    said: Said,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Said {
    /// It couldn't be read, opened, compared or written.
    Unchecked,
    /// A read wouldn't take it, and the successor holds it at `rel`.
    Unreadable { record: String, rel: String },
    /// The successor holds two copies that differ. `first_used` is whether
    /// koto can read the first.
    Two {
        record: String,
        folder: String,
        first: String,
        second: String,
        first_used: bool,
    },
}

/// The notes of a build, whose records are filed before the seal.
#[derive(Debug, Clone, Default)]
pub(super) struct Notes {
    /// About records aimed at an id the source held earlier. No later step
    /// goes through these.
    pub(super) earlier: Vec<Note>,
    /// About records aimed at the source's present id, which the step after
    /// the seal goes through again and brings up to date.
    pub(super) present: Vec<Note>,
}

impl Note {
    pub(super) fn unchecked(recorder: &str, at: &str) -> Self {
        Note {
            recorder: recorder.to_string(),
            at: at.to_string(),
            said: Said::Unchecked,
        }
    }

    pub(super) fn is_unchecked(&self) -> bool {
        self.said == Said::Unchecked
    }

    /// This note when the run doesn't know what the successor holds at the
    /// paths `unsure` answers for: one that names such a path claims nothing.
    pub(super) fn unless(mut self, unsure: impl Fn(&str) -> bool) -> Self {
        let doubt = match &self.said {
            Said::Unchecked => false,
            Said::Unreadable { rel, .. } => unsure(rel),
            Said::Two { first, second, .. } => unsure(first) || unsure(second),
        };
        if doubt {
            self.said = Said::Unchecked;
        }
        self
    }

    /// Say it on stderr, of a successor at `succ` in the local store.
    pub(super) fn say(&self, succ: &str) {
        say(self.line(succ, "; koto uses the first"));
    }

    /// Say it on stderr, of a successor at `succ` in a bucket. Which of two
    /// copies koto uses is said of the local store alone.
    pub(super) fn say_in_bucket(&self, succ: &str) {
        say(self.line(succ, ""));
    }

    /// The line. No command settles two copies that differ: a record in
    /// `koto/copies/` is write-once.
    fn line(&self, succ: &str, uses_first: &str) -> String {
        let Note { recorder, at, .. } = self;
        match &self.said {
            Said::Unreadable { record, rel } => format!(
                "koto session replace: record {record} of session '{recorder}' can't be read; it \
                 is carried over unchanged and stays listed as unreadable ({succ}/{rel})"
            ),
            Said::Two {
                record,
                folder,
                first,
                second,
                first_used,
            } => {
                let (used, listed) = if *first_used {
                    (uses_first, "The second is listed as unreadable, and")
                } else {
                    (
                        "; koto can read neither",
                        "Both are listed as unreadable, and",
                    )
                };
                format!(
                    "koto session replace: two copies of record {record} of session id {folder} \
                     differ, and both are kept: {succ}/{first} and {succ}/{second}{used}. \
                     {listed} checks that read this session, such as `koto session needed`, may \
                     say they can't decide. koto can refuse to replace the session again while \
                     both are there, and koto has no command that settles it: a person has to \
                     compare the two copies"
                )
            }
            Said::Unchecked => format!(
                "koto session replace: {at} in session '{recorder}' couldn't be checked by this \
                 replace. Look at it there before you remove anything."
            ),
        }
    }
}

/// Drop from `notes` that `at` in the session `recorder` couldn't be
/// checked: a later look at it says what there is to say.
pub(super) fn looked_at(notes: &mut Vec<Note>, recorder: &str, at: &str) {
    notes.retain(|n| n.said != Said::Unchecked || n.recorder != recorder || n.at != at);
}

/// Bring `notes` up to date with a record filed at `rel`: what was there
/// may have moved.
pub(super) fn moved(notes: &mut [Note], rel: &str, filed: &Filed) {
    let Filed::Swap(to) = filed else {
        return;
    };
    for note in notes {
        match &mut note.said {
            Said::Unreadable { rel: at, .. } if at == rel => *at = to.clone(),
            Said::Two {
                first, first_used, ..
            } if first == rel => *first_used = true,
            _ => {}
        }
    }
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
    /// Whether the ids both sessions hold were known when this was decided.
    pub(super) known: bool,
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
        known: !held.is_empty() && own.header.is_some(),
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

/// Decide where `bytes` goes, the record at `at` in the session `recorder`,
/// when the successor holds what `there` answers for a path, and what to say
/// once it is there: a record koto can't read and two that differ are named.
pub(super) fn file<E>(
    recorder: &str,
    at: &str,
    place: &Place,
    bytes: &[u8],
    held: &[String],
    there: impl Fn(&str) -> Result<Option<Vec<u8>>, E>,
) -> Result<(Filed, Option<Note>), E> {
    let note = |said: Said| {
        Some(Note {
            recorder: recorder.to_string(),
            at: at.to_string(),
            said: if place.known { said } else { Said::Unchecked },
        })
    };
    let rel = place.rel();
    let other = match there(&rel)? {
        Some(other) if other != bytes => other,
        same => {
            let said = Said::Unreadable {
                record: place.record.clone(),
                rel: rel.clone(),
            };
            let note = if place.sound { None } else { note(said) };
            return Ok(match same {
                Some(_) => (Filed::Held, note),
                None => (Filed::At(rel), note),
            });
        }
    };
    let two = |second: &str, first_used: bool| {
        note(Said::Two {
            record: place.record.clone(),
            folder: place.folder.clone(),
            first: rel.clone(),
            second: second.to_string(),
            first_used,
        })
    };
    let other_is_sound = is_sound(&place.folder, &place.name, &other, held);
    if place.sound && !other_is_sound {
        let to = beside(&rel, &other);
        let note = two(&to, true);
        return Ok((Filed::Swap(to), note));
    }
    let to = beside(&rel, bytes);
    let note = two(&to, other_is_sound);
    Ok(match there(&to)? {
        Some(_) => (Filed::Held, note),
        None => (Filed::At(to), note),
    })
}

/// The path of a copy of `bytes` kept beside the one at `rel`. It depends
/// on nothing else, so a later run finds the copy an earlier one left.
fn beside(rel: &str, bytes: &[u8]) -> String {
    format!("{rel}.{}", &sha256_hex(bytes)[..BESIDE_HEX])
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
        noted(bytes, there, true).0
    }

    fn noted(bytes: &[u8], there: &[(&str, &[u8])], known: bool) -> (Filed, Option<Note>) {
        let place = Place {
            folder: "id".to_string(),
            record: "000000000001".to_string(),
            name: "000000000001".to_string(),
            sound: false,
            known,
        };
        file("m", "at", &place, bytes, &[], |rel| {
            Ok::<_, std::io::Error>(
                there
                    .iter()
                    .find(|(r, _)| *r == rel)
                    .map(|(_, b)| b.to_vec()),
            )
        })
        .unwrap()
    }

    /// With the ids a session holds unknown, no record is called unreadable
    /// and no two are called different.
    #[test]
    fn a_record_filed_without_the_ids_is_only_unchecked() {
        let rel = "ctx/koto/copies/id/000000000001";
        let unchecked = Some(Note::unchecked("m", "at"));
        assert_eq!(noted(b"one", &[], false).1, unchecked);
        assert_eq!(noted(b"two", &[(rel, b"one")], false).1, unchecked);
        assert_ne!(noted(b"one", &[], true).1, unchecked);

        let own = OwnIds {
            header: Some("now".to_string()),
            ..OwnIds::default()
        };
        let known = |own: &OwnIds, held: &[String]| {
            place("now", own, "target", "000000000001", b"damaged", held).known
        };
        assert!(known(&own, &["held".to_string()]));
        assert!(!known(&own, &[]));
        assert!(!known(&OwnIds::default(), &["held".to_string()]));
    }

    /// A note that names a path the run isn't sure of claims nothing, and a
    /// later look at a record drops only that it couldn't be checked.
    #[test]
    fn a_note_claims_only_what_the_run_knows() {
        let rel = "ctx/koto/copies/id/000000000001";
        let unchecked = Note::unchecked("m", "at");
        let one = noted(b"one", &[], true).1.unwrap();
        let two = noted(b"two", &[(rel, b"one")], true).1.unwrap();
        for note in [&one, &two] {
            assert_eq!(note.clone().unless(|r| r == rel), unchecked);
            assert_eq!(&note.clone().unless(|_| false), note);
        }
        let mut notes = vec![one.clone(), unchecked];
        looked_at(&mut notes, "m", "another");
        assert_eq!(notes.len(), 2);
        looked_at(&mut notes, "m", "at");
        assert_eq!(notes, [one]);
    }

    /// Which copy koto uses is said of the local store alone.
    #[test]
    fn which_copy_koto_uses_is_said_of_the_local_store_alone() {
        let rel = "ctx/koto/copies/id/000000000001";
        let mut notes = vec![noted(b"two", &[(rel, b"one")], true).1.unwrap()];
        moved(&mut notes, rel, &Filed::Swap("beside".to_string()));
        let local = notes[0].line("s", "; koto uses the first");
        assert!(local.contains("; koto uses the first. The second is listed"));
        let bucket = notes[0].line("s", "");
        assert!(bucket.contains("both are kept: s/"), "{bucket}");
        assert!(bucket.contains(". The second is listed"), "{bucket}");
    }

    /// A line about a copy that a later record moved gives its new path.
    #[test]
    fn a_note_follows_the_copy_it_names() {
        let rel = "ctx/koto/copies/id/000000000001";
        let mut notes = vec![
            noted(b"one", &[], true).1.unwrap(),
            noted(b"two", &[(rel, b"one")], true).1.unwrap(),
        ];
        moved(&mut notes, rel, &Filed::Swap("beside".to_string()));
        assert!(matches!(&notes[0].said, Said::Unreadable { rel, .. } if rel == "beside"));
        assert!(matches!(
            &notes[1].said,
            Said::Two {
                first_used: true,
                ..
            }
        ));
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
