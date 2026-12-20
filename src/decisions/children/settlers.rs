//! Who decides an item whose raiser may be gone, and whether they have.
//!
//! The session responsible for the raiser decides. While the raiser exists
//! its own store says who that is; once it is gone, the owner chain its
//! copy recorded does. `koto init --replace-terminal` gives a finished
//! session's name to a new one, so the chain can lead to a session that
//! never received the copy while the one that did, now `<name>_r<N>`, is
//! nobody's owner. `koto decisions inherit` and `dismiss` let that holder
//! decide when the responsible session holds no copy, and every place that
//! keeps a session for a copy releases it once the responsible session has
//! decided ([`Settlers::settled`]). Nothing is written into the holder for
//! that: its copy is released by this read.

use std::collections::BTreeMap;

use super::orphaned::{disposed, OpenCopy};
use super::{whereabouts, Decider, Holder};
use crate::decisions::read::Entry;
use crate::decisions::route::{self, Place, Responsible, Seen, StoreReads, TreeReads};
use crate::session::needed::items::responsible_name;
use crate::session::Backend;

/// The tree reads with the owner chain a copy recorded for its raiser, for
/// a raiser this host doesn't hold.
struct CopiedReads<'a> {
    inner: StoreReads<'a>,
    raiser: Place,
    /// The raiser is nowhere, so a session at its place is a later one of
    /// its name and says nothing about it.
    gone: bool,
    chain: &'a [Holder],
}

impl TreeReads for CopiedReads<'_> {
    fn read(&self, place: &Place) -> Result<Option<Seen>, String> {
        if self.gone && *place == self.raiser {
            return Ok(None);
        }
        self.inner.read(place)
    }
    fn successors(&self, place: &Place) -> Result<Vec<Place>, String> {
        self.inner.successors(place)
    }
    fn locate(&self, name: &str, near: &[Place]) -> Result<Option<Place>, String> {
        self.inner.locate(name, near)
    }
    fn superseded(&self, place: &Place) -> Result<Vec<Place>, String> {
        self.inner.superseded(place)
    }
    fn owner_chain(&self, child: &Place) -> Result<Vec<Holder>, String> {
        if *child == self.raiser {
            return Ok(self.chain.to_vec());
        }
        self.inner.owner_chain(child)
    }
    fn chain_place(&self, entry: &Holder) -> Place {
        self.inner.chain_place(entry)
    }
}

/// The session responsible for `raiser`, which this host doesn't hold:
/// `at` is where the bucket holds it, `None` once it is gone.
pub(crate) fn responsible_for_copied(
    backend: &Backend,
    raiser: &Decider,
    at: Option<&Place>,
) -> Result<Responsible, String> {
    let inner = StoreReads::new(backend);
    let place = match at {
        Some(place) => place.clone(),
        None => inner.chain_place(&Holder {
            prefix: raiser.prefix.clone(),
            name: raiser.name.clone(),
            session_id: raiser.session_id.clone(),
        }),
    };
    let reads = CopiedReads {
        inner,
        raiser: place.clone(),
        gone: at.is_none(),
        chain: &raiser.owner_chain,
    };
    route::responsible_for(&reads, &place)
}

/// The sessions responsible for the raisers of the copies one read asks
/// about, each resolved once.
#[derive(Debug, Default)]
pub(crate) struct Settlers {
    by_raiser: BTreeMap<String, Option<String>>,
}

impl Settlers {
    /// Whether the session responsible for the raiser of `copy` has
    /// inherited or dismissed it. `entries` reads one session's decision
    /// entries. Reads the store of `host` alone; a session that can't be
    /// reached or read has settled nothing, which keeps the holder.
    pub(crate) fn settled(
        &mut self,
        host: &Backend,
        copy: &OpenCopy,
        entries: &mut dyn FnMut(&str) -> Vec<Entry>,
    ) -> bool {
        let raiser = &copy.raiser;
        self.by_raiser
            .entry(raiser.session_id.clone())
            .or_insert_with(|| responsible_here(host, raiser).ok().flatten())
            .as_deref()
            .is_some_and(|name| disposed(&entries(name), &copy.identity))
    }
}

/// The name of the session responsible for `raiser`, going by the store of
/// `host`.
fn responsible_here(host: &Backend, raiser: &Decider) -> Result<Option<String>, String> {
    let here = whereabouts::here(host, &raiser.session_id)?;
    if let Some(now) = here.of(&raiser.name)? {
        return responsible_name(host, now);
    }
    Ok(match responsible_for_copied(host, raiser, None)? {
        Responsible::Reached(place) => Some(place.name),
        Responsible::Unreached { .. } => None,
    })
}
