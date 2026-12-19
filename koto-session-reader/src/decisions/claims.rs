//! Who holds a session id another session absorbed (DESIGN-session-replace.md,
//! Security Considerations).
//!
//! A replace's successor lists the ids it absorbed in its header. That list
//! is a claim, and these rules say when the claim is used:
//!
//! - A session's header id always beats an absorbed claim to the same id.
//! - An absorbed claim is used only when the original session is gone, or
//!   when the original's log holds a replaced seal whose `by_session_id` is
//!   the claimant and whose package digest matches the claim's entry.
//! - When two claims to an id whose original is gone can't be told apart,
//!   both are reported and neither is mapped.

use std::collections::BTreeMap;

use crate::engine::persistence::SupersedeFence;
use crate::engine::types::AbsorbedSession;

/// One session as the claim rules see it: its name, its header's id, the
/// ids its header absorbed, and its log's fence.
#[derive(Debug, Clone, Copy)]
pub struct Claimant<'a> {
    pub name: &'a str,
    pub header_id: &'a str,
    pub absorbed: &'a [AbsorbedSession],
    pub fence: Option<&'a SupersedeFence>,
}

/// Who an absorbed id maps to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdClaim {
    /// The one session whose claim stands.
    Held(String),
    /// Two or more claims that can't be told apart, by name; none is used.
    Ambiguous(Vec<String>),
}

