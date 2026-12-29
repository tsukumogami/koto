//! Where a session runs, seen from this koto home: what the check before a
//! person's answer decides by.
//!
//! A session runs in the koto home that took its last step
//! ([`crate::engine::step_home`]): its start, its import, `koto session
//! replace`, or what `koto next` or `koto rewind` added to its log. An agent
//! session's anchor runs where it was opened last. Nothing else moves it.
//!
//! The last step's line says which home that is. When it doesn't, because an
//! older koto wrote it or its home had no usable id, an id on an earlier step
//! is out of date and two older signs decide: the id of the machine that wrote
//! the session's version record last, and the machine name in the log. After a
//! `koto session replace` without an id neither counts until the next step: the
//! log is a copy and names the machine of the session it replaced, and a
//! machine that only adds a context key writes the version record too.
//!
//! This module only decides: it asks no store, and reads no file but for what
//! this home is known by ([`ThisHome::now`]).

use serde_json::Value;

use crate::engine::step_home::{is_step, HOME_ID, HOME_MACHINE};
use crate::home_id::HomeId;
use crate::session::version::{self, validate_machine_name};

/// The koto home a step names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepHome {
    pub id: String,
    /// The machine's name written beside the id, when it is a machine name.
    pub machine: Option<String>,
}

/// The last step in a part of a session's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastStep {
    /// The home it names, or `None` when it names none.
    Found(Option<StepHome>),
    /// It is a `koto session replace` that names no home.
    ReplacedUnnamed,
    /// The part holds no step.
    NotInPart,
    /// A line after the last step that could be read isn't an event, so it
    /// may have been a later step.
    Damaged,
}

/// The last step in `part`, the end of a session's log or all of it.
///
/// The part's first line is never looked at: it is the log's header, or a
/// line the part may start in the middle of. The end is read as koto reads a
/// log: a last line that isn't an event was never finished and doesn't count,
/// and several events on the last line are those events.
pub fn last_step(part: &[u8]) -> LastStep {
    match find_last_step(part) {
        Ok(Some((_, step))) => match home_of(&step) {
            None if step["type"] == "session_absorbed" => LastStep::ReplacedUnnamed,
            home => LastStep::Found(home),
        },
        Ok(None) => LastStep::NotInPart,
        Err(DamagedLine) => LastStep::Damaged,
    }
}

/// The line in `part` that holds its last step, as [`last_step`] finds it.
/// `None` when it finds none.
pub fn last_step_line(part: &[u8]) -> Option<&[u8]> {
    find_last_step(part).ok().flatten().map(|(line, _)| line)
}

/// A line that isn't an event, where one that is was needed.
struct DamagedLine;

/// The last step's line and the step.
type StepLine<'a> = (&'a [u8], Value);

fn find_last_step(part: &[u8]) -> Result<Option<StepLine<'_>>, DamagedLine> {
    let Some(start) = part.iter().position(|&b| b == b'\n') else {
        return Ok(None);
    };
    let lines = part[start + 1..]
        .rsplit(|&b| b == b'\n')
        .map(|line| line.trim_ascii())
        .filter(|line| !line.is_empty());
    for (from_end, line) in lines.enumerate() {
        let events = match events_on(line) {
            Some(events) if from_end == 0 || events.len() == 1 => events,
            None if from_end == 0 => continue,
            _ => return Err(DamagedLine),
        };
        if let Some(step) = events.into_iter().rev().find(is_step_line) {
            return Ok(Some((line, step)));
        }
    }
    Ok(None)
}

/// The machine name in a session's log, as far as `part` tells: the one its
/// latest import records, else the one its start does, by the rule of
/// [`crate::engine::types::producing_machine`]. The outer `None` is a part
/// that holds neither event, the inner one an event without a usable name.
/// The part's first line isn't looked at, as in [`last_step`].
pub fn machine_named(part: &[u8]) -> Option<Option<String>> {
    const IMPORTED: (&str, &str) = ("session_imported", "machine_name");
    const STARTED: (&str, &str) = ("workflow_initialized", "machine");
    let part = String::from_utf8_lossy(part);
    let recorded = |(kind, field): (&str, &str)| {
        part.lines()
            .skip(1)
            .filter(|line| line.contains(kind))
            .filter_map(|line| events_on(line.as_bytes()))
            .flatten()
            .filter(|event| event["type"] == kind)
            .last()
            .map(|event| {
                event["payload"][field]
                    .as_str()
                    .filter(|name| validate_machine_name(name).is_ok())
                    .map(str::to_string)
            })
    };
    recorded(IMPORTED).or_else(|| recorded(STARTED))
}

