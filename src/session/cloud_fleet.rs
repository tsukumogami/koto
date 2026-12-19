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

use std::time::Duration;

use crate::session::gated::GatedBucket;
use s3::error::S3Error;

use super::{is_not_found, is_precondition_failed, without_url_userinfo, CloudBackend};
use crate::session::fleet::{names_under, shown_wait, FleetBucket, Listed};

fn list(bucket: &GatedBucket, prefix: &str) -> Result<Vec<Listed>, String> {
    let pages = bucket
        .list(prefix.to_string(), None)
        .map_err(|e| format!("listing failed: {}", without_url_userinfo(&e.to_string())))?;
    Ok(pages
        .iter()
        .flat_map(|p| p.contents.iter())
        .map(|o| Listed {
            key: o.key.clone(),
            size: o.size,
        })
        .collect())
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

fn head(bucket: &GatedBucket, key: &str) -> Result<bool, String> {
    match bucket.head_object(key) {
        Ok((_, code)) if (200..300).contains(&code) => Ok(true),
        Ok((_, 404)) => Ok(false),
        Ok((_, code)) => Err(format!("the bucket answered {code}")),
        Err(e) if is_not_found(&e) => Ok(false),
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

    fn fleet_head(&self, key: &str) -> Result<bool, String> {
        head(&self.bucket, key)
    }

    fn fleet_head_within(&self, key: &str, wait: Duration) -> Result<bool, String> {
        let bucket = self.bucket_within(wait)?;
        let key = key.to_string();
        within(wait, move || head(&bucket, &key))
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

    /// A copy of the bucket whose requests time out after `wait` (at
    /// least a millisecond), for a read asked on its own thread.
    fn bucket_within(&self, wait: Duration) -> Result<GatedBucket, String> {
        self.bucket
            .with_request_timeout(wait.max(Duration::from_millis(1)))
            .map_err(|e| format!("the request couldn't be set up: {e}"))
    }
}
