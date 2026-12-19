//! `koto session floor show|raise|lower` (koto#669), the operator commands
//! for the cloud bucket's minimum koto version, and the pre-check that
//! refuses a build below it before a command writes anything.
//!
//! The floor itself lives in [`crate::session::floor`]: keys
//! `koto-floor.v1.<X.Y.Z>` at the bucket's root, the highest of them the
//! floor. The verbs copy `koto session index`'s conventions: the local
//! backend refuses, exit 2, before any request; `raise` and `lower` print
//! what they will write and ask `[y/N]` unless given `--yes`; a listing or
//! write the bucket didn't answer exits 3. All three list the floor live,
//! every page, and never read the host memo; after a write lands they record
//! the new listing in it, so the host that wrote is bound at once.

use std::io::{self, Write};
use std::time::SystemTime;

use anyhow::Result;
use clap::Subcommand;
use s3::error::S3Error;

use crate::session::floor::{
    self, effective_at, FloorAnswer, Listed, Release, Running, FLOOR_MARGIN, FLOOR_PREFIX,
    FLOOR_V1_PREFIX, FLOOR_WINDOW,
};
use crate::session::gated::GatedBucket;

/// The `koto session floor` verbs.
#[derive(Subcommand)]
pub enum FloorCommand {
    /// Print the bucket's floor, when it took effect, and whether this build
    /// meets it.
    ///
    /// Lists the floor keys and, when there is a floor, reads the key that
    /// sets it for the bucket's own clock. Reads only, so a build below the
    /// floor can run it. Exits 0 whenever the bucket answered, 3 when it
    /// didn't.
    Show {
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },

    /// Make the floor at least a version: older builds' writes are refused.
    ///
    /// Refuses a version this build doesn't meet (`floor_above_build`, exit
    /// 2) and a bucket holding a floor key it can't read. When the floor is
    /// already at least the version it writes nothing and exits 0.
    /// Otherwise it PUTs `koto-floor.v1.<X.Y.Z>` once, create-only. The
    /// floor binds every host eight minutes later, once each has listed it
    /// again.
    Raise {
        /// The version, `X.Y.Z`.
        #[arg(value_name = "X.Y.Z", value_parser = parse_release)]
        version: Release,

        /// Write without asking.
        #[arg(long)]
        yes: bool,
    },

    /// Bring the floor down to a version, from any host, even one the
    /// floor locks out.
    ///
    /// PUTs `koto-floor.v1.<X.Y.Z>` if it's absent, then DELETEs every
    /// floor key above it and every `koto-floor.v1.` key this build can't
    /// read, in that order, so the floor never drops below the version
    /// partway. It refuses to touch any other format's keys.
    Lower {
        /// The version, `X.Y.Z`.
        #[arg(value_name = "X.Y.Z", value_parser = parse_release)]
        version: Release,

        /// Write without asking.
        #[arg(long)]
        yes: bool,
    },
}

impl FloorCommand {
    fn name(&self) -> &'static str {
        match self {
            FloorCommand::Show { .. } => "session floor show",
            FloorCommand::Raise { .. } => "session floor raise",
            FloorCommand::Lower { .. } => "session floor lower",
        }
    }
}

/// Handle `koto session floor <verb>`.
pub fn handle(action: FloorCommand) -> Result<()> {
    let command = action.name();
    let bucket = configured_bucket(command);
    match action {
        FloorCommand::Show { json } => show(command, &bucket, json),
        FloorCommand::Raise { version, yes } => raise(command, &bucket, version, yes),
        FloorCommand::Lower { version, yes } => lower(command, &bucket, version, yes),
    }
}

fn fail(command: &str, error: String, code: i32) -> ! {
    super::exit_with_error_code(
        serde_json::json!({ "error": error, "command": command }),
        code,
    )
}

