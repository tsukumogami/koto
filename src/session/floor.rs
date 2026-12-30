//! The bucket's version floor (koto#669): the oldest koto release that may
//! write a cloud bucket.
//!
//! The floor is recorded as empty objects at the bucket root named
//! `koto-floor.v1.<X>.<Y>.<Z>`, one per raise. It's the highest release
//! among the valid keys, and that key's `LastModified` is the raise time on
//! the bucket's own clock. A writer reads it with one listing of
//! [`FLOOR_PREFIX`] and remembers the keys on the host for [`FLOOR_WINDOW`]
//! (`cloud-floor.json` in the koto home), so a warm host's writes cost no
//! request. Root listings koto makes elsewhere ask with delimiter `/` and
//! keep only workspace prefixes, so no build mistakes a floor key for a
//! workspace.
//!
//! A build below the floor writes nothing to the bucket: the CLI refuses
//! before it starts ([`crate::cli`]'s pre-check), and every write through
//! [`crate::session::gated::GatedBucket`] checks again. A floor this build
//! can't read (a malformed `v1.` key, another format's key, a truncated
//! page) or isn't allowed to list fails closed, naming the cause.
//!
//! `docs/designs/DESIGN-bucket-version-floor.md` is the design.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Every key the floor uses starts here. The whole name space is reserved.
pub const FLOOR_PREFIX: &str = "koto-floor.";

/// The keys of floor format 1.
pub const FLOOR_V1_PREFIX: &str = "koto-floor.v1.";

/// How long a host trusts a floor listing before it lists again. A
/// setting may lower it; nothing raises it.
pub const FLOOR_WINDOW: Duration = Duration::from_secs(300);

/// How long after a host's window closes a write that passed its check
/// can still land: the request timeout twice (a request and rust-s3's one
/// retry) and a minute for listing lag and frontend clocks.
pub const FLOOR_MARGIN: Duration =
    Duration::from_secs(crate::session::cloud::REQUEST_TIMEOUT.as_secs() * 2 + 60);

/// A koto release, `X.Y.Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Release {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Release {
    /// `X.Y.Z` with each part a decimal integer and no leading zero, and
    /// nothing else.
    pub fn parse(s: &str) -> Option<Release> {
        let mut parts = s.split('.');
        let mut next = || -> Option<u64> {
            let p = parts.next()?;
            let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
            if !digits || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            p.parse().ok()
        };
        let release = Release {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(release)
    }

    /// The floor key that records this release.
    pub fn key(&self) -> String {
        format!("{FLOOR_V1_PREFIX}{self}")
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The release a build is, as a floor compares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Running {
    release: Release,
    /// A bare `X.Y.Z-dev`, Cargo's version between releases: just below
    /// `release`.
    before: bool,
}

impl Running {
    /// This build, from `KOTO_VERSION`.
    pub fn current() -> Option<Running> {
        Running::parse(env!("KOTO_VERSION"))
    }

    /// `X.Y.Z` (an exact tag) and `X.Y.Z-dev+<hash>` (commits after tag
    /// X.Y.Z) read as X.Y.Z; a bare `X.Y.Z-dev` reads as just below it.
    /// Anything else, `unknown` included, is `None`.
    pub fn parse(s: &str) -> Option<Running> {
        if let Some(rest) = s.strip_suffix("-dev") {
            return Release::parse(rest).map(|release| Running {
                release,
                before: true,
            });
        }
        let base = match s.split_once("-dev+") {
            Some((base, hash)) if !hash.is_empty() => base,
            Some(_) => return None,
            None => s,
        };
        Release::parse(base).map(|release| Running {
            release,
            before: false,
        })
    }

    /// Whether `running` meets `floor`. A build whose version doesn't read
    /// as a release meets no floor.
    pub fn meets(running: Option<&Running>, floor: &Release) -> bool {
        match running {
            None => false,
            Some(r) if r.before => r.release > *floor,
            Some(r) => r.release >= *floor,
        }
    }
}

impl fmt::Display for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.before {
            write!(f, "{}-dev", self.release)
        } else {
            write!(f, "{}", self.release)
        }
    }
}

/// The version string this build reports, for messages.
pub fn running_label() -> &'static str {
    env!("KOTO_VERSION")
}

/// One object a floor listing returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub last_modified: String,
}

/// What the bucket says the floor is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloorAnswer {
    /// No floor key: no floor.
    None,
    /// The floor, the key that sets it and when the bucket wrote that key.
    Floor {
        floor: Release,
        key: String,
        raised_at: Option<SystemTime>,
    },
    /// A key under [`FLOOR_PREFIX`] this build can't read, or a listing
    /// that came back truncated. Fails closed.
    Unreadable { key: String },
    /// The bucket refused the listing (401 or 403). Fails closed.
    Denied,
    /// The bucket didn't answer. Every write in the process is withheld
    /// and owed; only the one write that asked, when its own end time cut
    /// the listing off ([`FloorGuard::answer`]).
    NoAnswer,
}

