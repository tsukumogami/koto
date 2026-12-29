use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;

use crate::engine::errors::EngineError;

/// Stage 1 frozen alias for `derive_state_from_log`, re-exported from
/// [`crate::engine::persistence`] so the canonical access path is
/// `koto::engine::types::derive_state_from_log` (Issue 19 / Decision 5).
///
/// The re-export is the only stability-frozen surface in
/// `engine::types` that crosses module boundaries — every other
/// Stage 1 export (`StateFileHeader`, `Event`, `EventPayload`,
/// `SpawnEntrySnapshot`, `ChildSnapshot`, `CURRENT_SCHEMA_VERSION`,
/// `AssignmentClaim`) is defined in this module directly. Breaking
/// changes to the alias's signature require a 6-week deprecation
/// window per `docs/STABILITY.md`; the function's body may evolve
/// freely as long as the public signature holds.
pub use crate::engine::persistence::derive_state_from_log;

/// Compiled validation regex shared by [`ValidatedSessionId`] and
/// [`ValidatedCoordId`].
///
/// Rejects any input that contains shell metacharacters, path
/// separators, or any other byte outside `[a-zA-Z0-9._-]`, and any
/// input that does not start with an alphanumeric (so leading `.` and
/// leading `-` — which can be re-interpreted as hidden files or CLI
/// flags downstream — are also rejected).
///
/// The pattern is the security spine for juror-2 N1/N5: every flow
/// that lands a session or coordinator id from caller-controlled
/// input passes through one of the two newtype constructors, which
/// both delegate to this regex. Keep the pattern conservative — it
/// is easier to relax later than to chase a hole through every
/// downstream caller.
static VALIDATED_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._\-]*$")
        .expect("VALIDATED_ID_RE is a constant and always parses")
});

/// Maximum byte length for a validated session or coordinator id.
///
/// Caps prevent log-injection via overlong inputs and keep path
/// components within typical filesystem limits.
const VALIDATED_ID_MAX_LEN: usize = 255;

fn validate_id_input(input: &str) -> Result<(), &'static str> {
    if input.is_empty() {
        return Err("empty input");
    }
    if input.len() > VALIDATED_ID_MAX_LEN {
        return Err("input exceeds 255 characters");
    }
    // Cheap structural rejections first so the regex doesn't even
    // need to run for the common cases — also makes the error
    // messages more specific.
    let first = input.as_bytes()[0];
    if first == b'.' {
        return Err("leading dot");
    }
    if first == b'-' {
        return Err("leading hyphen");
    }
    if !VALIDATED_ID_RE.is_match(input) {
        return Err("contains disallowed characters");
    }
    Ok(())
}

/// Truncate `input` to at most 64 chars (byte-safe), appending `...`
/// when shortening. Used to keep error messages bounded.
fn truncate_id_for_preview(input: &str) -> String {
    const MAX: usize = 64;
    if input.len() <= MAX {
        return input.to_string();
    }
    let mut cut = MAX;
    while !input.is_char_boundary(cut) && cut > 0 {
        cut -= 1;
    }
    format!("{}...", &input[..cut])
}

/// A session id that has passed the workspace's shell-safe validation
/// regex.
///
/// Construct via [`ValidatedSessionId::new`]. Once constructed, the
/// inner string is guaranteed to match
/// `^[a-zA-Z0-9][a-zA-Z0-9._-]*$` and be at most
/// [`VALIDATED_ID_MAX_LEN`] (255) bytes long — downstream path-join
/// operations and shell-quoted contexts can rely on this without
/// re-validating.
///
/// The newtype pattern makes validation un-bypassable at the type
/// level: a function that accepts `&ValidatedSessionId` literally
/// cannot be called with an unvalidated string. Issues 4, 6, 11, 13,
/// 14 build on this invariant. See the design doc's Security
/// Considerations N1 / N5.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValidatedSessionId(String);

impl ValidatedSessionId {
    /// Construct a `ValidatedSessionId` from caller-controlled input.
    ///
    /// Returns [`EngineError::InvalidSessionId`] when `input` is
    /// empty, longer than 255 bytes, starts with `.` or `-`, or
    /// contains any character outside `[a-zA-Z0-9._-]`.
    pub fn new(input: &str) -> Result<Self, EngineError> {
        validate_id_input(input).map_err(|reason| EngineError::InvalidSessionId {
            reason: reason.to_string(),
            input_preview: truncate_id_for_preview(input),
        })?;
        Ok(Self(input.to_string()))
    }

    /// Borrow the inner string without re-validation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the newtype and return the inner owned string.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for ValidatedSessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ValidatedSessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A coordinator id that has passed the same shell-safe validation
/// regex as [`ValidatedSessionId`].
///
/// Construct via [`ValidatedCoordId::new`]. See `ValidatedSessionId`
/// for the contract — `ValidatedCoordId` shares the same regex,
/// length cap, and Display/AsRef surface so coordinator ids and
/// session ids are interchangeable wherever a callee only needs the
/// shell-safety guarantee.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValidatedCoordId(String);

impl ValidatedCoordId {
    /// Construct a `ValidatedCoordId` from caller-controlled input.
    ///
    /// Returns [`EngineError::InvalidCoordId`] when `input` is
    /// empty, longer than 255 bytes, starts with `.` or `-`, or
    /// contains any character outside `[a-zA-Z0-9._-]`.
    pub fn new(input: &str) -> Result<Self, EngineError> {
        validate_id_input(input).map_err(|reason| EngineError::InvalidCoordId {
            reason: reason.to_string(),
            input_preview: truncate_id_for_preview(input),
        })?;
        Ok(Self(input.to_string()))
    }

    /// Borrow the inner string without re-validation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the newtype and return the inner owned string.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for ValidatedCoordId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ValidatedCoordId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Current schema version written in every `StateFileHeader`.
///
/// Readers reject log files where `schema_version > CURRENT_SCHEMA_VERSION`
/// with `EngineError::IncompatibleSchemaVersion`. Bump this constant when:
/// - a new required event type is added,
/// - a required field is removed from an existing event type, or
/// - the event envelope keys (seq, timestamp, type, payload) change.
///
/// Additive optional fields do NOT require a bump.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// The `schema_version` a successor's header carries while
/// `koto session replace` is still building it: the successor's log is
/// written create-only at this version as its last part, and the release
/// sets it back to [`CURRENT_SCHEMA_VERSION`]. Every command refuses a
/// session at this version with [`REPLACE_PENDING_MESSAGE`] rather than the
/// generic newer-schema message.
pub const PENDING_SCHEMA_VERSION: u32 = u32::MAX;

/// What every command says about a session whose header is at
/// [`PENDING_SCHEMA_VERSION`].
pub const REPLACE_PENDING_MESSAGE: &str = "replace in progress; run replace again";

/// Schema version assumed for a header line that omits `schema_version`.
///
/// The field has been written into every header since the event-log
/// format was introduced (schema version 1), so a header lacking it was
/// written before the field existed and is, by definition, version 1.
///
/// This is a fixed literal, deliberately NOT `CURRENT_SCHEMA_VERSION`:
/// if the current version is later bumped, a header that omits the field
/// must still read as 1 rather than silently adopting the newest
/// version. Recovering the field on read (rather than rejecting the
/// file) keeps sessions from older koto builds readable instead of
/// surfacing them as `state file corrupted: missing field
/// schema_version` during discovery.
fn default_schema_version() -> u32 {
    1
}

/// A session's origin record: where it was started and which store holds
/// it (`StateFileHeader.origin`).
///
/// Compared by `koto init --attach-live`, which also adopts a session the
/// local store started into the cloud store at the same base. Both paths
/// are canonical (`fs::canonicalize` output) so two spellings of one
/// directory compare equal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionOrigin {
    /// The session's execution anchor at creation, the directory its
    /// commands run in.
    pub anchor: PathBuf,
    /// The session store the session was created in.
    pub store: SessionStoreIdentity,
    /// The bucket prefixes holding a home pointer to this session: each
    /// prefix of a directory the session was set to run in
    /// (`koto session update --execution-dir`) whose prefix isn't the
    /// session's home. Removing the session removes the pointer under each.
    /// Empty for the local store and for a session never moved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pointers: Vec<String>,
}

/// Which session store holds a session: the backend kind and its
/// canonical local sessions directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionStoreIdentity {
    /// `"local"` or `"cloud"`.
    pub kind: String,
    /// The directory sessions are stored under (`~/.koto/sessions`, or
    /// `KOTO_SESSIONS_BASE`), canonicalized.
    pub base: PathBuf,
    /// The cloud store's bucket. `None` for the local store, and for a
    /// cloud origin recorded before koto named the bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// The prefix the cloud store keeps the session under in the bucket,
    /// derived from the directory koto ran in when the session was created.
    /// It is what tells a command run from another directory that the
    /// session isn't its own (koto#457); nothing rewrites it, unlike this
    /// host's sync stamp. `None` for the local store, and for a cloud origin
    /// recorded before koto named the prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

/// The environment a session's commands run with
/// (`StateFileHeader.command_environment`).
///
/// Three values are recorded, because they locate the tools and the git
/// and gh configuration a command uses and hold no secret. Every other
/// variable is named in `pass` (or declared by the session's template) and
/// read live on each tick; no value of those is ever recorded. See
/// `crate::engine::command_env`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandEnvironment {
    /// `PATH` with empty and relative entries dropped; `None` when unset
    /// at creation or when no entry survived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The entries of `path` that weren't directories when it was recorded.
    /// They stay in `path`, so a tool installed there later is found; the
    /// stale check skips them, so only an entry removed after creation is
    /// reported missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_absent: Vec<String>,
    /// `HOME` at creation; `None` when unset or not absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// `XDG_CONFIG_HOME` at creation; `None` when unset or not absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdg_config_home: Option<String>,
    /// True when the recorded `home` didn't exist when it was recorded, so
    /// the stale check never reports it: a new session would record the same
    /// missing value, and the remedy would loop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home_absent: bool,
    /// The same for the recorded `xdg_config_home`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub xdg_config_home_absent: bool,
    /// The default live names of the koto release that made the record.
    #[serde(default)]
    pub pass: Vec<String>,
    /// `koto init --legacy-environment`: commands run with the ticking
    /// process's whole environment, as before this record existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
}

/// Header line written as the first line of a state file.
///
/// Contains metadata about the workflow log. Has no `seq` field -- it is
/// not an event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StateFileHeader {
    /// Format version; currently `1`.
    ///
    /// Defaults to `1` when absent so state files written before the
    /// field existed remain readable rather than failing to parse with
    /// `missing field schema_version`. See `default_schema_version`.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,

    /// Workflow name; must match the state filename.
    pub workflow: String,

    /// SHA-256 hex of the compiled template JSON.
    pub template_hash: String,

    /// RFC 3339 UTC timestamp of workflow creation.
    pub created_at: String,

    /// Name of the parent workflow, if this workflow was created as a child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_workflow: Option<String>,

    /// Directory the source template was loaded from at `koto init`
    /// time. Used by the batch scheduler's path resolver as the base
    /// for relative child-template paths (Decision 4 / 14 in
    /// DESIGN-batch-child-spawning.md).
    ///
    /// Captured from the parent directory of the absolute template
    /// path passed to `handle_init`. `None` for stdin / inline
    /// templates and for state files written before this field
    /// existed. The resolver emits
    /// `SchedulerWarning::MissingTemplateSourceDir` when this is
    /// `None` and the workflow submits a relative child template.
    ///
    /// Additive field: serde-optional, omitted when `None`, so older
    /// state files round-trip cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_source_dir: Option<PathBuf>,

    /// Directory this session's ticks execute in -- the execution
    /// anchor (Decision 6 in DESIGN-koto-runs-commands.md).
    ///
    /// Recorded in canonical form (`fs::canonicalize` output) at `koto
    /// init` time from the process working directory, or from
    /// `--execution-dir` when the caller names one. A child session
    /// copies its parent's value rather than deriving one from the
    /// spawning process (R16).
    ///
    /// Every `koto next` checks the process working directory against
    /// this value and runs the tick's gates and actions here rather
    /// than wherever `koto next` was typed. `None` on state files
    /// written before this field existed: the first tick adopts the
    /// directory it is ticked from, records it here, and says so once
    /// (R14).
    ///
    /// This binds where a session's commands *start*. It does not
    /// bound what a command can reach once running -- an authorized
    /// command can name absolute paths or change directory, and
    /// nothing here stops it (R17).
    ///
    /// Additive field: serde-optional, omitted when `None`, so older
    /// state files round-trip cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_dir: Option<PathBuf>,

    /// UUID v4 identifier generated at `koto init` time and preserved
    /// unchanged through rename operations.
    ///
    /// Additive field: deserializes to an empty string when absent so
    /// older state files continue to load without error.
    #[serde(default)]
    pub session_id: String,

    /// `session_id` of the root of this session's parent chain, recorded
    /// when a child is created so its run stays identifiable after the
    /// root is removed. `None` on a root session (its run is its own
    /// `session_id`), on a session created before the field existed, and on
    /// a child whose root could not be resolved at creation.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_session_id: Option<String>,

    /// `session_id` of the parent session, recorded when a child is
    /// created. `None` on a root session and on older state files.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,

    /// Human-readable description of the workflow's goal, set at init time.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,

    /// Name of the template used to initialize this workflow.
    ///
    /// Populated from the template's `name` frontmatter field at init time.
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_name: Option<String>,

    /// File name of the source template `koto init` compiled this
    /// session from (for example `scope.md`), without its directory.
    ///
    /// Part of the session's template identity, which `koto request
    /// attach` compares against the template a request leg names.
    /// `WorkflowInitialized.template_path` can't serve here: it records
    /// the compiled artifact (`<sha256>.json`), not the source.
    ///
    /// `None` for `--from-stdin` sessions, which have no template file,
    /// and for state files written before this field existed; both are
    /// refused by a leg attach rather than guessed at.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_source_file: Option<String>,

    /// Where this session was started: its execution anchor and the
    /// session store that holds it.
    ///
    /// Session names are machine-wide, so a name alone doesn't say whose
    /// session it is. `koto init --attach-live` compares this record
    /// against the caller's own and refuses a same-named session from
    /// another worktree or store instead of adopting it.
    ///
    /// Written by every `koto init` and every child spawn from this
    /// version on. `None` on state files written before the field
    /// existed; such a session is refused at `--attach-live` rather than
    /// guessed at, and nothing backfills the record.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,

    /// The environment this session's commands run with, recorded when
    /// the session was created (DESIGN-koto-fixed-environment.md).
    ///
    /// Written by every `koto init` and copied from the parent by every
    /// child spawn. `None` on state files written before the field
    /// existed; such a session adopts a record on its first tick. Nothing
    /// rewrites a record once written.
    ///
    /// Additive field: omitted when None, defaults to None on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_environment: Option<CommandEnvironment>,

    // ===== Request-store fields (Decision 1) =====
    //
    // The seven additive + four reserved fields below land the
    // dispatch-request marker that external Rust consumers and
    // downstream request-store components read from the on-disk header. All are
    // `#[serde(default, skip_serializing_if = "Option::is_none")]` so
    // pre-request-store state files round-trip unchanged.
    /// Whether this workflow is requesting agent assignment.
    ///
    /// Drives the request-store: when `Some(true)` the workflow is
    /// awaiting (or has been claimed for) an agent dispatch. `None` on
    /// pre-request-store headers and on workflows that don't need agent
    /// orchestration. Companion-field validation (role / inputs) is
    /// owned by the CLI layer (Issue 4), not the type layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_agent: Option<bool>,

    /// Role identifier the assigning coordinator should match against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,

    /// Arbitrary JSON payload passed to the agent at dispatch time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<serde_json::Value>,

    /// Identifier of the coordinator that owns this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_of_record: Option<String>,

    /// Identifier of the principal that submitted this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,

    /// Claim record written by the coordinator that picked up this
    /// request. Populated as a single atomic write through the
    /// claim sidecar (Issue 11); absent until claim time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_claim: Option<AssignmentClaim>,

    /// Generation counter incremented every time the request is
    /// re-dispatched after a previous claim was revoked. Defaults to
    /// `0` on pre-request-store headers and on never-claimed requests.
    #[serde(default)]
    pub dispatch_epoch: u32,

    /// Generation counter incremented every time the requester is
    /// respawned via F1 cold-restart re-priming (Issue 16 / Decision
    /// 5). `None` on pre-Issue-16 headers; resolves to 0 when read.
    /// The respawn-generation cap (`request_store.respawn_generation_cap`,
    /// default 2 per Issue 18) prevents cascading respawns: when
    /// `respawn_generation == cap`, F1 refuses to fire and the
    /// requester transitions to terminal `abandoned` with the F3
    /// fallback reason `respawn_failed: respawn_generation_cap_exceeded`.
    ///
    /// Additive field: `#[serde(default, skip_serializing_if = ...)]`
    /// keeps pre-Issue-16 headers round-tripping unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respawn_generation: Option<u32>,

    // ===== Reserved request-store fields (forward-compatibility) =====
    //
    // Wire-format placeholders for follow-up features. Always
    // serialize as absent keys when `None`; reading code may parse
    // them but should not act on them yet.
    /// Reserved: dispatch priority (forward-compat placeholder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,

    /// Reserved: optional deadline (RFC 3339 string, forward-compat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,

    /// Reserved: retry counter (forward-compat placeholder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_count: Option<u32>,

    /// Reserved: opaque agent configuration blob (forward-compat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_config: Option<serde_json::Value>,

    /// What koto keeps this session for, when it isn't an ordinary
    /// workflow: `anchor` for an agent session's anchor, `anchor-close` for
    /// the record that closes one (DESIGN-session-retention.md, Decision 2).
    /// Read it through [`SessionKind::of`].
    ///
    /// Parsed as a plain string, so a kind this build doesn't know reads as
    /// an ordinary session rather than an unreadable header. Additive field:
    /// omitted when `None`, defaults to `None` on old state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,

    /// Set on an anchor that koto opened as `new` or as a successor, by a
    /// build that records a holds pointer for each workflow it holds, under
    /// the live anchor of the hold (DESIGN-koto-session-workflow-read.md,
    /// Decisions 1 and 2). A
    /// reopened anchor, an anchor opened before the record existed, and
    /// every other session carry no value.
    ///
    /// Additive field: omitted when `None`, defaults to `None` on old state
    /// files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds_recorded: Option<bool>,

    /// The earlier sessions this one carries the past of, oldest first:
    /// one entry for each `koto session replace` that made this session
    /// from an earlier one, and one for each import. The list is
    /// cumulative and written once, when the session is created; the same
    /// values sit in a `session_absorbed` event in the same log, which is
    /// the record the list is rebuilt from.
    ///
    /// A session's own ids are its header id plus every `session_id` here,
    /// so a decision whose body names one of them reads as the session's
    /// own (DESIGN-session-replace.md, Decision 2).
    ///
    /// Additive field: omitted when empty, empty on old state files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absorbed: Vec<AbsorbedSession>,

    /// Where the name this session carries was first created, on a
    /// session `koto session replace` made: the workspace prefix and the
    /// name of the first session of the line. Index audit and the dashboard
    /// group a session by it instead of reading a synthetic prefix as a
    /// workspace.
    ///
    /// Additive field: omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<SessionPlace>,
}

/// A store place: a workspace prefix and a session name under it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionPlace {
    /// The key prefix: 16 hex characters under the cloud backend.
    pub prefix: String,
    /// The session name under the prefix.
    pub name: String,
}

/// The `kind` of an absorbed entry `koto session replace` made.
pub const ABSORBED_KIND_REPLACED: &str = "replaced";
/// The `kind` of an absorbed entry made from a `koto session import`.
pub const ABSORBED_KIND_IMPORTED: &str = "imported";

/// One earlier session a header's `absorbed` list names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AbsorbedSession {
    /// The earlier session's name.
    pub name: String,
    /// The earlier session's id, as its header recorded it.
    pub session_id: String,
    /// [`ABSORBED_KIND_REPLACED`] or [`ABSORBED_KIND_IMPORTED`]. Kept as a
    /// string so a kind this build doesn't know still parses.
    pub kind: String,
    /// The store the earlier session lived in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<SessionStoreIdentity>,
    /// The earlier header's `created_at`.
    #[serde(default)]
    pub from: String,
    /// When the package was cut from the earlier session.
    #[serde(default)]
    pub until: String,
    /// The last event seq of the earlier session the package holds.
    #[serde(default)]
    pub through_seq: u64,
    /// Who held the earlier session at the cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// Who ran the command that made this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<SupersedeActor>,
    /// The SHA-256 of the package index the entry was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

impl StateFileHeader {
    /// Whether `koto session replace` is still building this session: its
    /// header is at [`PENDING_SCHEMA_VERSION`].
    pub fn is_replace_pending(&self) -> bool {
        self.schema_version == PENDING_SCHEMA_VERSION
    }

    /// Every id this session holds as its own: the header's `session_id`
    /// first, then each absorbed `session_id` in order, with no repeat and
    /// no empty id.
    pub fn own_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::with_capacity(1 + self.absorbed.len());
        if !self.session_id.is_empty() {
            ids.push(self.session_id.clone());
        }
        for entry in &self.absorbed {
            if !entry.session_id.is_empty() && !ids.contains(&entry.session_id) {
                ids.push(entry.session_id.clone());
            }
        }
        ids
    }

    /// Whether `name` is this session's own name or a name it absorbed.
    pub fn stands_for_name(&self, name: &str) -> bool {
        self.workflow == name || self.absorbed.iter().any(|e| e.name == name)
    }
}

/// What a session's header says it is, from [`StateFileHeader::kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionKind {
    /// A workflow: no `kind`, or one this build doesn't know.
    #[default]
    Ordinary,
    /// An agent session's anchor (`kind: "anchor"`).
    Anchor,
    /// The record that closes an anchor (`kind: "anchor-close"`).
    AnchorClose,
}

impl SessionKind {
    /// The header value of an anchor.
    pub const ANCHOR: &'static str = "anchor";
    /// The header value of an anchor's close session.
    pub const ANCHOR_CLOSE: &'static str = "anchor-close";

    /// The kind a header's `kind` field names. An unknown value is
    /// [`SessionKind::Ordinary`].
    pub fn of(kind: Option<&str>) -> Self {
        match kind {
            Some(Self::ANCHOR) => SessionKind::Anchor,
            Some(Self::ANCHOR_CLOSE) => SessionKind::AnchorClose,
            _ => SessionKind::Ordinary,
        }
    }

    /// Whether koto keeps this session for its own bookkeeping rather than
    /// as a workflow: anchors and close sessions, which no workflow view
    /// lists and `koto next` refuses.
    pub fn is_koto_owned(self) -> bool {
        self != SessionKind::Ordinary
    }
}

impl StateFileHeader {
    /// What this header says the session is.
    pub fn session_kind(&self) -> SessionKind {
        SessionKind::of(self.kind.as_deref())
    }
}

/// Claim record written by the coordinator that picks up an agent
/// dispatch request.
///
/// Carries the coordinator id and the RFC 3339 claim timestamp. The
/// struct is treated as opaque by the type layer; ordering and
/// fencing semantics live in the claim sidecar and dispatch-epoch
/// fence (Issues 11 and 13).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssignmentClaim {
    /// Identifier of the claiming coordinator.
    pub coord_id: String,
    /// RFC 3339 UTC timestamp at which the claim was recorded.
    pub claimed_at: String,
}

/// Canonical-form snapshot of the batch task entry that spawned a
/// child workflow.
///
/// Recorded on a child's `WorkflowInitialized` event at spawn time so
/// later ticks can compare a fresh submission against the entry the
/// child was actually created under (see Decision 10 / R8 spawn-time
/// immutability). The snapshot captures exactly three fields — the
/// source template path, the variable bindings, and the `waits_on`
/// dependency list — in a deterministic shape:
///
/// * `template` is the source template path string as submitted by
///   the batch scheduler (the path used to compile the template, not
///   the post-compile cache-dir path). For entries that inherited
///   from the parent's `default_template`, this is the resolved
///   source path AS IT STOOD AT THE SPAWNING TICK (not a `None`
///   inherited marker).
/// * `vars` uses a [`BTreeMap`] so the serialized key order is
///   lexicographic and stable — two snapshots with the same bindings
///   serialize byte-identically, which is what R8 needs for
///   spawn-time comparison.
/// * `waits_on` is stored sorted ascending; R8 byte-equality
///   comparison relies on this canonical ordering.
///
/// The struct is only read/written via `WorkflowInitialized` events,
/// never on its own row, so it does not need its own type_name.
///
/// Prefer constructing via [`SpawnEntrySnapshot::new`] to ensure
/// `waits_on` is stored in canonical (sorted) form. Direct struct
/// literal construction is permitted but the caller is responsible
/// for pre-sorting `waits_on`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpawnEntrySnapshot {
    /// Source template path as submitted by the scheduler (the path
    /// used to compile the template, not the cache-dir path).
    pub template: String,
    /// Variable bindings in canonical (sorted) form.
    #[serde(default)]
    pub vars: BTreeMap<String, serde_json::Value>,
    /// `waits_on` dependency list, sorted ascending for canonical
    /// form; R8 byte-equality relies on this.
    #[serde(default)]
    pub waits_on: Vec<String>,
}

impl SpawnEntrySnapshot {
    /// Construct a `SpawnEntrySnapshot` with `waits_on` sorted into
    /// canonical (ascending) order.
    ///
    /// This is the preferred construction path: R8 spawn-time
    /// comparison is a byte-equality check, and two snapshots with
    /// the same dependency set must produce identical JSON. Sorting
    /// here makes that invariant hold regardless of the order the
    /// scheduler submitted dependencies in.
    pub fn new(
        template: String,
        vars: BTreeMap<String, serde_json::Value>,
        waits_on: Vec<String>,
    ) -> Self {
        let mut waits_on = waits_on;
        waits_on.sort();
        Self {
            template,
            vars,
            waits_on,
        }
    }
}

/// Most keys a check event's `rule_counts` holds.
pub const LOG_RULE_COUNTS_CAP: usize = 50;

/// Longest leading copy of each stream a failed command gate's
/// `gate_evaluated` records, in bytes of redacted UTF-8.
pub const LOG_STREAM_MAX_BYTES: usize = 4096;

fn is_false(b: &bool) -> bool {
    !*b
}

/// One rule's attempt counts on one check: the attempts on the state in the
/// current visit, and in the session, on which that check failed and
/// reported the rule at `error`, including the attempt that carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuleCount {
    pub visit: u64,
    pub session: u64,
}

/// A check event's `rule_counts`: rule id to [`RuleCount`], in the order the
/// check first reported each rule.
///
/// Serialized as a JSON object. Kept as a list so koto writes the keys in the
/// order first reported; the object's key order carries no meaning, and
/// reading an event back (through `serde_json::Value`) sorts them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleCounts(pub Vec<(String, RuleCount)>);

impl RuleCounts {
    /// The counts stored for `rule_id`, if any.
    pub fn get(&self, rule_id: &str) -> Option<RuleCount> {
        self.0.iter().find(|(r, _)| r == rule_id).map(|(_, c)| *c)
    }

