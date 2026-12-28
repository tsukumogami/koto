pub mod resolve;
pub mod retention;
pub mod session_env;
pub mod trust;
pub mod validate;

use serde::{Deserialize, Serialize};

use crate::decider::{ClassifierSetting, GlobalMode, SettingOrigin};

/// Top-level koto configuration.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct KotoConfig {
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub request_store: RequestStoreConfig,
    #[serde(default)]
    pub workflows: WorkflowsConfig,
    #[serde(default)]
    pub run_journal: RunJournalConfig,
    /// How long a finished hierarchy of sessions is kept, and when an
    /// anchor idles or goes stale. The values are kept as written and
    /// parsed where they are used (see [`retention`]), so a malformed one
    /// fails only the commands that judge retention, never a config load.
    #[serde(default, skip_serializing_if = "retention::RetentionConfig::is_empty")]
    pub retention: retention::RetentionConfig,
    /// Opt-in decider settings. Omitted from `koto config list` output
    /// when nothing is set, so configs without a `[decider]` table print
    /// exactly as before.
    #[serde(default, skip_serializing_if = "DeciderConfig::is_empty")]
    pub decider: DeciderConfig,
    /// How far koto may go with a classifier use. `resolve::load_config`
    /// puts the setting in effect here, whichever place it came from, so
    /// `koto config get`, `list` and `list --json` all show that one.
    #[serde(default, skip_serializing_if = "ClassifierConfig::is_empty")]
    pub classifier: ClassifierConfig,
    /// Where the secret settings came from, and every secret value a config
    /// file set, in any layer. Filled by `resolve::load_config`,
    /// never serialized; read by [`redaction_keys`].
    #[serde(skip)]
    pub secret_sources: SecretSources,
    /// Where each session setting came from, and what the environment
    /// layer couldn't use. Filled by `resolve::load_config`, never
    /// serialized; `koto config list` prints it beside the tables.
    #[serde(skip)]
    pub session_env: session_env::SessionEnv,
    /// Whether the working directory's project config file applied: absent,
    /// ignored because it isn't trusted or changed since it was, or trusted,
    /// with the keys it may not set. Filled by `resolve::load_config`, never
    /// serialized; `koto config list` and `koto session dir` print it.
    #[serde(skip)]
    pub project_config: trust::ProjectConfigState,
}

/// Provenance of koto's secret settings, for redaction.
///
/// Holds every secret value a config file set, from the user file and the
/// project file, including values koto doesn't use: one a later layer or an
/// environment variable replaced, and a project-file `decider.api_key`,
/// which is ignored. They are still credentials a command could print.
/// Never serialized, and its `Debug` prints setting names only.
#[derive(Clone, Default)]
pub struct SecretSources {
    /// The environment variable that supplied `session.cloud.access_key`
    /// (`KOTO_SESSION_CLOUD_ACCESS_KEY` or `AWS_ACCESS_KEY_ID`), if one did.
    pub access_key_env: Option<&'static str>,
    /// The environment variable that supplied `session.cloud.secret_key`
    /// (`KOTO_SESSION_CLOUD_SECRET_KEY` or `AWS_SECRET_ACCESS_KEY`), if one
    /// did.
    pub secret_key_env: Option<&'static str>,
    /// `(setting name, config-file value)` for each secret a config file
    /// set, in load order, without repeats.
    pub file_values: Vec<(&'static str, String)>,
}

impl std::fmt::Debug for SecretSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSources")
            .field("access_key_env", &self.access_key_env)
            .field("secret_key_env", &self.secret_key_env)
            .field(
                "file_values",
                &self.file_values.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// koto's own configured secrets as `(source, value)` pairs, for the tick's
/// known credentials (DESIGN-koto-failure-reporting.md, Decision 5).
///
/// Every value koto resolved for the decider key and the cloud access and
/// secret keys, then every value any config file set for them, whether or
/// not it won: one a later layer or an environment variable replaced, and a
/// project-file decider key the merge ignores. The source is the
/// environment variable when one supplied the value, otherwise the setting
/// name, which always contains a dot.
pub fn redaction_keys(config: &KotoConfig) -> Vec<(String, String)> {
    let mut keys = Vec::new();
    if let Some(v) = &config.decider.api_key {
        let source = match config.decider.api_key_origin {
            SettingOrigin::Env => resolve::ENV_DECIDER_API_KEY,
            _ => "decider.api_key",
        };
        keys.push((source.to_string(), v.clone()));
    }
    let src = &config.secret_sources;
    for (value, env_name, setting) in [
        (
            &config.session.cloud.access_key,
            src.access_key_env,
            "session.cloud.access_key",
        ),
        (
            &config.session.cloud.secret_key,
            src.secret_key_env,
            "session.cloud.secret_key",
        ),
    ] {
        if let Some(v) = value {
            let source = env_name.unwrap_or(setting);
            keys.push((source.to_string(), v.clone()));
            // A trimmed environment value is what koto uses; the value as
            // set is what a command that echoes the variable prints. The
            // redactor takes off closing line breaks, spaces and tabs by
            // itself, but not white space at the start, nor any other kind.
            if env_name.is_some() && v.trim() != v {
                keys.push((source.to_string(), v.trim().to_string()));
            }
        }
    }
    for (setting, v) in &src.file_values {
        keys.push((setting.to_string(), v.clone()));
    }
    keys
}

/// The `[decider]` table.
///
/// `mode`, `api_key`, `endpoint`, and `timeout_ms` hold the user-level
/// (global) values: user config, replaced by non-empty `KOTO_DECIDER`,
/// `KOTO_DECIDER_API_KEY`, and `KOTO_DECIDER_ENDPOINT`. A project config
/// contributes only its mode, which lands in `project_mode` and is never
/// serialized; its key, endpoint, and timeout are dropped at load (see
/// [`resolve::merge_decider`]).
///
/// Parsing is lenient: a wrong-typed value or unknown key never fails the
/// whole file. The bad value is treated as unset and a warning is kept in
/// `warnings`, which [`resolve::resolve_decider`] returns to the caller. The
/// one exception is a `mode` koto can't read, which counts as `off`.
///
/// `mode` and `project_mode` are what `koto config get decider.mode` shows.
/// What koto does with a classifier use comes from `env`, `user` and
/// `project`, which keep each place's old and new setting apart until
/// `resolve_decider` weighs them.
#[derive(Clone, Default, Serialize)]
pub struct DeciderConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
    /// Mode from project config, which can only lower what
    /// `koto config get decider.mode` shows.
    #[serde(skip)]
    pub project_mode: Option<String>,
    /// What the environment says about classifier uses.
    #[serde(skip)]
    pub(crate) env: ClassifierPlace,
    /// What the user's file says about them.
    #[serde(skip)]
    pub(crate) user: ClassifierPlace,
    /// What a trusted project file says about them.
    #[serde(skip)]
    pub(crate) project: ClassifierPlace,
    /// The file has a `mode` that isn't a string, or a `decider` that isn't a
    /// table, so its `mode` counts as `off`.
    #[serde(skip)]
    pub(crate) mode_unusable: bool,
    /// Layer `api_key` came from (`User` or `Env`; `Default` when unset).
    #[serde(skip)]
    pub api_key_origin: SettingOrigin,
    /// Layer `endpoint` came from (`User` or `Env`; `Default` when unset).
    #[serde(skip)]
    pub endpoint_origin: SettingOrigin,
    /// Problems found while loading, already labelled with their layer.
    /// Never contains a key value.
    #[serde(skip)]
    pub warnings: Vec<String>,
}

/// What one place (the environment, the user's file or a project file) says
/// about classifier uses.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ClassifierPlace {
    /// `KOTO_DECIDER` or `decider.mode`.
    pub(crate) old: Option<Said<GlobalMode>>,
    /// `KOTO_CLASSIFIER_STABILITY` or `classifier.stability`.
    pub(crate) new: Option<Said<ClassifierSetting>>,
}