/// Every absorbed id among `sessions`, mapped to the session whose claim
/// stands under the rules above. An id no session absorbed isn't in the
/// map, and neither is one whose original still holds it unsealed.
pub fn resolve(sessions: &[Claimant<'_>]) -> BTreeMap<String, IdClaim> {
    let mut by_id: BTreeMap<&str, Vec<(&Claimant<'_>, &AbsorbedSession)>> = BTreeMap::new();
    for c in sessions {
        for a in c.absorbed {
            if a.session_id.is_empty() || a.session_id == c.header_id {
                continue;
            }
            by_id.entry(a.session_id.as_str()).or_default().push((c, a));
        }
    }
    let mut out = BTreeMap::new();
    for (id, claims) in by_id {
        let originals: Vec<&Claimant<'_>> = sessions.iter().filter(|s| s.header_id == id).collect();
        let standing: Vec<&str> = if originals.is_empty() {
            claims.iter().map(|(c, _)| c.name).collect()
        } else {
            // Every session still carrying the id in its header must be a
            // sealed source handing it to this very claimant.
            claims
                .iter()
                .filter(|(c, a)| {
                    originals
                        .iter()
                        .all(|o| o.fence.is_some_and(|f| sealed_for(f, c.header_id, a)))
                })
                .map(|(c, _)| c.name)
                .collect()
        };
        let mut names: Vec<String> = standing.iter().map(|s| s.to_string()).collect();
        names.sort();
        names.dedup();
        match names.len() {
            0 => {}
            1 => {
                out.insert(id.to_string(), IdClaim::Held(names.remove(0)));
            }
            _ => {
                out.insert(id.to_string(), IdClaim::Ambiguous(names));
            }
        }
    }
    out
}

/// [`resolve`] over the state logs of `names`, as `state_file` places
/// them: every header is read, and a log's fence only when its header id
/// is one some session absorbed, so a store with no replace reads nothing
/// past the headers. `opened` is told each log that was read.
pub fn resolve_logs(
    names: &[String],
    state_file: impl Fn(&str) -> std::path::PathBuf,
    opened: impl Fn(&std::path::Path),
) -> BTreeMap<String, IdClaim> {
    let headers: Vec<(
        &String,
        std::path::PathBuf,
        crate::engine::types::StateFileHeader,
    )> = names
        .iter()
        .filter_map(|n| {
            let path = state_file(n);
            let header = crate::engine::persistence::read_header(&path).ok()?;
            opened(&path);
            Some((n, path, header))
        })
        .collect();
    let absorbed: std::collections::BTreeSet<&str> = headers
        .iter()
        .flat_map(|(_, _, h)| h.absorbed.iter().map(|a| a.session_id.as_str()))
        .collect();
    if absorbed.is_empty() {
        return BTreeMap::new();
    }
    let fences: Vec<Option<SupersedeFence>> = headers
        .iter()
        .map(|(_, path, h)| {
            absorbed
                .contains(h.session_id.as_str())
                .then(|| crate::engine::persistence::read_fence(path).ok().flatten())
                .flatten()
        })
        .collect();
    let claimants: Vec<Claimant<'_>> = headers
        .iter()
        .zip(&fences)
        .map(|((n, _, h), f)| Claimant {
            name: n.as_str(),
            header_id: h.session_id.as_str(),
            absorbed: &h.absorbed,
            fence: f.as_ref(),
        })
        .collect();
    resolve(&claimants)
}

/// Whether `fence` is a replace seal naming `claimant` as its successor,
/// with the package digest the claim's entry carries.
fn sealed_for(fence: &SupersedeFence, claimant: &str, entry: &AbsorbedSession) -> bool {
    fence.is_replace_seal()
        && fence.by_session_id == claimant
        && fence.package.is_some()
        && fence.package == entry.package
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{SessionPlace, ABSORBED_KIND_REPLACED};

    fn entry(name: &str, id: &str, package: &str) -> AbsorbedSession {
        AbsorbedSession {
            name: name.to_string(),
            session_id: id.to_string(),
            kind: ABSORBED_KIND_REPLACED.to_string(),
            store: None,
            from: String::new(),
            until: String::new(),
            through_seq: 0,
            held_by: None,
            replaced_by: None,
            package: Some(package.to_string()),
        }
    }

    fn seal(by_id: &str, package: &str) -> SupersedeFence {
        SupersedeFence {
            by: "n".to_string(),
            by_session_id: by_id.to_string(),
            actor: Default::default(),
            at: String::new(),
            replaced: true,
            place: Some(SessionPlace {
                prefix: "p".to_string(),
                name: "n".to_string(),
            }),
            root: None,
            attempt: None,
            package: Some(package.to_string()),
        }
    }

    #[test]
    fn a_claim_whose_original_is_gone_is_held() {
        let absorbed = [entry("n", "s0", "d")];
        let got = resolve(&[Claimant {
            name: "n",
            header_id: "s1",
            absorbed: &absorbed,
            fence: None,
        }]);
        assert_eq!(got.get("s0"), Some(&IdClaim::Held("n".to_string())));
    }

    #[test]
    fn a_live_header_beats_an_absorbed_claim() {
        let absorbed = [entry("n", "s0", "d")];
        let got = resolve(&[
            Claimant {
                name: "forger",
                header_id: "s9",
                absorbed: &absorbed,
                fence: None,
            },
            Claimant {
                name: "n",
                header_id: "s0",
                absorbed: &[],
                fence: None,
            },
        ]);
        assert_eq!(got.get("s0"), None);
    }

    #[test]
    fn a_sealed_original_hands_its_id_to_the_successor_it_names() {
        let absorbed = [entry("n", "s0", "d")];
        let sealed = seal("s1", "d");
        let got = resolve(&[
            Claimant {
                name: "n",
                header_id: "s1",
                absorbed: &absorbed,
                fence: None,
            },
            Claimant {
                name: "n_r1",
                header_id: "s0",
                absorbed: &[],
                fence: Some(&sealed),
            },
        ]);
        assert_eq!(got.get("s0"), Some(&IdClaim::Held("n".to_string())));
    }

    #[test]
    fn a_seal_for_another_claimant_or_package_hands_nothing() {
        let absorbed = [entry("n", "s0", "d")];
        for sealed in [seal("s7", "d"), seal("s1", "other")] {
            let got = resolve(&[
                Claimant {
                    name: "n",
                    header_id: "s1",
                    absorbed: &absorbed,
                    fence: None,
                },
                Claimant {
                    name: "n_r1",
                    header_id: "s0",
                    absorbed: &[],
                    fence: Some(&sealed),
                },
            ]);
            assert_eq!(got.get("s0"), None, "{sealed:?}");
        }
    }

    #[test]
    fn two_claims_to_a_gone_id_map_neither() {
        let a = [entry("n", "s0", "d")];
        let b = [entry("n", "s0", "d")];
        let got = resolve(&[
            Claimant {
                name: "n",
                header_id: "s1",
                absorbed: &a,
                fence: None,
            },
            Claimant {
                name: "m",
                header_id: "s2",
                absorbed: &b,
                fence: None,
            },
        ]);
        assert_eq!(
            got.get("s0"),
            Some(&IdClaim::Ambiguous(vec!["m".to_string(), "n".to_string()]))
        );
    }
}
