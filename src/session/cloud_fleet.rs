//! The cloud backend's half of the fleet tree
//! ([`crate::session::fleet`]): the reads a walk makes, every key given
//! whole, and the create-only write of a children pointer.
//!
//! The pointer write is a standalone object outside the state file and the
//! manifest, as the continues back-reference is: no sync copies it and no
//! push deletes it.

use s3::error::S3Error;

use super::{is_not_found, is_precondition_failed, without_url_userinfo, CloudBackend};
use crate::session::fleet::{FleetBucket, Listed};

impl FleetBucket for CloudBackend {
    fn fleet_list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        let pages = self
            .bucket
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

    fn fleet_get(&self, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
        // A ranged GET, so no read takes more than one byte past `max`
        // whatever the object's size; the caller refuses what is over.
        match self.bucket.get_object_range(key, 0, Some(max as u64)) {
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
}
