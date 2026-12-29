//! The cloud bucket as a [`ChainSource`], so `koto session workflows`
//! reads under the cloud backend what the bucket holds rather than this
//! host's mirror of it.
//!
//! The source reads one workspace prefix, the host's own. A session's log
//! is `<prefix>/<name>/koto-<name>.state.jsonl`, a link is
//! `<prefix>/<name>/ctx/koto/links/<kind>/<peer>`, and an anchor's holds
//! are listed under `<prefix>/<anchor>/ctx/koto/holds/`, where each
//! pointer is keyed `<Wp>/<W>`: the writer's workspace prefix, then the
//! workflow. Only a pointer whose `<Wp>` is the source's own prefix is
//! followed; any other entry is refused and counted, and nothing under it
//! is read.
//!
//! Every request is one [`Budget::open`]: a listing page, and each GET. A
//! GET is ranged at what is left of the budget, so an object over it is
//! refused without taking its body, and that spends the budget. A pointer
//! whose listed size is over [`MAX_OBJECT_BYTES`] is refused with no
//! request at all, since its listing already says the GET could only be
//! refused; the local source has no listed size and spends an open to
//! learn it, so only a read holding such a pointer counts one request
//! fewer here. A pointer within the cap has its size counted with
//! [`Budget::read`] before the GET. A pointer GET the bucket refuses counts
//! in `refused`, as an unreadable pointer file does locally; a log or link
//! GET it refuses fails that read, as an unreadable file does.
//!
//! Templates and finished records are the host's own files, read by the
//! mirror's [`LocalDirSource`] under the rules every local read keeps.
//! Links and pointers parse through [`LinkRecord::parse`] and
//! [`Pointer::parse`], so a body reads the same from the bucket as from a
//! directory.

use std::collections::BTreeSet;

use koto_session_reader::chain::{
    is_session_name, Budget, ChainSource, FinishedRecord, LinkKind, LinkRecord, Pointer,
    PointerArea, PointerListing, ReadError, SessionLog, StoreKind, MAX_OBJECT_BYTES,
};
use koto_session_reader::engine::persistence::parse_state_log_and_tail;
use koto_session_reader::source::{LocalDirSource, CTX_DIR, STATE_LOG_READ_CAP};
use koto_session_reader::template::types::PathTemplate;

use crate::session::continues_bucket::is_workspace_prefix;
use crate::session::hierarchy::UncheckedError;
use crate::session::state_file_name;

/// One page of a listing: each key under the prefix with its size, and
/// the token for the next page, `None` on the last.
pub struct ChainPage {
    pub objects: Vec<(String, u64)>,
    pub next: Option<String>,
}

/// The two bucket reads the chain read makes, one request each.
pub trait ChainBucket {
    /// One page of the keys under `prefix`, starting at `token` (the first
    /// page when `None`).
    fn list_page(&self, prefix: &str, token: Option<&str>) -> Result<ChainPage, UncheckedError>;
    /// The object at `key`, at most `max + 1` bytes of it, so the caller
    /// can tell one over `max` from one that fits; `None` when there is no
    /// such object.
    fn get(&self, key: &str, max: u64) -> Result<Option<Vec<u8>>, UncheckedError>;
}

/// The bucket's sessions under one workspace prefix, as a [`ChainSource`].
pub struct BucketChainSource<B> {
    bucket: B,
    prefix: String,
    host: LocalDirSource,
}

impl<B: ChainBucket> BucketChainSource<B> {
    /// The sessions under `prefix` in `bucket`. `host` is the host's own
    /// store, which the read takes templates and finished records from.
    pub fn new(bucket: B, prefix: String, host: LocalDirSource) -> Self {
        BucketChainSource {
            bucket,
            prefix,
            host,
        }
    }

    /// The object at `key`, at most `cap` bytes, or `None` when there is
    /// none; counted against `budget`, and named `rel` in an error.
    fn get_counted(
        &self,
        key: &str,
        cap: u64,
        budget: &Budget,
        rel: &str,
    ) -> Result<Option<Vec<u8>>, ReadError> {
        let Some(left) = budget.open() else {
            return Err(ReadError::over_budget(rel));
        };
        let within = cap.min(left);
        let Some(bytes) = self
            .bucket
            .get(key, within)
            .map_err(|e| unreadable(bucket_category(e), rel))?
        else {
            return Ok(None);
        };
        let len = bytes.len() as u64;
        if len > within {
            if within < cap {
                // Over what the budget had left, not over the cap.
                budget.exhaust();
                return Err(ReadError::over_budget(rel));
            }
            return Err(unreadable("over its size cap", rel));
        }
        budget.read(len);
        Ok(Some(bytes))
    }

    /// The pointer body at `key`, whose listing said it is `size` bytes.
    /// One that can't be used (over its cap, or a GET the bucket refused)
    /// is [`Body::Refused`], which the caller counts; one gone since the
    /// listing is [`Body::Gone`]. An error only when the budget ran out.
    fn pointer_body(
        &self,
        key: &str,
        size: u64,
        budget: &Budget,
        rel: &str,
    ) -> Result<Body, ReadError> {
        if size > MAX_OBJECT_BYTES {
            return Ok(Body::Refused);
        }
        let Some(left) = budget.open() else {
            return Err(ReadError::over_budget(rel));
        };
        if !budget.read(size) {
            return Err(ReadError::over_budget(rel));
        }
        let within = MAX_OBJECT_BYTES.min(left);
        let bytes = match self.bucket.get(key, within) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(Body::Gone),
            Err(_) => return Ok(Body::Refused),
        };
        let len = bytes.len() as u64;
        if len > within {
            if within < MAX_OBJECT_BYTES {
                budget.exhaust();
                return Err(ReadError::over_budget(rel));
            }
            return Ok(Body::Refused);
        }
        // The object grew since the listing: count what it grew by.
        if len > size && !budget.read(len - size) {
            return Err(ReadError::over_budget(rel));
        }
        Ok(Body::Bytes(bytes))
    }
}

