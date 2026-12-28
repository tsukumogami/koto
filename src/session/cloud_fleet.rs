//! The cloud backend's half of the fleet tree
//! ([`crate::session::fleet`]): the reads a walk makes, every key given
//! whole, and the create-only write of a children pointer.
//!
//! The pointer write is a standalone object outside the state file and the
//! manifest, as the continues back-reference is: no sync copies it and no
//! push deletes it.
//!
//! A walk's reads wait at most what the walk gives them
//! ([`FleetBucket::fleet_list_within`], [`FleetBucket::fleet_get_within`]):
//! each is asked on a thread of its own, on a copy of the bucket whose own
//! request timeout is that wait, and when no answer comes in time koto
//! stops waiting and the read fails. The request itself ends by its own
//! timeout. Never used for a write.
//!
//! [`LocalFirst`] is the same bucket for `koto decisions open`: a session
//! this host holds, and whose copy the bucket's listing confirms, is read
//! from disk, and a listing counts only when it is complete.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::session::gated::GatedBucket;
use s3::error::S3Error;

use super::{is_not_found, is_precondition_failed, without_url_userinfo, CloudBackend};
use crate::session::fleet::{names_under, shown_wait, FleetBucket, Listed, Page, Tagged};
use crate::session::sync_stamp::normalize_etag;
use crate::session::SessionBackend;
use s3::serde_types::ListBucketResult;

/// Why a listing whose last page isn't the end counts as not read.
pub(crate) const LISTING_ENDED: &str = "the listing ended before its last page";

/// The most entries S3 puts on one page of a listing.
const FULL_PAGE: usize = 1000;

/// An error unless `last`, the page a listing of `prefix` stopped at, is
/// its end. A full page that says it is the last one is checked with one
/// more request for what comes after it: a listing cut off there would
/// look the same as a complete one.
fn ends_with(bucket: &GatedBucket, prefix: &str, last: &ListBucketResult) -> Result<(), String> {
    let mut ended = !last.is_truncated;
    if ended && last.contents.len() >= FULL_PAGE {
        let after = last.contents.last().map(|o| o.key.clone());
        let (rest, _) = bucket
            .list_page(prefix.to_string(), None, None, after, Some(1))
            .map_err(|e| listing_failed(&e))?;
        ended = rest.contents.is_empty();
    }
    if ended {
        Ok(())
    } else {
        Err(LISTING_ENDED.to_string())
    }
}

/// An error unless `pages`, a listing of `prefix` the client followed as
/// far as the bucket led it, goes to the end.
pub(super) fn check_whole(
    bucket: &GatedBucket,
    prefix: &str,
    pages: &[ListBucketResult],
) -> Result<(), String> {
    match pages.last() {
        Some(last) => ends_with(bucket, prefix, last),
        None => Err(LISTING_ENDED.to_string()),
    }
}

fn listing_failed(e: &S3Error) -> String {
    format!("listing failed: {}", without_url_userinfo(&e.to_string()))
}

fn pages(bucket: &GatedBucket, prefix: &str) -> Result<Vec<ListBucketResult>, String> {
    bucket
        .list(prefix.to_string(), None)
        .map_err(|e| listing_failed(&e))
}

fn listed(pages: &[ListBucketResult]) -> Vec<Listed> {
    pages
        .iter()
        .flat_map(|p| p.contents.iter())
        .map(|o| Listed {
            key: o.key.clone(),
            size: o.size,
        })
        .collect()
}

fn list(bucket: &GatedBucket, prefix: &str) -> Result<Vec<Listed>, String> {
    Ok(listed(&pages(bucket, prefix)?))
}

/// [`list`], an error when the listing isn't complete.
fn list_whole(bucket: &GatedBucket, prefix: &str) -> Result<Vec<Listed>, String> {
    let pages = pages(bucket, prefix)?;
    check_whole(bucket, prefix, &pages)?;
    Ok(listed(&pages))
}

fn page(bucket: &GatedBucket, prefix: &str, from: Option<String>) -> Result<Page, String> {
    let (page, _) = bucket
        .list_page(prefix.to_string(), None, from, None, None)
        .map_err(|e| listing_failed(&e))?;
    if !page.is_truncated || page.next_continuation_token.is_none() {
        ends_with(bucket, prefix, &page)?;
    }
    Ok(Page {
        objects: page
            .contents
            .into_iter()
            .map(|o| Tagged {
                key: o.key,
                size: o.size,
                etag: o.e_tag.as_deref().map(normalize_etag),
            })
            .collect(),
        next: page.next_continuation_token.filter(|_| page.is_truncated),
    })
}

