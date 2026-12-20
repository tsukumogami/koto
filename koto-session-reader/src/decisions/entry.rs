//! A session's decision areas as a listing found them, and the integrity
//! checks a read applies to that listing. Listing the areas on disk or in
//! a bucket stays with the caller: koto's store and the reader's
//! `session_questions` each build a [`Listing`] their own way.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::body::DecisionBody;
use super::{is_decision_id, AIMED_AREA, COPIES_AREA, DECISIONS_AREA};

/// Where a decision file sits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    Decisions,
    /// `koto/aimed/<target-session-id>/`.
    Aimed(String),
    /// `koto/copies/<recorder-session-id>/`: an entry another session
    /// recorded aimed at an id this one absorbed.
    Copies(String),
}

impl Area {
    /// The context key of decision `id` in this area.
    pub fn key(&self, id: &str) -> String {
        match self {
            Area::Decisions => format!("{DECISIONS_AREA}/{id}"),
            Area::Aimed(target) => format!("{AIMED_AREA}/{target}/{id}"),
            Area::Copies(recorder) => format!("{COPIES_AREA}/{recorder}/{id}"),
        }
    }

    /// The area a context key lies in, and the file name in it, or `None`
    /// for a key outside both areas or one nested deeper than they nest.
    pub fn of_key(key: &str) -> Option<(Area, String)> {
        if let Some(name) = key.strip_prefix(&format!("{DECISIONS_AREA}/")) {
            return (!name.contains('/')).then(|| (Area::Decisions, name.to_string()));
        }
        if let Some(rest) = key.strip_prefix(&format!("{COPIES_AREA}/")) {
            let (recorder, name) = rest.split_once('/')?;
            return (!name.contains('/'))
                .then(|| (Area::Copies(recorder.to_string()), name.to_string()));
        }
        let rest = key.strip_prefix(&format!("{AIMED_AREA}/"))?;
        let (target, name) = rest.split_once('/')?;
        (!name.contains('/')).then(|| (Area::Aimed(target.to_string()), name.to_string()))
    }
}

/// One file found in a session's areas, read or not.
#[derive(Debug, Clone)]
pub struct Found {
    pub area: Area,
    /// The file name, which is the decision id when it is well formed.
    pub name: String,
    /// Its bytes, or why they couldn't be read; `None` for a file the
    /// listing didn't read.
    pub bytes: Option<Result<Vec<u8>, String>>,
}

/// What a session's areas hold. `problem` is set when the areas as a whole
/// can't be trusted (an area root that is a symlink or not a directory, an
/// area over its entry limit, a non-empty `koto/packs/`); the session then
/// reads as unreadable whatever `found` holds.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub found: Vec<Found>,
    pub problem: Option<String>,
}

impl Listing {
    /// The well-formed ids in both areas.
    pub fn ids(&self) -> Vec<String> {
        self.found
            .iter()
            .filter(|f| is_decision_id(&f.name))
            .map(|f| f.name.clone())
            .collect()
    }
}

/// Whether `id` can name a `koto/aimed/<id>/` directory: a header session
/// id (a UUID today) is 1 to 128 characters from `A-Z a-z 0-9 . _ ~ -`,
/// not starting with `.`, so it is one path component that can't climb.
pub fn is_target_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

/// The directory a context key's file sits at in `ctx_dir`.
pub fn key_path(ctx_dir: &Path, key: &str) -> PathBuf {
    key.split('/').fold(ctx_dir.to_path_buf(), |p, c| p.join(c))
}

/// A decision's status as its body alone shows it, before any reversal
/// is applied.
fn status_of(body: &DecisionBody) -> &'static str {
    if body.kind == "refused" {
        "refused"
    } else {
        "in-effect"
    }
}

/// One entry a read found: a readable decision, or something unreadable.
/// The `reason` code an unreadable entry lists with: the file failed one of
/// the integrity checks [`read_session`] makes, which `detail` names.
pub const UNREADABLE_REASON: &str = "integrity";

