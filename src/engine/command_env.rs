//! The environment a session's commands run with
//! (DESIGN-koto-fixed-environment.md).
//!
//! A session records three values at creation -- `PATH`, `HOME` and
//! `XDG_CONFIG_HOME` -- and a list of names whose values are read live on
//! every tick. Everything else is absent from a command's environment. This
//! module owns the lists, the name rules, the `PATH` normalization, the
//! building of a record from a process environment, the per-tick
//! [`CommandEnv`] built from a record, and the stale check. It spawns
//! nothing; the stale check is a few `stat` calls.
//!
//! Values are recorded only for the three fixed variables, which locate
//! tools and configuration and hold no secret. The names on the default
//! live list can carry credentials, so only their names are ever written.

use std::path::{Path, PathBuf};

use crate::action::CommandEnv;
use crate::engine::types::CommandEnvironment;

/// The `PATH` a command gets when its session recorded none. Never the
/// shell's built-in default, which in upstream bash ends in `.`.
pub const UNSET_PATH: &str = "/usr/bin:/bin";

/// Variables recorded by value when a session is created.
pub const FIXED_NAMES: [&str; 3] = ["PATH", "HOME", "XDG_CONFIG_HOME"];

/// Names koto sets itself on every command. A value from the ticking
/// process or a template declaration never replaces them.
pub const KOTO_SET_NAMES: [&str; 2] = [
    crate::engine::reentrancy::TICK_SESSION_ENV,
    "KOTO_SESSIONS_BASE",
];

/// Names whose live values reach a session's commands by default.
///
/// Published as an exact list in the documentation. A session stores the
/// list it was created with, so an upgrade that changes this constant does
/// not change what an existing session's commands see.
pub const DEFAULT_LIVE_NAMES: &[&str] = &[
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_MESSAGES",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_MONETARY",
    "TZ",
    "TMPDIR",
    "TERM",
    "NO_COLOR",
    "CI",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSH_AUTH_SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_HOST",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Default live names whose values can carry a credential: the tokens, and
/// the proxy URLs, which may embed a user and password. A fixed value that
/// contains one of these values, as [`crate::redact::searched_value`] gives
/// it, is recorded unset rather than written.
const CREDENTIAL_CARRIERS: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// A credential value shorter than this is too short to search for without
/// matching ordinary path text by accident. The same floor applies to the
/// values redaction searches captured output for.
const MIN_CREDENTIAL_LEN: usize = crate::redact::MIN_VALUE_LEN;

/// Names refused exactly: they make the shell source a file at start-up, or
/// make `git` or `gh` run a program or load configuration of the caller's
/// choosing.
const REFUSED_EXACT: &[&str] = &[
    "BASH_ENV",
    "ENV",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GH_CONFIG_DIR",
];

/// Name prefixes refused: exported bash functions, and git's
/// environment-supplied configuration (`GIT_CONFIG`, `GIT_CONFIG_COUNT`,
/// `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_GLOBAL`, ...).
const REFUSED_PREFIXES: &[&str] = &["BASH_FUNC_", "GIT_CONFIG"];

/// Whether `name` is a well-formed environment variable name:
/// `^[A-Za-z_][A-Za-z0-9_]*$`.
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `name` may never reach a command.
pub fn is_refused(name: &str) -> bool {
    REFUSED_EXACT.contains(&name) || REFUSED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Whether koto supplies `name` itself, so a declaration of it has no effect.
pub fn is_koto_supplied(name: &str) -> bool {
    FIXED_NAMES.contains(&name) || KOTO_SET_NAMES.contains(&name)
}

/// Check one name a template declares in `pass_env:`.
pub fn validate_declared_name(name: &str) -> Result<(), String> {
    if !is_valid_name(name) {
        return Err(format!(
            "pass_env: {:?} is not a variable name\n  \
             remedy: a name matches ^[A-Za-z_][A-Za-z0-9_]*$; list names, not patterns or values",
            name
        ));
    }
    if is_refused(name) {
        return Err(format!(
            "pass_env: {:?} can never be passed to a command\n  \
             remedy: remove it; it makes the shell, git or gh run code or load configuration \
             chosen by whoever ticks the session",
            name
        ));
    }
    Ok(())
}

/// `PATH` after dropping the entries that resolve relative to wherever a
/// command starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedPath {
    /// The surviving entries joined with `:`, or `None` when none survived.
    pub path: Option<String>,
    /// Entries removed, in order. An empty entry is reported as `""`.
    pub dropped: Vec<String>,
}

/// Drop empty and relative entries from a `PATH` value.
///
/// Decided from the string alone. An empty entry, `.`, `bin`,
/// `node_modules/.bin` and `~/bin` all resolve against the directory a
/// command starts in -- the execution anchor, inside the repository under
/// review -- because neither `execvp` nor the shell's lookup expands `~`.
pub fn normalize_path(raw: &str) -> NormalizedPath {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for entry in raw.split(':') {
        if entry.starts_with('/') {
            kept.push(entry);
        } else {
            dropped.push(entry.to_string());
        }
    }
    NormalizedPath {
        path: (!kept.is_empty()).then(|| kept.join(":")),
        dropped,
    }
}

/// Why a fixed variable that was set is recorded unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsetReason {
    /// The value was not an absolute path (every `PATH` entry was dropped,
    /// or `HOME` or `XDG_CONFIG_HOME` was relative).
    NotAbsolute,
    /// The value contained the value of a credential-carrying variable, as
    /// [`crate::redact::searched_value`] gives it.
    Credential,
}

impl UnsetReason {
    pub fn as_str(self) -> &'static str {
        match self {
            UnsetReason::NotAbsolute => "not-absolute",
            UnsetReason::Credential => "credential",
        }
    }
}

/// What recording changed about the creating process's values, for the
/// `koto init` response. Carries no value of any variable except the
/// dropped `PATH` entries, which are path text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordReport {
    pub dropped_path_entries: Vec<String>,
    pub unset: Vec<(&'static str, UnsetReason)>,
}

impl RecordReport {
    pub fn is_empty(&self) -> bool {
        self.dropped_path_entries.is_empty() && self.unset.is_empty()
    }

    /// The report as the `environment` object of a `koto init` response.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "dropped_path_entries": self.dropped_path_entries,
            "unset": self.unset.iter().map(|(name, why)| serde_json::json!({
                "variable": name,
                "reason": why.as_str(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// Build a record from an environment read through `lookup`.
///
/// `lookup` returns a variable's value, or `None` when it is unset or not
/// valid UTF-8. The same function serves `koto init` (the invoking process)
/// and the first tick of an older session (the ticking process).
pub fn record_from<F>(lookup: F, legacy: bool) -> (CommandEnvironment, RecordReport)
where
    F: Fn(&str) -> Option<String>,
{
    let mut report = RecordReport::default();
    let credentials: Vec<String> = CREDENTIAL_CARRIERS
        .iter()
        .filter_map(|n| lookup(n))
        .filter(|v| v.len() >= MIN_CREDENTIAL_LEN)
        .map(|v| crate::redact::searched_value(&v).to_string())
        .collect();
    let carries_credential = |v: &str| credentials.iter().any(|c| v.contains(c.as_str()));

    let path = lookup("PATH").and_then(|raw| {
        if carries_credential(&raw) {
            report.unset.push(("PATH", UnsetReason::Credential));
            return None;
        }
        let normalized = normalize_path(&raw);
        report.dropped_path_entries = normalized.dropped;
        if normalized.path.is_none() {
            report.unset.push(("PATH", UnsetReason::NotAbsolute));
        }
        normalized.path
    });

    let mut absolute = |name: &'static str| {
        lookup(name).and_then(|v| {
            if carries_credential(&v) {
                report.unset.push((name, UnsetReason::Credential));
                None
            } else if !v.starts_with('/') {
                report.unset.push((name, UnsetReason::NotAbsolute));
                None
            } else {
                Some(v)
            }
        })
    };
    let home = absolute("HOME");
    let xdg_config_home = absolute("XDG_CONFIG_HOME");
    let path_absent = path
        .as_deref()
        .map(|p| {
            p.split(':')
                .filter(|dir| !Path::new(dir).is_dir())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let absent = |v: &Option<String>| v.as_deref().is_some_and(|v| !Path::new(v).exists());
    let home_absent = absent(&home);
    let xdg_config_home_absent = absent(&xdg_config_home);

    let record = CommandEnvironment {
        path,
        path_absent,
        home,
        xdg_config_home,
        home_absent,
        xdg_config_home_absent,
        pass: DEFAULT_LIVE_NAMES.iter().map(|s| s.to_string()).collect(),
        legacy,
    };
    (record, report)
}

/// The recorded values a tick found missing, as (name, value) pairs; see
/// [`stale`].
pub type StaleValues = Vec<(&'static str, String)>;

/// A tick found a session with no command environment record.
///
/// Adoption gives every session a record before its commands run, so this
/// can't happen through the CLI today. If it ever does, the tick refuses
/// rather than falling back to the caller's environment: this is the boundary
/// the record exists to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingRecord;

impl std::fmt::Display for MissingRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the session has no recorded command environment, so its commands can't run; \
             nothing ran",
        )
    }
}

/// Why a session's record gives a tick no command environment. Either way
/// the tick stops before any command runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnusableRecord {
    Missing(MissingRecord),
    /// A recorded value points into a folder koto fills from a bucket
    /// ([`crate::cache::in_bucket_filled_folder`]).
    BucketFolder {
        name: &'static str,
    },
    /// A recorded value (`PATH` entry, `HOME` or `XDG_CONFIG_HOME`) isn't an
    /// absolute path, so a command would resolve it against the directory it
    /// starts in.
    NotAbsolute {
        name: &'static str,
    },
    /// A recorded value resolves through a process- or descriptor-relative
    /// path (`/proc/self`, `/proc/thread-self`, `/proc/<pid>` or `/dev/fd`),
    /// which would reach this run's own working directory or open files.
    ProcessPath {
        name: &'static str,
    },
}

impl std::fmt::Display for UnusableRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(missing) => missing.fmt(f),
            Self::BucketFolder { name } => write!(
                f,
                "its recorded {name} has a folder koto keeps session data or compiled templates \
                 in, so its commands can't run; nothing ran. Leave the session as it is, start \
                 a new one for the work, and check who can write to the store"
            ),
            Self::NotAbsolute { name } => write!(
                f,
                "its recorded {name} isn't an absolute path, so its commands can't run; nothing \
                 ran. Leave the session as it is, start a new one for the work, and check who \
                 can write to the store"
            ),
            Self::ProcessPath { name } => write!(
                f,
                "its recorded {name} resolves through a process or descriptor path koto won't \
                 run a command from, so its commands can't run; nothing ran. Leave the session \
                 as it is, start a new one for the work, and check who can write to the store"
            ),
        }
    }
}