/// The session names under `prefix` that start with `start`. The delimiter
/// folds each session's objects into one entry, so a page holds 1,000 names
/// rather than 1,000 objects.
fn names(bucket: &GatedBucket, prefix: &str, start: &str) -> Result<Vec<String>, String> {
    let pages = bucket
        .list(format!("{prefix}/{start}"), Some("/".to_string()))
        .map_err(|e| format!("listing failed: {}", without_url_userinfo(&e.to_string())))?;
    let folded = pages
        .iter()
        .flat_map(|p| p.common_prefixes.iter().flatten())
        .map(|c| c.prefix.as_str());
    let whole = pages
        .iter()
        .flat_map(|p| p.contents.iter())
        .map(|o| o.key.as_str());
    Ok(names_under(prefix, folded.chain(whole)))
}

fn get(bucket: &GatedBucket, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    // A ranged GET, so no read takes more than one byte past `max`
    // whatever the object's size; the caller refuses what is over.
    match bucket.get_object_range(key, 0, Some(max as u64)) {
        Ok(r) => match r.status_code() {
            200 | 206 => Ok(Some(r.bytes().to_vec())),
            404 => Ok(None),
            // A range over an empty object.
            416 => Ok(Some(Vec::new())),
            code => Err(format!("the bucket answered {code}")),
        },
        Err(e) if is_not_found(&e) => Ok(None),
        Err(S3Error::HttpFailWithBody(416, _)) => Ok(Some(Vec::new())),
        Err(e) => Err(without_url_userinfo(&e.to_string())),
    }
}

/// Ask `request` on a thread of its own and wait at most `wait` for its
/// answer. A request koto stopped waiting for ends by its bucket's own
/// timeout.
fn within<T: Send + 'static>(
    wait: Duration,
    request: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if wait.is_zero() {
        return Err("no time was left to ask".to_string());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("koto-fleet-request".to_string())
        .spawn(move || {
            let _ = tx.send(request());
        })
        .map_err(|e| format!("the request couldn't be started: {e}"))?;
    match rx.recv_timeout(wait) {
        Ok(answer) => answer,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "no answer within {}; koto stopped waiting",
            shown_wait(wait)
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("the request ended without an answer".to_string())
        }
    }
}

impl FleetBucket for CloudBackend {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        list(&self.bucket, prefix)
    }

    fn fleet_get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
        get(&self.bucket, key, max)
    }

    fn fleet_create(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        self.refuse_if_read_only("writing a children pointer")
            .map_err(|e| e.to_string())?;
        match self.put_state_if(key, bytes, None) {
            Ok(r) if (200..300).contains(&r.status_code()) => Ok(true),
            Ok(r) => Err(format!("PUT {key} answered {}", r.status_code())),
            Err(e) if is_precondition_failed(&e) => Ok(false),
            Err(e) => Err(format!(
                "PUT {key} failed: {}",
                without_url_userinfo(&e.to_string())
            )),
        }
    }

    fn fleet_list_within(&self, prefix: &str, wait: Duration) -> Result<Vec<Listed>, String> {
        let bucket = self.bucket_within(wait)?;
        let prefix = prefix.to_string();
        within(wait, move || list(&bucket, &prefix))
    }

    fn fleet_names_within(
        &self,
        prefix: &str,
        start: &str,
        wait: Duration,
    ) -> Result<Vec<String>, String> {
        let bucket = self.bucket_within(wait)?;
        let (prefix, start) = (prefix.to_string(), start.to_string());
        within(wait, move || names(&bucket, &prefix, &start))
    }

    fn fleet_get_within(
        &self,
        key: &str,
        max: usize,
        wait: Duration,
    ) -> Result<Option<Vec<u8>>, String> {
        let bucket = self.bucket_within(wait)?;
        let key = key.to_string();
        within(wait, move || get(&bucket, &key, max))
    }
}

impl CloudBackend {
    /// [`FleetBucket::fleet_create`], once this host has confirmed the
    /// bucket refuses a second create-only put of one object (the probe
    /// decisions share), so a bucket that would overwrite is never written
    /// to.
    pub(crate) fn fleet_create_checked(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        self.probe_conditional_puts().map_err(|e| e.to_string())?;
        self.fleet_create(key, bytes)
    }

