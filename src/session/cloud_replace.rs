//! The bucket side of `koto session replace` under the cloud backend
//! (DESIGN-session-replace.md, Decisions 1 and 3): the reads, conditional
//! writes and deletes the replace engine in
//! [`crate::session::replace::cloud`] makes, and the swap of this host's
//! mirror once the successor is released.
//!
//! Everything here is one request, or a small fixed number of them, with
//! no policy of its own. The order, the checks between requests and every
//! refusal are the engine's. No log, attempt record, claim or marker is
//! written without a condition: the attempt record, the claim, the marker
//! and the successor's log are created only where nothing is, and the seal,
//! the revocation, the forward on the name's root log and the release are PUT
//! on the ETag they were read at.
//! Only parts at the successor's own place are PUT without one.

use std::path::Path;

use super::{
    is_not_found, is_precondition_failed, response_etag, without_url_userinfo, BucketRequestFailed,
    CloudBackend, S3Error,
};
use crate::session::floor::{FloorEffect, FloorUnmet, Release};
use crate::session::SessionBackend;

/// One object a listing returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedObject {
    pub key: String,
    pub size: u64,
}

/// What a conditional PUT did.
#[derive(Debug)]
pub(crate) enum PutIf {
    /// It went up; the new ETag, when the bucket gave one.
    Done(Option<String>),
    /// The condition failed: an object is already there (create-only), or
    /// the object moved since it was read (If-Match).
    Refused,
    /// The bucket doesn't support the condition (501). Nothing was written,
    /// and nothing is ever written without it.
    Unsupported,
    /// Any other failure, with the bucket's message.
    Failed(String),
}

impl super::PulledState {
    /// The log as the bucket held it.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The ETag it was read at.
    pub(crate) fn etag(&self) -> &str {
        &self.etag
    }

    /// Its last event's seq.
    pub(crate) fn last_seq(&self) -> u64 {
        self.last_seq
    }
}

impl CloudBackend {
    /// This directory's own workspace prefix.
    pub(crate) fn replace_own_prefix(&self) -> &str {
        &self.prefix
    }

    /// The store identity a session placed at `prefix` records.
    pub(crate) fn replace_store_at(
        &self,
        prefix: &str,
    ) -> Option<crate::engine::types::SessionStoreIdentity> {
        let mut store = self.store_identity()?;
        store.prefix = Some(prefix.to_string());
        Some(store)
    }

    /// Refuse when this backend may not write.
    pub(crate) fn replace_writable(&self) -> anyhow::Result<()> {
        self.refuse_if_read_only("replacing a session")
    }

    /// Every object under `prefix`, through every page.
    pub(crate) fn replace_list(&self, prefix: &str) -> anyhow::Result<Vec<ListedObject>> {
        let pages = self.bucket.list(prefix.to_string(), None).map_err(|e| {
            BucketRequestFailed::error(
                &e,
                format!(
                    "listing {prefix} failed: {}",
                    without_url_userinfo(&e.to_string())
                ),
            )
        })?;
        Ok(pages
            .iter()
            .flat_map(|p| p.contents.iter())
            .map(|o| ListedObject {
                key: o.key.clone(),
                size: o.size,
            })
            .collect())
    }

    /// Whether the bucket holds exactly `key`: one listing of it, which
    /// answers 200 whether or not it is there (see
    /// [`CloudBackend::aimed_index_complete`] for why not a GET).
    pub(crate) fn replace_listed(&self, key: &str) -> anyhow::Result<bool> {
        Ok(self.replace_list(key)?.iter().any(|o| o.key == key))
    }

    /// GET `key`; `None` when it isn't there.
    pub(crate) fn replace_get(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.get_object_if_present(key)
    }

    /// GET `key` with its ETag; `None` when it isn't there.
    pub(crate) fn replace_get_etag(&self, key: &str) -> anyhow::Result<Option<(Vec<u8>, String)>> {
        self.get_with_etag(key)
    }