/// What one pointer's GET came back with.
enum Body {
    Bytes(Vec<u8>),
    Gone,
    Refused,
}

fn unreadable(category: &str, path: &str) -> ReadError {
    ReadError::Unreadable {
        category: category.to_string(),
        path: path.to_string(),
    }
}

fn bucket_category(e: UncheckedError) -> &'static str {
    match e {
        UncheckedError::Unparseable => "the bucket's answer can't be parsed",
        _ => "the bucket can't be read",
    }
}

impl<B: ChainBucket> ChainSource for BucketChainSource<B> {
    fn store(&self) -> StoreKind {
        StoreKind::Bucket
    }

    fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError> {
        Ok(self.log_and_tail(name, budget)?.map(|(log, _)| log))
    }

    fn log_and_tail(
        &self,
        name: &str,
        budget: &Budget,
    ) -> Result<Option<(SessionLog, bool)>, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("session id is not a session name", name));
        }
        let key = format!("{}/{name}/{}", self.prefix, state_file_name(name));
        let Some(bytes) = self.get_counted(&key, STATE_LOG_READ_CAP, budget, name)? else {
            return Ok(None);
        };
        let (header, events, tail_dropped) = parse_state_log_and_tail(&bytes)
            .map_err(|_| unreadable("state log is malformed", name))?;
        Ok(Some((SessionLog { header, events }, tail_dropped)))
    }

    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<LinkRecord>, ReadError> {
        if !is_session_name(name) || !is_session_name(peer) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/koto/links/{}/{peer}", kind.as_str());
        let key = format!("{}/{rel}", self.prefix);
        let Some(bytes) = self.get_counted(&key, MAX_OBJECT_BYTES, budget, &rel)? else {
            return Ok(None);
        };
        LinkRecord::parse(&bytes)
            .map(Some)
            .ok_or_else(|| unreadable("malformed", &rel))
    }

    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
        budget: &Budget,
    ) -> Result<PointerListing, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/{}", area.key());
        let listed = format!("{}/{rel}/", self.prefix);

        let mut refused = 0u32;
        // The `max + 1` smallest names with their listed sizes, as the
        // local source keeps them, so a listing cut at the cap keeps the
        // same entries on every read.
        let mut kept: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut token: Option<String> = None;
        loop {
            // Each page is one request, the first included, whether the
            // area is there or not.
            if budget.open().is_none() {
                return Err(ReadError::over_budget(&rel));
            }
            let page = self
                .bucket
                .list_page(&listed, token.as_deref())
                .map_err(|e| unreadable(bucket_category(e), &rel))?;
            for (key, size) in page.objects {
                let entry = key.strip_prefix(&listed).unwrap_or_default();
                match self.holder_of(entry) {
                    Holder::Skip => {}
                    Holder::Refused => refused = refused.saturating_add(1),
                    Holder::Name(holder) => {
                        // A name listed twice can't be: a bucket key is
                        // unique, and every kept one carries this prefix.
                        kept.insert((holder.to_string(), size));
                        if kept.len() > max.saturating_add(1) {
                            kept.pop_last();
                        }
                    }
                }
            }
            match page.next {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        let complete = kept.len() <= max;

        let mut pointers = Vec::with_capacity(kept.len().min(max));
        for (holder, size) in kept.into_iter().take(max) {
            let key = format!("{listed}{}/{holder}", self.prefix);
            let path = format!("{rel}/{holder}");
            match self.pointer_body(&key, size, budget, &path)? {
                Body::Gone => {}
                Body::Bytes(bytes) => match Pointer::parse(&holder, &bytes) {
                    Some(pointer) => pointers.push(pointer),
                    None => refused = refused.saturating_add(1),
                },
                Body::Refused => refused = refused.saturating_add(1),
            }
        }
        Ok(PointerListing {
            pointers,
            complete,
            refused,
        })
    }

    fn template(&self, name: &str, path: &str, budget: &Budget) -> Result<PathTemplate, ReadError> {
        self.host.template(name, path, budget)
    }

    fn finished(&self, name: &str, budget: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
        self.host.finished(name, budget)
    }
}

/// What a holds entry, its key past the listed area, names.
enum Holder<'a> {
    /// A dot-name: never a session, passed by without counting, as the
    /// local source passes koto's own staging files.
    Skip,
    /// Not `<own prefix>/<session name>`.
    Refused,
    /// The workflow the pointer names.
    Name(&'a str),
}

impl<B> BucketChainSource<B> {
    fn holder_of<'a>(&self, entry: &'a str) -> Holder<'a> {
        if entry.starts_with('.') {
            return Holder::Skip;
        }
        let Some((writer, holder)) = entry.split_once('/') else {
            return Holder::Refused;
        };
        if holder.starts_with('.') {
            return Holder::Skip;
        }
        if !is_workspace_prefix(writer) || writer != self.prefix || !is_session_name(holder) {
            return Holder::Refused;
        }
        Holder::Name(holder)
    }
}

#[cfg(test)]
#[path = "chain_source/tests.rs"]
mod tests;