    /// Whether no rule is counted.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for RuleCounts {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (rule, count) in &self.0 {
            map.serialize_entry(rule, count)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for RuleCounts {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = RuleCounts;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object of rule ids to {visit, session}")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut access: M,
            ) -> Result<RuleCounts, M::Error> {
                let mut entries = Vec::new();
                while let Some((rule, count)) = access.next_entry::<String, RuleCount>()? {
                    entries.push((rule, count));
                }
                Ok(RuleCounts(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// A polling gate's record on its `gate_evaluated` event
/// (DESIGN-koto-ci-wait-stale-keys.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollRecord {
    /// `done`, `pending`, `failed` or `timed_out` (an open vocabulary).
    pub status: String,
    /// Runs since the polling window opened, summed across ticks.
    pub evaluations: u64,
    /// The window start (RFC 3339): the first run of the gate since the
    /// latest entry into the state.
    pub since: String,
    /// Seconds from `since` to the end of the recorded run.
    pub elapsed_secs: u64,
}

/// The fields every check event (`gate_evaluated`, `default_action_executed`)
/// gained with failure reporting (DESIGN-koto-failure-reporting.md,
/// Gate-event schema). All are optional and serialized only when present, so
/// an event without them is byte-identical to one written before they
/// existed.
///
/// Read tolerantly: [`CheckEventFields::from_payload`] drops a field whose
/// value it can't read rather than rejecting the event, so a damaged
/// optional field never makes a log unreadable.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CheckEventFields {
    /// The state's session attempt number. The same on every check event of
    /// one attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    /// The state's attempt number in the current visit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visit_attempt: Option<u64>,
    /// The check's findings, at most
    /// [`LOG_FINDINGS_CAP`](crate::findings::LOG_FINDINGS_CAP), chosen
    /// and ordered by [`cap_findings`](crate::findings::cap_findings).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<crate::findings::Finding>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub findings_truncated: bool,
    /// On a failed check that reported a rule at `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_counts: Option<RuleCounts>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rule_counts_truncated: bool,
    /// Wall-clock run time of the check's command, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Why a judged check didn't pass, one of [`CHECK_REASONS`]: written on
    /// every evaluation whose outcome is neither `passed` nor `pending`.
    /// Telemetry only; nothing routes on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The check said its input wasn't ready to judge: it printed a
    /// `::koto-not-ready::` line, or exited with a code its gate lists in
    /// `not_ready_exit_codes`. Telemetry only: the outcome, routing and
    /// fallback finding are the same either way.
    #[serde(default, skip_serializing_if = "is_false")]
    pub not_ready: bool,
    /// `findings` holds koto's fallback finding. The fallback is written
    /// only when the check printed no `error` finding of its own, so it is
    /// then the one `error` finding whose rule id is the check's name.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback_logged: bool,
    /// The rules a command check said it handed to the agent, or refused
    /// to, one per `::koto-rule-delivered::` line it printed, at most
    /// [`LOG_RULE_DELIVERIES_CAP`](crate::findings::LOG_RULE_DELIVERIES_CAP).
    /// `koto next` appends one `rule_delivered` event per entry once its
    /// response has printed. Telemetry only; nothing routes on it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules_delivered: Vec<crate::findings::PrintedRuleDelivery>,
}

/// The values a check event's `reason` takes:
///
/// - `rule_failed`: the check printed at least one `error` finding of its
///   own (a decider check's failed criterion counts).
/// - `undecided`: it exited 2 with no `error` finding of its own.
/// - `no_finding`: any other failure with no `error` finding of its own.
/// - `timed_out`: the command, or a polling gate's window, ran out of time.
/// - `spawn_failed`: the command could not be started.
/// - `error`: anything else that kept the check from answering, such as a
///   failed wait or a decider check's error.
pub const CHECK_REASONS: &[&str] = &[
    "rule_failed",
    "undecided",
    "no_finding",
    "timed_out",
    "spawn_failed",
    "error",
];

impl CheckEventFields {
    /// Read the fields out of a raw event payload, keeping each one that
    /// parses and dropping each one that doesn't.
    pub fn from_payload(payload: &serde_json::Value) -> Self {
        fn field<T: serde::de::DeserializeOwned>(v: &serde_json::Value, key: &str) -> Option<T> {
            v.get(key)
                .filter(|x| !x.is_null())
                .and_then(|x| serde_json::from_value(x.clone()).ok())
        }
        let findings: Vec<crate::findings::Finding> = payload
            .get("findings")
            .and_then(|f| f.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| serde_json::from_value(f.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        CheckEventFields {
            attempt: field(payload, "attempt"),
            visit_attempt: field(payload, "visit_attempt"),
            findings,
            findings_truncated: field(payload, "findings_truncated").unwrap_or(false),
            rule_counts: field(payload, "rule_counts"),
            rule_counts_truncated: field(payload, "rule_counts_truncated").unwrap_or(false),
            duration_ms: field(payload, "duration_ms"),
            reason: field(payload, "reason"),
            not_ready: field(payload, "not_ready").unwrap_or(false),
            fallback_logged: field(payload, "fallback_logged").unwrap_or(false),
            rules_delivered: payload
                .get("rules_delivered")
                .and_then(|r| r.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| serde_json::from_value(r.clone()).ok())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// The event type `koto disputes record` appends.
pub const FINDING_DISPUTED: &str = "finding_disputed";

/// The `type` of a [`SessionAbsorbedEvent`].
pub const SESSION_ABSORBED: &str = "session_absorbed";
/// The `type` of a [`NameForwarded`] line.
pub const NAME_FORWARDED: &str = "name_forwarded";
/// The `type` of a [`SealRevoked`] line.
pub const SEAL_REVOKED: &str = "seal_revoked";

/// The payload of a `session_absorbed` event: the absorbed entry it
/// records, plus what the earlier session ran in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionAbsorbedEvent {
    /// The same values as the header's newest `absorbed` entry.
    #[serde(flatten)]
    pub entry: AbsorbedSession,
    /// The earlier session's workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_workspace: Option<String>,
    /// The earlier session's execution directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_execution_dir: Option<PathBuf>,
    /// The earlier session's command environment record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_environment: Option<CommandEnvironment>,
    /// Whether the replace restarted the workflow from its first state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart: bool,
    /// Under `--restart`, the archived copy of the earlier log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_log: Option<String>,
    /// Under `--restart`, the archived log's SHA-256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_log_sha256: Option<String>,
    /// The registered children that were missing from the bucket and that
    /// the caller said have stopped, by name. Additive: left out when empty,
    /// and an older build ignores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children_gone: Vec<String>,
}

/// The payload of a `name_forwarded` line on a name's root log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NameForwarded {
    /// The name's current place.
    pub place: SessionPlace,
    /// The session id at that place.
    pub by_session_id: String,
    /// The SHA-256 of the package index that session was built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// When the line was written.
    pub at: String,
}

/// The payload of a `seal_revoked` line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealRevoked {
    /// The successor the withdrawn seal named.
    pub by_session_id: String,
    /// Why the seal was withdrawn.
    pub reason: String,
    /// When the line was written.
    pub at: String,
}

/// A dispute of one rule's finding at a gate: the payload of the
/// [`FINDING_DISPUTED`] event `koto disputes record` appends.
///
/// A dispute is recorded, never obeyed: no gate outcome, route or state
/// reads it. `reason` has been through koto's known-credential redaction.
/// `source` is who disputed it, `agent` or `person` when koto writes it,
/// open on read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindingDispute {
    /// The state whose gate evaluation is disputed.
    pub state: String,
    /// The gate, or `__action__` for a state's default action.
    pub gate: String,
    /// The disputed rule's id.
    pub rule_id: String,
    /// Why the finding is wrong, redacted.
    pub reason: String,
    /// Who disputed it.
    pub source: String,
    /// The disputed evaluation's session attempt number: that of the most
    /// recent settled evaluation of `gate` in `state`. Absent when that
    /// evaluation predates attempt numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    /// The disputed evaluation's attempt number within its visit, under the
    /// same rule as `attempt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visit_attempt: Option<u64>,
}

// The events `koto review record` appends. Like a dispute, each is
// recorded and never obeyed: nothing the advance loop routes on reads them.
// Every value is koto's own word for it by the time it is stored: a value
// from a closed set, a schema bucket, a seat or section the session's
// template declares (or `other`), a validated rule id, a count or a flag.
// Nothing the caller wrote is stored as written unless it passed one of
// those checks.

/// The event type `koto review record ... round-started` appends.
pub const REVIEW_ROUND_STARTED: &str = "review_round_started";
/// The event type `koto review record ... verdicts` appends, one per entry.
pub const REVIEW_VERDICT_RECORDED: &str = "review_verdict_recorded";
/// The event type `koto review record ... decision` appends.
pub const REVIEW_DECISION_RECORDED: &str = "review_decision_recorded";
/// The event type `koto review record ... doc-checks` appends, one per entry.
pub const DOC_CHECK_RECORDED: &str = "doc_check_recorded";
/// The event type `koto review record ... rule-checks` appends: one per
/// call, holding every entry of its batch.
pub const DOC_RULE_CHECKS_RECORDED: &str = "doc_rule_checks_recorded";
/// The event type `koto review record ... section-written` appends.
pub const DOC_SECTION_RECORDED: &str = "doc_section_recorded";
/// The event type `koto review record ... fix` appends: one per call,
/// holding every entry of its batch.
pub const DOC_FIX_RECORDED: &str = "doc_fix_recorded";

/// A document review round's seats were spawned: the payload of
/// [`REVIEW_ROUND_STARTED`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewRoundStarted {
    /// `brief`, `prd`, `design` or `plan`. Absent when the caller named a
    /// format outside those four with `--doc-format`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    /// One of the seven document formats, when the caller gave
    /// `--doc-format`; absent otherwise, so a call without the flag stores
    /// what it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_format: Option<String>,
    /// The document's schema, bucketed (see `cli::review::bucket_schema`).
    pub schema: String,
    /// The round's number, from 1.
    pub round: u64,
    /// How many seats the round spawned, at least 1.
    pub seat_count: u64,
    /// Whether the round is a fallback round.
    pub fallback: bool,
}

/// One seat's verdict on one rule for one section: the payload of
/// [`REVIEW_VERDICT_RECORDED`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewVerdictRecorded {
    /// As on [`ReviewRoundStarted`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    /// As on [`ReviewRoundStarted`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_format: Option<String>,
    pub schema: String,
    pub round: u64,
    /// A seat the session's template declares, or `other`.
    pub seat: String,
    /// The rule's id, name-shaped and 1 to 128 bytes.
    pub rule_id: String,
    /// A section the session's template declares, or `other`.
    pub section: String,
    /// `pass` or `fail`.
    pub verdict: String,
}

/// What follows a review round: the payload of [`REVIEW_DECISION_RECORDED`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewDecisionRecorded {
    /// As on [`ReviewRoundStarted`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    /// As on [`ReviewRoundStarted`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_format: Option<String>,
    pub schema: String,
    pub round: u64,
    /// `rerun`, `fix_and_proceed`, `loop_back`, `proceed` or `stop`.
    pub decision: String,
}

/// One document check's result on a document: the payload of
/// [`DOC_CHECK_RECORDED`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocCheckRecorded {
    pub doc_type: String,
    pub schema: String,
    /// The check's rule id, name-shaped and 1 to 128 bytes.
    pub rule_id: String,
    /// `passed`, `failed` or `error`.
    pub outcome: String,
}

/// One rule's outcome in a [`DocRuleChecksRecorded`] call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocRuleCheck {
    /// The rule's id, name-shaped and 1 to 128 bytes.
    pub rule_id: String,
    /// `pass`, `fail`, `not_ready` or `error`.
    pub outcome: String,
}

/// One run of a document's rule checks at one moment: the payload of
/// [`DOC_RULE_CHECKS_RECORDED`]. One event per call, so every entry shares
/// the event's sequence number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocRuleChecksRecorded {
    /// The session's state when the call was made.
    pub state: String,
    /// One of the seven document formats.
    pub doc_format: String,
    /// `pre_jury`, `post_fix` or `post_create`.
    pub moment: String,
    pub entries: Vec<DocRuleCheck>,
}

/// A section of a document was written: the payload of
/// [`DOC_SECTION_RECORDED`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocSectionRecorded {
    /// The session's state when the call was made.
    pub state: String,
    /// One of the seven document formats.
    pub doc_format: String,
    /// A section the session's template declares, or `other`.
    pub section: String,
    /// `first` or `rewrite`.
    pub write: String,
}

/// One (rule, section) a fix answers, in a [`DocFixRecorded`] call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocFix {
    /// The answered rule's id, name-shaped and 1 to 128 bytes.
    pub rule_id: String,
    /// A section the session's template declares, or `other`.
    pub section: String,
    /// The check rule that decides the answered rule, name-shaped, or
    /// `none`.
    pub check_rule: String,
}

/// A fix applied to a document: the payload of [`DOC_FIX_RECORDED`]. One
/// event per call, so every entry shares the event's sequence number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocFixRecorded {
    /// The session's state when the call was made.
    pub state: String,
    /// One of the seven document formats.
    pub doc_format: String,
    /// `jury_fail` or `check_fail`.
    pub answers: String,
    /// The jury round the fix answers, 1 to 50; only on a `jury_fail` fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u64>,
    pub entries: Vec<DocFix>,
}

/// The event type `koto review record ... code-round` appends: one per
/// call, holding the round and every seat's verdict. Kept apart from the
/// document review events, so a reader of those never counts a code review
/// panel as a document jury.
pub const CODE_REVIEW_ROUND_RECORDED: &str = "code_review_round_recorded";

/// One seat's verdict in a [`CodeReviewRoundRecorded`] call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeReviewSeat {
    /// A seat the session's template declares, or `other`.
    pub seat: String,
    /// The model the seat ran on, as given when name-shaped (1 to 128
    /// bytes), `other` otherwise.
    pub model: String,
    /// `pass` or `fail`.
    pub verdict: String,
}

/// A code review round: the payload of [`CODE_REVIEW_ROUND_RECORDED`]. One
/// event per call, so the round and every seat share the event's sequence
/// number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeReviewRoundRecorded {
    /// The session's state when the call was made.
    pub state: String,
    /// The round's number, from 1.
    pub round: u64,
    /// The reviewed head, only ever as its digest (`sha256:` and 32 hex
    /// characters), never the value the caller gave.
    pub head: String,
    /// One per seat, at least one.
    pub entries: Vec<CodeReviewSeat>,
}

/// The event type a tick appends when its session joins a host pool's queue
/// (DESIGN-host-resource-pools.md, "Interfaces"): once per join, not on each
/// queued tick.
pub const POOL_QUEUED: &str = "pool_queued";
/// The event type a tick appends when it takes a slot of a host pool.
pub const POOL_ACQUIRED: &str = "pool_acquired";
/// The event type a tick appends when a slot it took is given back.
pub const POOL_RELEASED: &str = "pool_released";
/// The event type a tick appends when it starts a background action's runner.
pub const BACKGROUND_STARTED: &str = "background_started";
/// The event type a tick appends when it reads a background run's end.
pub const BACKGROUND_FINISHED: &str = "background_finished";

/// The payload of a [`POOL_QUEUED`] event. `workspace` is the workspace
/// directory's name the queue entry is keyed by, so a command that takes the
/// session out of `state` can find the entry to remove without the tick's
/// execution directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolQueued {
    pub state: String,
    pub pool: String,
    pub workspace: String,
}

/// The payload of a [`POOL_ACQUIRED`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolAcquired {
    pub state: String,
    pub pool: String,
    pub slot: usize,
    /// The background run the slot was taken for, when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// The payload of a [`POOL_RELEASED`] event. `reason` is one of `done`,
/// `failed`, `timed_out`, `lost`, `cancelled`, `lapsed`, `left_state` or
/// `pool_removed`; a string, so a reason a later version adds can't break
/// an older reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolReleased {
    pub state: String,
    pub pool: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// The payload of a [`BACKGROUND_STARTED`] event: the run this visit to
/// `state` started, and the host it runs on, so a tick on another machine
/// or after a reboot never acts on it as its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundStarted {
    pub state: String,
    pub run_id: String,
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// The pool whose slot the run holds, when it holds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// The tick that started the run carried a `koto next --tick-env` or
    /// `--tick-path` override, so the run's command got it (the tick's
    /// [`COMMAND_ENV_OVERRIDE`] event says what it was). Absent when the run
    /// got the session's recorded environment unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tick_override: bool,
}

/// The event type a `koto next` tick appends, before any gate or action
/// runs, when it carries a `--tick-env` or `--tick-path` override for the
/// commands it starts.
pub const COMMAND_ENV_OVERRIDE: &str = "command_env_override";

/// The payload of a [`COMMAND_ENV_OVERRIDE`] event: what this tick's
/// commands get on top of the session's recorded environment. Only this
/// tick's commands get it; a later tick without the flags runs its commands
/// with the recorded environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEnvOverride {
    /// The state the tick started in.
    pub state: String,
    /// The directory put first on `PATH`, from `--tick-path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prepend: Option<String>,
    /// The names and values from `--tick-env`, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
}

/// The payload of a [`BACKGROUND_FINISHED`] event: the tick read the run's
/// end. `outcome` is `done`, `failed`, `timed_out` or `lost`, or
/// `cancelled` when `koto cancel`, a removal, leaving the state or a new
/// visit's run stopped it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundFinished {
    pub state: String,
    pub run_id: String,
    pub outcome: String,
}

/// The id of the first background run `events` records as started with no
/// `background_finished` for it: a run no tick has settled. Read on every
/// platform, by a cloud import of another host's log as well as by koto's
/// own ticks.
pub fn unsettled_background_run(events: &[Event]) -> Option<String> {
    let finished: std::collections::HashSet<&str> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::BackgroundFinished(f) => Some(f.run_id.as_str()),
            _ => None,
        })
        .collect();
    events.iter().find_map(|e| match &e.payload {
        EventPayload::BackgroundStarted(b) if !finished.contains(b.run_id.as_str()) => {
            Some(b.run_id.clone())
        }
        _ => None,
    })
}

/// The event type every `koto session anchor open` appends to its anchor.
pub const ANCHOR_STARTED: &str = "anchor_started";

/// The event type a `koto init` or `koto next` under `KOTO_ANCHOR` appends
/// to that anchor.
pub const ANCHOR_ACTIVITY: &str = "anchor_activity";

/// The payload of an [`ANCHOR_STARTED`] event: one start of an agent
/// session against its anchor (DESIGN-session-retention.md, Decision 2).
///
/// `process` and `transcript` are digests (a SHA-256 prefix), never the
/// token or the path in clear text, since the event may sync off the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorStarted {
    /// The harness's start source: `startup`, `resume`, `compact`, `clear`
    /// or `other`.
    pub source: String,
    /// The harness session id the anchor was opened for.
    pub harness_session: String,
    /// What the open did: `new`, `continued`, `reopened` or `successor`.
    pub opened: String,
    /// A SHA-256 prefix of the process token, when one was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The workspace directory the agent session runs in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// A SHA-256 prefix of the harness's transcript path, when one was
    /// given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// The anchor this one succeeds, for a successor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor: Option<String>,
    /// Why a successor was opened: `closed`, `migrated`, `resume` or
    /// `clear`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The dispatcher the caller inherited, when it named one that is a
    /// valid anchor name other than this anchor's own. A malformed or
    /// self-naming value is never put here, so older readers never see one;
    /// it is kept, as a preview, in `origin` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_by: Option<String>,
    /// The workspace prefix of `dispatched_by` in the shared bucket (16
    /// lowercase hex digits), recorded beside it when the anchor is
    /// created: from `--dispatcher-prefix`, else `KOTO_DISPATCHER_PREFIX`,
    /// else the anchor's own prefix. Absent with no `dispatched_by`, on a
    /// continue, under a backend with no bucket, and on every event
    /// written before koto recorded it; a reader then takes the anchor's
    /// own prefix. Additive: an older reader skips it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatcher_prefix: Option<String>,
    /// Where the anchor came from, on the event that created it (a new
    /// anchor, a reopened one or a successor). Absent on a continue, whose
    /// creating event's origin stands, and on every event written before
    /// koto recorded it. It is written before the dispatched-by link, so a
    /// `dispatched` origin whose link then failed is followed by an
    /// [`ORIGIN_UNRECORDED`] event. A reader takes a `dispatched` origin as
    /// dispatched only with the dispatched-by link to it beside it, and as
    /// unrecorded without one, the event giving the reason; a link written
    /// later, by the next open or `koto session link`, settles it as
    /// dispatched whatever the event said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AnchorOrigin>,
}

/// The event type `koto session anchor open` appends when the dispatched-by
/// link it owes a new anchor could not be written.
pub const ORIGIN_UNRECORDED: &str = "origin_unrecorded";

/// An anchor's origin as its creating `anchor_started` records it: one of
/// three states, told apart by `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AnchorOrigin {
    /// The starting environment named `dispatcher`. A claim, not a proof:
    /// any process in that environment could have set it.
    Dispatched { dispatcher: String },
    /// The starting environment named no dispatcher.
    #[serde(rename = "none")]
    NoDispatcher,
    /// A dispatcher was named and couldn't be recorded. `named` is a
    /// bounded preview of the value, or a digest of it; `reason` is one of
    /// a closed list of fixed texts, never an error's own text.
    Unrecorded { named: String, reason: String },
}

impl AnchorOrigin {
    /// The `state` value: `dispatched`, `none` or `unrecorded`.
    pub fn state(&self) -> &'static str {
        match self {
            AnchorOrigin::Dispatched { .. } => "dispatched",
            AnchorOrigin::NoDispatcher => "none",
            AnchorOrigin::Unrecorded { .. } => "unrecorded",
        }
    }
}

/// The payload of an [`ORIGIN_UNRECORDED`] event: the anchor's creating
/// event named a dispatcher, and the open's write of its dispatched-by link
/// failed. It explains a missing link and says nothing once one is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginUnrecorded {
    /// A bounded preview of the dispatcher named.
    pub named: String,
    /// A fixed text from a closed list, never the store's error.
    pub reason: String,
}

/// The event type koto appends to a session when a write was let through
/// without the bucket confirming it: by `--offline`, or by
/// `--allow-store-mismatch` on a session whose header records another store.
pub const STORE_EXCEPTION_RECORDED: &str = "store_exception_recorded";

/// A session store as a [`STORE_EXCEPTION_RECORDED`] event names it: the
/// backend kind and, for the cloud backend, the bucket. Never an endpoint,
/// a credential or a prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreExceptionStore {
    /// `"local"` or `"cloud"`.
    pub kind: String,
    /// The bucket, for a cloud store that names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
}

/// The payload of a [`STORE_EXCEPTION_RECORDED`] event: which exception the
/// write ran under, the store the session's header records and the store the
/// writing process resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreExceptionRecorded {
    /// `offline` or `store_mismatch`.
    pub kind: String,
    /// The store the session's header records.
    pub recorded: StoreExceptionStore,
    /// The store the writing process resolved.
    pub resolved: StoreExceptionStore,
}

/// The event type koto appends to an anchor when its dispatcher record
/// changes after creation: on a recorded `continues`, a launcher's
/// correction, or an owner's adoption.
pub const DISPATCHER_CORRECTED: &str = "dispatcher_corrected";

/// The payload of a [`DISPATCHER_CORRECTED`] event: the anchor's
/// dispatcher is `new` from here on, at `new_prefix` in the shared bucket.
/// The latest of these, or the creating `anchor_started` when there is
/// none, is the anchor's dispatcher record. Additive: an older build lands
/// it in `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatcherCorrected {
    /// The dispatcher the record named before, `null` when it named none.
    #[serde(default)]
    pub old: Option<String>,
    /// The dispatcher the record names now.
    pub new: String,
    /// `new`'s workspace prefix (16 lowercase hex digits); absent under a
    /// backend with no bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_prefix: Option<String>,
    /// What changed the record: `continues`, `correction` or `adopted`.
    pub cause: String,
}

/// The event type a batch parent appends to its own log before it creates a
/// child: the parent's record that the child is its own
/// (DESIGN-parent-child-list.md, Decision 1).
pub const CHILD_REGISTERED: &str = "child_registered";

/// The event type a parent appends once, after the backfill that registered
/// the children of a batch it was already running when the child list
/// shipped (DESIGN-parent-child-list.md, Decision 5). A log holding it is
/// never listed for children again.
pub const CHILD_LIST_BEGUN: &str = "child_list_begun";

/// The payload of a [`CHILD_REGISTERED`] event. Additive: an older build
/// lands it in `Unknown`, and a payload this build can't parse does the same
/// rather than failing the read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRegistered {
    /// The `session_id` the child's header carries. The parent mints it
    /// before the child exists; a backfill copies it from the header.
    pub session_id: String,
    /// The child's session name.
    pub name: String,
    /// The batch task the child runs.
    pub task_name: String,
    /// The number of `rewound` events in the parent's log when the child was
    /// registered.
    pub epoch: u64,
}

/// The payload of a [`CHILD_LIST_BEGUN`] event. Additive, and degrades like
/// [`ChildRegistered`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildListBegun {
    /// The epoch the backfill registered children for.
    pub epoch: u64,
    /// What registered them: `backfill`.
    pub source: String,
}

/// The event type `koto wait set` appends to the waiting session's own log
/// when it records a wait (DESIGN-declared-waits.md, Decision 1).
pub const WAIT_RECORDED: &str = "wait_recorded";

/// The event type appended when koto or the engine ends a wait it knows
/// about. An end caused by the session going back to work is never
/// written: the read derives it (`crate::waits::is_activity`).
pub const WAIT_ENDED: &str = "wait_ended";

/// The payload of a [`WAIT_RECORDED`] event: one wait, in effect from this
/// event until a [`WAIT_ENDED`] naming it or the session's next activity.
/// Additive: an older build lands it in `Unknown`, and a payload this build
/// can't parse does the same rather than failing the read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitRecorded {
    /// The wait's identity, unique within the session.
    pub wait_id: String,
    pub source: crate::waits::WaitSource,
    pub items: Vec<crate::waits::WaitItem>,
    /// The harness session the waiting agent runs in, when koto knew it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    pub activity_hook: crate::waits::ActivityHook,
    /// The host program that promised to end the wait, recorded with
    /// `activity_hook: host` (`koto wait set --ended-by-host`). Absent on
    /// every other wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
}

/// The payload of a [`WAIT_ENDED`] event. Additive, and degrades like
/// [`WaitRecorded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitEnded {
    /// The wait this ends.
    pub wait_id: String,
    pub reason: crate::waits::WaitEndReason,
}

/// The payload of an [`ANCHOR_ACTIVITY`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorActivity {
    /// The session the command opened or ticked.
    pub session: String,
    /// The command: `init` or `next`.
    pub command: String,
}

/// The event type a whole-binding move (an older koto's `session rebind
/// --whole`) appended once it has made its new holder's anchor the session's only
/// held-by link.
pub const HELD_BY_REBOUND: &str = "held_by_rebound";

/// The event type a whole-binding move appends before it drops the
/// session's stored `/workflows` publish location.
pub const PUBLISH_LOCATION_DROPPED: &str = "publish_location_dropped";

/// The event type a whole-binding move appends before it replaces the
/// session's recorded command environment with its caller's.
pub const ENVIRONMENT_RERECORDED: &str = "environment_rerecorded";

/// The payload of the `execution_anchor_rebound` event a whole-binding move
/// appends: the plain rebind's `from` and `to`, plus `whole` and the
/// `origin.anchor_epoch` the move commits.
///
/// A variant of its own rather than two more fields on
/// [`EventPayload::ExecutionAnchorRebound`], so a plain rebind's line, and
/// every reader matching that variant's two fields, stay as they are. The
/// event type is the same: an older reader, which knows only `from` and
/// `to`, still reads the move as the anchor change it is. `epoch` is
/// absent when the session records no origin (a log older than origins),
/// which has no fence to raise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WholeRebound {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<PathBuf>,
    pub to: PathBuf,
    #[serde(default)]
    pub whole: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

/// The payload of a [`HELD_BY_REBOUND`] event: the held-by links a
/// whole-binding move at `epoch` adds and removes. It is appended before
/// the links change, so a move stopped part way finds the change it owes
/// already logged and makes it without logging it twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldByRebound {
    /// The `origin.anchor_epoch` the move committed.
    pub epoch: u64,
    /// The caller's anchor, when the session had no link to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<String>,
    /// Every other anchor the session held a link to, sorted.
    #[serde(default)]
    pub removed: Vec<String>,
}

/// The payload of a [`PUBLISH_LOCATION_DROPPED`] event: the publish
/// location a whole-binding move at `epoch` drops, so the next commit
/// publishes to the new holder's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishLocationDropped {
    /// The `origin.anchor_epoch` the move committed.
    pub epoch: u64,
    /// The location that was stored.
    pub was: String,
    /// Whether it was set with `koto workflows publish`.
    #[serde(default)]
    pub explicit: bool,
}

/// The payload of an [`ENVIRONMENT_RERECORDED`] event: the command
/// environment a whole-binding move at `epoch` records in place of the old
/// one, so the change to what every later command runs with is in the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRerecorded {
    /// The `origin.anchor_epoch` the move committed.
    pub epoch: u64,
    /// The record the header holds from this event on.
    pub environment: CommandEnvironment,
    /// The `PATH` entries recording dropped (empty and relative ones).
    #[serde(default)]
    pub dropped: Vec<String>,
    /// The variables whose recorded value changed, as
    /// `crate::engine::command_env::drift` names them.
    #[serde(default)]
    pub changed: Vec<String>,
}

/// The leading bytes of a failed command gate's streams, as
/// `gate_evaluated` records them beside its unchanged `output`.
///
/// Each stream is at most [`LOG_STREAM_MAX_BYTES`] of redacted text, cut on
/// a character and marker boundary. A truncation flag is `true` when the
/// logged text holds less than the command printed, whether the capture
/// bound or the log cut removed it, and is omitted when `false`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LoggedStreams {
    pub stdout: String,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stdout_truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stderr_truncated: bool,
}

impl LoggedStreams {
    /// Read the streams out of a raw payload: present when both strings are.
    fn from_payload(payload: &serde_json::Value) -> Option<Self> {
        let stdout = payload.get("stdout")?.as_str()?.to_string();
        let stderr = payload.get("stderr")?.as_str()?.to_string();
        let flag = |k: &str| payload.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        Some(LoggedStreams {
            stdout,
            stderr,
            stdout_truncated: flag("stdout_truncated"),
            stderr_truncated: flag("stderr_truncated"),
        })
    }
}

/// Who ran the `koto init --supersede` that fenced a session, as the
/// [`EventPayload::SessionSuperseded`] event records it. Each field is
/// whatever the environment said, and absent when it said nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SupersedeActor {
    /// The agent session the command ran in (`CLAUDE_CODE_SESSION_ID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_session: Option<String>,
    /// The host the command ran on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The user the command ran as (`USER`, else `LOGNAME`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// Type-specific payload for each event variant.