/// Whether `part` holds a cancel of the session, wherever in it. The part's
/// first line isn't looked at, as in [`last_step`].
pub fn is_cancelled(part: &[u8]) -> bool {
    const CANCELLED: &str = "workflow_cancelled";
    String::from_utf8_lossy(part)
        .lines()
        .skip(1)
        .filter(|line| line.contains(CANCELLED))
        .filter_map(|line| events_on(line.as_bytes()))
        .flatten()
        .any(|event| event["type"] == CANCELLED)
}

/// The events on `line`, a log's line without its newline, or `None` when something on it isn't one.
fn events_on(line: &[u8]) -> Option<Vec<Value>> {
    serde_json::Deserializer::from_slice(line)
        .into_iter::<Value>()
        .map(|value| value.ok().filter(|v| v["type"].is_string()))
        .collect()
}

fn is_step_line(event: &Value) -> bool {
    is_step(
        event["type"].as_str().unwrap_or_default(),
        event["payload"]["state"].as_str(),
    )
}

/// The home `step` names. An empty id is none, and so is one that isn't text.
fn home_of(step: &Value) -> Option<StepHome> {
    let id = step[HOME_ID].as_str().filter(|id| !id.is_empty())?;
    let machine = step[HOME_MACHINE]
        .as_str()
        .filter(|name| validate_machine_name(name).is_ok());
    Some(StepHome {
        id: id.to_string(),
        machine: machine.map(str::to_string),
    })
}

/// What this koto home and its machine are known by.
#[derive(Debug, Clone)]
pub struct ThisHome {
    pub id: HomeId,
    /// The id this machine writes into a session's version record.
    pub machine_id: String,
    /// The name koto uses for this machine now.
    pub name: String,
    /// The other names it may have used: any of the sources a machine's name
    /// is taken from.
    pub other_names: Vec<String>,
}

impl ThisHome {
    /// This process's. Reads only: a machine id that isn't configured yet is
    /// the one koto would write.
    pub fn now() -> Self {
        let hostname = version::get_hostname();
        let configured = version::user_config_machine_name();
        let other_names = [
            std::env::var("KOTO_MACHINE_NAME").ok(),
            configured.and_then(|name| name.as_str().map(str::to_string)),
            Some(version::coerce_machine_name(&hostname)),
        ];
        ThisHome {
            id: crate::home_id::here(),
            machine_id: version::machine_id_quietly(),
            name: version::machine_name_quietly(),
            other_names: other_names
                .into_iter()
                .flatten()
                .filter(|name| validate_machine_name(name).is_ok())
                .collect(),
        }
    }

    fn is_named(&self, name: &str) -> bool {
        self.name == name || self.other_names.iter().any(|other| other == name)
    }
}

/// What a session's version record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionRecord {
    /// There is none.
    Absent,
    /// There is one koto can't read.
    Unreadable,
    /// The id of the machine that wrote it last.
    By(String),
}

/// Where a session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Here,
    Elsewhere {
        /// The other machine's name, known only from beside an id.
        machine: Option<String>,
        /// Whether the step names this very machine, so it may have been
        /// taken in this home before the home got another id. A name can be
        /// the same on two machines: it decides what the refusal suggests,
        /// never the place.
        maybe_before_a_new_id: bool,
    },
    /// Neither the log nor the version record names a home or a machine.
    Unsaid,
    Unknown(Doubt),
}

/// Why koto can't tell where a session runs, from what it has read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doubt {
    /// The step names the id this home was copied with.
    CopiedHome,
    /// The step names this home's id, and the system gives no identifier to
    /// check that id against.
    NoSystemIdentifier,
    /// This home's id file can't be opened or is damaged.
    HomeIdFile,
    /// The session's version record can't be read.
    VersionRecord,
    /// This machine wrote the version record last, and the log names another
    /// machine.
    LogNamesAnother { name: String },
    /// The log names this machine, and another one wrote the version record
    /// last.
    AnotherWroteLast,
    /// It replaced another session, and its log doesn't say in which home. The
    /// version record doesn't tell either: a machine that only added a context
    /// key writes it too.
    Replaced,
}

