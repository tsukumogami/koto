//! The bucket handle every cloud write goes through.
//!
//! [`GatedBucket`] wraps the rust-s3 [`Bucket`] koto talks to. An object it
//! reads has to come whole ([`whole`]); one that broke off is a failed read.
//! Its writes, the only ones koto sends, first pass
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
//!
//! A write the bucket took, or may have taken, is noted
//! ([`crate::session::store_context::note_bucket_write`]), so a command that
//! fails can say whether it wrote; one the bucket refused changed nothing and
//! isn't ([`may_have_landed`]). The client asks a failed request again by
//! itself and tells only how the last attempt went, so koto makes a write's
//! attempts here, as the client would ([`send`]), and looks at each one: a
//! write with no answer and then a 412 may have met its own first attempt. A
//! caller that pushes older writes says so with
//! [`crate::session::store_context::push_older_writes`].
//!
//! A command with a deadline can end every request at it
//! ([`GatedBucket::end_requests_at`]). The bound sits here because the
//! client has none that covers a whole request: its timeout starts once the
//! connection is up, and a failed request is asked again after a second. So
//! each request then runs on a thread of its own, and koto stops waiting at
//! the end time. That covers writes too, and one may land after koto
//! stopped waiting, or be sent once more by the retry if koto is
//! still running: only a command whose writes are create-only, and owed
//! until they're seen to land, may set an end time. Once set it can't be
//! moved or lifted, and it cuts off every later request of the backend, so
//! a command that does more bucket work afterwards mustn't set one. A part
//! of a command that must not hold up the rest asks through a copy with an
//! end time of its own instead ([`GatedBucket::ending_at`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use http::HeaderMap;
use s3::command::Command;
use s3::error::S3Error;
use s3::request::blocking::AttoRequest;
use s3::request::{Request, ResponseData};
use s3::serde_types::{HeadObjectResult, ListBucketResult};
use s3::Bucket;

use crate::session::floor::{FloorGuard, GateDenial};
use crate::session::store_context::{note_bucket_write, pushing_older_writes};

/// A handle on one bucket, with its writes gated.
#[derive(Clone, Debug)]
pub struct GatedBucket {
    inner: Box<Bucket>,
    /// The bucket's version floor, checked before every write. `None` for
    /// a handle a test builds on a raw bucket.
    floor: Option<Arc<FloorGuard>>,
    /// When koto stops waiting for this handle's requests, once set. Every
    /// clone shares it, one made before it was set included. A copy from
    /// [`GatedBucket::ending_at`] has its own.
    until: Arc<OnceLock<Instant>>,
}

/// A request the handle's end time cut off, or kept from being sent.
#[derive(Debug)]
struct CutOff {
    what: String,
    sent: bool,
}

impl std::fmt::Display for CutOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.sent {
            write!(f, "{} had no answer in the time koto waits", self.what)
        } else {
            write!(f, "{} wasn't sent: the time for it had passed", self.what)
        }
    }
}

impl std::error::Error for CutOff {}

fn cut_off(method: &str, key: &str, sent: bool) -> S3Error {
    S3Error::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        CutOff {
            what: format!("S3 {method} of {key}"),
            sent,
        },
    ))
}

/// Whether the handle's end time is why a request failed. Asking again on
/// that handle can't help, since it starts no later request. After
/// [`GatedBucket::end_requests_at`] that holds for the whole command. After
/// [`GatedBucket::ending_at`] it holds for the copy alone, and the handle it
/// was made from can ask again.
pub(crate) fn is_cut_off(e: &S3Error) -> bool {
    match e {
        S3Error::Io(io) => io.get_ref().is_some_and(|inner| inner.is::<CutOff>()),
        _ => false,
    }
}

/// Whether a request koto stopped waiting for had been sent.
fn unanswered_at_the_end(e: &S3Error) -> bool {
    match e {
        S3Error::Io(io) => io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<CutOff>())
            .is_some_and(|cut| cut.sent),
        _ => false,
    }
}

/// Whether one attempt at a PUT or DELETE may have changed the object
/// although it failed with `e`. An answer that refuses the request says it
/// didn't, and so does a connection nobody took. Everything else leaves it
/// open: no answer, one that broke off, a 408, or a server's own failure.
fn may_have_landed(e: &S3Error) -> bool {
    match e {
        S3Error::HttpFailWithBody(408, _) => true,
        S3Error::HttpFailWithBody(501, _) => false,
        S3Error::HttpFailWithBody(status, _) => !(300..500).contains(status),
        S3Error::Atto(e) => !matches!(
            e.kind(),
            attohttpc::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused
        ),
        _ => true,
    }
}

