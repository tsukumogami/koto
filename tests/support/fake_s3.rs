//! An in-memory S3-compatible endpoint on `std::net`, for integration tests.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/fake_s3.rs"]
//! mod fake_s3;
//! ```
//!
//! [`FakeS3::start`] binds an ephemeral port on 127.0.0.1 and serves one
//! bucket, addressed path-style (`/<bucket>/<key>`), from a map in memory:
//! GET, PUT, HEAD and DELETE of objects, and ListObjectsV2
//! (`?list-type=2&prefix=..&delimiter=..`) answered in the XML rust-s3
//! parses, 1000 entries a page with a continuation token, as S3 pages.
//! Every request is recorded as (method, key) in arrival order, so a
//! test can assert exactly what a command wrote where. [`FakeS3::fail`]
//! makes every matching request answer with a given status instead,
//! [`FakeS3::fail_all`] does so for every request and
//! [`FakeS3::fail_writes`] for every PUT and DELETE,
//! [`FakeS3::garble_listing`] answers a listing with a body that isn't one,
//! [`FakeS3::end_listing`] ends one at its first page,
//! and
//! [`FakeS3::put_after`] stores an object as soon as a given request has
//! been handled, the way another writer racing the command would.
//! [`FakeS3::set_latency`] holds every reply for a fixed time, so a test can
//! see what a command's round trips cost against a distant bucket.
//! [`FakeS3::set_speed`] sends every body at a fixed speed, as a slow line
//! would.
//! [`FakeS3::hold`] holds one request's reply after handling it, so a test
//! can stop the command waiting on it at that exact point.
//! [`FakeS3::hold_after`] does so only from another request on.
//! [`FakeS3::stall`] holds every matching request's reply, so a request
//! asked again stalls too.
//! [`FakeS3::gather`] answers none of a set of requests until all of them are
//! waiting, so a test can tell requests sent side by side from requests sent
//! one after another without timing anything.
//! [`FakeS3::cut_body`], [`FakeS3::drop_length`], [`FakeS3::send_chunked`]
//! and [`FakeS3::ignore_range`] change how the answers to a GET are sent.
//!
//! A PUT honours `If-Match` and `If-None-Match: *` as S3 does: when the
//! stored object's ETag isn't the one named, or an object is there for
//! `If-None-Match: *`, it answers 412 PreconditionFailed and stores nothing.
//! [`FakeS3::ignore_if_none_match`] makes it store such a PUT anyway, as a
//! bucket that doesn't support conditional writes would, and
//! [`FakeS3::refuse_if_none_match`] makes it answer 501.
//! A GET with `Range: bytes=<first>-<last>` is answered 206 with only those
//! bytes (416 when the range starts past the end), and a listing asked with
//! `encoding-type=url` is answered with its keys URL-encoded, as S3 does.
//! Each request's record carries its `Range`, `If-Match` and
//! `If-None-Match` headers and how many body bytes
//! its reply put on the connection, so a test can see how far a read went.
//!
//! Each endpoint has an id of its own in the path of its URL
//! ([`FakeS3::endpoint`]), which koto sends at the start of every request's
//! path. A request without it was meant for another test's endpoint that had
//! this port before, so its connection is closed with no answer and it isn't
//! recorded (koto#1109). The id isn't part of the bucket's name: hosts given
//! one endpoint and one bucket name share the bucket.
//!
//! Authentication is ignored. A missing object or bucket answers 404 with an
//! S3 XML error body, as a real endpoint does. Each connection is read and
//! answered in full on its own thread and then closed, so it holds up under
//! the koto binary run as a subprocess by `assert_cmd`.
//!
//! No async runtime and no dev-dependency: this is the whole server.

#![allow(dead_code)]

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One request as the endpoint received it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `GET`, `PUT`, `HEAD`, `DELETE`, ...
    pub method: String,
    /// The object key, percent-decoded; empty for a bucket-level request
    /// such as a listing.
    pub key: String,
    /// For a listing, its `prefix` parameter.
    pub list_prefix: Option<String>,
    /// For a listing, its `delimiter` parameter, when it has one.
    pub delimiter: Option<String>,
    /// The access key id the request was signed with, read from the
    /// `Credential=` part of its `Authorization` header; `None` when the
    /// request carried no signature.
    pub access_key: Option<String>,
    /// The `Range` header, when the request carried one.
    pub range: Option<String>,
    /// The `If-Match` header, when the request carried one.
    pub if_match: Option<String>,
    /// The `If-None-Match` header, when the request carried one.
    pub if_none_match: Option<String>,
    /// For a listing, whether it asked for `encoding-type=url`.
    pub url_encoded: bool,
    /// How many body bytes the reply put on the connection before it
    /// closed: the whole body, or fewer when the client hung up first.
    /// Zero until the reply has been written.
    pub body_sent: usize,
    /// When the request had been read in full.
    pub at: Instant,
    /// Which request this is, counted from the endpoint's start.
    seq: u64,
}

#[derive(Debug, Clone)]
struct Fault {
    /// A method, `LIST` for a listing, [`ANY_METHOD`] for every request or
    /// [`WRITE_METHODS`] for every PUT and DELETE.
    method: String,
    /// The exact key (a listing's prefix); `None` matches every key.
    key: Option<String>,
    status: u16,
    /// Store a PUT's body before answering with the failure, as an
    /// endpoint that wrote the object and lost the reply would.
    store: bool,
    /// Answer 200 with a body that isn't a listing, instead of `status`.
    garble: bool,
    /// How many more matching requests fail; `None` fails them all.
    remaining: Option<usize>,
}

/// A [`Fault`] method matching every request, listings included.
const ANY_METHOD: &str = "*";