/// A value one place gives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Said<T> {
    /// The value, or what one koto can't read counts as: `off` for the old
    /// setting, `none` for the new.
    pub(crate) value: T,
    /// Whether the place really says `value`, so a message may quote it.
    pub(crate) readable: bool,
}

impl<T> Said<T> {
    /// What a value koto can't read counts as.
    pub(crate) fn unreadable(counts_as: T) -> Self {
        Said {
            value: counts_as,
            readable: false,
        }
    }

    /// `parsed`, or `counts_as` for a value that didn't parse.
    pub(crate) fn parsed_or(parsed: Option<T>, counts_as: T) -> Self {
        parsed.map_or(Said::unreadable(counts_as), |value| Said {
            value,
            readable: true,
        })
    }
}

impl DeciderConfig {
    /// True when no user-visible field is set (used to keep `[decider]`
    /// out of `koto config list` output).
    pub fn is_empty(&self) -> bool {
        self.mode.is_none()
            && self.api_key.is_none()
            && self.endpoint.is_none()
            && self.timeout_ms.is_none()
    }
}

impl std::fmt::Debug for DeciderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeciderConfig")
            .field("mode", &self.mode)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field(
                "endpoint",
                &self
                    .endpoint
                    .as_deref()
                    .map(validate::display_decider_endpoint),
            )
            .field("timeout_ms", &self.timeout_ms)
            .field("project_mode", &self.project_mode)
            .field("env", &self.env)
            .field("user", &self.user)
            .field("project", &self.project)
            .field("mode_unusable", &self.mode_unusable)
            .field("api_key_origin", &self.api_key_origin)
            .field("endpoint_origin", &self.endpoint_origin)
            .field("warnings", &self.warnings)
            .finish()
    }
}

impl<'de> Deserialize<'de> for DeciderConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = toml::Value::deserialize(deserializer)?;
        Ok(DeciderConfig::from_toml_lenient(&raw))
    }
}

impl DeciderConfig {
    /// Build a `DeciderConfig` from a raw `[decider]` value, keeping every
    /// well-typed field and turning every problem into a warning. Warnings
    /// name the key and the expected type, never the value.
    pub fn from_toml_lenient(raw: &toml::Value) -> DeciderConfig {
        let mut out = DeciderConfig::default();
        let table = match raw.as_table() {
            Some(t) => t,
            None => {
                out.mode_unusable = true;
                out.warnings.push(
                    "decider must be a table, with mode one of off, shadow, auto; \
                     mode counts as off"
                        .to_string(),
                );
                return out;
            }
        };
        for (k, v) in table {
            match k.as_str() {
                "mode" | "api_key" | "endpoint" => match v.as_str() {
                    Some(s) => {
                        let s = Some(s.to_string());
                        match k.as_str() {
                            "mode" => out.mode = s,
                            "api_key" => out.api_key = s,
                            _ => out.endpoint = s,
                        }
                    }
                    None if k == "mode" => {
                        out.mode_unusable = true;
                        out.warnings.push(resolve::not_one_of(
                            "decider.mode",
                            resolve::OLD_MODES,
                            "off",
                        ));
                    }
                    None => out
                        .warnings
                        .push(format!("decider.{} must be a string; ignoring it", k)),
                },
                "timeout_ms" => match v.as_integer() {
                    Some(n) => out.timeout_ms = Some(n),
                    None => out
                        .warnings
                        .push("decider.timeout_ms must be an integer; ignoring it".to_string()),
                },
                other => out.warnings.push(format!(
                    "unknown key decider.{}; ignoring it",
                    sanitize_key_name(other)
                )),
            }
        }
        out
    }
}

/// The `[classifier]` table.
///
/// Parsing is as lenient as [`DeciderConfig`]'s: nothing in it fails the
/// whole file. A `stability` koto can't read counts as `none`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClassifierConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stability: Option<String>,
    /// The file has a `stability` that isn't a string, or a `classifier` that
    /// isn't a table.
    #[serde(skip)]
    pub(crate) unusable: bool,
    /// Problems found while parsing. Never contains a value.
    #[serde(skip)]
    pub(crate) warnings: Vec<String>,
}

impl ClassifierConfig {
    /// True when there is nothing to show.
    pub fn is_empty(&self) -> bool {
        self.stability.is_none()
    }
}

impl<'de> Deserialize<'de> for ClassifierConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = toml::Value::deserialize(deserializer)?;
        let mut out = ClassifierConfig::default();
        let names = ClassifierSetting::NAMES.join(", ");
        let Some(table) = raw.as_table() else {
            out.unusable = true;
            out.warnings.push(format!(
                "classifier must be a table, with stability one of {names}; \
                 stability counts as none"
            ));
            return Ok(out);
        };
        for (k, v) in table {
            match (k.as_str(), v.as_str()) {
                ("stability", Some(s)) => out.stability = Some(s.to_string()),
                ("stability", None) => {
                    out.unusable = true;
                    out.warnings
                        .push(resolve::not_one_of("classifier.stability", &names, "none"));
                }
                (other, _) => out.warnings.push(format!(
                    "unknown key classifier.{}; ignoring it",
                    sanitize_key_name(other)
                )),
            }
        }
        Ok(out)
    }
}

/// Keep an unknown key name printable and short in a warning.
fn sanitize_key_name(k: &str) -> String {
    let cleaned: String = k
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "<unprintable>".to_string()
    } else {
        cleaned
    }
}

/// Native Claude Code `/workflows` rendering configuration.
///
/// `native` controls whether koto sessions render in Claude Code's `/workflows`
/// screen. When true, a session driven inside a Claude Code session
/// self-discovers that session's workflows directory from the
/// `CLAUDE_CODE_SESSION_ID` environment variable and renders into it -- no
/// SessionStart hook or plugin required. **Defaults to true (on).** A session
/// with no discoverable Claude Code environment (fully headless) still renders
/// nothing, so the default path is untouched there. To opt out, set
/// `koto config set workflows.native false --user`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct WorkflowsConfig {
    #[serde(default = "default_native")]
    pub native: bool,
}

impl Default for WorkflowsConfig {
    fn default() -> Self {
        Self {
            native: default_native(),
        }
    }
}

fn default_native() -> bool {
    true
}

/// Request-store (coordinator/operator) configuration.
///
/// Carries the eight operator-tunable dimensions from Decision 4 of
/// DESIGN-koto-request-store, plus the two request-lifecycle bounds
/// from Decision 9 of DESIGN-request-lifecycle. Each field has a
/// built-in default and is independently overridable via TOML,
/// env-var, or (for `redelegation_cap`) a per-tick CLI flag on
/// `koto next`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RequestStoreConfig {
    #[serde(default = "default_stale_claim_timeout_seconds")]
    pub stale_claim_timeout_seconds: u64,
    /// How long after waking a requester a coordinator's tick wakes it
    /// again, when the requester's log has had no write since. Keep it above
    /// two minutes plus the time between two reads of a requester's script:
    /// a script that only reads context can leave the log without a write
    /// for that long (`crate::cli::context`), and a shorter time can wake
    /// the requester again while the script runs.
    #[serde(default = "default_stale_dispatch_timeout_seconds")]
    pub stale_dispatch_timeout_seconds: u64,
    #[serde(default = "default_redelegation_cap")]
    pub redelegation_cap: u32,
    #[serde(default = "default_coord_cursor_ttl_days")]
    pub coord_cursor_ttl_days: u32,
    #[serde(default = "default_terminal_index_compact_lines")]
    pub terminal_index_compact_lines: u64,
    #[serde(default = "default_compact_lock_timeout_seconds")]
    pub compact_lock_timeout_seconds: u64,
    #[serde(default = "default_directive_batch_size")]
    pub directive_batch_size: u32,
    #[serde(default = "default_respawn_generation_cap")]
    pub respawn_generation_cap: u32,
    /// Progress appends accepted on a single request leg before the
    /// store rejects further ones
    /// (DESIGN-request-lifecycle.md Decision 9).
    ///
    /// Operator-tunable because the right ceiling depends on how
    /// chatty an operator's delegates are; rejecting rather than
    /// truncating keeps the ordering guarantee intact.
    #[serde(default = "default_request_leg_append_cap")]
    pub request_leg_append_cap: u32,
    /// Legs a single request may declare at creation
    /// (DESIGN-request-lifecycle.md Decision 9).
    ///
    /// Load-bearing rather than hygiene: every append re-reads the
    /// whole request log under the exclusive lock, so an unbounded leg
    /// count would make append cost — and lock hold time — grow with
    /// the record.
    #[serde(default = "default_request_leg_cap")]
    pub request_leg_cap: u32,
    /// Reserved-but-ignored namespace for V1.1 recursion-cap promotion.
    /// V1 runtime caps are hard-coded in `src/engine/caps.rs`; values
    /// supplied under `[request_store.recursion]` are accepted by the
    /// parser but emit a warn-level log on `koto config get` and `koto
    /// next` startup so operators get a clear signal that the namespace
    /// is reserved.
    #[serde(default)]
    pub recursion: Option<toml::Value>,
}