/// The floor a listing of [`FLOOR_PREFIX`] says, from its objects and
/// whether the page was truncated.
pub fn answer_from_listing(objects: &[Listed], truncated: bool) -> FloorAnswer {
    if truncated {
        return FloorAnswer::Unreadable {
            key: objects
                .last()
                .map(|o| o.key.clone())
                .unwrap_or_else(|| FLOOR_PREFIX.to_string()),
        };
    }
    let mut best: Option<(Release, &Listed)> = None;
    for object in objects.iter().filter(|o| o.key.starts_with(FLOOR_PREFIX)) {
        let Some(release) = object
            .key
            .strip_prefix(FLOOR_V1_PREFIX)
            .and_then(Release::parse)
        else {
            return FloorAnswer::Unreadable {
                key: object.key.clone(),
            };
        };
        if best.is_none_or(|(b, _)| release > b) {
            best = Some((release, object));
        }
    }
    match best {
        None => FloorAnswer::None,
        Some((floor, object)) => FloorAnswer::Floor {
            floor,
            key: object.key.clone(),
            raised_at: crate::engine::wake::parse_rfc3339_millis(&object.last_modified),
        },
    }
}

/// When a floor raised at `raised_at` binds every floor-aware writer: one
/// window for each host to list again, and the margin for a write already
/// in flight.
pub fn effective_at(raised_at: SystemTime) -> SystemTime {
    raised_at + FLOOR_WINDOW + FLOOR_MARGIN
}

/// An HTTP `Date` header (IMF-fixdate, `Sun, 06 Nov 1994 08:49:37 GMT`) as
/// a time. The bucket's "now".
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    let rest = s.trim().split_once(", ")?.1;
    let mut f = rest.split(' ');
    let day: u64 = f.next()?.parse().ok()?;
    let month = match f.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = f.next()?.parse().ok()?;
    let mut hms = f.next()?.split(':');
    let h: u64 = hms.next()?.parse().ok()?;
    let m: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if f.next()? != "GMT"
        || f.next().is_some()
        || h > 23
        || m > 59
        || sec > 60
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let days = days_from_civil(year, month, day as i64);
    if days < 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(days as u64 * 86_400 + h * 3600 + m * 60 + sec))
}

/// Days from 1970-01-01 to the given civil date (Howard Hinnant's
/// algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------
// The host memo
// ---------------------------------------------------------------------

/// The host memo, in the koto home beside `cloud-index.json`.
pub const MEMO_FILE: &str = "cloud-floor.json";

/// The most bytes of [`MEMO_FILE`] a host reads; a larger file is ignored.
const MAX_MEMO_BYTES: u64 = 16 * 1024;

/// The most buckets one memo file remembers; the oldest entry goes first.
const MAX_MEMO_ENTRIES: usize = 16;

/// The most keys one memo entry keeps. A listing with more is answered but
/// not remembered.
const MAX_MEMO_KEYS: usize = 64;

const MEMO_VERSION: u64 = 1;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct MemoFile {
    version: u64,
    entries: Vec<MemoEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct MemoEntry {
    endpoint: String,
    bucket: String,
    /// The floor keys the last answered listing returned, with their
    /// `LastModified`.
    keys: Vec<MemoKey>,
    /// Host time the listing was sent.
    read_at: String,
    /// The highest floor this host has seen for the bucket. Only rises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    highest_seen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct MemoKey {
    key: String,
    last_modified: String,
}

fn load_memo(dir: &Path) -> MemoFile {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(dir.join(MEMO_FILE)) else {
        return MemoFile::default();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_MEMO_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_MEMO_BYTES
    {
        return MemoFile::default();
    }
    match serde_json::from_slice::<MemoFile>(&bytes) {
        Ok(memo) if memo.version == MEMO_VERSION => memo,
        _ => MemoFile::default(),
    }
}

fn save_memo(dir: &Path, memo: &MemoFile) {
    let Ok(bytes) = serde_json::to_vec(memo) else {
        return;
    };
    // The koto home may not exist yet: the first command on a host lists
    // the floor before it creates anything else there.
    if bytes.len() as u64 > MAX_MEMO_BYTES || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".{}.{}.tmp", MEMO_FILE, std::process::id()));
    if crate::session::name_index::write_private(&tmp, &bytes).is_err()
        || std::fs::rename(&tmp, dir.join(MEMO_FILE)).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------------
// The per-process guard
// ---------------------------------------------------------------------

/// What one floor listing returned: its objects and whether the page was
/// truncated, or the request's error.
pub type ListResult = Result<(Vec<Listed>, bool), s3::error::S3Error>;

/// The process's floor answer for one endpoint and bucket, shared by the
/// CLI's pre-check and every gated bucket built for that bucket, so they
/// read one answer. [`FloorGuard::for_bucket`] hands out one per endpoint
/// and bucket per process.
#[derive(Debug)]
pub struct FloorGuard {
    endpoint: String,
    bucket: String,
    memo_dir: Option<PathBuf>,
    window: Duration,
    held: Mutex<Option<(FloorAnswer, Instant)>>,
}

type GuardMap = HashMap<(String, String), Arc<FloorGuard>>;

fn guards() -> &'static Mutex<GuardMap> {
    static GUARDS: OnceLock<Mutex<GuardMap>> = OnceLock::new();
    GUARDS.get_or_init(Mutex::default)
}