/// A [`Fault`] method matching every PUT and DELETE.
const WRITE_METHODS: &str = "PUT|DELETE";

impl Fault {
    fn matches(&self, method: &str, key: &str) -> bool {
        let method_matches = match self.method.as_str() {
            ANY_METHOD => true,
            WRITE_METHODS => method == "PUT" || method == "DELETE",
            m => m == method,
        };
        method_matches && self.key.as_deref().is_none_or(|k| k == key)
    }
}

/// How the answers to a GET differ from what S3 sends.
#[derive(Debug, Clone)]
enum Flaw {
    /// The body of the part that starts at `from` ends after `keep` bytes,
    /// under the headers of the whole part.
    Cut { from: u64, keep: usize },
    /// The answer has no `Content-Length`.
    NoLength,
    /// The body is sent in chunks, with no `Content-Length`.
    Chunked,
    /// The whole object is sent, whatever range was asked for.
    WholeObject,
}

/// Whether a GET with this `Range` header asks for the bytes from `from` on;
/// one without the header asks for them from the first.
fn starts_at(range: Option<&str>, from: u64) -> bool {
    match range {
        Some(r) => r.starts_with(&format!("bytes={from}-")),
        None => from == 0,
    }
}

#[derive(Debug, Clone)]
struct Trigger {
    method: String,
    key: String,
    put_key: String,
    /// What to store under `put_key`; `None` removes it instead.
    bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct Hold {
    method: String,
    key: String,
    duration: Duration,
}

/// See [`FakeS3::gather`].
#[derive(Debug, Clone)]
struct Gather {
    method: String,
    /// The keys still to be asked for; the replies go out once it is empty.
    missing: BTreeSet<String>,
    keys: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct State {
    objects: BTreeMap<String, Vec<u8>>,
    /// When each object was last written, which listings report as its
    /// LastModified.
    modified: BTreeMap<String, SystemTime>,
    requests: Vec<Request>,
    /// How many requests have been received, recorded or since cleared.
    received: u64,
    faults: Vec<Fault>,
    triggers: Vec<Trigger>,
    /// Changes that wait for a chosen request: see [`FakeS3::put_in_turn`].
    turns: Vec<Turn>,
    holds: Vec<Hold>,
    /// Holds that are never used up: see [`FakeS3::stall`].
    stalls: Vec<Hold>,
    gathers: Vec<Gather>,
    latency: Duration,
    /// Bytes per second of a reply's body, when it's limited.
    speed: Option<u64>,
    /// How the answers to a GET of a key are changed.
    flaws: Vec<(String, Flaw)>,
    /// The prefixes whose listings end at the first page, and whether that
    /// page still says it is truncated: see [`FakeS3::end_listing`].
    ended: Vec<(String, bool)>,
    /// Store a PUT whatever its `If-None-Match` says.
    ignore_if_none_match: bool,
    /// Answer 501 to a PUT with an `If-None-Match`.
    refuse_if_none_match: bool,
    shutdown: bool,
}

/// The running endpoint. Dropping it stops the accept loop.
pub struct FakeS3 {
    addr: SocketAddr,
    /// What tells this endpoint's requests from another's: see
    /// [`FakeS3::endpoint`].
    id: String,
    bucket: String,
    state: Arc<Mutex<State>>,
}

impl FakeS3 {
    /// Bind 127.0.0.1 on an ephemeral port and serve `bucket`.
    pub fn start(bucket: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake s3");
        let addr = listener.local_addr().expect("fake s3 addr");
        let state = Arc::new(Mutex::new(State::default()));
        let accept_state = Arc::clone(&state);
        let served = bucket.to_string();
        // std's hasher is seeded at random, so two test processes' ids
        // differ as two endpoints' in one process do.
        let id = format!("{:016x}", RandomState::new().build_hasher().finish());
        let own_id = id.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                if lock(&accept_state).shutdown {
                    break;
                }
                let Ok(stream) = conn else { continue };
                let state = Arc::clone(&accept_state);
                let bucket = served.clone();
                let id = own_id.clone();
                thread::spawn(move || serve(stream, &id, &bucket, &state));
            }
        });
        FakeS3 {
            addr,
            id,
            bucket: bucket.to_string(),
            state,
        }
    }

    /// `http://127.0.0.1:<port>/<id>`, the value for
    /// `session.cloud.endpoint`. Use it whole: a request sent to the port
    /// without the id gets no answer.
    pub fn endpoint(&self) -> String {
        format!("http://{}/{}", self.addr, self.id)
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The bytes stored under `key`.
    pub fn object(&self, key: &str) -> Option<Vec<u8>> {
        lock(&self.state).objects.get(key).cloned()
    }

    /// Every stored key, sorted.
    pub fn keys(&self) -> Vec<String> {
        lock(&self.state).objects.keys().cloned().collect()
    }

    /// Every stored key starting with `prefix`, sorted.
    pub fn keys_under(&self, prefix: &str) -> Vec<String> {
        lock(&self.state)
            .objects
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()
    }

    /// Store `bytes` under `key` directly, as another writer would.
    pub fn put(&self, key: &str, bytes: &[u8]) {
        let mut st = lock(&self.state);
        st.modified.insert(key.to_string(), SystemTime::now());
        st.objects.insert(key.to_string(), bytes.to_vec());
    }

    /// Set the LastModified listings report for `key`, as an object written
    /// at `at` would carry.
    pub fn set_last_modified(&self, key: &str, at: SystemTime) {
        lock(&self.state).modified.insert(key.to_string(), at);
    }

    /// Remove `key` directly.
    pub fn remove(&self, key: &str) {
        lock(&self.state).objects.remove(key);
    }

    /// Requests received so far, in arrival order.
    pub fn requests(&self) -> Vec<Request> {
        lock(&self.state).requests.clone()
    }

    /// Forget the requests recorded so far.
    pub fn clear_requests(&self) {
        lock(&self.state).requests.clear();
    }

    /// Answer every `method` request for exactly `key` with `status` (and
    /// an S3 error body) from now on, leaving the stored object alone.
    /// `method` `LIST` with a prefix as `key` fails the listings with
    /// exactly that prefix.
    pub fn fail(&self, method: &str, key: &str, status: u16) {
        lock(&self.state).faults.push(Fault {
            method: method.to_string(),
            key: Some(key.to_string()),
            status,
            store: false,
            garble: false,
            remaining: None,
        });
    }

    /// Answer every listing with exactly `prefix` with 200 and a body that
    /// isn't a ListObjectsV2 result, as an endpoint that answered with
    /// something else would.
    pub fn garble_listing(&self, prefix: &str) {
        lock(&self.state).faults.push(Fault {
            method: "LIST".to_string(),
            key: Some(prefix.to_string()),
            status: 200,
            store: false,
            garble: true,
            remaining: None,
        });
    }

    /// End every listing of exactly `prefix` at its first page
    /// ([`PAGE_KEYS`] entries), with no token for the next one. The page
    /// says it is truncated when `truncated` is true and that it is the
    /// last one otherwise. A listing asked to start after a key is answered
    /// in full.
    pub fn end_listing(&self, prefix: &str, truncated: bool) {
        lock(&self.state)
            .ended
            .push((prefix.to_string(), truncated));
    }

    /// [`FakeS3::fail`] for the next `times` matching requests only; the
    /// ones after are answered normally. rust-s3 retries a failed request
    /// once by default, so one failed call by koto is two failed requests
    /// here; in a process that called `s3::set_retries(0)`, as
    /// `koto dashboard` does, it is one.
    pub fn fail_times(&self, method: &str, key: &str, status: u16, times: usize) {
        lock(&self.state).faults.push(Fault {
            method: method.to_string(),
            key: Some(key.to_string()),
            status,
            store: false,
            garble: false,
            remaining: Some(times),
        });
    }

    /// Close the connection after `keep` bytes of the body whenever a GET of
    /// exactly `key` asks for the bytes from `from` on: the headers still
    /// promise the whole part, as they do when a connection breaks off.
    pub fn cut_body(&self, key: &str, from: u64, keep: usize) {
        self.push_flaw(key, Flaw::Cut { from, keep });
    }

    /// Answer every GET of exactly `key` without a `Content-Length`: the body
    /// ends where the connection does.
    pub fn drop_length(&self, key: &str) {
        self.push_flaw(key, Flaw::NoLength);
    }

    /// Send the body of every GET of exactly `key` in chunks, without a
    /// `Content-Length`. With [`FakeS3::cut_body`] the last chunk never comes.
    pub fn send_chunked(&self, key: &str) {
        self.push_flaw(key, Flaw::Chunked);
    }

    /// Answer every GET of exactly `key` with 200 and the whole object,
    /// whatever range it asks for.
    pub fn ignore_range(&self, key: &str) {
        self.push_flaw(key, Flaw::WholeObject);
    }

    fn push_flaw(&self, key: &str, flaw: Flaw) {
        lock(&self.state).flaws.push((key.to_string(), flaw));
    }

    /// Store every PUT to exactly `key` but answer it with `status`: the
    /// write lands and the client is told it failed.
    pub fn fail_after_storing(&self, key: &str, status: u16) {
        lock(&self.state).faults.push(Fault {
            method: "PUT".to_string(),
            key: Some(key.to_string()),
            status,
            store: true,
            garble: false,
            remaining: None,
        });
    }

    /// Answer every request, listings included, with `status` from now on,
    /// as an endpoint that refuses or throttles everything would.
    pub fn fail_all(&self, status: u16) {
        self.push_fault(ANY_METHOD, status);
    }

    /// Answer every PUT and DELETE with `status` from now on, storing and
    /// removing nothing, as keys that grant only list and get would.
    pub fn fail_writes(&self, status: u16) {
        self.push_fault(WRITE_METHODS, status);
    }

    fn push_fault(&self, method: &str, status: u16) {
        lock(&self.state).faults.push(Fault {
            method: method.to_string(),
            key: None,
            status,
            store: false,
            garble: false,
            remaining: None,
        });
    }

    /// The ETag the endpoint gives the object under `key`, without its
    /// quotes, as a listing, GET or PUT reply carries it.
    pub fn etag_of(&self, key: &str) -> Option<String> {
        lock(&self.state)
            .objects
            .get(key)
            .map(|bytes| etag(bytes).trim_matches('"').to_string())
    }

    /// Stop failing requests: undo every [`FakeS3::fail`], every
    /// [`FakeS3::end_listing`] and every change to how a GET is answered. A
    /// [`FakeS3::fail_later`] whose count isn't through yet stays, and still
    /// starts failing when it is.
    pub fn clear_faults(&self) {
        let mut st = lock(&self.state);
        st.faults.clear();
        st.flaws.clear();
        st.ended.clear();
    }

    /// Once, when the next `method` request for exactly `key` has been
    /// handled and before it is answered, store `bytes` under `put_key`.
    /// `method` `LIST` with a prefix as `key` fires after a listing of
    /// exactly that prefix, so an object can change between the listing
    /// that shows it and the GET that reads it.
    pub fn put_after(&self, method: &str, key: &str, put_key: &str, bytes: &[u8]) {
        lock(&self.state).triggers.push(Trigger {
            method: method.to_string(),
            key: key.to_string(),
            put_key: put_key.to_string(),
            bytes: Some(bytes.to_vec()),
        });
    }

    /// [`FakeS3::put_after`], removing the object under `remove_key`
    /// instead of storing one: after a listing that shows it, the GET that
    /// reads it finds nothing, as when another host deleted it between the
    /// two.
    pub fn remove_after(&self, method: &str, key: &str, remove_key: &str) {
        lock(&self.state).triggers.push(Trigger {
            method: method.to_string(),
            key: key.to_string(),
            put_key: remove_key.to_string(),
            bytes: None,
        });
    }

    /// Once, when the next `method` request for exactly `key` has been
    /// handled (a PUT's object stored), hold its reply for `duration`: the
    /// command that sent it waits there, with the request's effect already
    /// in the bucket. `method` `LIST` with a prefix as `key` holds the next
    /// listing of exactly that prefix, as a stalled connection would.
    pub fn hold(&self, method: &str, key: &str, duration: Duration) {
        lock(&self.state).holds.push(Hold {
            method: method.to_string(),
            key: key.to_string(),
            duration,
        });
    }

    /// [`FakeS3::hold`] for every `method` request for exactly `key` from
    /// now on, not only the next one: each request is handled, then its
    /// reply held for `duration`. `method` `LIST` with a prefix as `key`
    /// stalls every listing of exactly that prefix, however often it is
    /// asked again, as a listing that never answers would.
    pub fn stall(&self, method: &str, key: &str, duration: Duration) {
        lock(&self.state).stalls.push(Hold {
            method: method.to_string(),
            key: key.to_string(),
            duration,
        });
    }

    /// Undo every [`FakeS3::stall`]. A reply already held stays held.
    pub fn clear_stalls(&self) {
        lock(&self.state).stalls.clear();
    }

    /// Answer no `method` request for any of `keys` until there has been one
    /// for each of them; every one after that is answered at once. `method`
    /// `LIST` takes prefixes as `keys`. A command that sends them one after
    /// another waits for the first reply and never gets it.
    pub fn gather(&self, method: &str, keys: &[String]) {
        let keys: BTreeSet<String> = keys.iter().cloned().collect();
        lock(&self.state).gathers.push(Gather {
            method: method.to_string(),
            missing: keys.clone(),
            keys,
        });
    }

    /// The keys each [`FakeS3::gather`] is still waiting for, in the order
    /// they were set up.
    pub fn not_gathered(&self) -> Vec<Vec<String>> {
        lock(&self.state)
            .gathers
            .iter()
            .map(|g| g.missing.iter().cloned().collect())
            .collect()
    }

    /// Store every PUT whatever its `If-None-Match` header says, as a bucket
    /// that ignores conditional writes would.
    pub fn ignore_if_none_match(&self) {
        lock(&self.state).ignore_if_none_match = true;
    }

    /// Answer every PUT that carries an `If-None-Match` header with 501 and
    /// store nothing, as a bucket that says it has no conditional writes.
    pub fn refuse_if_none_match(&self) {
        lock(&self.state).refuse_if_none_match = true;
    }

    /// Hold every reply for `latency` before sending it, as a bucket across
    /// a network would. Zero, the default, answers at once.
    pub fn set_latency(&self, latency: Duration) {
        lock(&self.state).latency = latency;
    }

    /// Send every reply's body at `bytes_per_second`.
    pub fn set_speed(&self, bytes_per_second: u64) {
        lock(&self.state).speed = Some(bytes_per_second);
    }
}

