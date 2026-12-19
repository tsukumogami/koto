//! The bucket handle every cloud write goes through.
//!
//! [`GatedBucket`] wraps the rust-s3 [`Bucket`] koto talks to. Its reads
//! pass straight through. Its writes, the only ones koto sends, first pass
//! [`GatedBucket::admit`], so a refusal that must hold for every write in a
//! process is made in one place instead of at each call site. No other
//! module holds a raw `Bucket` it could write with: [`GatedBucket::new`]
//! takes one in, and nothing hands one back out.
//!
//! Today the gate refuses every write under `koto --offline`, the one
//! refusal that depends on nothing but the process. The checks that need a
//! backend's state, a read-only reader's (`refuse_if_read_only`) and a
//! session's own store (`refuse_if_offline` with `--allow-store-mismatch`),
//! stay on [`crate::session::cloud::CloudBackend`], whose own writes make
//! them before they get here.
//!
//! A refusal comes back as [`S3Error::Io`] holding a [`WriteRefused`], so a
//! call site handles it as it handles a bucket it couldn't reach: the
//! write is owed, and nothing reads the refusal as an object that's
//! absent or a precondition that failed. [`write_refusal`] finds it again.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::HeaderMap;
use s3::error::S3Error;
use s3::request::ResponseData;
use s3::serde_types::{HeadObjectResult, ListBucketResult};
use s3::Bucket;

use crate::session::floor::{FloorGuard, GateDenial};

/// A handle on one bucket, with its writes gated.
#[derive(Clone, Debug)]
pub struct GatedBucket {
    inner: Box<Bucket>,
    /// The bucket's version floor, checked before every write. `None` for
    /// a handle a test builds on a raw bucket.
    floor: Option<Arc<FloorGuard>>,
}

/// Why the gate refused a write: what was asked and why, in a sentence a
/// person can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRefused {
    pub what: String,
    pub reason: String,
}

impl std::fmt::Display for WriteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} refused: {}", self.what, self.reason)
    }
}

impl std::error::Error for WriteRefused {}

/// The [`WriteRefused`] an error from a gated write carries, if the gate
/// refused it.
pub fn write_refusal(e: &S3Error) -> Option<&WriteRefused> {
    match e {
        S3Error::Io(io) => io.get_ref().and_then(|inner| inner.downcast_ref()),
        _ => None,
    }
}

impl GatedBucket {
    /// Gate `inner`'s writes. Makes no request.
    pub fn new(inner: Box<Bucket>) -> Self {
        Self { inner, floor: None }
    }

    /// The same handle, with every write first checked against the
    /// bucket's version floor through `guard`.
    pub fn with_floor(mut self, guard: Arc<FloorGuard>) -> Self {
        self.floor = Some(guard);
        self
    }

    /// The floor guard this handle checks writes against, if any.
    pub fn floor_guard(&self) -> Option<&Arc<FloorGuard>> {
        self.floor.as_ref()
    }

    /// The floor listing the guard makes: one page of `koto-floor.`, with
    /// no delimiter.
    pub(crate) fn list_floor(&self) -> crate::session::floor::ListResult {
        let (page, _) = self.inner.list_page(
            crate::session::floor::FLOOR_PREFIX.to_string(),
            None,
            None,
            None,
            None,
        )?;
        let objects = page
            .contents
            .iter()
            .map(|o| crate::session::floor::Listed {
                key: o.key.clone(),
                last_modified: o.last_modified.clone(),
            })
            .collect();
        Ok((objects, page.is_truncated))
    }

    /// Whether a write of `key` may be sent.
    fn admit(&self, method: &str, key: &str) -> Result<(), S3Error> {
        admit_when(crate::session::store_context::offline(), method, key)?;
        let Some(guard) = self.floor.as_ref() else {
            return Ok(());
        };
        match guard.check_write(|| self.list_floor()) {
            Ok(()) => Ok(()),
            Err(GateDenial::Refused(refusal)) => {
                crate::session::floor::note_refusal(&refusal);
                Err(S3Error::Io(std::io::Error::other(refusal)))
            }
            Err(GateDenial::Withheld) => Err(refused(
                format!("S3 {method} of {key}"),
                "the bucket's version floor couldn't be read, so the write is held back",
            )),
        }
    }

