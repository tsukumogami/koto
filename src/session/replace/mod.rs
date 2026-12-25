//! `koto session replace` (DESIGN-session-replace.md): copy a session into
//! a successor with a fresh session id, check the copy against a package
//! index, seal the source with a `replaced` fence and hand the name to the
//! successor.
//!
//! [`package`] cuts and checks the package; [`local`] places it on the
//! local backend, seals the source under its locks and swaps the successor
//! into the source's directory. The ties that keep a session from standing
//! alone are found by the command (`src/cli/session_replace.rs`), which
//! reads the other sessions of the store to find them.

pub mod children;
pub mod cloud;
pub mod copies;
pub mod local;
pub mod package;

use std::path::PathBuf;

/// The test fault seam: under a debug build, set to a point name the run
/// stops dead at that point with exit 86, as a kill would leave it. The
/// points are `during-copy` (part of the successor written, nothing
/// sealed), `after-fence` (the fence appended, the packs marker not yet
/// written), `after-seal` (the source sealed and marked, nothing swapped) and
/// `after-exchange` (the successor at the name, the sealed source not yet
/// moved aside). A cloud replace adds `after-record` (the attempt record
/// written, nothing placed), `after-pending` (the successor's pending log
/// placed, nothing sealed), `after-carry` (late records carried, the
/// successor not yet released) and `after-forward` (the name's root log
/// pointed at the successor, which is still pending); its `during-copy` fires
/// halfway through the upload and its `after-seal` once the packs marker is
/// in the bucket.
pub const FAULT_ENV: &str = "KOTO_TEST_REPLACE_FAULT";

/// The test pause seam: under a debug build, `<point>:<file>` makes the run
/// write `<file>` on reaching `<point>` and wait while it exists (at most 60
/// seconds), so a test can overlap a second command with it. The points
/// are `cut` (the source read, no lock taken on the local backend; under
/// the cloud backend, the source's log and listing read), `locked` (local:
/// the source's locks held, nothing sealed), `sealed` (local: the source
/// sealed and marked, the successor not yet at its name), `placing` (cloud:
/// the attempt recorded, the successor's log not yet placed), `seal` (cloud:
/// the floor read, the seal's PUT not yet made) and `mirror` (cloud: the
/// successor released, not yet at its name on this host).
pub const PAUSE_ENV: &str = "KOTO_TEST_REPLACE_PAUSE";

/// Stop dead at `point` when [`FAULT_ENV`] names it (debug builds only).
pub(crate) fn fault(point: &str) {
    if cfg!(debug_assertions) && std::env::var(FAULT_ENV).ok().as_deref() == Some(point) {
        crate::exit::crash(86);
    }
}

/// Pause at `point` when [`PAUSE_ENV`] names it (debug builds only).
pub(crate) fn pause(point: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(spec) = std::env::var(PAUSE_ENV) else {
        return;
    };
    let Some((at, file)) = spec.split_once(':') else {
        return;
    };
    if at != point {
        return;
    }
    let file = PathBuf::from(file);
    if std::fs::write(&file, point).is_err() {
        return;
    }
    let started = std::time::Instant::now();
    while file.exists() && started.elapsed() < std::time::Duration::from_secs(60) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The first release whose readers understand a replace: a cloud replace
/// refuses `replace_floor_unmet` unless the bucket's version floor is at
/// least this and in effect, so no writer that would misread the sealed
/// source or the successor is still writing to the bucket.
pub const READERS_RELEASE: &str = "0.59.0";

/// The test floor seam: under a debug build, `X.Y.Z` stands in for
/// [`READERS_RELEASE`], so a test build older than that release can reach a
/// floor that meets the requirement. Release builds ignore it.
pub const FLOOR_ENV: &str = "KOTO_TEST_REPLACE_FLOOR";

/// The release a cloud replace requires the bucket's floor to meet.
pub(crate) fn required_floor() -> crate::session::floor::Release {
    let fixed = crate::session::floor::Release::parse(READERS_RELEASE)
        .expect("READERS_RELEASE is a release");
    if !cfg!(debug_assertions) {
        return fixed;
    }
    std::env::var(FLOOR_ENV)
        .ok()
        .and_then(|v| crate::session::floor::Release::parse(v.trim()))
        .unwrap_or(fixed)
}

/// The stages a replace reports on stderr, in order.
pub const STAGES: [&str; 7] = [
    "checking",
    "sweeping",
    "copying",
    "verifying",
    "sealing",
    "carrying",
    "releasing",
];

/// Print `koto session replace: <stage> <n>/<total>` on stderr.
pub(crate) fn progress(stage: &str) {
    let n = STAGES.iter().position(|s| *s == stage).map_or(0, |i| i + 1);
    eprintln!("koto session replace: {stage} {n}/{}", STAGES.len());
}

/// A replace refusal's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceErrorCode {
    NotAlone,
    SourceSealed,
    SourceSuperseded,
    SourceMigrated,
    SourceIsAnchor,
    NameTaken,
    StaleState,
    SessionBusy,
    /// A part couldn't be read, or doesn't match the log. Exit 3 when the
    /// object is corrupt or missing, which a retry alone won't clear, and 1
    /// when the network kept it from being read
    /// ([`ReplaceError::network`]).
    Unreadable,
    /// A flag or backend this build's replace doesn't take.
    Unsupported,
    /// `--child-gone` names a child that isn't missing from the bucket.
    ChildNotMissing,
    /// No session has the name.
    NotFound,
    /// The filesystem refused a step after the checks passed.
    Failed,
    /// The bucket's version floor is missing, too low, not yet in effect or
    /// unreadable, so a cloud replace can't seal.
    FloorUnmet,
}

