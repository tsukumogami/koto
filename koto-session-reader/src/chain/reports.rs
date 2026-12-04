//! The sessions dispatched from a session, for `koto session reports` and
//! for any program that links this crate.
//!
//! A session started with `--dispatched-by NAME` records the dispatch in
//! its own context (`koto/links/dispatched-by/NAME`), and its process also
//! leaves a pointer under the dispatcher, `ctx/koto/dispatched/<child>`,
//! holding the child's session id. [`reports`] lists only the dispatcher's
//! pointers and trusts one only after the child's own header and its own
//! `dispatched-by` link agree with it. It never lists the store and never
//! writes, removes or repairs anything.
//!
//! Over every store koto writes, this read answers what koto's own read
//! answered before it moved here. A store edited by hand can differ: past
//! [`Limits::pointers_per_holder`] pointers the read is cut with
//! `request_budget`; a directory entry that can't be read counts as
//! unverified instead of failing the read; and a header, link or log the
//! chain read refuses (see [`super::succession`]) is refused here too.

use serde::Serialize;

use super::{
    is_session_name, Budget, ChainSource, Limits, LinkKind, PointerArea, ReadError, Stop,
    StoreKind, MAX_CHAIN_REQUESTS,
};

/// The version of [`Reports`]'s JSON. A new field leaves it at 1.
pub const REPORTS_READ_VERSION: u32 = 1;

/// Options for [`reports`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReportsOptions {
    /// [`Limits::pointers_per_holder`] caps the pointers listed; the
    /// default asks for [`MAX_CHAIN_REQUESTS`] objects.
    pub limits: Limits,
}

impl Default for ReportsOptions {
    fn default() -> Self {
        ReportsOptions {
            limits: Limits {
                requests: MAX_CHAIN_REQUESTS,
                ..Limits::default()
            },
        }
    }
}

/// What a session's `ctx/koto/dispatched/` area says about the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HolderState {
    /// The area is there: every dispatch to this session since it was
    /// created is recorded, so an empty list means none recorded.
    Recorded,
    /// The area isn't there, or isn't a real directory: the session
    /// predates the record.
    PredatesRecord,
}

impl HolderState {
    /// The state's name, as the JSON spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            HolderState::Recorded => "recorded",
            HolderState::PredatesRecord => "predates_record",
        }
    }
}

/// One verified report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Report {
    pub name: String,
    pub session_id: String,
    /// When the child's `dispatched-by` link was written, as written;
    /// `null` when empty.
    pub at: Option<String>,
    /// How koto wrote the link: `init`, `link`, `leg` or `anchor`.
    pub via: Option<String>,
}

/// What [`reports`] answers, and `koto session reports --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Reports {
    /// [`REPORTS_READ_VERSION`].
    pub v: u32,
    pub store: StoreKind,
    pub session: String,
    pub session_id: Option<String>,
    pub state: HolderState,
    /// Recorded, every pointer verified and nothing cut. It doesn't prove
    /// nothing is missing: a deleted pointer leaves no trace.
    pub complete: bool,
    /// Pointers that didn't verify, or entries that aren't pointers.
    pub unverified: u32,
    /// By name.
    pub reports: Vec<Report>,
    /// [`Stop::RequestBudget`] when the budget, or the pointer cap, cut the
    /// read; each report listed is one an unlimited read lists. Left out of
    /// the JSON when the read wasn't cut.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
}