///
/// Each variant's inner fields are serialized directly as the `payload`
/// object. The discriminant is carried by `Event.event_type`, not by
/// serde's enum tagging.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum EventPayload {
    WorkflowInitialized {
        template_path: String,
        #[serde(default)]
        variables: HashMap<String, String>,
        /// Canonical-form task entry recorded when the workflow was
        /// spawned by a batch scheduler (Decision 10 / 2 amendment).
        /// `None` for top-level `koto init`; `Some` for children
        /// materialized by `init_child_from_parent` with a parent.
        ///
        /// Additive field: `#[serde(default, skip_serializing_if = ...)]`
        /// keeps pre-feature state files round-tripping unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn_entry: Option<SpawnEntrySnapshot>,
        /// The name of the machine that created the session
        /// ([`crate::session::version::machine_name`]), written by every
        /// creation path. Kept on the append-only event rather than the
        /// header, so a release that rewrites the header without knowing
        /// the field can't drop it. `None` for a session created before the
        /// field existed, which reads as an unknown machine.
        ///
        /// Additive field, like `spawn_entry`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Transitioned {
        from: Option<String>,
        to: String,
        condition_type: String,
        /// When the transition was triggered by a `skip_if` condition,
        /// this field records the matched key-value pairs from the
        /// state's `skip_if` map. `None` for ordinary evidence-driven
        /// or gate-driven transitions.
        ///
        /// Additive field: omitted from serialization when `None` so
        /// pre-feature JSONL files round-trip without modification.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skip_if_matched: Option<BTreeMap<String, serde_json::Value>>,
        /// The transition's `context_assignments`, resolved when it fired
        /// (koto#204): context key to the value written.
        ///
        /// Recording them here is what makes the write atomic with the
        /// transition: the event is the durable record, and the context store
        /// is brought up to date from it -- right after the append, and again
        /// at the session's next tick if that write did not land; a read in
        /// between answers the value from here without storing it
        /// (`crate::engine::context_assign`).
        ///
        /// Additive field: omitted when `None` so pre-feature logs round-trip.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_assignments: Option<BTreeMap<String, String>>,
        /// The value conditions (`vars.NAME: <string>`) that selected this
        /// transition: each variable name mapped to the value it matched.
        /// Read from the taken edge's `when` clause and, on a `skip_if`
        /// advance, the `skip_if` map too. `is_set` conditions aren't
        /// recorded.
        ///
        /// Additive field: omitted when `None`, so a transition that didn't
        /// route on a value, and every pre-feature log, serializes as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vars_matched: Option<BTreeMap<String, String>>,
    },
    EvidenceSubmitted {
        state: String,
        fields: HashMap<String, serde_json::Value>,
        /// Working directory of the process that submitted this
        /// evidence. Used by the batch scheduler's path resolver as
        /// the final fallback for relative child-template paths
        /// (Decision 4 / 14 in DESIGN-batch-child-spawning.md).
        ///
        /// Captured from `std::env::current_dir()` at submission
        /// time. `None` for evidence submitted before this field
        /// existed; the resolver tolerates the absence by leaving
        /// the relative path unchanged.
        ///
        /// Additive field: serde-optional, omitted when `None`, so
        /// older state files round-trip cleanly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submitter_cwd: Option<PathBuf>,
        /// Who produced this evidence when it wasn't the agent. `"decider"`
        /// marks an answer koto applied from an opted-in decider; `None`
        /// (the key absent) is agent-submitted evidence.
        ///
        /// Only the engine sets it: `--with-data` builds the event with
        /// `None`, and a `source` key inside submitted data lands in
        /// `fields`. A string rather than an enum, so a value a later
        /// version adds can't break an older reader.
        ///
        /// Additive field: omitted when `None`, so agent evidence
        /// serializes byte-identically to logs written before it existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// The submission's enum and boolean fields as telemetry may carry
        /// them, keyed by field name: an enum field's value when the state's
        /// `accepts` block declares it (as its digest when it doesn't fit
        /// the run journal's name shape), `other` when it doesn't, and a
        /// boolean as `true` or `false`. String and number fields, and
        /// fields the submission left out, have no entry. Written by
        /// `koto next --with-data`, which has the compiled template; the
        /// run journal relays one `evidence_field` record per entry.
        ///
        /// Additive field: omitted when `None`, so evidence written before
        /// it existed, and evidence koto writes itself, serializes as
        /// before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exported_fields: Option<BTreeMap<String, String>>,
    },
    IntegrationInvoked {
        state: String,
        integration: String,
        output: serde_json::Value,
    },
    DirectedTransition {
        from: String,
        to: String,
        /// Optional human-readable reason for this directed transition.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rationale: Option<String>,
        /// The `gate-pass` decision this event commits, when it passed a gate
        /// (DESIGN-decision-record.md, Decision 3). Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<serde_json::Value>,
    },
    Rewound {
        from: String,
        to: String,
        /// Optional human-readable reason for this rewind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rationale: Option<String>,
        /// Whether this rewind opened a new epoch of batch children: true
        /// when the state it left declares `materialize_children`. Absent on
        /// an event an older koto wrote, or when the template couldn't be
        /// read; the parent then reads it from the rest of its log
        /// (DESIGN-parent-child-list.md, Decision 3).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opens_epoch: Option<bool>,
    },
    /// Emitted when a context artifact is stored: by `koto context add`, and
    /// by koto's own writes to the store (the batch final view, the
    /// published `/workflows` location, a cloud pull).
    ContextAdded {
        /// The context key under which the artifact was stored.
        key: String,
        /// SHA-256 hex digest of the artifact content.
        hash: String,
        /// Size of the artifact content in bytes.
        size: u64,
        /// Who wrote the key: `agent`, `koto` or `sync` (an open
        /// vocabulary). Absent on events written before writers were
        /// recorded, which read as an unknown writer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writer: Option<String>,
    },
    /// Emitted when a context key is removed via `koto context remove`.
    ///
    /// Carries the key alone: there is no content left to hash or measure, and
    /// recording the departed artifact's digest would invite a reader to treat
    /// the log as a way to recover it. Additive per `docs/STABILITY.md`, so it
    /// does not move `CURRENT_SCHEMA_VERSION` -- an older build lands it in
    /// `Unknown` and reads the rest of the log unharmed.
    ContextRemoved {
        /// The context key that was removed.
        key: String,
        /// Who removed the key (`agent` for `koto context remove`). Absent on
        /// events written before writers were recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writer: Option<String>,
    },
    /// One clearing of a state's `clear_on_entry` keys, for one entry into
    /// the state (DESIGN-koto-ci-wait-stale-keys.md). Carries key names only,
    /// never values, hashes or sizes. `entry_seq` is the persisted sequence
    /// number of the entry event the clearing belongs to: any entry, a
    /// self-transition included (the epoch boundary, not the visit one).
    /// Additive: an older build lands it in `Unknown` and reads the rest of
    /// the log unharmed.
    ContextCleared {
        /// The state whose entry was cleared.
        state: String,
        /// The keys removed, in declaration order.
        keys: Vec<String>,
        /// Sequence number of the entry event this clearing belongs to.
        entry_seq: u64,
    },
    /// An unfinished last line was cut off the log here: part of an event
    /// whose writer was stopped (koto#1368). This event is in the line's
    /// place, so the log says that something is missing. It says how much and
    /// where, and nothing of what the line held.
    LogTailCut {
        /// How many bytes were cut off.
        bytes: u64,
        /// The `seq` of the last whole event before them; 0 when there is
        /// none.
        after_seq: u64,
    },
    /// A `koto next` on this session showed the cut that a `log_tail_cut`
    /// event says, so nothing has to keep the session for that any more.
    LogTailSeen {
        /// The `seq` of that `log_tail_cut` event.
        cut_seq: u64,
    },
    /// One logged read of a context key. Never carries content or size: a
    /// present key's `hash` is what joins the read to the write that
    /// produced it (the latest write of the key below this event's `seq`
    /// whose hash matches).
    ContextRead {
        /// The key read.
        key: String,
        /// Who read it: `gate`, `cli`, `result` or `decider` (an open
        /// vocabulary).
        reader: String,
        /// The workflow's current state at the read.
        state: String,
        /// Whether the key existed.
        present: bool,
        /// Lowercase hex SHA-256 of the content; present exactly when
        /// `present` is true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<String>,
        /// `content` or `presence`; absent means `content`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<String>,
        /// The gate's name when `reader` is `gate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
        /// The session read, on a read recorded in the reader's anchor
        /// rather than in the session it read (a `koto context get` or
        /// `koto context exists` from another agent session). Absent on a
        /// read logged in the session it read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    WorkflowCancelled {
        state: String,
        reason: String,
        /// The run that replaced this one, on a cancel written by the
        /// close of a replaced run. Absent on every other cancel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced_by: Option<String>,
        /// The replacing run's session id, as its header records it.
        /// Present only beside `replaced_by`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced_by_session_id: Option<String>,
    },
    DefaultActionExecuted {
        state: String,
        command: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
        /// True when the command emitted more output than the runner
        /// retains, so `stdout`/`stderr` hold only the first bytes.
        ///
        /// Additive: events written before the reader-thread change omit
        /// the field and deserialize as `false`.
        #[serde(default)]
        truncated: bool,
        /// The attempt stamp, findings, rule counts (check `__action__`)
        /// and duration. Each is omitted when absent.
        #[serde(flatten)]
        check: CheckEventFields,
    },
    DecisionRecorded {
        state: String,
        decision: serde_json::Value,
    },
    GateEvaluated {
        state: String,
        gate: String,
        output: serde_json::Value,
        outcome: String,
        timestamp: String,
        /// The attempt stamp, findings, rule counts and duration. Each is
        /// omitted when absent.
        #[serde(flatten)]
        check: CheckEventFields,
        /// On a command gate whose outcome isn't `passed`: the leading
        /// bytes of each redacted stream.
        #[serde(flatten)]
        streams: Option<LoggedStreams>,
        /// On a polling gate: where the poll stood when this evaluation was
        /// recorded. Omitted on every other gate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        poll: Option<PollRecord>,
    },
    GateOverrideRecorded {
        state: String,
        gate: String,
        rationale: String,
        override_applied: serde_json::Value,
        actual_output: serde_json::Value,
        timestamp: String,
        /// The `gate-pass` decision this event commits, when it passed a gate
        /// (DESIGN-decision-record.md, Decision 3). Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<serde_json::Value>,
    },
    /// Per-tick audit record emitted by the batch scheduler on
    /// non-trivial ticks (Decision 11 / Issue #16). `tick_summary`
    /// carries per-tick counts (spawned, errored, skipped) and a
    /// `reclassified` flag; non-trivial means any of these non-zero /
    /// true. Pure no-op ticks deliberately skip the append to prevent
    /// log bloat.
    SchedulerRan {
        /// Parent state the scheduler ran against.
        state: String,
        /// Per-tick outcome summary — see [`SchedulerTickSummary`].
        tick_summary: SchedulerTickSummary,
        /// RFC 3339 UTC timestamp mirroring [`Event::timestamp`]. Kept
        /// inside the payload so downstream consumers reading just the
        /// payload don't need to pair it with the outer envelope.
        timestamp: String,
    },
    /// Emitted once per completed batch: the first time the
    /// `children-complete` gate on a `materialize_children` state reports
    /// `all_complete: true` for the batch it holds, whichever state the
    /// completing tick ends in. `state` is the batching state. A session
    /// can hold one per batching state, and another whenever a batch
    /// completes again after a retry or rewind or with changed per-child
    /// outcomes (Issues #263, #275).
    ///
    /// The `view` payload freezes the final batch shape at the moment
    /// the event appends: subsequent `koto status` reads and terminal
    /// `done` responses replay the most recent `BatchFinalized` to
    /// populate `batch_final_view` and to label `batch.phase: "final"`.
    ///
    /// Retries that re-enter the batched state do NOT mutate the prior
    /// event; they simply append a fresh `BatchFinalized` on the next
    /// pass. Consumers always read the MOST RECENT event. See
    /// DESIGN-batch-child-spawning.md Decision 13.
    BatchFinalized {
        /// The `materialize_children` state the batch finalized from.
        state: String,
        /// Frozen snapshot of the `children-complete` gate output at
        /// finalization time.
        view: serde_json::Value,
        /// RFC 3339 UTC timestamp mirroring [`Event::timestamp`].
        timestamp: String,
        /// Optional marker identifying the event that invalidated this
        /// finalization. Populated only when the log carries a later
        /// retry / rewind that re-entered the batched state. Written
        /// as `None` at append time; higher-level code that replays
        /// the log may compute and attach this projection when
        /// rendering stale events. See
        /// [`crate::cli::batch::annotate_superseded_batch_finalized`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        superseded_by: Option<SupersededByRef>,
    },
    /// Emitted on the PARENT'S log once per arrival of a child workflow at
    /// a terminal state, whether the child's session is then removed or
    /// kept (a failure terminal, or `--no-cleanup`; koto issue 240), and
    /// again on a later tick that removes a session it did not just land
    /// in.
    ///
    /// Issue #134: the `children-complete` gate enumerates children
    /// via `backend.list()`, but auto-cleanup on the child's own
    /// terminal tick removes the child's session directory before the
    /// next `koto next <parent>` call can observe it. Without this
    /// event, the gate evaluator reclassifies a cleaned-up child as
    /// "pending" (no state file on disk, no classification entry) and
    /// the batch never satisfies `all_complete`.
    ///
    /// The event is appended to the parent's log (NOT the child's)
    /// before any `backend.cleanup(child)`, so the parent can
    /// synthesize a `ChildSnapshot` for any task whose on-disk state
    /// file has disappeared. On-disk snapshots always win over event
    /// replay (they are fresher — e.g., after a retry respawn), so
    /// the event is purely a fallback for the cleaned-up case.
    ChildCompleted {
        /// Full composed session id (e.g. `"parent.task-1"`).
        child_name: String,
        /// Short task name — the piece after the `<parent>.` prefix.
        /// For non-composed children (legacy `koto init --parent`
        /// without a batch hook) this equals `child_name`.
        task_name: String,
        /// Terminal outcome classification as a typed enum —
        /// serialized as snake_case (`"success"`, `"failure"`,
        /// `"skipped"`) to keep the wire format stable. Typed at
        /// the Rust level so the gate evaluator's match is
        /// exhaustive; silent typo fallbacks were a correctness
        /// risk with a stringly-typed variant.
        outcome: TerminalOutcome,
        /// The child's final state name. Used by the gate's
        /// `failure_mode` projection when `outcome == Failure`.
        final_state: String,
        /// Copy of the child's auto-promoted [`WorkflowResult`], carried
        /// on the parent's log so the converge gate can read it without
        /// opening the (possibly auto-cleaned) child session
        /// (DESIGN-request-store-converge.md Decision 3).
        ///
        /// Additive field: serde-optional, omitted from the wire when
        /// `None`, so pre-feature parent logs round-trip unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<WorkflowResult>,
        /// Copy of the `failure_reason` the child's own
        /// [`RequestStoreResult`](EventPayload::RequestStoreResult) recorded,
        /// for a child that ended in a failure state having written one
        /// (koto#278). The batch gate falls back to it once the child's
        /// log is gone. Additive field, omitted from the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_reason: Option<String>,
        /// The child's header `session_id`, when the writer knew it
        /// (DESIGN-parent-child-list.md). Additive field, omitted from the
        /// wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// Emitted by `koto session update --intent` to update the workflow's
    /// stated goal concurrently with execution. Multiple events may appear;
    /// the last one wins (see `derive_intent`).
    IntentUpdated { intent: String },
    /// Emitted on the first tick of a session that carries no
    /// `execution_dir` in its header -- a session created before
    /// execution anchoring existed (R14). The tick adopts the
    /// directory it is running from, records it on the header, and
    /// appends this event.
    ///
    /// The event is what makes the adoption visible; the header field
    /// is what makes it happen once. A later tick finds
    /// `execution_dir` recorded and takes the ordinary path, so
    /// exactly one of these can appear per session.
    ExecutionAnchorAdopted { anchor: PathBuf },
    /// Emitted on the first tick of a session whose header carries no
    /// `command_environment` -- a session created by a koto that recorded
    /// none (DESIGN-koto-fixed-environment.md, R16). The tick records the
    /// ticking process's fixed values and koto's default live names on the
    /// header and appends this event, so the log shows when the record
    /// arrived after the fact and which `PATH` entries were dropped.
    ///
    /// Carries the record itself, which holds no secret: the three fixed
    /// values and a list of names. Normally one appears per session, because
    /// the header field is what the next tick finds; a crash between the
    /// event and the header write leaves one the next tick repeats.
    EnvironmentAdopted {
        environment: CommandEnvironment,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<String>,
    },
    /// Emitted by `koto session rebind` when a developer deliberately
    /// moves a session's execution anchor (R13). Rebinding is the only
    /// way an anchor changes once it is recorded, so the log tells a
    /// reader every directory the session has been bound to and when
    /// each move happened.
    ///
    /// `from` is absent when the session recorded no anchor -- a log
    /// written before anchoring existed, rebound before a tick had the
    /// chance to adopt one.
    ///
    /// Unlike [`ExecutionAnchorAdopted`](EventPayload::ExecutionAnchorAdopted),
    /// several of these can appear in one log: a checkout can move more
    /// than once.
    ExecutionAnchorRebound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<PathBuf>,
        to: PathBuf,
    },
    /// Appended by `koto session update --execution-dir` when a session's
    /// working directory, the one every tick runs its gates and actions in,
    /// changes. The change is a setting: the session's id, name and stored
    /// location stay as they were. Several can appear in one log.
    ///
    /// `from` is absent when the session recorded no directory. Logs
    /// written by an older koto record the same change as
    /// [`ExecutionAnchorRebound`](EventPayload::ExecutionAnchorRebound),
    /// which still reads.
    ExecutionDirChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<PathBuf>,
        to: PathBuf,
    },
    /// Appended by `koto session update --refresh-environment` when the
    /// session's recorded command environment is recorded again from the
    /// invoking shell. The header's `command_environment` holds the new
    /// record; the event carries no value of any variable.
    ///
    /// `changed` names the recorded variables (`PATH`, `HOME`,
    /// `XDG_CONFIG_HOME`) whose value changed, and `dropped` the entries of
    /// the shell's `PATH` that weren't recorded, as in
    /// [`EnvironmentAdopted`](EventPayload::EnvironmentAdopted). Several can
    /// appear in one log.
    EnvironmentRefreshed {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changed: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<String>,
    },
    /// Appended by `koto session import` after the source session's events,
    /// which the import copies verbatim, so the log says where everything
    /// before it came from: the workspace path and session name given to
    /// the import, the source's `session_id`, and the importing machine's
    /// id and name.
    ///
    /// `machine_name` is the importing machine's name, which
    /// [`producing_machine`] reports for the copy from this event on. It is
    /// absent from an import made by a release that predates it.
    ///
    /// State derivation ignores it. Additive: it does not move
    /// `CURRENT_SCHEMA_VERSION`, and an older build lands it in
    /// [`Unknown`](EventPayload::Unknown) and keeps reading the log.
    SessionImported {
        from_workspace: String,
        from_session: String,
        from_session_id: String,
        machine_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine_name: Option<String>,
    },
    /// The fence `koto init --continues PRED --supersede` appends to the
    /// predecessor's own log: from this event on the session is superseded
    /// by session `by` (whose header carries `by_session_id`), and koto
    /// refuses every further write to it with `session_superseded` while
    /// its reads keep working.
    ///
    /// Appended under the log's append lock, so of two successors racing to
    /// supersede one session the first append wins; a log holding more
    /// than one is read by its first. `actor` says who ran the command.
    ///
    /// State derivation ignores it. Additive: it does not move
    /// `CURRENT_SCHEMA_VERSION`, and an older build lands it in
    /// [`Unknown`](EventPayload::Unknown) and keeps reading the log.
    SessionSuperseded {
        by: String,
        by_session_id: String,
        actor: SupersedeActor,
        at: String,
        /// True when `by` replaced this run rather than continuing it: the
        /// close that wrote this fence also cancelled the run. Omitted when
        /// false, so a plain supersede fence reads as it always has.
        #[serde(default, skip_serializing_if = "is_false")]
        replaced: bool,
        /// Where the successor lives, on a fence `koto session replace`
        /// wrote. Additive: omitted when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<SessionPlace>,
        /// Where the name was first created, on a replace fence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<SessionPlace>,
        /// The replace attempt that wrote the fence (a UUID).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<String>,
        /// The SHA-256 of the package index the successor was built from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        package: Option<String>,
    },
    /// A state's `default_action` delivered its stdout under the name the
    /// state declared in `capture_stdout_as`
    /// (DESIGN-koto-runs-commands.md Decision 1).
    ///
    /// This event is the durable record of a captured value; the per-tick
    /// overlay is only the in-memory view of the same write.
    /// [`crate::engine::substitute::bindings_from_events`] folds these in
    /// event order, so re-entering the producing state means the later value
    /// wins, and a rewind past that state leaves the value in place -- the log
    /// is never truncated.
    ///
    /// `value` has already been trimmed and checked against the variable
    /// allowlist, so a value that reached the log is one substitution can use.
    /// The event is additive and does not move `CURRENT_SCHEMA_VERSION`: an
    /// older build lands it in [`Unknown`](EventPayload::Unknown) and keeps
    /// reading the log.
    VariableCaptured { key: String, value: String },
    /// An accepted attach re-applied the session's `rebind: true` variables
    /// from the attaching invocation (`crate::engine::variables`).
    ///
    /// `variables` carries only the names whose value changed, with their new
    /// values; [`crate::engine::substitute::bindings_from_events`] folds it in
    /// event order, so the later of two rebinds wins. Additive: it does not
    /// move `CURRENT_SCHEMA_VERSION`, and an older build lands it in
    /// [`Unknown`](EventPayload::Unknown) and keeps reading the log.
    VariablesRebound {
        variables: BTreeMap<String, String>,
        /// The values the changed variables held before this rebind, keyed
        /// like `variables`. Additive: omitted when empty, so a log written
        /// before the field existed round-trips unchanged.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        previous: BTreeMap<String, String>,
    },
    /// Carries the auto-promoted [`WorkflowResult`] envelope on a child's
    /// own session log (wire `type: "request_store.result"`, in the
    /// reserved `request_store.*` namespace;
    /// DESIGN-request-store-converge.md Decision 3).
    ///
    /// Emitted by `append_request_store_result_to_child` on the child's
    /// own session log at the terminal tick (Issue 3). The converge gate
    /// prefers this durable child-log copy and falls back to the copy
    /// that rides the parent's [`ChildCompleted`] event once the child
    /// has been auto-cleaned. Unknown to older koto builds, the event
    /// falls through the [`Unknown`] fallthrough (the type STRING is
    /// unrecognized there — distinct from a malformed payload on a
    /// recognized type, which is a deserialization failure).
    RequestStoreResult {
        result: WorkflowResult,
        /// The `failure_reason` context key the session wrote during the
        /// run that ended in this failure state, one line and bounded
        /// (koto#278). A parent's batch view reports it as the failed
        /// child's `reason`. Resolved once, with the result, so a later
        /// context write does not change it. `None` for a success or
        /// skipped terminal, or when no reason was written. Additive
        /// field, omitted from the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_reason: Option<String>,
    },
    /// Emitted on a request's own log when the request is created
    /// (wire `type: "request.created"`).
    ///
    /// The `request.*` namespace is deliberately distinct from
    /// `request_store.*`: the latter is also reserved as an
    /// [`EvidenceSubmitted`](EventPayload::EvidenceSubmitted)
    /// `fields.kind` prefix (see [`crate::engine::audit`]), and one
    /// prefix must not denote two layers of the log format. The two
    /// strings diverge at byte 7 (`.` vs `_`), so neither is a prefix
    /// of the other under the audit module's `starts_with` check.
    ///
    /// `legs` is a [`BTreeMap`] rather than a `HashMap` so the
    /// serialized form is byte-stable, which is what makes two reads of
    /// an unchanged request compare equal.
    RequestCreated {
        request_id: String,
        requested_by: String,
        coordinator_of_record: String,
        legs: BTreeMap<String, LegDeclaration>,
        /// Shared context inputs for the whole request. Per-leg inputs
        /// live on each [`LegDeclaration`]; this is the common context,
        /// not the individual ask.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inputs: Option<serde_json::Value>,
    },
    /// Emitted when a leg is bound to a child session
    /// (wire `type: "request.leg_bound"`).
    ///
    /// This event is authoritative for the binding; the mirrored
    /// pointer on the child's own header is a best-effort denormalization
    /// and is repairable from here.
    ///
    /// `dispatch_epoch` is captured from the child's header at bind time
    /// and is what the leg's mutating paths fence against. Recording it
    /// here rather than re-reading the child's header is deliberate: the
    /// child's session may be deleted on its terminal tick (any terminal
    /// but a failure one, unless `--no-cleanup` keeps it) while this record
    /// outlives it, so a header-based fence would go blind during exactly
    /// the window a displaced agent may still be running. `None` only for
    /// a child whose header carries no epoch, which `bind` rejects.
    RequestLegBound {
        request_id: String,
        leg_name: String,
        child_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dispatch_epoch: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<String>,
        /// `Some(SelfAttached)` when a root session bound itself through
        /// `koto request attach`. Absent on a coordinator's bind of a
        /// dispatched child. Additive: pre-existing logs replay as
        /// absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attach: Option<LegAttach>,
        /// The self-attached session's template identity, recorded so a
        /// reader can tell which template answered the leg. Additive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        template: Option<TemplateIdentity>,
        /// The process that wrote the bind, as koto observed it there:
        /// harness session id, anchor and label, each `unknown` when koto
        /// couldn't read it. Never taken from `issued_by`. Additive: a bind
        /// written before koto stamped them replays as `None`, which reads
        /// differently from an `unknown` stamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed: Option<LegStamp>,
    },
    /// A mid-flight progress append on a leg
    /// (wire `type: "request.leg_progress"`).
    ///
    /// Repeatable and append-only: an append never overwrites a prior
    /// one. `content` is a [`BTreeMap`] for the same byte-stability
    /// reason as [`RequestCreated::legs`].
    RequestLegProgress {
        request_id: String,
        leg_name: String,
        content: BTreeMap<String, serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<String>,
    },
    /// A leg's terminal answer (wire `type: "request.leg_result"`).
    ///
    /// Reuses [`WorkflowResult`] verbatim so a coordinator reads every
    /// leg uniformly and a child-fulfilled leg needs no translation.
    /// `source` records whether the result was promoted from a bound
    /// child's terminal tick or recorded explicitly; it is recorded
    /// rather than derived, so a later change to which paths may
    /// resolve a leg cannot make old events retroactively ambiguous.
    RequestLegResult {
        request_id: String,
        leg_name: String,
        result: WorkflowResult,
        source: LegResultSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<String>,
        /// The terminal state a promoted result came from. Set only by
        /// promotion; absent on explicit and refused results and on events
        /// written before the field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        final_state: Option<String>,
        /// The writing process's identity as koto observed it, never the
        /// `issued_by` claim. Written on every result, whatever its source;
        /// absent only on events written before the field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed: Option<LegStamp>,
    },
    /// A leg the requester stopped waiting on
    /// (wire `type: "request.leg_abandoned"`).
    ///
    /// Abandonment has its own variant because it can ride neither
    /// [`RequestLegResult`] (a [`WorkflowResult`] has no abandoned
    /// status, and an abandoned leg rejects results) nor
    /// [`RequestClosed`] (abandoning one leg leaves the rest open).
    RequestLegAbandoned {
        request_id: String,
        leg_name: String,
        rationale: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<String>,
    },
    /// The request's terminal event (wire `type: "request.closed"`).
    RequestClosed {
        request_id: String,
        disposition: CloseDisposition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<String>,
    },
    /// Records that a response carried a phase's instructions to a caller.
    ///
    /// Appended by both `koto next` response-construction sites, after the
    /// response has been printed, when it carried the phase's instructions.
    /// The ordering is deliberate: a crash between printing and appending
    /// re-delivers on the next tick, which is the benign direction.
    ///
    /// Records only the phase the delivery applies to. Whether the caller has
    /// already been given a phase's instructions cannot be derived from the
    /// events that already exist: a non-advancing tick on an `accepts`-only
    /// phase appends nothing at all, so two sessions differing only in whether
    /// instructions were delivered would produce byte-identical logs. See
    /// DESIGN-inline-phase-details.md Decision 1.
    ///
    /// The phase is named rather than left implicit so a reader can tell a
    /// delivery belonging to an intermediate phase of a multi-hop advance from
    /// one belonging to the phase the workflow now occupies. Additive per
    /// `docs/STABILITY.md`, so it does not move `CURRENT_SCHEMA_VERSION` -- an
    /// older build lands it in `Unknown` and reads the rest of the log unharmed.
    ///
    /// Declared last among the real variants on purpose. The enum is
    /// `#[serde(untagged)]`, and untagged struct variants ignore fields they do
    /// not declare, so a variant requiring only `state` matches any payload
    /// carrying a `state` -- including `WorkflowCancelled`'s and
    /// `DecisionRecorded`'s. Production reads never see that, because they
    /// dispatch on `Event`'s `type` string rather than through the derived
    /// impl, but keeping this variant behind the more specific ones costs
    /// nothing and removes the trap for anyone who does reach for it.
    /// One decider consultation for a state visit
    /// (DESIGN-jev-decision-offload.md, Decision 2 and Decision 4).
    ///
    /// A visit is consulted at most once: an event for `(state, visit_seq)`
    /// is what makes the consultation sticky across `koto next` calls. The
    /// payload holds names, hashes, numbers, modes, and the error class,
    /// never input content, a key, or response text. Additive: an older
    /// build lands it in `Unknown`, and a payload this build can't parse
    /// (a future outcome, say) does the same rather than failing the read.
    ///
    /// Declared before `InstructionsDelivered` for the reason given there.
    DeciderConsulted(crate::decider::record::DeciderConsultation),
    /// One consultation of one decider-check criterion
    /// (DESIGN-koto-decider-checks.md, Decision 5), appended immediately
    /// before its gate's `gate_evaluated`. A reused verdict appends none.
    /// Additive: an older build lands it in `Unknown`, and a payload this
    /// build can't parse does the same rather than failing the read.
    DeciderChecked(crate::decider::check::DeciderCheck),
    /// One decider-check criterion handed to the agent: it got no verdict
    /// and no answer the agent recorded applies (DESIGN-decider-fallback.md,
    /// Decision 4). Appended after the evaluation's `decider_checked`
    /// events and before its gate's `gate_evaluated`. Additive: an older
    /// build lands it in `Unknown`, and a payload this build can't parse
    /// does the same rather than failing the read.
    DeciderFallback(crate::decider::check::DeciderFallback),
    /// The agent's answer to a criterion that fell back to it, appended by
    /// `koto decider answer`. Additive, and degrades like `decider_checked`.
    DeciderCheckAnswered(crate::decider::check::DeciderCheckAnswered),
    /// A failed decider-check criterion's rule, handed back in a printed
    /// `koto next` response, at `summary` or `full`
    /// (DESIGN-doc-rule-checks-m4.md, Decision 4). Appended after the
    /// print, one per `rules` entry; never holds the rule's text. Additive,
    /// and degrades like `decider_checked`.
    RuleDelivered(crate::decider::check::RuleDelivered),
    /// A dispute of one rule's finding at a gate, appended by
    /// `koto disputes record`. Nothing the advance loop routes on reads it.
    /// Additive: an older build lands it in `Unknown`, and a payload this
    /// build can't parse does the same rather than failing the read.
    FindingDisputed(FindingDispute),
    /// A document review round started, appended by `koto review record`.
    /// Nothing the advance loop routes on reads it. Additive, and degrades
    /// like `finding_disputed`; so do the next three.
    ReviewRoundStarted(ReviewRoundStarted),
    /// One seat's verdict on one rule and section, appended by
    /// `koto review record`, one per entry of its batch.
    ReviewVerdictRecorded(ReviewVerdictRecorded),
    /// What follows a review round, appended by `koto review record`.
    ReviewDecisionRecorded(ReviewDecisionRecorded),
    /// One document check's result, appended by `koto review record`, one
    /// per entry of its batch.
    DocCheckRecorded(DocCheckRecorded),
    /// One run of a document's rule checks, appended by
    /// `koto review record rule-checks` with every entry in one event.
    /// Additive, and degrades like `finding_disputed`; so do the next two.
    DocRuleChecksRecorded(DocRuleChecksRecorded),
    /// A document section written, appended by
    /// `koto review record section-written`.
    DocSectionRecorded(DocSectionRecorded),
    /// A fix applied to a document, appended by `koto review record fix`
    /// with every entry in one event.
    DocFixRecorded(DocFixRecorded),
    /// A code review round and its seats' verdicts, appended by
    /// `koto review record code-round` in one event. Additive, and degrades
    /// like `finding_disputed`.
    CodeReviewRoundRecorded(CodeReviewRoundRecorded),
    /// One `koto session anchor open` call against an anchor
    /// (DESIGN-session-retention.md, Decision 2): every call appends one,
    /// whether it created the anchor or continued it. Additive: an older
    /// build lands it in `Unknown`, and a payload this build can't parse
    /// does the same rather than failing the read.
    AnchorStarted(AnchorStarted),
    /// The dispatched-by link a newly created anchor owed couldn't be
    /// written; appended at most once, by the open that created it.
    /// Additive, and degrades like `anchor_started`.
    OriginUnrecorded(OriginUnrecorded),
    /// An anchor's dispatcher record changed after creation. Additive, and
    /// degrades like `anchor_started`.
    DispatcherCorrected(DispatcherCorrected),
    /// A `koto init` or `koto next` ran under this anchor (`KOTO_ANCHOR`),
    /// recorded at most once per tenth of the idle period. Additive, and
    /// degrades like `anchor_started`.
    AnchorActivity(AnchorActivity),
    /// A tick took a host pool slot (DESIGN-host-resource-pools.md). This
    /// and the four below are additive: an older build lands them in
    /// `Unknown`, and a payload this build can't parse does the same.
    PoolAcquired(PoolAcquired),
    /// A tick's session joined a host pool's queue.
    PoolQueued(PoolQueued),
    /// A slot a tick took was given back.
    PoolReleased(PoolReleased),
    /// A tick started a background action's runner.
    BackgroundStarted(BackgroundStarted),
    /// A tick read a background run's end.
    BackgroundFinished(BackgroundFinished),
    /// A whole-binding move (an older koto's `session rebind --whole`) moved the
    /// execution anchor. Written as `execution_anchor_rebound`, the plain
    /// rebind's type, with `whole` and `epoch` beside `from` and `to`.
    ExecutionAnchorReboundWhole(WholeRebound),
    /// A whole-binding move made its caller's anchor the only held-by link.
    /// This and the two below are additive: an older build lands them in
    /// `Unknown`, and a payload this build can't parse does the same.
    HeldByRebound(HeldByRebound),
    /// A whole-binding move dropped the stored publish location.
    PublishLocationDropped(PublishLocationDropped),
    /// A whole-binding move re-recorded the command environment.
    EnvironmentRerecorded(EnvironmentRerecorded),
    /// A tick carried a `--tick-env` or `--tick-path` override for the
    /// commands it starts. Additive: an older build lands it in `Unknown`.
    CommandEnvOverride(CommandEnvOverride),
    /// A write was let through under `--offline` or
    /// `--allow-store-mismatch`, without the bucket confirming it. Additive:
    /// an older build lands it in `Unknown`, and a payload this build can't
    /// parse does the same.
    StoreExceptionRecorded(StoreExceptionRecorded),
    /// A wait recorded for this session. Additive: an older build lands it
    /// in `Unknown`, and a payload this build can't parse does the same.
    WaitRecorded(WaitRecorded),
    /// A wait ended by koto or the engine. Additive, and degrades like
    /// `wait_recorded`.
    WaitEnded(WaitEnded),
    /// A parent registered a child it is about to create, or one a backfill
    /// found. Additive: an older build lands it in `Unknown`.
    ChildRegistered(ChildRegistered),
    /// A parent's backfill registered the children it already had.
    /// Additive, and degrades like `child_registered`.
    ChildListBegun(ChildListBegun),
    /// `koto session replace` made this session from an earlier one: the
    /// newest entry of the header's `absorbed` list, plus the earlier
    /// session's surroundings. Written once, at `through_seq + 1`.
    /// Additive: an older build lands it in `Unknown`, and a payload this
    /// build can't parse does the same.
    SessionAbsorbed(SessionAbsorbedEvent),
    /// The root log of a name replaced more than once names the name's
    /// current place. Only a shortcut: the fence `place` chain is the
    /// source of truth. Additive, and degrades like `session_absorbed`.
    NameForwarded(NameForwarded),
    /// A replace seal withdrawn because an import of the same source
    /// landed first. Additive, and degrades like `session_absorbed`.
    SealRevoked(SealRevoked),
    /// A `koto next` response printed a non-terminal state's directive.
    /// Appended after the response prints, on every such response.
    InstructionsDelivered {
        /// The phase whose directive the response carried.
        state: String,
        /// Whether the response also carried the phase's `details`. Only an
        /// event whose value is `true`, or absent (every event written before
        /// the field existed, when the event was appended only for a
        /// response with details), counts as a delivery of the details.
        ///
        /// Additive field: omitted when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details_included: Option<bool>,
    },
    /// Catch-all for event type strings not recognized by this koto version.
    ///
    /// Enables graceful degradation when reading logs produced by a newer
    /// koto version that introduced a new event type. The original type
    /// string and raw payload are preserved so operators can inspect them
    /// in the session's event log, under `koto session dir`.
    ///
    /// This variant is deserialization-only. Callers must not pass it to
    /// `append_event` — doing so would write a corrupted event to disk.
    /// The guard in `append_event` is a `debug_assert` rather than a hard
    /// panic because this is an internal invariant: `Unknown` is only ever
    /// constructed inside the `Event::deserialize` impl, so production builds
    /// can rely on the type system to uphold the constraint without the runtime
    /// check.
    Unknown {
        /// The unrecognized `type` string from the original event.
        type_name: String,
        /// The original `payload` object, preserved verbatim.
        raw_payload: serde_json::Value,
    },
}

