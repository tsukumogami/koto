//! The one check a bucket object's name passes before it becomes a path on
//! this machine.
//!
//! A bucket holds names, not files, and takes any of them. koto writes only
//! names [`validate_context_key`] accepts, so a name it refuses (an absolute
//! one, a `.`, `..` or empty part, or a character koto never uses) is not
//! one koto wrote. Every place that writes a local file at a path taken from
//! an object's name, or from a name a log or record in the bucket holds,
//! goes through [`context_path`] or [`object_path`]. A name that fails is an
//! error naming the session and the object, never skipped, and the callers
//! check every name before they write the first file.
//!
//! Letter case: a disk that ignores it, as a Mac's usually does, takes two
//! spellings for one file. So a name that differs only in case from one koto
//! keeps for itself is refused, on every disk: koto makes none, and refuses
//! an agent's key under `koto/` in any case. Other context keys may differ in
//! case alone, since koto takes both from an agent, and on such a disk the
//! later one written is the one kept.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::session::validate::validate_context_key;

/// A bucket object whose name can't be a path in its session's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableObjectName {
    /// The session the object is listed or recorded under.
    pub session: String,
    /// The object's name, relative to the session.
    pub object: String,
}

impl fmt::Display for UnusableObjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "session '{}' names an object {:?}, which koto can't use as a file name on this \
             machine, so it wrote nothing for it. koto doesn't make objects with such names: \
             check who can write to the store, remove the object from the bucket, and run the \
             command again",
            self.session, self.object
        )
    }
}

impl std::error::Error for UnusableObjectName {}

/// A key a session's context list names that can't be a file of the
/// session's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableListedKey {
    pub session: String,
    pub key: String,
}

impl fmt::Display for UnusableListedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "session '{}': its context list names the key {:?}, which can't be a file in the \
             session's folder, so koto didn't read or send a file for it. Leave the session as \
             it is, start a new one for the work, and check who can write to the store",
            self.session, self.key
        )
    }
}

impl std::error::Error for UnusableListedKey {}

/// Whether `name` is one koto writes: a context key, where a part that is a
/// session's name may also hold the `~` those allow after the first letter.
pub(crate) fn is_plain(name: &str) -> bool {
    validate_context_key(&name.replace('~', "-")).is_ok()
}

fn has_capital(name: &str) -> bool {
    name.bytes().any(|b| b.is_ascii_uppercase())
}

/// Whether `key` is under koto's own `koto/` area in a letter case koto
/// doesn't use. `koto` and the area's name below it are always lower case;
/// what follows may be a session's name, in any case.
fn respells_reserved(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next().unwrap_or_default();
    first.eq_ignore_ascii_case("koto")
        && (has_capital(first) || parts.next().is_some_and(has_capital))
}

/// Whether `rel`, a file of `session`'s outside `ctx/`, is in a letter case
/// koto doesn't use. Those names are lower case but for a session's name in a
/// log's: this session's own beside its other files, any session's in an
/// archived one.
fn respells_session_file(session: &str, rel: &str) -> bool {
    let log = crate::session::state_file_name(session);
    match rel.rsplit_once('/') {
        Some((dir, _)) => has_capital(dir),
        None => rel != log && (has_capital(rel) || rel.eq_ignore_ascii_case(&log)),
    }
}

/// Refuse the second of two of `session`'s files outside `ctx/` whose names
/// differ only in letter case. koto makes no such pair, and a disk that
/// ignores case would keep only one of them.
pub fn refuse_case_pairs<'a>(
    session: &str,
    rels: impl IntoIterator<Item = &'a str>,
) -> Result<(), UnusableObjectName> {
    let mut seen = std::collections::HashSet::new();
    for rel in rels.into_iter().filter(|rel| !rel.starts_with("ctx/")) {
        if !seen.insert(rel.to_ascii_lowercase()) {
            return Err(UnusableObjectName {
                session: session.to_string(),
                object: rel.to_string(),
            });
        }
    }
    Ok(())
}

/// Whether `key` is a host-local key in a letter case koto doesn't use.
pub(crate) fn respells_host_local(key: &str) -> bool {
    names_host_local_key(key) && !crate::session::context::is_host_local_key(key)
}

/// Refuse to store a key of `session`'s that is a host-local key in another
/// letter case.
pub(crate) fn check_stored_key(session: &str, key: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !respells_host_local(key),
        "session '{session}': context key '{key}' differs only in letter case from '{}', which koto keeps for \
         itself; use another name",
        key.to_ascii_lowercase()
    );
    Ok(())
}