/// The sessions recorded as dispatched from `name`, read through `src`.
///
/// Refuses a malformed name ([`ReadError::InvalidName`]) and a name with
/// no session ([`ReadError::UnknownName`]). A holder whose header, area or
/// pointer listing can't be read fails the read ([`ReadError::Unreadable`]);
/// a pointer that doesn't verify is counted in [`Reports::unverified`].
pub fn reports(
    src: &dyn ChainSource,
    name: &str,
    opts: ReportsOptions,
) -> Result<Reports, ReadError> {
    if !is_session_name(name) {
        return Err(ReadError::InvalidName);
    }
    let budget = Budget::new(&opts.limits);
    let holder_id = match src.header(name, &budget)? {
        Some(header) => Some(header.session_id).filter(|id| !id.is_empty()),
        None => return Err(ReadError::UnknownName(vec![name.to_string()])),
    };
    let mut read = Reports {
        v: REPORTS_READ_VERSION,
        store: src.store(),
        session: name.to_string(),
        session_id: holder_id,
        state: HolderState::PredatesRecord,
        complete: false,
        unverified: 0,
        reports: Vec::new(),
        stop: None,
    };
    if !src.area_exists(name, PointerArea::Dispatched)? {
        return Ok(read);
    }
    read.state = HolderState::Recorded;

    let listing = match src.pointers(
        name,
        PointerArea::Dispatched,
        opts.limits.pointers_per_holder,
        &budget,
    ) {
        Ok(listing) => listing,
        Err(_) if budget.spent() => {
            read.stop = Some(Stop::RequestBudget);
            return Ok(read);
        }
        Err(e) => return Err(e),
    };
    read.unverified = listing.refused;
    for pointer in &listing.pointers {
        match verify(src, name, read.session_id.as_deref(), pointer, &budget) {
            Verified::Yes(report) => read.reports.push(report),
            Verified::No => read.unverified = read.unverified.saturating_add(1),
            Verified::OverBudget => {
                read.stop = Some(Stop::RequestBudget);
                break;
            }
        }
    }
    if !listing.complete {
        read.stop = read.stop.or(Some(Stop::RequestBudget));
    }
    read.reports.sort_by(|a, b| a.name.cmp(&b.name));
    read.complete = read.unverified == 0 && read.stop.is_none();
    Ok(read)
}

enum Verified {
    Yes(Report),
    No,
    OverBudget,
}