impl ReplaceErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAlone => "replace_not_alone",
            Self::SourceSealed => "replace_source_sealed",
            Self::SourceSuperseded => "replace_source_superseded",
            Self::SourceMigrated => "replace_source_migrated",
            Self::SourceIsAnchor => "replace_source_is_anchor",
            Self::NameTaken => "replace_name_taken",
            Self::StaleState => "stale_state",
            Self::SessionBusy => "session_busy",
            Self::Unreadable => "replace_unreadable",
            Self::Unsupported => "replace_unsupported",
            Self::ChildNotMissing => "replace_child_not_missing",
            Self::NotFound => "session_not_found",
            Self::Failed => "persistence_error",
            Self::FloorUnmet => "replace_floor_unmet",
        }
    }

    /// 2 for a refusal the caller acts on, 1 for a busy session a retry
    /// can clear, 3 for a corrupt or missing part or a failed write.
    /// [`ReplaceError::exit_code`] also looks at the cause.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::SessionBusy => 1,
            Self::Unreadable | Self::Failed => 3,
            _ => 2,
        }
    }
}

/// Why a replace refused, and how far it got.
#[derive(Debug, Clone)]
pub struct ReplaceError {
    pub code: ReplaceErrorCode,
    pub message: String,
    /// Whether the source was sealed before the refusal.
    pub sealed: bool,
    /// The stage the refusal came from.
    pub stage: &'static str,
    /// The session holding the name now, for `replace_source_sealed`.
    pub successor: Option<String>,
    /// Whether running the same command again is what to do next. Reported
    /// as `next`, the command with every option the caller gave.
    pub again: bool,
    /// What to run next when it isn't this command, reported as `next` in
    /// its place.
    pub next: Option<String>,
    /// What the refusal lists: every tie, for `replace_not_alone`, reported
    /// as `ties`; each name `--child-gone` can't take, with what it is
    /// instead of missing, for any other code, reported as `children`.
    pub listed: Vec<serde_json::Value>,
    /// For `replace_source_migrated`: an import of the source may still be
    /// under way, or has moved it. Reported as `"import": "unfinished"`.
    pub import_unfinished: bool,
    /// For `replace_unreadable`: the bucket couldn't be reached, throttled
    /// the request or failed on its side, so a retry can clear it.
    pub network: bool,
}

impl ReplaceError {
    pub fn new(code: ReplaceErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            sealed: false,
            stage: "checking",
            successor: None,
            again: false,
            next: None,
            listed: Vec::new(),
            import_unfinished: false,
            network: false,
        }
    }

    /// The exit code the command ends with: the code's own, except that a
    /// part the network kept from being read exits 1.
    pub fn exit_code(&self) -> i32 {
        match self.code {
            ReplaceErrorCode::Unreadable if self.network => 1,
            code => code.exit_code(),
        }
    }

    pub fn import_unfinished(mut self) -> Self {
        self.import_unfinished = true;
        self
    }

    pub fn stage(mut self, stage: &'static str) -> Self {
        self.stage = stage;
        self
    }

    pub fn sealed(mut self) -> Self {
        self.sealed = true;
        self
    }

    pub fn successor(mut self, name: impl Into<String>) -> Self {
        self.successor = Some(name.into());
        self
    }

    pub fn run_again(mut self) -> Self {
        self.again = true;
        self
    }

    pub fn next(mut self, next: impl Into<String>) -> Self {
        self.next = Some(next.into());
        self
    }

    pub fn failed(stage: &'static str, sealed: bool, message: impl Into<String>) -> Self {
        let mut e = Self::new(ReplaceErrorCode::Failed, message).stage(stage);
        e.sealed = sealed;
        e
    }

    /// The refusal object the command prints. `command` is the command line
    /// that was run.
    pub fn to_json(&self, command: &str) -> serde_json::Value {
        let mut error = serde_json::json!({
            "code": self.code.as_str(),
            "message": self.message,
            "sealed": self.sealed,
            "stage": self.stage,
        });
        if let Some(s) = &self.successor {
            error["successor"] = s.clone().into();
        }
        if let Some(next) = &self.next {
            error["next"] = next.clone().into();
        } else if self.again {
            error["next"] = command.into();
        }
        if !self.listed.is_empty() {
            let key = match self.code {
                ReplaceErrorCode::NotAlone => "ties",
                _ => "children",
            };
            error[key] = serde_json::Value::Array(self.listed.clone());
        }
        if self.import_unfinished {
            error["import"] = "unfinished".into();
        }
        serde_json::json!({ "error": error, "command": "session replace" })
    }
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ReplaceError {}