// -- a key that changes, or starts to fail, at a chosen request --

/// What happens to a key once a chosen request for it has been handled.
#[derive(Debug, Clone)]
enum TurnAct {
    /// Store these bytes under the key; `None` removes the object.
    Put(Option<Vec<u8>>),
    /// Answer every later request of the same method for the key with this
    /// status.
    Fail(u16),
    /// Hold the reply to the next request this names.
    Hold(Hold),
}

/// See [`FakeS3::put_in_turn`] and [`FakeS3::fail_later`].
#[derive(Debug, Clone)]
struct Turn {
    method: String,
    key: String,
    /// How many more matching requests are handled before `act` happens.
    left: usize,
    act: TurnAct,
}

impl FakeS3 {
    /// Change the object under `key` once per request: when the first
    /// `method` request for exactly `key` from now on has been handled and
    /// before it is answered, store the first of `copies` there, after the
    /// second the second, and so on. `None` in `copies` removes the object.
    /// A writer that is faster than the command every time looks like this.
    pub fn put_in_turn(&self, method: &str, key: &str, copies: &[Option<Vec<u8>>]) {
        for (at, copy) in copies.iter().enumerate() {
            self.push_turn(method, key, at + 1, TurnAct::Put(copy.clone()));
        }
    }

    /// Answer the next `handled` `method` requests for exactly `key` as
    /// usual, and every one after them with `status`. `handled` is 1 or
    /// more, and 0 acts like 1; [`FakeS3::fail`] fails them from the next
    /// request on.
    ///
    /// Handling a request and counting it take the lock separately, here and
    /// in [`FakeS3::put_in_turn`], so the count is exact only for requests sent
    /// one after another.
    pub fn fail_later(&self, method: &str, key: &str, status: u16, handled: usize) {
        self.push_turn(method, key, handled, TurnAct::Fail(status));
    }