impl Default for RequestStoreConfig {
    fn default() -> Self {
        Self {
            stale_claim_timeout_seconds: default_stale_claim_timeout_seconds(),
            stale_dispatch_timeout_seconds: default_stale_dispatch_timeout_seconds(),
            redelegation_cap: default_redelegation_cap(),
            coord_cursor_ttl_days: default_coord_cursor_ttl_days(),
            terminal_index_compact_lines: default_terminal_index_compact_lines(),
            compact_lock_timeout_seconds: default_compact_lock_timeout_seconds(),
            directive_batch_size: default_directive_batch_size(),
            respawn_generation_cap: default_respawn_generation_cap(),
            request_leg_append_cap: default_request_leg_append_cap(),
            request_leg_cap: default_request_leg_cap(),
            recursion: None,
        }
    }
}

fn default_stale_claim_timeout_seconds() -> u64 {
    600
}
fn default_stale_dispatch_timeout_seconds() -> u64 {
    600
}
fn default_redelegation_cap() -> u32 {
    3
}
fn default_coord_cursor_ttl_days() -> u32 {
    7
}
fn default_terminal_index_compact_lines() -> u64 {
    100_000
}
fn default_compact_lock_timeout_seconds() -> u64 {
    3600
}
fn default_directive_batch_size() -> u32 {
    50
}
fn default_respawn_generation_cap() -> u32 {
    2
}
fn default_request_leg_append_cap() -> u32 {
    256
}
fn default_request_leg_cap() -> u32 {
    256
}

/// The `[run_journal]` table: whether the run journal is written at all,
/// and its rotation and retention (`src/telemetry/rotate.rs`).
///
/// Rotation is off by default: with `rotate_bytes` at 0 the journal is
/// never moved, whatever its size. A non-zero bound makes the append that
/// finds the journal at or over that many bytes move it to the next
/// `_run_journal.NNNNNNNNNN.jsonl` name first. Rotated files older than
/// `retain_days` are removed at a later rotation unless a reader's position
/// file, refreshed within `reader_stale_days`, still needs them.
///
/// `enabled` is on by default. Set to `false`, koto writes no record to the
/// journal at all; nothing else about a session changes.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RunJournalConfig {
    #[serde(default = "default_run_journal_enabled")]
    pub enabled: bool,
    #[serde(default = "default_run_journal_rotate_bytes")]
    pub rotate_bytes: u64,
    #[serde(default = "default_run_journal_retain_days")]
    pub retain_days: u64,
    #[serde(default = "default_run_journal_reader_stale_days")]
    pub reader_stale_days: u64,
}

impl Default for RunJournalConfig {
    fn default() -> Self {
        Self {
            enabled: default_run_journal_enabled(),
            rotate_bytes: default_run_journal_rotate_bytes(),
            retain_days: default_run_journal_retain_days(),
            reader_stale_days: default_run_journal_reader_stale_days(),
        }
    }
}

fn default_run_journal_enabled() -> bool {
    true
}
fn default_run_journal_rotate_bytes() -> u64 {
    0
}
fn default_run_journal_retain_days() -> u64 {
    30
}
fn default_run_journal_reader_stale_days() -> u64 {
    90
}

/// Session-related configuration.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct SessionConfig {
    #[serde(default = "default_backend")]
    pub backend: String,
    #[serde(default)]
    pub cloud: CloudConfig,
}

/// Cloud storage configuration for session sync.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct CloudConfig {
    pub endpoint: Option<String>,
    pub bucket: Option<String>,
    pub region: Option<String>,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    /// Address the bucket path-style (`<endpoint>/<bucket>/<key>`) rather
    /// than as a virtual host (`<bucket>.<endpoint>/<key>`). An endpoint
    /// whose host is an IP address needs it, as does a self-hosted store
    /// that doesn't serve bucket subdomains. Unset means false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_style: Option<bool>,
    /// Once, how many days a migration marker whose target is present was
    /// kept before `koto session prune --migrated-from` could remove it. It
    /// no longer decides removal (the continues relation does); a prune run
    /// with it set reports it `ignored`. Unset means
    /// [`DEFAULT_MARKER_RETAIN_DAYS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker_retain_days: Option<u64>,
    /// How many seconds this host's koto processes share one check of a
    /// session against the bucket outside a tick (koto#439). A write from
    /// this host ends the window at once; a write from another host can go
    /// unseen for up to this long. 0 turns the sharing off. Unset means
    /// [`DEFAULT_CHECK_WINDOW_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_window_secs: Option<u64>,
}

/// The default of `session.cloud.marker_retain_days`.
pub const DEFAULT_MARKER_RETAIN_DAYS: u64 = 30;

/// The default of `session.cloud.check_window_secs`.
pub const DEFAULT_CHECK_WINDOW_SECS: u64 = 5;

impl CloudConfig {
    /// `session.cloud.marker_retain_days`, or its default.
    pub fn marker_retain_days(&self) -> u64 {
        self.marker_retain_days
            .unwrap_or(DEFAULT_MARKER_RETAIN_DAYS)
    }

    /// `session.cloud.check_window_secs`, or its default.
    pub fn check_window_secs(&self) -> u64 {
        self.check_window_secs.unwrap_or(DEFAULT_CHECK_WINDOW_SECS)
    }
}

fn default_backend() -> String {
    "local".to_string()
}