/// The local path of the key `key` that `session`'s context list names,
/// under `ctx_dir`, for reading its file. The list can come from a bucket, so
/// every read at a path taken from it goes through here.
pub fn listed_path(session: &str, ctx_dir: &Path, key: &str) -> Result<PathBuf, UnusableListedKey> {
    context_path(session, ctx_dir, key).map_err(|_| UnusableListedKey {
        session: session.to_string(),
        key: key.to_string(),
    })
}

/// Refuse a context list from the bucket that names a key [`listed_path`]
/// refuses, before it is kept here. One that isn't a list names nothing.
pub fn check_list(session: &str, manifest: &[u8]) -> Result<(), UnusableListedKey> {
    let listed: crate::session::context::Manifest =
        serde_json::from_slice(manifest).unwrap_or_default();
    for key in listed.keys.keys() {
        listed_path(session, Path::new(""), key)?;
    }
    Ok(())
}

/// The local path of the context key `key` of `session`, under `ctx_dir`.
pub fn context_path(
    session: &str,
    ctx_dir: &Path,
    key: &str,
) -> Result<PathBuf, UnusableObjectName> {
    if is_plain(key) && !respells_reserved(key) && !respells_host_local(key) {
        return Ok(ctx_dir.join(key));
    }
    Err(UnusableObjectName {
        session: session.to_string(),
        object: format!("ctx/{key}"),
    })
}

/// The local path of the object `rel` of `session`, relative to the
/// session's place in the bucket, under `session_dir`: a context key below
/// `ctx/`, or any other file of the session's.
///
/// A compiled template under its content hash is refused too. koto keeps
/// that file only on the machine and sends it as `template.json`, so a
/// session's own compiled template never arrives this way.
pub fn object_path(
    session: &str,
    session_dir: &Path,
    rel: &str,
) -> Result<PathBuf, UnusableObjectName> {
    if let Some(key) = rel.strip_prefix("ctx/") {
        return context_path(session, &session_dir.join("ctx"), key);
    }
    // Each part on its own: the key's length limit is for a whole key, and
    // an archived session's path is a session id and a file name.
    let plain = rel.split('/').all(is_plain);
    let hash_named =
        crate::engine::persistence::is_content_hash_file_name(&rel.to_ascii_lowercase());
    if plain && !hash_named && !respells_session_file(session, rel) {
        return Ok(session_dir.join(rel));
    }
    Err(UnusableObjectName {
        session: session.to_string(),
        object: rel.to_string(),
    })
}

/// What a run that fetches a whole session from the bucket does with one of
/// its objects ([`fetched_object`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// One this machine keeps, at this path.
    File(PathBuf),
    /// One koto keeps only in the bucket: no file is written for it.
    BucketOnly,
}

/// What to do with the object `rel` of `session` when all of them are
/// fetched into `session_dir`. Only the names koto uploads are taken, in the
/// letter case it uses. Every other one is refused, among them the files
/// koto keeps on one machine about what that machine has sent, the output of
/// a machine's own background runs, and a [host-local key]: a copy of one
/// from the bucket would be read here as this machine's own.
///
/// [host-local key]: crate::session::context::is_host_local_key
pub fn fetched_object(
    session: &str,
    session_dir: &Path,
    rel: &str,
) -> Result<Fetched, UnusableObjectName> {
    use crate::session::cloud::{
        BATCH_MARKER, HOME_POINTER, MIGRATED_MARKER, REPLACE_RECORD_AREA, TEMPLATE_OBJECT,
    };
    let bucket_only = [
        TEMPLATE_OBJECT,
        crate::session::replace::cloud::CLAIM_OBJECT,
        crate::session::summary::SUMMARY_FILE,
        BATCH_MARKER,
        HOME_POINTER,
        MIGRATED_MARKER,
    ];
    if bucket_only.contains(&rel) || rel.starts_with(REPLACE_RECORD_AREA) {
        return Ok(Fetched::BucketOnly);
    }
    let known = match rel.split('/').collect::<Vec<_>>()[..] {
        ["ctx", _, ..] => !names_host_local_key(&rel["ctx/".len()..]),
        // An earlier session's log and template, kept whole by a replace.
        ["archive", _, file] => {
            file == TEMPLATE_OBJECT || (file.starts_with("koto-") && file.ends_with(".state.jsonl"))
        }
        [file] => file == "version.json" || file == crate::session::state_file_name(session),
        _ => false,
    };
    if !known {
        return Err(UnusableObjectName {
            session: session.to_string(),
            object: rel.to_string(),
        });
    }
    object_path(session, session_dir, rel).map(Fetched::File)
}