/// Lowers [`FLOOR_WINDOW`] for this process, in whole seconds. Only ever
/// lowers it: a larger value is ignored.
pub const WINDOW_ENV: &str = "KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS";

fn window() -> Duration {
    std::env::var(WINDOW_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .filter(|w| *w < FLOOR_WINDOW)
        .unwrap_or(FLOOR_WINDOW)
}

impl FloorGuard {
    /// The guard for `endpoint` and `bucket`, remembering its answers in
    /// the koto home.
    pub fn for_bucket(endpoint: &str, bucket: &str) -> Arc<FloorGuard> {
        let endpoint = crate::session::name_index::memo_endpoint(endpoint);
        let mut map = guards().lock().unwrap_or_else(|e| e.into_inner());
        map.entry((endpoint.clone(), bucket.to_string()))
            .or_insert_with(|| {
                Arc::new(FloorGuard {
                    endpoint,
                    bucket: bucket.to_string(),
                    memo_dir: crate::koto_home::koto_home(),
                    window: window(),
                    held: Mutex::new(None),
                })
            })
            .clone()
    }

    /// A guard with the given memo directory and window, for tests.
    #[cfg(test)]
    pub(crate) fn detached(memo_dir: Option<PathBuf>, window: Duration) -> FloorGuard {
        FloorGuard {
            endpoint: "http://127.0.0.1:1".to_string(),
            bucket: "test-bucket".to_string(),
            memo_dir,
            window,
            held: Mutex::new(None),
        }
    }

    /// The bucket this guard answers for.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The process's answer: the one it holds while younger than the
    /// window, else the memo while younger than the window, else one
    /// listing through `list`. A listing that got no answer is held for
    /// the rest of the process, so a command asks once. One that koto itself
    /// stopped waiting for, at the end time of the write that asked
    /// ([`GatedBucket::ending_at`](crate::session::gated::GatedBucket)), says
    /// nothing about the bucket: that write is withheld, nothing is held,
    /// and the next write asks again with its own time.
    pub fn answer(&self, list: impl FnOnce() -> ListResult) -> FloorAnswer {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((answer, at)) = held.as_ref() {
            if *answer == FloorAnswer::NoAnswer || at.elapsed() < self.window {
                return answer.clone();
            }
        }
        if let Some((answer, age)) = self.memo_answer().filter(|(_, age)| *age < self.window) {
            let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            *held = Some((answer.clone(), at));
            return answer;
        }
        let read_at = SystemTime::now();
        let answer = match list() {
            Ok((objects, truncated)) => {
                let answer = answer_from_listing(&objects, truncated);
                if matches!(answer, FloorAnswer::None | FloorAnswer::Floor { .. }) {
                    self.remember(&objects, &answer, read_at);
                }
                answer
            }
            Err(s3::error::S3Error::HttpFailWithBody(401 | 403, _)) => FloorAnswer::Denied,
            Err(e) if crate::session::gated::is_cut_off(&e) => return FloorAnswer::NoAnswer,
            Err(_) => FloorAnswer::NoAnswer,
        };
        *held = Some((answer.clone(), Instant::now()));
        answer
    }

    /// Let go of the answer this process holds, so that the next write asks
    /// the memo or the bucket anew.
    pub(crate) fn drop_answer(&self) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// What the memo says, and how old it is, whatever its age. `None`
    /// when there's no entry, or its time is in the future.
    pub fn memo_answer(&self) -> Option<(FloorAnswer, Duration)> {
        let dir = self.memo_dir.as_deref()?;
        let memo = load_memo(dir);
        let entry = memo
            .entries
            .iter()
            .find(|e| e.endpoint == self.endpoint && e.bucket == self.bucket)?;
        let read_at = crate::engine::types::parse_timestamp_to_systemtime(&entry.read_at)?;
        let age = SystemTime::now().duration_since(read_at).ok()?;
        let objects: Vec<Listed> = entry
            .keys
            .iter()
            .map(|k| Listed {
                key: k.key.clone(),
                last_modified: k.last_modified.clone(),
            })
            .collect();
        Some((answer_from_listing(&objects, false), age))
    }

    /// Record an answered listing in the memo, and warn once when its floor
    /// is below the highest this host has seen for the bucket.
    fn remember(&self, objects: &[Listed], answer: &FloorAnswer, read_at: SystemTime) {
        let Some(dir) = self.memo_dir.as_deref() else {
            return;
        };
        let mut memo = load_memo(dir);
        let previous = memo
            .entries
            .iter()
            .position(|e| e.endpoint == self.endpoint && e.bucket == self.bucket)
            .map(|i| memo.entries.remove(i));
        let seen = previous
            .as_ref()
            .and_then(|e| e.highest_seen.as_deref())
            .and_then(Release::parse);
        let floor = match answer {
            FloorAnswer::Floor { floor, .. } => Some(*floor),
            _ => None,
        };
        if let Some(seen) = seen.filter(|s| floor.is_none_or(|f| f < *s)) {
            eprintln!(
                "koto: warning: bucket {}'s version floor is {}, below the {seen} this host saw before; \
                 someone lowered or removed it",
                self.bucket,
                floor.map_or_else(|| "unset".to_string(), |f| f.to_string()),
            );
        }
        if objects.len() > MAX_MEMO_KEYS {
            memo.entries.extend(previous);
            return;
        }
        let highest = match (seen, floor) {
            (Some(s), Some(f)) => Some(s.max(f)),
            (s, f) => s.or(f),
        };
        memo.entries.push(MemoEntry {
            endpoint: self.endpoint.clone(),
            bucket: self.bucket.clone(),
            keys: objects
                .iter()
                .filter(|o| o.key.starts_with(FLOOR_PREFIX))
                .map(|o| MemoKey {
                    key: o.key.clone(),
                    last_modified: o.last_modified.clone(),
                })
                .collect(),
            read_at: crate::engine::types::iso8601_at(read_at),
            highest_seen: highest.map(|h| h.to_string()),
        });
        while memo.entries.len() > MAX_MEMO_ENTRIES {
            memo.entries.remove(0);
        }
        memo.version = MEMO_VERSION;
        save_memo(dir, &memo);
    }

    /// Record a listing an operator verb made, so the host is bound at
    /// once.
    pub fn record_listing(&self, objects: &[Listed]) {
        let answer = answer_from_listing(objects, false);
        if matches!(answer, FloorAnswer::None | FloorAnswer::Floor { .. }) {
            self.remember(objects, &answer, SystemTime::now());
            *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some((answer, Instant::now()));
        }
    }

    /// Whether this build may write: `Ok` for no floor or one it meets,
    /// else why not.
    pub fn check_write(&self, list: impl FnOnce() -> ListResult) -> Result<(), GateDenial> {
        decide(
            &self.answer(list),
            Running::current().as_ref(),
            &self.bucket,
        )
    }
}

/// Why the gate holds a write back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDenial {
    /// Refused: the floor says this build may not write, or can't be read.
    Refused(FloorRefusal),
    /// The floor read got no answer: the write is withheld and owed.
    Withheld,
}