    /// [`FakeS3::hold`] for `method` and `key`, set up only once the next
    /// request that `after` names, a method and a key, has been handled. The
    /// requests for `key` before that one are answered as usual.
    pub fn hold_after(&self, after: (&str, &str), method: &str, key: &str, duration: Duration) {
        let hold = Hold {
            method: method.to_string(),
            key: key.to_string(),
            duration,
        };
        self.push_turn(after.0, after.1, 1, TurnAct::Hold(hold));
    }

    fn push_turn(&self, method: &str, key: &str, left: usize, act: TurnAct) {
        lock(&self.state).turns.push(Turn {
            method: method.to_string(),
            key: key.to_string(),
            left,
            act,
        });
    }
}

/// Count `req` for every [`Turn`] it matches, and run, and forget, the ones
/// whose request it is.
fn take_turns(req: &Incoming, bucket: &str, state: &Mutex<State>) {
    let Some((method, key)) = target(req, bucket) else {
        return;
    };
    let mut st = lock(state);
    let mut due = Vec::new();
    st.turns.retain_mut(|t| {
        if t.method != method || t.key != key {
            return true;
        }
        t.left = t.left.saturating_sub(1);
        if t.left == 0 {
            due.push(t.act.clone());
        }
        t.left > 0
    });
    for act in due {
        match act {
            TurnAct::Put(Some(bytes)) => {
                st.modified.insert(key.to_string(), SystemTime::now());
                st.objects.insert(key.to_string(), bytes);
            }
            TurnAct::Put(None) => {
                st.modified.remove(key);
                st.objects.remove(key);
            }
            TurnAct::Fail(status) => st.faults.push(Fault {
                method: method.to_string(),
                key: Some(key.to_string()),
                status,
                store: false,
                garble: false,
                remaining: None,
            }),
            TurnAct::Hold(hold) => st.holds.push(hold),
        }
    }
}