/// The `reason` code a replaced session's areas list with: not damage, but
/// a session `koto session replace` sealed, whose decisions its successor
/// holds now. `detail` names the successor where koto can read it.
pub const REPLACED_REASON: &str = "replaced";

/// Whether an unreadable entry's detail is a replaced session's.
fn is_replaced_detail(detail: &str) -> bool {
    detail.starts_with(super::REPLACED_DETAIL_PREFIX)
}

#[derive(Debug, Clone)]
pub enum Entry {
    Decision(Box<DecisionBody>),
    Unreadable {
        session: String,
        id: Option<String>,
        reason: String,
    },
}

impl Entry {
    pub fn to_json(&self) -> Value {
        match self {
            Entry::Decision(body) => json!({
                "session": body.session.name,
                "id": body.id,
                "status": status_of(body),
                "decision": body,
            }),
            Entry::Unreadable {
                session,
                id,
                reason,
            } => json!({
                "session": session,
                "id": id,
                "status": "unreadable",
                // `reason` is a code on every entry; what failed is in
                // `detail`.
                "reason": if is_replaced_detail(reason) {
                    REPLACED_REASON
                } else {
                    UNREADABLE_REASON
                },
                "detail": reason,
            }),
        }
    }
}

/// The ids a session holds as its own (DESIGN-session-replace.md,
/// Decision 2): its header's id, every `(name, session id)` pair its
/// header's `absorbed` list names, and the id its copy was imported from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnIds {
    pub header: Option<String>,
    /// `(name, session id)`, oldest first.
    pub absorbed: Vec<(String, String)>,
    pub imported: Option<String>,
}

impl OwnIds {
    /// Whether `(name, id)` is an absorbed pair. The header id always beats
    /// an absorbed claim to the same id, so a pair naming the header's own
    /// id isn't one.
    fn absorbs(&self, name: &str, id: &str) -> bool {
        self.header.as_deref() != Some(id)
            && self.absorbed.iter().any(|(n, i)| n == name && i == id)
    }

    /// Whether `id` is the header's id or an absorbed one.
    fn holds(&self, id: &str) -> bool {
        self.header.as_deref() == Some(id) || self.absorbed.iter().any(|(_, i)| i == id)
    }
}