/// The gate's decision on an answer, for a build that is `running`.
pub fn decide(
    answer: &FloorAnswer,
    running: Option<&Running>,
    bucket: &str,
) -> Result<(), GateDenial> {
    match answer {
        FloorAnswer::None => Ok(()),
        FloorAnswer::Floor { floor, .. } if Running::meets(running, floor) => Ok(()),
        FloorAnswer::Floor { floor, .. } => Err(GateDenial::Refused(FloorRefusal::Unmet {
            running: running.map_or_else(|| running_label().to_string(), |r| r.to_string()),
            floor: *floor,
            bucket: bucket.to_string(),
        })),
        FloorAnswer::Unreadable { key } => Err(GateDenial::Refused(FloorRefusal::Unreadable {
            key: key.clone(),
            bucket: bucket.to_string(),
        })),
        FloorAnswer::Denied => Err(GateDenial::Refused(FloorRefusal::Denied {
            bucket: bucket.to_string(),
        })),
        FloorAnswer::NoAnswer => Err(GateDenial::Withheld),
    }
}

// ---------------------------------------------------------------------
// The refusal
// ---------------------------------------------------------------------

/// How koto is upgraded, for a refused build's message.
pub const UPGRADE: &str =
    "curl -fsSL https://raw.githubusercontent.com/tsukumogami/koto/main/install.sh | bash";

/// A write refused because of the bucket's floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloorRefusal {
    /// This build is below the floor: `version_floor_unmet`.
    Unmet {
        running: String,
        floor: Release,
        bucket: String,
    },
    /// A floor key this build can't read, or a truncated listing:
    /// `version_floor_unreadable`.
    Unreadable { key: String, bucket: String },
    /// The bucket refused the floor listing: `version_floor_denied`.
    Denied { bucket: String },
}

