//! What it costs to look up where a session runs, before a person's answer
//! is recorded: the requests for each way a session can lie in the store.
//!
//! `every_way_takes_the_requests_it_should` holds the requests.
//! `how_long_each_way_takes` prints times and asserts none; run it by name
//! with `--ignored --nocapture`.

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/test_home.rs"]
mod test_home;

use std::path::Path;
use std::time::{Duration, Instant};

use fake_s3::FakeS3;
use koto::config::CloudConfig;
use koto::decisions::place_read::{look_up, Outcome, FIRST_READ, FURTHEST_READ};
use koto::session::cloud::CloudBackend;
use koto::session::local::LocalBackend;
use koto::session::sync_stamp::Stamp;
use s3::creds::Credentials;
use s3::{Bucket, Region};
use serde_json::json;

const BUCKET: &str = "koto-test";
const PREFIX: &str = "00000000000000aa";
const OTHER_PREFIX: &str = "00000000000000bb";
const ANOTHER_HOME: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NEAR: usize = 1000;
const FAR: usize = FIRST_READ as usize + 1000;

/// One session in the store: its start, its last step, and how many bytes of
/// other events lie between them and after them.
struct Session {
    prefix: &'static str,
    name: &'static str,
    /// Whether the last step names a home. It is another one than this
    /// test's, which has none; that costs what naming this one would.
    step_has_id: bool,
    before: usize,
    after: usize,
    /// Whether this host has a copy, as it was last synced.
    copy: bool,
    summary: bool,
    version: Option<&'static str>,
    /// The session that carries this one on.
    newer: Option<&'static str>,
    /// The name it was replaced under, in the other workspace's place.
    replaced: Option<&'static str>,
    /// Whether its last step is the replace that made it, not a tick.
    is_replacement: bool,
    /// Whether the store no longer has it.
    removed: bool,
}

const S: Session = Session {
    prefix: PREFIX,
    name: "s",
    step_has_id: true,
    before: 0,
    after: NEAR,
    copy: false,
    summary: true,
    version: Some("another-machine"),
    newer: None,
    replaced: None,
    is_replacement: false,
    removed: false,
};

struct Case {
    name: &'static str,
    sessions: Vec<Session>,
    /// Other objects of the store.
    objects: Vec<(String, String)>,
    requests: &'static [&'static str],
}