/// Terminal outcome classification for a child workflow session, as
/// carried on [`EventPayload::ChildCompleted`].
///
/// Serialized as snake_case (`"success"`, `"failure"`, `"skipped"`)
/// to keep the JSONL wire format stable and match the string form
/// the batch scheduler's classifier emits. Typed (not stringly) so
/// every match on it is exhaustive — a missing arm is a compile
/// error, not a silent miscategorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOutcome {
    Success,
    Failure,
    Skipped,
}

/// Typed minimal result envelope auto-promoted from a child's terminal
/// evidence on its completion tick (DESIGN-request-store-converge.md
/// Decision 2).
///
/// `status` reuses the existing [`TerminalOutcome`] verbatim — it is
/// the same classification the completion path already projects for
/// [`EventPayload::ChildCompleted`], so a parent reads any child's
/// outcome uniformly with no new enum. `summary` is a single
/// human-readable end-of-work statement. `payload` is an optional
/// opaque `serde_json::Value` carrying structured detail (e.g. the
/// terminal evidence fields); it is omitted from the wire when `None`
/// via `skip_serializing_if`, matching koto's additive-field idiom.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowResult {
    /// Terminal outcome classification, serialized as snake_case
    /// (`"success"`, `"failure"`, `"skipped"`).
    pub status: TerminalOutcome,
    /// Human-readable end-of-work statement. Length-bounding is
    /// deferred to a later issue; Issue 1 stores the raw summary.
    pub summary: String,
    /// Optional structured detail. Omitted from the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl WorkflowResult {
    /// Build a result whose `payload` is a flat JSON object of string
    /// values -- the shape a terminal state's declared `result:` map
    /// resolves to, and the shape a reader routes on without knowing the
    /// template that produced it.
    pub fn with_string_payload<K, V>(
        status: TerminalOutcome,
        summary: impl Into<String>,
        fields: impl IntoIterator<Item = (K, V)>,
    ) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        let map: serde_json::Map<String, serde_json::Value> = fields
            .into_iter()
            .map(|(k, v)| (k.into(), serde_json::Value::String(v.into())))
            .collect();
        WorkflowResult {
            status,
            summary: summary.into(),
            payload: Some(serde_json::Value::Object(map)),
        }
    }
}

/// What one leg of a request asks for.
///
/// Carries the fields the dispatch protocol requires of a child session
/// that may be bound to this leg, supplied **per leg** rather than per
/// request — a five-reviewer panel gives five roles and five briefs in
/// one creation call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LegDeclaration {
    /// Role identifier an assigning coordinator matches against.
    pub role: String,
    /// Template the bound child is materialized from: one name, or a
    /// short list of names any of which the leg accepts.
    pub template: LegTemplates,
    /// The individual ask for this leg.
    pub inputs: serde_json::Value,
}

/// Most entries a leg's `template` list may carry.
///
/// A leg names the handful of templates that may answer it (`/execute`'s
/// two modes, say); a long list would be a leg that accepts anything,
/// which defeats the check.
pub const MAX_LEG_TEMPLATES: usize = 8;

/// The template, or templates, a leg names.
///
/// Untagged so the single-string form serializes exactly as it did
/// before lists existed: a request log written by an older koto
/// replays unchanged, and a single-template leg reads back byte-equal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum LegTemplates {
    One(String),
    Many(Vec<String>),
}

impl LegTemplates {
    /// Every entry, in declaration order.
    pub fn entries(&self) -> Vec<&str> {
        match self {
            LegTemplates::One(s) => vec![s.as_str()],
            LegTemplates::Many(list) => list.iter().map(String::as_str).collect(),
        }
    }

    /// Whether a session with this template identity may attach to the
    /// leg.
    ///
    /// **The matching rule.** An entry matches when it equals the
    /// identity's `source` — the file name of the template `koto init`
    /// compiled the session from, such as `scope.md` — exactly and
    /// case-sensitively. The compiled `name` and the `hash` are recorded
    /// on the bind event for audit and are never compared: a throwaway
    /// template can copy any `name:` it likes, and a hash would pin one
    /// revision of a template that legitimately changes between
    /// releases. A session with no source file (`--from-stdin`, or one
    /// created before koto recorded the file name) has no identity and
    /// matches nothing (DESIGN-request-lifecycle.md, root attach
    /// amendment).
    pub fn admits(&self, identity: Option<&TemplateIdentity>) -> bool {
        let Some(identity) = identity else {
            return false;
        };
        self.entries().iter().any(|entry| *entry == identity.source)
    }
}

impl From<&str> for LegTemplates {
    fn from(value: &str) -> Self {
        LegTemplates::One(value.to_string())
    }
}

/// Who performed a leg's bind, recorded on the bind event.
///
/// Absent on a coordinator's `bind` of a dispatched child, which is the
/// shape every pre-existing request log carries. `SelfAttached`
/// (wire `"self"`) is a root session binding itself through `koto
/// request attach`: such a leg has no dispatch epoch to fence against,
/// so the fenced verbs are refused on it outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LegAttach {
    #[serde(rename = "self")]
    SelfAttached,
}

/// The identity of the process that wrote a leg event, as koto read it
/// from its own environment in that process (wire field `observed`).
///
/// No flag or input sets it, which is what separates it from the
/// caller-claimed `issued_by`. Each value is either what koto read or
/// [`LegStamp::UNKNOWN`] when there was nothing readable: a stamp is
/// always written whole, so an absent stamp means the event predates it,
/// never that the identity was unreadable. `label` uses the decision
/// record's source vocabulary; koto writes `observed` for every value it
/// read itself.
///
/// This is attribution under a same-user model, not proof: a process
/// running as the same user can choose its own environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegStamp {
    /// The harness session id, or [`LegStamp::UNKNOWN`].
    pub harness_id: String,
    /// The anchor session of that harness session, or
    /// [`LegStamp::UNKNOWN`].
    pub anchor: String,
    pub label: crate::decisions::decider::Source,
}

impl LegStamp {
    /// The value written for an identity koto could not read.
    pub const UNKNOWN: &'static str = "unknown";

    /// A stamp of values koto read itself; `None` reads as
    /// [`LegStamp::UNKNOWN`].
    pub fn observed(harness_id: Option<&str>, anchor: Option<&str>) -> Self {
        Self {
            harness_id: harness_id.unwrap_or(Self::UNKNOWN).to_string(),
            anchor: anchor.unwrap_or(Self::UNKNOWN).to_string(),
            label: crate::decisions::decider::Source::Observed,
        }
    }
}

/// The template identity of a session that attached itself to a leg.
///
/// Which field [`LegTemplates::admits`] compares is stated there, once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TemplateIdentity {
    /// The compiled template's `name`, when it declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// SHA-256 of the compiled template, from the session's header.
    pub hash: String,
    /// File name of the source template the session was compiled from.
    pub source: String,
}

/// Which path recorded a leg's result.
///
/// Serialized as snake_case (`"promoted"`, `"explicit"`, `"refused"`).
/// `Promoted` means a bound child's terminal tick carried its own
/// [`WorkflowResult`] onto the leg with no extra action; `Explicit`
/// means the leg had no bound child and its creator recorded the result
/// directly; `Refused` means koto refused the session that was to answer
/// the leg and recorded the refusal itself, which only
/// `request_store::record_refusal` can write. The distinction is
/// recorded rather than derived so a later change to which paths may
/// resolve a leg cannot make existing events retroactively ambiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegResultSource {
    Promoted,
    Explicit,
    Refused,
}

/// How a request ended.
///
/// Serialized as snake_case. Distinguishing these is what lets a
/// coordinator close on partial results and have the log say so:
/// `AllResolved` means every leg produced an answer,
/// `ClosedWithAbandonedLegs` means the requester proceeded
/// short-handed, and `RequestAbandoned` means the whole request was
/// given up on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseDisposition {
    AllResolved,
    ClosedWithAbandonedLegs,
    RequestAbandoned,
}

/// Where a leg stands, derived at replay time.
///
/// This is a **projection type**: it is never serialized into an event
/// payload. Deriving it rather than storing it is what makes "the view
/// cannot disagree with the log" structural rather than a discipline.
///
/// It is orthogonal to [`TerminalOutcome`], which lives *inside* a
/// resolved leg's [`WorkflowResult`] — a leg that is `Resolved` with a
/// `Failure` outcome is normal, not contradictory. It is deliberately
/// not the batch scheduler's task outcome, whose pending, blocked, and
/// spawn-failed values have no leg analogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegDisposition {
    Open,
    Resolved,
    Abandoned,
}

/// Whether a request is still accepting leg activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Open,
    Closed,
}

/// Reference to the event that superseded a stale `BatchFinalized`.
///
/// Emitted as the `superseded_by` field on prior `BatchFinalized`
/// events once a retry / rewind / later finalization has invalidated
/// them. Carries both the `seq` (primary identifier) and the
/// timestamp so replay tools rendering non-sequential event streams
/// can correlate without an extra lookup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SupersededByRef {
    /// Monotonic sequence number of the superseding event.
    pub seq: u64,
    /// Event type string of the superseding event
    /// (e.g., `"evidence_submitted"`, `"batch_finalized"`).
    #[serde(rename = "type")]
    pub event_type: String,
    /// RFC 3339 UTC timestamp of the superseding event.
    pub timestamp: String,
}

/// Per-tick counts recorded on a [`EventPayload::SchedulerRan`] event.
///
/// Mirrors the non-trivial-tick summary captured in
/// `SchedulerOutcome::Scheduled`; emitted as the `tick_summary` body
/// of the event so the session's event log can surface per-tick audit
/// without re-running the scheduler.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchedulerTickSummary {
    /// Number of children whose state file was created during this
    /// tick.
    pub spawned_count: usize,
    /// Number of per-task spawn errors recorded during this tick.
    pub errored_count: usize,
    /// Number of children that moved to `Skipped` during this tick
    /// (fresh skip-marker spawns, not pre-existing skip markers).
    pub skipped_count: usize,
    /// True when at least one child's classification changed during
    /// this tick.
    pub reclassified: bool,
}

/// Snapshot of a child state file that `classify_task` needs to
/// determine the child's `TaskOutcome`. Built once per tick by the
/// scheduler and looked up by short task name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSnapshot {
    /// Current state name as derived from the event log.
    pub current_state: String,
    /// Whether the current state is terminal, per the child's own
    /// compiled template.
    pub terminal: bool,
    /// Whether the current state has `failure: true`.
    pub failure: bool,
    /// Whether the current state has `skipped_marker: true`.
    pub skipped_marker: bool,
    /// `spawn_entry` recorded on the child's `WorkflowInitialized`
    /// event, when present. Issue #12 does not yet consume this
    /// (no R8 runtime check); later issues use it for rename
    /// detection and respawn-entry comparison.
    #[allow(dead_code)]
    pub spawn_entry: Option<SpawnEntrySnapshot>,
}

impl EventPayload {
    /// Return the string name matching the serialized `type` field.
    pub fn type_name(&self) -> &'static str {
        match self {
            EventPayload::WorkflowInitialized { .. } => "workflow_initialized",
            EventPayload::Transitioned { .. } => "transitioned",
            EventPayload::EvidenceSubmitted { .. } => "evidence_submitted",
            EventPayload::DirectedTransition { .. } => "directed_transition",
            EventPayload::IntegrationInvoked { .. } => "integration_invoked",
            EventPayload::Rewound { .. } => "rewound",
            EventPayload::ContextAdded { .. } => "context_added",
            EventPayload::ContextRemoved { .. } => "context_removed",
            EventPayload::ContextCleared { .. } => "context_cleared",
            EventPayload::LogTailCut { .. } => "log_tail_cut",
            EventPayload::LogTailSeen { .. } => "log_tail_seen",
            EventPayload::ContextRead { .. } => "context_read",
            EventPayload::WorkflowCancelled { .. } => "workflow_cancelled",
            EventPayload::DefaultActionExecuted { .. } => "default_action_executed",
            EventPayload::DecisionRecorded { .. } => "decision_recorded",
            EventPayload::GateEvaluated { .. } => "gate_evaluated",
            EventPayload::GateOverrideRecorded { .. } => "gate_override_recorded",
            EventPayload::SchedulerRan { .. } => "scheduler_ran",
            EventPayload::BatchFinalized { .. } => "batch_finalized",
            EventPayload::ChildCompleted { .. } => "child_completed",
            EventPayload::IntentUpdated { .. } => "intent_updated",
            EventPayload::ExecutionAnchorAdopted { .. } => "execution_anchor_adopted",
            EventPayload::EnvironmentAdopted { .. } => "environment_adopted",
            EventPayload::ExecutionAnchorRebound { .. } => "execution_anchor_rebound",
            EventPayload::ExecutionDirChanged { .. } => "execution_dir_changed",
            EventPayload::EnvironmentRefreshed { .. } => "environment_refreshed",
            EventPayload::SessionImported { .. } => "session_imported",
            EventPayload::SessionSuperseded { .. } => "session_superseded",
            EventPayload::VariableCaptured { .. } => "variable_captured",
            EventPayload::VariablesRebound { .. } => "variables_rebound",
            EventPayload::RequestStoreResult { .. } => "request_store.result",
            EventPayload::RequestCreated { .. } => "request.created",
            EventPayload::RequestLegBound { .. } => "request.leg_bound",
            EventPayload::RequestLegProgress { .. } => "request.leg_progress",
            EventPayload::RequestLegResult { .. } => "request.leg_result",
            EventPayload::RequestLegAbandoned { .. } => "request.leg_abandoned",
            EventPayload::RequestClosed { .. } => "request.closed",
            EventPayload::DeciderConsulted(_) => "decider_consulted",
            EventPayload::DeciderChecked(_) => "decider_checked",
            EventPayload::DeciderFallback(_) => "decider_fallback",
            EventPayload::DeciderCheckAnswered(_) => "decider_check_answered",
            EventPayload::RuleDelivered(_) => "rule_delivered",
            EventPayload::FindingDisputed(_) => FINDING_DISPUTED,
            EventPayload::ReviewRoundStarted(_) => REVIEW_ROUND_STARTED,
            EventPayload::ReviewVerdictRecorded(_) => REVIEW_VERDICT_RECORDED,
            EventPayload::ReviewDecisionRecorded(_) => REVIEW_DECISION_RECORDED,
            EventPayload::DocCheckRecorded(_) => DOC_CHECK_RECORDED,
            EventPayload::DocRuleChecksRecorded(_) => DOC_RULE_CHECKS_RECORDED,
            EventPayload::DocSectionRecorded(_) => DOC_SECTION_RECORDED,
            EventPayload::DocFixRecorded(_) => DOC_FIX_RECORDED,
            EventPayload::CodeReviewRoundRecorded(_) => CODE_REVIEW_ROUND_RECORDED,
            EventPayload::AnchorStarted(_) => ANCHOR_STARTED,
            EventPayload::OriginUnrecorded(_) => ORIGIN_UNRECORDED,
            EventPayload::DispatcherCorrected(_) => DISPATCHER_CORRECTED,
            EventPayload::AnchorActivity(_) => ANCHOR_ACTIVITY,
            EventPayload::PoolAcquired(_) => POOL_ACQUIRED,
            EventPayload::PoolQueued(_) => POOL_QUEUED,
            EventPayload::PoolReleased(_) => POOL_RELEASED,
            EventPayload::BackgroundStarted(_) => BACKGROUND_STARTED,
            EventPayload::BackgroundFinished(_) => BACKGROUND_FINISHED,
            EventPayload::ExecutionAnchorReboundWhole(_) => "execution_anchor_rebound",
            EventPayload::HeldByRebound(_) => HELD_BY_REBOUND,
            EventPayload::PublishLocationDropped(_) => PUBLISH_LOCATION_DROPPED,
            EventPayload::EnvironmentRerecorded(_) => ENVIRONMENT_RERECORDED,
            EventPayload::CommandEnvOverride(_) => COMMAND_ENV_OVERRIDE,
            EventPayload::StoreExceptionRecorded(_) => STORE_EXCEPTION_RECORDED,
            EventPayload::WaitRecorded(_) => WAIT_RECORDED,
            EventPayload::WaitEnded(_) => WAIT_ENDED,
            EventPayload::ChildRegistered(_) => CHILD_REGISTERED,
            EventPayload::ChildListBegun(_) => CHILD_LIST_BEGUN,
            EventPayload::SessionAbsorbed(_) => SESSION_ABSORBED,
            EventPayload::NameForwarded(_) => NAME_FORWARDED,
            EventPayload::SealRevoked(_) => SEAL_REVOKED,
            EventPayload::InstructionsDelivered { .. } => "instructions_delivered",
            EventPayload::Unknown { .. } => "unknown",
        }
    }
}

/// Return the intent string from the last `IntentUpdated` event in `events`,
/// or `None` if no such event exists.
pub fn derive_intent(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| {
        if let EventPayload::IntentUpdated { intent } = &e.payload {
            Some(intent.clone())
        } else {
            None
        }
    })
}

/// The machine that produced a session, read from its own events: the
/// `machine_name` of its latest `session_imported` event when it has one,
/// since an imported copy belongs to the machine that imported it, else the
/// `machine` of its `workflow_initialized` event. `None` when the deciding
/// event records none (a session created, or an import made, before the
/// field existed) or records a name that breaks the machine name rule,
/// which every surface shows as an unknown machine.
pub fn producing_machine(events: &[Event]) -> Option<String> {
    let recorded = match events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::SessionImported { machine_name, .. } => Some(machine_name.clone()),
        _ => None,
    }) {
        Some(imported) => imported,
        None => events.iter().find_map(|e| match &e.payload {
            EventPayload::WorkflowInitialized { machine, .. } => Some(machine.clone()),
            _ => None,
        })?,
    }?;
    crate::session::version::validate_machine_name(&recorded)
        .is_ok()
        .then_some(recorded)
}

/// The session's intent as every surface shows it: the last `IntentUpdated`
/// event, falling back to the header's `intent` field. `koto init --intent`
/// and `koto session update --intent` record intent only as events and leave
/// the header field empty, so a reader of the header alone never sees it.
/// The dashboard, the session view and the `/workflows` label all read intent
/// through this one rule so they cannot drift apart.
pub fn effective_intent(header: &StateFileHeader, events: &[Event]) -> Option<String> {
    derive_intent(events).or_else(|| header.intent.clone())
}

/// A single event appended to the JSONL state log.
///
/// The `type` field serializes as a string matching the payload variant
/// name (e.g., "workflow_initialized", "transitioned", "rewound").
/// The `payload` field contains variant-specific data.
///
/// Custom Serialize/Deserialize: on serialization, `event_type` is set
/// from the payload variant name. On deserialization, the `type` field
/// drives which `EventPayload` variant to decode.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Monotonic sequence number starting at 1.
    pub seq: u64,

    /// RFC 3339 UTC timestamp of when this event was recorded.
    pub timestamp: String,

    /// Event type string (e.g., "workflow_initialized", "transitioned").
    pub event_type: String,

    /// Type-specific payload.
    pub payload: EventPayload,

    /// Optional SHA-256 hex digest of canonical-JSON-serialized
    /// `(state_name, payload)`, set when the event was written via
    /// [`crate::engine::persistence::append_event_idempotent`]. Lets
    /// retry-prone callers (wake-delivery, evidence submission)
    /// short-circuit identical retries by comparing against this hash
    /// on subsequent calls. Absent on events written via the legacy
    /// [`crate::engine::persistence::append_event`] path or before
    /// Issue 12 landed.
    ///
    /// Additive serde-optional field: omitted from serialization when
    /// `None` so pre-Issue-12 state files round-trip unchanged.
    pub idempotency_hash: Option<String>,
}

impl Serialize for Event {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let extra = self.idempotency_hash.as_ref().map_or(0, |_| 1);
        let mut map = serializer.serialize_map(Some(4 + extra))?;
        map.serialize_entry("seq", &self.seq)?;
        map.serialize_entry("timestamp", &self.timestamp)?;
        // Use the stored event_type string rather than payload.type_name() so that
        // Unknown events round-trip their original type string (e.g. "pause_requested")
        // instead of the static "unknown" label when serialized by koto query --events.
        map.serialize_entry("type", &self.event_type)?;
        map.serialize_entry("payload", &self.payload)?;
        if let Some(h) = &self.idempotency_hash {
            map.serialize_entry("idempotency_hash", h)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: serde_json::Value = Deserialize::deserialize(deserializer)?;
        let obj = raw
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("event must be a JSON object"))?;