impl FloorRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            FloorRefusal::Unmet { .. } => "version_floor_unmet",
            FloorRefusal::Unreadable { .. } => "version_floor_unreadable",
            FloorRefusal::Denied { .. } => "version_floor_denied",
        }
    }

    /// The one JSON object a refused command prints on stdout, exit 3.
    /// `applied` says whether the command wrote anything on this host
    /// before the refusal; the bucket never got a write either way.
    pub fn to_json(&self, applied: bool) -> serde_json::Value {
        let done = if applied {
            "nothing reached the bucket, and this host's copy keeps what it wrote"
        } else {
            "nothing was written"
        };
        let mut object = match self {
            FloorRefusal::Unmet {
                running,
                floor,
                bucket,
            } => serde_json::json!({
                "error": format!(
                    "version_floor_unmet: this koto is {running} and bucket {bucket} only accepts \
                     writes from {floor} or later; {done}. Upgrade koto and run the command again \
                     (koto session floor show prints the floor); reads still work"
                ),
                "running": running,
                "floor": floor.to_string(),
                "bucket": bucket,
                "upgrade": UPGRADE,
            }),
            FloorRefusal::Unreadable { key, bucket } => serde_json::json!({
                "error": format!(
                    "version_floor_unreadable: bucket {bucket} holds {key}, a version floor key \
                     this koto can't read, so it writes nothing there; {done}. A newer koto may \
                     read it; otherwise an operator removes the key (koto session floor show \
                     lists them); reads still work"
                ),
                "key": key,
                "bucket": bucket,
                "upgrade": UPGRADE,
            }),
            FloorRefusal::Denied { bucket } => serde_json::json!({
                "error": format!(
                    "version_floor_denied: bucket {bucket} refused this host's listing of its \
                     version floor ({FLOOR_PREFIX}), so koto writes nothing there; {done}. Grant \
                     these credentials ListBucket on prefix {FLOOR_PREFIX} and GetObject on \
                     {FLOOR_PREFIX}* keys; reads still work"
                ),
                "bucket": bucket,
            }),
        };
        object["code"] = self.code().into();
        object["applied"] = applied.into();
        object
    }
}

impl fmt::Display for FloorRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.to_json(false)["error"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        f.write_str(&text)
    }
}

impl std::error::Error for FloorRefusal {}

/// The floor refusal anywhere in `err`'s chain, including one a gated
/// write carried inside an [`s3::error::S3Error::Io`].
pub fn refusal_in(err: &anyhow::Error) -> Option<FloorRefusal> {
    err.chain().find_map(|cause| {
        cause.downcast_ref::<FloorRefusal>().cloned().or_else(|| {
            cause
                .downcast_ref::<s3::error::S3Error>()
                .and_then(refusal_in_s3)
                .or_else(|| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .and_then(|io| io.get_ref())
                        .and_then(|inner| inner.downcast_ref::<FloorRefusal>())
                        .cloned()
                })
        })
    })
}

/// The floor refusal a gated write's error carries, if any.
pub fn refusal_in_s3(e: &s3::error::S3Error) -> Option<FloorRefusal> {
    match e {
        s3::error::S3Error::Io(io) => io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<FloorRefusal>())
            .cloned(),
        _ => None,
    }
}

/// Process state the CLI reads at the end of a command: whether the
/// command is one the floor applies to, and the first refusal the gate
/// made. A gate refusal can be swallowed by the call site that met it (a
/// best-effort write that only warns), so the CLI asks here rather than
/// relying on the error reaching it.
struct Noted {
    checked: bool,
    refusal: Option<FloorRefusal>,
}

fn noted() -> &'static Mutex<Noted> {
    static NOTED: OnceLock<Mutex<Noted>> = OnceLock::new();
    NOTED.get_or_init(|| {
        Mutex::new(Noted {
            checked: false,
            refusal: None,
        })
    })
}

/// Mark this process's command as one the floor applies to.
pub fn set_checked_command() {
    noted().lock().unwrap_or_else(|e| e.into_inner()).checked = true;
}

/// Note a refusal the gate made.
pub fn note_refusal(refusal: &FloorRefusal) {
    let mut noted = noted().lock().unwrap_or_else(|e| e.into_inner());
    if noted.refusal.is_none() {
        noted.refusal = Some(refusal.clone());
    }
}

/// Whether the gate has refused a write of this process that no answer took.
pub(crate) fn refusal_noted() -> bool {
    let noted = noted().lock().unwrap_or_else(|e| e.into_inner());
    noted.refusal.is_some()
}

/// Drop the noted refusal, for a caller that names the write it met itself.
/// It must have seen none before that write ([`refusal_noted`]). Says whether
/// there was one.
pub(crate) fn drop_refusal() -> bool {
    let mut noted = noted().lock().unwrap_or_else(|e| e.into_inner());
    noted.refusal.take().is_some()
}

/// The first refusal the gate made, taken, when this process's command is
/// one the floor applies to. A read-only command's background writes are held back
/// all the same, but the command's own answer stands.
pub fn take_refusal_for_command() -> Option<FloorRefusal> {
    let mut noted = noted().lock().unwrap_or_else(|e| e.into_inner());
    if !noted.checked {
        return None;
    }
    noted.refusal.take()
}