    /// The objects under `prefix`, asked for at most `wait`; an error when
    /// the listing isn't complete.
    pub(crate) fn list_whole_within(
        &self,
        prefix: &str,
        wait: Duration,
    ) -> Result<Vec<Listed>, String> {
        let bucket = self.bucket_within(wait)?;
        let prefix = prefix.to_string();
        within(wait, move || list_whole(&bucket, &prefix))
    }

    /// The name of the bucket this backend uses.
    pub(crate) fn bucket_name(&self) -> String {
        self.bucket.name()
    }

    /// A copy of the bucket whose requests time out after `wait` (at
    /// least a millisecond), for a read asked on its own thread.
    fn bucket_within(&self, wait: Duration) -> Result<GatedBucket, String> {
        self.bucket
            .with_request_timeout(wait.max(Duration::from_millis(1)))
            .map_err(|e| format!("the request couldn't be set up: {e}"))
    }
}

/// The bucket as `koto decisions open` reads it. Every answer is what the
/// bucket holds: an object is taken from this host's disk only when the
/// session's listing gives the size and the ETag of the copy there.
pub(crate) struct LocalFirst<'a> {
    cloud: &'a CloudBackend,
    machine: String,
    /// The sessions whose copy here is confirmed, by `<prefix>/<name>/`.
    confirmed: Mutex<BTreeMap<String, Arc<Confirmed>>>,
}

/// A session whose copy on this host its listing confirmed.
struct Confirmed {
    ctx: PathBuf,
    /// Every object the bucket holds of it, by key.
    listed: BTreeMap<String, Tagged>,
    /// This host's decision records, by key. Only their sizes were compared
    /// with the listing: read them through [`Confirmed::bytes`], which
    /// checks the hash.
    records: BTreeMap<String, Vec<u8>>,
}

/// The `<prefix>/<name>/` that `key` lies under, and the rest of it.
fn session_root(key: &str) -> Option<(&str, &str)> {
    let name = key.find('/')? + 1;
    let end = name + key[name..].find('/')? + 1;
    Some(key.split_at(end))
}

impl Confirmed {
    /// This host's bytes of `key`, when they are the ones listed.
    fn bytes(&self, key: &str, listed: &Tagged) -> Option<Vec<u8>> {
        let bytes = match self.records.get(key) {
            Some(bytes) => bytes.clone(),
            None => {
                let rest = session_root(key)?.1.strip_prefix("ctx/")?;
                let path = crate::decisions::store::key_path(&self.ctx, rest);
                crate::decisions::store::read_file(&path).ok()?
            }
        };
        let hash = format!("{:x}", md5::compute(&bytes));
        (bytes.len() as u64 == listed.size && listed.etag.as_deref() == Some(hash.as_str()))
            .then_some(bytes)
    }
}

impl<'a> LocalFirst<'a> {
    pub(crate) fn new(cloud: &'a CloudBackend, machine: &str) -> Self {
        LocalFirst {
            cloud,
            machine: machine.to_string(),
            confirmed: Mutex::default(),
        }
    }

    fn confirmed(&self, key: &str) -> Option<Arc<Confirmed>> {
        let (root, _) = session_root(key)?;
        let confirmed = self.confirmed.lock();
        confirmed
            .unwrap_or_else(PoisonError::into_inner)
            .get(root)
            .cloned()
    }

    /// The objects under `prefix`, when it lies in a confirmed session.
    fn listed_here(&self, prefix: &str) -> Option<Vec<Listed>> {
        let session = self.confirmed(prefix)?;
        let under = session
            .listed
            .values()
            .filter(|o| o.key.starts_with(prefix));
        Some(
            under
                .map(|o| Listed {
                    key: o.key.clone(),
                    size: o.size,
                })
                .collect(),
        )
    }

    /// What the bucket holds at `key`, when a confirmed session answers it
    /// without a request.
    fn read_here(&self, key: &str, max: usize) -> Option<Option<Vec<u8>>> {
        let session = self.confirmed(key)?;
        let Some(listed) = session.listed.get(key) else {
            return Some(None);
        };
        let mut bytes = session.bytes(key, listed)?;
        bytes.truncate(max.saturating_add(1));
        Some(Some(bytes))
    }
}