        let seq = obj
            .get("seq")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| serde::de::Error::custom("missing or invalid seq field"))?;

        let timestamp = obj
            .get("timestamp")
            .and_then(|v| v.as_str())
            .ok_or_else(|| serde::de::Error::custom("missing timestamp field"))?
            .to_string();

        let event_type = obj
            .get("type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| serde::de::Error::custom("missing type field"))?
            .to_string();

        let payload_val = obj
            .get("payload")
            .ok_or_else(|| serde::de::Error::custom("missing payload field"))?;

        let payload: EventPayload = match event_type.as_str() {
            "workflow_initialized" => {
                let p: WorkflowInitializedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::WorkflowInitialized {
                    template_path: p.template_path,
                    variables: p.variables,
                    spawn_entry: p.spawn_entry,
                    machine: p.machine,
                }
            }
            "transitioned" => {
                let p: TransitionedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::Transitioned {
                    from: p.from,
                    to: p.to,
                    condition_type: p.condition_type,
                    skip_if_matched: p.skip_if_matched,
                    context_assignments: p.context_assignments,
                    vars_matched: p.vars_matched,
                }
            }
            "evidence_submitted" => {
                let p: EvidenceSubmittedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::EvidenceSubmitted {
                    state: p.state,
                    fields: p.fields,
                    submitter_cwd: p.submitter_cwd,
                    // Lenient: a non-string `source` reads as absent rather
                    // than failing the whole log.
                    source: p
                        .source
                        .as_ref()
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    // Lenient like `source`: a map that doesn't read as
                    // strings is absent rather than failing the log.
                    exported_fields: p
                        .exported_fields
                        .and_then(|v| serde_json::from_value(v).ok()),
                }
            }
            "directed_transition" => {
                let p: DirectedTransitionPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::DirectedTransition {
                    from: p.from,
                    to: p.to,
                    rationale: p.rationale,
                    decision: p.decision,
                }
            }
            "integration_invoked" => {
                let p: IntegrationInvokedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::IntegrationInvoked {
                    state: p.state,
                    integration: p.integration,
                    output: p.output,
                }
            }
            "rewound" => {
                let p: RewoundPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::Rewound {
                    from: p.from,
                    to: p.to,
                    rationale: p.rationale,
                    opens_epoch: p.opens_epoch,
                }
            }
            "context_added" => {
                let p: ContextAddedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ContextAdded {
                    key: p.key,
                    hash: p.hash,
                    size: p.size,
                    writer: lenient_string(p.writer),
                }
            }
            "context_removed" => {
                let p: ContextRemovedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ContextRemoved {
                    key: p.key,
                    writer: lenient_string(p.writer),
                }
            }
            "log_tail_cut" => {
                let p: LogTailCutPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::LogTailCut {
                    bytes: p.bytes,
                    after_seq: p.after_seq,
                }
            }
            "log_tail_seen" => {
                let p: LogTailSeenPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::LogTailSeen { cut_seq: p.cut_seq }
            }
            "context_cleared" => {
                let p: ContextClearedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ContextCleared {
                    state: p.state,
                    keys: p.keys,
                    entry_seq: p.entry_seq,
                }
            }
            "context_read" => {
                let p: ContextReadPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ContextRead {
                    key: p.key,
                    reader: p.reader,
                    state: p.state,
                    present: p.present,
                    hash: p.hash,
                    access: p.access,
                    gate: p.gate,
                    session: lenient_string(p.session),
                }
            }
            "workflow_cancelled" => {
                let p: WorkflowCancelledPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::WorkflowCancelled {
                    state: p.state,
                    reason: p.reason,
                    replaced_by: p.replaced_by,
                    replaced_by_session_id: p.replaced_by_session_id,
                }
            }
            "default_action_executed" => {
                let p: DefaultActionExecutedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::DefaultActionExecuted {
                    state: p.state,
                    command: p.command,
                    exit_code: p.exit_code,
                    stdout: p.stdout,
                    stderr: p.stderr,
                    truncated: p.truncated,
                    check: CheckEventFields::from_payload(payload_val),
                }
            }
            "decision_recorded" => {
                let p: DecisionRecordedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::DecisionRecorded {
                    state: p.state,
                    decision: p.decision,
                }
            }
            "gate_evaluated" => {
                let p: GateEvaluatedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::GateEvaluated {
                    state: p.state,
                    gate: p.gate,
                    output: p.output,
                    outcome: p.outcome,
                    timestamp: p.timestamp,
                    check: CheckEventFields::from_payload(payload_val),
                    streams: LoggedStreams::from_payload(payload_val),
                    poll: payload_val
                        .get("poll")
                        .filter(|v| !v.is_null())
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                }
            }
            "gate_override_recorded" => {
                let p: GateOverrideRecordedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::GateOverrideRecorded {
                    state: p.state,
                    gate: p.gate,
                    rationale: p.rationale,
                    override_applied: p.override_applied,
                    actual_output: p.actual_output,
                    timestamp: p.timestamp,
                    decision: p.decision,
                }
            }
            "scheduler_ran" => {
                let p: SchedulerRanPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::SchedulerRan {
                    state: p.state,
                    tick_summary: p.tick_summary,
                    timestamp: p.timestamp,
                }
            }
            "batch_finalized" => {
                let p: BatchFinalizedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::BatchFinalized {
                    state: p.state,
                    view: p.view,
                    timestamp: p.timestamp,
                    superseded_by: p.superseded_by,
                }
            }
            "child_completed" => {
                let p: ChildCompletedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ChildCompleted {
                    child_name: p.child_name,
                    task_name: p.task_name,
                    outcome: p.outcome,
                    final_state: p.final_state,
                    result: p.result,
                    failure_reason: p.failure_reason,
                    session_id: p.session_id,
                }
            }
            "intent_updated" => {
                let p: IntentUpdatedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::IntentUpdated { intent: p.intent }
            }
            "execution_anchor_adopted" => {
                let p: ExecutionAnchorAdoptedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ExecutionAnchorAdopted { anchor: p.anchor }
            }
            "environment_adopted" => {
                let p: EnvironmentAdoptedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::EnvironmentAdopted {
                    environment: p.environment,
                    dropped: p.dropped,
                }
            }
            "execution_anchor_rebound" => {
                // A whole-binding move's line carries `whole` or `epoch`;
                // a plain rebind's carries neither and keeps its variant.
                let whole = payload_val
                    .as_object()
                    .is_some_and(|o| o.contains_key("whole") || o.contains_key("epoch"));
                match whole
                    .then(|| serde_json::from_value::<WholeRebound>(payload_val.clone()).ok())
                    .flatten()
                {
                    Some(w) => EventPayload::ExecutionAnchorReboundWhole(w),
                    None => {
                        let p: ExecutionAnchorReboundPayload =
                            serde_json::from_value(payload_val.clone())
                                .map_err(serde::de::Error::custom)?;
                        EventPayload::ExecutionAnchorRebound {
                            from: p.from,
                            to: p.to,
                        }
                    }
                }
            }
            "execution_dir_changed" => {
                let p: ExecutionAnchorReboundPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::ExecutionDirChanged {
                    from: p.from,
                    to: p.to,
                }
            }
            "environment_refreshed" => {
                let p: EnvironmentRefreshedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::EnvironmentRefreshed {
                    changed: p.changed,
                    dropped: p.dropped,
                }
            }
            "session_imported" => {
                let p: SessionImportedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::SessionImported {
                    from_workspace: p.from_workspace,
                    from_session: p.from_session,
                    from_session_id: p.from_session_id,
                    machine_id: p.machine_id,
                    machine_name: p.machine_name,
                }
            }
            "session_superseded" => {
                let p: SessionSupersededPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::SessionSuperseded {
                    by: p.by,
                    by_session_id: p.by_session_id,
                    actor: p.actor,
                    at: p.at,
                    replaced: p.replaced,
                    place: p.place,
                    root: p.root,
                    attempt: p.attempt,
                    package: p.package,
                }
            }
            "variable_captured" => {
                let p: VariableCapturedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::VariableCaptured {
                    key: p.key,
                    value: p.value,
                }
            }
            "variables_rebound" => {
                let p: VariablesReboundPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::VariablesRebound {
                    variables: p.variables,
                    previous: p.previous,
                }
            }
            "request_store.result" => {
                let p: RequestStoreResultPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestStoreResult {
                    result: p.result,
                    failure_reason: p.failure_reason,
                }
            }
            "request.created" => {
                let p: RequestCreatedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestCreated {
                    request_id: p.request_id,
                    requested_by: p.requested_by,
                    coordinator_of_record: p.coordinator_of_record,
                    legs: p.legs,
                    inputs: p.inputs,
                }
            }
            "request.leg_bound" => {
                let p: RequestLegBoundPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestLegBound {
                    request_id: p.request_id,
                    leg_name: p.leg_name,
                    child_session_id: p.child_session_id,
                    dispatch_epoch: p.dispatch_epoch,
                    issued_by: p.issued_by,
                    attach: p.attach,
                    template: p.template,
                    observed: p.observed,
                }
            }
            "request.leg_progress" => {
                let p: RequestLegProgressPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestLegProgress {
                    request_id: p.request_id,
                    leg_name: p.leg_name,
                    content: p.content,
                    issued_by: p.issued_by,
                }
            }
            "request.leg_result" => {
                let p: RequestLegResultPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestLegResult {
                    request_id: p.request_id,
                    leg_name: p.leg_name,
                    result: p.result,
                    source: p.source,
                    issued_by: p.issued_by,
                    final_state: p.final_state,
                    observed: p.observed,
                }
            }
            "request.leg_abandoned" => {
                let p: RequestLegAbandonedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestLegAbandoned {
                    request_id: p.request_id,
                    leg_name: p.leg_name,
                    rationale: p.rationale,
                    issued_by: p.issued_by,
                }
            }
            "request.closed" => {
                let p: RequestClosedPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::RequestClosed {
                    request_id: p.request_id,
                    disposition: p.disposition,
                    issued_by: p.issued_by,
                }
            }
            "decider_checked" => {
                // As for decider_consulted: a payload this build can't read
                // degrades to `Unknown`.
                match serde_json::from_value::<crate::decider::check::DeciderCheck>(
                    payload_val.clone(),
                ) {
                    Ok(c) => EventPayload::DeciderChecked(c),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            "decider_fallback" => {
                match serde_json::from_value::<crate::decider::check::DeciderFallback>(
                    payload_val.clone(),
                ) {
                    Ok(f) => EventPayload::DeciderFallback(f),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            "decider_check_answered" => {
                match serde_json::from_value::<crate::decider::check::DeciderCheckAnswered>(
                    payload_val.clone(),
                ) {
                    Ok(a) => EventPayload::DeciderCheckAnswered(a),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            "rule_delivered" => {
                match serde_json::from_value::<crate::decider::check::RuleDelivered>(
                    payload_val.clone(),
                ) {
                    Ok(r) => EventPayload::RuleDelivered(r),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            "decider_consulted" => {
                // A payload this build can't read degrades to `Unknown`
                // instead of making the log unreadable.
                match serde_json::from_value::<crate::decider::record::DeciderConsultation>(
                    payload_val.clone(),
                ) {
                    Ok(c) => EventPayload::DeciderConsulted(c),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            SESSION_ABSORBED => {
                match serde_json::from_value::<SessionAbsorbedEvent>(payload_val.clone()) {
                    Ok(p) => EventPayload::SessionAbsorbed(p),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            NAME_FORWARDED => match serde_json::from_value::<NameForwarded>(payload_val.clone()) {
                Ok(p) => EventPayload::NameForwarded(p),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            SEAL_REVOKED => match serde_json::from_value::<SealRevoked>(payload_val.clone()) {
                Ok(p) => EventPayload::SealRevoked(p),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            FINDING_DISPUTED => {
                match serde_json::from_value::<FindingDispute>(payload_val.clone()) {
                    Ok(d) => EventPayload::FindingDisputed(d),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            REVIEW_ROUND_STARTED => {
                match serde_json::from_value::<ReviewRoundStarted>(payload_val.clone()) {
                    Ok(r) => EventPayload::ReviewRoundStarted(r),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            REVIEW_VERDICT_RECORDED => {
                match serde_json::from_value::<ReviewVerdictRecorded>(payload_val.clone()) {
                    Ok(v) => EventPayload::ReviewVerdictRecorded(v),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            REVIEW_DECISION_RECORDED => {
                match serde_json::from_value::<ReviewDecisionRecorded>(payload_val.clone()) {
                    Ok(d) => EventPayload::ReviewDecisionRecorded(d),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            DOC_CHECK_RECORDED => {
                match serde_json::from_value::<DocCheckRecorded>(payload_val.clone()) {
                    Ok(c) => EventPayload::DocCheckRecorded(c),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            DOC_RULE_CHECKS_RECORDED => {
                match serde_json::from_value::<DocRuleChecksRecorded>(payload_val.clone()) {
                    Ok(c) => EventPayload::DocRuleChecksRecorded(c),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            DOC_SECTION_RECORDED => {
                match serde_json::from_value::<DocSectionRecorded>(payload_val.clone()) {
                    Ok(s) => EventPayload::DocSectionRecorded(s),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            DOC_FIX_RECORDED => {
                match serde_json::from_value::<DocFixRecorded>(payload_val.clone()) {
                    Ok(f) => EventPayload::DocFixRecorded(f),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            CODE_REVIEW_ROUND_RECORDED => {
                match serde_json::from_value::<CodeReviewRoundRecorded>(payload_val.clone()) {
                    Ok(c) => EventPayload::CodeReviewRoundRecorded(c),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            ANCHOR_STARTED => match serde_json::from_value::<AnchorStarted>(payload_val.clone()) {
                Ok(a) => EventPayload::AnchorStarted(a),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            ORIGIN_UNRECORDED => {
                match serde_json::from_value::<OriginUnrecorded>(payload_val.clone()) {
                    Ok(o) => EventPayload::OriginUnrecorded(o),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            DISPATCHER_CORRECTED => {
                match serde_json::from_value::<DispatcherCorrected>(payload_val.clone()) {
                    Ok(d) => EventPayload::DispatcherCorrected(d),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            STORE_EXCEPTION_RECORDED => {
                match serde_json::from_value::<StoreExceptionRecorded>(payload_val.clone()) {
                    Ok(x) => EventPayload::StoreExceptionRecorded(x),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            ANCHOR_ACTIVITY => {
                match serde_json::from_value::<AnchorActivity>(payload_val.clone()) {
                    Ok(a) => EventPayload::AnchorActivity(a),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            POOL_ACQUIRED => match serde_json::from_value::<PoolAcquired>(payload_val.clone()) {
                Ok(p) => EventPayload::PoolAcquired(p),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            POOL_QUEUED => match serde_json::from_value::<PoolQueued>(payload_val.clone()) {
                Ok(p) => EventPayload::PoolQueued(p),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            POOL_RELEASED => match serde_json::from_value::<PoolReleased>(payload_val.clone()) {
                Ok(p) => EventPayload::PoolReleased(p),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            BACKGROUND_STARTED => {
                match serde_json::from_value::<BackgroundStarted>(payload_val.clone()) {
                    Ok(b) => EventPayload::BackgroundStarted(b),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            BACKGROUND_FINISHED => {
                match serde_json::from_value::<BackgroundFinished>(payload_val.clone()) {
                    Ok(b) => EventPayload::BackgroundFinished(b),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            HELD_BY_REBOUND => match serde_json::from_value::<HeldByRebound>(payload_val.clone()) {
                Ok(h) => EventPayload::HeldByRebound(h),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            PUBLISH_LOCATION_DROPPED => {
                match serde_json::from_value::<PublishLocationDropped>(payload_val.clone()) {
                    Ok(p) => EventPayload::PublishLocationDropped(p),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            ENVIRONMENT_RERECORDED => {
                match serde_json::from_value::<EnvironmentRerecorded>(payload_val.clone()) {
                    Ok(e) => EventPayload::EnvironmentRerecorded(e),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            COMMAND_ENV_OVERRIDE => {
                match serde_json::from_value::<CommandEnvOverride>(payload_val.clone()) {
                    Ok(o) => EventPayload::CommandEnvOverride(o),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            WAIT_RECORDED => match serde_json::from_value::<WaitRecorded>(payload_val.clone()) {
                Ok(w) => EventPayload::WaitRecorded(w),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            WAIT_ENDED => match serde_json::from_value::<WaitEnded>(payload_val.clone()) {
                Ok(w) => EventPayload::WaitEnded(w),
                Err(_) => EventPayload::Unknown {
                    type_name: event_type.clone(),
                    raw_payload: payload_val.clone(),
                },
            },
            CHILD_REGISTERED => {
                match serde_json::from_value::<ChildRegistered>(payload_val.clone()) {
                    Ok(r) => EventPayload::ChildRegistered(r),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            CHILD_LIST_BEGUN => {
                match serde_json::from_value::<ChildListBegun>(payload_val.clone()) {
                    Ok(b) => EventPayload::ChildListBegun(b),
                    Err(_) => EventPayload::Unknown {
                        type_name: event_type.clone(),
                        raw_payload: payload_val.clone(),
                    },
                }
            }
            "instructions_delivered" => {
                let p: InstructionsDeliveredPayload = serde_json::from_value(payload_val.clone())
                    .map_err(serde::de::Error::custom)?;
                EventPayload::InstructionsDelivered {
                    state: p.state,
                    details_included: p.details_included,
                }
            }
            other => EventPayload::Unknown {
                type_name: other.to_string(),
                raw_payload: payload_val.clone(),
            },
        };

        // Optional Issue 12 idempotency-hash field. Absent on
        // pre-Issue-12 events; present when written via
        // `append_event_idempotent`.
        let idempotency_hash = obj
            .get("idempotency_hash")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Ok(Event {
            seq,
            timestamp,
            event_type,
            payload,
            idempotency_hash,
        })
    }
}

// Helper structs for typed deserialization of payload variants.
#[derive(Deserialize)]
struct WorkflowInitializedPayload {
    template_path: String,
    #[serde(default)]
    variables: HashMap<String, String>,
    #[serde(default)]
    spawn_entry: Option<SpawnEntrySnapshot>,
    #[serde(default)]
    machine: Option<String>,
}

#[derive(Deserialize)]
struct TransitionedPayload {
    from: Option<String>,
    to: String,
    condition_type: String,
    #[serde(default)]
    skip_if_matched: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default)]
    context_assignments: Option<BTreeMap<String, String>>,
    #[serde(default)]
    vars_matched: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct EvidenceSubmittedPayload {
    state: String,
    fields: HashMap<String, serde_json::Value>,
    #[serde(default)]
    submitter_cwd: Option<PathBuf>,
    #[serde(default)]
    source: Option<serde_json::Value>,
    #[serde(default)]
    exported_fields: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct DirectedTransitionPayload {
    from: String,
    to: String,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    decision: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct IntegrationInvokedPayload {
    state: String,
    integration: String,
    output: serde_json::Value,
}

#[derive(Deserialize)]
struct RewoundPayload {
    from: String,
    to: String,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    opens_epoch: Option<bool>,
}

#[derive(Deserialize)]
struct ContextAddedPayload {
    key: String,
    hash: String,
    size: u64,
    #[serde(default)]
    writer: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ContextRemovedPayload {
    key: String,
    #[serde(default)]
    writer: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct LogTailCutPayload {
    bytes: u64,
    after_seq: u64,
}

#[derive(Deserialize)]
struct LogTailSeenPayload {
    cut_seq: u64,
}

#[derive(Deserialize)]
struct ContextClearedPayload {
    state: String,
    keys: Vec<String>,
    entry_seq: u64,
}

#[derive(Deserialize)]
struct ContextReadPayload {
    key: String,
    reader: String,
    state: String,
    present: bool,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    access: Option<String>,
    #[serde(default)]
    gate: Option<String>,
    /// Read leniently: a value that isn't a string reads as absent rather
    /// than failing the whole log.
    #[serde(default)]
    session: Option<serde_json::Value>,
}

/// A string field read leniently: anything but a string reads as absent
/// rather than failing the whole log.
fn lenient_string(v: Option<serde_json::Value>) -> Option<String> {
    v.as_ref().and_then(|v| v.as_str()).map(str::to_string)
}

#[derive(Deserialize)]
struct InstructionsDeliveredPayload {
    state: String,
    #[serde(default)]
    details_included: Option<bool>,
}

#[derive(Deserialize)]
struct WorkflowCancelledPayload {
    state: String,
    reason: String,
    #[serde(default)]
    replaced_by: Option<String>,
    #[serde(default)]
    replaced_by_session_id: Option<String>,
}

#[derive(Deserialize)]
struct DefaultActionExecutedPayload {
    state: String,
    command: String,
    exit_code: i32,
    stdout: String,
    stderr: String,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct DecisionRecordedPayload {
    state: String,
    decision: serde_json::Value,
}

#[derive(Deserialize)]
struct GateEvaluatedPayload {
    state: String,
    gate: String,
    output: serde_json::Value,
    outcome: String,
    timestamp: String,
}

#[derive(Deserialize)]
struct GateOverrideRecordedPayload {
    state: String,
    gate: String,
    rationale: String,
    override_applied: serde_json::Value,
    actual_output: serde_json::Value,
    timestamp: String,
    #[serde(default)]
    decision: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct SchedulerRanPayload {
    state: String,
    tick_summary: SchedulerTickSummary,
    timestamp: String,
}

#[derive(Deserialize)]
struct BatchFinalizedPayload {
    state: String,
    view: serde_json::Value,
    timestamp: String,
    #[serde(default)]
    superseded_by: Option<SupersededByRef>,
}

#[derive(Deserialize)]
struct ChildCompletedPayload {
    child_name: String,
    task_name: String,
    outcome: TerminalOutcome,
    final_state: String,
    #[serde(default)]
    result: Option<WorkflowResult>,
    #[serde(default)]
    failure_reason: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct IntentUpdatedPayload {
    intent: String,
}

#[derive(Deserialize)]
struct ExecutionAnchorAdoptedPayload {
    anchor: PathBuf,
}

#[derive(Deserialize)]
struct EnvironmentAdoptedPayload {
    environment: CommandEnvironment,
    #[serde(default)]
    dropped: Vec<String>,
}

#[derive(Deserialize)]
struct EnvironmentRefreshedPayload {
    #[serde(default)]
    changed: Vec<String>,
    #[serde(default)]
    dropped: Vec<String>,
}

#[derive(Deserialize)]
struct ExecutionAnchorReboundPayload {
    #[serde(default)]
    from: Option<PathBuf>,
    to: PathBuf,
}

#[derive(Deserialize)]
struct SessionImportedPayload {
    from_workspace: String,
    from_session: String,
    from_session_id: String,
    machine_id: String,
    #[serde(default)]
    machine_name: Option<String>,
}

#[derive(Deserialize)]
struct SessionSupersededPayload {
    by: String,
    by_session_id: String,
    #[serde(default)]
    actor: SupersedeActor,
    at: String,
    #[serde(default)]
    replaced: bool,
    #[serde(default)]
    place: Option<SessionPlace>,
    #[serde(default)]
    root: Option<SessionPlace>,
    #[serde(default)]
    attempt: Option<String>,
    #[serde(default)]
    package: Option<String>,
}

#[derive(Deserialize)]
struct VariableCapturedPayload {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct VariablesReboundPayload {
    variables: BTreeMap<String, String>,
    #[serde(default)]
    previous: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RequestStoreResultPayload {
    result: WorkflowResult,
    #[serde(default)]
    failure_reason: Option<String>,
}

#[derive(Deserialize)]
struct RequestCreatedPayload {
    request_id: String,
    requested_by: String,
    coordinator_of_record: String,
    legs: BTreeMap<String, LegDeclaration>,
    #[serde(default)]
    inputs: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RequestLegBoundPayload {
    request_id: String,
    leg_name: String,
    child_session_id: String,
    #[serde(default)]
    dispatch_epoch: Option<u32>,
    #[serde(default)]
    issued_by: Option<String>,
    #[serde(default)]
    attach: Option<LegAttach>,
    #[serde(default)]
    template: Option<TemplateIdentity>,
    #[serde(default)]
    observed: Option<LegStamp>,
}

#[derive(Deserialize)]
struct RequestLegProgressPayload {
    request_id: String,
    leg_name: String,
    content: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    issued_by: Option<String>,
}

#[derive(Deserialize)]
struct RequestLegResultPayload {
    request_id: String,
    leg_name: String,
    result: WorkflowResult,
    source: LegResultSource,
    #[serde(default)]
    issued_by: Option<String>,
    #[serde(default)]
    final_state: Option<String>,
    #[serde(default)]
    observed: Option<LegStamp>,
}

#[derive(Deserialize)]
struct RequestLegAbandonedPayload {
    request_id: String,
    leg_name: String,
    rationale: String,
    #[serde(default)]
    issued_by: Option<String>,
}

#[derive(Deserialize)]
struct RequestClosedPayload {
    request_id: String,
    disposition: CloseDisposition,
    #[serde(default)]
    issued_by: Option<String>,
}

/// Metadata about a workflow, derived from the state file header.
///
/// Used by `koto workflows` to return structured information about
/// each active workflow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowMetadata {
    /// Workflow name.
    pub name: String,

    /// RFC 3339 UTC timestamp of workflow creation.
    pub created_at: String,

    /// SHA-256 hex of the compiled template JSON.
    pub template_hash: String,

    /// Name of the parent workflow, if this workflow was created as a child.
    ///
    /// Always serialized (as `null` when absent) so that `koto workflows`
    /// JSON output has a consistent shape.
    #[serde(default)]
    pub parent_workflow: Option<String>,
}

/// Derived current state of a workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineState {
    /// The name of the current state, derived from log replay.
    pub current_state: String,

    /// Path to the compiled template (from the header / init event).
    pub template_path: String,

    /// SHA-256 hash of the compiled template (from the header).
    pub template_hash: String,
}

/// Return the current UTC time as an ISO 8601 string.
///
/// Implemented without an external time crate to keep the binary self-contained.
pub fn now_iso8601() -> String {
    iso8601_at(std::time::SystemTime::now())
}

/// Format `t` as `YYYY-MM-DDTHH:MM:SS.mmmZ`, the form [`now_iso8601`] writes.
pub fn iso8601_at(t: std::time::SystemTime) -> String {
    use std::time::UNIX_EPOCH;

    let duration = t.duration_since(UNIX_EPOCH).unwrap_or_default();

    let secs = duration.as_secs();
    let millis = duration.subsec_millis();

    // Format as YYYY-MM-DDTHH:MM:SS.mmmZ using integer arithmetic.
    let sec = secs % 60;
    let min = (secs / 60) % 60;
    let hour = (secs / 3600) % 24;
    let days = secs / 86400; // days since 1970-01-01

    // Compute year/month/day from days-since-epoch.
    let (year, month, day) = days_to_ymd(days);

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year, month, day, hour, min, sec, millis
    )
}

/// Generate a UUID v4 using `/dev/urandom` with no external crate dependencies.
pub fn generate_session_id() -> String {
    use std::io::Read;

    let mut buf = [0u8; 16];
    crate::fs_read::open_plain("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .unwrap_or_default();

    // Set version 4 bits.
    buf[6] = (buf[6] & 0x0F) | 0x40;
    // Set variant bits (RFC 4122).
    buf[8] = (buf[8] & 0x3F) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        buf[0], buf[1], buf[2], buf[3],
        buf[4], buf[5],
        buf[6], buf[7],
        buf[8], buf[9],
        buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]
    )
}

fn days_to_ymd(mut days: u64) -> (u64, u64, u64) {
    // Gregorian calendar computation.
    let mut year = 1970u64;
    loop {
        let days_in_year = if is_leap(year) { 366 } else { 365 };
        if days < days_in_year {
            break;
        }
        days -= days_in_year;
        year += 1;
    }
    let leap = is_leap(year);
    let month_days: &[u64] = if leap {
        &[31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        &[31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    let mut month = 1u64;
    for &md in month_days {
        if days < md {
            break;
        }
        days -= md;
        month += 1;
    }
    (year, month, days + 1)
}

#[doc(hidden)]
pub fn is_leap(y: u64) -> bool {
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

/// The latest year [`parse_timestamp_to_systemtime`] reads; a later one, as
/// a timestamp another machine wrote may hold, reads as no time at all.
const MAX_YEAR: u64 = 9999;

/// Parse an RFC 3339 / ISO 8601 UTC timestamp string into a `SystemTime`.
///
/// Format: `YYYY-MM-DDTHH:MM:SS[.fff]Z`. Returns `None` on any parse error,
/// and for any field out of its range: a year before 1970 or after
/// [`MAX_YEAR`], a month, day, hour, minute or second the calendar doesn't
/// have, or a fraction that isn't all ASCII digits. A remote row's times
/// come from another machine's summary, so no input can make this loop
/// without end, overflow or slice inside a character. The dashboard's rows
/// and the remote feed's reader both read times through it.
#[doc(hidden)]
pub fn parse_timestamp_to_systemtime(timestamp: &str) -> Option<std::time::SystemTime> {
    use std::time::{Duration, SystemTime};

    let t = timestamp.trim_end_matches('Z');
    let (date_part, time_part) = t.split_once('T')?;
    let mut date_parts = date_part.split('-');
    let year: u64 = date_parts.next()?.parse().ok()?;
    let month: u64 = date_parts.next()?.parse().ok()?;
    let day: u64 = date_parts.next()?.parse().ok()?;

    let (hms, frac) = if let Some((hms, frac)) = time_part.split_once('.') {
        (hms, frac)
    } else {
        (time_part, "0")
    };
    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let mut hms_parts = hms.split(':');
    let hour: u64 = hms_parts.next()?.parse().ok()?;
    let minute: u64 = hms_parts.next()?.parse().ok()?;
    let second: u64 = hms_parts.next()?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    // ASCII digits only, so the first three bytes are three characters.
    let millis: u64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;

    let days = days_since_epoch(year, month, day)?;
    let secs = days * 86400 + hour * 3600 + minute * 60 + second;
    Some(SystemTime::UNIX_EPOCH + Duration::from_millis(secs * 1000 + millis))
}

/// Compute days since Unix epoch for a given year/month/day (Gregorian);
/// `None` for a year outside 1970 to [`MAX_YEAR`] or a month or day the
/// calendar doesn't have.
fn days_since_epoch(year: u64, month: u64, day: u64) -> Option<u64> {
    if !(1970..=MAX_YEAR).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let month_days: &[u64] = if is_leap(year) {
        &[31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        &[31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    if day < 1 || day > month_days[(month - 1) as usize] {
        return None;
    }
    let mut days: u64 = 0;
    for y in 1970..year {
        days += if is_leap(y) { 366 } else { 365 };
    }
    for m in 1..month {
        days += month_days[(m - 1) as usize];
    }
    days += day - 1;
    Some(days)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_exception_recorded_reads_as_a_known_event_and_round_trips() {
        let line = r#"{"seq":7,"timestamp":"2026-12-15T00:00:00Z","type":"store_exception_recorded","payload":{"kind":"store_mismatch","recorded":{"kind":"cloud","bucket":"b"},"resolved":{"kind":"local"}}}"#;
        let event: Event = serde_json::from_str(line).unwrap();
        assert_eq!(event.event_type, STORE_EXCEPTION_RECORDED);
        let EventPayload::StoreExceptionRecorded(x) = &event.payload else {
            panic!("not a known event: {:?}", event.payload);
        };
        assert_eq!(x.kind, "store_mismatch");
        assert_eq!(x.recorded.bucket.as_deref(), Some("b"));
        assert_eq!(x.resolved.kind, "local");
        assert_eq!(x.resolved.bucket, None);
        assert_eq!(event.payload.type_name(), STORE_EXCEPTION_RECORDED);
        let back: serde_json::Value = serde_json::to_value(&event).unwrap();
        let orig: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(back["payload"], orig["payload"]);

        // A payload this build can't parse lands in `Unknown`, not an error.
        let bad = r#"{"seq":8,"timestamp":"2026-12-15T00:00:00Z","type":"store_exception_recorded","payload":{"kind":"offline"}}"#;
        let event: Event = serde_json::from_str(bad).unwrap();
        assert!(matches!(event.payload, EventPayload::Unknown { .. }));
    }

    #[test]
    fn header_parsing_round_trip() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "my-workflow".to_string(),
            template_hash: "abc123def456".to_string(),
            created_at: "2026-03-15T14:30:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        let parsed: StateFileHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(header, parsed);
    }

    #[test]
    fn header_round_trip_with_parent_workflow() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "child-wf".to_string(),
            template_hash: "abc123def456".to_string(),
            created_at: "2026-03-15T14:30:00Z".to_string(),
            parent_workflow: Some("parent-wf".to_string()),
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        assert!(json.contains("\"parent_workflow\":\"parent-wf\""));
        let parsed: StateFileHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(header, parsed);
        assert_eq!(parsed.parent_workflow, Some("parent-wf".to_string()));
    }

    #[test]
    fn header_without_parent_workflow_deserializes_to_none() {
        // Simulates loading an existing state file that was created before
        // the parent_workflow field existed.
        let json = r#"{"schema_version":1,"workflow":"old-wf","template_hash":"abc","created_at":"2026-01-01T00:00:00Z"}"#;
        let parsed: StateFileHeader = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.parent_workflow, None);
        assert_eq!(parsed.template_source_dir, None);
    }

    #[test]
    fn header_round_trip_with_template_source_dir() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "hash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: Some(PathBuf::from("/abs/templates")),
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        assert!(
            json.contains("\"template_source_dir\":\"/abs/templates\""),
            "got {}",
            json
        );
        let parsed: StateFileHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(header, parsed);
    }

    #[test]
    fn header_none_template_source_dir_not_serialized() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "hash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        assert!(
            !json.contains("template_source_dir"),
            "template_source_dir should be omitted when None, got {}",
            json
        );
    }

    #[test]
    fn header_none_parent_workflow_not_serialized() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "hash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        assert!(
            !json.contains("parent_workflow"),
            "parent_workflow should be omitted when None"
        );
    }

    #[test]
    fn workflow_metadata_with_parent_roundtrip() {
        let wm = WorkflowMetadata {
            name: "child-wf".to_string(),
            created_at: "2026-03-15T14:30:00Z".to_string(),
            template_hash: "abc123".to_string(),
            parent_workflow: Some("parent-wf".to_string()),
        };
        let json = serde_json::to_string(&wm).unwrap();
        assert!(json.contains("\"parent_workflow\":\"parent-wf\""));
        let parsed: WorkflowMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(wm, parsed);
    }

    #[test]
    fn workflow_metadata_null_parent_in_json() {
        let wm = WorkflowMetadata {
            name: "root-wf".to_string(),
            created_at: "2026-03-15T14:30:00Z".to_string(),
            template_hash: "abc123".to_string(),
            parent_workflow: None,
        };
        let json = serde_json::to_string(&wm).unwrap();
        // When serialized via Serialize, None becomes null for non-skip fields
        // WorkflowMetadata doesn't skip_serializing_if, so null is included
        assert!(json.contains("\"parent_workflow\":null"));
    }

    #[test]
    fn event_serializes_type_and_payload() {
        let e = Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "path/to/template.json".to_string(),
                variables: HashMap::new(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"workflow_initialized\""));
        assert!(json.contains("\"seq\":1"));
        assert!(json.contains("\"template_path\":\"path/to/template.json\""));
        // payload should be flat (no variant wrapper)
        assert!(!json.contains("\"workflow_initialized\":{"));
        // spawn_entry is omitted when None.
        assert!(
            !json.contains("spawn_entry"),
            "spawn_entry must be omitted when None, got {}",
            json
        );
    }

    #[test]
    fn workflow_initialized_without_spawn_entry_round_trip_omits_key() {
        // Simulates a pre-feature WorkflowInitialized event that never
        // carried a `spawn_entry` key. Parsing must succeed, and
        // re-serializing must NOT add a `spawn_entry` key (the feature
        // is additive and opt-in for batch-spawned children).
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"workflow_initialized","payload":{"template_path":"/cache/abc.json","variables":{}}}"#;
        let parsed: Event = serde_json::from_str(json).expect("parse pre-feature event");
        match &parsed.payload {
            EventPayload::WorkflowInitialized { spawn_entry, .. } => {
                assert!(
                    spawn_entry.is_none(),
                    "pre-feature event must deserialize with spawn_entry=None"
                );
            }
            _ => panic!("expected WorkflowInitialized payload"),
        }
        let reserialized = serde_json::to_string(&parsed).unwrap();
        assert!(
            !reserialized.contains("spawn_entry"),
            "round-tripped pre-feature event must not introduce a spawn_entry key, got {}",
            reserialized
        );
    }

    #[test]
    fn workflow_initialized_with_spawn_entry_round_trip() {
        // With-snapshot path: a WorkflowInitialized event that carries a
        // canonical-form `spawn_entry`. Must round-trip byte-for-byte and
        // the serialized form must include the snapshot.
        let snapshot = SpawnEntrySnapshot::new(
            "impl-issue.md".to_string(),
            {
                let mut m = BTreeMap::new();
                m.insert(
                    "ISSUE_NUMBER".to_string(),
                    serde_json::Value::String("303".to_string()),
                );
                m
            },
            vec!["B".to_string()],
        );
        let e = Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: HashMap::new(),
                spawn_entry: Some(snapshot.clone()),
                machine: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            json.contains("\"spawn_entry\""),
            "with-snapshot event must serialize a spawn_entry key, got {}",
            json
        );
        assert!(json.contains("\"template\":\"impl-issue.md\""));
        assert!(json.contains("\"ISSUE_NUMBER\":\"303\""));
        assert!(json.contains("\"waits_on\":[\"B\"]"));

        let parsed: Event = serde_json::from_str(&json).expect("parse with-snapshot event");
        match &parsed.payload {
            EventPayload::WorkflowInitialized { spawn_entry, .. } => {
                assert_eq!(spawn_entry.as_ref(), Some(&snapshot));
            }
            _ => panic!("expected WorkflowInitialized payload"),
        }
        assert_eq!(e, parsed);
    }

    #[test]
    fn spawn_entry_snapshot_vars_serialize_in_sorted_order() {
        // BTreeMap guarantees lexicographic key order on serialization.
        // R8 spawn-time comparison depends on this so two snapshots
        // with the same bindings produce byte-identical JSON.
        let mut vars = BTreeMap::new();
        vars.insert("ZEBRA".to_string(), serde_json::json!("z"));
        vars.insert("APPLE".to_string(), serde_json::json!("a"));
        vars.insert("MANGO".to_string(), serde_json::json!("m"));

        let snapshot = SpawnEntrySnapshot::new("t.md".to_string(), vars, vec![]);
        let json = serde_json::to_string(&snapshot).unwrap();
        let apple_pos = json.find("APPLE").expect("APPLE present");
        let mango_pos = json.find("MANGO").expect("MANGO present");
        let zebra_pos = json.find("ZEBRA").expect("ZEBRA present");
        assert!(
            apple_pos < mango_pos && mango_pos < zebra_pos,
            "vars must serialize in sorted key order, got {}",
            json
        );
    }

    #[test]
    fn spawn_entry_snapshot_new_sorts_waits_on() {
        // The `new` constructor must store `waits_on` in canonical
        // (sorted) order regardless of the order the scheduler
        // submitted dependencies in. R8 byte-equality relies on this.
        let snapshot = SpawnEntrySnapshot::new(
            "t.md".to_string(),
            BTreeMap::new(),
            vec!["b".to_string(), "a".to_string(), "c".to_string()],
        );
        assert_eq!(
            snapshot.waits_on,
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
            "waits_on must be sorted ascending"
        );
    }

    #[test]
    fn event_round_trip() {
        let e = Event {
            seq: 3,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "rewound".to_string(),
            payload: EventPayload::Rewound {
                from: "analyze".to_string(),
                to: "gather".to_string(),
                rationale: None,
                opens_epoch: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn event_transitioned_round_trip() {
        let e = Event {
            seq: 2,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "transitioned".to_string(),
            payload: EventPayload::Transitioned {
                from: None,
                to: "gather".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn event_transitioned_with_context_assignments_round_trips() {
        let mut assignments = BTreeMap::new();
        assignments.insert("outcome".to_string(), "landed".to_string());
        assignments.insert("reason".to_string(), "{{TOPIC}}".to_string());
        let e = Event {
            seq: 3,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "transitioned".to_string(),
            payload: EventPayload::Transitioned {
                from: Some("work".to_string()),
                to: "done".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: Some(assignments),
                vars_matched: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"context_assignments\""), "got: {json}");
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn event_transitioned_without_context_assignments_matches_the_old_shape() {
        // A line as the base commit wrote it: no context_assignments key.
        let old = r#"{"seq":2,"timestamp":"2026-01-01T00:00:00Z","type":"transitioned","payload":{"from":null,"to":"gather","condition_type":"auto"}}"#;
        let parsed: Event = serde_json::from_str(old).unwrap();
        match &parsed.payload {
            EventPayload::Transitioned {
                context_assignments,
                ..
            } => assert!(context_assignments.is_none()),
            other => panic!("expected Transitioned, got {other:?}"),
        }
        // And an event without assignments serializes without the key.
        let json = serde_json::to_string(&parsed).unwrap();
        assert!(!json.contains("context_assignments"), "got: {json}");
    }

    #[test]
    fn event_payload_type_name() {
        let p = EventPayload::Transitioned {
            from: Some("a".to_string()),
            to: "b".to_string(),
            condition_type: "auto".to_string(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        };
        assert_eq!(p.type_name(), "transitioned");

        let p2 = EventPayload::Rewound {
            from: "b".to_string(),
            to: "a".to_string(),
            rationale: None,
            opens_epoch: None,
        };
        assert_eq!(p2.type_name(), "rewound");
    }

    #[test]
    fn workflow_metadata_roundtrip() {
        let wm = WorkflowMetadata {
            name: "test-wf".to_string(),
            created_at: "2026-03-15T14:30:00Z".to_string(),
            template_hash: "abc123".to_string(),
            parent_workflow: None,
        };
        let json = serde_json::to_string(&wm).unwrap();
        let parsed: WorkflowMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(wm, parsed);
    }

    #[test]
    fn machine_state_roundtrip() {
        let ms = MachineState {
            current_state: "plan".to_string(),
            template_path: "/cache/abc.json".to_string(),
            template_hash: "abc123".to_string(),
        };
        let json = serde_json::to_string(&ms).unwrap();
        let ms2: MachineState = serde_json::from_str(&json).unwrap();
        assert_eq!(ms2.current_state, "plan");
        assert_eq!(ms2.template_hash, "abc123");
    }

    #[test]
    fn event_decision_recorded_round_trip() {
        let e = Event {
            seq: 5,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "decision_recorded".to_string(),
            payload: EventPayload::DecisionRecorded {
                state: "implementation".to_string(),
                decision: serde_json::json!({
                    "choice": "Use retry with backoff",
                    "rationale": "The API has no batch endpoint",
                    "alternatives_considered": ["Parallel requests", "Queue-based processing"]
                }),
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"decision_recorded\""));
        assert!(json.contains("\"choice\":\"Use retry with backoff\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn now_iso8601_format() {
        let ts = now_iso8601();
        assert_eq!(
            ts.len(),
            24,
            "expected 24-char millisecond-precision timestamp, got '{}'",
            ts
        );
        assert!(ts.ends_with('Z'));
        assert!(ts.contains('T'));
        assert_eq!(
            ts.chars().nth(19),
            Some('.'),
            "expected '.' at position 19, got '{}'",
            ts
        );
    }

    #[test]
    fn default_action_executed_round_trip() {
        let e = Event {
            seq: 5,
            timestamp: "2026-03-22T10:00:00Z".to_string(),
            event_type: "default_action_executed".to_string(),
            payload: EventPayload::DefaultActionExecuted {
                state: "setup".to_string(),
                command: "git checkout -b feature".to_string(),
                exit_code: 0,
                stdout: "Switched to a new branch 'feature'\n".to_string(),
                stderr: String::new(),
                truncated: false,
                check: Default::default(),
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"default_action_executed\""));
        assert!(json.contains("\"exit_code\":0"));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn default_action_executed_type_name() {
        let p = EventPayload::DefaultActionExecuted {
            state: "s".to_string(),
            command: "c".to_string(),
            exit_code: 1,
            stdout: String::new(),
            stderr: "err".to_string(),
            truncated: false,
            check: Default::default(),
        };
        assert_eq!(p.type_name(), "default_action_executed");
    }

    #[test]
    fn gate_evaluated_round_trip() {
        let e = Event {
            seq: 10,
            timestamp: "2026-04-01T00:00:00Z".to_string(),
            event_type: "gate_evaluated".to_string(),
            payload: EventPayload::GateEvaluated {
                state: "review".to_string(),
                gate: "ci-passes".to_string(),
                output: serde_json::json!({"exit_code": 0, "error": ""}),
                outcome: "passed".to_string(),
                timestamp: "2026-04-01T00:00:00Z".to_string(),
                check: Default::default(),
                streams: None,
                poll: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"gate_evaluated\""));
        assert!(json.contains("\"gate\":\"ci-passes\""));
        assert!(json.contains("\"outcome\":\"passed\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn gate_evaluated_type_name() {
        let p = EventPayload::GateEvaluated {
            state: "s".to_string(),
            gate: "g".to_string(),
            output: serde_json::Value::Null,
            outcome: "passed".to_string(),
            timestamp: "2026-04-01T00:00:00Z".to_string(),
            check: Default::default(),
            streams: None,
            poll: None,
        };
        assert_eq!(p.type_name(), "gate_evaluated");
    }

    /// Check events written before failure reporting read and write back
    /// byte for byte: every added field is omitted when absent.
    #[test]
    fn check_events_without_the_new_fields_are_byte_identical() {
        for line in [
            r#"{"seq":3,"timestamp":"t","type":"gate_evaluated","payload":{"state":"s","gate":"g","output":{"error":"","exit_code":1},"outcome":"failed","timestamp":"t"}}"#,
            r#"{"seq":4,"timestamp":"t","type":"default_action_executed","payload":{"state":"s","command":"c","exit_code":0,"stdout":"o","stderr":"","truncated":false}}"#,
        ] {
            let e: Event = serde_json::from_str(line).unwrap();
            assert_eq!(serde_json::to_string(&e).unwrap(), line);
        }
    }

    #[test]
    fn check_event_fields_round_trip() {
        let line = r#"{"seq":3,"timestamp":"t","type":"gate_evaluated","payload":{"state":"s","gate":"g","output":{"error":"","exit_code":1},"outcome":"failed","timestamp":"t","attempt":2,"visit_attempt":1,"findings":[{"rule_id":"Z9","level":"error","message":"m","effect_landed":false,"message_source":"check"}],"findings_truncated":true,"rule_counts":{"A1":{"visit":1,"session":1},"Z9":{"visit":1,"session":2}},"rule_counts_truncated":true,"duration_ms":12,"stdout":"out","stderr":"","stdout_truncated":true}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&e).unwrap(), line);
        let EventPayload::GateEvaluated { check, streams, .. } = &e.payload else {
            panic!("{e:?}");
        };
        assert_eq!(check.attempt, Some(2));
        assert_eq!(
            check.rule_counts.as_ref().unwrap().get("Z9"),
            Some(RuleCount {
                visit: 1,
                session: 2
            })
        );
        let streams = streams.as_ref().unwrap();
        assert!(streams.stdout_truncated && !streams.stderr_truncated);
    }

    /// A damaged optional field is dropped, not fatal: the event and every
    /// other field still read.
    #[test]
    fn a_malformed_check_event_field_is_dropped_not_fatal() {
        let line = r#"{"seq":3,"timestamp":"t","type":"default_action_executed","payload":{"state":"s","command":"c","exit_code":1,"stdout":"","stderr":"","truncated":false,"attempt":"two","visit_attempt":1,"findings":[{"rule_id":"R","level":"shout","message":"m","effect_landed":false,"message_source":"elsewhere"},{"nope":1}],"rule_counts":[1,2],"duration_ms":-5}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        let EventPayload::DefaultActionExecuted { check, .. } = &e.payload else {
            panic!("{e:?}");
        };
        assert_eq!(check.attempt, None);
        assert_eq!(check.visit_attempt, Some(1));
        assert_eq!(
            check.findings.len(),
            1,
            "the unknown level is kept, the broken entry dropped"
        );
        assert_eq!(check.findings[0].level.as_str(), "shout");
        assert_eq!(check.rule_counts, None);
        assert_eq!(check.duration_ms, None);
    }

    #[test]
    fn gate_override_recorded_round_trip() {
        let e = Event {
            seq: 11,
            timestamp: "2026-04-01T00:01:00Z".to_string(),
            event_type: "gate_override_recorded".to_string(),
            payload: EventPayload::GateOverrideRecorded {
                state: "review".to_string(),
                gate: "ci-passes".to_string(),
                rationale: "CI is broken in infra, not our code".to_string(),
                override_applied: serde_json::json!({"exit_code": 0, "error": ""}),
                actual_output: serde_json::json!({"exit_code": 1, "error": "timeout"}),
                timestamp: "2026-04-01T00:01:00Z".to_string(),
                decision: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"gate_override_recorded\""));
        assert!(json.contains("\"gate\":\"ci-passes\""));
        assert!(json.contains("\"rationale\":\"CI is broken in infra, not our code\""));
        assert!(json.contains("\"override_applied\""));
        assert!(json.contains("\"actual_output\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn gate_override_recorded_type_name() {
        let p = EventPayload::GateOverrideRecorded {
            state: "s".to_string(),
            gate: "g".to_string(),
            rationale: "r".to_string(),
            override_applied: serde_json::Value::Null,
            actual_output: serde_json::Value::Null,
            timestamp: "2026-04-01T00:00:00Z".to_string(),
            decision: None,
        };
        assert_eq!(p.type_name(), "gate_override_recorded");
    }

    #[test]
    fn gate_evaluated_missing_state_field_fails() {
        // Negative case: payload missing the required `state` field.
        let json = r#"{"seq":1,"timestamp":"2026-04-01T00:00:00Z","type":"gate_evaluated","payload":{"gate":"ci-passes","output":{},"outcome":"passed","timestamp":"2026-04-01T00:00:00Z"}}"#;
        let result: Result<Event, _> = serde_json::from_str(json);
        assert!(
            result.is_err(),
            "expected error for missing state field, got: {:?}",
            result
        );
    }

    #[test]
    fn gate_override_recorded_missing_state_field_fails() {
        // Negative case: payload missing the required `state` field.
        let json = r#"{"seq":1,"timestamp":"2026-04-01T00:00:00Z","type":"gate_override_recorded","payload":{"gate":"ci-passes","rationale":"r","override_applied":{},"actual_output":{},"timestamp":"2026-04-01T00:00:00Z"}}"#;
        let result: Result<Event, _> = serde_json::from_str(json);
        assert!(
            result.is_err(),
            "expected error for missing state field, got: {:?}",
            result
        );
    }

    #[test]
    fn evidence_submitted_round_trip_with_submitter_cwd() {
        let e = Event {
            seq: 4,
            timestamp: "2026-04-13T10:00:00Z".to_string(),
            event_type: "evidence_submitted".to_string(),
            payload: EventPayload::EvidenceSubmitted {
                state: "review".to_string(),
                fields: {
                    let mut m = HashMap::new();
                    m.insert("decision".to_string(), serde_json::json!("approve"));
                    m
                },
                submitter_cwd: Some(PathBuf::from("/work/repo")),
                source: None,
                exported_fields: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            json.contains("\"submitter_cwd\":\"/work/repo\""),
            "got {}",
            json
        );
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn batch_finalized_event_round_trip() {
        // Issue #17: BatchFinalized event carries a frozen batch view
        // and round-trips through serde identically to other events.
        let view = serde_json::json!({
            "total": 2,
            "completed": 2,
            "pending": 0,
            "success": 2,
            "failed": 0,
            "skipped": 0,
            "blocked": 0,
            "spawn_failed": 0,
            "all_complete": true,
            "all_success": true,
            "any_failed": false,
            "any_skipped": false,
            "any_spawn_failed": false,
            "needs_attention": false,
            "children": [],
        });
        let e = Event {
            seq: 42,
            timestamp: "2026-04-14T12:00:00Z".to_string(),
            event_type: "batch_finalized".to_string(),
            payload: EventPayload::BatchFinalized {
                state: "plan".to_string(),
                view: view.clone(),
                timestamp: "2026-04-14T12:00:00Z".to_string(),
                superseded_by: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"batch_finalized\""));
        assert!(json.contains("\"state\":\"plan\""));
        assert!(json.contains("\"all_complete\":true"));
        // superseded_by is omitted when None.
        assert!(
            !json.contains("superseded_by"),
            "superseded_by must be omitted when None, got {}",
            json
        );
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn batch_finalized_event_with_superseded_by_round_trip() {
        // When a prior BatchFinalized has been invalidated by a later
        // retry, the `superseded_by` field points at the superseding
        // event (seq + type + timestamp).
        let e = Event {
            seq: 7,
            timestamp: "2026-04-14T11:00:00Z".to_string(),
            event_type: "batch_finalized".to_string(),
            payload: EventPayload::BatchFinalized {
                state: "plan".to_string(),
                view: serde_json::json!({"total": 1, "children": []}),
                timestamp: "2026-04-14T11:00:00Z".to_string(),
                superseded_by: Some(SupersededByRef {
                    seq: 12,
                    event_type: "evidence_submitted".to_string(),
                    timestamp: "2026-04-14T11:30:00Z".to_string(),
                }),
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            json.contains("\"superseded_by\""),
            "superseded_by must serialize when Some, got {}",
            json
        );
        assert!(json.contains("\"seq\":12"));
        assert!(json.contains("\"type\":\"evidence_submitted\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn batch_finalized_type_name() {
        let p = EventPayload::BatchFinalized {
            state: "plan".to_string(),
            view: serde_json::Value::Null,
            timestamp: "2026-04-14T11:00:00Z".to_string(),
            superseded_by: None,
        };
        assert_eq!(p.type_name(), "batch_finalized");
    }

    #[test]
    fn evidence_submitted_round_trip_without_submitter_cwd_omits_key() {
        // Pre-feature evidence event lacking submitter_cwd must
        // deserialize cleanly and re-serialize without introducing
        // the new key.
        let json = r#"{"seq":4,"timestamp":"2026-04-13T10:00:00Z","type":"evidence_submitted","payload":{"state":"review","fields":{"decision":"approve"}}}"#;
        let parsed: Event = serde_json::from_str(json).expect("parse pre-feature event");
        match &parsed.payload {
            EventPayload::EvidenceSubmitted { submitter_cwd, .. } => {
                assert!(submitter_cwd.is_none());
            }
            other => panic!("expected EvidenceSubmitted, got {:?}", other),
        }
        let reserialized = serde_json::to_string(&parsed).unwrap();
        assert!(
            !reserialized.contains("submitter_cwd"),
            "round-tripped pre-feature event must not introduce submitter_cwd, got {}",
            reserialized
        );
    }

    // ===== Decider: evidence source and decider_consulted =====

    fn evidence_with_source(source: Option<&str>) -> Event {
        let mut fields = HashMap::new();
        fields.insert("verdict".to_string(), serde_json::json!("proceed"));
        Event {
            seq: 5,
            timestamp: "2026-04-13T10:00:00Z".to_string(),
            event_type: "evidence_submitted".to_string(),
            payload: EventPayload::EvidenceSubmitted {
                state: "review".to_string(),
                fields,
                submitter_cwd: None,
                source: source.map(str::to_string),
                exported_fields: None,
            },
            idempotency_hash: None,
        }
    }

    #[test]
    fn evidence_without_source_serializes_as_before() {
        let json = serde_json::to_string(&evidence_with_source(None)).unwrap();
        assert_eq!(
            json,
            r#"{"seq":5,"timestamp":"2026-04-13T10:00:00Z","type":"evidence_submitted","payload":{"state":"review","fields":{"verdict":"proceed"}}}"#
        );
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, evidence_with_source(None));
    }

    #[test]
    fn evidence_with_decider_source_round_trips() {
        let e = evidence_with_source(Some("decider"));
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains(r#""source":"decider""#), "{}", json);
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn evidence_with_an_unrecognized_source_still_parses() {
        let json = r#"{"seq":5,"timestamp":"2026-04-13T10:00:00Z","type":"evidence_submitted","payload":{"state":"review","fields":{},"source":"oracle-v9"}}"#;
        let e: Event = serde_json::from_str(json).unwrap();
        match e.payload {
            EventPayload::EvidenceSubmitted { source, .. } => {
                assert_eq!(source.as_deref(), Some("oracle-v9"))
            }
            other => panic!("{:?}", other),
        }
        // A non-string source reads as absent rather than failing the log.
        let json = r#"{"seq":5,"timestamp":"2026-04-13T10:00:00Z","type":"evidence_submitted","payload":{"state":"review","fields":{},"source":{"x":1}}}"#;
        let e: Event = serde_json::from_str(json).unwrap();
        match e.payload {
            EventPayload::EvidenceSubmitted { source, .. } => assert!(source.is_none()),
            other => panic!("{:?}", other),
        }
    }

    fn sample_consultation() -> crate::decider::record::DeciderConsultation {
        use crate::decider::record::{ConsultationOutcome, DeciderConsultation, FieldConsultation};
        use crate::template::decider::DeciderMode;
        let mut modes = BTreeMap::new();
        modes.insert("proceed".to_string(), DeciderMode::Auto);
        let mut fc = FieldConsultation::unevaluated("h".repeat(64), modes);
        fc.probabilities.insert("proceed".to_string(), 0.95);
        fc.winning = Some("proceed".to_string());
        fc.confidence = Some(0.95);
        fc.threshold = Some(0.9);
        fc.at_threshold = true;
        fc.outcome = Some(crate::decider::FieldOutcome::Qualified);
        let mut fields = BTreeMap::new();
        fields.insert("verdict".to_string(), fc);
        DeciderConsultation {
            state: "review".to_string(),
            visit_seq: 3,
            provider: "jev".to_string(),
            model: "jev-1.13.0".to_string(),
            input_sha256: Some("a".repeat(64)),
            outcome: ConsultationOutcome::Applied,
            error_class: None,
            latency_ms: 120,
            directive_bytes: 88,
            endpoint_origin: crate::decider::SettingOrigin::Default,
            fields,
            input_tokens: None,
            output_tokens: None,
            unread_usage_attempts: 0,
            reason: None,
            input_label: None,
            input_bytes: None,
        }
    }

    #[test]
    fn decider_checked_round_trips_and_degrades_to_unknown() {
        use crate::decider::check::{DeciderCheck, RecordedOutcome, UnansweredReason};
        let p = EventPayload::DeciderChecked(DeciderCheck {
            state: "review".into(),
            visit_seq: 2,
            gate: "comments".into(),
            rule_id: "comment_reason".into(),
            rule_ref: "ref".into(),
            declaration_hash: "h".into(),
            mode: crate::template::decider_check::CheckMode::Veto,
            threshold: 0.9,
            outcome: RecordedOutcome::Unanswered,
            reason: Some(UnansweredReason::CapSpent),
            blocked: true,
            provider: "jev".into(),
            model: "unknown".into(),
            probabilities: BTreeMap::new(),
            input_sha256: Some("a".repeat(64)),
            input_bytes: Some(34),
            input_tokens: None,
            output_tokens: None,
            unread_usage_attempts: 0,
            attempts: 0,
            latency_ms: 0,
            error_class: None,
            endpoint_origin: None,
            unit: None,
            unit_labels: None,
            stability: None,
        });
        assert_eq!(p.type_name(), "decider_checked");
        let e = Event {
            seq: 4,
            timestamp: "2026-09-29T10:00:00Z".to_string(),
            event_type: p.type_name().to_string(),
            payload: p,
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "decider_checked");
        assert_eq!(v["payload"]["reason"], "cap_spent");
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);

        // A payload this build can't read lands in Unknown.
        let line = r#"{"seq":9,"timestamp":"2026-09-29T10:00:00Z","type":"decider_checked","payload":{"state":"x"}}"#;
        let ev: Event = serde_json::from_str(line).unwrap();
        assert!(matches!(ev.payload, EventPayload::Unknown { .. }));
    }

    #[test]
    fn decider_fallback_and_answer_round_trip_and_degrade_to_unknown() {
        use crate::decider::check::{
            AgentAnswer, DeciderCheckAnswered, DeciderFallback, UnansweredReason,
        };
        let fallback = EventPayload::DeciderFallback(DeciderFallback {
            state: "review".into(),
            visit_seq: 2,
            gate: "comments".into(),
            rule_id: "comment_reason".into(),
            declaration_hash: "h".into(),
            mode: crate::template::decider_check::CheckMode::Veto,
            reason: UnansweredReason::OverBudget,
            input_sha256: Some("a".repeat(64)),
            input_bytes: Some(2561),
            unit: None,
            unit_labels: None,
            stability: None,
        });
        let answered = EventPayload::DeciderCheckAnswered(DeciderCheckAnswered {
            state: "review".into(),
            visit_seq: 2,
            gate: "comments".into(),
            rule_id: "comment_reason".into(),
            declaration_hash: "h".into(),
            input_sha256: Some("a".repeat(64)),
            answer: AgentAnswer::Pass,
            fallback_seq: 5,
            unit: None,
            unit_labels: None,
            decision: None,
        });
        for (p, name) in [
            (fallback, "decider_fallback"),
            (answered, "decider_check_answered"),
        ] {
            assert_eq!(p.type_name(), name);
            let e = Event {
                seq: 6,
                timestamp: "2026-10-15T10:00:00Z".to_string(),
                event_type: p.type_name().to_string(),
                payload: p,
                idempotency_hash: None,
            };
            let json = serde_json::to_string(&e).unwrap();
            let back: Event = serde_json::from_str(&json).unwrap();
            assert_eq!(back, e);

            // A payload this build can't read lands in Unknown.
            let line = format!(
                r#"{{"seq":9,"timestamp":"2026-10-15T10:00:00Z","type":"{}","payload":{{"state":"x"}}}}"#,
                name
            );
            let ev: Event = serde_json::from_str(&line).unwrap();
            assert!(
                matches!(ev.payload, EventPayload::Unknown { .. }),
                "{}",
                name
            );
        }
    }

    #[test]
    fn decider_consulted_round_trips_under_its_type_name() {
        let p = EventPayload::DeciderConsulted(sample_consultation());
        assert_eq!(p.type_name(), "decider_consulted");
        let e = Event {
            seq: 4,
            timestamp: "2026-04-13T10:00:00Z".to_string(),
            event_type: p.type_name().to_string(),
            payload: p,
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "decider_consulted");
        assert_eq!(v["payload"]["outcome"], "applied");
        assert_eq!(v["payload"]["endpoint_origin"], "default");
        assert!(v["payload"].get("error_class").is_none());
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn unreadable_decider_consulted_and_future_types_fall_through_to_unknown() {
        // A decider_consulted payload this build can't read (a future
        // outcome) degrades to Unknown rather than failing the log.
        let mut v = serde_json::to_value(sample_consultation()).unwrap();
        v["outcome"] = serde_json::json!("deferred");
        let line = serde_json::json!({
            "seq": 4, "timestamp": "2026-04-13T10:00:00Z",
            "type": "decider_consulted", "payload": v,
        });
        let e: Event = serde_json::from_value(line).unwrap();
        match e.payload {
            EventPayload::Unknown { type_name, .. } => assert_eq!(type_name, "decider_consulted"),
            other => panic!("{:?}", other),
        }
        let line = r#"{"seq":9,"timestamp":"2026-04-13T10:00:00Z","type":"decider_consulted_v2","payload":{"state":"x"}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        assert!(matches!(e.payload, EventPayload::Unknown { .. }));
    }

    // ===== Issue 1: millisecond timestamps =====

    #[test]
    fn now_iso8601_millisecond_precision() {
        let ts = now_iso8601();
        // Format: YYYY-MM-DDTHH:MM:SS.mmmZ (24 chars)
        assert_eq!(ts.len(), 24);
        // Position 19 must be the decimal point.
        let bytes = ts.as_bytes();
        assert_eq!(bytes[19], b'.');
        // Remaining three chars before Z must be digits.
        assert!(bytes[20].is_ascii_digit());
        assert!(bytes[21].is_ascii_digit());
        assert!(bytes[22].is_ascii_digit());
        assert_eq!(bytes[23], b'Z');
    }

    // ===== Issue 2: session_id on StateFileHeader =====

    #[test]
    fn header_session_id_round_trip() {
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "hash".to_string(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: "550e8400-e29b-41d4-a716-446655440000".to_string(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let json = serde_json::to_string(&header).unwrap();
        assert!(json.contains("\"session_id\":\"550e8400-e29b-41d4-a716-446655440000\""));
        let parsed: StateFileHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.session_id, "550e8400-e29b-41d4-a716-446655440000");
    }

    #[test]
    fn header_session_id_defaults_to_empty_for_old_state_files() {
        // Old state files without session_id field should parse cleanly.
        let json = r#"{"schema_version":1,"workflow":"old-wf","template_hash":"abc","created_at":"2026-01-01T00:00:00Z"}"#;
        let parsed: StateFileHeader = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.session_id, "");
    }

    #[test]
    fn generate_session_id_format() {
        let id = generate_session_id();
        // UUID v4: 8-4-4-4-12 hex groups separated by hyphens, all lowercase.
        assert_eq!(id.len(), 36, "UUID must be 36 chars, got '{}'", id);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 5, "UUID must have 5 hyphen-delimited parts");
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 4);
        assert_eq!(parts[2].len(), 4);
        assert_eq!(parts[3].len(), 4);
        assert_eq!(parts[4].len(), 12);
        // Version nibble: must be '4'.
        assert_eq!(&parts[2][0..1], "4", "version nibble must be 4");
        // Variant bits: first char of group 4 must be 8, 9, a, or b.
        let variant_char = parts[3].chars().next().unwrap();
        assert!(
            matches!(variant_char, '8' | '9' | 'a' | 'b'),
            "variant char must be 8/9/a/b, got '{}'",
            variant_char
        );
        // All chars must be lowercase hex or hyphens.
        for c in id.chars() {
            assert!(
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase() || c == '-',
                "UUID must be lowercase hex, got char '{}'",
                c
            );
        }
    }

    #[test]
    fn generate_session_id_unique() {
        let a = generate_session_id();
        let b = generate_session_id();
        assert_ne!(a, b, "two generated UUIDs must differ");
    }

    // ===== Issue 3: context_added event =====

    #[test]
    fn context_added_round_trip() {
        let e = Event {
            seq: 7,
            timestamp: "2026-05-01T12:00:00.000Z".to_string(),
            event_type: "context_added".to_string(),
            payload: EventPayload::ContextAdded {
                key: "plan.md".to_string(),
                hash: "abc123def456abc123def456abc123def456abc123def456abc123def456abc12345"
                    .to_string(),
                size: 1024,
                writer: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"context_added\""));
        assert!(json.contains("\"key\":\"plan.md\""));
        assert!(json.contains("\"size\":1024"));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn context_added_type_name() {
        let p = EventPayload::ContextAdded {
            key: "scope.md".to_string(),
            hash: "abc".to_string(),
            size: 42,
            writer: None,
        };
        assert_eq!(p.type_name(), "context_added");
    }

    // ===== Context reads and writers =====

    /// An event written before writers were recorded keeps its exact bytes
    /// through a read and a re-serialization, and reads as no writer.
    #[test]
    fn pre_writer_context_events_round_trip_byte_identical() {
        for line in [
            r#"{"seq":3,"timestamp":"2026-01-01T00:00:00Z","type":"context_added","payload":{"key":"k","hash":"ab","size":2}}"#,
            r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"context_removed","payload":{"key":"k"}}"#,
        ] {
            let e: Event = serde_json::from_str(line).unwrap();
            match &e.payload {
                EventPayload::ContextAdded { writer, .. }
                | EventPayload::ContextRemoved { writer, .. } => assert_eq!(*writer, None),
                other => panic!("unexpected payload {other:?}"),
            }
            assert_eq!(serde_json::to_string(&e).unwrap(), line);
        }
    }

    #[test]
    fn writer_round_trips_and_a_non_string_writer_reads_as_absent() {
        let line = r#"{"seq":3,"timestamp":"t","type":"context_added","payload":{"key":"k","hash":"ab","size":2,"writer":"sync"}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&e).unwrap(), line);
        let odd = r#"{"seq":3,"timestamp":"t","type":"context_removed","payload":{"key":"k","writer":7}}"#;
        let e: Event = serde_json::from_str(odd).unwrap();
        assert!(matches!(
            e.payload,
            EventPayload::ContextRemoved { writer: None, .. }
        ));
    }

    #[test]
    fn context_read_round_trips_with_optional_fields_omitted() {
        let absent = r#"{"seq":5,"timestamp":"t","type":"context_read","payload":{"key":"k","reader":"cli","state":"s","present":false}}"#;
        let e: Event = serde_json::from_str(absent).unwrap();
        assert_eq!(e.payload.type_name(), "context_read");
        assert_eq!(serde_json::to_string(&e).unwrap(), absent);
        let gate = r#"{"seq":6,"timestamp":"t","type":"context_read","payload":{"key":"k","reader":"gate","state":"s","present":true,"hash":"ab","access":"presence","gate":"g"}}"#;
        let e: Event = serde_json::from_str(gate).unwrap();
        assert_eq!(serde_json::to_string(&e).unwrap(), gate);
    }

    // ===== Issue 4: --rationale on directed_transition and rewound =====

    #[test]
    fn directed_transition_with_rationale_round_trip() {
        let e = Event {
            seq: 8,
            timestamp: "2026-05-01T12:00:00.000Z".to_string(),
            event_type: "directed_transition".to_string(),
            payload: EventPayload::DirectedTransition {
                from: "analysis".to_string(),
                to: "implementation".to_string(),
                rationale: Some("Design approved by stakeholders".to_string()),
                decision: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"rationale\":\"Design approved by stakeholders\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn directed_transition_without_rationale_omits_field() {
        let e = Event {
            seq: 9,
            timestamp: "2026-05-01T12:00:00.000Z".to_string(),
            event_type: "directed_transition".to_string(),
            payload: EventPayload::DirectedTransition {
                from: "analysis".to_string(),
                to: "implementation".to_string(),
                rationale: None,
                decision: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            !json.contains("rationale"),
            "rationale must be absent when None, got {}",
            json
        );
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn old_directed_transition_event_without_rationale_deserializes() {
        // Pre-feature directed_transition events that have no rationale field
        // must continue to parse correctly.
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"directed_transition","payload":{"from":"a","to":"b"}}"#;
        let parsed: Event = serde_json::from_str(json).expect("pre-feature event must parse");
        match parsed.payload {
            EventPayload::DirectedTransition { rationale, .. } => {
                assert!(rationale.is_none());
            }
            other => panic!("expected DirectedTransition, got {:?}", other),
        }
    }

    #[test]
    fn rewound_with_rationale_round_trip() {
        let e = Event {
            seq: 10,
            timestamp: "2026-05-01T12:00:00.000Z".to_string(),
            event_type: "rewound".to_string(),
            payload: EventPayload::Rewound {
                from: "implementation".to_string(),
                to: "analysis".to_string(),
                rationale: Some("Scope changed after review".to_string()),
                opens_epoch: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"rationale\":\"Scope changed after review\""));
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn rewound_without_rationale_omits_field() {
        let e = Event {
            seq: 11,
            timestamp: "2026-05-01T12:00:00.000Z".to_string(),
            event_type: "rewound".to_string(),
            payload: EventPayload::Rewound {
                from: "implementation".to_string(),
                to: "analysis".to_string(),
                rationale: None,
                opens_epoch: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            !json.contains("rationale"),
            "rationale must be absent when None, got {}",
            json
        );
        let parsed: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(e, parsed);
    }

    #[test]
    fn old_rewound_event_without_rationale_deserializes() {
        // Pre-feature rewound events that have no rationale field must
        // continue to parse correctly.
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"rewound","payload":{"from":"b","to":"a"}}"#;
        let parsed: Event = serde_json::from_str(json).expect("pre-feature event must parse");
        match parsed.payload {
            EventPayload::Rewound { rationale, .. } => {
                assert!(rationale.is_none());
            }
            other => panic!("expected Rewound, got {:?}", other),
        }
    }

    #[test]
    fn unknown_event_type_deserializes_to_unknown_variant() {
        let json = r#"{"seq":3,"timestamp":"2026-01-01T00:00:00Z","type":"pause_requested","payload":{"reason":"user request"}}"#;
        let parsed: Event =
            serde_json::from_str(json).expect("unknown event type must parse without error");
        match parsed.payload {
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } => {
                assert_eq!(type_name, "pause_requested");
                assert_eq!(raw_payload["reason"], "user request");
            }
            other => panic!("expected Unknown, got {:?}", other),
        }
        assert_eq!(parsed.event_type, "pause_requested");
    }

    #[test]
    fn unrecognized_request_store_event_deserializes_to_unknown() {
        // `request_store.result` is recognized, but the reserved
        // `request_store.*` namespace is open-ended. A future sibling
        // type this build doesn't know must degrade to Unknown rather
        // than erroring — the Phase-1 forward-compat contract.
        let json = r#"{"seq":7,"timestamp":"2026-01-01T00:00:00Z","type":"request_store.checkpoint","payload":{"note":"future"}}"#;
        let parsed: Event = serde_json::from_str(json)
            .expect("unrecognized request_store.* type must parse without error");
        match parsed.payload {
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } => {
                assert_eq!(type_name, "request_store.checkpoint");
                assert_eq!(raw_payload["note"], "future");
            }
            other => panic!("expected Unknown, got {:?}", other),
        }
        assert_eq!(parsed.event_type, "request_store.checkpoint");
    }

    #[test]
    fn unknown_event_type_name_returns_unknown() {
        let p = EventPayload::Unknown {
            type_name: "future_event".to_string(),
            raw_payload: serde_json::json!({}),
        };
        assert_eq!(p.type_name(), "unknown");
    }

    #[test]
    fn unknown_event_serializes_with_original_type_string() {
        // koto query --events output must show the original type string, not "unknown".
        let e = Event {
            seq: 5,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "future_event".to_string(),
            payload: EventPayload::Unknown {
                type_name: "future_event".to_string(),
                raw_payload: serde_json::json!({"field": "value"}),
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            val["type"], "future_event",
            "type field must be original type string, not 'unknown'"
        );
    }

    // ===== Issue 2 (new): intent_updated event and derive_intent =====

    #[test]
    fn effective_intent_prefers_the_last_event_and_falls_back_to_the_header() {
        let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": "wf",
            "template_hash": "h",
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        let intent = |seq: u64, text: &str| Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "intent_updated".to_string(),
            payload: EventPayload::IntentUpdated {
                intent: text.to_string(),
            },
            idempotency_hash: None,
        };
        // How koto records it: events only, header field empty.
        assert_eq!(effective_intent(&header, &[]), None);
        let events = vec![intent(2, "first"), intent(3, "second")];
        assert_eq!(
            effective_intent(&header, &events).as_deref(),
            Some("second")
        );
        // A header value is the fallback, never an override of an event.
        header.intent = Some("from header".to_string());
        assert_eq!(
            effective_intent(&header, &[]).as_deref(),
            Some("from header")
        );
        assert_eq!(
            effective_intent(&header, &events).as_deref(),
            Some("second")
        );
    }

    #[test]
    fn derive_intent_returns_none_when_no_intent_events() {
        use super::{derive_intent, Event};
        let events: Vec<Event> = vec![];
        assert_eq!(derive_intent(&events), None);
    }

    #[test]
    fn derive_intent_returns_last_intent() {
        use super::{derive_intent, Event, EventPayload};
        fn make_intent_event(seq: u64, intent: &str) -> Event {
            Event {
                seq,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                event_type: "intent_updated".to_string(),
                payload: EventPayload::IntentUpdated {
                    intent: intent.to_string(),
                },
                idempotency_hash: None,
            }
        }
        let events = vec![
            make_intent_event(1, "first intent"),
            make_intent_event(2, "second intent"),
        ];
        assert_eq!(derive_intent(&events), Some("second intent".to_string()));
    }

    #[test]
    fn intent_updated_roundtrips() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"intent_updated","payload":{"intent":"test goal"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(
            matches!(event.payload, EventPayload::IntentUpdated { ref intent } if intent == "test goal")
        );
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(serialized.contains("intent_updated"));
        assert!(serialized.contains("test goal"));
    }

    #[test]
    fn execution_dir_changed_roundtrips() {
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"execution_dir_changed","payload":{"from":"/old/checkout","to":"/new/checkout"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::ExecutionDirChanged { from, to } => {
                assert_eq!(from.as_deref(), Some(std::path::Path::new("/old/checkout")));
                assert_eq!(to, std::path::Path::new("/new/checkout"));
            }
            other => panic!("unexpected payload: {other:?}"),
        }
        assert_eq!(event.payload.type_name(), "execution_dir_changed");
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(serialized.contains("execution_dir_changed"), "{serialized}");
        let back: Event = serde_json::from_str(&serialized).unwrap();
        assert!(matches!(
            back.payload,
            EventPayload::ExecutionDirChanged { .. }
        ));
    }

    #[test]
    fn environment_refreshed_roundtrips() {
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"environment_refreshed","payload":{"changed":["PATH"],"dropped":["bin"]}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::EnvironmentRefreshed { changed, dropped } => {
                assert_eq!(changed, &vec!["PATH".to_string()]);
                assert_eq!(dropped, &vec!["bin".to_string()]);
            }
            other => panic!("unexpected payload: {other:?}"),
        }
        assert_eq!(event.payload.type_name(), "environment_refreshed");
        let back: Event = serde_json::from_str(&serde_json::to_string(&event).unwrap()).unwrap();
        assert_eq!(back.payload, event.payload);
        let empty: Event = serde_json::from_str(
            r#"{"seq":2,"timestamp":"2026-01-01T00:00:00Z","type":"environment_refreshed","payload":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            empty.payload,
            EventPayload::EnvironmentRefreshed { ref changed, ref dropped } if changed.is_empty() && dropped.is_empty()
        ));
    }

    #[test]
    fn execution_anchor_rebound_roundtrips() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"execution_anchor_rebound","payload":{"from":"/old/checkout","to":"/new/checkout"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::ExecutionAnchorRebound { from, to } => {
                assert_eq!(from.as_deref(), Some(std::path::Path::new("/old/checkout")));
                assert_eq!(to, std::path::Path::new("/new/checkout"));
            }
            other => panic!("expected a rebind payload, got {:?}", other),
        }
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(serialized.contains("execution_anchor_rebound"));
        assert!(serialized.contains("/old/checkout"));
    }

    #[test]
    fn session_imported_machine_name_round_trips() {
        use super::Event;
        let json = r#"{"seq":9,"timestamp":"2026-01-01T00:00:00Z","type":"session_imported","payload":{"from_workspace":"/srv/ws-a","from_session":"coord","from_session_id":"0b1c","machine_id":"a1b2c3d4","machine_name":"machine-b"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    fn machine_name_events(payloads: &[(&str, serde_json::Value)]) -> Vec<super::Event> {
        payloads
            .iter()
            .enumerate()
            .map(|(i, (ty, payload))| {
                serde_json::from_value(serde_json::json!({
                    "seq": i + 1,
                    "timestamp": "2026-01-01T00:00:00Z",
                    "type": ty,
                    "payload": payload,
                }))
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn producing_machine_name_follows_the_latest_import() {
        use super::producing_machine;
        use serde_json::json;
        let init = |m: Option<&str>| {
            let mut p = json!({"template_path": "/t.json", "variables": {}});
            if let Some(m) = m {
                p["machine"] = json!(m);
            }
            ("workflow_initialized", p)
        };
        let imp = |m: Option<&str>| {
            let mut p = json!({
                "from_workspace": "/w",
                "from_session": "s",
                "from_session_id": "i",
                "machine_id": "m",
            });
            if let Some(m) = m {
                p["machine_name"] = json!(m);
            }
            ("session_imported", p)
        };
        let a = init(Some("machine-a"));
        let pm = |p: &[(&str, serde_json::Value)]| producing_machine(&machine_name_events(p));
        assert_eq!(pm(std::slice::from_ref(&a)).as_deref(), Some("machine-a"));
        let b = imp(Some("machine-b"));
        assert_eq!(pm(&[a.clone(), b.clone()]).as_deref(), Some("machine-b"));
        let c = imp(Some("machine-c"));
        assert_eq!(pm(&[a.clone(), b.clone(), c]).as_deref(), Some("machine-c"));
        // An import made before the field existed records no machine, even
        // though the copied init names the source's.
        assert_eq!(pm(&[a.clone(), b, imp(None)]), None);
        // A recorded name that breaks the rule reads as no machine.
        assert_eq!(pm(&[init(Some("bad name!"))]), None);
        assert_eq!(pm(&[a, imp(Some("unknown"))]), None);
        assert_eq!(pm(&[init(None)]), None);
    }

    #[test]
    fn session_imported_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":9,"timestamp":"2026-01-01T00:00:00Z","type":"session_imported","payload":{"from_workspace":"/srv/ws-a","from_session":"coord","from_session_id":"0b1c","machine_id":"a1b2c3d4"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::SessionImported {
                from_workspace,
                from_session,
                from_session_id,
                machine_id,
                machine_name,
            } => {
                assert_eq!(machine_name, &None);
                assert_eq!(from_workspace, "/srv/ws-a");
                assert_eq!(from_session, "coord");
                assert_eq!(from_session_id, "0b1c");
                assert_eq!(machine_id, "a1b2c3d4");
            }
            other => panic!("expected a session_imported payload, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), "session_imported");
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn session_superseded_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload, SupersedeActor};
        let json = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"session_superseded","payload":{"by":"s","by_session_id":"9f2e","actor":{"claude_session":"c-1","host":"box","user":"dev"},"at":"2026-01-01T00:00:00Z"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::SessionSuperseded {
                by,
                by_session_id,
                actor,
                at,
                replaced,
                ..
            } => {
                assert!(!replaced);
                assert_eq!(by, "s");
                assert_eq!(by_session_id, "9f2e");
                assert_eq!(
                    actor,
                    &SupersedeActor {
                        claude_session: Some("c-1".to_string()),
                        host: Some("box".to_string()),
                        user: Some("dev".to_string()),
                    }
                );
                assert_eq!(at, "2026-01-01T00:00:00Z");
            }
            other => panic!("expected a session_superseded payload, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), "session_superseded");
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn session_superseded_with_an_empty_actor_roundtrips() {
        use super::Event;
        let json = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"session_superseded","payload":{"by":"s","by_session_id":"9f2e","actor":{},"at":"2026-01-01T00:00:00Z"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn session_superseded_round_trips_replaced_and_omits_it_when_false() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"session_superseded","payload":{"by":"s","by_session_id":"9f2e","actor":{},"at":"2026-01-01T00:00:00Z","replaced":true}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::SessionSuperseded { by, replaced, .. } => {
                assert_eq!(by, "s");
                assert!(*replaced);
            }
            other => panic!("expected a session_superseded payload, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        let plain = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"session_superseded","payload":{"by":"s","by_session_id":"9f2e","actor":{},"at":"2026-01-01T00:00:00Z"}}"#;
        let event: Event = serde_json::from_str(plain).unwrap();
        match &event.payload {
            EventPayload::SessionSuperseded { replaced, .. } => assert!(!*replaced),
            other => panic!("expected a session_superseded payload, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), plain);

        // A false flag written out by hand reads the same and is dropped.
        let explicit = plain.replace(
            r#""at":"2026-01-01T00:00:00Z"}"#,
            r#""at":"2026-01-01T00:00:00Z","replaced":false}"#,
        );
        let event: Event = serde_json::from_str(&explicit).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), plain);
    }

    #[test]
    fn workflow_cancelled_round_trips_replaced_by_and_omits_it_when_none() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":5,"timestamp":"2026-01-01T00:00:00Z","type":"workflow_cancelled","payload":{"state":"work","reason":"replaced by s","replaced_by":"s","replaced_by_session_id":"9f2e"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::WorkflowCancelled {
                state,
                reason,
                replaced_by,
                replaced_by_session_id,
            } => {
                assert_eq!(state, "work");
                assert_eq!(reason, "replaced by s");
                assert_eq!(replaced_by.as_deref(), Some("s"));
                assert_eq!(replaced_by_session_id.as_deref(), Some("9f2e"));
            }
            other => panic!("expected a workflow_cancelled payload, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), "workflow_cancelled");
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        let plain = r#"{"seq":5,"timestamp":"2026-01-01T00:00:00Z","type":"workflow_cancelled","payload":{"state":"work","reason":"cancelled by user"}}"#;
        let event: Event = serde_json::from_str(plain).unwrap();
        match &event.payload {
            EventPayload::WorkflowCancelled {
                replaced_by,
                replaced_by_session_id,
                ..
            } => {
                assert_eq!(replaced_by, &None);
                assert_eq!(replaced_by_session_id, &None);
            }
            other => panic!("expected a workflow_cancelled payload, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), plain);
    }

    #[test]
    fn session_superseded_does_not_move_the_derived_state() {
        use super::{Event, EventPayload, SupersedeActor};
        let at = |seq, payload: EventPayload| Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        };
        let events = vec![
            at(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "wait".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            at(
                2,
                EventPayload::SessionSuperseded {
                    by: "s".to_string(),
                    by_session_id: "9f2e".to_string(),
                    actor: SupersedeActor::default(),
                    at: "2026-01-01T00:00:00Z".to_string(),
                    replaced: false,
                    place: None,
                    root: None,
                    attempt: None,
                    package: None,
                },
            ),
        ];
        assert_eq!(
            crate::engine::persistence::derive_state_from_log(&events).as_deref(),
            Some("wait")
        );
    }

    #[test]
    fn session_imported_does_not_move_the_derived_state() {
        use super::{Event, EventPayload};
        let at = |seq, payload: EventPayload| Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        };
        let events = vec![
            at(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: "wait".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            at(
                2,
                EventPayload::SessionImported {
                    from_workspace: "/srv/ws-a".to_string(),
                    from_session: "coord".to_string(),
                    from_session_id: "0b1c".to_string(),
                    machine_id: "a1b2c3d4".to_string(),
                    machine_name: None,
                },
            ),
        ];
        assert_eq!(
            crate::engine::persistence::derive_state_from_log(&events).as_deref(),
            Some("wait")
        );
    }

    #[test]
    fn variables_rebound_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":7,"timestamp":"2026-01-01T00:00:00Z","type":"variables_rebound","payload":{"variables":{"MAX_ROUNDS":"5","MERGE":"true"}}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::VariablesRebound { variables, .. } => {
                assert_eq!(variables.get("MERGE").map(String::as_str), Some("true"));
                assert_eq!(variables.len(), 2);
            }
            other => panic!("expected a variables_rebound payload, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), "variables_rebound");
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn variables_rebound_with_previous_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":7,"timestamp":"2026-01-01T00:00:00Z","type":"variables_rebound","payload":{"variables":{"MERGE":"true"},"previous":{"MERGE":"false"}}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::VariablesRebound { previous, .. } => {
                assert_eq!(previous.get("MERGE").map(String::as_str), Some("false"));
            }
            other => panic!("expected a variables_rebound payload, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn transitioned_vars_matched_roundtrips_and_is_omitted_when_none() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":3,"timestamp":"2026-01-01T00:00:00Z","type":"transitioned","payload":{"from":"route","to":"fast","condition_type":"auto","vars_matched":{"MODE":"auto"}}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::Transitioned { vars_matched, .. } => {
                let matched = vars_matched.as_ref().expect("vars_matched");
                assert_eq!(matched.get("MODE").map(String::as_str), Some("auto"));
            }
            other => panic!("expected a transitioned payload, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        let plain = r#"{"seq":3,"timestamp":"2026-01-01T00:00:00Z","type":"transitioned","payload":{"from":"route","to":"fast","condition_type":"auto"}}"#;
        let event: Event = serde_json::from_str(plain).unwrap();
        assert!(matches!(
            event.payload,
            EventPayload::Transitioned {
                vars_matched: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&event).unwrap(), plain);
    }

    #[test]
    fn execution_anchor_rebound_without_a_previous_anchor_omits_from() {
        use super::{Event, EventPayload};
        // A session that recorded no anchor has nothing to move away
        // from, and the payload says so by leaving the key out rather
        // than writing a null.
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"execution_anchor_rebound","payload":{"to":"/new/checkout"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(matches!(
            event.payload,
            EventPayload::ExecutionAnchorRebound { from: None, .. }
        ));
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(
            !serialized.contains("\"from\""),
            "an absent previous anchor must not serialize a key: {}",
            serialized
        );
    }

    #[test]
    fn a_plain_rebind_line_still_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload};
        let json = r#"{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"execution_anchor_rebound","payload":{"from":"/old/checkout","to":"/new/checkout"}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(matches!(
            event.payload,
            EventPayload::ExecutionAnchorRebound { .. }
        ));
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn a_whole_rebind_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload, WholeRebound};
        let json = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"execution_anchor_rebound","payload":{"from":"/old/checkout","to":"/new/checkout","whole":true,"epoch":2}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(
            event.payload,
            EventPayload::ExecutionAnchorReboundWhole(WholeRebound {
                from: Some("/old/checkout".into()),
                to: "/new/checkout".into(),
                whole: true,
                epoch: Some(2),
            })
        );
        assert_eq!(event.payload.type_name(), "execution_anchor_rebound");
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        // A session with no origin has no epoch to name, and the key is
        // left out rather than written as a null.
        let json = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"execution_anchor_rebound","payload":{"to":"/new/checkout","whole":true}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(matches!(
            event.payload,
            EventPayload::ExecutionAnchorReboundWhole(WholeRebound { epoch: None, .. })
        ));
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn held_by_rebound_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload, HeldByRebound, HELD_BY_REBOUND};
        let json = r#"{"seq":5,"timestamp":"2026-01-01T00:00:00Z","type":"held_by_rebound","payload":{"epoch":1,"added":"anchor-new","removed":["anchor-a","anchor-b"]}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(
            event.payload,
            EventPayload::HeldByRebound(HeldByRebound {
                epoch: 1,
                added: Some("anchor-new".into()),
                removed: vec!["anchor-a".into(), "anchor-b".into()],
            })
        );
        assert_eq!(event.payload.type_name(), HELD_BY_REBOUND);
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        // Nothing added: the key is left out; the removals stay listed.
        let json = r#"{"seq":5,"timestamp":"2026-01-01T00:00:00Z","type":"held_by_rebound","payload":{"epoch":1,"removed":["anchor-a"]}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn publish_location_dropped_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload, PublishLocationDropped, PUBLISH_LOCATION_DROPPED};
        let json = r#"{"seq":6,"timestamp":"2026-01-01T00:00:00Z","type":"publish_location_dropped","payload":{"epoch":1,"was":"/home/u/.claude/projects/p/s/workflows","explicit":true}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(
            event.payload,
            EventPayload::PublishLocationDropped(PublishLocationDropped {
                epoch: 1,
                was: "/home/u/.claude/projects/p/s/workflows".into(),
                explicit: true,
            })
        );
        assert_eq!(event.payload.type_name(), PUBLISH_LOCATION_DROPPED);
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn environment_rerecorded_roundtrips_byte_for_byte() {
        use super::{Event, EventPayload, ENVIRONMENT_RERECORDED};
        let json = r#"{"seq":7,"timestamp":"2026-01-01T00:00:00Z","type":"environment_rerecorded","payload":{"epoch":1,"environment":{"path":"/usr/bin:/bin","home":"/home/u","xdg_config_home":"/home/u/.config-two","pass":["TERM"]},"dropped":["node_modules/.bin"],"changed":["XDG_CONFIG_HOME"]}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::EnvironmentRerecorded(e) => {
                assert_eq!(e.epoch, 1);
                assert_eq!(
                    e.environment.xdg_config_home.as_deref(),
                    Some("/home/u/.config-two")
                );
                assert_eq!(e.dropped, vec!["node_modules/.bin".to_string()]);
                assert_eq!(e.changed, vec!["XDG_CONFIG_HOME".to_string()]);
            }
            other => panic!("expected environment_rerecorded, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), ENVIRONMENT_RERECORDED);
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
    }

    #[test]
    fn command_env_override_roundtrips_and_a_bad_payload_reads_as_unknown() {
        use super::{Event, EventPayload, COMMAND_ENV_OVERRIDE};
        let json = r#"{"seq":3,"timestamp":"2026-01-01T00:00:00Z","type":"command_env_override","payload":{"state":"build","path_prepend":"/r/1.95.0/bin","vars":{"CARGO_BUILD_JOBS":"8","CARGO_INCREMENTAL":"0"}}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        match &event.payload {
            EventPayload::CommandEnvOverride(o) => {
                assert_eq!(o.state, "build");
                assert_eq!(o.path_prepend.as_deref(), Some("/r/1.95.0/bin"));
                assert_eq!(o.vars["CARGO_BUILD_JOBS"], "8");
            }
            other => panic!("expected command_env_override, got {:?}", other),
        }
        assert_eq!(event.payload.type_name(), COMMAND_ENV_OVERRIDE);
        assert_eq!(serde_json::to_string(&event).unwrap(), json);

        let bad = r#"{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"command_env_override","payload":{"vars":7}}"#;
        let event: Event = serde_json::from_str(bad).unwrap();
        assert!(matches!(event.payload, EventPayload::Unknown { .. }));
    }

    #[test]
    fn background_started_carries_tick_override_only_when_set() {
        use super::{Event, EventPayload};
        let plain = r#"{"seq":5,"timestamp":"2026-01-01T00:00:00Z","type":"background_started","payload":{"state":"suite","run_id":"r1","machine":"m"}}"#;
        let event: Event = serde_json::from_str(plain).unwrap();
        match &event.payload {
            EventPayload::BackgroundStarted(b) => assert!(!b.tick_override),
            other => panic!("expected background_started, got {:?}", other),
        }
        assert_eq!(serde_json::to_string(&event).unwrap(), plain);
        let flagged = r#"{"seq":6,"timestamp":"2026-01-01T00:00:00Z","type":"background_started","payload":{"state":"suite","run_id":"r2","machine":"m","tick_override":true}}"#;
        let event: Event = serde_json::from_str(flagged).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), flagged);
    }

    #[test]
    fn a_malformed_whole_binding_event_reads_as_unknown() {
        use super::{Event, EventPayload};
        for ty in [
            "held_by_rebound",
            "publish_location_dropped",
            "environment_rerecorded",
        ] {
            let json = format!(
                r#"{{"seq":1,"timestamp":"2026-01-01T00:00:00Z","type":"{ty}","payload":{{"nope":1}}}}"#
            );
            let event: Event = serde_json::from_str(&json).unwrap();
            assert!(
                matches!(event.payload, EventPayload::Unknown { .. }),
                "{ty}: {:?}",
                event.payload
            );
        }
    }

    // ===== Issue 3: ValidatedSessionId / ValidatedCoordId newtypes =====

    use super::{EngineError, ValidatedCoordId, ValidatedSessionId};

    fn assert_invalid_session(input: &str, expected_reason_substr: &str) {
        match ValidatedSessionId::new(input) {
            Err(EngineError::InvalidSessionId { reason, .. }) => assert!(
                reason.contains(expected_reason_substr),
                "expected reason to contain `{}`, got `{}` (input={:?})",
                expected_reason_substr,
                reason,
                input
            ),
            Err(other) => panic!("expected InvalidSessionId for {:?}, got {:?}", input, other),
            Ok(v) => panic!("expected rejection for {:?}, got Ok({})", input, v),
        }
    }

    fn assert_invalid_coord(input: &str, expected_reason_substr: &str) {
        match ValidatedCoordId::new(input) {
            Err(EngineError::InvalidCoordId { reason, .. }) => assert!(
                reason.contains(expected_reason_substr),
                "expected reason to contain `{}`, got `{}` (input={:?})",
                expected_reason_substr,
                reason,
                input
            ),
            Err(other) => panic!("expected InvalidCoordId for {:?}, got {:?}", input, other),
            Ok(v) => panic!("expected rejection for {:?}, got Ok({})", input, v),
        }
    }

    #[test]
    fn validated_session_id_accepts_typical_input() {
        let v = ValidatedSessionId::new("scrutineer-a").expect("must accept");
        assert_eq!(v.as_str(), "scrutineer-a");
        assert_eq!(v.to_string(), "scrutineer-a");
    }

    #[test]
    fn validated_session_id_accepts_alphanumeric_and_punct() {
        // Compound identifiers used in production session names.
        for ok in [
            "abc",
            "a",
            "A1.b2_c3-d4",
            "parent.task-1",
            "0a",
            "Z_z",
            "a.b.c",
            "0-1.2_3",
        ] {
            ValidatedSessionId::new(ok)
                .unwrap_or_else(|e| panic!("expected accept for {:?}, got {:?}", ok, e));
        }
    }

    #[test]
    fn validated_session_id_rejects_empty() {
        assert_invalid_session("", "empty");
    }

    #[test]
    fn validated_session_id_rejects_leading_dot() {
        assert_invalid_session(".hidden", "leading dot");
    }

    #[test]
    fn validated_session_id_rejects_leading_hyphen() {
        assert_invalid_session("-flag", "leading hyphen");
    }

    #[test]
    fn validated_session_id_rejects_path_traversal() {
        // Both the leading-dot branch and the embedded `/` would
        // reject this; the constructor catches the leading-dot
        // branch first, which is fine — the goal is that the input
        // is never accepted.
        assert_invalid_session("../etc/passwd", "leading dot");
    }

    #[test]
    fn validated_session_id_rejects_shell_metacharacters() {
        // Spaces, semicolons, and shell special characters all map
        // to the regex's disallowed-characters branch.
        for evil in [
            "foo; rm -rf /",
            "a b",
            "a|b",
            "a&b",
            "a$b",
            "a`b",
            "a\"b",
            "a'b",
            "a\\b",
            "a/b",
            "a>b",
            "a<b",
            "a\nb",
            "a\tb",
        ] {
            assert_invalid_session(evil, "disallowed");
        }
    }

    #[test]
    fn validated_session_id_rejects_overlength() {
        let s = "a".repeat(256);
        assert_invalid_session(&s, "exceeds 255");
        // 255 characters must be accepted (boundary).
        let s_ok = "a".repeat(255);
        ValidatedSessionId::new(&s_ok).expect("255-char input must be accepted");
    }

    #[test]
    fn validated_session_id_preview_truncates_long_input() {
        let long_input = format!("{}!", "a".repeat(80));
        match ValidatedSessionId::new(&long_input) {
            Err(EngineError::InvalidSessionId { input_preview, .. }) => {
                // 64 leading chars + literal "..." suffix.
                assert!(
                    input_preview.ends_with("..."),
                    "expected truncation suffix, got {:?}",
                    input_preview
                );
                assert!(
                    input_preview.len() <= 64 + 3,
                    "preview must be bounded, got {} chars",
                    input_preview.len()
                );
            }
            other => panic!("expected InvalidSessionId, got {:?}", other),
        }
    }

    #[test]
    fn validated_coord_id_accepts_typical_input() {
        let v = ValidatedCoordId::new("coord-7").expect("must accept");
        assert_eq!(v.as_str(), "coord-7");
        assert_eq!(v.to_string(), "coord-7");
    }

    #[test]
    fn validated_coord_id_rejects_empty() {
        assert_invalid_coord("", "empty");
    }

    #[test]
    fn validated_coord_id_rejects_leading_dot() {
        assert_invalid_coord(".hidden", "leading dot");
    }

    #[test]
    fn validated_coord_id_rejects_leading_hyphen() {
        assert_invalid_coord("-flag", "leading hyphen");
    }

    #[test]
    fn validated_coord_id_rejects_shell_metacharacters() {
        for evil in ["foo; rm -rf /", "a b", "a|b", "a/b", "a$b"] {
            assert_invalid_coord(evil, "disallowed");
        }
    }

    #[test]
    fn validated_coord_id_rejects_overlength() {
        let s = "a".repeat(256);
        assert_invalid_coord(&s, "exceeds 255");
        let s_ok = "a".repeat(255);
        ValidatedCoordId::new(&s_ok).expect("255-char input must be accepted");
    }

    // ===== Issue 3: exit-code mapping for new EngineError variants =====

    #[test]
    fn engine_error_epoch_fence_violation_exit_code_is_65() {
        let e = EngineError::EpochFenceViolation {
            child_session_id: "child-1".to_string(),
            expected: 4,
            presented: 3,
        };
        assert_eq!(e.exit_code(), 65);
    }

    #[test]
    fn engine_error_redelegation_cap_exceeded_exit_code_is_75() {
        let e = EngineError::RedelegationCapExceeded {
            child_session_id: "child-1".to_string(),
            cap: 10,
        };
        assert_eq!(e.exit_code(), 75);
    }

    #[test]
    fn engine_error_state_file_corrupted_exit_code_is_3() {
        let e = EngineError::StateFileCorrupted("bad".to_string());
        assert_eq!(e.exit_code(), 3);
    }

    #[test]
    fn engine_error_invalid_session_id_exit_code_is_1() {
        // Not pinned to a sysexit value by the design; defaults to 1.
        let e = EngineError::InvalidSessionId {
            reason: "test".to_string(),
            input_preview: "x".to_string(),
        };
        assert_eq!(e.exit_code(), 1);
    }

    #[test]
    fn engine_error_default_exit_code_is_1() {
        let e = EngineError::EmptyLog;
        assert_eq!(e.exit_code(), 1);
    }

    // ===== request-store-converge: WorkflowResult + RequestStoreResult =====

    #[test]
    fn workflow_result_round_trips_with_snake_case_status() {
        let wr = WorkflowResult {
            status: TerminalOutcome::Success,
            summary: "did the thing".to_string(),
            payload: Some(serde_json::json!({"k": "v"})),
        };
        let json = serde_json::to_value(&wr).unwrap();
        assert_eq!(json["status"], "success");
        assert_eq!(json["summary"], "did the thing");
        assert_eq!(json["payload"]["k"], "v");
        let back: WorkflowResult = serde_json::from_value(json).unwrap();
        assert_eq!(back, wr);
    }

    #[test]
    fn workflow_result_omits_payload_when_none() {
        let wr = WorkflowResult {
            status: TerminalOutcome::Failure,
            summary: "boom".to_string(),
            payload: None,
        };
        let json = serde_json::to_value(&wr).unwrap();
        assert!(
            json.get("payload").is_none(),
            "payload must be omitted from the wire when None"
        );
        let back: WorkflowResult = serde_json::from_value(json).unwrap();
        assert_eq!(back, wr);
    }

    #[test]
    fn request_store_result_event_round_trips() {
        let e = Event {
            seq: 9,
            timestamp: "2026-06-07T00:00:00Z".to_string(),
            event_type: "request_store.result".to_string(),
            payload: EventPayload::RequestStoreResult {
                result: WorkflowResult {
                    status: TerminalOutcome::Skipped,
                    summary: "skipped upstream".to_string(),
                    payload: None,
                },
                failure_reason: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["type"], "request_store.result");
        assert_eq!(val["payload"]["result"]["status"], "skipped");
        let back: Event = serde_json::from_str(&json).unwrap();
        match back.payload {
            EventPayload::RequestStoreResult { result, .. } => {
                assert_eq!(result.status, TerminalOutcome::Skipped);
                assert_eq!(result.summary, "skipped upstream");
            }
            other => panic!("expected RequestStoreResult, got {:?}", other),
        }
    }

    /// Build an `Event` around a request-family payload, using the
    /// payload's own `type_name()` so the test cannot drift from the
    /// wire-string mapping it is asserting against.
    fn request_event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: "2026-07-30T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn sample_legs() -> BTreeMap<String, LegDeclaration> {
        let mut legs = BTreeMap::new();
        legs.insert(
            "reviewer-b".to_string(),
            LegDeclaration {
                role: "security".to_string(),
                template: "review.md".into(),
                inputs: serde_json::json!({"focus": "authz"}),
            },
        );
        legs.insert(
            "reviewer-a".to_string(),
            LegDeclaration {
                role: "correctness".to_string(),
                template: "review.md".into(),
                inputs: serde_json::json!({"focus": "logic"}),
            },
        );
        legs
    }

    #[test]
    fn request_family_wire_strings_are_in_the_request_namespace() {
        let cases = [
            (
                EventPayload::RequestCreated {
                    request_id: "r1".to_string(),
                    requested_by: "coord".to_string(),
                    coordinator_of_record: "coord".to_string(),
                    legs: sample_legs(),
                    inputs: None,
                },
                "request.created",
            ),
            (
                EventPayload::RequestLegBound {
                    request_id: "r1".to_string(),
                    leg_name: "reviewer-a".to_string(),
                    child_session_id: "child-1".to_string(),
                    dispatch_epoch: Some(0),
                    issued_by: None,
                    attach: None,
                    template: None,
                    observed: None,
                },
                "request.leg_bound",
            ),
            (
                EventPayload::RequestLegProgress {
                    request_id: "r1".to_string(),
                    leg_name: "reviewer-a".to_string(),
                    content: BTreeMap::new(),
                    issued_by: None,
                },
                "request.leg_progress",
            ),
            (
                EventPayload::RequestLegResult {
                    request_id: "r1".to_string(),
                    leg_name: "reviewer-a".to_string(),
                    result: WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "done".to_string(),
                        payload: None,
                    },
                    source: LegResultSource::Promoted,
                    issued_by: None,
                    final_state: None,
                    observed: None,
                },
                "request.leg_result",
            ),
            (
                EventPayload::RequestLegAbandoned {
                    request_id: "r1".to_string(),
                    leg_name: "reviewer-a".to_string(),
                    rationale: "stalled".to_string(),
                    issued_by: None,
                },
                "request.leg_abandoned",
            ),
            (
                EventPayload::RequestClosed {
                    request_id: "r1".to_string(),
                    disposition: CloseDisposition::AllResolved,
                    issued_by: None,
                },
                "request.closed",
            ),
        ];

        for (payload, expected) in cases {
            assert_eq!(payload.type_name(), expected);
            // The whole point of the separate namespace: no request-family
            // wire string may collide with the reserved evidence-kind
            // prefix, in either direction.
            assert!(
                !expected.starts_with("request_store."),
                "{expected} must not sit under the reserved request_store. prefix"
            );
            assert!(
                !"request_store.result"
                    .starts_with(expected.split_once('.').expect("dotted wire string").0)
                    || expected.starts_with("request."),
                "namespace check is only meaningful for the request. family"
            );
        }
    }

    #[test]
    fn request_created_round_trips_with_canonical_leg_order() {
        let e = request_event(
            1,
            EventPayload::RequestCreated {
                request_id: "r1".to_string(),
                requested_by: "coord".to_string(),
                coordinator_of_record: "coord".to_string(),
                legs: sample_legs(),
                inputs: Some(serde_json::json!({"pr": 42})),
            },
        );
        let json = serde_json::to_string(&e).unwrap();
        // Legs must serialize in canonical (sorted) order regardless of
        // insertion order -- this is what makes two reads of an
        // unchanged request byte-comparable.
        let a_at = json.find("reviewer-a").expect("leg a present");
        let b_at = json.find("reviewer-b").expect("leg b present");
        assert!(a_at < b_at, "legs must serialize in sorted order");

        let back: Event = serde_json::from_str(&json).unwrap();
        match back.payload {
            EventPayload::RequestCreated { legs, inputs, .. } => {
                assert_eq!(legs.len(), 2);
                assert_eq!(legs["reviewer-a"].role, "correctness");
                assert_eq!(inputs.unwrap()["pr"], 42);
            }
            other => panic!("expected RequestCreated, got {:?}", other),
        }
    }

    #[test]
    fn request_created_omits_absent_inputs() {
        let e = request_event(
            1,
            EventPayload::RequestCreated {
                request_id: "r1".to_string(),
                requested_by: "coord".to_string(),
                coordinator_of_record: "coord".to_string(),
                legs: BTreeMap::new(),
                inputs: None,
            },
        );
        let val: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert!(
            val["payload"].get("inputs").is_none(),
            "absent shared inputs must be omitted so pre-feature logs round-trip"
        );
    }

    #[test]
    fn request_leg_result_records_its_source() {
        for (source, wire) in [
            (LegResultSource::Promoted, "promoted"),
            (LegResultSource::Explicit, "explicit"),
        ] {
            let e = request_event(
                2,
                EventPayload::RequestLegResult {
                    request_id: "r1".to_string(),
                    leg_name: "reviewer-a".to_string(),
                    result: WorkflowResult {
                        status: TerminalOutcome::Failure,
                        summary: "found a bug".to_string(),
                        payload: Some(serde_json::json!({"count": 1})),
                    },
                    source,
                    issued_by: Some("child-1".to_string()),
                    final_state: None,
                    observed: None,
                },
            );
            let json = serde_json::to_string(&e).unwrap();
            let val: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(val["payload"]["source"], wire);
            // A resolved leg carrying a failure outcome is normal: the
            // outcome lives inside the result, not in the disposition.
            assert_eq!(val["payload"]["result"]["status"], "failure");

            let back: Event = serde_json::from_str(&json).unwrap();
            match back.payload {
                EventPayload::RequestLegResult { source: s, .. } => assert_eq!(s, source),
                other => panic!("expected RequestLegResult, got {:?}", other),
            }
        }
    }

    #[test]
    fn request_leg_result_round_trips_its_stamp_and_reads_an_old_line_as_unstamped() {
        let stamp = LegStamp::observed(Some("sess-b"), None);
        let e = request_event(
            2,
            EventPayload::RequestLegResult {
                request_id: "r1".to_string(),
                leg_name: "reviewer-a".to_string(),
                result: WorkflowResult {
                    status: TerminalOutcome::Success,
                    summary: "done".to_string(),
                    payload: None,
                },
                source: LegResultSource::Promoted,
                issued_by: Some("someone-else".to_string()),
                final_state: Some("done".to_string()),
                observed: Some(stamp.clone()),
            },
        );
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            val["payload"]["observed"],
            serde_json::json!({"harness_id": "sess-b", "anchor": "unknown", "label": "observed"})
        );
        match serde_json::from_str::<Event>(&json).unwrap().payload {
            EventPayload::RequestLegResult { observed, .. } => assert_eq!(observed, Some(stamp)),
            other => panic!("expected RequestLegResult, got {other:?}"),
        }

        // A line written before the field existed has no stamp at all.
        let old = r#"{"seq":2,"timestamp":"2026-01-01T00:00:00Z","type":"request.leg_result","payload":{"request_id":"r1","leg_name":"reviewer-a","result":{"status":"success","summary":"done"},"source":"promoted","final_state":"done"}}"#;
        match serde_json::from_str::<Event>(old).unwrap().payload {
            EventPayload::RequestLegResult { observed, .. } => assert_eq!(observed, None),
            other => panic!("expected RequestLegResult, got {other:?}"),
        }
    }

    #[test]
    fn request_leg_bound_round_trips_its_stamp_and_reads_an_old_line_as_unstamped() {
        let stamp = LegStamp::observed(Some("sess-a"), Some("anchor-sess-a"));
        let e = request_event(
            2,
            EventPayload::RequestLegBound {
                request_id: "r1".to_string(),
                leg_name: "reviewer-a".to_string(),
                child_session_id: "a".to_string(),
                dispatch_epoch: None,
                issued_by: Some("someone-else".to_string()),
                attach: Some(LegAttach::SelfAttached),
                template: None,
                observed: Some(stamp.clone()),
            },
        );
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            val["payload"]["observed"],
            serde_json::json!({"harness_id": "sess-a", "anchor": "anchor-sess-a", "label": "observed"})
        );
        match serde_json::from_str::<Event>(&json).unwrap().payload {
            EventPayload::RequestLegBound { observed, .. } => assert_eq!(observed, Some(stamp)),
            other => panic!("expected RequestLegBound, got {other:?}"),
        }

        // A bind written before the field existed has no stamp at all.
        let old = r#"{"seq":2,"timestamp":"2026-01-01T00:00:00Z","type":"request.leg_bound","payload":{"request_id":"r1","leg_name":"reviewer-a","child_session_id":"a","attach":"self"}}"#;
        match serde_json::from_str::<Event>(old).unwrap().payload {
            EventPayload::RequestLegBound { observed, .. } => assert_eq!(observed, None),
            other => panic!("expected RequestLegBound, got {other:?}"),
        }
    }

    #[test]
    fn request_leg_progress_round_trips_ordered_content() {
        let mut content = BTreeMap::new();
        content.insert("step".to_string(), serde_json::json!("parsed"));
        content.insert("files".to_string(), serde_json::json!(3));
        let e = request_event(
            3,
            EventPayload::RequestLegProgress {
                request_id: "r1".to_string(),
                leg_name: "reviewer-a".to_string(),
                content,
                issued_by: None,
            },
        );
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            json.find("files").unwrap() < json.find("step").unwrap(),
            "progress content must serialize in sorted key order"
        );
        let back: Event = serde_json::from_str(&json).unwrap();
        match back.payload {
            EventPayload::RequestLegProgress { content, .. } => {
                assert_eq!(content["files"], 3);
                assert_eq!(content["step"], "parsed");
            }
            other => panic!("expected RequestLegProgress, got {:?}", other),
        }
    }

    #[test]
    fn request_closed_round_trips_every_disposition() {
        for (disposition, wire) in [
            (CloseDisposition::AllResolved, "all_resolved"),
            (
                CloseDisposition::ClosedWithAbandonedLegs,
                "closed_with_abandoned_legs",
            ),
            (CloseDisposition::RequestAbandoned, "request_abandoned"),
        ] {
            let e = request_event(
                4,
                EventPayload::RequestClosed {
                    request_id: "r1".to_string(),
                    disposition,
                    issued_by: None,
                },
            );
            let json = serde_json::to_string(&e).unwrap();
            let val: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(val["payload"]["disposition"], wire);
            let back: Event = serde_json::from_str(&json).unwrap();
            match back.payload {
                EventPayload::RequestClosed { disposition: d, .. } => assert_eq!(d, disposition),
                other => panic!("expected RequestClosed, got {:?}", other),
            }
        }
    }

    #[test]
    fn request_leg_bound_and_abandoned_round_trip() {
        let bound = request_event(
            5,
            EventPayload::RequestLegBound {
                request_id: "r1".to_string(),
                leg_name: "reviewer-a".to_string(),
                child_session_id: "parent.reviewer-a".to_string(),
                dispatch_epoch: Some(2),
                issued_by: Some("coord".to_string()),
                attach: None,
                template: None,
                observed: None,
            },
        );
        let back: Event = serde_json::from_str(&serde_json::to_string(&bound).unwrap()).unwrap();
        match back.payload {
            EventPayload::RequestLegBound {
                child_session_id,
                dispatch_epoch,
                issued_by,
                ..
            } => {
                assert_eq!(child_session_id, "parent.reviewer-a");
                assert_eq!(dispatch_epoch, Some(2));
                assert_eq!(issued_by.as_deref(), Some("coord"));
            }
            other => panic!("expected RequestLegBound, got {:?}", other),
        }

        let abandoned = request_event(
            6,
            EventPayload::RequestLegAbandoned {
                request_id: "r1".to_string(),
                leg_name: "reviewer-a".to_string(),
                rationale: "no movement in an hour".to_string(),
                issued_by: Some("coord".to_string()),
            },
        );
        let back: Event =
            serde_json::from_str(&serde_json::to_string(&abandoned).unwrap()).unwrap();
        match back.payload {
            EventPayload::RequestLegAbandoned { rationale, .. } => {
                assert_eq!(rationale, "no movement in an hour");
            }
            other => panic!("expected RequestLegAbandoned, got {:?}", other),
        }
    }

    #[test]
    fn unrecognized_request_namespace_type_falls_through_to_unknown() {
        // Forward compatibility: a future koto may add
        // `request.leg_reassigned`. This build must degrade to Unknown
        // rather than failing the whole log read, which is what keeps
        // an older build able to read a newer log.
        let raw = r#"{"seq":7,"timestamp":"2026-07-30T00:00:00Z","type":"request.leg_reassigned","payload":{"request_id":"r1","leg_name":"a"}}"#;
        let e: Event = serde_json::from_str(raw).unwrap();
        match &e.payload {
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } => {
                assert_eq!(type_name, "request.leg_reassigned");
                assert_eq!(raw_payload["leg_name"], "a");
            }
            other => panic!("expected Unknown, got {:?}", other),
        }
        // And the original type string survives re-serialization.
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["type"], "request.leg_reassigned");
    }

    #[test]
    fn additive_variants_do_not_move_the_schema_version() {
        // Bumping the constant would make every new log unreadable to an
        // older koto at the header line, converting graceful degradation
        // into a hard error. The request family is additive and rides the
        // Unknown fallthrough instead, and so does `instructions_delivered`:
        // neither is a required event type, so neither meets the bump
        // condition the constant's own doc comment states.
        assert_eq!(CURRENT_SCHEMA_VERSION, 1);

        // Every additive variant added since the constant was pinned still
        // round-trips at version 1.
        for payload in [
            EventPayload::RequestClosed {
                request_id: "r1".to_string(),
                disposition: CloseDisposition::AllResolved,
                issued_by: None,
            },
            EventPayload::InstructionsDelivered {
                state: "implement".to_string(),
                details_included: None,
            },
        ] {
            let e = Event {
                seq: 1,
                timestamp: "2026-07-30T00:00:00Z".to_string(),
                event_type: payload.type_name().to_string(),
                payload,
                idempotency_hash: None,
            };
            let json = serde_json::to_string(&e).unwrap();
            let back: Event = serde_json::from_str(&json).unwrap();
            assert_eq!(back.payload, e.payload);
        }
    }

    #[test]
    fn instructions_delivered_round_trips_and_its_envelope_falls_through_to_unknown() {
        let e = Event {
            seq: 9,
            timestamp: "2026-08-16T00:00:00Z".to_string(),
            event_type: "instructions_delivered".to_string(),
            payload: EventPayload::InstructionsDelivered {
                state: "implement".to_string(),
                details_included: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();

        // The wire form is an ordinary envelope: nothing about it needs a
        // reader that knows the variant.
        assert_eq!(val["type"], "instructions_delivered");
        assert_eq!(val["payload"]["state"], "implement");

        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back.payload, e.payload);

        // An older build is this deserializer minus the
        // `"instructions_delivered"` arm, and the arm is selected on the
        // `type` string alone. Feeding the same envelope under a type string
        // no build knows exercises the path such a build would take: the
        // record lands in `Unknown` with its payload intact rather than
        // failing the log read.
        let as_older_build = json.replace("instructions_delivered", "some_future_event");
        let degraded: Event = serde_json::from_str(&as_older_build).unwrap();
        match &degraded.payload {
            EventPayload::Unknown {
                type_name,
                raw_payload,
            } => {
                assert_eq!(type_name, "some_future_event");
                assert_eq!(raw_payload["state"], "implement");
            }
            other => panic!("expected Unknown, got {:?}", other),
        }
    }

    #[test]
    fn child_completed_with_result_round_trips() {
        let e = Event {
            seq: 4,
            timestamp: "2026-06-07T00:00:00Z".to_string(),
            event_type: "child_completed".to_string(),
            payload: EventPayload::ChildCompleted {
                child_name: "parent.alpha".to_string(),
                task_name: "alpha".to_string(),
                outcome: TerminalOutcome::Success,
                final_state: "done".to_string(),
                result: Some(WorkflowResult {
                    status: TerminalOutcome::Success,
                    summary: "alpha done".to_string(),
                    payload: None,
                }),
                failure_reason: None,
                session_id: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        let back: Event = serde_json::from_str(&json).unwrap();
        match back.payload {
            EventPayload::ChildCompleted { result, .. } => {
                let r = result.expect("result must round-trip");
                assert_eq!(r.summary, "alpha done");
            }
            other => panic!("expected ChildCompleted, got {:?}", other),
        }
    }

    #[test]
    fn pre_feature_child_completed_without_result_deserializes_to_none() {
        // A parent log written before this feature carries no `result`
        // key; the additive serde-optional field must default to None.
        let json = r#"{"seq":2,"timestamp":"2026-01-01T00:00:00Z","type":"child_completed","payload":{"child_name":"p.a","task_name":"a","outcome":"success","final_state":"done"}}"#;
        let parsed: Event = serde_json::from_str(json).expect("pre-feature log must parse");
        match parsed.payload {
            EventPayload::ChildCompleted { result, .. } => {
                assert!(result.is_none(), "absent result must default to None");
            }
            other => panic!("expected ChildCompleted, got {:?}", other),
        }
    }

    // ===== The parent's child list (DESIGN-parent-child-list.md) =====

    #[test]
    fn child_registered_and_child_list_begun_round_trip() {
        let reg = EventPayload::ChildRegistered(ChildRegistered {
            session_id: "id-1".to_string(),
            name: "orch.a".to_string(),
            task_name: "a".to_string(),
            epoch: 2,
        });
        let begun = EventPayload::ChildListBegun(ChildListBegun {
            epoch: 0,
            source: "backfill".to_string(),
        });
        for (seq, payload) in [(1u64, reg), (2, begun)] {
            let line = serde_json::json!({
                "seq": seq, "timestamp": "2026-04-13T10:00:00Z",
                "type": payload.type_name(), "payload": serde_json::to_value(&payload).unwrap(),
            });
            let e: Event = serde_json::from_value(line).unwrap();
            assert_eq!(e.payload, payload);
        }
    }

    #[test]
    fn a_malformed_child_list_payload_degrades_to_unknown() {
        for type_name in [CHILD_REGISTERED, CHILD_LIST_BEGUN] {
            let line = serde_json::json!({
                "seq": 1, "timestamp": "2026-04-13T10:00:00Z",
                "type": type_name, "payload": {"epoch": "not a number"},
            });
            let e: Event = serde_json::from_value(line).unwrap();
            match e.payload {
                EventPayload::Unknown { type_name: t, .. } => assert_eq!(t, type_name),
                other => panic!("{:?}", other),
            }
        }
    }

    /// An older reader knows neither type string, which is the path every
    /// unrecognized type takes: it lands in `Unknown` and the log still
    /// reads.
    #[test]
    fn an_unrecognized_child_list_type_lands_in_unknown() {
        let line = r#"{"seq":3,"timestamp":"2026-04-13T10:00:00Z","type":"child_registered_v2","payload":{"session_id":"x","name":"o.a","task_name":"a","epoch":0}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        assert!(matches!(e.payload, EventPayload::Unknown { .. }));
    }

    #[test]
    fn child_completed_carries_an_optional_session_id() {
        let line = r#"{"seq":3,"timestamp":"2026-04-13T10:00:00Z","type":"child_completed","payload":{"child_name":"o.a","task_name":"a","outcome":"success","final_state":"done"}}"#;
        let e: Event = serde_json::from_str(line).unwrap();
        match &e.payload {
            EventPayload::ChildCompleted { session_id, .. } => assert_eq!(*session_id, None),
            other => panic!("{:?}", other),
        }
        let v = serde_json::to_value(&e.payload).unwrap();
        assert!(v.get("session_id").is_none(), "None is omitted: {}", v);
    }
}