/// What the caller asked for.
#[derive(Debug, Clone)]
pub struct ReplaceRequest {
    /// The session to replace.
    pub name: String,
    /// The name the successor takes; the source's own when `None`.
    pub as_name: Option<String>,
    pub restart: bool,
    /// The template a restart starts from; the source's when `None`.
    pub template: Option<PathBuf>,
    pub expect_state: Option<String>,
    /// The successor's execution directory.
    pub execution_dir: PathBuf,
    /// How long to wait for the source's tick lock and the per-name lock.
    pub wait: std::time::Duration,
}

impl ReplaceRequest {
    /// The name the successor takes.
    pub fn target(&self) -> &str {
        self.as_name.as_deref().unwrap_or(&self.name)
    }
}

/// What a replace did.
#[derive(Debug, Clone)]
pub struct ReplaceOutcome {
    pub successor_name: String,
    pub successor_id: String,
    pub place: serde_json::Value,
    pub source_name: String,
    pub source_id: String,
    /// Where the sealed source now sits.
    pub sealed_at: String,
    pub restart: bool,
    /// The template the successor runs under: `unchanged`, or the path a
    /// restart compiled.
    pub template: String,
    /// Whether this run finished an earlier run's replace.
    pub resumed: bool,
    /// How many dead attempts this run removed.
    pub swept: usize,
    /// Set when another run already replaced the same cut: this run wrote
    /// nothing and names that run's successor.
    pub winner: bool,
    /// The missing children the caller said have stopped (`--child-gone`).
    pub children_gone: Vec<String>,
}

impl ReplaceOutcome {
    pub fn to_json(&self) -> serde_json::Value {
        let mut out = serde_json::json!({
            "replaced": true,
            "successor": {
                "name": self.successor_name,
                "id": self.successor_id,
                "place": self.place,
            },
            "source": {
                "name": self.source_name,
                "id": self.source_id,
                "sealed_at": self.sealed_at,
            },
            "restart": self.restart,
            "template": self.template,
            "resumed": self.resumed,
            "swept": self.swept,
        });
        if !self.children_gone.is_empty() {
            out["children_gone"] = serde_json::json!(self.children_gone);
        }
        if self.winner {
            out["winner"] = serde_json::json!({
                "name": self.successor_name,
                "id": self.successor_id,
            });
        }
        out
    }
}

/// A fresh random session id (UUID v4) from the system's random source.
/// Refuses rather than fall back: a successor's id must never repeat one
/// the store has held.
pub fn mint_session_id() -> Result<String, ReplaceError> {
    use std::io::Read as _;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| {
            ReplaceError::failed(
                "checking",
                false,
                format!("no random source to mint the successor's session id: {e}"),
            )
        })?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_id_is_a_v4_uuid_and_differs_each_time() {
        let a = mint_session_id().unwrap();
        let b = mint_session_id().unwrap();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn exit_codes_follow_the_cause() {
        assert_eq!(ReplaceErrorCode::NotAlone.exit_code(), 2);
        assert_eq!(ReplaceErrorCode::SessionBusy.exit_code(), 1);
        assert_eq!(ReplaceErrorCode::Unreadable.exit_code(), 3);
        assert_eq!(ReplaceErrorCode::FloorUnmet.exit_code(), 2);
        let mut e = ReplaceError::new(ReplaceErrorCode::Unreadable, "gone");
        assert_eq!(e.exit_code(), 3);
        e.network = true;
        assert_eq!(e.exit_code(), 1);
    }
}