impl FleetBucket for LocalFirst<'_> {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        match self.listed_here(prefix) {
            Some(listed) => Ok(listed),
            None => list_whole(&self.cloud.bucket, prefix),
        }
    }

    fn fleet_get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
        match self.read_here(key, max) {
            Some(found) => Ok(found),
            None => self.cloud.fleet_get(key, max),
        }
    }

    fn fleet_create(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        self.cloud.fleet_create(key, bytes)
    }

    fn fleet_list_within(&self, prefix: &str, wait: Duration) -> Result<Vec<Listed>, String> {
        if let Some(listed) = self.listed_here(prefix) {
            return Ok(listed);
        }
        let bucket = self.cloud.bucket_within(wait)?;
        let prefix = prefix.to_string();
        within(wait, move || list_whole(&bucket, &prefix))
    }

    fn fleet_get_within(
        &self,
        key: &str,
        max: usize,
        wait: Duration,
    ) -> Result<Option<Vec<u8>>, String> {
        match self.read_here(key, max) {
            Some(found) => Ok(found),
            None => self.cloud.fleet_get_within(key, max, wait),
        }
    }

    fn fleet_page_within(
        &self,
        prefix: &str,
        from: Option<&str>,
        wait: Duration,
    ) -> Result<Page, String> {
        let bucket = self.cloud.bucket_within(wait)?;
        let (prefix, from) = (prefix.to_string(), from.map(str::to_string));
        within(wait, move || page(&bucket, &prefix, from))
    }

    fn held_here(&self, prefix: &str, name: &str) -> Option<&str> {
        let state = self.cloud.local.session_dir(name);
        let state = state.join(crate::session::state_file_name(name));
        (self.cloud.holds_at(prefix, name) && state.is_file()).then_some(self.machine.as_str())
    }

    /// The copy is current only when the listing's ETag of the state file is
    /// the one this host last synced and the local file is as long as the
    /// listing says and is the file that was synced, and when the listing
    /// and this host have the same decision records, each of one size. A
    /// session the listing shows to have moved is never current here.
    fn confirm_here(&self, prefix: &str, name: &str, listed: Vec<Tagged>) -> Option<Vec<u8>> {
        let root = format!("{prefix}/{name}/");
        let listed: BTreeMap<String, Tagged> =
            listed.into_iter().map(|o| (o.key.clone(), o)).collect();
        let file = crate::session::state_file_name(name);
        // A session whose home is elsewhere now.
        let moved = [
            self.cloud.marker_key(name),
            format!("{root}{}", super::HOME_POINTER),
        ];
        if moved.iter().any(|key| listed.contains_key(key)) {
            return None;
        }
        let state = listed.get(&format!("{root}{file}"))?;
        let stamp = self.cloud.stamp(name)?;
        let synced = stamp.state_etag.as_deref().map(normalize_etag);
        if synced.as_deref().unwrap_or_default().is_empty() || synced != state.etag {
            return None;
        }
        let log = std::fs::read(self.cloud.local.session_dir(name).join(file)).ok()?;
        if log.len() as u64 != state.size || !stamp.matches(&log) {
            return None;
        }

        let ctx = self.cloud.local.ctx_path(name);
        let here = crate::decisions::store::list_local(&ctx);
        if here.problem.is_some() {
            return None;
        }
        let mut records = BTreeMap::new();
        for found in here.found {
            let key = format!("{root}ctx/{}", found.area.key(&found.name));
            let bytes = found.bytes?.ok()?;
            if listed.get(&key)?.size != bytes.len() as u64 {
                return None;
            }
            records.insert(key, bytes);
        }
        let mut areas = crate::decisions::AREAS
            .iter()
            .map(|area| format!("{root}ctx/{area}/"));
        if areas.any(|area| {
            let mut under = listed.keys().filter(|k| k.starts_with(&area));
            under.any(|k| !records.contains_key(k))
        }) {
            return None;
        }
        let session = Confirmed {
            ctx,
            listed,
            records,
        };
        self.confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root, Arc::new(session));
        Some(log)
    }

    fn same_version_here(&self, prefix: &str, name: &str) -> bool {
        let key = format!("{prefix}/{name}/version.json");
        let Some(session) = self.confirmed(&key) else {
            return false;
        };
        let Some(listed) = session.listed.get(&key) else {
            return true;
        };
        std::fs::read(self.cloud.local_version_path(name)).is_ok_and(|here| {
            let hash = format!("{:x}", md5::compute(&here));
            listed.etag.as_deref() == Some(hash.as_str())
        })
    }
}