// ---------------------------------------------------------------------
// Whether a floor is in effect, for replace and `show`
// ---------------------------------------------------------------------

/// A floor that meets what a caller requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloorEffect {
    /// Every floor-aware writer is bound by it, on the bucket's clock.
    InEffect {
        floor: Release,
        raised_at: SystemTime,
        effective_at: SystemTime,
    },
    /// It binds every writer at `effective_at`, `wait` from the bucket's
    /// now. Never a pass.
    Pending {
        floor: Release,
        effective_at: SystemTime,
        wait: Duration,
    },
}

/// Why a floor doesn't meet what a caller requires.
#[derive(Debug)]
pub enum FloorUnmet {
    /// The bucket has no floor.
    Missing,
    /// The floor is below what's required.
    TooLow { floor: Release, required: Release },
    /// A floor key that can't be read, or a winning key with no time.
    Unreadable { key: String },
    /// The bucket didn't answer, or refused the read.
    NoAnswer(anyhow::Error),
}

/// What the bucket's floor is, read live through every page of the
/// listing: the answer and the objects listed.
pub fn read_live(
    bucket: &crate::session::gated::GatedBucket,
) -> Result<(FloorAnswer, Vec<Listed>), s3::error::S3Error> {
    let pages = bucket.list(FLOOR_PREFIX.to_string(), None)?;
    let objects: Vec<Listed> = pages
        .iter()
        .flat_map(|p| p.contents.iter())
        .map(|o| Listed {
            key: o.key.clone(),
            last_modified: o.last_modified.clone(),
        })
        .collect();
    Ok((answer_from_listing(&objects, false), objects))
}

/// Whether the bucket's floor is at least `required` and in effect, on the
/// bucket's clock: one live listing, then a GET of the winning key for the
/// bucket's `Date`. Replace makes this its last read before a seal.
pub fn floor_effect(
    bucket: &crate::session::gated::GatedBucket,
    required: &Release,
) -> Result<FloorEffect, FloorUnmet> {
    let (answer, _) = read_live(bucket).map_err(|e| FloorUnmet::NoAnswer(e.into()))?;
    let (floor, key, raised_at) = match answer {
        FloorAnswer::None => return Err(FloorUnmet::Missing),
        FloorAnswer::Unreadable { key } => return Err(FloorUnmet::Unreadable { key }),
        FloorAnswer::Denied | FloorAnswer::NoAnswer => {
            return Err(FloorUnmet::NoAnswer(anyhow::anyhow!(
                "the floor listing got no answer"
            )))
        }
        FloorAnswer::Floor {
            floor,
            key,
            raised_at,
        } => (floor, key, raised_at),
    };
    if floor < *required {
        return Err(FloorUnmet::TooLow {
            floor,
            required: *required,
        });
    }
    let Some(raised_at) = raised_at else {
        return Err(FloorUnmet::Unreadable { key });
    };
    let (_, now) = bucket
        .get_with_date(&key)
        .map_err(|e| FloorUnmet::NoAnswer(e.into()))?;
    let Some(now) = now else {
        return Err(FloorUnmet::NoAnswer(anyhow::anyhow!(
            "the bucket's answer for {key} carried no Date"
        )));
    };
    Ok(effect_at(floor, raised_at, now))
}