/// A request that changes an object.
#[derive(Clone, Copy)]
enum Change<'a> {
    Put(&'a [u8], Option<&'a HeaderMap>),
    Delete,
}

impl Change<'_> {
    fn method(&self) -> &'static str {
        match self {
            Change::Put(..) => "PUT",
            Change::Delete => "DELETE",
        }
    }
}

/// Send `change` of `path`, asking a failed request again as often and
/// after the same waits as the client's own methods do, and give the answer
/// they would. `landed` says, from the first attempt on, whether the change
/// may have been made: it is set before each attempt and cleared after one
/// that certainly changed nothing, unless an earlier attempt left it open.
fn send(
    bucket: &Bucket,
    path: &str,
    change: Change<'_>,
    landed: &AtomicBool,
) -> Result<ResponseData, S3Error> {
    let command = match change {
        Change::Put(content, headers) => Command::PutObject {
            content,
            content_type: "application/octet-stream",
            custom_headers: headers.cloned(),
            multipart: None,
        },
        Change::Delete => Command::DeleteObject,
    };
    let request = AttoRequest::new(bucket, path, command)?;
    let mut retried = 0;
    let response = loop {
        let before = landed.swap(true, Ordering::SeqCst);
        match request.response() {
            Ok(response) => break response,
            Err(e) => {
                landed.store(before || may_have_landed(&e), Ordering::SeqCst);
                if retried >= u64::from(s3::get_retries()) {
                    return Err(e);
                }
                retried += 1;
                std::thread::sleep(Duration::from_secs(retried * retried));
            }
        }
    };
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            let value = value.to_str().unwrap_or("could-not-decode-header-value");
            (name.to_string(), value.to_string())
        })
        .collect();
    // The client gives a PUT's `ETag` as the body of its answer.
    let body = match change {
        Change::Put(..) => match response.headers().get("ETag") {
            Some(etag) => etag.to_str()?.to_string().into(),
            None => Vec::new().into(),
        },
        Change::Delete => response.bytes()?.into(),
    };
    Ok(ResponseData::new(body, status, headers))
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
        Self {
            inner,
            floor: None,
            until: Arc::default(),
        }
    }

    /// Stop waiting for every request of this handle and its clones at
    /// `until`, and start none after it. The first end time set stands, and
    /// a copy [`GatedBucket::ending_at`] made before this keeps its own. A
    /// request it ends fails with an error [`is_cut_off`] accepts.
    ///
    /// A write koto stopped waiting for may still land: the module docs say
    /// which commands may set this.
    pub(crate) fn end_requests_at(&self, until: Instant) {
        let _ = self.until.set(until);
    }

    /// A copy whose requests end at `until`, gated the same way, while this
    /// handle's own go on as before. An end time already set on this handle
    /// stands for the copy too when it is the earlier one.
    ///
    /// For a write that may land after koto stopped waiting without harm: a
    /// holds pointer says the same whichever attempt writes it.
    ///
    /// The listing of the version floor before that write ends at `until`
    /// too. Cut off there, the write isn't sent, and this handle's next one
    /// asks for the floor anew.
    pub(crate) fn ending_at(&self, until: Instant) -> GatedBucket {
        let until = self.until.get().map_or(until, |set| until.min(*set));
        Self {
            inner: self.inner.clone(),
            floor: self.floor.clone(),
            until: Arc::new(OnceLock::from(until)),
        }
    }

    /// Whether the end time, if one is set, has passed.
    fn ended(&self) -> bool {
        self.until
            .get()
            .is_some_and(|until| Instant::now() >= *until)
    }

    /// Make `request`, named by `method` and `key` in an error: on this
    /// thread when no end time is set, else as [`Self::ask_until`] does.
    fn ask<T: Send + 'static>(
        &self,
        method: &str,
        key: &str,
        request: impl FnOnce(&Bucket) -> Result<T, S3Error> + Send + 'static,
    ) -> Result<T, S3Error> {
        nameable(method, key)?;
        match self.until.get() {
            None => request(&self.inner),
            Some(until) => self.ask_until(*until, method, key, request),
        }
    }

    /// Make `request` on a thread of its own and wait for it until `until`:
    /// the name lookup, the connection, the reply and the client's own
    /// retry are all inside the wait. The answer to a request koto stopped
    /// waiting for is dropped.
    fn ask_until<T: Send + 'static>(
        &self,
        until: Instant,
        method: &str,
        key: &str,
        request: impl FnOnce(&Bucket) -> Result<T, S3Error> + Send + 'static,
    ) -> Result<T, S3Error> {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(cut_off(method, key, false));
        }
        // With a timeout of its own the abandoned request ends soon after.
        let timeout = self
            .inner
            .request_timeout()
            .map_or(left, |set| set.min(left));
        let bucket = self.inner.with_request_timeout(timeout)?;
        let (tx, rx) = sync_channel(1);
        std::thread::Builder::new()
            .name("koto-bucket-request".to_string())
            .spawn(move || {
                let _ = tx.send(request(&bucket));
            })
            .map_err(S3Error::Io)?;
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Ok(answer)) => Ok(answer),
            // The request's own timeout, cut to the time left, can end it
            // just before the wait does.
            Ok(Err(S3Error::Atto(_) | S3Error::Io(_))) if self.ended() => {
                Err(cut_off(method, key, true))
            }
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Err(cut_off(method, key, true)),
            Err(RecvTimeoutError::Disconnected) => Err(S3Error::Io(std::io::Error::other(
                format!("the S3 {method} of {key} ended without an answer"),
            ))),
        }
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
        let (page, _) = self.list_page(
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
        nameable(method, key)?;
        admit_when(crate::session::store_context::offline(), method, key)?;
        if self.ended() {
            return Err(cut_off(method, key, false));
        }
        let Some(guard) = self.floor.as_ref() else {
            return Ok(());
        };
        match guard.check_write(|| self.list_floor()) {
            Ok(()) => Ok(()),
            Err(GateDenial::Refused(refusal)) => {
                crate::session::floor::note_refusal(&refusal);
                Err(S3Error::Io(std::io::Error::other(refusal)))
            }
            // The floor's own listing ran out the time.
            Err(GateDenial::Withheld) if self.ended() => Err(cut_off(method, key, false)),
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
        let response = self.get_object(path)?;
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
        self.put_object_with_headers(path, content, None)
    }

    /// Make `change` of `path`, which the caller admitted, and note it as a
    /// write of this command when it was made or may have been.
    fn change(&self, path: &str, change: Change<'_>) -> Result<ResponseData, S3Error> {
        let method = change.method();
        nameable(method, path)?;
        // As the request is sent: the guard of an older push may be gone by
        // the time the answer is here.
        let own = !pushing_older_writes();
        let landed = Arc::new(AtomicBool::new(false));
        let answer = match self.until.get() {
            None => send(&self.inner, path, change, &landed),
            // Only a request on its own thread needs copies.
            Some(until) => {
                let (key, landed) = (path.to_string(), Arc::clone(&landed));
                let (content, headers) = match change {
                    Change::Put(content, headers) => (Some(content.to_vec()), headers.cloned()),
                    Change::Delete => (None, None),
                };
                self.ask_until(*until, method, path, move |b| {
                    let change = match &content {
                        Some(content) => Change::Put(content, headers.as_ref()),
                        None => Change::Delete,
                    };
                    send(b, &key, change, &landed)
                })
            }
        };
        let unanswered = answer.as_ref().is_err_and(unanswered_at_the_end);
        if own && (unanswered || landed.load(Ordering::SeqCst)) {
            note_bucket_write();
        }
        answer
    }

    /// PUT `content` at `path` with `custom_headers`, such as a
    /// conditional PUT's `If-Match` or `If-None-Match`.
    pub fn put_object_with_headers<S: AsRef<str>>(
        &self,
        path: S,
        content: &[u8],
        custom_headers: Option<HeaderMap>,
    ) -> Result<ResponseData, S3Error> {
        let path = path.as_ref();
        self.admit("PUT", path)?;
        self.change(path, Change::Put(content, custom_headers.as_ref()))
    }

    /// DELETE `path`.
    pub fn delete_object<S: AsRef<str>>(&self, path: S) -> Result<ResponseData, S3Error> {
        let path = path.as_ref();
        self.admit("DELETE", path)?;
        self.change(path, Change::Delete)
    }

    /// GET `path`. An answer that isn't the whole object is an error: see
    /// [`whole`].
    pub fn get_object<S: AsRef<str>>(&self, path: S) -> Result<ResponseData, S3Error> {
        let path = path.as_ref();
        let key = path.to_string();
        self.ask("GET", path, move |b| b.get_object(key))
            .and_then(|response| whole(path, response))
    }

    /// GET bytes `start..=end` of `path` (to its end when `end` is `None`).
    pub fn get_object_range<S: AsRef<str>>(
        &self,
        path: S,
        start: u64,
        end: Option<u64>,
    ) -> Result<ResponseData, S3Error> {
        let path = path.as_ref();
        let key = path.to_string();
        self.ask("GET", path, move |b| b.get_object_range(key, start, end))
            .and_then(|response| whole(path, response))
    }

    /// [`GatedBucket::get_object_range`], written to `writer`. The answer is
    /// read to its end first, so `writer` gets nothing of one that broke off.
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
        nameable("GET", path.as_ref())?;
        let response = self.get_object_range(path, start, end)?;
        writer.write_all(response.bytes()).map_err(S3Error::Io)?;
        Ok(response.status_code())
    }

    /// HEAD `path`.
    pub fn head_object<S: AsRef<str>>(&self, path: S) -> Result<(HeadObjectResult, u16), S3Error> {
        let path = path.as_ref();
        let key = path.to_string();
        self.ask("HEAD", path, move |b| b.head_object(key))
    }

    /// Every page of the listing of `prefix`.
    pub fn list(
        &self,
        prefix: String,
        delimiter: Option<String>,
    ) -> Result<Vec<ListBucketResult>, S3Error> {
        let under = prefix.clone();
        self.ask("LIST", &under, move |b| b.list(prefix, delimiter))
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
        let under = prefix.clone();
        self.ask("LIST", &under, move |b| {
            b.list_page(prefix, delimiter, continuation_token, start_after, max_keys)
        })
    }

    /// A copy whose requests time out after `timeout`, gated the same way.
    pub fn with_request_timeout(&self, timeout: Duration) -> Result<GatedBucket, S3Error> {
        Ok(Self {
            inner: self.inner.with_request_timeout(timeout)?,
            floor: self.floor.clone(),
            until: Arc::clone(&self.until),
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
            until: Arc::clone(&self.until),
        })
    }

    /// A copy that addresses the bucket path-style, gated the same way.
    pub fn with_path_style(&self) -> GatedBucket {
        Self {
            inner: self.inner.with_path_style(),
            floor: self.floor.clone(),
            until: Arc::clone(&self.until),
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
        self.bucket.change(key, Change::Put(body, headers.as_ref()))
    }

    /// DELETE a floor key.
    pub fn delete(&self, key: &str) -> Result<ResponseData, S3Error> {
        self.admit("DELETE", key)?;
        self.bucket.change(key, Change::Delete)
    }
}