    /// The writes `koto session floor` makes to the floor's own keys. They
    /// pass the `--offline` gate and skip the floor check, which they
    /// change.
    pub fn floor_records(&self) -> FloorRecords<'_> {
        FloorRecords { bucket: self }
    }

    /// GET `path`, with the bucket's `Date` header read as the bucket's
    /// clock at the answer.
    pub fn get_with_date<S: AsRef<str>>(
        &self,
        path: S,
    ) -> Result<(ResponseData, Option<SystemTime>), S3Error> {
        let response = self.inner.get_object(path)?;
        let date = response
            .headers()
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("date"))
            .and_then(|(_, value)| crate::session::floor::parse_http_date(value));
        Ok((response, date))
    }

    /// PUT `content` at `path`.
    pub fn put_object<S: AsRef<str>>(
        &self,
        path: S,
        content: &[u8],
    ) -> Result<ResponseData, S3Error> {
        self.admit("PUT", path.as_ref())?;
        self.inner.put_object(path, content)
    }

    /// PUT `content` at `path` with `custom_headers`, such as a
    /// conditional PUT's `If-Match` or `If-None-Match`.
    pub fn put_object_with_headers<S: AsRef<str>>(
        &self,
        path: S,
        content: &[u8],
        custom_headers: Option<HeaderMap>,
    ) -> Result<ResponseData, S3Error> {
        self.admit("PUT", path.as_ref())?;
        self.inner
            .put_object_with_headers(path, content, custom_headers)
    }

    /// DELETE `path`.
    pub fn delete_object<S: AsRef<str>>(&self, path: S) -> Result<ResponseData, S3Error> {
        self.admit("DELETE", path.as_ref())?;
        self.inner.delete_object(path)
    }

    /// GET `path`.
    pub fn get_object<S: AsRef<str>>(&self, path: S) -> Result<ResponseData, S3Error> {
        self.inner.get_object(path)
    }

    /// GET bytes `start..=end` of `path` (to its end when `end` is `None`).
    pub fn get_object_range<S: AsRef<str>>(
        &self,
        path: S,
        start: u64,
        end: Option<u64>,
    ) -> Result<ResponseData, S3Error> {
        self.inner.get_object_range(path, start, end)
    }

    /// [`GatedBucket::get_object_range`], streamed into `writer`.
    pub fn get_object_range_to_writer<T, S>(
        &self,
        path: S,
        start: u64,
        end: Option<u64>,
        writer: &mut T,
    ) -> Result<u16, S3Error>
    where
        T: std::io::Write + Send + ?Sized,
        S: AsRef<str>,
    {
        self.inner
            .get_object_range_to_writer(path, start, end, writer)
    }

    /// HEAD `path`.
    pub fn head_object<S: AsRef<str>>(&self, path: S) -> Result<(HeadObjectResult, u16), S3Error> {
        self.inner.head_object(path)
    }

    /// Every page of the listing of `prefix`.
    pub fn list(
        &self,
        prefix: String,
        delimiter: Option<String>,
    ) -> Result<Vec<ListBucketResult>, S3Error> {
        self.inner.list(prefix, delimiter)
    }

    /// One page of the listing of `prefix`.
    pub fn list_page(
        &self,
        prefix: String,
        delimiter: Option<String>,
        continuation_token: Option<String>,
        start_after: Option<String>,
        max_keys: Option<usize>,
    ) -> Result<(ListBucketResult, u16), S3Error> {
        self.inner
            .list_page(prefix, delimiter, continuation_token, start_after, max_keys)
    }

    /// A copy whose requests time out after `timeout`, gated the same way.
    pub fn with_request_timeout(&self, timeout: Duration) -> Result<GatedBucket, S3Error> {
        Ok(Self {
            inner: self.inner.with_request_timeout(timeout)?,
            floor: self.floor.clone(),
        })
    }

    /// A copy whose listings ask for `encoding-type=<encoding>`, gated the
    /// same way.
    pub fn with_list_encoding(&self, encoding: &str) -> Result<GatedBucket, S3Error> {
        let mut query = self.inner.extra_query.clone();
        query.insert("encoding-type".to_string(), encoding.to_string());
        Ok(Self {
            inner: Box::new(self.inner.with_extra_query(query)?),
            floor: self.floor.clone(),
        })
    }

    /// A copy that addresses the bucket path-style, gated the same way.
    pub fn with_path_style(&self) -> GatedBucket {
        Self {
            inner: self.inner.with_path_style(),
            floor: self.floor.clone(),
        }
    }

    /// Whether requests address the bucket path-style.
    pub fn is_path_style(&self) -> bool {
        self.inner.is_path_style()
    }

    /// The bucket's name.
    pub fn name(&self) -> String {
        self.inner.name()
    }

    /// The bucket's URL, as requests address it.
    pub fn url(&self) -> String {
        self.inner.url()
    }

    /// The bucket's region and endpoint.
    pub fn region(&self) -> s3::Region {
        self.inner.region()
    }

    /// The request timeout, if one is set.
    pub fn request_timeout(&self) -> Option<Duration> {
        self.inner.request_timeout()
    }
}