/// The effect of a floor raised at `raised_at`, at the bucket's `now`.
pub fn effect_at(floor: Release, raised_at: SystemTime, now: SystemTime) -> FloorEffect {
    let effective = effective_at(raised_at);
    match effective.duration_since(now) {
        Ok(wait) if !wait.is_zero() => FloorEffect::Pending {
            floor,
            effective_at: effective,
            wait,
        },
        _ => FloorEffect::InEffect {
            floor,
            raised_at,
            effective_at: effective,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Release {
        Release::parse(s).unwrap()
    }

    fn listed(key: &str) -> Listed {
        Listed {
            key: key.to_string(),
            last_modified: "2027-01-04T10:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn a_release_is_three_plain_integers() {
        assert_eq!(r("0.58.0").to_string(), "0.58.0");
        assert!(r("0.10.0") > r("0.9.9"));
        assert!(r("1.0.0") > r("0.99.99"));
        for bad in [
            "",
            "0.58",
            "0.58.0.1",
            "0.058.0",
            "00.1.0",
            "0.58.x",
            "v0.58.0",
            "0.58.0-dev",
            " 0.58.0",
            "0.-1.0",
        ] {
            assert_eq!(Release::parse(bad), None, "{bad:?}");
        }
        assert_eq!(r("0.58.0").key(), "koto-floor.v1.0.58.0");
    }

    #[test]
    fn a_build_meets_a_floor_by_its_release() {
        let floor = r("0.58.0");
        let meets = |s: &str| Running::meets(Running::parse(s).as_ref(), &floor);
        assert!(meets("0.58.0"));
        assert!(meets("0.58.0-dev+abc1234"), "commits after the tag");
        assert!(meets("0.58.1-dev"), "between 0.58.0 and 0.58.1");
        assert!(meets("0.59.0"));
        assert!(!meets("0.58.0-dev"), "just below 0.58.0");
        assert!(!meets("0.57.2"));
        assert!(!meets("0.57.9-dev+abc1234"));
        assert!(!meets("unknown"));
        assert!(!meets("0.58.0-dev+"));
        assert!(!meets("0.58.0-rc1"));
    }

    #[test]
    fn the_floor_is_the_highest_valid_key() {
        let answer = answer_from_listing(
            &[
                listed("koto-floor.v1.0.9.0"),
                listed("koto-floor.v1.0.58.0"),
                listed("koto-floor.v1.0.10.0"),
            ],
            false,
        );
        let FloorAnswer::Floor {
            floor,
            key,
            raised_at,
        } = answer
        else {
            panic!("{answer:?}");
        };
        assert_eq!(floor, r("0.58.0"));
        assert_eq!(key, "koto-floor.v1.0.58.0");
        assert!(raised_at.is_some());
        assert_eq!(answer_from_listing(&[], false), FloorAnswer::None);
    }

    #[test]
    fn a_key_this_build_cannot_read_fails_closed() {
        for bad in [
            "koto-floor.v1.0.58",
            "koto-floor.v2.1.0.0",
            "koto-floor.json",
        ] {
            let answer = answer_from_listing(&[listed("koto-floor.v1.0.57.0"), listed(bad)], false);
            assert_eq!(
                answer,
                FloorAnswer::Unreadable {
                    key: bad.to_string()
                },
                "{bad}"
            );
        }
        assert_eq!(
            answer_from_listing(&[listed("koto-floor.v1.0.57.0")], true),
            FloorAnswer::Unreadable {
                key: "koto-floor.v1.0.57.0".to_string()
            },
            "a truncated page"
        );
    }

    #[test]
    fn the_margin_moves_with_the_request_timeout() {
        assert_eq!(FLOOR_MARGIN, Duration::from_secs(180));
        let raised = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(effective_at(raised), raised + Duration::from_secs(480));
    }

    #[test]
    fn the_buckets_date_header_reads_as_a_time() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        assert_eq!(
            parse_http_date("Mon, 04 Jan 2027 10:00:00 GMT"),
            crate::engine::wake::parse_rfc3339_millis("2027-01-04T10:00:00.000Z")
        );
        for bad in [
            "",
            "Sun 06 Nov 1994 08:49:37 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:37 UTC",
        ] {
            assert_eq!(parse_http_date(bad), None, "{bad:?}");
        }
    }

    fn ok_listing(keys: &[&str]) -> ListResult {
        Ok((keys.iter().map(|k| listed(k)).collect(), false))
    }

    #[test]
    fn one_process_lists_once_and_a_warm_host_not_at_all() {
        let home = tempfile::tempdir().unwrap();
        let guard = FloorGuard::detached(Some(home.path().to_path_buf()), FLOOR_WINDOW);
        let mut calls = 0;
        let answer = guard.answer(|| {
            calls += 1;
            ok_listing(&["koto-floor.v1.0.58.0"])
        });
        assert!(matches!(answer, FloorAnswer::Floor { floor, .. } if floor == r("0.58.0")));
        let again = guard.answer(|| {
            calls += 1;
            ok_listing(&[])
        });
        assert_eq!(again, answer, "the held answer, no second listing");
        assert_eq!(calls, 1);

        // Another process on the host reads the memo.
        let next = FloorGuard::detached(Some(home.path().to_path_buf()), FLOOR_WINDOW);
        let from_memo = next.answer(|| panic!("a warm host sends no listing"));
        assert_eq!(from_memo, answer);
    }

    #[test]
    fn a_held_answer_older_than_the_window_is_listed_again() {
        let home = tempfile::tempdir().unwrap();
        let guard = FloorGuard::detached(Some(home.path().to_path_buf()), Duration::ZERO);
        guard.answer(|| ok_listing(&[]));
        let answer = guard.answer(|| ok_listing(&["koto-floor.v1.0.60.0"]));
        assert!(matches!(answer, FloorAnswer::Floor { floor, .. } if floor == r("0.60.0")));
    }

    #[test]
    fn no_answer_is_held_for_the_process_and_never_remembered() {
        let home = tempfile::tempdir().unwrap();
        let guard = FloorGuard::detached(Some(home.path().to_path_buf()), Duration::ZERO);
        let answer = guard.answer(|| Err(s3::error::S3Error::HttpFailWithBody(503, String::new())));
        assert_eq!(answer, FloorAnswer::NoAnswer);
        assert_eq!(
            guard.answer(|| panic!("asked once")),
            FloorAnswer::NoAnswer,
            "one command asks once"
        );
        assert!(guard.memo_answer().is_none(), "no memo written");
        assert_eq!(
            decide(&answer, None, "b"),
            Err(GateDenial::Withheld),
            "every write is held back"
        );
    }

    #[test]
    fn a_denied_listing_is_a_named_refusal() {
        let guard = FloorGuard::detached(None, FLOOR_WINDOW);
        let answer = guard.answer(|| Err(s3::error::S3Error::HttpFailWithBody(403, String::new())));
        assert_eq!(answer, FloorAnswer::Denied);
        let Err(GateDenial::Refused(refusal)) =
            decide(&answer, Running::parse("9.9.9").as_ref(), "team")
        else {
            panic!("a denied read refuses");
        };
        let object = refusal.to_json(false);
        assert_eq!(object["code"], "version_floor_denied");
        assert_eq!(object["applied"], false);
        assert!(object["error"].as_str().unwrap().contains("ListBucket"));
    }

    #[test]
    fn the_gate_passes_a_build_that_meets_the_floor_and_refuses_one_below() {
        let floor = FloorAnswer::Floor {
            floor: r("0.58.0"),
            key: "koto-floor.v1.0.58.0".into(),
            raised_at: None,
        };
        assert_eq!(
            decide(&floor, Running::parse("0.58.0").as_ref(), "b"),
            Ok(())
        );
        assert_eq!(decide(&FloorAnswer::None, None, "b"), Ok(()));
        let Err(GateDenial::Refused(refusal)) =
            decide(&floor, Running::parse("0.57.2").as_ref(), "team-sessions")
        else {
            panic!("below the floor");
        };
        assert_eq!(
            refusal.to_json(false),
            serde_json::json!({
                "error": "version_floor_unmet: this koto is 0.57.2 and bucket team-sessions only \
                          accepts writes from 0.58.0 or later; nothing was written. Upgrade koto \
                          and run the command again (koto session floor show prints the floor); \
                          reads still work",
                "code": "version_floor_unmet",
                "applied": false,
                "running": "0.57.2",
                "floor": "0.58.0",
                "bucket": "team-sessions",
                "upgrade": UPGRADE,
            })
        );
        assert_eq!(refusal.to_json(true)["applied"], true);
        let unreadable = FloorAnswer::Unreadable {
            key: "koto-floor.v2.1".into(),
        };
        assert!(matches!(
            decide(&unreadable, Running::parse("9.9.9").as_ref(), "b"),
            Err(GateDenial::Refused(FloorRefusal::Unreadable { .. }))
        ));
    }

    #[test]
    fn a_refusal_carried_in_a_bucket_error_is_found_again() {
        let refusal = FloorRefusal::Denied { bucket: "b".into() };
        let e = s3::error::S3Error::Io(std::io::Error::other(refusal.clone()));
        assert_eq!(refusal_in_s3(&e), Some(refusal.clone()));
        let wrapped = anyhow::Error::new(e).context("pushing the state log");
        assert_eq!(refusal_in(&wrapped), Some(refusal));
    }

    #[test]
    fn the_highest_floor_seen_only_rises() {
        let home = tempfile::tempdir().unwrap();
        let guard = FloorGuard::detached(Some(home.path().to_path_buf()), Duration::ZERO);
        guard.answer(|| ok_listing(&["koto-floor.v1.0.60.0"]));
        guard.answer(|| ok_listing(&["koto-floor.v1.0.58.0"]));
        let memo = load_memo(home.path());
        assert_eq!(memo.entries.len(), 1);
        assert_eq!(memo.entries[0].highest_seen.as_deref(), Some("0.60.0"));
        assert_eq!(
            memo.entries[0].keys.len(),
            1,
            "the memo holds the last listing"
        );
    }

    #[test]
    fn a_memo_over_its_cap_or_of_another_version_reads_as_none() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(MEMO_FILE), r#"{"version":2,"entries":[]}"#).unwrap();
        assert!(load_memo(home.path()).entries.is_empty());
        std::fs::write(
            home.path().join(MEMO_FILE),
            vec![b' '; MAX_MEMO_BYTES as usize + 1],
        )
        .unwrap();
        assert!(load_memo(home.path()).entries.is_empty());
        let guard = FloorGuard::detached(Some(home.path().to_path_buf()), FLOOR_WINDOW);
        assert!(guard.memo_answer().is_none());
    }

    #[test]
    fn a_floor_is_pending_until_eight_minutes_after_its_raise() {
        let raised = UNIX_EPOCH + Duration::from_secs(10_000);
        assert!(matches!(
            effect_at(r("0.58.0"), raised, raised + Duration::from_secs(479)),
            FloorEffect::Pending { wait, .. } if wait == Duration::from_secs(1)
        ));
        assert!(matches!(
            effect_at(r("0.58.0"), raised, raised + Duration::from_secs(480)),
            FloorEffect::InEffect { .. }
        ));
    }
}