/// A version argument, refused by the parser, exit 2, before anything
/// else runs.
fn parse_release(version: &str) -> std::result::Result<Release, String> {
    Release::parse(version).ok_or_else(|| {
        format!(
            "'{}' isn't a version: give it as X.Y.Z, three numbers with no leading zeros",
            crate::session::index_audit::shown(version)
        )
    })
}

/// The configured bucket, resolved as `koto session index` resolves it.
/// The local backend refuses, exit 2, before any request.
fn configured_bucket(command: &str) -> GatedBucket {
    use crate::session::cloud::CloudBackend;

    let (base, cloud) = super::session::needed_store()
        .unwrap_or_else(|e| fail(command, format!("{e:#}"), super::EXIT_CALLER_ERROR));
    let Some(cloud) = cloud else {
        fail(
            command,
            "koto session floor works only under the cloud backend (session.backend = \"cloud\"); \
             the local backend has no version floor"
                .to_string(),
            super::EXIT_CALLER_ERROR,
        );
    };
    match CloudBackend::bucket_reader(base, &cloud) {
        Ok(reader) => reader.bucket_handle(),
        Err(e) => fail(
            command,
            format!("the bucket can't be reached with this configuration: {e:#}"),
            super::EXIT_INFRASTRUCTURE,
        ),
    }
}

/// The floor as one live listing of every page says it, or exit 3.
fn list_live(command: &str, bucket: &GatedBucket) -> (FloorAnswer, Vec<Listed>) {
    floor::read_live(bucket).unwrap_or_else(|e| {
        let why = match &e {
            S3Error::HttpFailWithBody(401 | 403, _) => {
                "the bucket refused these credentials the listing; they need ListBucket on \
                 prefix koto-floor."
                    .to_string()
            }
            other => format!("{other}"),
        };
        fail(
            command,
            format!(
                "the floor keys ({FLOOR_PREFIX}) can't be listed: {}",
                crate::session::index_audit::shown(&why)
            ),
            super::EXIT_INFRASTRUCTURE,
        )
    })
}

/// The floor keys that sort above `version`, and those under
/// [`FLOOR_V1_PREFIX`] this build can't read. A key of another format is
/// returned on its own.
struct Sorted {
    above: Vec<String>,
    malformed: Vec<String>,
    other_format: Vec<String>,
    has_exact: bool,
}

fn sort_keys(objects: &[Listed], version: &Release) -> Sorted {
    let mut sorted = Sorted {
        above: Vec::new(),
        malformed: Vec::new(),
        other_format: Vec::new(),
        has_exact: false,
    };
    for object in objects {
        let Some(rest) = object.key.strip_prefix(FLOOR_V1_PREFIX) else {
            sorted.other_format.push(object.key.clone());
            continue;
        };
        match Release::parse(rest) {
            Some(r) if r > *version => sorted.above.push(object.key.clone()),
            Some(r) if r == *version => sorted.has_exact = true,
            Some(_) => {}
            None => sorted.malformed.push(object.key.clone()),
        }
    }
    sorted
}

fn time(t: SystemTime) -> String {
    crate::engine::types::iso8601_at(t)
}

fn running() -> Option<Running> {
    Running::current()
}