fn case(name: &'static str, session: Session, requests: &'static [&'static str]) -> Case {
    Case {
        name,
        sessions: vec![session],
        objects: Vec::new(),
        requests,
    }
}

fn cases() -> Vec<Case> {
    let no_id = |session| Session {
        step_has_id: false,
        ..session
    };
    let s2 = Session { name: "s-r2", ..S };
    let to_s2 = || Session {
        newer: Some("s-r2"),
        ..S
    };
    let far_without_id = |prefix, name| {
        no_id(Session {
            prefix,
            name,
            before: 8 << 20,
            after: FURTHEST_READ as usize - 9000,
            summary: false,
            ..S
        })
    };
    let reference = || {
        let key = format!("{PREFIX}/s/ctx/koto/continued-by/{OTHER_PREFIX}/s-r2");
        vec![(key, "{}".to_string())]
    };
    let pointer = json!({"home": OTHER_PREFIX, "session_id": "id-s"}).to_string();
    let marker = json!({"target": {
        "prefix": OTHER_PREFIX, "session": "t", "session_id": "id-t",
    }})
    .to_string();
    vec![
        case(
            "unchanged since this host synced, 6 MB of log",
            Session {
                copy: true,
                after: 6 << 20,
                ..S
            },
            &["LIST"],
        ),
        case(
            "the same, last step without an id",
            no_id(Session {
                copy: true,
                after: 6 << 20,
                ..S
            }),
            &["LIST", "version.json"],
        ),
        case("no copy here", S, &["LIST", "log"]),
        case(
            "no copy here, last step without an id",
            no_id(S),
            &["LIST", "log", "version.json"],
        ),
        case(
            "the same, the machine's name at the start of a long log",
            no_id(Session { before: FAR, ..S }),
            &["LIST", "log", "version.json", "summary.json"],
        ),
        case(
            "the same, and no summary",
            no_id(Session {
                before: FAR,
                summary: false,
                ..S
            }),
            &["LIST", "log", "version.json", "log"],
        ),
        case(
            "last step more than 256 KB back",
            Session { after: FAR, ..S },
            &["LIST", "log", "log"],
        ),
        case(
            "last step just under 2 MB back, in 6 MB of log",
            Session {
                before: 4 << 20,
                after: FURTHEST_READ as usize - 9000,
                ..S
            },
            &["LIST", "log", "log"],
        ),
        case(
            "last step more than 2 MB back",
            Session {
                after: 6 << 20,
                ..S
            },
            &["LIST", "log", "log", "summary.json"],
        ),
        case(
            "version record that can't be read",
            no_id(Session {
                copy: true,
                version: Some(""),
                ..S
            }),
            &["LIST", "version.json", "LIST"],
        ),
        Case {
            name: "carried on by a newer session",
            sessions: vec![to_s2(), s2],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log"],
        },
        Case {
            name: "the same, its last step far back and without an id",
            sessions: vec![
                Session {
                    newer: Some("s-r2"),
                    ..S
                },
                no_id(Session {
                    name: "s-r2",
                    before: 8 << 20,
                    after: FURTHEST_READ as usize - 9000,
                    summary: false,
                    ..S
                }),
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log", "log", "log", "version.json"],
        },
        Case {
            name: "carried on by a newer session started from another folder",
            sessions: vec![
                to_s2(),
                Session {
                    prefix: OTHER_PREFIX,
                    name: "s-r2",
                    ..S
                },
            ],
            objects: reference(),
            requests: &["LIST", "log", "LIST", "LIST", "LIST", "log"],
        },
        Case {
            name: "the same, its last step far back and without an id",
            sessions: vec![to_s2(), far_without_id(OTHER_PREFIX, "s-r2")],
            objects: reference(),
            requests: &[
                "LIST",
                "log",
                "LIST",
                "LIST",
                "LIST",
                "log",
                "log",
                "log",
                "version.json",
            ],
        },
        Case {
            name: "carried on by a newer session that isn't found",
            sessions: vec![to_s2()],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "LIST"],
        },
        case(
            "no longer in the store, which held it",
            Session {
                copy: true,
                removed: true,
                ..S
            },
            &["LIST"],
        ),
        Case {
            name: "replaced under the same name",
            sessions: vec![
                Session {
                    replaced: Some("s"),
                    ..S
                },
                Session {
                    prefix: OTHER_PREFIX,
                    ..S
                },
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log"],
        },
        Case {
            name: "the same, its last step far back and without an id",
            sessions: vec![
                Session {
                    replaced: Some("s"),
                    ..S
                },
                no_id(Session {
                    prefix: OTHER_PREFIX,
                    before: 8 << 20,
                    after: FURTHEST_READ as usize - 9000,
                    summary: false,
                    ..S
                }),
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log", "log", "log", "version.json"],
        },
        Case {
            name: "the same, the replace itself without an id",
            sessions: vec![
                Session {
                    replaced: Some("s"),
                    ..S
                },
                no_id(Session {
                    prefix: OTHER_PREFIX,
                    is_replacement: true,
                    ..S
                }),
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log", "summary.json"],
        },
        Case {
            name: "replaced under another name",
            sessions: vec![
                Session {
                    replaced: Some("t"),
                    ..S
                },
                Session {
                    prefix: OTHER_PREFIX,
                    name: "t",
                    ..S
                },
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log"],
        },
        Case {
            name: "the same, its last step far back and without an id",
            sessions: vec![
                Session {
                    replaced: Some("t"),
                    ..S
                },
                far_without_id(OTHER_PREFIX, "t"),
            ],
            objects: vec![],
            requests: &["LIST", "log", "LIST", "log", "log", "log", "version.json"],
        },
        Case {
            name: "in another workspace, by the pointer to it",
            sessions: vec![Session {
                prefix: OTHER_PREFIX,
                ..S
            }],
            objects: vec![(format!("{PREFIX}/s/koto/home"), pointer)],
            requests: &["LIST", "home", "LIST", "log"],
        },
        Case {
            name: "imported into another workspace",
            sessions: vec![
                S,
                Session {
                    prefix: OTHER_PREFIX,
                    name: "t",
                    ..S
                },
            ],
            objects: vec![(format!("{PREFIX}/s/migrated.json"), marker.clone())],
            requests: &["LIST", "log", "migrated.json", "LIST", "log"],
        },
        Case {
            name: "the same, its last step far back and without an id",
            sessions: vec![S, far_without_id(OTHER_PREFIX, "t")],
            objects: vec![(format!("{PREFIX}/s/migrated.json"), marker)],
            requests: &[
                "LIST",
                "log",
                "migrated.json",
                "LIST",
                "log",
                "log",
                "log",
                "version.json",
            ],
        },
    ]
}

fn log_of(session: &Session) -> Vec<u8> {
    let name = session.name;
    let header = json!({"schema_version": 1, "workflow": name, "session_id": format!("id-{name}")});
    let start = event("workflow_initialized", json!({"machine": "another"}));
    let mut step = if session.is_replacement {
        event("session_absorbed", json!({}))
    } else {
        event("transitioned", json!({"to": "y"}))
    };
    if session.step_has_id {
        step["home_id"] = ANOTHER_HOME.into();
        step["home_machine"] = "another".into();
    }
    let mut log = format!("{header}\n{start}\n");
    pad(&mut log, session.before);
    log.push_str(&format!("{step}\n"));
    if let Some(by) = session.newer {
        let fence = event(
            "session_superseded",
            json!({
                "by": by, "by_session_id": format!("id-{by}"),
                "actor": {"kind": "agent"}, "at": "2025-01-01T00:00:00Z",
            }),
        );
        log.push_str(&format!("{fence}\n"));
    }
    if let Some(by) = session.replaced {
        let seal = event(
            "session_superseded",
            json!({
                "by": by, "by_session_id": format!("id-{by}"), "replaced": true,
                "place": {"prefix": OTHER_PREFIX, "name": by},
                "actor": {"kind": "agent"}, "at": "2025-01-01T00:00:00Z",
            }),
        );
        log.push_str(&format!("{seal}\n"));
    }
    pad(&mut log, session.after);
    log.into_bytes()
}

fn event(kind: &str, payload: serde_json::Value) -> serde_json::Value {
    json!({"seq": 1, "timestamp": "2025-01-01T00:00:00Z", "type": kind, "payload": payload})
}

/// Add events that aren't steps, `bytes` of them and at most 4 KB more.
fn pad(log: &mut String, bytes: usize) {
    let line = event("context_added", json!({"key": "k".repeat(3900)}));
    let end = log.len() + bytes;
    while log.len() < end {
        log.push_str(&format!("{line}\n"));
    }
}

fn summary_of(session: &Session) -> String {
    json!({
        "schema": 1, "session_id": format!("id-{}", session.name), "name": session.name,
        "home": session.prefix, "kind": null, "parent": null,
        "created_at": "2025-01-01T00:00:00Z", "template_name": null, "current_state": null,
        "is_terminal": false, "is_blocked": false, "failed": false, "intent": null,
        "salient_var": null, "is_batch_task": false, "is_request_leg": false,
        "last_event_at": null, "last_seq": 1, "state_etag": "e", "machine": "another",
        "sources": [],
    })
    .to_string()
}

fn lay_out(s3: &FakeS3, sessions: &Path, case: &Case) {
    for session in &case.sessions {
        let name = session.name;
        let key = |object: &str| format!("{}/{name}/{object}", session.prefix);
        let state_file = format!("koto-{name}.state.jsonl");
        let log = log_of(session);
        s3.put(&key(&state_file), &log);
        if let Some(machine) = session.version {
            let record = json!({"version": 1, "last_sync_base": 1, "machine_id": machine});
            s3.put(&key("version.json"), record.to_string().as_bytes());
        }
        if session.summary {
            s3.put(&key("summary.json"), summary_of(session).as_bytes());
        }
        if session.copy {
            let dir = sessions.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(&state_file), &log).unwrap();
            let etag = s3.etag_of(&key(&state_file)).unwrap();
            Stamp::for_bytes(None, &key(&state_file), &etag, &log).save(&dir);
        }
        if session.removed {
            for key in s3.keys_under(&key("")) {
                s3.remove(&key);
            }
        }
    }
    for (key, body) in &case.objects {
        s3.put(key, body.as_bytes());
    }
}

/// Look `s` up in `case`'s store, ending requests after `limit`: the requests
/// it took, and the time.
fn run(
    case: &Case,
    latency: Duration,
    speed: Option<u64>,
    limit: Duration,
) -> (Vec<String>, Duration, Outcome) {
    let s3 = FakeS3::start(BUCKET);
    let dir = tempfile::tempdir().unwrap();
    lay_out(&s3, dir.path(), case);
    s3.set_latency(latency);
    if let Some(speed) = speed {
        s3.set_speed(speed);
    }
    let config = CloudConfig {
        endpoint: Some(s3.endpoint()),
        bucket: Some(BUCKET.to_string()),
        region: Some("us-east-1".to_string()),
        access_key: Some("k".to_string()),
        secret_key: Some("s".to_string()),
        path_style: Some(true),
        ..CloudConfig::default()
    };
    let region = Region::Custom {
        region: "us-east-1".to_string(),
        endpoint: s3.endpoint(),
    };
    let credentials = Credentials::new(Some("k"), Some("s"), None, None, None).unwrap();
    let bucket = Bucket::new(BUCKET, region, credentials).unwrap();
    let backend = CloudBackend::with_parts(
        LocalBackend::with_base_dir(dir.path().to_path_buf()),
        bucket.with_path_style(),
        PREFIX.to_string(),
    );
    let began = Instant::now();
    let found = look_up(&backend, &config, "s", "000000000001", began + limit).unwrap();
    let took = began.elapsed();
    let requests = s3.requests().into_iter().map(|request| {
        assert!(matches!(request.method.as_str(), "GET"), "{request:?}");
        match request.list_prefix {
            Some(_) => "LIST".to_string(),
            None if request.key.ends_with(".jsonl") => "log".to_string(),
            None => request.key.rsplit('/').next().unwrap().to_string(),
        }
    });
    (requests.collect(), took, found.outcome)
}

#[test]
fn every_way_takes_the_requests_it_should() {
    for case in cases() {
        let (requests, _, outcome) = run(&case, Duration::ZERO, None, Duration::from_secs(60));
        assert_eq!(requests, case.requests, "{}: {outcome:?}", case.name);
    }
}

#[test]
#[ignore = "prints times, which depend on the machine"]
fn how_long_each_way_takes() {
    const MB: u64 = 1_000_000;
    let latency = Duration::from_millis(500);
    // As long as a person's answer waits for the store.
    let limit = Duration::from_millis(5500);
    println!("requests | no speed limit | 5 MB/s | 1 MB/s | way");
    for case in cases() {
        let took = [None, Some(5 * MB), Some(MB)].map(|speed| {
            let (_, took, outcome) = run(&case, latency, speed, limit);
            let end = match outcome {
                Outcome::Unread(why) => format!(" ({})", why.reason()),
                _ => String::new(),
            };
            format!("{:.1} s{end}", took.as_secs_f64())
        });
        println!(
            "{} | {} | {}",
            case.requests.len(),
            took.join(" | "),
            case.name
        );
    }
}