/// Dotted key paths supported by the config system.
/// Returns the value at a dotted key path from a resolved config.
pub fn get_value(config: &KotoConfig, key: &str) -> Option<String> {
    match key {
        "session.backend" => Some(config.session.backend.clone()),
        "session.cloud.endpoint" => config.session.cloud.endpoint.clone(),
        "session.cloud.bucket" => config.session.cloud.bucket.clone(),
        "session.cloud.region" => config.session.cloud.region.clone(),
        "session.cloud.access_key" => config.session.cloud.access_key.clone(),
        "session.cloud.secret_key" => config.session.cloud.secret_key.clone(),
        "session.cloud.path_style" => match config.session_env.invalid_for(key) {
            Some(bad) => Some(session_env::echo(bad.raw.as_deref(), config)),
            None => config.session.cloud.path_style.map(|b| b.to_string()),
        },
        "session.cloud.marker_retain_days" => {
            Some(config.session.cloud.marker_retain_days().to_string())
        }
        "session.cloud.check_window_secs" => match config.session_env.invalid_for(key) {
            Some(bad) => Some(session_env::echo(bad.raw.as_deref(), config)),
            None => Some(config.session.cloud.check_window_secs().to_string()),
        },
        "request_store.stale_claim_timeout_seconds" => {
            Some(config.request_store.stale_claim_timeout_seconds.to_string())
        }
        "request_store.stale_dispatch_timeout_seconds" => Some(
            config
                .request_store
                .stale_dispatch_timeout_seconds
                .to_string(),
        ),
        "request_store.redelegation_cap" => Some(config.request_store.redelegation_cap.to_string()),
        "request_store.coord_cursor_ttl_days" => {
            Some(config.request_store.coord_cursor_ttl_days.to_string())
        }
        "request_store.terminal_index_compact_lines" => Some(
            config
                .request_store
                .terminal_index_compact_lines
                .to_string(),
        ),
        "request_store.compact_lock_timeout_seconds" => Some(
            config
                .request_store
                .compact_lock_timeout_seconds
                .to_string(),
        ),
        "request_store.directive_batch_size" => {
            Some(config.request_store.directive_batch_size.to_string())
        }
        "request_store.respawn_generation_cap" => {
            Some(config.request_store.respawn_generation_cap.to_string())
        }
        "request_store.request_leg_append_cap" => {
            Some(config.request_store.request_leg_append_cap.to_string())
        }
        "request_store.request_leg_cap" => Some(config.request_store.request_leg_cap.to_string()),
        "workflows.native" => Some(config.workflows.native.to_string()),
        "run_journal.enabled" => Some(config.run_journal.enabled.to_string()),
        "run_journal.rotate_bytes" => Some(config.run_journal.rotate_bytes.to_string()),
        "run_journal.retain_days" => Some(config.run_journal.retain_days.to_string()),
        "run_journal.reader_stale_days" => Some(config.run_journal.reader_stale_days.to_string()),
        "retention.keep" | "retention.idle_period" | "retention.stale_after" => {
            Some(config.retention.effective(key)?.to_string())
        }
        // The effective mode (global minimum project), shown only when a
        // mode is configured somewhere.
        "decider.mode" => {
            if config.decider.mode.is_none() && config.decider.project_mode.is_none() {
                None
            } else {
                let (settings, _) = resolve::resolve_decider(&config.decider);
                Some(settings.mode().as_str().to_string())
            }
        }
        // Never the key itself.
        "decider.api_key" => config.decider.api_key.as_ref().map(|_| "<set>".to_string()),
        "decider.endpoint" => config
            .decider
            .endpoint
            .as_deref()
            .map(validate::display_decider_endpoint),
        "decider.timeout_ms" => config.decider.timeout_ms.map(|n| n.to_string()),
        // The setting in effect, once `load_config` has worked it out.
        "classifier.stability" => config.classifier.stability.clone(),
        _ => None,
    }
}

/// Set a value at a dotted key path in a TOML table.
/// Returns an error if the key is not recognized.
pub fn set_value_in_toml(doc: &mut toml::Value, key: &str, value: &str) -> Result<(), String> {
    let table = doc.as_table_mut().ok_or("config is not a TOML table")?;

    match key {
        "session.backend" => {
            let session = table
                .entry("session")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let session_table = session.as_table_mut().ok_or("session is not a table")?;
            session_table.insert(
                "backend".to_string(),
                toml::Value::String(value.to_string()),
            );
        }
        "session.cloud.endpoint"
        | "session.cloud.bucket"
        | "session.cloud.region"
        | "session.cloud.access_key"
        | "session.cloud.secret_key" => {
            let field = key.strip_prefix("session.cloud.").unwrap();
            let session = table
                .entry("session")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let session_table = session.as_table_mut().ok_or("session is not a table")?;
            let cloud = session_table
                .entry("cloud")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let cloud_table = cloud.as_table_mut().ok_or("cloud is not a table")?;
            cloud_table.insert(field.to_string(), toml::Value::String(value.to_string()));
        }
        "session.cloud.path_style" => {
            let parsed: bool = value
                .parse()
                .map_err(|_| format!("value for {} must be true or false", key))?;
            let session = table
                .entry("session")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let session_table = session.as_table_mut().ok_or("session is not a table")?;
            let cloud = session_table
                .entry("cloud")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let cloud_table = cloud.as_table_mut().ok_or("cloud is not a table")?;
            cloud_table.insert("path_style".to_string(), toml::Value::Boolean(parsed));
        }
        "session.cloud.marker_retain_days" | "session.cloud.check_window_secs" => {
            let parsed: i64 = value
                .parse()
                .map_err(|e| format!("value for {} must parse as an integer: {}", key, e))?;
            if parsed < 0 {
                return Err(format!(
                    "value for {} must be non-negative (got {})",
                    key, parsed
                ));
            }
            let session = table
                .entry("session")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let session_table = session.as_table_mut().ok_or("session is not a table")?;
            let cloud = session_table
                .entry("cloud")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let cloud_table = cloud.as_table_mut().ok_or("cloud is not a table")?;
            cloud_table.insert(
                key.strip_prefix("session.cloud.").unwrap().to_string(),
                toml::Value::Integer(parsed),
            );
        }
        "request_store.stale_claim_timeout_seconds"
        | "request_store.stale_dispatch_timeout_seconds"
        | "request_store.coord_cursor_ttl_days"
        | "request_store.terminal_index_compact_lines"
        | "request_store.compact_lock_timeout_seconds"
        | "request_store.directive_batch_size"
        | "request_store.respawn_generation_cap"
        | "request_store.request_leg_append_cap"
        | "request_store.request_leg_cap"
        | "request_store.redelegation_cap" => {
            let field = key.strip_prefix("request_store.").unwrap();
            let parsed: i64 = value
                .parse()
                .map_err(|e| format!("value for {} must parse as an integer: {}", key, e))?;
            if parsed < 0 {
                return Err(format!(
                    "value for {} must be non-negative (got {})",
                    key, parsed
                ));
            }
            let rs = table
                .entry("request_store")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let rs_table = rs.as_table_mut().ok_or("request_store is not a table")?;
            rs_table.insert(field.to_string(), toml::Value::Integer(parsed));
        }
        "run_journal.enabled" => {
            let parsed: bool = value
                .parse()
                .map_err(|_| format!("value for {} must be true or false (got {})", key, value))?;
            let rj = table
                .entry("run_journal")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let rj_table = rj.as_table_mut().ok_or("run_journal is not a table")?;
            rj_table.insert("enabled".to_string(), toml::Value::Boolean(parsed));
        }
        "run_journal.rotate_bytes"
        | "run_journal.retain_days"
        | "run_journal.reader_stale_days" => {
            let field = key.strip_prefix("run_journal.").unwrap();
            let parsed: i64 = value
                .parse()
                .map_err(|e| format!("value for {} must parse as an integer: {}", key, e))?;
            if parsed < 0 {
                return Err(format!(
                    "value for {} must be non-negative (got {})",
                    key, parsed
                ));
            }
            let rj = table
                .entry("run_journal")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let rj_table = rj.as_table_mut().ok_or("run_journal is not a table")?;
            rj_table.insert(field.to_string(), toml::Value::Integer(parsed));
        }
        "retention.keep" | "retention.idle_period" | "retention.stale_after" => {
            let field = key.strip_prefix("retention.").unwrap();
            retention::check_value(key, value)?;
            let rt = table
                .entry("retention")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let rt_table = rt.as_table_mut().ok_or("retention is not a table")?;
            rt_table.insert(
                field.to_string(),
                toml::Value::String(value.trim().to_string()),
            );
        }
        k if k.starts_with("request_store.recursion.") => {
            // The recursion namespace is reserved-but-ignored at V1
            // (the runtime caps are hard-coded in src/engine/caps.rs).
            // We still let operators write under it so they can stage
            // intended values for the V1.1 promotion. Values are
            // parsed as integers when they look like integers, falling
            // back to a string write otherwise; the resolver emits a
            // warn-level log on read.
            let field = k.strip_prefix("request_store.recursion.").unwrap();
            if field.is_empty() || field.contains('.') {
                return Err(format!("unknown config key: {}", key));
            }
            let toml_value = match value.parse::<i64>() {
                Ok(n) => toml::Value::Integer(n),
                Err(_) => toml::Value::String(value.to_string()),
            };
            let rs = table
                .entry("request_store")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let rs_table = rs.as_table_mut().ok_or("request_store is not a table")?;
            let recursion = rs_table
                .entry("recursion")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let recursion_table = recursion
                .as_table_mut()
                .ok_or("request_store.recursion is not a table")?;
            recursion_table.insert(field.to_string(), toml_value);
        }
        "workflows.native" => {
            let parsed: bool = value
                .parse()
                .map_err(|_| format!("value for {} must be true or false", key))?;
            let workflows = table
                .entry("workflows")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let workflows_table = workflows.as_table_mut().ok_or("workflows is not a table")?;
            workflows_table.insert("native".to_string(), toml::Value::Boolean(parsed));
        }
        "decider.mode" | "decider.api_key" | "decider.endpoint" | "decider.timeout_ms" => {
            let field = key.strip_prefix("decider.").unwrap();
            let toml_value = match field {
                "mode" => toml::Value::String(validate::validate_decider_mode_value(value)?.into()),
                "api_key" => {
                    validate::validate_decider_api_key_value(value)?;
                    toml::Value::String(value.to_string())
                }
                "endpoint" => {
                    validate::validate_decider_endpoint_value(value)?;
                    toml::Value::String(value.trim().to_string())
                }
                _ => toml::Value::Integer(validate::validate_decider_timeout_value(value)?),
            };
            let decider = table
                .entry("decider")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let decider_table = decider.as_table_mut().ok_or("decider is not a table")?;
            decider_table.insert(field.to_string(), toml_value);
        }
        "classifier.stability" => {
            let setting = validate::validate_classifier_stability_value(value)?;
            let classifier = table
                .entry("classifier")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let classifier_table = classifier
                .as_table_mut()
                .ok_or("classifier is not a table")?;
            classifier_table.insert(
                "stability".to_string(),
                toml::Value::String(setting.to_string()),
            );
        }
        "machine.name" => {
            crate::session::version::validate_machine_name(value)
                .map_err(|rule| format!("invalid machine.name: {}", rule))?;
            let machine = table
                .entry("machine")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            let machine_table = machine.as_table_mut().ok_or("machine is not a table")?;
            machine_table.insert("name".to_string(), toml::Value::String(value.to_string()));
        }
        _ => return Err(format!("unknown config key: {}", key)),
    }
    Ok(())
}