    /// PUT `key` on `etag`, or only where nothing is when `etag` is `None`.
    pub(crate) fn replace_put_if(&self, key: &str, data: &[u8], etag: Option<&str>) -> PutIf {
        if let Err(e) = self.refuse_if_read_only(&format!("S3 PUT of {key}")) {
            return PutIf::Failed(format!("{e:#}"));
        }
        if etag.is_some_and(str::is_empty) {
            return PutIf::Failed(format!(
                "the bucket gave no ETag for {key}, so it can't be written conditionally"
            ));
        }
        match self.put_state_if(key, data, etag) {
            Ok(response) if (200..300).contains(&response.status_code()) => {
                PutIf::Done(response_etag(&response))
            }
            Ok(response) if response.status_code() == 412 => PutIf::Refused,
            Ok(response) if response.status_code() == 501 => PutIf::Unsupported,
            Ok(response) => PutIf::Failed(format!(
                "the PUT of {key} was answered {}",
                response.status_code()
            )),
            Err(e) if is_precondition_failed(&e) => PutIf::Refused,
            Err(S3Error::HttpFailWithBody(501, _)) => PutIf::Unsupported,
            Err(e) => PutIf::Failed(format!(
                "the PUT of {key} failed: {}",
                without_url_userinfo(&e.to_string())
            )),
        }
    }

    /// PUT `key` with no condition: a part at the successor's own place,
    /// which nothing else writes.
    pub(crate) fn replace_put(&self, key: &str, data: &[u8]) -> anyhow::Result<()> {
        self.put_object(key, data)
    }

    /// DELETE `key`; one that is already gone counts as deleted.
    pub(crate) fn replace_delete(&self, key: &str) -> anyhow::Result<()> {
        match self.delete_object(key) {
            Ok(()) => Ok(()),
            Err(e) if e.downcast_ref::<S3Error>().is_some_and(is_not_found) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The name index entry `koto-names/<name>/<prefix>`, written before the
    /// successor's first state object goes up. `Err` when the bucket is
    /// declared and refused it, as a push would fail.
    pub(crate) fn replace_index(&self, name: &str, prefix: &str) -> anyhow::Result<()> {
        self.write_entry(name, prefix).map(|_| ())
    }

    /// Whether the bucket's floor meets `required` and is in effect: the
    /// last read a replace makes before its seal.
    pub(crate) fn replace_floor(&self, required: &Release) -> Result<FloorEffect, FloorUnmet> {
        crate::session::floor::floor_effect(&self.bucket, required)
    }

    /// Make this host's mirror of `name` the successor staged at `staged`:
    /// the staged directory takes the name in one step, the old mirror, if
    /// any, is dropped, and the sync stamp records `log` at `etag`, so the
    /// next command reads the successor at its place with no extra request.
    ///
    /// The old mirror is dropped, not renamed: a renamed mirror would work
    /// out a home of its own and a cloud move-aside would delete remote
    /// prefixes for it.
    pub(crate) fn replace_adopt_mirror(
        &self,
        name: &str,
        staged: &Path,
        log: &[u8],
        etag: Option<&str>,
    ) -> anyhow::Result<()> {
        let dest = self.local.session_dir(name);
        if dest.is_dir() {
            crate::engine::atomic_fs::exchange_dirs(staged, &dest)?;
            std::fs::remove_dir_all(staged)?;
        } else {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            crate::engine::atomic_fs::atomic_rename_dir(staged, &dest)?;
        }
        self.forget_probe(name);
        self.record_synced(name, etag, log, true);
        Ok(())
    }

    /// Bring this host's mirror of the sealed source `name` up to the
    /// sealed bytes, when it has one homed at `prefix`: its next command
    /// then refuses on the local fence with no request.
    pub(crate) fn replace_adopt_sealed(
        &self,
        name: &str,
        prefix: &str,
        sealed: &[u8],
        etag: Option<&str>,
    ) {
        if self.read_local_state_bytes(name).is_none() {
            return;
        }
        if !self.home_prefix(name).is_ok_and(|h| h.prefix == prefix) {
            return;
        }
        self.forget_probe(name);
        if self.write_local_state_bytes(name, sealed).is_ok() {
            self.record_synced(name, etag, sealed, false);
        }
    }

    /// The sessions base this backend mirrors into.
    pub(crate) fn replace_base(&self) -> &Path {
        self.local.base_dir()
    }
}