impl Drop for FakeS3 {
    fn drop(&mut self) {
        lock(&self.state).shutdown = true;
        // Unblock the accept loop.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// A parsed request line plus its body.
struct Incoming {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    body: Vec<u8>,
    access_key: Option<String>,
    /// The `If-Match` header, when the request carried one.
    if_match: Option<String>,
    /// The `If-None-Match` header, when the request carried one.
    if_none_match: Option<String>,
    /// The `Range` header, when the request carried one.
    range: Option<String>,
}

fn read_request(stream: &TcpStream) -> Option<Incoming> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut content_length = 0usize;
    let mut access_key = None;
    let mut if_match = None;
    let mut if_none_match = None;
    let mut range = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((name, value)) = h.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
            if name.trim().eq_ignore_ascii_case("authorization") {
                access_key = value
                    .split("Credential=")
                    .nth(1)
                    .and_then(|rest| rest.split('/').next())
                    .map(str::to_string);
            }
            if name.trim().eq_ignore_ascii_case("if-match") {
                if_match = Some(value.trim().to_string());
            }
            if name.trim().eq_ignore_ascii_case("if-none-match") {
                if_none_match = Some(value.trim().to_string());
            }
            if name.trim().eq_ignore_ascii_case("range") {
                range = Some(value.trim().to_string());
            }
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).ok()?;

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    let query = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    Some(Incoming {
        method,
        path: percent_decode(&path),
        query,
        body,
        access_key,
        if_match,
        if_none_match,
        range,
    })
}

/// The inclusive byte range a `Range: bytes=<first>-[<last>]` header asks
/// of an object `len` bytes long: `Some(Ok(..))` for a range that starts
/// inside the object (its end cut to the object's), `Some(Err(()))` for one
/// that doesn't (S3 answers 416), `None` for a header that isn't one such
/// range, which S3 ignores.
fn byte_range(header: &str, len: usize) -> Option<Result<(usize, usize), ()>> {
    let spec = header.strip_prefix("bytes=")?;
    let (first, last) = spec.split_once('-')?;
    let first: usize = first.trim().parse().ok()?;
    let last: Option<usize> = match last.trim() {
        "" => None,
        l => Some(l.parse().ok()?),
    };
    if last.is_some_and(|l| l < first) {
        return None;
    }
    if first >= len {
        return Some(Err(()));
    }
    Some(Ok((first, last.unwrap_or(len - 1).min(len - 1))))
}

/// `s` in the `url` encoding S3 answers an `encoding-type=url` listing in:
/// form encoding, a space as `+` and every other byte outside
/// `[A-Za-z0-9*._-]` as `%XX`.
fn url_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// One response: status, extra headers, body. HEAD responses carry no body
/// and advertise none.
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

/// An object's ETag, quoted as S3 sends it: the MD5 of its content, so a
/// changed object gets a new one in a listing, a GET, a HEAD and a PUT's
/// reply alike.
fn etag(bytes: &[u8]) -> String {
    format!("\"{:x}\"", md5::compute(bytes))
}

impl Reply {
    fn ok(body: Vec<u8>) -> Self {
        Reply {
            status: 200,
            headers: Vec::new(),
            body,
        }
    }

    fn error(status: u16, code: &str, message: &str) -> Self {
        Reply {
            status,
            headers: vec![("Content-Type", "application/xml".to_string())],
            body: format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <Error><Code>{}</Code><Message>{}</Message></Error>",
                code,
                xml_escape(message)
            )
            .into_bytes(),
        }
    }
}

/// Take the endpoint's `id` off the front of `req`'s path, which leaves
/// `/<bucket>/<key>`. False when the path doesn't start with it: the request
/// was meant for another endpoint.
fn take_id(req: &mut Incoming, id: &str) -> bool {
    let rest = req
        .path
        .strip_prefix('/')
        .and_then(|p| p.strip_prefix(id))
        .filter(|p| p.starts_with('/'))
        .map(str::to_string);
    match rest {
        Some(path) => {
            req.path = path;
            true
        }
        None => false,
    }
}