/// How many symlinks [`resolves_through_process_path`] follows before it
/// gives up and refuses the path, the usual `ELOOP` ceiling.
const MAX_LINK_HOPS: usize = 40;

/// `path` with `.` dropped, `..` applied to the part reached so far, and
/// repeated separators removed, kept absolute. Lexical only: it reads no
/// disk, so a value that doesn't exist is still reduced and a `..` isn't
/// turned back by a symlink the way the filesystem would.
fn lexical_pathbuf(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {}
        }
    }
    out
}

/// Whether `path` is or sits under a process- or descriptor-relative folder
/// (`/proc/self`, `/proc/thread-self`, `/proc/<pid>` or `/dev/fd`), which a
/// command would read as this run's own working directory or open files
/// rather than a fixed location. The argument is already reduced.
fn is_process_path(path: &Path) -> bool {
    // The top two parts decide it; names are compared case-insensitively
    // because a Mac's disk usually folds case.
    let mut names = path.components().filter_map(|c| match c {
        std::path::Component::Normal(s) => Some(s.to_string_lossy()),
        _ => None,
    });
    match (names.next(), names.next()) {
        (Some(top), Some(sub)) => {
            let top = top.to_ascii_lowercase();
            let sub_lower = sub.to_ascii_lowercase();
            if top == "proc" {
                sub_lower == "self"
                    || sub_lower == "thread-self"
                    || (!sub.is_empty() && sub.bytes().all(|b| b.is_ascii_digit()))
            } else {
                top == "dev" && sub_lower == "fd"
            }
        }
        _ => false,
    }
}

/// Whether `value`, walked one part at a time from the root with each
/// symlink followed where it stands and each `..` applied to the place
/// reached so far, passes through a process or descriptor folder at any
/// step. This is how the system reads the path, so it catches `/dev/fd/../cwd`
/// (`/dev/fd` links to `/proc/self/fd`) that a text-only reduction turns into
/// `/dev/cwd`. A link's own target is walked too, not reduced as text: its
/// parts go to the front of what's left to walk, from the root for an
/// absolute target or from the link's folder for a relative one, so a target
/// that is itself `/dev/fd/../cwd`, or that goes through a second link, is
/// still caught. It reads the disk: a part that isn't a link or isn't there
/// is taken as itself. A path that outruns the hop limit is refused.
fn resolves_through_process_path(value: &str) -> bool {
    enum Seg {
        Up,
        Name(std::ffi::OsString),
    }
    fn segs_of(path: &Path) -> Vec<Seg> {
        path.components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(Seg::Name(s.to_os_string())),
                std::path::Component::ParentDir => Some(Seg::Up),
                _ => None,
            })
            .collect()
    }

    let mut pending: std::collections::VecDeque<Seg> = segs_of(Path::new(value)).into();
    let mut current = PathBuf::from("/");
    let mut hops = 0usize;
    while let Some(seg) = pending.pop_front() {
        match seg {
            Seg::Up => {
                current.pop();
            }
            Seg::Name(name) => {
                current.push(&name);
                let is_link = std::fs::symlink_metadata(&current)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                if is_link {
                    hops += 1;
                    if hops > MAX_LINK_HOPS {
                        return true;
                    }
                    if let Ok(target) = std::fs::read_link(&current) {
                        current.pop(); // a relative target resolves from the link's folder
                        if target.is_absolute() {
                            current = PathBuf::from("/");
                        }
                        for part in segs_of(&target).into_iter().rev() {
                            pending.push_front(part);
                        }
                        continue; // check as the spliced parts are walked
                    }
                }
            }
        }
        if is_process_path(&current) {
            return true;
        }
    }
    false
}

/// Whether a recorded value runs through a process or descriptor path, read
/// both as written (reduced as text) and as the filesystem resolves it.
pub(crate) fn through_process_path(value: &str) -> bool {
    is_process_path(&lexical_pathbuf(Path::new(value))) || resolves_through_process_path(value)
}

/// Why a recorded value (a `PATH` entry, `HOME` or `XDG_CONFIG_HOME`) can't
/// be used, or `None` when it's fine: it must be an absolute path, must not
/// run through a process or descriptor path, and must not sit in a folder
/// koto fills from a bucket.
fn value_problem(name: &'static str, value: &str) -> Option<UnusableRecord> {
    if !Path::new(value).is_absolute() {
        return Some(UnusableRecord::NotAbsolute { name });
    }
    if through_process_path(value) {
        return Some(UnusableRecord::ProcessPath { name });
    }
    if crate::cache::in_bucket_filled_folder(Path::new(value)) {
        return Some(UnusableRecord::BucketFolder { name });
    }
    None
}

/// The first of the record's fixed values koto won't run a command with.
/// Each `PATH` entry is looked at on its own. A `HOME` that contains a
/// bucket-filled folder is the ordinary case and passes; one that is itself
/// such a folder, isn't absolute, or runs through a process path does not. A
/// legacy record's commands use the caller's values, so its own are not
/// looked at.
fn unusable_value(record: &CommandEnvironment) -> Option<UnusableRecord> {
    if record.legacy {
        return None;
    }
    let path = record.path.iter().flat_map(|p| p.split(':'));
    path.map(|dir| ("PATH", dir))
        .chain(record.home.as_deref().map(|v| ("HOME", v)))
        .chain(
            record
                .xdg_config_home
                .as_deref()
                .map(|v| ("XDG_CONFIG_HOME", v)),
        )
        .find_map(|(name, value)| value_problem(name, value))
}

/// The tick's [`CommandEnv`] and stale list for a session's record, or why
/// the record gives none ([`UnusableRecord`]). Never falls back to this
/// process's environment for a record it can't use.
///
/// `config_keys` are koto's own configured secrets as `(source, value)`
/// pairs, from the configuration the caller already loaded (see
/// `crate::config::redaction_keys`). They join the tick's known set, built by
/// [`known_credentials`] and stored on the returned environment, so every
/// command's output is redacted against it.
///
/// `session_vars` are the `KOTO_SESSION_*` variables that supplied a
/// session setting, with the values koto resolved
/// (`crate::config::session_env::command_vars`). Every command gets them,
/// legacy or not, so a koto that a gate or action runs resolves the same
/// backend, location and credentials as the tick.
///
/// This is the only public way to build a tick's environment, so a tick's
/// commands can't run without the known set.
pub fn for_tick<F>(
    record: Option<&CommandEnvironment>,
    pass_env: &[String],
    session: &str,
    sessions_base: Option<&Path>,
    config_keys: &[(String, String)],
    session_vars: &[(String, String)],
    lookup: F,
) -> Result<(CommandEnv, StaleValues), UnusableRecord>
where
    F: Fn(&str) -> Option<String>,
{
    let record = record.ok_or(UnusableRecord::Missing(MissingRecord))?;
    if let Some(unusable) = unusable_value(record) {
        return Err(unusable);
    }
    Ok((
        build_command_env(
            record,
            pass_env,
            session,
            sessions_base,
            config_keys,
            session_vars,
            &lookup,
        ),
        stale(record),
    ))
}

/// The password in a proxy URL's userinfo (`scheme://user:password@host`),
/// in both spellings a command can print: percent-decoded, and as written in
/// the URL. Empty when there is no password; the decoded spelling is left
/// out when it doesn't decode to UTF-8, and the written one when it equals
/// the decoded one.
fn proxy_passwords(url: &str) -> Vec<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return Vec::new();
    };
    let Some((_, password)) = userinfo.split_once(':') else {
        return Vec::new();
    };
    let bytes = password.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // Only `%` and two hex digits is an escape; `from_str_radix` alone
        // would also take a sign, so `%+f` stays as written.
        let digit = |k: usize| bytes.get(k).and_then(|&b| (b as char).to_digit(16));
        if bytes[i] == b'%' {
            if let (Some(hi), Some(lo)) = (digit(i + 1), digit(i + 2)) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut spellings = Vec::new();
    if let Ok(decoded) = String::from_utf8(out) {
        spellings.push(decoded);
    }
    if !spellings.iter().any(|s| s == password) {
        spellings.push(password.to_string());
    }
    spellings
}