fn show(command: &str, bucket: &GatedBucket, json: bool) -> Result<()> {
    let (answer, objects) = list_live(command, bucket);
    let running = running();
    let unreadable: Vec<String> = objects
        .iter()
        .filter(|o| {
            o.key
                .strip_prefix(FLOOR_V1_PREFIX)
                .and_then(Release::parse)
                .is_none()
        })
        .map(|o| o.key.clone())
        .collect();
    let (floor_value, key, raised_at) = match &answer {
        FloorAnswer::Floor {
            floor,
            key,
            raised_at,
        } => (Some(*floor), Some(key.clone()), *raised_at),
        _ => (None, None, None),
    };
    let bucket_now = match &key {
        Some(key) => match bucket.get_with_date(key) {
            Ok((_, date)) => date,
            Err(e) => fail(
                command,
                format!(
                    "the floor key {} can't be read: {}",
                    crate::session::index_audit::shown(key),
                    crate::session::index_audit::shown(&e.to_string())
                ),
                super::EXIT_INFRASTRUCTURE,
            ),
        },
        None => None,
    };
    let effective = raised_at.map(effective_at);
    let in_effect = matches!((effective, bucket_now), (Some(e), Some(now)) if now >= e);
    let meets = match &answer {
        FloorAnswer::None => true,
        FloorAnswer::Floor { floor, .. } => Running::meets(running.as_ref(), floor),
        _ => false,
    };
    if let Some(guard) = bucket.floor_guard() {
        guard.record_listing(&objects);
    }
    let running_text = running
        .as_ref()
        .map_or_else(|| floor::running_label().to_string(), |r| r.to_string());
    if json {
        let object = serde_json::json!({
            "bucket": bucket.name(),
            "floor": floor_value.map(|f| f.to_string()),
            "key": key,
            "raised_at": raised_at.map(time),
            "effective_at": effective.map(time),
            "bucket_now": bucket_now.map(time),
            "in_effect": in_effect,
            "window_secs": FLOOR_WINDOW.as_secs(),
            "margin_secs": FLOOR_MARGIN.as_secs(),
            "keys": objects.iter().map(|o| o.key.clone()).collect::<Vec<_>>(),
            "unreadable": unreadable,
            "running": running_text,
            "meets": meets,
        });
        println!("{}", serde_json::to_string(&object).unwrap_or_default());
        return Ok(());
    }
    let name = crate::session::index_audit::shown(&bucket.name());
    match floor_value {
        None if unreadable.is_empty() => println!("bucket {name} has no version floor"),
        None => println!("bucket {name}'s version floor can't be read by this koto"),
        Some(f) => {
            println!("bucket {name}'s version floor is {f}");
            if let (Some(raised), Some(effective)) = (raised_at, effective) {
                println!(
                    "raised {}, {} {}",
                    time(raised),
                    if in_effect {
                        "in effect since"
                    } else {
                        "in effect at"
                    },
                    time(effective)
                );
            }
        }
    }
    for key in &unreadable {
        println!(
            "unreadable floor key: {}",
            crate::session::index_audit::shown(key)
        );
    }
    println!(
        "this koto is {running_text}: {}",
        if meets {
            "its writes are accepted"
        } else {
            "its writes are refused"
        }
    );
    Ok(())
}

fn raise(command: &str, bucket: &GatedBucket, version: Release, yes: bool) -> Result<()> {
    let running = running();
    if !Running::meets(running.as_ref(), &version) {
        let running_text = running
            .as_ref()
            .map_or_else(|| floor::running_label().to_string(), |r| r.to_string());
        super::exit_with_error_code(
            serde_json::json!({
                "error": format!(
                    "floor_above_build: this koto is {running_text}, below {version}, so raising \
                     the floor to {version} would refuse this host's own writes and proves \
                     nothing about any other; run the raise from a koto at {version} or later"
                ),
                "code": "floor_above_build",
                "command": command,
                "running": running_text,
                "floor": version.to_string(),
            }),
            super::EXIT_CALLER_ERROR,
        );
    }
    let (answer, objects) = list_live(command, bucket);
    let current = match &answer {
        FloorAnswer::Unreadable { key } => fail(
            command,
            format!(
                "the bucket holds {}, a floor key this koto can't read; a newer koto may read \
                 it, or koto session floor lower removes it",
                crate::session::index_audit::shown(key)
            ),
            super::EXIT_CALLER_ERROR,
        ),
        FloorAnswer::Floor { floor, .. } => Some(*floor),
        _ => None,
    };
    if let Some(current) = current.filter(|c| *c >= version) {
        println!("the floor is already {current}, at least {version}; nothing was written");
        if let Some(guard) = bucket.floor_guard() {
            guard.record_listing(&objects);
        }
        return Ok(());
    }
    let key = version.key();
    println!(
        "will PUT {key}: the floor moves from {} to {version}",
        current.map_or_else(|| "none".to_string(), |c| c.to_string())
    );
    confirm(
        command,
        yes,
        Some(&format!(
            "every host that writes this bucket must then run koto {version} or later, or have \
             its writes refused"
        )),
    );
    let body = serde_json::to_vec(&serde_json::json!({
        "raised_by_release": running.as_ref().map(|r| r.to_string()),
    }))
    .unwrap_or_default();
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::IF_NONE_MATCH,
        http::HeaderValue::from_static("*"),
    );
    let records = bucket.floor_records();
    match records.put(&key, &body, Some(headers)) {
        Ok(_) | Err(S3Error::HttpFailWithBody(412, _)) => {}
        Err(S3Error::HttpFailWithBody(501, _)) => {
            if let Err(e) = records.put(&key, &body, None) {
                write_failed(command, "PUT", &key, &e);
            }
        }
        Err(e) => write_failed(command, "PUT", &key, &e),
    }
    let (after, objects) = list_live(command, bucket);
    if let Some(guard) = bucket.floor_guard() {
        guard.record_listing(&objects);
    }
    report_floor(&after);
    Ok(())
}