fn serve(stream: TcpStream, id: &str, bucket: &str, state: &Mutex<State>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Some(mut req) = read_request(&stream) else {
        return;
    };
    if !take_id(&mut req, id) {
        eprintln!(
            "fake s3: ignored {} {}, which isn't addressed to this endpoint",
            req.method, req.path
        );
        return;
    }
    let (reply, seq) = answer(&req, bucket, state);
    // Before the reply goes out, so the client's next request already
    // sees what the trigger stored.
    fire_triggers(&req, bucket, state);
    take_turns(&req, bucket, state);
    if let Some(hold) = take_hold(&req, bucket, state) {
        thread::sleep(hold);
    }
    if let Some(stall) = find_stall(&req, bucket, state) {
        thread::sleep(stall);
    }
    wait_gathered(&req, bucket, state);
    let latency = lock(state).latency;
    if !latency.is_zero() {
        thread::sleep(latency);
    }
    let flaws = flaws_of(&req, bucket, state);
    let speed = lock(state).speed;
    let sent = write_reply(stream, &req.method, &reply, &flaws, speed);
    let mut st = lock(state);
    if let Some(r) = st.requests.iter_mut().find(|r| r.seq == seq) {
        r.body_sent = sent;
    }
}

/// The method and key a hold or a trigger names `req` by: a listing is
/// method `LIST` with its prefix as the key. `None` for a request outside
/// the bucket.
fn target<'a>(req: &'a Incoming, bucket: &str) -> Option<(&'a str, &'a str)> {
    let rest = req.path.strip_prefix('/').unwrap_or(&req.path);
    let key = match rest.split_once('/') {
        Some((b, k)) if b == bucket => k,
        _ => return None,
    };
    let param = |name: &str| {
        req.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    Some(if req.method == "GET" && param("list-type") == Some("2") {
        ("LIST", param("prefix").unwrap_or_default())
    } else {
        (req.method.as_str(), key)
    })
}

/// What is changed about the answer to `req`.
fn flaws_of(req: &Incoming, bucket: &str, state: &Mutex<State>) -> Vec<Flaw> {
    let Some(("GET", key)) = target(req, bucket) else {
        return Vec::new();
    };
    lock(state)
        .flaws
        .iter()
        .filter(|(at, _)| at == key)
        .map(|(_, flaw)| flaw.clone())
        .filter(|flaw| match flaw {
            Flaw::Cut { from, .. } => starts_at(req.range.as_deref(), *from),
            _ => true,
        })
        .collect()
}

/// Forget, and return, the first hold `req` matches.
fn take_hold(req: &Incoming, bucket: &str, state: &Mutex<State>) -> Option<Duration> {
    let (method, key) = target(req, bucket)?;
    let mut st = lock(state);
    let at = st
        .holds
        .iter()
        .position(|h| h.method == method && h.key == key)?;
    Some(st.holds.remove(at).duration)
}

/// How long the first stall `req` matches holds its reply. Unlike a hold,
/// the stall stays for the requests after it.
fn find_stall(req: &Incoming, bucket: &str, state: &Mutex<State>) -> Option<Duration> {
    let (method, key) = target(req, bucket)?;
    let st = lock(state);
    let at = st
        .stalls
        .iter()
        .position(|h| h.method == method && h.key == key)?;
    Some(st.stalls[at].duration)
}

/// Count `req` towards the gathers it belongs to, and wait until each has
/// every request it waits for.
fn wait_gathered(req: &Incoming, bucket: &str, state: &Mutex<State>) {
    let Some((method, key)) = target(req, bucket) else {
        return;
    };
    for g in &mut lock(state).gathers {
        if g.method == method {
            g.missing.remove(key);
        }
    }
    loop {
        {
            let st = lock(state);
            let waits =
                |g: &Gather| g.method == method && g.keys.contains(key) && !g.missing.is_empty();
            if st.shutdown || !st.gathers.iter().any(waits) {
                return;
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Run, and forget, the triggers `req` matches.
fn fire_triggers(req: &Incoming, bucket: &str, state: &Mutex<State>) {
    let Some((method, key)) = target(req, bucket) else {
        return;
    };
    let mut st = lock(state);
    let (fired, kept): (Vec<Trigger>, Vec<Trigger>) = std::mem::take(&mut st.triggers)
        .into_iter()
        .partition(|t| t.method == method && t.key == key);
    st.triggers = kept;
    for t in fired {
        match t.bytes {
            Some(bytes) => {
                st.modified.insert(t.put_key.clone(), SystemTime::now());
                st.objects.insert(t.put_key, bytes);
            }
            None => {
                st.modified.remove(&t.put_key);
                st.objects.remove(&t.put_key);
            }
        }
    }
}

/// Record `req` and answer it; the number is the one its record carries.
fn answer(req: &Incoming, bucket: &str, state: &Mutex<State>) -> (Reply, u64) {
    let seq = {
        let mut st = lock(state);
        st.received += 1;
        st.received
    };
    (answer_as(req, bucket, state, seq), seq)
}

fn answer_as(req: &Incoming, bucket: &str, state: &Mutex<State>, seq: u64) -> Reply {
    let rest = req.path.strip_prefix('/').unwrap_or(&req.path);
    let (named_bucket, key) = match rest.split_once('/') {
        Some((b, k)) => (b, k.to_string()),
        None => (rest, String::new()),
    };
    let param = |name: &str| {
        req.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let is_list = req.method == "GET" && param("list-type").as_deref() == Some("2");

    let mut st = lock(state);
    st.requests.push(Request {
        method: req.method.clone(),
        key: if is_list { String::new() } else { key.clone() },
        list_prefix: if is_list {
            Some(param("prefix").unwrap_or_default())
        } else {
            None
        },
        delimiter: param("delimiter").filter(|d| is_list && !d.is_empty()),
        access_key: req.access_key.clone(),
        range: req.range.clone(),
        if_match: req.if_match.clone(),
        if_none_match: req.if_none_match.clone(),
        url_encoded: is_list && param("encoding-type").as_deref() == Some("url"),
        body_sent: 0,
        at: Instant::now(),
        seq,
    });

    if named_bucket != bucket {
        return Reply::error(404, "NoSuchBucket", "The specified bucket does not exist");
    }
    let (fault_method, fault_key) = if is_list {
        ("LIST".to_string(), param("prefix").unwrap_or_default())
    } else {
        (req.method.clone(), key.clone())
    };
    if let Some(at) = st
        .faults
        .iter()
        .position(|f| f.matches(&fault_method, &fault_key))
    {
        let fault = st.faults[at].clone();
        if let Some(n) = fault.remaining {
            if n <= 1 {
                st.faults.remove(at);
            } else {
                st.faults[at].remaining = Some(n - 1);
            }
        }
        if fault.store {
            st.modified.insert(key.clone(), SystemTime::now());
            st.objects.insert(key.clone(), req.body.clone());
        }
        if fault.garble {
            return Reply::ok(b"<ListBucketResult><Contents><Key>".to_vec());
        }
        return Reply::error(fault.status, "InternalError", "injected failure");
    }

    if is_list {
        let prefix = param("prefix").unwrap_or_default();
        let delimiter = param("delimiter").filter(|d| !d.is_empty());
        let after = param("continuation-token")
            .or_else(|| param("start-after"))
            .filter(|t| !t.is_empty());
        let ended = st
            .ended
            .iter()
            .find(|(at, _)| *at == prefix && after.is_none())
            .map(|(_, truncated)| *truncated);
        let encoded = param("encoding-type").as_deref() == Some("url");
        return Reply::ok(list_xml(
            bucket,
            &st.objects,
            &st.modified,
            &prefix,
            delimiter.as_deref(),
            after.as_deref(),
            encoded,
            ended,
        ));
    }

    let whole = st
        .flaws
        .iter()
        .any(|(at, flaw)| *at == key && matches!(flaw, Flaw::WholeObject));
    match req.method.as_str() {
        "GET" => match st.objects.get(&key) {
            Some(bytes) => match req
                .range
                .as_deref()
                .filter(|_| !whole)
                .and_then(|r| byte_range(r, bytes.len()))
            {
                Some(Ok((first, last))) => Reply {
                    status: 206,
                    headers: vec![
                        ("ETag", etag(bytes)),
                        (
                            "Content-Range",
                            format!("bytes {first}-{last}/{}", bytes.len()),
                        ),
                    ],
                    body: bytes[first..=last].to_vec(),
                },
                Some(Err(())) => Reply::error(
                    416,
                    "InvalidRange",
                    "The requested range is not satisfiable",
                ),
                None => Reply {
                    status: 200,
                    headers: vec![("ETag", etag(bytes))],
                    body: bytes.clone(),
                },
            },
            None => Reply::error(404, "NoSuchKey", "The specified key does not exist."),
        },
        "HEAD" => match st.objects.get(&key) {
            Some(bytes) => Reply {
                status: 200,
                headers: vec![("ETag", etag(bytes))],
                body: Vec::new(),
            },
            None => Reply {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            },
        },
        "PUT" => {
            if st.refuse_if_none_match && req.if_none_match.is_some() {
                return Reply::error(501, "NotImplemented", "no conditional writes here");
            }
            let current = st.objects.get(&key).map(|bytes| etag(bytes));
            let unquote = |t: &str| t.trim().trim_matches('"').to_string();
            let failed = match (&req.if_match, &req.if_none_match) {
                (Some(want), _) => current.as_deref().map(unquote) != Some(unquote(want)),
                (None, Some(any)) if any.trim() == "*" => {
                    current.is_some() && !st.ignore_if_none_match
                }
                _ => false,
            };
            if failed {
                return Reply::error(
                    412,
                    "PreconditionFailed",
                    "At least one of the pre-conditions you specified did not hold",
                );
            }
            let tag = etag(&req.body);
            st.modified.insert(key.clone(), SystemTime::now());
            st.objects.insert(key, req.body.clone());
            Reply {
                status: 200,
                headers: vec![("ETag", tag)],
                body: Vec::new(),
            }
        }
        "DELETE" => {
            st.objects.remove(&key);
            Reply {
                status: 204,
                headers: Vec::new(),
                body: Vec::new(),
            }
        }
        _ => Reply::error(405, "MethodNotAllowed", "method not allowed"),
    }
}

/// Most entries (keys and common prefixes) one listing page holds, as S3
/// answers by default.
const PAGE_KEYS: usize = 1000;

/// A ListObjectsV2 result: keys under `prefix`, with keys that hold
/// `delimiter` past the prefix rolled up into common prefixes, at most
/// [`PAGE_KEYS`] entries a page. A page that stops short says so and names
/// its last entry as the token the next page starts after.
///
/// `encoded` answers an `encoding-type=url` listing as S3 does: the page
/// says `<EncodingType>url</EncodingType>` and every key, prefix and
/// delimiter in it is URL-encoded. Otherwise they are sent as stored,
/// XML-escaped only, so a control character in a key reaches the client
/// raw.
///
/// `ended` gives a page that stops short no token, and is what the page then
/// says of being truncated.
#[allow(clippy::too_many_arguments)]
fn list_xml(
    bucket: &str,
    objects: &BTreeMap<String, Vec<u8>>,
    modified: &BTreeMap<String, SystemTime>,
    prefix: &str,
    delimiter: Option<&str>,
    after_token: Option<&str>,
    encoded: bool,
    ended: Option<bool>,
) -> Vec<u8> {
    let field = |s: &str| {
        if encoded {
            url_encode(s)
        } else {
            xml_escape(s)
        }
    };
    let mut contents = Vec::new();
    let mut common: Vec<String> = Vec::new();
    let mut entries = 0usize;
    let mut next_token: Option<String> = None;
    for (key, bytes) in objects.range(prefix.to_string()..) {
        let Some(after) = key.strip_prefix(prefix) else {
            break;
        };
        let entry = delimiter
            .and_then(|d| after.find(d).map(|i| (d, i)))
            .map(|(d, i)| format!("{}{}", prefix, &after[..i + d.len()]));
        let name = entry.clone().unwrap_or_else(|| key.clone());
        if after_token.is_some_and(|t| name.as_str() <= t) {
            continue;
        }
        if let Some(rolled) = &entry {
            if common.last() == Some(rolled) {
                continue;
            }
        }
        if entries == PAGE_KEYS {
            next_token = Some(
                common
                    .last()
                    .into_iter()
                    .chain(
                        contents
                            .last()
                            .map(|(k, _, _, _): &(String, usize, String, String)| k),
                    )
                    .max()
                    .cloned()
                    .unwrap_or_default(),
            );
            break;
        }
        entries += 1;
        match entry {
            Some(rolled) => common.push(rolled),
            None => contents.push((
                key.clone(),
                bytes.len(),
                etag(bytes),
                rfc3339_millis(modified.get(key).copied().unwrap_or(UNIX_EPOCH)),
            )),
        }
    }

    let mut truncated = next_token.is_some();
    if let Some(says) = ended.filter(|_| truncated) {
        next_token = None;
        truncated = says;
    }

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
    );
    xml.push_str(&format!("<Name>{}</Name>", xml_escape(bucket)));
    xml.push_str(&format!("<Prefix>{}</Prefix>", field(prefix)));
    if let Some(d) = delimiter {
        xml.push_str(&format!("<Delimiter>{}</Delimiter>", field(d)));
    }
    if encoded {
        xml.push_str("<EncodingType>url</EncodingType>");
    }
    xml.push_str(&format!(
        "<KeyCount>{}</KeyCount><MaxKeys>{PAGE_KEYS}</MaxKeys><IsTruncated>{}</IsTruncated>",
        contents.len() + common.len(),
        truncated
    ));
    if let Some(token) = &next_token {
        xml.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            xml_escape(token)
        ));
    }
    for (key, size, tag, modified) in &contents {
        xml.push_str(&format!(
            "<Contents><Key>{}</Key><LastModified>{}</LastModified>\
             <ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass>\
             </Contents>",
            field(key),
            modified,
            xml_escape(tag),
            size
        ));
    }
    for p in &common {
        xml.push_str(&format!(
            "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
            field(p)
        ));
    }
    xml.push_str("</ListBucketResult>");
    xml.into_bytes()
}

/// `at` as an HTTP `Date`: `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn http_date(at: SystemTime) -> String {
    let stamp = rfc3339_millis(at);
    let days = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 86_400;
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][(days % 7) as usize];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][stamp[5..7].parse::<usize>().unwrap() - 1];
    format!(
        "{weekday}, {} {month} {} {} GMT",
        &stamp[8..10],
        &stamp[0..4],
        &stamp[11..19]
    )
}