/// The tick's known credentials, as a [`crate::redact::Redactor`] for captured output
/// (DESIGN-koto-failure-reporting.md, Decision 5).
///
/// In priority order, the first source naming a value that several carry:
/// the live value of each credential-carrying variable, plus the password
/// of any proxy URL among them, both percent-decoded and as written; the
/// value of each template `pass_env:` name that reaches a command (the same
/// `passed_names` filter the command's environment uses); then `config_keys`;
/// then the environment variables that supply koto's own keys
/// (`crate::config::resolve::ENV_SECRET_NAMES`), read through `lookup`
/// directly, so they're searched for even when the configuration failed to
/// load and `config_keys` is empty. A legacy
/// session's commands inherit the caller's environment, which `lookup`
/// reads, so the same names are looked up there. The names on the record's
/// default list other than the carriers hold no secret and aren't searched
/// for. The redactor drops values shorter than
/// [`crate::redact::MIN_VALUE_LEN`] bytes and searches for the others without
/// their closing white space if that leaves at least that many
/// ([`crate::redact::searched_value`]).
pub fn known_credentials<F>(
    record: &CommandEnvironment,
    pass_env: &[String],
    config_keys: &[(String, String)],
    lookup: F,
) -> crate::redact::Redactor
where
    F: Fn(&str) -> Option<String>,
{
    let mut known: Vec<(String, String)> = Vec::new();
    for name in CREDENTIAL_CARRIERS {
        if let Some(value) = lookup(name) {
            let passwords = proxy_passwords(&value);
            known.push((name.to_string(), value));
            for password in passwords {
                known.push((name.to_string(), password));
            }
        }
    }

    for (from_record, name) in passed_names(record, pass_env) {
        // A name from the record's default list reaches the command but holds
        // no secret (the carriers among them were added above). It still goes
        // through the filter first, so a `pass_env:` duplicate of it is
        // skipped rather than searched for.
        if from_record {
            continue;
        }
        if let Some(value) = lookup(name) {
            known.push((name.to_string(), value));
        }
    }

    known.extend(config_keys.iter().cloned());
    for name in crate::config::resolve::ENV_SECRET_NAMES {
        if let Some(value) = lookup(name).filter(|v| !v.trim().is_empty()) {
            known.push((name.to_string(), value));
        }
    }
    crate::redact::Redactor::new(known)
}

/// The names whose live values reach a non-legacy tick's commands: the
/// record's list, then the template's `pass_env`, each at most once, leaving
/// out refused names, the fixed names and the names koto sets. Each comes
/// with whether it came from the record's list.
///
/// [`build_command_env`] and [`known_credentials`] both use this, so a value
/// that reaches a command is always one the known set searches for.
fn passed_names<'a>(
    record: &'a CommandEnvironment,
    pass_env: &'a [String],
) -> impl Iterator<Item = (bool, &'a str)> {
    let mut seen: Vec<&'a str> = Vec::new();
    let from_record = record.pass.iter().map(|n| (true, n.as_str()));
    let from_template = pass_env.iter().map(|n| (false, n.as_str()));
    from_record.chain(from_template).filter(move |&(_, name)| {
        // `KOTO_HOME` is left out too: when the tick has it set, koto passes
        // the root it resolved (absolute) with the session variables, and a
        // raw relative value must not reach a command that runs elsewhere.
        if seen.contains(&name)
            || is_refused(name)
            || FIXED_NAMES.contains(&name)
            || KOTO_SET_NAMES.contains(&name)
            || name == crate::koto_home::KOTO_HOME_ENV
        {
            return false;
        }
        seen.push(name);
        true
    })
}

/// Build a record from this process's environment.
pub fn record_from_process(legacy: bool) -> (CommandEnvironment, RecordReport) {
    record_from(|name| std::env::var(name).ok(), legacy)
}

/// The fixed variables (`PATH`, `HOME`, `XDG_CONFIG_HOME`, in that order)
/// whose values in a caller's environment, read through `lookup`, differ
/// from a session's record.
///
/// Names only: an attach reports which variables drifted, never a value,
/// the same rule as the `koto init` response. The caller's values are
/// normalized exactly as a record would be, so a `PATH` differing only in
/// entries recording drops reports no drift.
pub fn drift<F>(record: &CommandEnvironment, lookup: F) -> Vec<&'static str>
where
    F: Fn(&str) -> Option<String>,
{
    let (caller, _) = record_from(lookup, false);
    let mut drifted = Vec::new();
    if record.path != caller.path {
        drifted.push("PATH");
    }
    if record.home != caller.home {
        drifted.push("HOME");
    }
    if record.xdg_config_home != caller.xdg_config_home {
        drifted.push("XDG_CONFIG_HOME");
    }
    drifted
}

/// The names `koto next --tick-env NAME=VALUE` may set for one tick's
/// commands (koto#848). Build settings that hold no secret; nothing outside
/// this list can be passed this way. The last two say where build files go.
///
/// `GOFLAGS` stays out: it can make Go run other programs (`-toolexec`,
/// `-exec`), and `GOMAXPROCS` already sets Go's default `-p`.
pub const TICK_ENV_NAMES: [&str; 7] = [
    "CARGO_BUILD_JOBS",
    "CARGO_INCREMENTAL",
    "RUSTUP_TOOLCHAIN",
    "GOMAXPROCS",
    "GOTOOLCHAIN",
    "CARGO_TARGET_DIR",
    "GOTMPDIR",
];

/// The user config key listing the directories `koto next --tick-path` may
/// name a directory under. Read from the user config only, never a project
/// file, and empty unless the host owner sets it.
pub const TICK_PATH_ROOTS_KEY: &str = "command_env.tick_path_roots";

/// One tick's override of its commands' environment, from `koto next
/// --tick-env` and `--tick-path`, already checked. It reaches only the
/// commands started by the tick that carries it: nothing is stored on the
/// session, and a later tick without the flags runs its commands with the
/// recorded environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickOverride {
    /// The directory put first on `PATH`: absolute, resolved, under a
    /// configured root.
    pub path_prepend: Option<String>,
    /// Names from [`TICK_ENV_NAMES`] with their values, each name once, in
    /// the order given.
    pub vars: Vec<(String, String)>,
}

impl TickOverride {
    /// True when the tick carries no override.
    pub fn is_empty(&self) -> bool {
        self.path_prepend.is_none() && self.vars.is_empty()
    }

    /// `env` with this override applied: the variables set on top, and
    /// `PATH` with the directory first. A legacy session's commands inherit
    /// the caller's environment, so its `PATH` is the base there.
    pub fn apply(&self, env: &CommandEnv) -> CommandEnv {
        let mut vars = self.vars.clone();
        if let Some(dir) = &self.path_prepend {
            let base = match env.get("PATH") {
                Some(path) => Some(path.to_string()),
                None if env.inherits() => std::env::var("PATH").ok(),
                None => None,
            };
            let path = match base {
                Some(rest) if !rest.is_empty() => format!("{dir}:{rest}"),
                _ => dir.clone(),
            };
            vars.push(("PATH".to_string(), path));
        }
        env.with_tick_override(vars)
    }

    /// The one-line notice the tick prints on stderr when it applies this
    /// override.
    pub fn notice(&self) -> String {
        let mut parts = Vec::new();
        if let Some(dir) = &self.path_prepend {
            parts.push(format!("PATH starts with {dir}"));
        }
        for (name, value) in &self.vars {
            parts.push(format!("{name}={value}"));
        }
        format!(
            "koto: commands this tick starts get {} on top of the session's recorded \
             environment; later ticks need the flags again",
            parts.join(", ")
        )
    }
}

fn allowed_names() -> String {
    TICK_ENV_NAMES.join(", ")
}

/// The `--tick-env` arguments as `(name, value)` pairs, or why they're
/// refused. A name must be in [`TICK_ENV_NAMES`] and given once, and its
/// value must pass [`check_tick_env_value`]. A refused argument's value is
/// never echoed, and its name only when it is a valid variable name.
pub fn parse_tick_env(args: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut vars: Vec<(String, String)> = Vec::new();
    for arg in args {
        let Some((name, value)) = arg.split_once('=') else {
            return Err(format!(
                "--tick-env takes NAME=VALUE; an argument has no '='. The names it accepts: {}",
                allowed_names()
            ));
        };
        if !TICK_ENV_NAMES.contains(&name) {
            let shown = if is_valid_name(name) {
                format!("'{name}'")
            } else {
                "a name".to_string()
            };
            return Err(format!(
                "--tick-env can't set {shown}: it accepts only {}",
                allowed_names()
            ));
        }
        if vars.iter().any(|(n, _)| n == name) {
            return Err(format!("--tick-env sets '{name}' more than once"));
        }
        check_tick_env_value(name, value)?;
        vars.push((name.to_string(), value.to_string()));
    }
    Ok(vars)
}

/// Why `value` is refused for the [`TICK_ENV_NAMES`] name `name`, without
/// echoing it.
///
/// A toolchain variable must name a toolchain, not a directory: rustup reads
/// a value with a path separator as a toolchain path. `GOMAXPROCS` must be a
/// number Go will use: its runtime ignores, without a word, anything it
/// can't read as a positive 32-bit integer, and then runs one job per core.
/// `CARGO_TARGET_DIR` and `GOTMPDIR` must name a directory the build can use
/// ([`check_build_dir`]).
fn check_tick_env_value(name: &str, value: &str) -> Result<(), String> {
    match name {
        "RUSTUP_TOOLCHAIN" | "GOTOOLCHAIN" if value.contains(['/', '\\']) => Err(format!(
            "--tick-env {name} takes a toolchain name, not a path; put a toolchain's bin \
             directory first with --tick-path instead"
        )),
        "GOMAXPROCS" if !is_go_job_count(value) => Err(format!(
            "--tick-env GOMAXPROCS takes a positive whole number, digits only, up to {}",
            i32::MAX
        )),
        "CARGO_TARGET_DIR" | "GOTMPDIR" => check_build_dir(Path::new(value)).map_err(|why| {
            format!(
                "--tick-env {name} takes an absolute path to a directory you own and can \
                     write to; {why}"
            )
        }),
        _ => Ok(()),
    }
}

