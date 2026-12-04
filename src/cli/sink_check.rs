//! `koto config sink`: whether koto will run the event sink, and if not,
//! why.
//!
//! The answer is the sender's own: discovery runs through the same function
//! the sender's lookup calls (`telemetry::sink`), so the two can't disagree.
//! The command reads only. It never runs the sink and writes nothing.

use serde_json::{json, Map, Value};

/// One line of text, or one JSON object with `status` and `message` and the
/// fields that go with the status.
pub(crate) fn run(json: bool) -> anyhow::Result<()> {
    let report = report();
    if json {
        println!("{}", serde_json::to_string(&Value::Object(report))?);
    } else {
        println!(
            "{}: {}",
            report["status"].as_str().unwrap_or_default(),
            report["message"].as_str().unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn report() -> Map<String, Value> {
    fields(
        "unavailable",
        "the event sink sender runs on Unix only, so koto never runs a sink here".to_string(),
        json!({}),
    )
}

#[cfg(unix)]
fn report() -> Map<String, Value> {
    use crate::telemetry::{SinkDiscovery as D, SINK_SWITCH_ENV};
    match crate::telemetry::diagnose_sink() {
        D::Off => fields(
            "off",
            format!(
                "{SINK_SWITCH_ENV}=off turns sending off, so koto doesn't look for an event sink"
            ),
            json!({ "variable": SINK_SWITCH_ENV }),
        ),
        D::NoHome => fields(
            "not_installed",
            "HOME is unset or not an absolute path, so koto has no place to look for an event \
             sink"
                .to_string(),
            json!({}),
        ),
        D::NotInstalled { path } => fields(
            "not_installed",
            format!("no event sink at {}", path.display()),
            json!({ "sink": path }),
        ),
        D::Accepted(sink) => fields(
            "accepted",
            format!(
                "the event sink at {} passes every check, so koto sends records to it",
                sink.path().display()
            ),
            json!({ "sink": sink.path() }),
        ),
        D::Refused { sink, path, reason } => {
            let is_sink = path == sink;
            let (code, why, extra) = refusal(&reason, is_sink);
            let failed = if is_sink {
                "the sink".to_string()
            } else {
                path.display().to_string()
            };
            let mut out = fields(
                "refused",
                format!(
                    "the event sink at {} won't be run: {failed} {why}",
                    sink.display()
                ),
                json!({ "sink": sink, "path": path, "reason": code }),
            );
            out.extend(extra);
            out
        }
    }
}

/// The reason's code, the words that follow the failing path, and the
/// reason's own fields. `is_sink` says whether the path is the sink itself
/// rather than a directory above it.
#[cfg(unix)]
fn refusal(
    reason: &crate::telemetry::SinkRefusal,
    is_sink: bool,
) -> (&'static str, String, Map<String, Value>) {
    use crate::telemetry::SinkRefusal as R;
    let mut extra = Map::new();
    let (code, why) = match reason {
        R::Owner { uid } => {
            extra.insert("owner".to_string(), json!(uid));
            let allowed = if is_sink {
                "this user"
            } else {
                "this user or root"
            };
            ("owner", format!("is owned by uid {uid}, not by {allowed}"))
        }
        R::Mode { mode } => {
            extra.insert("mode".to_string(), json!(format!("{mode:o}")));
            let what = if mode & 0o022 != 0 {
                "so group or others can write to it"
            } else {
                "with no execute bit"
            };
            ("mode", format!("is mode {mode:o}, {what}"))
        }
        R::Symlink => ("symlink", "is a symlink".to_string()),
        R::NotRegularFile => ("not_regular_file", "is not a regular file".to_string()),
        R::NotDirectory => ("not_directory", "is not a directory".to_string()),
        R::Unreadable { error } => {
            extra.insert("error".to_string(), json!(error));
            ("unreadable", format!("couldn't be read: {error}"))
        }
    };
    (code, why, extra)
}

fn fields(status: &str, message: String, extra: Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("status".to_string(), json!(status));
    out.insert("message".to_string(), json!(message));
    if let Value::Object(extra) = extra {
        out.extend(extra);
    }
    out
}