/// The floor's own writes, from [`GatedBucket::floor_records`]. Only keys
/// under [`crate::session::floor::FLOOR_V1_PREFIX`] are written.
pub struct FloorRecords<'a> {
    bucket: &'a GatedBucket,
}

impl FloorRecords<'_> {
    fn admit(&self, method: &str, key: &str) -> Result<(), S3Error> {
        admit_when(crate::session::store_context::offline(), method, key)?;
        if !key.starts_with(crate::session::floor::FLOOR_V1_PREFIX) {
            return Err(refused(
                format!("S3 {method} of {key}"),
                "only a version floor key is written this way",
            ));
        }
        Ok(())
    }

    /// PUT a floor key, create-only when `headers` carries
    /// `If-None-Match: *`.
    pub fn put(
        &self,
        key: &str,
        body: &[u8],
        headers: Option<HeaderMap>,
    ) -> Result<ResponseData, S3Error> {
        self.admit("PUT", key)?;
        self.bucket
            .inner
            .put_object_with_headers(key, body, headers)
    }

    /// DELETE a floor key.
    pub fn delete(&self, key: &str) -> Result<ResponseData, S3Error> {
        self.admit("DELETE", key)?;
        self.bucket.inner.delete_object(key)
    }
}

impl From<Box<Bucket>> for GatedBucket {
    fn from(inner: Box<Bucket>) -> Self {
        Self::new(inner)
    }
}

/// The gate's decision for a write of `key` by `method`, in a process that
/// is `offline` or not.
fn admit_when(offline: bool, method: &str, key: &str) -> Result<(), S3Error> {
    if offline {
        return Err(refused(
            format!("S3 {method} of {key}"),
            "no request is sent to the bucket under --offline",
        ));
    }
    Ok(())
}

fn refused(what: String, reason: &str) -> S3Error {
    S3Error::Io(std::io::Error::other(WriteRefused {
        what,
        reason: reason.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_found_again_and_reads_as_transport() {
        let e = refused("S3 PUT of a/b".into(), "because");
        let found = write_refusal(&e).expect("the refusal");
        assert_eq!(found.what, "S3 PUT of a/b");
        assert_eq!(found.to_string(), "S3 PUT of a/b refused: because");
        assert!(
            matches!(e, S3Error::Io(_)),
            "a refusal isn't a status a site reads as absent"
        );
    }

    #[test]
    fn an_offline_process_sends_no_write() {
        let e = admit_when(true, "DELETE", "p/s/state.jsonl").unwrap_err();
        let found = write_refusal(&e).expect("the refusal");
        assert_eq!(found.what, "S3 DELETE of p/s/state.jsonl");
        assert!(found.reason.contains("--offline"));
        assert!(admit_when(false, "PUT", "p/s/state.jsonl").is_ok());
    }

    #[test]
    fn other_errors_carry_no_refusal() {
        assert!(write_refusal(&S3Error::HttpFailWithBody(404, String::new())).is_none());
        assert!(write_refusal(&S3Error::Io(std::io::Error::other("reset"))).is_none());
    }
}