/// Why `dir` can't hold a build's files, without naming it.
///
/// It must be absolute, since each command would resolve a relative one
/// against its own directory. It must exist: koto creates nothing, so a
/// mistyped path is refused rather than created. It must belong to the user
/// running the tick, because a build runs files from it, and cargo also
/// reuses the ones already there, so another owner could change what the
/// build does. That doesn't cover a directory the user lets others write
/// to, or a volume mounted `noowners`, where every file reads as the
/// caller's. Links are followed, as the build would follow them.
///
/// koto refuses a path it recognizes as one of its own folders: the
/// `sessions` folder, a session's folder or its template cache
/// ([`crate::cache::in_bucket_filled_folder`]). It also refuses a path it
/// recognizes as a process path, such as `/proc/self` or `/dev/fd`
/// ([`through_process_path`]).
fn check_build_dir(dir: &Path) -> Result<(), &'static str> {
    if !dir.is_absolute() {
        return Err("the value is not an absolute path");
    }
    let meta = match std::fs::metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("the value names a path that does not exist");
        }
        Err(_) => return Err("the value names a path that can't be read"),
    };
    if !meta.is_dir() {
        return Err("the value names something that is not a directory");
    }
    if through_process_path(&dir.to_string_lossy()) {
        return Err("the value goes through a process path, such as /proc/self or /dev/fd");
    }
    if crate::cache::in_bucket_filled_folder(dir) {
        return Err(
            "the value's path is at or inside a folder koto recognizes as its sessions folder, \
             a session's folder or its template cache",
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and can't fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err("the value names a directory another user owns");
        }
        // Asked of the system rather than read from the mode bits, so a
        // read-only volume is caught too.
        let writable = std::ffi::CString::new(dir.as_os_str().as_bytes())
            // SAFETY: `path` is a NUL-terminated string that outlives the call.
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0);
        if !writable {
            return Err("the value names a directory you can't write to");
        }
    }
    Ok(())
}

fn is_go_job_count(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<i32>().is_ok_and(|n| n > 0)
}

/// The roots `--tick-path` accepts, from the `[command_env]
/// tick_path_roots` list in the user config file at `config`. Read raw,
/// like `[pools]`: a file that doesn't mention `command_env` isn't parsed.
/// No file, or no list, is no root. A leading `~/` in a root is the caller's
/// `HOME`; any other root must be absolute.
pub fn tick_path_roots(config: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    // Trust boundary: `config` is the file the ticking process's KOTO_HOME
    // names, and `~/` expands with that process's HOME. The roots keep a
    // project-supplied file or a mistyped directory off PATH; they don't
    // guard against the same user's own processes, which can set either
    // variable or edit the file. See the --tick-path row of the threat table
    // in DESIGN-koto-fixed-environment.md.
    let Some(text) = config.and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Ok(Vec::new());
    };
    if !text.contains("command_env") {
        return Ok(Vec::new());
    }
    tick_path_roots_in(&text, std::env::var("HOME").ok().as_deref())
}

/// [`tick_path_roots`] on the config file's text, with `home` for `~/`.
pub fn tick_path_roots_in(text: &str, home: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let value: toml::Value = text
        .parse()
        .map_err(|e| format!("the user config file does not parse: {e}"))?;
    let Some(list) = value
        .get("command_env")
        .and_then(|t| t.get("tick_path_roots"))
    else {
        return Ok(Vec::new());
    };
    let invalid = |why: &str| format!("{TICK_PATH_ROOTS_KEY} {why}");
    let Some(list) = list.as_array() else {
        return Err(invalid("must be a list of directories"));
    };
    let mut roots = Vec::new();
    for entry in list {
        let Some(raw) = entry.as_str() else {
            return Err(invalid("must be a list of directories"));
        };
        let root = match raw.strip_prefix("~/") {
            Some(rest) => match home.filter(|h| h.starts_with('/')) {
                Some(h) => Path::new(h).join(rest),
                None => return Err(invalid("names '~/' but HOME is not an absolute path")),
            },
            None => PathBuf::from(raw),
        };
        if !root.is_absolute() {
            return Err(invalid(
                "must list absolute directories (or ones starting '~/')",
            ));
        }
        roots.push(root);
    }
    Ok(roots)
}

/// The `--tick-path` directory as it goes on `PATH`, or why it's refused.
/// `roots` come from [`tick_path_roots`]; with none the flag is refused,
/// naming [`TICK_PATH_ROOTS_KEY`]. The directory must be absolute and exist.
/// It is resolved (`..` and symbolic links) before the checks, so a path
/// that climbs out of a root, or a link under one that points elsewhere, is
/// outside it. It must then be under a root and free of `:`. The tick then
/// checks it is outside the session's execution anchor
/// ([`check_outside_anchor`]).
pub fn check_tick_path(dir: &Path, roots: &[PathBuf]) -> Result<String, String> {
    if roots.is_empty() {
        return Err(format!(
            "--tick-path needs a root in {TICK_PATH_ROOTS_KEY} of the user config \
             ($KOTO_HOME/config.toml), and none is configured; a host owner adds one, such \
             as '~/.rustup/toolchains'"
        ));
    }
    if !dir.is_absolute() {
        return Err("--tick-path takes an absolute directory".to_string());
    }
    let resolved = dir
        .canonicalize()
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| format!("--tick-path {} is not an existing directory", dir.display()))?;
    let under = |root: &Path| root.canonicalize().is_ok_and(|r| resolved.starts_with(&r));
    if !roots.iter().map(PathBuf::as_path).any(under) {
        return Err(format!(
            "--tick-path {} is not under a directory {TICK_PATH_ROOTS_KEY} lists",
            dir.display()
        ));
    }
    let text = resolved
        .to_str()
        .filter(|s| !s.contains(':'))
        .ok_or_else(|| format!("--tick-path {} can't go on PATH", dir.display()))?;
    Ok(text.to_string())
}

/// Refuse a `--tick-path` directory (as [`check_tick_path`] resolved it)
/// inside the session's execution anchor, whose files the session's own
/// work can write: a directory there on `PATH` would let that work choose
/// the commands a gate runs.
pub fn check_outside_anchor(dir: &str, anchor: &Path) -> Result<(), String> {
    // The tick has already checked the anchor exists and holds it in
    // canonical form, so canonicalizing it again fails only if it went away
    // since; the path as held is then the best comparison there is.
    let anchor = anchor
        .canonicalize()
        .unwrap_or_else(|_| anchor.to_path_buf());
    if Path::new(dir).starts_with(&anchor) {
        return Err(format!(
            "--tick-path {dir} is inside the session's execution anchor {}; only a \
             directory outside it can go on PATH",
            anchor.display()
        ));
    }
    Ok(())
}

/// The caller's values a non-legacy tick's commands won't get, by name:
/// `PATH` when it differs from the record, then each [`TICK_ENV_NAMES`]
/// name the caller sets that neither the record's list nor the template's
/// `pass_env` passes. Names only, never a value. Empty for a legacy
/// session, whose commands inherit the caller's environment.
pub fn unapplied<F>(
    record: &CommandEnvironment,
    pass_env: &[String],
    lookup: F,
) -> Vec<&'static str>
where
    F: Fn(&str) -> Option<String>,
{
    if record.legacy {
        return Vec::new();
    }
    let mut names: Vec<&'static str> = drift(record, &lookup)
        .into_iter()
        .filter(|n| *n == "PATH")
        .collect();
    for name in TICK_ENV_NAMES {
        let passed = passed_names(record, pass_env).any(|(_, n)| n == name);
        if !passed && lookup(name).is_some() {
            names.push(name);
        }
    }
    names
}

/// The one-line notice for a tick without overrides whose caller has
/// `names` ([`unapplied`]) that its commands won't get.
pub fn unapplied_notice(names: &[&str]) -> String {
    format!(
        "koto: this tick's commands run with the session's recorded environment, so the \
         caller's {} does not reach them; to apply a toolchain or build setting for one \
         tick, pass --tick-path DIR (a directory under {TICK_PATH_ROOTS_KEY}) or \
         --tick-env NAME=VALUE ({})",
        names.join(", "),
        allowed_names()
    )
}

/// The environment one tick's commands run with, built from the session's
/// record.
///
/// A legacy record gives this process's environment plus `KOTO_TICK_SESSION`,
/// which is koto's behaviour before records existed. Otherwise the result is,
/// in order: the live value of each name in the record's list and the
/// template's `pass_env` that `lookup` finds, leaving out refused names and the
/// names koto sets; the three fixed values, `PATH` becoming [`UNSET_PATH`] when
/// the record has none; then `KOTO_TICK_SESSION` and, when given,
/// `KOTO_SESSIONS_BASE`, and the `session_vars` (which carry `KOTO_HOME` when
/// the tick has it set). Nothing else reaches a command.
///
/// The result always carries the tick's known set ([`known_credentials`]
/// over `config_keys` and `lookup`), so every command run under it has its
/// output redacted. Private: [`for_tick`] is the public entry.
fn build_command_env<F>(
    record: &CommandEnvironment,
    pass_env: &[String],
    session: &str,
    sessions_base: Option<&Path>,
    config_keys: &[(String, String)],
    session_vars: &[(String, String)],
    lookup: F,
) -> CommandEnv
where
    F: Fn(&str) -> Option<String>,
{
    let redactor = known_credentials(record, pass_env, config_keys, &lookup);
    let tick = (
        crate::engine::reentrancy::TICK_SESSION_ENV.to_string(),
        session.to_string(),
    );
    if record.legacy {
        let mut vars = vec![tick];
        vars.extend(session_vars.iter().cloned());
        return CommandEnv::inherited(vars, redactor);
    }

    let mut vars: Vec<(String, String)> = Vec::new();
    for (_, name) in passed_names(record, pass_env) {
        if let Some(value) = lookup(name) {
            vars.push((name.to_string(), value));
        }
    }

    vars.push((
        "PATH".to_string(),
        record
            .path
            .clone()
            .unwrap_or_else(|| UNSET_PATH.to_string()),
    ));
    if let Some(home) = &record.home {
        vars.push(("HOME".to_string(), home.clone()));
    }
    if let Some(xdg) = &record.xdg_config_home {
        vars.push(("XDG_CONFIG_HOME".to_string(), xdg.clone()));
    }
    vars.push(tick);
    vars.extend(session_vars.iter().cloned());
    if let Some(base) = sessions_base {
        vars.push((
            "KOTO_SESSIONS_BASE".to_string(),
            base.to_string_lossy().into_owned(),
        ));
    }
    CommandEnv::cleared(vars, redactor)
}