/// Where the session runs whose last step names `home`.
pub fn by_home(home: &StepHome, here: &ThisHome) -> Place {
    let doubt = match &here.id {
        HomeId::Ok(id) | HomeId::NoSystemIdentifier(id) if *id == home.id => return Place::Here,
        HomeId::Copied(id) if *id == home.id => Doubt::CopiedHome,
        HomeId::Unreadable(Some(id)) if *id == home.id => Doubt::NoSystemIdentifier,
        HomeId::Unreadable(None) => Doubt::HomeIdFile,
        HomeId::Ok(_)
        | HomeId::NoSystemIdentifier(_)
        | HomeId::None
        | HomeId::Copied(_)
        | HomeId::Unreadable(Some(_)) => {
            return Place::Elsewhere {
                machine: home.machine.clone(),
                maybe_before_a_new_id: home.machine.as_deref() == Some(here.name.as_str()),
            }
        }
    };
    Place::Unknown(doubt)
}

/// Where the session runs whose last step names no home: by its version
/// record and `named`, the machine name in its log. Both have to say the same
/// when both are there; one alone decides.
pub fn by_two_signs(record: &VersionRecord, named: Option<&str>, here: &ThisHome) -> Place {
    let wrote_last = match record {
        VersionRecord::Unreadable => return Place::Unknown(Doubt::VersionRecord),
        VersionRecord::Absent => None,
        VersionRecord::By(id) => Some(*id == here.machine_id),
    };
    match (wrote_last, named.map(|name| (name, here.is_named(name)))) {
        (None, None) => Place::Unsaid,
        (Some(true), None | Some((_, true))) | (None, Some((_, true))) => Place::Here,
        (Some(false), None | Some((_, false))) | (None, Some((_, false))) => Place::Elsewhere {
            machine: None,
            maybe_before_a_new_id: false,
        },
        (Some(true), Some((name, false))) => Place::Unknown(Doubt::LogNamesAnother {
            name: name.to_string(),
        }),
        (Some(false), Some((_, true))) => Place::Unknown(Doubt::AnotherWroteLast),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"schema_version":1,"workflow":"s"}"#;
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn line(kind: &str, home: Option<(&str, &str)>) -> String {
        let mut event = serde_json::json!({
            "seq": 1, "timestamp": "2025-01-01T00:00:00Z", "type": kind, "payload": {},
        });
        if let Some((id, machine)) = home {
            event[HOME_ID] = id.into();
            event[HOME_MACHINE] = machine.into();
        }
        event.to_string()
    }

    fn log(lines: &[String]) -> Vec<u8> {
        format!("{HEADER}\n{}\n", lines.join("\n")).into_bytes()
    }

    fn found(id: &str, machine: &str) -> LastStep {
        LastStep::Found(Some(home(id, Some(machine))))
    }

    fn home(id: &str, machine: Option<&str>) -> StepHome {
        StepHome {
            id: id.to_string(),
            machine: machine.map(str::to_string),
        }
    }

    fn this(id: HomeId) -> ThisHome {
        ThisHome {
            id,
            machine_id: "m-here".to_string(),
            name: "here".to_string(),
            other_names: vec!["here-before".to_string(), "host".to_string()],
        }
    }

    fn elsewhere(machine: Option<&str>) -> Place {
        Place::Elsewhere {
            machine: machine.map(str::to_string),
            maybe_before_a_new_id: false,
        }
    }

    #[test]
    fn the_last_step_counts_and_what_isnt_a_step_doesnt() {
        let log = log(&[
            line("workflow_initialized", Some((A, "a"))),
            line("transitioned", Some((B, "b"))),
            line("context_added", Some((A, "a"))),
            line("execution_anchor_adopted", None),
        ]);
        assert_eq!(last_step(&log), found(B, "b"));
    }

    /// An older koto's step says nothing about a home, and that is the
    /// answer: the id before it is out of date.
    #[test]
    fn a_step_without_an_id_makes_the_ids_before_it_out_of_date() {
        let log = log(&[
            line("workflow_initialized", Some((A, "a"))),
            line("transitioned", None),
        ]);
        assert_eq!(last_step(&log), LastStep::Found(None));
    }

    #[test]
    fn the_name_in_the_log_is_the_last_import_s_else_the_start_s() {
        let named = |kind: &str, field: &str, name: Value| {
            serde_json::json!({"seq": 1, "type": kind, "payload": {field: name}}).to_string()
        };
        let start = named("workflow_initialized", "machine", "a".into());
        let imported = |name: Value| named("session_imported", "machine_name", name);
        let of = |lines: &[String]| machine_named(&log(lines));
        let some = |name: &str| Some(Some(name.to_string()));

        assert_eq!(of(std::slice::from_ref(&start)), some("a"));
        assert_eq!(
            of(&[start.clone(), imported("b".into()), imported("c".into())]),
            some("c")
        );
        // The latest import decides, also when it has no usable name.
        assert_eq!(of(&[start.clone(), imported(Value::Null)]), Some(None));
        assert_eq!(of(&[start, imported("no name".into())]), Some(None));
        // The words of an event in another one's payload name nothing.
        let quoted = serde_json::json!({
            "seq": 1, "type": "context_added", "payload": {"key": "session_imported"},
        });
        assert_eq!(of(&[quoted.to_string()]), None);
    }

    #[test]
    fn a_note_about_a_request_is_passed_over() {
        let note = serde_json::json!({
            "seq": 2, "type": "evidence_submitted",
            "payload": {"state": "request_store.wake"}, "home_id": B,
        });
        let log = log(&[line("transitioned", Some((A, "a"))), note.to_string()]);
        assert_eq!(last_step(&log), found(A, "a"));
    }

    /// A repair of this home's copy, and the note that somebody saw it, move
    /// no session, whatever home a line of them names.
    #[test]
    fn a_repaired_copy_doesnt_move_the_session() {
        let step = line("transitioned", Some((A, "a")));
        let cut = line("log_tail_cut", Some((B, "b")));
        let seen = line("log_tail_seen", Some((B, "b")));
        assert_eq!(last_step(&log(&[step.clone(), cut.clone()])), found(A, "a"));
        assert_eq!(last_step(&log(&[step, cut, seen])), found(A, "a"));
    }

    /// A part of a log may start inside a line, and what is left of that line
    /// can read as an event of its own.
    #[test]
    fn the_line_a_part_starts_in_is_never_read() {
        let step = line("transitioned", Some((A, "a")));
        let other = line("context_added", None);
        assert_eq!(
            last_step(format!("{step}\n{other}\n").as_bytes()),
            LastStep::NotInPart
        );
        assert_eq!(last_step(step.as_bytes()), LastStep::NotInPart);
        assert_eq!(last_step(b""), LastStep::NotInPart);
        let cut = format!("{}\n{step}\n{other}\n", &other[7..]);
        assert_eq!(last_step(cut.as_bytes()), found(A, "a"));
    }

    #[test]
    fn a_last_line_that_was_never_finished_doesnt_count() {
        let step = line("transitioned", Some((A, "a")));
        let next = line("transitioned", Some((B, "b")));
        let torn = format!("{HEADER}\n{step}\n{}", &next[..next.len() - 4]);
        assert_eq!(last_step(torn.as_bytes()), found(A, "a"));
    }

    #[test]
    fn events_on_one_last_line_are_read_in_their_order() {
        let merged = format!(
            "{}{}{}",
            line("transitioned", Some((A, "a"))),
            line("gate_evaluated", Some((B, "b"))),
            line("context_added", None)
        );
        assert_eq!(last_step(&log(&[merged])), found(B, "b"));
    }

    #[test]
    fn a_damaged_line_after_the_last_step_leaves_it_open() {
        let step = line("transitioned", Some((A, "a")));
        let other = line("context_added", None);
        for damaged in ["not an event", r#"{"seq":2}"#, "[1]"] {
            let after = log(&[step.clone(), damaged.to_string(), other.clone()]);
            assert_eq!(last_step(&after), LastStep::Damaged, "{damaged}");
            // Before the last step it changes nothing.
            let before = log(&[damaged.to_string(), step.clone(), other.clone()]);
            assert_eq!(last_step(&before), found(A, "a"), "{damaged}");
        }
    }

    #[test]
    fn a_step_s_fields_count_only_when_they_are_what_koto_writes() {
        let step = |id: Value, machine: Value| {
            let event = serde_json::json!({
                "seq": 1, "type": "rewound", "payload": {},
                "home_id": id, "home_machine": machine,
            });
            last_step(&log(&[event.to_string()]))
        };
        for id in [Value::Null, "".into(), 7.into()] {
            assert_eq!(step(id, "a".into()), LastStep::Found(None));
        }
        for name in [Value::Null, "".into(), "a b\u{1b}[31m".into()] {
            assert_eq!(step(A.into(), name), LastStep::Found(Some(home(A, None))));
        }
    }

    #[test]
    fn a_step_of_this_home_runs_here_whatever_the_machine_is_called() {
        for id in [HomeId::Ok(A.into()), HomeId::NoSystemIdentifier(A.into())] {
            for machine in [Some("here"), Some("renamed"), None] {
                assert_eq!(by_home(&home(A, machine), &this(id.clone())), Place::Here);
            }
        }
    }

    #[test]
    fn a_step_of_another_home_runs_there() {
        for id in [
            HomeId::Ok(A.into()),
            HomeId::NoSystemIdentifier(A.into()),
            HomeId::None,
        ] {
            let here = this(id);
            assert_eq!(by_home(&home(B, Some("b")), &here), elsewhere(Some("b")));
            assert_eq!(by_home(&home(B, None), &here), elsewhere(None));
        }
    }

    #[test]
    fn a_copied_home_runs_no_session_of_a_third_one() {
        let here = this(HomeId::Copied(A.into()));
        assert_eq!(by_home(&home(B, Some("b")), &here), elsewhere(Some("b")));
    }

    #[test]
    fn a_step_of_the_home_this_one_was_copied_from_is_in_doubt() {
        let here = this(HomeId::Copied(A.into()));
        assert_eq!(
            by_home(&home(A, Some("a")), &here),
            Place::Unknown(Doubt::CopiedHome)
        );
    }

    #[test]
    fn this_home_s_id_with_nothing_to_check_it_against_is_in_doubt() {
        let here = this(HomeId::Unreadable(Some(A.into())));
        assert_eq!(
            by_home(&home(A, Some("here")), &here),
            Place::Unknown(Doubt::NoSystemIdentifier)
        );
        assert_eq!(by_home(&home(B, Some("b")), &here), elsewhere(Some("b")));
    }

    #[test]
    fn an_id_file_koto_cant_read_leaves_every_step_in_doubt() {
        let here = this(HomeId::Unreadable(None));
        for id in [A, B] {
            assert_eq!(
                by_home(&home(id, Some("b")), &here),
                Place::Unknown(Doubt::HomeIdFile)
            );
        }
    }

    /// The hint for a home that got a new id: only for the name koto uses for
    /// this machine now, and never a reason to record.
    #[test]
    fn a_step_of_a_machine_with_this_name_may_be_from_before_a_new_id() {
        let here = this(HomeId::Ok(A.into()));
        for (machine, maybe) in [("here", true), ("here-before", false), ("b", false)] {
            assert_eq!(
                by_home(&home(B, Some(machine)), &here),
                Place::Elsewhere {
                    machine: Some(machine.to_string()),
                    maybe_before_a_new_id: maybe,
                }
            );
        }
    }

    #[test]
    fn without_an_id_the_two_signs_have_to_agree() {
        let ours = VersionRecord::By("m-here".to_string());
        let theirs = VersionRecord::By("m-there".to_string());
        let another = Place::Unknown(Doubt::LogNamesAnother {
            name: "there".to_string(),
        });
        let rows = [
            (&ours, Some("here"), Place::Here),
            (&ours, Some("here-before"), Place::Here),
            (&ours, Some("host"), Place::Here),
            (&ours, None, Place::Here),
            (&ours, Some("there"), another),
            (&theirs, Some("there"), elsewhere(None)),
            (&theirs, None, elsewhere(None)),
            (
                &theirs,
                Some("here"),
                Place::Unknown(Doubt::AnotherWroteLast),
            ),
            (&VersionRecord::Absent, Some("here"), Place::Here),
            (&VersionRecord::Absent, Some("there"), elsewhere(None)),
            (&VersionRecord::Absent, None, Place::Unsaid),
        ];
        // The home's own id plays no part, not even in a copied home.
        for id in [
            HomeId::None,
            HomeId::Ok(A.into()),
            HomeId::Copied(A.into()),
            HomeId::Unreadable(None),
        ] {
            for (record, named, place) in &rows {
                assert_eq!(
                    by_two_signs(record, *named, &this(id.clone())),
                    *place,
                    "{record:?} {named:?} {id:?}"
                );
            }
        }
    }

    /// Only the replace's own line has its rule: a later step without an id
    /// is any other step.
    #[test]
    fn a_replace_that_names_no_home_is_told_apart() {
        let replaced = |home| line("session_absorbed", home);
        let started = line("workflow_initialized", Some((A, "a")));
        let last = |lines: &[String]| last_step(&log(lines));
        assert_eq!(
            last(&[started.clone(), replaced(None)]),
            LastStep::ReplacedUnnamed
        );
        assert_eq!(last(&[started, replaced(Some((B, "b")))]), found(B, "b"));
        assert_eq!(
            last(&[replaced(None), line("transitioned", None)]),
            LastStep::Found(None)
        );
    }

    #[test]
    fn a_version_record_koto_cant_read_is_never_none() {
        for named in [None, Some("here"), Some("there")] {
            assert_eq!(
                by_two_signs(
                    &VersionRecord::Unreadable,
                    named,
                    &this(HomeId::Ok(A.into()))
                ),
                Place::Unknown(Doubt::VersionRecord)
            );
        }
    }
}