/// Whether `key` is a host-local key in any letter case.
fn names_host_local_key(key: &str) -> bool {
    crate::session::context::is_host_local_key(&key.to_ascii_lowercase())
}

/// Refuse a fetched context manifest that lists a host-local key, in any
/// letter case: the bucket's never does. One that isn't a manifest lists
/// nothing.
pub fn refuse_host_local_entries(session: &str, manifest: &[u8]) -> Result<(), UnusableObjectName> {
    let listed: crate::session::context::Manifest =
        serde_json::from_slice(manifest).unwrap_or_default();
    match listed.keys.keys().find(|key| names_host_local_key(key)) {
        Some(key) => Err(UnusableObjectName {
            session: session.to_string(),
            object: format!("ctx/{key}"),
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_takes_the_names_koto_uploads() {
        let dir = Path::new("/s/One");
        for good in [
            "koto-One.state.jsonl",
            "version.json",
            "ctx/manifest.json",
            "ctx/notes/a.md",
            "ctx/workflows/other",
            "ctx/koto/decisions/d-1",
            "archive/0a1b/koto-Earlier.state.jsonl",
            "archive/0a1b/template.json",
        ] {
            let want = Fetched::File(dir.join(good));
            assert_eq!(fetched_object("One", dir, good).unwrap(), want);
        }
        for bucket_only in [
            "template.json",
            "summary.json",
            "batch-open.json",
            "migrated.json",
            "koto/home",
            "replace-target.json",
            "replace/0a1b/record.json",
        ] {
            let got = fetched_object("One", dir, bucket_only).unwrap();
            assert_eq!(got, Fetched::BucketOnly, "{bucket_only}");
        }
    }

    #[test]
    fn a_fetch_refuses_every_other_name() {
        use crate::session::sync_stamp;
        let dir = Path::new("/s/One");
        let of_this_machine = [
            crate::session::owed::OWED_RECORD_FILE,
            sync_stamp::STAMP_FILE,
            sync_stamp::MANIFEST_FILE,
            sync_stamp::CHECK_FILE,
            sync_stamp::HOLDS_CHECK_FILE,
            sync_stamp::HOLDS_EARLIER_FILE,
            sync_stamp::SYNCED_FILE,
            sync_stamp::OWED_FILE,
            "runs/r1/status.json",
            "ctx/workflows/publish-location",
            "ctx/workflows/publish-explicit",
        ];
        let respelled = of_this_machine.map(str::to_ascii_uppercase);
        let others = [
            "",
            "ctx",
            "ctx/",
            "ctx/../up",
            "ctx/Workflows/Publish-Location",
            "anything.json",
            "koto-other.state.jsonl",
            "koto/other",
            "Version.json",
            "Summary.json",
            "archive/0a1b/other",
            "archive/0a1b/deep/template.json",
            "archive/../template.json",
            "archive/template.json",
        ];
        let respelled = respelled.iter().map(String::as_str);
        for bad in of_this_machine.into_iter().chain(others).chain(respelled) {
            let e = fetched_object("One", dir, bad).unwrap_err();
            assert_eq!((e.session.as_str(), e.object.as_str()), ("One", bad));
        }
    }

    #[test]
    fn a_fetched_manifest_lists_no_key_of_one_machine() {
        let listing = |key: &str| {
            format!(
                r#"{{"keys":{{"a":{0},"{key}":{0}}}}}"#,
                r#"{"created_at":"t","size":1,"hash":"h"}"#
            )
        };
        let check = |key: &str| refuse_host_local_entries("One", listing(key).as_bytes());
        for bad in ["workflows/publish-location", "Workflows/publish-explicit"] {
            assert_eq!(check(bad).unwrap_err().object, format!("ctx/{bad}"));
        }
        assert_eq!(check("workflows/other"), Ok(()));
    }

    #[test]
    fn a_listed_key_that_leaves_the_folder_is_refused() {
        let ctx = Path::new("/s/one/ctx");
        for good in ["a.md", "koto/decisions/d-1", "workflows/publish-location"] {
            assert_eq!(listed_path("one", ctx, good).unwrap(), ctx.join(good));
        }
        for bad in BAD.into_iter().chain(["Workflows/publish-location"]) {
            let e = listed_path("one", ctx, bad).unwrap_err();
            assert_eq!((e.session.as_str(), e.key.as_str()), ("one", bad));
            let said = e.to_string();
            assert!(said.contains("session 'one'") && said.contains("start a new one"));
            assert!(
                !said.contains("--keep") && !said.contains("replace"),
                "{said}"
            );
        }
    }

    #[test]
    fn a_display_key_is_stored_only_in_the_case_koto_uses() {
        assert!(check_stored_key("one", "workflows/publish-location").is_ok());
        assert!(check_stored_key("one", "Workflows/other").is_ok());
        let said = check_stored_key("one", "Workflows/Publish-Location")
            .unwrap_err()
            .to_string();
        assert!(said.contains("'workflows/publish-location'"), "{said}");
        assert!(said.contains("session 'one'"), "{said}");
    }

    const BAD: [&str; 10] = [
        "",
        "/abs/file",
        "../up",
        "a/../../up",
        "..",
        ".",
        "a//b",
        "a/./b",
        "a/",
        "a\\..\\b",
    ];

    #[test]
    fn a_name_that_leaves_the_folder_is_refused_with_the_session_and_object() {
        let dir = Path::new("/s/one");
        for bad in BAD {
            let e = context_path("one", &dir.join("ctx"), bad).unwrap_err();
            assert_eq!(
                (e.session.as_str(), e.object),
                ("one", format!("ctx/{bad}"))
            );
            assert!(
                object_path("one", dir, &format!("ctx/{bad}")).is_err(),
                "{bad}"
            );
            let e = object_path("one", dir, bad).unwrap_err();
            assert!(e.to_string().contains("'one'"), "{e}");
            assert_eq!(e.object, bad);
        }
    }

    #[test]
    fn every_name_koto_writes_keeps_its_path() {
        let dir = Path::new("/s/one");
        for good in [
            "koto-one.state.jsonl",
            "koto-one~2.state.jsonl",
            "version.json",
            "ctx/manifest.json",
            "ctx/koto/decisions/d-1",
            "archive/0a1b/koto-one.state.jsonl",
        ] {
            assert_eq!(object_path("one", dir, good).unwrap(), dir.join(good));
        }
        let key = "k".repeat(255);
        assert!(object_path("one", dir, &format!("ctx/{key}")).is_ok());
    }

    #[test]
    fn a_compiled_template_under_its_hash_is_refused() {
        let name = format!("{}.json", "a".repeat(64));
        assert!(object_path("one", Path::new("/s/one"), &name).is_err());
    }

    #[test]
    fn another_letter_case_of_a_name_koto_keeps_is_refused() {
        let hash = format!("{}.json", "AB".repeat(32));
        let mixed = format!("{}.Json", "ab".repeat(32));
        let dir = Path::new("/s/One");
        for bad in [
            "koto-one.state.jsonl",
            "KOTO-One.state.jsonl",
            "koto-One.State.jsonl",
            "Version.json",
            "Template.json",
            "CTX/koto/decisions/d-1",
            "Ctx/note",
            "Archive/0a1b/koto-One.state.jsonl",
            "archive/0A1B/koto-One.state.jsonl",
            "ctx/Koto/decisions/d-1",
            "ctx/KOTO/x",
            "ctx/koto/Decisions/d-1",
            "ctx/koto/Superseded-by",
            "ctx/Workflows/Publish-Location",
            "ctx/workflows/publish-Explicit",
            &hash,
            &mixed,
        ] {
            let e = object_path("One", dir, bad).unwrap_err();
            assert_eq!((e.session.as_str(), e.object.as_str()), ("One", bad));
        }
    }

    #[test]
    fn a_name_koto_takes_today_keeps_its_letter_case() {
        let dir = Path::new("/s/One");
        for good in [
            "koto-One.state.jsonl",
            "archive/0a1b/koto-One.state.jsonl",
            "archive/0a1b/koto-Earlier.state.jsonl",
            "ctx/Notes.md",
            "ctx/notes.md",
            "ctx/Manifest.json",
            "ctx/Workflows/other",
            "ctx/kotoX/Y",
            "ctx/koto/links/held-by/One",
            "ctx/koto/links/held-by/one",
        ] {
            assert_eq!(object_path("One", dir, good).unwrap(), dir.join(good));
        }
    }

    #[test]
    fn two_session_files_that_differ_only_in_case_are_refused() {
        let (a, b) = (
            "archive/0a1b/koto-One.state.jsonl",
            "archive/0a1b/koto-one.state.jsonl",
        );
        assert_eq!(refuse_case_pairs("One", [a, b]).unwrap_err().object, b);
        assert_eq!(refuse_case_pairs("One", [a, "version.json"]), Ok(()));
        let keys = ["ctx/Notes.md", "ctx/notes.md"];
        assert_eq!(refuse_case_pairs("One", keys), Ok(()));
    }
}