impl From<Box<Bucket>> for GatedBucket {
    fn from(inner: Box<Bucket>) -> Self {
        Self::new(inner)
    }
}

/// Whether a request for `key` can be sent: see [`nameable`].
pub(crate) fn can_name_object(key: &str) -> bool {
    !key.contains('\0') && !key.split('/').any(|part| part == "." || part == "..")
}

/// Refuse a request for `key`, a name or the start of one, that can't be a
/// name koto gives an object: one with a `.` or `..` part, which the client
/// takes out of the address so the request reaches another object, or with a
/// NUL, which stands for a session name that wasn't one
/// ([`crate::session::validate::NO_SESSION`]).
fn nameable(method: &str, key: &str) -> Result<(), S3Error> {
    if !can_name_object(key) {
        let shown = crate::session::validate::shown_name(key);
        return Err(refused(
            format!("S3 {method} of {shown}"),
            "no object of koto's has such a name",
        ));
    }
    Ok(())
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

/// `response`, the answer to a GET of `key`, when all of its body came.
///
/// The client hands over whatever arrived before the connection closed, so
/// a body shorter than the length the bucket announced is an error here, the
/// kind a dropped connection gives.
///
/// Without a `Content-Length` the body was sent in chunks, whose missing end
/// the client reports, or up to wherever the connection closed, and the
/// client drops the header that tells them apart. So it has to be shown
/// whole: a 206 by the length its `Content-Range` covers, any other answer by
/// an `ETag` that is its MD5. One that can't be is an error too.
fn whole(key: &str, response: ResponseData) -> Result<ResponseData, S3Error> {
    let headers = response.headers();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    let status = response.status_code();
    let announced = match header("content-length").and_then(|n| n.parse::<u64>().ok()) {
        None if status == 206 => header("content-range").and_then(span),
        length => length,
    };
    // The client neither asks for nor unpacks a compressed answer, so the
    // length announced is that of the bytes koto gets.
    let received = response.bytes().len() as u64;
    let broken = match announced {
        Some(announced) if received >= announced => return Ok(response),
        Some(announced) => {
            format!("broke off after {received} of the {announced} bytes the bucket announced")
        }
        None if status == 204 || (status != 206 && hashes_to(&response, header("etag"))) => {
            return Ok(response)
        }
        None => "came without a length, so koto can't tell whether it is whole".to_string(),
    };
    Err(S3Error::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        format!("the answer to the S3 GET of {key} {broken}"),
    )))
}