/// A pointer counts only when the child's own header carries the id the
/// pointer records and the child holds a `dispatched-by` link, with its
/// `at`, whose body names the holder's session id: matched by id, so a
/// holder that was moved aside still verifies.
fn verify(
    src: &dyn ChainSource,
    holder: &str,
    holder_id: Option<&str>,
    pointer: &super::Pointer,
    budget: &Budget,
) -> Verified {
    let checked = (|| -> Result<Option<Report>, ReadError> {
        let child = pointer.holder.as_str();
        if child == holder {
            return Ok(None);
        }
        let Some(header) = src.header(child, budget)? else {
            return Ok(None);
        };
        let child_id = header.session_id;
        if child_id.is_empty() || child_id != pointer.holder_session_id {
            return Ok(None);
        }
        let Some(holder_id) = holder_id else {
            return Ok(None);
        };
        let peers = src.link_peers(child, LinkKind::DispatchedBy, budget)?;
        for peer in &peers.peers {
            let link = match src.dispatched_by(child, peer, budget) {
                Ok(Some(link)) => link,
                Ok(None) => continue,
                Err(_) if budget.spent() => return Err(ReadError::over_budget(child)),
                Err(_) => continue,
            };
            if link.session_id.as_deref() != Some(holder_id) {
                continue;
            }
            let Some(at) = link.at else {
                continue;
            };
            return Ok(Some(Report {
                name: child.to_string(),
                session_id: child_id,
                at: Some(at).filter(|at| !at.is_empty()),
                via: link.via,
            }));
        }
        Ok(None)
    })();
    match checked {
        Ok(Some(report)) => Verified::Yes(report),
        _ if budget.spent() => Verified::OverBudget,
        _ => Verified::No,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::{
        unsupported, DispatchedByLink, FinishedRecord, LinkRecord, PeerListing, Pointer,
        PointerListing, SessionLog,
    };
    use crate::engine::types::StateFileHeader;
    use crate::template::types::PathTemplate;
    use std::collections::HashMap;

    /// A store in memory. Each read costs what [`LocalDirSource`]'s does:
    /// one object for a header, a listing, a pointer body or a link.
    ///
    /// [`LocalDirSource`]: crate::source::LocalDirSource
    #[derive(Default)]
    struct Mem {
        headers: HashMap<String, Option<String>>,
        /// A holder's dispatched area, `None` for none: its entries, each
        /// with its body (`None` for one that won't read).
        dirs: HashMap<String, Vec<(String, Option<String>)>>,
        links: HashMap<String, Vec<DispatchedByLink>>,
    }

    fn link(to: &str, to_id: Option<&str>, at: Option<&str>, via: &str) -> DispatchedByLink {
        DispatchedByLink {
            peer: to.to_string(),
            session_id: to_id.map(str::to_string),
            at: at.map(str::to_string),
            via: Some(via.to_string()),
        }
    }

    impl Mem {
        fn session(&mut self, name: &str) {
            self.headers
                .insert(name.to_string(), Some(format!("id-{name}")));
        }

        fn holder(&mut self, name: &str) {
            self.session(name);
            self.dirs.insert(name.to_string(), Vec::new());
        }

        /// `child` is dispatched from `holder`, pointer and link both.
        fn dispatch(&mut self, holder: &str, child: &str, via: &str) {
            self.session(child);
            self.dirs
                .get_mut(holder)
                .unwrap()
                .push((child.to_string(), Some(format!("id-{child}"))));
            self.links.entry(child.to_string()).or_default().push(link(
                holder,
                Some(&format!("id-{holder}")),
                Some("2026-01-01T00:00:00Z"),
                via,
            ));
        }

        fn set_pointer(&mut self, holder: &str, child: &str, id: &str) {
            for entry in self.dirs.get_mut(holder).unwrap() {
                if entry.0 == child {
                    entry.1 = Some(id.to_string());
                }
            }
        }

        fn open(budget: &Budget, name: &str) -> Result<(), ReadError> {
            match budget.open() {
                Some(_) => Ok(()),
                None => Err(ReadError::over_budget(name)),
            }
        }
    }

    impl ChainSource for Mem {
        fn store(&self) -> StoreKind {
            StoreKind::Local
        }

        fn log(&self, name: &str, _: &Budget) -> Result<Option<SessionLog>, ReadError> {
            Err(unsupported(name))
        }

        fn link(
            &self,
            name: &str,
            _: LinkKind,
            _: &str,
            _: &Budget,
        ) -> Result<Option<LinkRecord>, ReadError> {
            Err(unsupported(name))
        }

        /// The listing the local source makes: dot-names passed by, names
        /// outside the grammar and bodies that won't read refused, sorted,
        /// cut at `max`.
        fn pointers(
            &self,
            name: &str,
            area: PointerArea,
            max: usize,
            budget: &Budget,
        ) -> Result<PointerListing, ReadError> {
            assert_eq!(area, PointerArea::Dispatched);
            Mem::open(budget, name)?;
            let mut entries: Vec<&(String, Option<String>)> = self
                .dirs
                .get(name)
                .into_iter()
                .flatten()
                .filter(|(n, _)| !n.starts_with('.'))
                .collect();
            entries.sort();
            let mut listing = PointerListing {
                complete: true,
                ..PointerListing::default()
            };
            for (n, body) in entries {
                if !is_session_name(n) {
                    listing.refused += 1;
                    continue;
                }
                if listing.pointers.len() == max {
                    listing.complete = false;
                    break;
                }
                Mem::open(budget, n)?;
                match body {
                    Some(id) => listing.pointers.push(Pointer {
                        holder: n.clone(),
                        holder_session_id: id.clone(),
                        at: None,
                    }),
                    None => listing.refused += 1,
                }
            }
            Ok(listing)
        }

        fn template(&self, name: &str, _: &str, _: &Budget) -> Result<PathTemplate, ReadError> {
            Err(unsupported(name))
        }

        fn finished(&self, name: &str, _: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
            Err(unsupported(name))
        }

        fn header(
            &self,
            name: &str,
            budget: &Budget,
        ) -> Result<Option<StateFileHeader>, ReadError> {
            Mem::open(budget, name)?;
            Ok(self.headers.get(name).map(|id| {
                serde_json::from_value(serde_json::json!({
                    "workflow": "w",
                    "template_hash": "0",
                    "created_at": "2026-01-01T00:00:00Z",
                    "session_id": id.clone().unwrap_or_default(),
                }))
                .unwrap()
            }))
        }

        fn link_peers(
            &self,
            name: &str,
            kind: LinkKind,
            budget: &Budget,
        ) -> Result<PeerListing, ReadError> {
            assert_eq!(kind, LinkKind::DispatchedBy);
            Mem::open(budget, name)?;
            let mut peers: Vec<String> = self
                .links
                .get(name)
                .into_iter()
                .flatten()
                .map(|l| l.peer.clone())
                .collect();
            peers.sort();
            Ok(PeerListing { peers, refused: 0 })
        }

        fn dispatched_by(
            &self,
            name: &str,
            peer: &str,
            budget: &Budget,
        ) -> Result<Option<DispatchedByLink>, ReadError> {
            Mem::open(budget, name)?;
            Ok(self
                .links
                .get(name)
                .and_then(|links| links.iter().find(|l| l.peer == peer))
                .cloned())
        }

        fn area_exists(&self, name: &str, area: PointerArea) -> Result<bool, ReadError> {
            assert_eq!(area, PointerArea::Dispatched);
            Ok(self.dirs.contains_key(name))
        }
    }

    fn read(mem: &Mem, name: &str) -> Result<Reports, ReadError> {
        reports(mem, name, ReportsOptions::default())
    }

    fn names(reports: &Reports) -> Vec<&str> {
        reports.reports.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn verified_children_are_listed_sorted_by_name() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "b", "init");
        mem.dispatch("d", "a", "link");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a", "b"]);
        assert_eq!(reports.state, HolderState::Recorded);
        assert!(reports.complete);
        assert_eq!(reports.unverified, 0);
        assert_eq!(reports.session_id.as_deref(), Some("id-d"));
        assert_eq!(reports.reports[0].session_id, "id-a");
        assert_eq!(reports.reports[0].via.as_deref(), Some("link"));
        assert_eq!(
            reports.reports[0].at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
    }

    #[test]
    fn a_holder_without_the_directory_predates_the_record() {
        let mut mem = Mem::default();
        mem.session("d");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.state, HolderState::PredatesRecord);
        assert!(!reports.complete);
        assert!(reports.reports.is_empty());
    }

    #[test]
    fn an_empty_recorded_holder_is_complete() {
        let mut mem = Mem::default();
        mem.holder("d");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.state, HolderState::Recorded);
        assert!(reports.complete);
        assert!(reports.reports.is_empty());
    }

    #[test]
    fn unknown_holder_is_unknown() {
        let mem = Mem::default();
        assert_eq!(
            read(&mem, "nope").unwrap_err(),
            ReadError::UnknownName(vec!["nope".to_string()])
        );
    }

    #[test]
    fn a_pointer_naming_another_id_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.set_pointer("d", "a", "forged");
        let reports = read(&mem, "d").unwrap();
        assert!(reports.reports.is_empty());
        assert_eq!(reports.unverified, 1);
        assert!(!reports.complete);
    }

    #[test]
    fn a_child_without_a_link_to_the_holder_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.links.remove("a");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
        mem.links.insert(
            "a".to_string(),
            vec![link("d", Some("another-id"), Some("t"), "init")],
        );
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
        assert!(reports.reports.is_empty());
        // A link with no `at` doesn't verify either.
        mem.links
            .insert("a".to_string(), vec![link("d", Some("id-d"), None, "init")]);
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
    }

    #[test]
    fn the_link_is_matched_by_id_not_by_its_key_name() {
        // The holder was moved aside: the link names it by its old name but
        // carries its id.
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.links.insert(
            "a".to_string(),
            vec![
                link("another", Some("id-x"), Some("t"), "link"),
                link("old-name", Some("id-d"), Some(""), "init"),
            ],
        );
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
        assert_eq!(reports.reports[0].via.as_deref(), Some("init"));
        assert_eq!(reports.reports[0].at, None, "an empty at reads null");
    }

    #[test]
    fn a_pointer_for_a_missing_session_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.headers.remove("a");
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
    }

    #[test]
    fn a_malformed_pointer_or_bad_name_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        let dir = mem.dirs.get_mut("d").unwrap();
        // Present in the directory, but no readable body.
        dir.push(("m".to_string(), None));
        // Not a session name.
        dir.push(("bad name".to_string(), Some("id-x".to_string())));
        // The holder's own name.
        dir.push(("d".to_string(), Some("id-d".to_string())));
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
        assert_eq!(reports.unverified, 3);
    }

    #[test]
    fn a_dot_named_leftover_is_skipped_and_not_counted() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.dirs
            .get_mut("d")
            .unwrap()
            .push((".koto-dispatched-tmp".to_string(), None));
        let reports = read(&mem, "d").unwrap();
        assert_eq!(names(&reports), ["a"]);
        assert_eq!(reports.unverified, 0);
        assert!(reports.complete);
    }

    #[test]
    fn a_child_without_a_header_id_is_dropped() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.headers.insert("a".to_string(), None);
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.unverified, 1);
    }

    #[test]
    fn a_holder_without_an_id_verifies_nothing() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        mem.headers.insert("d".to_string(), None);
        let reports = read(&mem, "d").unwrap();
        assert_eq!(reports.session_id, None);
        assert_eq!(reports.unverified, 1);
    }

    #[test]
    fn the_pointer_cap_and_the_budget_cut_with_request_budget() {
        let mut mem = Mem::default();
        mem.holder("d");
        for i in 0..5 {
            mem.dispatch("d", &format!("c{i}"), "init");
        }
        let mut opts = ReportsOptions::default();
        opts.limits.pointers_per_holder = 3;
        let cut = reports(&mem, "d", opts).unwrap();
        assert_eq!(names(&cut), ["c0", "c1", "c2"]);
        assert_eq!(cut.stop, Some(Stop::RequestBudget));
        assert!(!cut.complete);

        // The holder's header, the listing and five bodies, then three
        // objects a child (its header, its dispatched-by listing and one
        // link): two children fit, and the third is cut part way.
        let mut opts = ReportsOptions::default();
        opts.limits.requests = 7 + 2 * 3 + 1;
        let cut = reports(&mem, "d", opts).unwrap();
        assert_eq!(names(&cut), ["c0", "c1"]);
        assert_eq!(cut.unverified, 0);
        assert_eq!(cut.stop, Some(Stop::RequestBudget));
        assert!(!cut.complete);
        let json = serde_json::to_value(&cut).unwrap();
        assert_eq!(json["stop"], "request_budget");
    }

    #[test]
    fn the_json_keeps_its_shape() {
        let mut mem = Mem::default();
        mem.holder("d");
        mem.dispatch("d", "a", "init");
        assert_eq!(
            serde_json::to_value(read(&mem, "d").unwrap()).unwrap(),
            serde_json::json!({
                "v": 1,
                "store": "local",
                "session": "d",
                "session_id": "id-d",
                "state": "recorded",
                "complete": true,
                "unverified": 0,
                "reports": [{
                    "name": "a",
                    "session_id": "id-a",
                    "at": "2026-01-01T00:00:00Z",
                    "via": "init",
                }],
            })
        );
    }
}