/// Read the entries a listing found, as the session `own` names. `own` is
/// asked only when the listing holds an entry, so an empty listing never
/// reaches the bucket for the session's ids (koto#841). A body is the session's
/// own when it carries the session's header id, whatever name it was recorded
/// under, an absorbed pair, or the id its copy was imported from. With no
/// header id to compare, it must name the session. An entry in
/// `koto/copies/<r>/` must be an aimed kind recorded by session id `r` and
/// aimed at one of the session's own ids.
pub fn read_listed_owned(
    session: &str,
    listing: Listing,
    own: impl FnOnce() -> OwnIds,
) -> Vec<Entry> {
    let unreadable = |id: Option<String>, reason: String| Entry::Unreadable {
        session: session.to_string(),
        id,
        reason,
    };
    if let Some(problem) = listing.problem {
        return vec![unreadable(None, problem)];
    }
    if listing.found.is_empty() {
        return Vec::new();
    }
    let own = own();
    let own_id = own.header.clone();
    let imported_id = own.imported.clone();

    // A copied record keeps the id its recorder gave it, so ids in
    // `koto/copies/` are compared within their recorder's directory only.
    let mut seen_in: std::collections::BTreeMap<String, Vec<Area>> = Default::default();
    for f in listing
        .found
        .iter()
        .filter(|f| !matches!(f.area, Area::Copies(_)))
    {
        seen_in
            .entry(f.name.clone())
            .or_default()
            .push(f.area.clone());
    }

    let mut out = Vec::new();
    for f in listing.found {
        let Some(bytes) = f.bytes else { continue };
        if !is_decision_id(&f.name) {
            out.push(unreadable(
                None,
                format!(
                    "'{}' in {:?} isn't a decision id",
                    sanitize(&f.name),
                    f.area
                ),
            ));
            continue;
        }
        if !matches!(f.area, Area::Copies(_))
            && seen_in.get(&f.name).is_some_and(|areas| areas.len() > 1)
        {
            if seen_in[&f.name].first() == Some(&f.area) {
                out.push(unreadable(
                    Some(f.name.clone()),
                    "the id appears in more than one area".to_string(),
                ));
            }
            continue;
        }
        let checked = bytes
            .and_then(|bytes| DecisionBody::parse(&bytes))
            .and_then(|body| {
                if body.id != f.name {
                    return Err("the body's id isn't its file name".to_string());
                }
                if let Area::Copies(recorder) = &f.area {
                    // Another session's record, copied in by a replace: it
                    // keeps its recorder's name and id, and must be aimed
                    // at an id this session holds.
                    if body.session.id != *recorder {
                        return Err(
                            "a copied entry's session id isn't the directory it is filed under"
                                .to_string(),
                        );
                    }
                    if !matches!(
                        body.kind.as_str(),
                        "reverse"
                            | "answer"
                            | "readdress"
                            | "carried"
                            | "moot"
                            | "settled-on-intent"
                    ) {
                        return Err("a copied entry isn't an aimed decision".to_string());
                    }
                    if body.target.as_ref().is_none_or(|t| !own.holds(&t.id)) {
                        return Err(
                            "a copied entry isn't aimed at an id this session holds".to_string()
                        );
                    }
                    return Ok(body);
                }
                // A body an import carried names the source session.
                let carried = imported_id.as_deref() == Some(body.session.id.as_str());
                // A body a replace carried names an absorbed pair.
                let absorbed = own.absorbs(&body.session.name, &body.session.id);
                // Otherwise the session id decides. A session moved aside
                // keeps its id under a new name, and its decisions keep the
                // name they were recorded under, so the name is compared
                // only when the session's own id can't be read.
                if !carried && !absorbed {
                    match own_id.as_deref() {
                        Some(id) if id != body.session.id => {
                            return Err("the body's session id isn't the session's".to_string());
                        }
                        None if body.session.name != session => {
                            return Err("the body names another session".to_string());
                        }
                        _ => {}
                    }
                }
                match &f.area {
                    Area::Copies(_) => unreachable!("copied entries return above"),
                    Area::Aimed(target) => {
                        let what = match body.kind.as_str() {
                            "reverse" => "reversal",
                            "answer" => "answer",
                            "readdress" => "pass-up",
                            "carried" | "moot" | "settled-on-intent" => "lifecycle entry",
                            _ => {
                                return Err("an aimed decision is neither a reversal, an \
                                            answer, a pass-up nor a lifecycle entry"
                                    .to_string())
                            }
                        };
                        if body.target.as_ref().is_none_or(|t| &t.id != target) {
                            return Err(format!(
                                "the {what}'s target isn't the session it is filed under"
                            ));
                        }
                    }
                    Area::Decisions if body.kind == "reverse" => {
                        return Err("a reversal sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "answer" => {
                        return Err("an answer sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "readdress" => {
                        return Err("a pass-up sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions
                        if super::body::LIFECYCLE_KINDS.contains(&body.kind.as_str()) =>
                    {
                        return Err("a lifecycle entry sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions => {}
                }
                Ok(body)
            });
        match checked {
            Ok(body) => out.push(Entry::Decision(Box::new(body))),
            Err(reason) => out.push(unreadable(Some(f.name.clone()), reason)),
        }
    }
    out
}

/// Strip control and terminal escape characters from text read from a
/// session, for an error message.
fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(64).collect()
}

#[cfg(test)]
mod replaced_detail_tests {
    use super::is_replaced_detail;

    #[test]
    fn the_replaced_problem_reads_as_a_replaced_detail() {
        assert!(is_replaced_detail(super::super::REPLACED_PROBLEM));
        assert!(!is_replaced_detail("the file's id doesn't match its key"));
    }
}