/// `at` as S3 lists a LastModified: `YYYY-MM-DDTHH:MM:SS.sssZ`, UTC.
pub fn rfc3339_millis(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Days since the epoch to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Write `reply`, changed as `flaws` says, and close the connection. Returns
/// how many body bytes went out before the body ended or the client hung up.
fn write_reply(
    mut stream: TcpStream,
    method: &str,
    reply: &Reply,
    flaws: &[Flaw],
    speed: Option<u64>,
) -> usize {
    let reason = match reply.status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };
    // A HEAD response has no body, and says so: the client must not wait
    // for bytes that never come.
    let body: &[u8] = if method == "HEAD" { &[] } else { &reply.body };
    let chunked = flaws.iter().any(|f| matches!(f, Flaw::Chunked));
    let no_length = flaws.iter().any(|f| matches!(f, Flaw::NoLength));
    let cut = flaws.iter().find_map(|f| match f {
        Flaw::Cut { keep, .. } => Some(*keep),
        _ => None,
    });
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        reply.status, reason
    );
    if chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    } else if !no_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    // Every S3 answer carries the bucket's clock, which a floor's effect
    // is judged on.
    head.push_str(&format!("Date: {}\r\n", http_date(SystemTime::now())));
    for (name, value) in &reply.headers {
        head.push_str(&format!("{}: {}\r\n", name, value));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() {
        return 0;
    }
    let body = &body[..cut.unwrap_or(body.len()).min(body.len())];
    let mut sent = 0;
    for chunk in body.chunks(64 * 1024) {
        let framed = if chunked {
            [format!("{:x}\r\n", chunk.len()).as_bytes(), chunk, b"\r\n"].concat()
        } else {
            chunk.to_vec()
        };
        if let Some(speed) = speed {
            thread::sleep(Duration::from_secs_f64(chunk.len() as f64 / speed as f64));
        }
        if stream.write_all(&framed).is_err() {
            break;
        }
        sent += chunk.len();
    }
    if chunked && cut.is_none() {
        let _ = stream.write_all(b"0\r\n\r\n");
    }
    let _ = stream.flush();
    sent
}