fn lower(command: &str, bucket: &GatedBucket, version: Release, yes: bool) -> Result<()> {
    let (_, objects) = list_live(command, bucket);
    let sorted = sort_keys(&objects, &version);
    if !sorted.other_format.is_empty() {
        fail(
            command,
            format!(
                "the bucket holds {}, a key under {FLOOR_PREFIX} of a format this koto doesn't \
                 write; lower touches only {FLOOR_V1_PREFIX} keys, so a newer koto has to clear it",
                crate::session::index_audit::shown(&sorted.other_format[0])
            ),
            super::EXIT_CALLER_ERROR,
        );
    }
    let key = version.key();
    let deletes: Vec<&String> = sorted.above.iter().chain(&sorted.malformed).collect();
    if sorted.has_exact && deletes.is_empty() {
        println!("the floor is already {version}; nothing was written");
        if let Some(guard) = bucket.floor_guard() {
            guard.record_listing(&objects);
        }
        return Ok(());
    }
    if !sorted.has_exact {
        println!("will PUT {key}");
    }
    for k in &deletes {
        println!("will DELETE {}", crate::session::index_audit::shown(k));
    }
    confirm(
        command,
        yes,
        Some(&format!(
            "builds from {version} up to the old floor may write again; other hosts may go on \
             refusing for up to {} seconds; anything that relied on the higher floor, such as a \
             replace seal, may be misread by the builds it lets back in",
            FLOOR_WINDOW.as_secs()
        )),
    );
    let records = bucket.floor_records();
    if !sorted.has_exact {
        if let Err(e) = records.put(&key, b"{}", None) {
            write_failed(command, "PUT", &key, &e);
        }
    }
    for k in deletes {
        if let Err(e) = records.delete(k) {
            write_failed(command, "DELETE", k, &e);
        }
    }
    let (after, objects) = list_live(command, bucket);
    if let Some(guard) = bucket.floor_guard() {
        guard.record_listing(&objects);
    }
    report_floor(&after);
    Ok(())
}

/// Print the floor a listing after a write found: a concurrent raise can
/// survive a lower, so the result is read, not assumed.
fn report_floor(answer: &FloorAnswer) {
    match answer {
        FloorAnswer::Floor {
            floor, raised_at, ..
        } => {
            println!("the floor is now {floor}");
            if let Some(raised) = raised_at {
                println!(
                    "raised {}, in effect at {}",
                    time(*raised),
                    time(effective_at(*raised))
                );
            }
        }
        FloorAnswer::None => println!("the bucket now has no floor"),
        FloorAnswer::Unreadable { key } => println!(
            "the floor now can't be read by this koto: {}",
            crate::session::index_audit::shown(key)
        ),
        FloorAnswer::Denied | FloorAnswer::NoAnswer => {}
    }
}