/// Remove a value at a dotted key path from a TOML table.
/// Returns true if the key was present and removed.
pub fn unset_value_in_toml(doc: &mut toml::Value, key: &str) -> Result<bool, String> {
    let table = doc.as_table_mut().ok_or("config is not a TOML table")?;

    match key {
        "session.backend" => {
            if let Some(session) = table.get_mut("session") {
                if let Some(t) = session.as_table_mut() {
                    return Ok(t.remove("backend").is_some());
                }
            }
            Ok(false)
        }
        "session.cloud.endpoint"
        | "session.cloud.bucket"
        | "session.cloud.region"
        | "session.cloud.access_key"
        | "session.cloud.secret_key"
        | "session.cloud.path_style"
        | "session.cloud.marker_retain_days"
        | "session.cloud.check_window_secs" => {
            let field = key.strip_prefix("session.cloud.").unwrap();
            if let Some(session) = table.get_mut("session") {
                if let Some(st) = session.as_table_mut() {
                    if let Some(cloud) = st.get_mut("cloud") {
                        if let Some(ct) = cloud.as_table_mut() {
                            return Ok(ct.remove(field).is_some());
                        }
                    }
                }
            }
            Ok(false)
        }
        "request_store.stale_claim_timeout_seconds"
        | "request_store.stale_dispatch_timeout_seconds"
        | "request_store.coord_cursor_ttl_days"
        | "request_store.terminal_index_compact_lines"
        | "request_store.compact_lock_timeout_seconds"
        | "request_store.directive_batch_size"
        | "request_store.respawn_generation_cap"
        | "request_store.request_leg_append_cap"
        | "request_store.request_leg_cap"
        | "request_store.redelegation_cap" => {
            let field = key.strip_prefix("request_store.").unwrap();
            if let Some(rs) = table.get_mut("request_store") {
                if let Some(rs_table) = rs.as_table_mut() {
                    return Ok(rs_table.remove(field).is_some());
                }
            }
            Ok(false)
        }
        "run_journal.enabled"
        | "run_journal.rotate_bytes"
        | "run_journal.retain_days"
        | "run_journal.reader_stale_days" => {
            let field = key.strip_prefix("run_journal.").unwrap();
            if let Some(rj) = table.get_mut("run_journal") {
                if let Some(rj_table) = rj.as_table_mut() {
                    return Ok(rj_table.remove(field).is_some());
                }
            }
            Ok(false)
        }
        "retention.keep" | "retention.idle_period" | "retention.stale_after" => {
            let field = key.strip_prefix("retention.").unwrap();
            if let Some(rt) = table.get_mut("retention") {
                if let Some(t) = rt.as_table_mut() {
                    return Ok(t.remove(field).is_some());
                }
            }
            Ok(false)
        }
        k if k.starts_with("request_store.recursion.") => {
            let field = k.strip_prefix("request_store.recursion.").unwrap();
            if field.is_empty() || field.contains('.') {
                return Err(format!("unknown config key: {}", key));
            }
            if let Some(rs) = table.get_mut("request_store") {
                if let Some(rs_table) = rs.as_table_mut() {
                    if let Some(recursion) = rs_table.get_mut("recursion") {
                        if let Some(recursion_table) = recursion.as_table_mut() {
                            return Ok(recursion_table.remove(field).is_some());
                        }
                    }
                }
            }
            Ok(false)
        }
        "workflows.native" => {
            if let Some(workflows) = table.get_mut("workflows") {
                if let Some(t) = workflows.as_table_mut() {
                    return Ok(t.remove("native").is_some());
                }
            }
            Ok(false)
        }
        "decider.mode" | "decider.api_key" | "decider.endpoint" | "decider.timeout_ms" => {
            let field = key.strip_prefix("decider.").unwrap();
            if let Some(decider) = table.get_mut("decider") {
                if let Some(t) = decider.as_table_mut() {
                    return Ok(t.remove(field).is_some());
                }
            }
            Ok(false)
        }
        "classifier.stability" => {
            if let Some(classifier) = table.get_mut("classifier") {
                if let Some(t) = classifier.as_table_mut() {
                    return Ok(t.remove("stability").is_some());
                }
            }
            Ok(false)
        }
        "machine.name" => {
            if let Some(machine) = table.get_mut("machine") {
                if let Some(t) = machine.as_table_mut() {
                    return Ok(t.remove("name").is_some());
                }
            }
            Ok(false)
        }
        _ => Err(format!("unknown config key: {}", key)),
    }
}

/// All valid config key paths.
pub const ALL_KEYS: &[&str] = &[
    "session.backend",
    "session.cloud.endpoint",
    "session.cloud.bucket",
    "session.cloud.region",
    "session.cloud.access_key",
    "session.cloud.secret_key",
    "session.cloud.path_style",
    "session.cloud.marker_retain_days",
    "session.cloud.check_window_secs",
    "request_store.stale_claim_timeout_seconds",
    "request_store.stale_dispatch_timeout_seconds",
    "request_store.redelegation_cap",
    "request_store.coord_cursor_ttl_days",
    "request_store.terminal_index_compact_lines",
    "request_store.compact_lock_timeout_seconds",
    "request_store.directive_batch_size",
    "request_store.respawn_generation_cap",
    "request_store.request_leg_append_cap",
    "request_store.request_leg_cap",
    "workflows.native",
    "run_journal.enabled",
    "run_journal.rotate_bytes",
    "run_journal.retain_days",
    "run_journal.reader_stale_days",
    "retention.keep",
    "retention.idle_period",
    "retention.stale_after",
    "decider.mode",
    "decider.api_key",
    "decider.endpoint",
    "decider.timeout_ms",
    "classifier.stability",
    "machine.name",
];