/// The recorded values that no longer exist on disk: each `PATH` directory
/// that existed when it was recorded, `HOME` and `XDG_CONFIG_HOME`, as (name,
/// value) pairs in that order. A value that was already missing then is never
/// reported: a `PATH` entry is ordinary (a directory a tool manager would
/// create), and a `HOME` or `XDG_CONFIG_HOME` a new session would record just
/// the same, so the remedy the report names wouldn't help.
///
/// A legacy record is never stale; its commands use the caller's values.
pub fn stale(record: &CommandEnvironment) -> StaleValues {
    let mut missing = Vec::new();
    if record.legacy {
        return missing;
    }
    if let Some(path) = &record.path {
        for dir in path.split(':') {
            if !record.path_absent.iter().any(|a| a == dir) && !Path::new(dir).is_dir() {
                missing.push(("PATH", dir.to_string()));
            }
        }
    }
    for (name, value, absent_at_creation) in [
        ("HOME", &record.home, record.home_absent),
        (
            "XDG_CONFIG_HOME",
            &record.xdg_config_home,
            record.xdg_config_home_absent,
        ),
    ] {
        if let Some(value) = value {
            if !absent_at_creation && !Path::new(value).exists() {
                missing.push((name, value.clone()));
            }
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn record(path: Option<&str>, pass: &[&str]) -> CommandEnvironment {
        CommandEnvironment {
            path: path.map(str::to_string),
            path_absent: Vec::new(),
            home_absent: false,
            xdg_config_home_absent: false,
            home: Some("/home/someone".to_string()),
            xdg_config_home: None,
            pass: pass.iter().map(|n| n.to_string()).collect(),
            legacy: false,
        }
    }

    #[test]
    fn a_command_env_holds_listed_names_then_fixed_values_then_koto_s() {
        let rec = record(Some("/opt/bin:/usr/bin"), &["LANG", "BASH_ENV", "HOME"]);
        let lookup = env(&[
            ("LANG", "C.UTF-8"),
            ("BASH_ENV", "/tmp/evil"),
            ("GH_DB", "live"),
            ("UNLISTED", "x"),
            ("HOME", "/somewhere/else"),
            ("KOTO_TICK_SESSION", "spoofed"),
            ("BASH_FUNC_probe%%", "() {  true\n}"),
            ("GIT_CONFIG_COUNT", "1"),
        ]);
        // A refused name can't compile into `pass_env`, but the builder filters
        // it again rather than trusting that.
        let pass_env = vec![
            "GH_DB".to_string(),
            "KOTO_TICK_SESSION".to_string(),
            "BASH_FUNC_probe%%".to_string(),
            "GIT_CONFIG_COUNT".to_string(),
        ];
        let built = build_command_env(
            &rec,
            &pass_env,
            "wf",
            Some(Path::new("/s")),
            &[],
            &[],
            lookup,
        );
        assert!(!built.inherits());
        assert_eq!(built.get("LANG"), Some("C.UTF-8"));
        assert_eq!(built.get("GH_DB"), Some("live"));
        assert_eq!(built.get("BASH_ENV"), None);
        assert_eq!(built.get("BASH_FUNC_probe%%"), None);
        assert_eq!(built.get("GIT_CONFIG_COUNT"), None);
        assert_eq!(built.get("UNLISTED"), None);
        assert_eq!(built.get("PATH"), Some("/opt/bin:/usr/bin"));
        assert_eq!(built.get("HOME"), Some("/home/someone"));
        assert_eq!(built.get("XDG_CONFIG_HOME"), None);
        assert_eq!(built.get("KOTO_TICK_SESSION"), Some("wf"));
        assert_eq!(built.get("KOTO_SESSIONS_BASE"), Some("/s"));
    }

    #[test]
    fn an_unset_path_becomes_the_system_directories() {
        let built = build_command_env(&record(None, &[]), &[], "wf", None, &[], &[], env(&[]));
        assert_eq!(built.get("PATH"), Some(UNSET_PATH));
        assert_eq!(built.get("KOTO_SESSIONS_BASE"), None);
    }

    #[test]
    fn a_legacy_record_inherits_and_adds_the_tick_session() {
        let mut rec = record(Some("/usr/bin"), &[]);
        rec.legacy = true;
        let built = build_command_env(&rec, &[], "wf", Some(Path::new("/s")), &[], &[], env(&[]));
        assert!(built.inherits());
        assert_eq!(built.get("KOTO_TICK_SESSION"), Some("wf"));
        assert_eq!(built.get("PATH"), None);
    }

    #[test]
    fn stale_names_missing_path_dirs_and_home() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().to_string_lossy().into_owned();
        let gone = dir.path().join("gone").to_string_lossy().into_owned();
        let mut rec = record(Some(&format!("{present}:{gone}")), &[]);
        rec.home = Some(gone.clone());
        rec.xdg_config_home = Some(present.clone());
        assert_eq!(
            stale(&rec),
            vec![("PATH", gone.clone()), ("HOME", gone.clone())]
        );
        // An entry that was already missing when recorded isn't stale.
        rec.path_absent = vec![gone.clone()];
        assert_eq!(stale(&rec), vec![("HOME", gone)]);
        rec.legacy = true;
        assert!(stale(&rec).is_empty());
    }

    #[test]
    fn a_tick_without_a_record_is_refused_not_given_the_callers_environment() {
        let refused = for_tick(
            None,
            &[],
            "wf",
            None,
            &[],
            &[],
            env(&[("PATH", "/usr/bin")]),
        );
        assert_eq!(refused.err(), Some(UnusableRecord::Missing(MissingRecord)));
        let rec = record(Some("/usr/bin"), &[]);
        let (built, _) = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).unwrap();
        assert!(!built.inherits());
    }

    #[test]
    fn a_recorded_value_that_isnt_a_plain_absolute_path_is_refused_at_use() {
        // A relative or empty PATH entry resolves against the directory a
        // command starts in, so a tick refuses the record rather than running.
        for path in ["/usr/bin:relative/bin", "/usr/bin:", "relative/only"] {
            let rec = record(Some(path), &[]);
            let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[]))
                .err()
                .unwrap_or_else(|| panic!("{path} should be refused"));
            assert!(
                err.to_string().contains("isn't an absolute path"),
                "{path}: {err}"
            );
        }

        // A PATH entry that resolves through a process or descriptor path,
        // including the doubled-slash and `..` spellings that slip past a
        // literal prefix check.
        for path in [
            "/usr/bin://proc/self/cwd",
            "/usr/bin:/dev/../proc/self/cwd",
            "/usr/bin:/proc/thread-self/cwd",
            "/usr/bin:/proc/123/root",
            "/usr/bin:/dev/fd/3",
        ] {
            let rec = record(Some(path), &[]);
            let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[]))
                .err()
                .unwrap_or_else(|| panic!("{path} should be refused"));
            assert!(
                err.to_string().contains("process or descriptor path"),
                "{path}: {err}"
            );
        }

        // HOME and XDG_CONFIG_HOME are held to the same rule.
        let mut rec = record(Some("/usr/bin"), &[]);
        rec.home = Some("relative/home".to_string());
        let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[]))
            .expect_err("a relative HOME should be refused");
        assert!(err.to_string().contains("isn't an absolute path"), "{err}");

        let mut rec = record(Some("/usr/bin"), &[]);
        rec.xdg_config_home = Some("/proc/self/root".to_string());
        let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[]))
            .expect_err("an XDG_CONFIG_HOME through /proc/self should be refused");
        assert!(
            err.to_string().contains("process or descriptor path"),
            "{err}"
        );

        // The refusal names no environment value and suggests neither a replace
        // nor keeping one side; the session name is added by the caller.
        let rec = record(Some("/usr/bin:relative/bin"), &[]);
        let msg = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[]))
            .err()
            .unwrap()
            .to_string();
        assert!(!msg.contains("relative/bin"), "{msg}");
        assert!(!msg.contains("--keep"), "{msg}");
        assert!(!msg.contains("replace"), "{msg}");
        assert!(msg.contains("start a new one"), "{msg}");

        // An ordinary all-absolute record still ticks.
        let rec = record(Some("/usr/local/bin:/usr/bin"), &[]);
        assert!(for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).is_ok());
    }

    #[test]
    fn a_value_the_filesystem_resolves_through_a_process_path_is_refused() {
        // `/dev/fd` is a link to `/proc/self/fd`, so the system reads these as
        // `/proc/self/...`; a text-only reduction would turn them into
        // `/dev/cwd` and `/dev/root/usr` and let them run. The walk follows
        // the link and refuses. (Guarded so the test is meaningful only where
        // `/dev/fd` is the usual link.)
        if std::fs::symlink_metadata("/dev/fd")
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            for path in ["/usr/bin:/dev/fd/../cwd", "/usr/bin:/dev/fd/../root/usr"] {
                let rec = record(Some(path), &[]);
                let err =
                    for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).expect_err(path);
                assert!(
                    err.to_string().contains("process or descriptor path"),
                    "{path}: {err}"
                );
            }
        }

        // A link on disk that points at a process path is followed too.
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("plink");
        std::os::unix::fs::symlink("/proc/self/cwd", &link).unwrap();
        let path = format!("/usr/bin:{}", link.display());
        let rec = record(Some(&path), &[]);
        let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).expect_err(&path);
        assert!(
            err.to_string().contains("process or descriptor path"),
            "{err}"
        );

        // A link whose own target is the tricky `/dev/fd/../cwd`: the target
        // is walked, not reduced as text, so it's caught. (Same guard.)
        if std::fs::symlink_metadata("/dev/fd")
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            let tricky = dir.path().join("tricky");
            std::os::unix::fs::symlink("/dev/fd/../cwd", &tricky).unwrap();
            let path = format!("/usr/bin:{}", tricky.display());
            let rec = record(Some(&path), &[]);
            let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).expect_err(&path);
            assert!(
                err.to_string().contains("process or descriptor path"),
                "{err}"
            );
        }

        // A link to `b/cwd` where `b` is itself a link to `/proc/self`: no
        // single step shows `/proc` unless each link's own target is walked.
        std::os::unix::fs::symlink("/proc/self", dir.path().join("b")).unwrap();
        let chained = dir.path().join("chained");
        std::os::unix::fs::symlink("b/cwd", &chained).unwrap();
        let path = format!("/usr/bin:{}", chained.display());
        let rec = record(Some(&path), &[]);
        let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).expect_err(&path);
        assert!(
            err.to_string().contains("process or descriptor path"),
            "{err}"
        );

        // A Mac's disk folds case, so `/DEV/fd` is the same descriptor folder.
        let rec = record(Some("/usr/bin:/DEV/fd/3"), &[]);
        let err = for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).expect_err("/DEV/fd/3");
        assert!(
            err.to_string().contains("process or descriptor path"),
            "{err}"
        );

        // Ordinary use is unaffected: a `..` that stays out of those folders,
        // and a PATH entry that goes through an ordinary link, both tick.
        let real = dir.path().join("realbin");
        std::fs::create_dir(&real).unwrap();
        let ordinary = dir.path().join("mybin");
        std::os::unix::fs::symlink(&real, &ordinary).unwrap();
        let path = format!("/usr/lib/../bin:{}", ordinary.display());
        let rec = record(Some(&path), &[]);
        assert!(
            for_tick(Some(&rec), &[], "wf", None, &[], &[], env(&[])).is_ok(),
            "an ordinary `..` and an ordinary link should still tick"
        );
    }

    #[test]
    fn a_bucket_folder_refusal_names_no_value_and_no_keep_or_replace() {
        let msg = UnusableRecord::BucketFolder { name: "PATH" }.to_string();
        assert!(msg.contains("PATH"), "{msg}");
        assert!(msg.contains("start a new one"), "{msg}");
        assert!(msg.contains("check who can write to the store"), "{msg}");
        assert!(!msg.contains("--keep"), "{msg}");
        assert!(!msg.contains("replace"), "{msg}");
        assert!(!msg.contains("koto init"), "{msg}");
    }

    #[test]
    fn a_home_or_xdg_missing_at_recording_is_flagged_and_never_stale() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("never").to_string_lossy().into_owned();
        let present = dir.path().to_string_lossy().into_owned();
        let (rec, _) = record_from(
            env(&[
                ("HOME", gone.as_str()),
                ("XDG_CONFIG_HOME", present.as_str()),
            ]),
            false,
        );
        assert!(rec.home_absent);
        assert!(!rec.xdg_config_home_absent);
        assert!(
            stale(&rec).is_empty(),
            "a HOME missing at recording isn't stale"
        );

        let (rec, _) = record_from(env(&[("XDG_CONFIG_HOME", gone.as_str())]), false);
        assert!(rec.xdg_config_home_absent);
        assert!(stale(&rec).is_empty());
    }

    #[test]
    fn names_follow_the_pattern() {
        for good in ["PATH", "_x", "GH_DB", "a1_b2"] {
            assert!(is_valid_name(good), "{good}");
        }
        for bad in ["", "1A", "A-B", "A*", "BASH_FUNC_f%%", "GH TOKEN", "A=B"] {
            assert!(!is_valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_refused_list_is_exactly_the_injection_names() {
        for refused in [
            "BASH_ENV",
            "ENV",
            "BASH_FUNC_whoami",
            "GIT_CONFIG",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_GLOBAL",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GH_CONFIG_DIR",
        ] {
            assert!(is_refused(refused), "{refused}");
        }
        for allowed in [
            "GIT_DIR",
            "GIT_CEILING_DIRECTORIES",
            "EDITOR",
            "LD_PRELOAD",
            "KOTO_BIN",
            "GH_HOST",
            "ENVIRONMENT",
            "PATH",
        ] {
            assert!(!is_refused(allowed), "{allowed}");
        }
    }

    #[test]
    fn declared_names_are_checked() {
        assert!(validate_declared_name("GH_DB").is_ok());
        assert!(validate_declared_name("PATH").is_ok());
        assert!(validate_declared_name("BASH_ENV").is_err());
        assert!(validate_declared_name("GIT_CONFIG_COUNT").is_err());
        assert!(validate_declared_name("1BAD").is_err());
        assert!(validate_declared_name("A*").is_err());
    }

    #[test]
    fn no_default_name_is_refused_or_fixed() {
        for name in DEFAULT_LIVE_NAMES {
            assert!(is_valid_name(name), "{name}");
            assert!(!is_refused(name), "{name}");
            assert!(!is_koto_supplied(name), "{name}");
        }
    }

    #[test]
    fn every_credential_carrier_is_a_default_live_name() {
        // The check compares fixed values against these variables' live
        // values; a carrier that isn't on the default list would never be
        // passed to a command, so checking it would guard nothing.
        for name in CREDENTIAL_CARRIERS {
            assert!(DEFAULT_LIVE_NAMES.contains(name), "{name}");
        }
    }

    #[test]
    fn relative_and_empty_path_entries_are_dropped() {
        let n = normalize_path(":/usr/bin:.:bin::node_modules/.bin:~/bin:/bin:");
        assert_eq!(n.path.as_deref(), Some("/usr/bin:/bin"));
        assert_eq!(
            n.dropped,
            vec!["", ".", "bin", "", "node_modules/.bin", "~/bin", ""]
        );
    }

    #[test]
    fn a_path_with_nothing_absolute_is_unset() {
        let n = normalize_path(".:bin");
        assert_eq!(n.path, None);
        let (rec, report) = record_from(env(&[("PATH", ".:bin")]), false);
        assert_eq!(rec.path, None);
        assert!(report.unset.contains(&("PATH", UnsetReason::NotAbsolute)));
    }

    #[test]
    fn a_record_carries_the_three_values_and_the_default_names() {
        let (rec, report) = record_from(
            env(&[
                ("PATH", "/a:/b"),
                ("HOME", "/home/u"),
                ("XDG_CONFIG_HOME", "/home/u/.config"),
                ("TMPDIR", "/tmp/x"),
            ]),
            false,
        );
        assert_eq!(rec.path.as_deref(), Some("/a:/b"));
        assert_eq!(rec.home.as_deref(), Some("/home/u"));
        assert_eq!(rec.xdg_config_home.as_deref(), Some("/home/u/.config"));
        assert_eq!(rec.pass.len(), DEFAULT_LIVE_NAMES.len());
        assert!(!rec.legacy);
        assert!(report.is_empty());
    }

    #[test]
    fn unset_stays_unset_and_relative_homes_are_unset() {
        let (rec, report) = record_from(env(&[("HOME", "relative/home")]), true);
        assert_eq!(rec.path, None);
        assert_eq!(rec.home, None);
        assert_eq!(rec.xdg_config_home, None);
        assert!(rec.legacy);
        assert_eq!(report.unset, vec![("HOME", UnsetReason::NotAbsolute)]);
    }

    #[test]
    fn a_fixed_value_carrying_a_credential_is_unset() {
        let token = "ghp_0123456789abcdef";
        let home = format!("/home/{token}");
        let path = format!("/usr/bin:/opt/{token}/bin");
        let (rec, report) = record_from(
            env(&[("GH_TOKEN", token), ("HOME", &home), ("PATH", &path)]),
            false,
        );
        assert_eq!(rec.home, None);
        assert_eq!(rec.path, None);
        assert!(report.unset.contains(&("HOME", UnsetReason::Credential)));
        assert!(report.unset.contains(&("PATH", UnsetReason::Credential)));
        let rendered = report.to_json().to_string();
        assert!(!rendered.contains(token));
    }

    #[test]
    fn a_fixed_value_carrying_a_credential_without_its_closing_white_space_is_unset() {
        let token = "ghp_0123456789abcdef";
        let home = format!("/home/{token}");
        let path = format!("/usr/bin:/opt/{token}/bin");
        for closing in ["\n", "\r\n", " ", "\t"] {
            let stored = format!("{token}{closing}");
            let (rec, report) = record_from(
                env(&[("GH_TOKEN", &stored), ("HOME", &home), ("PATH", &path)]),
                false,
            );
            assert_eq!(rec.home, None, "stored with {closing:?}");
            assert_eq!(rec.path, None, "stored with {closing:?}");
            assert!(report.unset.contains(&("HOME", UnsetReason::Credential)));
            assert!(report.unset.contains(&("PATH", UnsetReason::Credential)));
        }
        // With under eight bytes left, the credential counts as stored.
        let (rec, _) = record_from(
            env(&[("GH_TOKEN", "usr/bin\n"), ("PATH", "/usr/bin")]),
            false,
        );
        assert_eq!(rec.path.as_deref(), Some("/usr/bin"));
    }

    #[test]
    fn drift_compares_normalized_values_and_names_only() {
        let (record, _) = record_from(
            env(&[("PATH", "/usr/bin:/bin"), ("HOME", "/home/u")]),
            false,
        );
        // Only a dropped entry differs: no drift.
        assert!(drift(
            &record,
            env(&[("PATH", ".:/usr/bin:/bin:"), ("HOME", "/home/u")])
        )
        .is_empty());
        let d = drift(
            &record,
            env(&[
                ("PATH", "/opt/new:/usr/bin:/bin"),
                ("HOME", "/home/u"),
                ("XDG_CONFIG_HOME", "/home/u/.config"),
            ]),
        );
        assert_eq!(d, vec!["PATH", "XDG_CONFIG_HOME"]);
    }

    #[test]
    fn a_short_credential_is_not_searched_for() {
        let (rec, report) = record_from(env(&[("GH_TOKEN", "bin"), ("PATH", "/usr/bin")]), false);
        assert_eq!(rec.path.as_deref(), Some("/usr/bin"));
        assert!(report.is_empty());
    }

    fn redacted(r: &crate::redact::Redactor, text: &str) -> String {
        crate::redact::redact_str(text, r).into_string()
    }

    #[test]
    fn the_known_set_holds_carriers_proxy_passwords_pass_env_and_config_keys() {
        let rec = record(Some("/usr/bin"), &["LANG", "GH_TOKEN", "HTTPS_PROXY"]);
        let lookup = env(&[
            ("GH_TOKEN", "ghp_tokenvalue01"),
            ("HTTPS_PROXY", "http://me:p%40ssw0rd-long@proxy:3128"),
            ("LANG", "C.UTF-8-longish"),
            ("GH_DB", "db-secret-value"),
            ("BASH_ENV", "/tmp/evil-file"),
            ("PATH", "/usr/bin:/opt/secretish"),
        ]);
        let pass_env: Vec<String> = ["GH_DB", "BASH_ENV", "PATH", "LANG"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let config = vec![("decider.api_key".to_string(), "sk-config-value".to_string())];
        let r = known_credentials(&rec, &pass_env, &config, &lookup);
        assert_eq!(
            redacted(
                &r,
                "ghp_tokenvalue01 p@ssw0rd-long db-secret-value sk-config-value"
            ),
            "[REDACTED:GH_TOKEN] [REDACTED:HTTPS_PROXY] [REDACTED:GH_DB] \
             [REDACTED:decider.api_key]"
        );
        // Default live names other than the carriers, refused names, fixed
        // names and a pass_env name the record already passes aren't
        // searched for.
        for plain in [
            "C.UTF-8-longish",
            "/tmp/evil-file",
            "/usr/bin:/opt/secretish",
        ] {
            assert_eq!(redacted(&r, plain), plain);
        }
        assert!(!format!("{:?}", r).contains("tokenvalue"));
    }

    #[test]
    fn every_known_credential_is_found_without_its_closing_white_space() {
        let rec = record(Some("/usr/bin"), &["GH_TOKEN", "HTTPS_PROXY"]);
        let lookup = env(&[
            ("GH_TOKEN", "ghp_tokenvalue01\n"),
            ("HTTPS_PROXY", "http://proxy.example:3128\r\n"),
            ("GH_DB", "db-secret-value \n"),
            ("KOTO_DECIDER_API_KEY", "sk-decider-value\t"),
        ]);
        let config = vec![(
            "session.cloud.access_key".to_string(),
            "config-access-value ".to_string(),
        )];
        let r = known_credentials(&rec, &["GH_DB".to_string()], &config, &lookup);
        assert_eq!(
            redacted(
                &r,
                "<ghp_tokenvalue01> <http://proxy.example:3128> <db-secret-value> \
                 <sk-decider-value> <config-access-value>"
            ),
            "<[REDACTED:GH_TOKEN]> <[REDACTED:HTTPS_PROXY]> <[REDACTED:GH_DB]> \
             <[REDACTED:KOTO_DECIDER_API_KEY]> <[REDACTED:session.cloud.access_key]>"
        );
    }

    #[test]
    fn a_tick_env_carries_the_known_set_and_a_legacy_one_reads_the_caller() {
        let mut rec = record(Some("/usr/bin"), &[]);
        rec.legacy = true;
        let lookup = env(&[
            ("GITHUB_TOKEN", "ghp_legacyvalue1"),
            ("GH_DB", "legacy-db-value"),
        ]);
        let (built, _) = for_tick(
            Some(&rec),
            &["GH_DB".to_string()],
            "wf",
            None,
            &[],
            &[],
            lookup,
        )
        .unwrap();
        assert!(built.inherits());
        assert_eq!(
            redacted(built.redactor(), "ghp_legacyvalue1 legacy-db-value"),
            "[REDACTED:GITHUB_TOKEN] [REDACTED:GH_DB]"
        );
        assert!(crate::action::CommandEnv::inherit().redactor().is_empty());
    }

    #[test]
    fn every_tick_env_is_built_with_the_known_set() {
        // A tick's environment must never reach a command without the known
        // set: each value a command can see, and koto's own keys, come out of
        // its redactor as markers, whichever way the environment is built.
        let rec = record(Some("/usr/bin"), &["GH_TOKEN"]);
        let lookup = env(&[
            ("GH_TOKEN", "ghp_tokenvalue01"),
            ("GH_DB", "db-secret-value"),
            ("KOTO_DECIDER_API_KEY", "sk-env-decider-key"),
        ]);
        let pass_env = vec!["GH_DB".to_string()];
        let config = vec![("decider.api_key".to_string(), "sk-config-value".to_string())];
        let text = "ghp_tokenvalue01 db-secret-value sk-config-value sk-env-decider-key";
        let want = "[REDACTED:GH_TOKEN] [REDACTED:GH_DB] [REDACTED:decider.api_key] \
                    [REDACTED:KOTO_DECIDER_API_KEY]";

        let (ticked, _) =
            for_tick(Some(&rec), &pass_env, "wf", None, &config, &[], &lookup).unwrap();
        assert!(!ticked.inherits());
        assert_eq!(redacted(ticked.redactor(), text), want);

        let built = build_command_env(&rec, &pass_env, "wf", None, &config, &[], &lookup);
        assert_eq!(redacted(built.redactor(), text), want);
    }

    #[test]
    fn proxy_passwords_are_searched_decoded_and_as_written() {
        assert_eq!(
            proxy_passwords("http://u:a%2Fb%3Ac@h:1/x"),
            vec!["a/b:c".to_string(), "a%2Fb%3Ac".to_string()]
        );
        assert_eq!(proxy_passwords("u:pw@h"), vec!["pw".to_string()]);
        assert!(proxy_passwords("http://u@h").is_empty());
        assert!(proxy_passwords("http://h:8080").is_empty());
        // Only `%` and two hex digits is an escape.
        assert_eq!(
            proxy_passwords("http://u:a%+fb%4@h"),
            vec!["a%+fb%4".to_string()]
        );
        // A password that isn't UTF-8 once decoded is still searched as written.
        assert_eq!(
            proxy_passwords("http://u:ab%FFcdefgh@h"),
            vec!["ab%FFcdefgh".to_string()]
        );

        // Printed without the rest of the URL, either spelling is replaced.
        let rec = record(Some("/usr/bin"), &["HTTPS_PROXY"]);
        let lookup = env(&[("HTTPS_PROXY", "http://me:p%40ssw0rd-long@proxy:3128")]);
        let r = known_credentials(&rec, &[], &[], &lookup);
        assert_eq!(
            redacted(&r, "user p%40ssw0rd-long / p@ssw0rd-long"),
            "user [REDACTED:HTTPS_PROXY] / [REDACTED:HTTPS_PROXY]"
        );
    }

    #[test]
    fn koto_s_own_env_keys_are_searched_without_config_keys() {
        // As when the configuration failed to load: no config keys, but the
        // environment still supplies koto's keys to a legacy session.
        let mut rec = record(Some("/usr/bin"), &[]);
        rec.legacy = true;
        let lookup = env(&[
            ("KOTO_DECIDER_API_KEY", "sk-env-decider-value"),
            ("AWS_ACCESS_KEY_ID", "AKIAENVACCESSKEY01"),
            ("AWS_SECRET_ACCESS_KEY", "env-secret-access-value"),
        ]);
        let (built, _) = for_tick(Some(&rec), &[], "wf", None, &[], &[], lookup).unwrap();
        assert_eq!(
            redacted(
                built.redactor(),
                "sk-env-decider-value AKIAENVACCESSKEY01 env-secret-access-value"
            ),
            "[REDACTED:KOTO_DECIDER_API_KEY] [REDACTED:AWS_ACCESS_KEY_ID] \
             [REDACTED:AWS_SECRET_ACCESS_KEY]"
        );
    }

    #[test]
    fn the_koto_credential_pair_is_searched_without_config_keys_and_named_first() {
        // When the user config file fails to parse, `koto next` loads the
        // default configuration (`load_config().unwrap_or_default()`), whose
        // redaction keys are empty: exactly the config keys passed here. The
        // koto pair is still found in the environment through
        // ENV_SECRET_NAMES and labeled with its own names, also where the AWS
        // pair holds the same values.
        let rec = record(Some("/usr/bin"), &[]);
        let config_keys = crate::config::redaction_keys(&crate::config::KotoConfig::default());
        assert!(config_keys.is_empty());
        let lookup = env(&[
            ("KOTO_SESSION_CLOUD_ACCESS_KEY", "koto-access-key-id"),
            ("KOTO_SESSION_CLOUD_SECRET_KEY", "koto-secret-key-value"),
            ("AWS_ACCESS_KEY_ID", "koto-access-key-id"),
        ]);
        let (built, _) = for_tick(Some(&rec), &[], "wf", None, &config_keys, &[], lookup).unwrap();
        assert_eq!(
            redacted(built.redactor(), "koto-access-key-id koto-secret-key-value"),
            "[REDACTED:KOTO_SESSION_CLOUD_ACCESS_KEY] [REDACTED:KOTO_SESSION_CLOUD_SECRET_KEY]"
        );
    }

    #[test]
    fn session_vars_reach_both_kinds_of_environment() {
        let vars = vec![
            ("KOTO_SESSION_BACKEND".to_string(), "cloud".to_string()),
            ("KOTO_SESSION_CLOUD_SECRET_KEY".to_string(), "s".to_string()),
        ];
        let rec = record(Some("/usr/bin"), &[]);
        let (built, _) = for_tick(Some(&rec), &[], "wf", None, &[], &vars, env(&[])).unwrap();
        assert!(!built.inherits());
        assert_eq!(built.get("KOTO_SESSION_BACKEND"), Some("cloud"));
        assert_eq!(built.get("KOTO_SESSION_CLOUD_SECRET_KEY"), Some("s"));
        let mut legacy = record(Some("/usr/bin"), &[]);
        legacy.legacy = true;
        let (built, _) = for_tick(Some(&legacy), &[], "wf", None, &[], &vars, env(&[])).unwrap();
        assert!(built.inherits());
        assert_eq!(built.get("KOTO_SESSION_BACKEND"), Some("cloud"));
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tick_env_takes_only_the_named_set_and_never_echoes_a_value() {
        let vars =
            parse_tick_env(&args(&["CARGO_BUILD_JOBS=8", "RUSTUP_TOOLCHAIN=1.95.0"])).unwrap();
        assert_eq!(
            vars,
            vec![
                ("CARGO_BUILD_JOBS".to_string(), "8".to_string()),
                ("RUSTUP_TOOLCHAIN".to_string(), "1.95.0".to_string()),
            ]
        );
        let err = parse_tick_env(&args(&["GH_TOKEN=s3cret"])).unwrap_err();
        assert!(
            err.contains("'GH_TOKEN'") && err.contains("CARGO_INCREMENTAL"),
            "{err}"
        );
        assert!(!err.contains("s3cret"), "{err}");
        let err = parse_tick_env(&args(&["CARGO_BUILD_JOBS"])).unwrap_err();
        assert!(
            err.contains("no '='") && err.contains("RUSTUP_TOOLCHAIN"),
            "{err}"
        );
        let err = parse_tick_env(&args(&["CARGO_BUILD_JOBS=1", "CARGO_BUILD_JOBS=2"])).unwrap_err();
        assert!(err.contains("more than once"), "{err}");
        for path in ["/tmp/evil", "../x/y", "a\\b"] {
            let arg = format!("RUSTUP_TOOLCHAIN={path}");
            assert!(parse_tick_env(&[arg]).is_err(), "{path}");
        }
    }

    #[test]
    fn tick_env_takes_gomaxprocs_only_as_a_number_go_will_use() {
        for good in ["1", "8", "08", "2147483647"] {
            assert_eq!(
                parse_tick_env(&[format!("GOMAXPROCS={good}")]).unwrap(),
                vec![("GOMAXPROCS".to_string(), good.to_string())]
            );
        }
        let refusal = "--tick-env GOMAXPROCS takes a positive whole number, digits only, \
                       up to 2147483647";
        for bad in [
            "",
            "0",
            "00",
            "-1",
            "+8",
            "1.5",
            " 8",
            "8 ",
            "0x8",
            "s3cret",
            "\u{0668}",
            "2147483648",
            "99999999999999999999",
        ] {
            // The whole message, so no refused value can be in it.
            assert_eq!(
                parse_tick_env(&[format!("GOMAXPROCS={bad}")]).unwrap_err(),
                refusal,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn tick_env_takes_gotoolchain_only_as_a_name() {
        for good in [
            "local",
            "auto",
            "path",
            "go1.24.1",
            "go1.25rc1",
            "go1.21.1-custom",
            "go1.24.1+auto",
            "go1.24.1+path",
            "local+auto",
            "local+path",
        ] {
            assert_eq!(
                parse_tick_env(&[format!("GOTOOLCHAIN={good}")]).unwrap(),
                vec![("GOTOOLCHAIN".to_string(), good.to_string())]
            );
        }
        for bad in ["/tmp/s3cret", "../s3cret", "go1.24.1/s3cret", "s3cret\\b"] {
            let err = parse_tick_env(&[format!("GOTOOLCHAIN={bad}")]).unwrap_err();
            assert!(
                err.contains("GOTOOLCHAIN takes a toolchain name, not a path"),
                "{err}"
            );
            assert!(!err.contains("s3cret"), "{err}");
        }
    }

    #[test]
    fn tick_env_takes_a_build_directory_only_when_a_build_can_use_it() {
        let tmp = tempfile::tempdir().unwrap();
        let good = tmp.path().join("s3cret-good");
        std::fs::create_dir(&good).unwrap();
        let file = tmp.path().join("s3cret-file");
        std::fs::write(&file, "").unwrap();
        let mut accepted = vec![good.clone()];
        let mut refused = vec![
            (PathBuf::new(), "is not an absolute path"),
            (PathBuf::from("s3cret"), "is not an absolute path"),
            (PathBuf::from("~/s3cret"), "is not an absolute path"),
            (tmp.path().join("s3cret-missing"), "does not exist"),
            (file, "is not a directory"),
        ];
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let link = tmp.path().join("s3cret-link");
            std::os::unix::fs::symlink(&good, &link).unwrap();
            accepted.push(link);
            // Root owns `/` and passes every permission check, so neither
            // case can be shown when the tests run as root.
            // SAFETY: geteuid has no preconditions.
            if unsafe { libc::geteuid() } != 0 {
                let read_only = tmp.path().join("s3cret-read-only");
                std::fs::create_dir(&read_only).unwrap();
                std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555))
                    .unwrap();
                refused.push((read_only, "you can't write to"));
                refused.push((PathBuf::from("/"), "another user owns"));
            }
        }
        for name in ["CARGO_TARGET_DIR", "GOTMPDIR"] {
            for dir in &accepted {
                let value = dir.to_str().unwrap();
                assert_eq!(
                    parse_tick_env(&[format!("{name}={value}")]).unwrap(),
                    vec![(name.to_string(), value.to_string())]
                );
            }
            for (dir, why) in &refused {
                let arg = format!("{name}={}", dir.display());
                let err = parse_tick_env(&[arg]).unwrap_err();
                assert!(err.contains(name) && err.contains(why), "{dir:?}: {err}");
                assert!(!err.contains("s3cret"), "{err}");
            }
        }
    }

    #[test]
    fn tick_path_roots_come_from_the_command_env_table_only() {
        assert!(tick_path_roots_in("", Some("/h")).unwrap().is_empty());
        assert!(tick_path_roots_in("[pools.suite]\nsize = 1\n", Some("/h"))
            .unwrap()
            .is_empty());
        let roots = tick_path_roots_in(
            "[command_env]\ntick_path_roots = [\"~/.rustup/toolchains\", \"/opt/tc\"]\n",
            Some("/h"),
        )
        .unwrap();
        assert_eq!(
            roots,
            vec![
                PathBuf::from("/h/.rustup/toolchains"),
                PathBuf::from("/opt/tc")
            ]
        );
        assert!(
            tick_path_roots_in("[command_env]\ntick_path_roots = [\"rel\"]\n", Some("/h"))
                .unwrap_err()
                .contains(TICK_PATH_ROOTS_KEY)
        );
        assert!(
            tick_path_roots_in("[command_env]\ntick_path_roots = \"/x\"\n", Some("/h")).is_err()
        );
        assert!(tick_path_roots_in("[command_env]\ntick_path_roots = [\"~/x\"]\n", None).is_err());
    }

    #[test]
    fn tick_path_must_resolve_under_a_root_and_outside_the_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("toolchains");
        let bin = root.join("1.95.0").join("bin");
        let outside = base.join("elsewhere");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let err = check_tick_path(&bin, &[]).unwrap_err();
        assert!(err.contains(TICK_PATH_ROOTS_KEY), "{err}");
        let roots = vec![root.clone()];
        assert_eq!(
            check_tick_path(&bin, &roots).unwrap(),
            bin.to_str().unwrap()
        );
        assert!(check_tick_path(&outside, &roots).is_err());
        assert!(check_tick_path(&root.join("..").join("elsewhere"), &roots).is_err());
        assert!(check_tick_path(Path::new("toolchains"), &roots).is_err());
        assert!(check_tick_path(&root.join("missing"), &roots).is_err());
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(check_tick_path(&link, &roots).is_err());
        }

        let resolved = check_tick_path(&bin, &roots).unwrap();
        assert!(check_outside_anchor(&resolved, &outside).is_ok());
        assert!(check_outside_anchor(&resolved, &root).is_err());
    }

    #[test]
    fn an_override_prepends_path_and_sets_its_vars_on_this_env_only() {
        let rec = record(Some("/usr/bin"), &[]);
        let built = build_command_env(&rec, &[], "wf", None, &[], &[], env(&[]));
        let over = TickOverride {
            path_prepend: Some("/tc/bin".to_string()),
            vars: vec![("CARGO_BUILD_JOBS".to_string(), "8".to_string())],
        };
        let applied = over.apply(&built);
        assert!(applied.overridden());
        assert!(!built.overridden());
        assert_eq!(applied.get("PATH"), Some("/tc/bin:/usr/bin"));
        assert_eq!(applied.get("CARGO_BUILD_JOBS"), Some("8"));
        assert_eq!(built.get("PATH"), Some("/usr/bin"));
        assert_eq!(built.get("CARGO_BUILD_JOBS"), None);
        assert!(over.notice().contains("/tc/bin") && over.notice().contains("CARGO_BUILD_JOBS=8"));
        assert!(TickOverride::default().is_empty());
    }

    #[test]
    fn unapplied_names_path_drift_and_unpassed_build_settings_only() {
        let rec = record(Some("/usr/bin"), &["CARGO_INCREMENTAL"]);
        let lookup = env(&[
            ("PATH", "/tc/bin:/usr/bin"),
            ("CARGO_BUILD_JOBS", "8"),
            ("CARGO_INCREMENTAL", "0"),
            ("GH_TOKEN", "x"),
        ]);
        assert_eq!(
            unapplied(&rec, &[], &lookup),
            vec!["PATH", "CARGO_BUILD_JOBS"]
        );
        let pass_env = vec!["CARGO_BUILD_JOBS".to_string()];
        assert_eq!(unapplied(&rec, &pass_env, &lookup), vec!["PATH"]);
        let same = env(&[("PATH", "/usr/bin")]);
        assert!(unapplied(&rec, &[], same).is_empty());
        let mut legacy = rec.clone();
        legacy.legacy = true;
        assert!(unapplied(&legacy, &[], &lookup).is_empty());
        let notice = unapplied_notice(&["PATH", "CARGO_BUILD_JOBS"]);
        assert!(
            notice.contains("--tick-env") && notice.contains("--tick-path"),
            "{notice}"
        );
    }
}