/// Whether `etag`, less its quotes, is the MD5 of `response`'s body. One of
/// another form, weak or of a multipart upload, never is.
fn hashes_to(response: &ResponseData, etag: Option<&str>) -> bool {
    let hash = format!("{:x}", md5::compute(response.bytes()));
    etag.is_some_and(|tag| tag.trim_matches('"').eq_ignore_ascii_case(&hash))
}

/// How many bytes a `Content-Range` of `bytes <first>-<last>/<size>` covers.
fn span(range: &str) -> Option<u64> {
    let (first, last) = range
        .strip_prefix("bytes ")?
        .split_once('/')?
        .0
        .split_once('-')?;
    let (first, last) = (first.parse::<u64>().ok()?, last.parse::<u64>().ok()?);
    last.checked_sub(first)?.checked_add(1)
}

fn refused(what: String, reason: &str) -> S3Error {
    S3Error::Io(std::io::Error::other(WriteRefused {
        what,
        reason: reason.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    fn a_key_that_can_t_be_an_objects_name_is_refused() {
        for key in [
            "p/../x",
            "p/./x",
            "..",
            "p/s/..",
            "p/not-a-session\0/koto-not-a-session\0.state.jsonl",
        ] {
            let e = nameable("GET", key).unwrap_err();
            let found = write_refusal(&e).expect("the refusal");
            assert!(found.reason.contains("has such a name"), "{key:?}");
            assert!(!found.what.contains('\0'), "{key:?}");
        }
        for key in ["p/s/koto-s.state.jsonl", "p/n~1/ctx/a..b", "p/", ""] {
            assert!(nameable("GET", key).is_ok(), "{key:?}");
        }
    }

    #[test]
    fn other_errors_carry_no_refusal() {
        assert!(write_refusal(&S3Error::HttpFailWithBody(404, String::new())).is_none());
        assert!(write_refusal(&S3Error::Io(std::io::Error::other("reset"))).is_none());
    }

    /// A handle on the endpoint `listener` serves.
    fn handle(listener: &std::net::TcpListener) -> GatedBucket {
        let region = s3::Region::Custom {
            region: "us-east-1".into(),
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
        };
        let credentials =
            s3::creds::Credentials::new(Some("k"), Some("s"), None, None, None).unwrap();
        let bucket = Bucket::new("b", region, credentials)
            .unwrap()
            .with_path_style();
        GatedBucket::new(bucket)
    }

    /// A handle on an endpoint that sends `reply` to every request and
    /// closes the connection.
    fn answering(reply: &'static str) -> GatedBucket {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bucket = handle(&listener);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let request = std::io::BufReader::new(stream.try_clone().unwrap());
                let _ = request
                    .lines()
                    .map_while(Result::ok)
                    .find(|line| line.is_empty());
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        bucket
    }

    /// The body each kind of read of `k` gets from `bucket`: the object, a
    /// range of it, and that range written to a writer.
    fn reads(bucket: &GatedBucket) -> [Result<Vec<u8>, S3Error>; 3] {
        let mut sink = Vec::new();
        let written = bucket.get_object_range_to_writer("k", 0, Some(9), &mut sink);
        [
            bucket.get_object("k").map(|r| r.bytes().to_vec()),
            bucket
                .get_object_range("k", 0, Some(9))
                .map(|r| r.bytes().to_vec()),
            written.map(|_| sink),
        ]
    }

    #[test]
    fn an_answer_that_came_whole_is_read() {
        for (reply, body) in [
            ("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc", "abc"),
            ("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", ""),
            // A range that runs past the object's end.
            (
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-2/3\r\n\
                 Content-Length: 3\r\n\r\nabc",
                "abc",
            ),
            // Without a length, shown whole by the ETag or by the range.
            (
                "HTTP/1.1 200 OK\r\nETag: \"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\nabc",
                "abc",
            ),
            (
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-2/9\r\n\r\nabc",
                "abc",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\
                 ETag: \"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                "abc",
            ),
            (
                "HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\n\
                 Content-Range: bytes 0-2/9\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                "abc",
            ),
            ("HTTP/1.1 204 No Content\r\n\r\n", ""),
        ] {
            for read in reads(&answering(reply)) {
                assert_eq!(read.unwrap(), body.as_bytes(), "{reply}");
            }
        }
    }

    #[test]
    fn an_answer_that_broke_off_is_a_failed_read() {
        use crate::session::cloud::is_transient;
        for (reply, why) in [
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc",
                "broke off after 3 of the 5 bytes",
            ),
            (
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-4/5\r\n\
                 Content-Length: 5\r\n\r\nabc",
                "broke off after 3 of the 5 bytes",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
                "broke off after 0 of the 5 bytes",
            ),
            ("HTTP/1.1 200 OK\r\n\r\nabc", "came without a length"),
            (
                "HTTP/1.1 200 OK\r\nETag: \"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\nab",
                "came without a length",
            ),
            // An ETag that isn't a plain MD5 shows nothing.
            (
                "HTTP/1.1 200 OK\r\nETag: W/\"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\nabc",
                "came without a length, so koto can't tell whether it is whole",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\
                 ETag: \"900150983cd24fb0d6963f7d28e17f72-3\"\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                "came without a length, so koto can't tell whether it is whole",
            ),
            // A range is measured by a 206's `Content-Range` alone.
            (
                "HTTP/1.1 200 OK\r\nContent-Range: bytes 0-2/3\r\n\r\nabc",
                "came without a length",
            ),
            (
                "HTTP/1.1 206 Partial Content\r\n\
                 ETag: \"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\nabc",
                "came without a length",
            ),
            (
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-4/9\r\n\r\nabc",
                "broke off after 3 of the 5 bytes",
            ),
        ] {
            for read in reads(&answering(reply)) {
                let e = read.unwrap_err();
                assert!(matches!(e, S3Error::Io(_)), "{reply}: {e}");
                assert!(e.to_string().contains(why), "{reply}: {e}");
                assert!(is_transient(&e), "{reply}: {e}");
                assert!(!is_cut_off(&e) && write_refusal(&e).is_none(), "{reply}");
            }
        }
    }

    #[test]
    fn chunks_without_their_end_are_a_failed_read() {
        for reply in [
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\
             ETag: \"900150983cd24fb0d6963f7d28e17f72\"\r\n\r\n2\r\nab\r\n",
            "HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\n\
             Content-Range: bytes 0-2/9\r\n\r\n2\r\nab\r\n",
        ] {
            for read in reads(&answering(reply)) {
                assert!(read.is_err(), "{reply}");
            }
        }
    }

    /// A HEAD announces the object's length and carries no body.
    #[test]
    fn a_head_is_answered_without_a_body() {
        let bucket = answering("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n");
        let (head, status) = bucket.head_object("k").unwrap();
        assert_eq!((head.content_length, status), (Some(5), 200));
    }

    #[test]
    fn an_error_status_stays_one() {
        for (reply, status) in [
            (
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n",
                416,
            ),
            ("HTTP/1.1 404 Not Found\r\n\r\nno such key", 404),
            ("HTTP/1.1 304 Not Modified\r\n\r\n", 304),
            // Its own body broke off.
            (
                "HTTP/1.1 404 Not Found\r\nContent-Length: 11\r\n\r\nno such",
                404,
            ),
        ] {
            for read in reads(&answering(reply)) {
                let e = read.unwrap_err();
                assert!(
                    matches!(e, S3Error::HttpFailWithBody(s, _) if s == status),
                    "{reply}: {e}"
                );
            }
        }
    }

    /// A handle on an endpoint that takes connections and never answers,
    /// with how many it has taken.
    fn silent() -> (GatedBucket, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bucket = handle(&listener);
        let taken = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&taken);
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for stream in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                open.push(stream);
            }
        });
        (bucket, taken)
    }

    #[test]
    fn a_request_waiting_at_the_end_time_is_cut_off_there() {
        let (bucket, taken) = silent();
        let started = Instant::now();
        bucket.end_requests_at(started + Duration::from_millis(300));
        let e = bucket.get_object("k").unwrap_err();
        let took = started.elapsed();
        assert!(is_cut_off(&e), "{e}");
        assert!(e.to_string().contains("had no answer"), "{e}");
        assert!(took >= Duration::from_millis(300), "{took:?}");
        // The client asks again a second after a failure, so a wait that
        // let it would be past this.
        assert!(took < Duration::from_millis(1300), "{took:?}");
        assert_eq!(taken.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn no_request_of_any_kind_is_sent_after_the_end_time() {
        let (bucket, taken) = silent();
        bucket.end_requests_at(Instant::now());
        let mut sink = Vec::new();
        let refused = [
            ("floor", bucket.list_floor().unwrap_err()),
            ("dated", bucket.get_with_date("k").unwrap_err()),
            ("put", bucket.put_object("k", b"v").unwrap_err()),
            (
                "conditional put",
                bucket.put_object_with_headers("k", b"v", None).unwrap_err(),
            ),
            ("delete", bucket.delete_object("k").unwrap_err()),
            ("get", bucket.get_object("k").unwrap_err()),
            ("range", bucket.get_object_range("k", 0, None).unwrap_err()),
            (
                "stream",
                bucket
                    .get_object_range_to_writer("k", 0, None, &mut sink)
                    .unwrap_err(),
            ),
            ("head", bucket.head_object("k").unwrap_err()),
            ("list", bucket.list("k".into(), None).unwrap_err()),
            (
                "page",
                bucket
                    .list_page("k".into(), None, None, None, None)
                    .unwrap_err(),
            ),
        ];
        for (kind, e) in &refused {
            assert!(is_cut_off(e), "{kind}: {e}");
            assert!(e.to_string().contains("wasn't sent"), "{kind}: {e}");
        }
        assert_eq!(taken.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn clones_and_copies_made_before_it_was_set_share_the_end_time() {
        let (bucket, _) = silent();
        let copies = [
            bucket.clone(),
            bucket.with_path_style(),
            bucket.with_list_encoding("url").unwrap(),
            bucket
                .with_request_timeout(Duration::from_secs(30))
                .unwrap(),
        ];
        bucket.end_requests_at(Instant::now());
        // The first one set stands.
        bucket.end_requests_at(Instant::now() + Duration::from_secs(60));
        for copy in &copies {
            assert!(is_cut_off(&copy.get_object("k").unwrap_err()));
        }
    }

    /// The floor's listing never answers a write that ends soon. The write
    /// isn't sent, and the next one asks for the floor again.
    #[test]
    fn a_floor_listing_cut_off_at_one_writes_end_time_is_no_answer_for_the_next() {
        use crate::session::floor::{FloorAnswer, FLOOR_WINDOW};
        let (bucket, taken) = silent();
        let guard = Arc::new(FloorGuard::detached(None, FLOOR_WINDOW));
        let bucket = bucket.with_floor(Arc::clone(&guard));
        let soon = bucket.ending_at(Instant::now() + Duration::from_millis(300));
        let e = soon.put_object("k", b"v").unwrap_err();
        assert!(is_cut_off(&e), "{e}");
        assert!(e.to_string().contains("wasn't sent"), "{e}");
        // The listing alone.
        assert_eq!(taken.load(Ordering::SeqCst), 1);
        assert_eq!(guard.answer(|| Ok((vec![], false))), FloorAnswer::None);
    }

    #[test]
    fn a_handle_with_no_end_time_cuts_nothing_off() {
        let (bucket, taken) = silent();
        let bucket = bucket
            .with_request_timeout(Duration::from_millis(50))
            .unwrap();
        let e = bucket.get_object("k").unwrap_err();
        assert!(!is_cut_off(&e), "{e}");
        assert!(taken.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn a_request_cut_off_is_not_asked_again() {
        use crate::session::cloud::is_transient;
        assert!(!is_transient(&cut_off("GET", "k", true)));
        assert!(!is_transient(&cut_off("GET", "k", false)));
        assert!(is_transient(&S3Error::Io(std::io::Error::other("reset"))));
    }

    /// Whether what `send` did on this thread was noted as a write to the
    /// bucket.
    fn noted_by(send: impl FnOnce()) -> bool {
        use crate::session::store_context::{forget_own_writes_for_test, own_writes_for_test};
        forget_own_writes_for_test();
        send();
        own_writes_for_test(std::path::Path::new("/x/a")).1
    }

    /// A handle on an endpoint that answers the first request with the first
    /// of `replies`, the next with the next, and closes the connection after
    /// each. An empty reply is a connection closed without an answer. The
    /// last one answers every request after it.
    fn answering_in_turn(replies: &'static [&'static str]) -> GatedBucket {
        counting_in_turn(replies).0
    }

    /// [`answering_in_turn`], and how many requests came.
    fn counting_in_turn(
        replies: &'static [&'static str],
    ) -> (GatedBucket, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bucket = handle(&listener);
        let came = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = came.clone();
        std::thread::spawn(move || {
            let turns = replies.iter().chain(replies.last().into_iter().cycle());
            for (mut stream, reply) in listener.incoming().flatten().zip(turns) {
                let request = std::io::BufReader::new(stream.try_clone().unwrap());
                let _ = request
                    .lines()
                    .map_while(Result::ok)
                    .find(|line| line.is_empty());
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (bucket, came)
    }

    const TAKEN: &str = "HTTP/1.1 200 OK\r\nETag: \"tag\"\r\nContent-Length: 0\r\n\r\n";
    const DENIED: &str = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
    const HELD: &str = "HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\n\r\n";

    /// A write is noted when the bucket took it or may have; one the bucket
    /// refused changed nothing.
    #[test]
    fn a_write_is_noted_by_what_the_bucket_answered() {
        let cases: [(&str, &'static [&'static str], bool); 11] = [
            ("taken", &[TAKEN], true),
            ("denied", &[DENIED], false),
            ("precondition failed", &[HELD], false),
            (
                "conflict",
                &["HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n"],
                false,
            ),
            (
                "not implemented",
                &["HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\n\r\n"],
                false,
            ),
            (
                "timed out there",
                &["HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n\r\n"],
                true,
            ),
            (
                "failed there",
                &["HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n"],
                true,
            ),
            ("no answer", &[""], true),
            // The second attempt may have met what the first one wrote.
            ("no answer, then held", &["", HELD], true),
            ("denied, then taken", &[DENIED, TAKEN], true),
            ("denied, then no answer", &[DENIED, ""], true),
        ];
        let mut wrong = Vec::new();
        for (what, replies, want) in cases {
            for end in [false, true] {
                let bucket = answering_in_turn(replies);
                if end {
                    bucket.end_requests_at(Instant::now() + Duration::from_secs(60));
                }
                if noted_by(|| drop(bucket.put_object("p/a", b"x"))) != want {
                    wrong.push((what, end));
                }
            }
        }
        assert_eq!(wrong, Vec::<(&str, bool)>::new());
    }

    #[test]
    fn a_write_nobody_took_the_connection_of_is_not_noted() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bucket = handle(&listener);
        drop(listener);
        assert!(!noted_by(|| {
            bucket.put_object("p/a", b"x").unwrap_err();
        }));
    }

    #[test]
    fn a_write_cut_off_at_the_end_time_is_noted_only_when_it_was_sent() {
        let (bucket, _) = silent();
        bucket.end_requests_at(Instant::now() + Duration::from_millis(300));
        assert!(noted_by(|| {
            let e = bucket.put_object("p/a", b"x").unwrap_err();
            assert!(e.to_string().contains("had no answer"), "{e}");
        }));
        assert!(!noted_by(|| {
            let e = bucket.put_object("p/a", b"x").unwrap_err();
            assert!(e.to_string().contains("wasn't sent"), "{e}");
        }));
    }

    /// koto makes a write's attempts itself, so it has to answer as the
    /// client's own methods do, ask as often, and wait before it asks again.
    #[test]
    fn a_write_is_answered_as_the_client_answers_it() {
        fn shown(answer: Result<ResponseData, S3Error>) -> String {
            match answer {
                Ok(r) => {
                    let mut headers: Vec<_> = r.headers().into_iter().collect();
                    headers.sort();
                    format!("{} {:?} {headers:?}", r.status_code(), r.bytes())
                }
                Err(e) => format!("{e:?}"),
            }
        }
        const GONE: &str = "HTTP/1.1 200 OK\r\nX-A: b\r\nContent-Length: 4\r\n\r\ngone";
        for replies in [
            &[TAKEN] as &[&str],
            &[GONE],
            &["HTTP/1.1 204 No Content\r\n\r\n"],
            &["HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno"],
            &["", TAKEN],
            &["", HELD],
        ] {
            let put = |send: &dyn Fn(&GatedBucket) -> Result<ResponseData, S3Error>| {
                let (bucket, came) = counting_in_turn(replies);
                let started = Instant::now();
                let answer = shown(send(&bucket));
                let took = started.elapsed();
                let came = came.load(std::sync::atomic::Ordering::SeqCst);
                // Only the least: a busy machine makes any wait longer.
                if came > 1 {
                    assert!(took >= Duration::from_secs(1), "PUT {replies:?}: {took:?}");
                }
                (answer, came)
            };
            assert_eq!(
                put(&|b| b.put_object("p/a", b"x")),
                put(&|b| b.inner.put_object("p/a", b"x")),
                "PUT {replies:?}"
            );
            assert_eq!(
                shown(answering_in_turn(replies).delete_object("p/a")),
                shown(answering_in_turn(replies).inner.delete_object("p/a")),
                "DELETE {replies:?}"
            );
        }
    }

    /// Every way to change an object is noted once the bucket took it; a
    /// read and a write refused before it was sent are not.
    #[test]
    fn each_request_that_changes_an_object_is_noted() {
        let mut wrong = Vec::new();
        let mut noted = |what: &'static str, want: bool, send: &dyn Fn(&GatedBucket)| {
            if noted_by(|| send(&answering(TAKEN))) != want {
                wrong.push(what);
            }
        };
        let floor = format!("{}1.0.0", crate::session::floor::FLOOR_V1_PREFIX);
        noted("PUT", true, &|b| drop(b.put_object("p/a", b"x")));
        noted("conditional PUT", true, &|b| {
            drop(b.put_object_with_headers("p/a", b"x", None))
        });
        noted("DELETE", true, &|b| drop(b.delete_object("p/a")));
        noted("floor PUT", true, &|b| {
            drop(b.floor_records().put(&floor, b"{}", None))
        });
        noted("floor DELETE", true, &|b| {
            drop(b.floor_records().delete(&floor))
        });
        noted("GET", false, &|b| drop(b.get_object("p/a")));
        noted("refused floor PUT", false, &|b| {
            drop(b.floor_records().put("p/a", b"{}", None))
        });
        assert_eq!(wrong, Vec::<&str>::new());
    }
}