/// Produce a redacted copy of the config for display.
/// Credential values are replaced with "<set>" if present.
pub fn redact(config: &KotoConfig) -> KotoConfig {
    let mut redacted = config.clone();
    if redacted.session.cloud.access_key.is_some() {
        redacted.session.cloud.access_key = Some("<set>".to_string());
    }
    if redacted.session.cloud.secret_key.is_some() {
        redacted.session.cloud.secret_key = Some("<set>".to_string());
    }
    if redacted.decider.api_key.is_some() {
        redacted.decider.api_key = Some("<set>".to_string());
    }
    if let Some(endpoint) = redacted.decider.endpoint.as_deref() {
        redacted.decider.endpoint = Some(validate::display_decider_endpoint(endpoint));
    }
    redacted
}

/// Emit a warn-level log to stderr if the `[request_store.recursion]`
/// table is populated in the resolved config. Called from `koto config
/// get` and `koto next` startup. Silent when the namespace is absent.
pub fn warn_if_request_store_recursion_reserved(config: &KotoConfig) {
    if config.request_store.recursion.is_some() {
        eprintln!(
            "warning: [request_store.recursion] is a reserved-but-ignored namespace at V1; \
             values supplied here have no effect (runtime recursion caps are hard-coded). \
             The table is pre-staked for future operator-tunable promotion."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = KotoConfig::default();
        // Default backend is empty string from Default trait (not the serde default).
        // The serde default only applies during deserialization.
        assert_eq!(config.session.backend, "");
        assert!(config.session.cloud.endpoint.is_none());
    }

    #[test]
    fn test_request_store_config_defaults() {
        let rs = RequestStoreConfig::default();
        assert_eq!(rs.stale_claim_timeout_seconds, 600);
        assert_eq!(rs.stale_dispatch_timeout_seconds, 600);
        assert_eq!(rs.redelegation_cap, 3);
        assert_eq!(rs.coord_cursor_ttl_days, 7);
        assert_eq!(rs.terminal_index_compact_lines, 100_000);
        assert_eq!(rs.compact_lock_timeout_seconds, 3600);
        assert_eq!(rs.directive_batch_size, 50);
        assert_eq!(rs.respawn_generation_cap, 2);
        assert_eq!(rs.request_leg_append_cap, 256);
        assert_eq!(rs.request_leg_cap, 256);
        assert!(rs.recursion.is_none());
    }

    #[test]
    fn test_request_store_config_partial_toml_uses_defaults() {
        let toml_str = "[request_store]\nredelegation_cap = 5\n";
        let cfg: KotoConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.request_store.redelegation_cap, 5);
        // Other dimensions stay at their built-in defaults.
        assert_eq!(cfg.request_store.stale_claim_timeout_seconds, 600);
        assert_eq!(cfg.request_store.directive_batch_size, 50);
    }

    #[test]
    fn test_request_store_recursion_table_parses_without_error() {
        let toml_str = "[request_store.recursion]\nmax_depth_soft = 7\nmax_depth_hard = 20\n";
        let cfg: KotoConfig = toml::from_str(toml_str).unwrap();
        assert!(cfg.request_store.recursion.is_some());
    }

    #[test]
    fn test_get_value() {
        let mut config = KotoConfig::default();
        config.session.backend = "cloud".to_string();
        config.session.cloud.bucket = Some("my-bucket".to_string());

        assert_eq!(
            get_value(&config, "session.backend"),
            Some("cloud".to_string())
        );
        assert_eq!(
            get_value(&config, "session.cloud.bucket"),
            Some("my-bucket".to_string())
        );
        assert_eq!(get_value(&config, "session.cloud.endpoint"), None);
        assert_eq!(get_value(&config, "nonexistent"), None);
    }

    #[test]
    fn test_set_value_in_toml() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "session.backend", "cloud").unwrap();
        set_value_in_toml(&mut doc, "session.cloud.bucket", "my-bucket").unwrap();

        let config: KotoConfig = doc.try_into().unwrap();
        assert_eq!(config.session.backend, "cloud");
        assert_eq!(config.session.cloud.bucket, Some("my-bucket".to_string()));
    }

    #[test]
    fn test_set_value_unknown_key() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let result = set_value_in_toml(&mut doc, "nonexistent.key", "value");
        assert!(result.is_err());
    }

    #[test]
    fn test_unset_value_in_toml() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "session.backend", "cloud").unwrap();
        let removed = unset_value_in_toml(&mut doc, "session.backend").unwrap();
        assert!(removed);

        // Removing again returns false.
        let removed = unset_value_in_toml(&mut doc, "session.backend").unwrap();
        assert!(!removed);
    }

    #[test]
    fn test_redact() {
        let mut config = KotoConfig::default();
        config.session.cloud.access_key = Some("AKIAIOSFODNN7EXAMPLE".to_string());
        config.session.cloud.secret_key = Some("secret123".to_string());

        let redacted = redact(&config);
        assert_eq!(redacted.session.cloud.access_key, Some("<set>".to_string()));
        assert_eq!(redacted.session.cloud.secret_key, Some("<set>".to_string()));
    }

    #[test]
    fn test_redact_unset_credentials() {
        let config = KotoConfig::default();
        let redacted = redact(&config);
        assert!(redacted.session.cloud.access_key.is_none());
        assert!(redacted.session.cloud.secret_key.is_none());
    }

    // -----------------------------------------------------------------------
    // request_store.* set/unset coverage (Fix 4)
    // -----------------------------------------------------------------------

    #[test]
    fn test_set_value_request_store_redelegation_cap() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.redelegation_cap", "5").unwrap();
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(cfg.request_store.redelegation_cap, 5);
    }

    #[test]
    fn test_set_value_request_store_all_top_level_dimensions() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(
            &mut doc,
            "request_store.stale_claim_timeout_seconds",
            "1200",
        )
        .unwrap();
        set_value_in_toml(
            &mut doc,
            "request_store.stale_dispatch_timeout_seconds",
            "900",
        )
        .unwrap();
        set_value_in_toml(&mut doc, "request_store.coord_cursor_ttl_days", "14").unwrap();
        set_value_in_toml(
            &mut doc,
            "request_store.terminal_index_compact_lines",
            "50000",
        )
        .unwrap();
        set_value_in_toml(
            &mut doc,
            "request_store.compact_lock_timeout_seconds",
            "7200",
        )
        .unwrap();
        set_value_in_toml(&mut doc, "request_store.directive_batch_size", "100").unwrap();
        set_value_in_toml(&mut doc, "request_store.respawn_generation_cap", "3").unwrap();
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(cfg.request_store.stale_claim_timeout_seconds, 1200);
        assert_eq!(cfg.request_store.stale_dispatch_timeout_seconds, 900);
        assert_eq!(cfg.request_store.coord_cursor_ttl_days, 14);
        assert_eq!(cfg.request_store.terminal_index_compact_lines, 50_000);
        assert_eq!(cfg.request_store.compact_lock_timeout_seconds, 7200);
        assert_eq!(cfg.request_store.directive_batch_size, 100);
        assert_eq!(cfg.request_store.respawn_generation_cap, 3);
    }

    #[test]
    fn test_set_value_request_store_request_lifecycle_bounds() {
        // The two DESIGN-request-lifecycle Decision 9 bounds ride the
        // existing `[request_store]` table rather than a new one.
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.request_leg_append_cap", "64").unwrap();
        set_value_in_toml(&mut doc, "request_store.request_leg_cap", "8").unwrap();
        let cfg: KotoConfig = doc.clone().try_into().unwrap();
        assert_eq!(cfg.request_store.request_leg_append_cap, 64);
        assert_eq!(cfg.request_store.request_leg_cap, 8);

        assert_eq!(
            get_value(&cfg, "request_store.request_leg_append_cap"),
            Some("64".to_string())
        );
        assert_eq!(
            get_value(&cfg, "request_store.request_leg_cap"),
            Some("8".to_string())
        );

        assert!(unset_value_in_toml(&mut doc, "request_store.request_leg_cap").unwrap());
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(
            cfg.request_store.request_leg_cap, 256,
            "back to the default"
        );
    }

    #[test]
    fn test_set_value_request_store_recursion_nested_namespace() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.recursion.max_depth", "10").unwrap();
        set_value_in_toml(&mut doc, "request_store.recursion.max_breadth", "20").unwrap();
        let cfg: KotoConfig = doc.try_into().unwrap();
        // The recursion table parses into Option<toml::Value> by Decision 4;
        // we assert it's present + carries the two keys.
        let recursion = cfg
            .request_store
            .recursion
            .as_ref()
            .expect("recursion table must parse");
        let recursion_table = recursion.as_table().expect("recursion is a table");
        assert_eq!(
            recursion_table
                .get("max_depth")
                .and_then(|v| v.as_integer()),
            Some(10)
        );
        assert_eq!(
            recursion_table
                .get("max_breadth")
                .and_then(|v| v.as_integer()),
            Some(20)
        );
    }

    #[test]
    fn test_set_value_request_store_rejects_non_integer() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "request_store.redelegation_cap", "five")
            .expect_err("string must reject");
        assert!(err.contains("must parse as an integer"));
    }

    #[test]
    fn test_set_value_request_store_rejects_negative() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "request_store.redelegation_cap", "-1")
            .expect_err("negative must reject");
        assert!(err.contains("non-negative"));
    }

    #[test]
    fn test_set_value_request_store_bogus_key_rejects() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "request_store.bogus", "5")
            .expect_err("unknown key must reject");
        assert!(err.contains("unknown config key"));
    }

    #[test]
    fn test_set_value_request_store_recursion_deep_nesting_rejects() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "request_store.recursion.a.b", "5")
            .expect_err("deeper nesting must reject");
        assert!(err.contains("unknown config key"));
    }

    #[test]
    fn test_get_value_request_store_after_set() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.redelegation_cap", "7").unwrap();
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(
            get_value(&cfg, "request_store.redelegation_cap"),
            Some("7".to_string())
        );
    }

    #[test]
    fn test_unset_value_request_store_round_trips() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.redelegation_cap", "5").unwrap();
        let removed = unset_value_in_toml(&mut doc, "request_store.redelegation_cap").unwrap();
        assert!(removed);
        let again = unset_value_in_toml(&mut doc, "request_store.redelegation_cap").unwrap();
        assert!(!again, "second unset returns false");
    }

    #[test]
    fn test_unset_value_request_store_recursion() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "request_store.recursion.max_depth", "10").unwrap();
        let removed = unset_value_in_toml(&mut doc, "request_store.recursion.max_depth").unwrap();
        assert!(removed);
    }

    // -----------------------------------------------------------------------
    // workflows.native opt-in coverage
    // -----------------------------------------------------------------------

    #[test]
    fn test_workflows_native_defaults_true() {
        let config = KotoConfig::default();
        assert!(config.workflows.native);
        assert_eq!(
            get_value(&config, "workflows.native"),
            Some("true".to_string())
        );
    }

    #[test]
    fn test_set_and_get_workflows_native() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "workflows.native", "true").unwrap();
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert!(cfg.workflows.native);
        assert_eq!(
            get_value(&cfg, "workflows.native"),
            Some("true".to_string())
        );
    }

    #[test]
    fn test_workflows_native_partial_toml_uses_defaults() {
        // A config that only sets request_store leaves workflows.native at its
        // default (on).
        let toml_str = "[request_store]\nredelegation_cap = 5\n";
        let cfg: KotoConfig = toml::from_str(toml_str).unwrap();
        assert!(cfg.workflows.native);
    }

    #[test]
    fn test_workflows_native_explicit_optout_parses() {
        // Opting out is an explicit `native = false`.
        let toml_str = "[workflows]\nnative = false\n";
        let cfg: KotoConfig = toml::from_str(toml_str).unwrap();
        assert!(!cfg.workflows.native);
        assert_eq!(
            get_value(&cfg, "workflows.native"),
            Some("false".to_string())
        );
    }

    #[test]
    fn test_set_workflows_native_rejects_non_bool() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "workflows.native", "yes")
            .expect_err("non-bool must reject");
        assert!(err.contains("must be true or false"));
    }

    #[test]
    fn test_unset_workflows_native_round_trips() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "workflows.native", "true").unwrap();
        assert!(unset_value_in_toml(&mut doc, "workflows.native").unwrap());
        assert!(!unset_value_in_toml(&mut doc, "workflows.native").unwrap());
    }

    // -----------------------------------------------------------------------
    // run_journal.* coverage
    // -----------------------------------------------------------------------

    #[test]
    fn test_run_journal_defaults_leave_rotation_off() {
        let config = KotoConfig::default();
        assert_eq!(config.run_journal, RunJournalConfig::default());
        assert_eq!(
            get_value(&config, "run_journal.rotate_bytes"),
            Some("0".to_string())
        );
        assert_eq!(
            get_value(&config, "run_journal.retain_days"),
            Some("30".to_string())
        );
        assert_eq!(
            get_value(&config, "run_journal.reader_stale_days"),
            Some("90".to_string())
        );
        // A file without the table gets the same defaults.
        let cfg: KotoConfig = toml::from_str("[session]\nbackend = \"local\"\n").unwrap();
        assert_eq!(cfg.run_journal, RunJournalConfig::default());
    }

    #[test]
    fn test_run_journal_set_get_unset_round_trip() {
        let keys = [
            ("run_journal.rotate_bytes", "67108864"),
            ("run_journal.retain_days", "7"),
            ("run_journal.reader_stale_days", "14"),
        ];
        let mut doc = toml::Value::Table(toml::map::Map::new());
        for (k, v) in keys {
            assert!(ALL_KEYS.contains(&k), "{k}");
            set_value_in_toml(&mut doc, k, v).unwrap();
        }
        let cfg: KotoConfig = doc.clone().try_into().unwrap();
        assert_eq!(cfg.run_journal.rotate_bytes, 67_108_864);
        assert_eq!(cfg.run_journal.retain_days, 7);
        assert_eq!(cfg.run_journal.reader_stale_days, 14);
        for (k, v) in keys {
            assert_eq!(get_value(&cfg, k), Some(v.to_string()), "{k}");
        }
        for bad in ["-1", "ten"] {
            assert!(set_value_in_toml(&mut doc, "run_journal.rotate_bytes", bad).is_err());
        }
        assert!(set_value_in_toml(&mut doc, "run_journal.bogus", "1").is_err());
        for (k, _) in keys {
            assert!(unset_value_in_toml(&mut doc, k).unwrap(), "{k}");
            assert!(!unset_value_in_toml(&mut doc, k).unwrap(), "{k}");
        }
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(cfg.run_journal, RunJournalConfig::default());
    }

    #[test]
    fn test_run_journal_enabled_defaults_on_and_round_trips() {
        assert!(ALL_KEYS.contains(&"run_journal.enabled"));
        let config = KotoConfig::default();
        assert!(config.run_journal.enabled);
        assert_eq!(
            get_value(&config, "run_journal.enabled"),
            Some("true".to_string())
        );
        // A [run_journal] table that names other keys leaves it on.
        let cfg: KotoConfig = toml::from_str("[run_journal]\nretain_days = 7\n").unwrap();
        assert!(cfg.run_journal.enabled);

        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "run_journal.enabled", "false").unwrap();
        assert_eq!(doc["run_journal"]["enabled"].as_bool(), Some(false));
        let cfg: KotoConfig = doc.clone().try_into().unwrap();
        assert!(!cfg.run_journal.enabled);
        assert_eq!(
            get_value(&cfg, "run_journal.enabled"),
            Some("false".to_string())
        );
        // The other keys keep their defaults.
        assert_eq!(cfg.run_journal.rotate_bytes, 0);

        for bad in ["0", "no", "False", ""] {
            let err = set_value_in_toml(&mut doc, "run_journal.enabled", bad).unwrap_err();
            assert!(err.contains("true or false"), "{err}");
        }
        assert_eq!(doc["run_journal"]["enabled"].as_bool(), Some(false));

        set_value_in_toml(&mut doc, "run_journal.enabled", "true").unwrap();
        let cfg: KotoConfig = doc.clone().try_into().unwrap();
        assert!(cfg.run_journal.enabled);
        assert!(unset_value_in_toml(&mut doc, "run_journal.enabled").unwrap());
        assert!(!unset_value_in_toml(&mut doc, "run_journal.enabled").unwrap());
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert_eq!(cfg.run_journal, RunJournalConfig::default());
    }

    #[test]
    fn test_machine_name_set_validates_and_keeps_machine_id() {
        assert!(ALL_KEYS.contains(&"machine.name"));
        let mut doc: toml::Value = toml::from_str("[machine]\nid = \"abc\"\n").unwrap();
        let long = "a".repeat(64);
        set_value_in_toml(&mut doc, "machine.name", &long).unwrap();
        assert_eq!(doc["machine"]["name"].as_str(), Some(long.as_str()));
        assert_eq!(doc["machine"]["id"].as_str(), Some("abc"));
        let before = doc.clone();
        for bad in [&"a".repeat(65), "unknown", "", "bad name!"] {
            let err = set_value_in_toml(&mut doc, "machine.name", bad).unwrap_err();
            assert!(err.contains("machine.name"), "{err}");
            assert_eq!(doc, before, "{bad}");
        }
        assert!(unset_value_in_toml(&mut doc, "machine.name").unwrap());
        assert!(!unset_value_in_toml(&mut doc, "machine.name").unwrap());
        assert_eq!(doc["machine"]["id"].as_str(), Some("abc"));
        assert!(crate::config::validate::validate_project_key("machine.name").is_err());
    }

    #[test]
    fn test_workflows_native_in_all_keys() {
        assert!(ALL_KEYS.contains(&"workflows.native"));
    }

    #[test]
    fn test_path_style_set_get_unset_round_trips_as_a_bool() {
        assert!(ALL_KEYS.contains(&"session.cloud.path_style"));

        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "session.cloud.path_style", "true").unwrap();
        assert_eq!(
            doc["session"]["cloud"]["path_style"],
            toml::Value::Boolean(true),
            "stored as a TOML bool, not a string"
        );
        let config: KotoConfig = doc.clone().try_into().unwrap();
        assert_eq!(config.session.cloud.path_style, Some(true));
        assert_eq!(
            get_value(&config, "session.cloud.path_style"),
            Some("true".to_string())
        );

        let err = set_value_in_toml(&mut doc, "session.cloud.path_style", "yes").unwrap_err();
        assert!(err.contains("must be true or false"), "{err}");

        assert!(unset_value_in_toml(&mut doc, "session.cloud.path_style").unwrap());
        let config: KotoConfig = doc.try_into().unwrap();
        assert_eq!(config.session.cloud.path_style, None);
        assert_eq!(get_value(&config, "session.cloud.path_style"), None);
    }
    // -----------------------------------------------------------------------
    // decider.* coverage
    // -----------------------------------------------------------------------

    #[test]
    fn test_decider_keys_in_all_keys() {
        for k in [
            "decider.mode",
            "decider.api_key",
            "decider.endpoint",
            "decider.timeout_ms",
        ] {
            assert!(ALL_KEYS.contains(&k), "{k}");
        }
    }

    #[test]
    fn test_no_decider_table_serializes_as_before() {
        let cfg: KotoConfig = toml::from_str("[session]\nbackend = \"local\"\n").unwrap();
        let t = toml::to_string_pretty(&redact(&cfg)).unwrap();
        assert!(!t.contains("decider"), "{t}");
        let j = serde_json::to_string_pretty(&redact(&cfg)).unwrap();
        assert!(!j.contains("decider"), "{j}");

        // A project-only mode lives in project_mode, which never serializes.
        let mut cfg = cfg;
        cfg.decider.project_mode = Some("off".into());
        let t = toml::to_string_pretty(&cfg).unwrap();
        assert!(!t.contains("decider"), "{t}");
    }

    #[test]
    fn test_decider_set_get_unset_round_trip() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        set_value_in_toml(&mut doc, "decider.mode", " Shadow ").unwrap();
        set_value_in_toml(&mut doc, "decider.api_key", "sk-round-trip-secret").unwrap();
        set_value_in_toml(&mut doc, "decider.endpoint", "https://api.example.com/v1/d").unwrap();
        set_value_in_toml(&mut doc, "decider.timeout_ms", "1500").unwrap();
        let cfg: KotoConfig = doc.clone().try_into().unwrap();
        assert_eq!(cfg.decider.mode.as_deref(), Some("shadow"));
        assert_eq!(get_value(&cfg, "decider.mode"), Some("shadow".into()));
        assert_eq!(get_value(&cfg, "decider.api_key"), Some("<set>".into()));
        assert_eq!(
            get_value(&cfg, "decider.endpoint"),
            Some("https://api.example.com/v1/d".into())
        );
        assert_eq!(get_value(&cfg, "decider.timeout_ms"), Some("1500".into()));

        for k in [
            "decider.mode",
            "decider.api_key",
            "decider.endpoint",
            "decider.timeout_ms",
        ] {
            assert!(unset_value_in_toml(&mut doc, k).unwrap(), "{k}");
            assert!(!unset_value_in_toml(&mut doc, k).unwrap(), "{k}");
        }
        let cfg: KotoConfig = doc.try_into().unwrap();
        assert!(cfg.decider.is_empty());
        assert_eq!(get_value(&cfg, "decider.api_key"), None);
        assert_eq!(get_value(&cfg, "decider.mode"), None);
    }

    #[test]
    fn test_decider_set_rejects_bad_values_without_echo() {
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let err = set_value_in_toml(&mut doc, "decider.mode", "never").unwrap_err();
        assert!(err.contains("template-only"), "{err}");
        assert!(set_value_in_toml(&mut doc, "decider.mode", "bogus").is_err());
        for bad in ["0", "10001", "fast", "-1"] {
            assert!(
                set_value_in_toml(&mut doc, "decider.timeout_ms", bad).is_err(),
                "{bad}"
            );
        }
        for bad in [
            "http://example.com/d",
            "http://localhost.example.com/d",
            "not a url",
            "https://user:pass@example.com/d",
        ] {
            let err = set_value_in_toml(&mut doc, "decider.endpoint", bad).unwrap_err();
            assert!(!err.contains("pass"), "{err}");
        }
        assert!(set_value_in_toml(&mut doc, "decider.endpoint", "http://127.0.0.1:9/d").is_ok());
        assert!(set_value_in_toml(&mut doc, "decider.api_key", "").is_err());
    }

    #[test]
    fn test_redact_decider_key_and_endpoint() {
        let mut config = KotoConfig::default();
        config.decider.api_key = Some("sk-redact-me-123".into());
        config.decider.endpoint = Some("https://u:p@api.example.com/d?x=1".into());
        let redacted = redact(&config);
        assert_eq!(redacted.decider.api_key.as_deref(), Some("<set>"));
        assert_eq!(
            redacted.decider.endpoint.as_deref(),
            Some("https://api.example.com/d")
        );
        let t = toml::to_string_pretty(&redacted).unwrap();
        assert!(!t.contains("sk-redact-me-123"));
        let j = serde_json::to_string(&redacted).unwrap();
        assert!(!j.contains("sk-redact-me-123"));
        assert!(!format!("{:?}", config).contains("sk-redact-me-123"));
    }
}