fn write_failed(command: &str, method: &str, key: &str, e: &S3Error) -> ! {
    fail(
        command,
        format!(
            "{method} {key} got no answer: {}; run the command again",
            crate::session::index_audit::shown(&e.to_string())
        ),
        super::EXIT_INFRASTRUCTURE,
    )
}

/// Ask `[y/N]` on stdout and read one line. `gives_up` is printed first.
/// Anything but `y` or `yes`, end of input included, exits 2.
fn confirm(command: &str, yes: bool, gives_up: Option<&str>) {
    if yes {
        return;
    }
    if let Some(line) = gives_up {
        println!("{line}");
    }
    print!("Proceed? [y/N] ");
    let answered = io::stdout().flush().and_then(|_| {
        let mut input = String::new();
        io::stdin().read_line(&mut input).map(|n| (n, input))
    });
    let proceed = match answered {
        Ok((0, _)) | Err(_) => false,
        Ok((_, input)) => matches!(input.trim().to_lowercase().as_str(), "y" | "yes"),
    };
    if !proceed {
        println!();
        fail(
            command,
            "aborted by operator; nothing was written".to_string(),
            super::EXIT_CALLER_ERROR,
        );
    }
}

// ---------------------------------------------------------------------
// The pre-check
// ---------------------------------------------------------------------

/// Refuse, exit 3, a command the bucket's version floor applies to when
/// this build is below it, before the command writes anything. Applies on
/// the cloud backend to every verb [`super::store_guard::classify`] doesn't
/// call read-only or outside the floor.
///
/// It reads the process's floor answer: the memo if young enough, else one
/// listing, shared with every gated bucket the command builds later, so a
/// warm host sends no request for it. Under `--offline` it reads the memo
/// only, whatever its age, and refuses only when the memo says this build
/// is below the floor. A listing that got no answer doesn't refuse here:
/// the gate then holds back every bucket write in the process, and the
/// command ends `push_owed`.
pub(super) fn refuse_if_below_floor(command: &super::Command) {
    use super::store_guard::{classify, Guard};
    if matches!(classify(command), Guard::ReadOnly | Guard::Unfloored) {
        return;
    }
    let Some(bucket) = cloud_bucket() else {
        return;
    };
    let Some(guard) = bucket.floor_guard().cloned() else {
        return;
    };
    floor::set_checked_command();
    let answer = if crate::session::store_context::offline() {
        match guard.memo_answer() {
            Some((answer, _)) => answer,
            None => return,
        }
    } else {
        guard.answer(|| bucket.list_floor())
    };
    let decided = floor::decide(&answer, running().as_ref(), guard.bucket());
    let refusal = match decided {
        Err(floor::GateDenial::Refused(refusal)) => refusal,
        Ok(()) | Err(floor::GateDenial::Withheld) => return,
    };
    // Under --offline a memo that can't be read or was denied says nothing
    // about this build: the offline write lands locally and stays owed.
    if crate::session::store_context::offline()
        && !matches!(refusal, floor::FloorRefusal::Unmet { .. })
    {
        return;
    }
    crate::read_deadline::settle();
    println!(
        "{}",
        serde_json::to_string(&refusal.to_json(false)).unwrap_or_default()
    );
    crate::exit::exit(super::EXIT_INFRASTRUCTURE);
}

/// The resolved store's bucket, when it is the cloud backend's and can be
/// built. Building it sends no request.
fn cloud_bucket() -> Option<GatedBucket> {
    let config = crate::config::resolve::load_config().ok()?;
    crate::config::session_env::check(&config).ok()?;
    if config.session.backend != "cloud" {
        return None;
    }
    crate::session::cloud::floor_bucket(&config.session.cloud).ok()
}
