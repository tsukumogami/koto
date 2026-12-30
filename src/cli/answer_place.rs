//! The check before `koto decisions answer` records a person's answer: it is
//! recorded in the koto home where the asking session runs, and refused in
//! every other one, whichever way the person gave it.
//!
//! It runs before anything else looks at the question or the answer, since
//! the copy of the question here may be old, and before anything is written,
//! here or in the store. [`crate::decisions::place_read`] finds out where the
//! session runs; this module says when to ask, how long that may take, and
//! what a refusal tells the person.
//!
//! An answer a session gives itself, a settle and a withdrawal aren't a
//! person's, and a local store has only one koto home: neither is checked.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;

use super::decisions::{refuse, AnswerArgs};
use super::{store_guard, Command, DecisionsSubcommand};
use crate::decisions::decider::Observed;
use crate::decisions::place::Doubt;
use crate::decisions::place_read::{look_up, Course, Followed, Found, Outcome, Unread};
use crate::decisions::{codes, is_decision_id, DecisionError};
use crate::engine::persistence::read_header;
use crate::home_id::{self, HomeId};
use crate::session::cloud::CloudBackend;
use crate::session::remote_feed::FailureClass;
use crate::session::state_file_name;

/// How long after the command started a refusal has to be out at the latest.
const LIMIT: Duration = Duration::from_secs(6);

/// How much of [`LIMIT`] is left for what follows the last request. That is
/// only reading what came and printing the refusal; the rest is for a machine
/// under load.
const AFTER_REQUESTS: Duration = Duration::from_millis(500);

/// The part of the CLI guide a refusal points to when no command is safe to
/// suggest.
const GUIDE: &str = "\"Where a person's answer is recorded\" in koto's CLI guide";

/// Refuse `command` when it records a person's answer and the asking session
/// doesn't run in this koto home, or koto can't tell. `started` is when the
/// command did.
pub(super) fn refuse_if_elsewhere(command: &Command, started: Instant) {
    let Command::Decisions {
        subcommand: DecisionsSubcommand::Answer { name, id, answer },
    } = command
    else {
        return;
    };
    if !is_a_persons(name, id, answer) {
        return;
    }
    // Only an anchor takes an answer to its own question. A workflow session
    // refuses one in every koto home, so there is nothing to look up.
    if answer.in_session.as_deref() == Some(name) && is_a_workflow_session(name) {
        return;
    }
    // `--allow-store-mismatch` keeps a write on this host, where nothing says
    // where a session of another store runs.
    store_guard::refuse_if_store_mismatch(command);
    // Settings that can't be used are refused where the command itself needs
    // them.
    let Ok((_, Some(config))) = super::session::needed_store() else {
        return;
    };
    let Ok(backend) = std::env::current_dir()
        .map_err(anyhow::Error::from)
        .and_then(|dir| CloudBackend::new(&dir, &config))
    else {
        return;
    };
    // An agent that calls the program route is told so first, as ever.
    if answer.program.is_some() && Observed::from_env(&backend).agent_signal().is_some() {
        return;
    }
    let until = started + LIMIT - AFTER_REQUESTS;
    let Ok(found) = look_up(&backend, &config, name, id, until) else {
        return;
    };
    if let Some(refusal) = refusal(&found, &ThisId::now()) {
        refuse("decisions answer", &refusal);
    }
}

/// Whether this is a person's answer, as far as its arguments tell. One whose
/// question can't exist is left to the command's own refusal.
fn is_a_persons(name: &str, id: &str, answer: &AnswerArgs) -> bool {
    answer.outcome == "answered"
        && answer
            .by
            .as_deref()
            .is_some_and(|by| by.starts_with("person:"))
        && is_decision_id(id)
        && crate::discover::validate_workflow_name(name).is_ok()
}

/// Whether the copy of `name` here says that it is a workflow session. False
/// for an anchor, and when koto can't tell.
fn is_a_workflow_session(name: &str) -> bool {
    super::session::needed_store().is_ok_and(|(sessions, _)| says_workflow(&sessions, name))
}

/// [`is_a_workflow_session`] in the store kept at `sessions`. A kind this
/// build doesn't know leaves it open.
fn says_workflow(sessions: &Path, name: &str) -> bool {
    let log = sessions.join(name).join(state_file_name(name));
    read_header(&log).is_ok_and(|header| header.kind.is_none())
}

/// What a refusal says of this koto home's own id.
struct ThisId {
    id: HomeId,
    file: PathBuf,
    /// Whether the file is there and can't be opened, so it may hold a good
    /// id.
    cant_open: bool,
}

impl ThisId {
    fn now() -> Self {
        let root = crate::koto_home::koto_home().unwrap_or_default();
        ThisId {
            id: home_id::here(),
            cant_open: home_id::open_error(&root).is_some(),
            file: root.join(home_id::HOME_ID_FILE),
        }
    }

    /// Why the id file can't be used, and what helps.
    fn unusable(&self) -> String {
        let file = self.file.display();
        if self.cant_open {
            format!("koto can't open {file}, which holds this koto home's id. Make it readable")
        } else {
            format!(
                "{file}, which holds this koto home's id, is damaged. A person can give this \
                 koto home a new id with `koto session new-home-id`"
            )
        }
    }
}

/// The refusal `found` calls for, or `None` when the answer may be recorded
/// or the command's own checks refuse it.
fn refusal(found: &Found, this: &ThisId) -> Option<DecisionError> {
    let session = &found.session;
    let (code, message, detail) = match &found.outcome {
        Outcome::Record | Outcome::NotFound => return None,
        Outcome::Elsewhere {
            machine,
            log_names,
            may_tick_here,
        } => (
            codes::SESSION_ELSEWHERE,
            elsewhere(
                session,
                machine.as_deref(),
                log_names.as_deref(),
                *may_tick_here,
            ),
            ("machine", json!(machine)),
        ),
        Outcome::Unread(unread) => (
            codes::SESSION_PLACE_UNREAD,
            place_unread(session, unread, this),
            ("reason", json!(unread.reason())),
        ),
    };
    let mut refusal = DecisionError::new(code, message);
    refusal.details = vec![("session", json!(session)), detail];
    Some(refusal)
}

fn elsewhere(
    session: &str,
    machine: Option<&str>,
    log_names: Option<&str>,
    may_tick_here: bool,
) -> String {
    let at = match (machine, log_names) {
        (Some(machine), _) => format!("on machine '{machine}'"),
        (None, Some(name)) => format!(
            "machine not known; its log says it was started on or last imported to '{name}'"
        ),
        (None, None) => "machine not known".to_string(),
    };
    let mut message = format!(
        "'{session}' runs in another koto home ({at}), and a person's answer is recorded where \
         the asking session runs. Nothing was recorded. Give the answer there"
    );
    if may_tick_here {
        message.push_str(&format!(
            ". If this koto home got a new id since the session's last step, run `koto next \
             {session}` here once, then answer again"
        ));
    }
    message
}

fn place_unread(session: &str, unread: &Unread, this: &ThisId) -> String {
    let (why, what_helps) = match unread {
        Unread::Store(class) => {
            let (why, what_helps) = store_failed(*class);
            (why.to_string(), what_helps.to_string())
        }
        Unread::Log => (
            "koto can't read the end of its log".to_string(),
            "Waiting doesn't help: raise the question again in another session".to_string(),
        ),
        Unread::BothChanged { may_flush, .. } => (
            "the copy here has a step koto didn't find in the store's".to_string(),
            if *may_flush {
                format!(
                    "The step has to reach the store first: run `koto session flush {session}` \
                     here, then answer again. The flush is refused when both copies have changed: \
                     see {GUIDE}"
                )
            } else {
                format!("Both copies may have changed: see {GUIDE}")
            },
        ),
        Unread::AnotherSession { .. } => (
            "the store holds another session of that name than this machine does".to_string(),
            format!(
                "Waiting doesn't help: raise the question again in another session. {}",
                no_writes(session)
            ),
        ),
        Unread::LogGone { .. } => (
            "the store held its log and no longer does".to_string(),
            format!(
                "Raise the question again in another session. {}",
                no_writes(session)
            ),
        ),
        Unread::NotFollowed { how, name } => not_followed(session, *how, name.as_deref()),
        Unread::TwoPlaces {
            folder,
            folder_is_here,
            ..
        } => (
            "its log is in two places of the store".to_string(),
            in_its_folder(folder, *folder_is_here),
        ),
        Unread::NoLog { raised_on } => (
            "the question is on this machine, but the session's log is neither here nor in the \
             store under this folder"
                .to_string(),
            format!(
                "Answer on the machine where it runs, from the session's own folder{}",
                raised_on.as_ref().map_or(String::new(), |machine| format!(
                    ". The question was raised on machine '{machine}'"
                ))
            ),
        ),
        Unread::TooFarBack { course } => (
            "koto didn't find its last step in the part of its log it read".to_string(),
            where_it_runs(session, *course),
        ),
        Unread::Doubt {
            doubt,
            course,
            nothing_missing,
            as_last_synced,
        } => in_doubt(
            session,
            doubt,
            *course,
            *nothing_missing,
            *as_last_synced,
            this,
        ),
    };
    format!("koto can't tell where '{session}' runs: {why}. Nothing was recorded. {what_helps}")
}

/// For a copy whose log isn't the one the store holds, or may not be: a command
/// that writes to it could put it in the place of another session's log.
fn no_writes(session: &str) -> String {
    format!("Run no command that writes to '{session}' from this machine")
}

/// The session that took this one's place isn't found.
fn not_followed(session: &str, how: Followed, name: Option<&str>) -> (String, String) {
    let other = name.map_or("another session".to_string(), |name| format!("'{name}'"));
    let why = match how {
        Followed::Superseded => format!("{other} took its place"),
        Followed::Replaced if name == Some(session) => {
            "a new session of that name replaced it".to_string()
        }
        Followed::Replaced => format!("{other} replaced it"),
        Followed::Imported => format!("it was imported as {other}"),
    };
    let mut what_helps = "Raise the question again in another session".to_string();
    if how == Followed::Superseded {
        what_helps.push_str(&format!(
            ". If `koto init` broke off while it started {other}, run the same command again on \
             the machine where it was started, then answer again"
        ));
    }
    (
        format!("{why}, and koto didn't find that session"),
        what_helps,
    )
}

fn store_failed(class: FailureClass) -> (&'static str, &'static str) {
    match class {
        FailureClass::Unreachable => (
            "the store can't be reached",
            "Try again once the network is back",
        ),
        FailureClass::Timeout => (
            "finding out took too long",
            "Give the answer on the machine where the session runs, or try again here once the \
             network is back",
        ),
        FailureClass::Throttled => (
            "the store turns requests away for now",
            "Try again in a few minutes",
        ),
        FailureClass::Denied => (
            "the store refused this machine",
            "Check this machine's access to the store",
        ),
    }
}

/// What settles where the session runs, or gets the question answered, when
/// it is its own machine that has to say so.
fn where_it_runs(session: &str, course: Course) -> String {
    match course {
        Course::Ticks => format!(
            "On the machine where it runs, run `koto next {session}` once, then answer there"
        ),
        Course::Ended => {
            "It has ended: raise the question again in a session that is still running".to_string()
        }
        Course::Anchor => "Answer on the machine where this agent session runs".to_string(),
        Course::Unsure => format!(
            "The store's log may be another session's than the copy here, so raise the question \
             again in another session. {}",
            no_writes(session)
        ),
    }
}

/// How to answer from the session's own folder, where koto knows which of two
/// places in the store is the session's. It knows by the folder's path, so one
/// made again will do. No command is named: nothing was read of the two logs,
/// and if the name was used again, one that writes there could take over
/// another session's.
fn in_its_folder(folder: &Path, is_here: bool) -> String {
    let folder = folder.display();
    if is_here {
        return format!("On the machine where it runs, go to {folder} and answer there");
    }
    format!(
        "There is no folder {folder} on this machine. If this is the machine where it runs, make \
         that folder again, even an empty one, and answer there. If it runs on another machine, \
         answer there, in that folder"
    )
}

/// What follows a repair of this home's id: the steps before it name another
/// one, so the session has to take a step here first.
fn once_it_has_an_id(session: &str, course: Course) -> String {
    match course {
        Course::Ticks => format!(
            ". Then, only if the session runs here, run `koto next {session}` here once and \
             answer again"
        ),
        Course::Ended | Course::Anchor | Course::Unsure => {
            format!(". {}", where_it_runs(session, course))
        }
    }
}

/// [`where_it_runs`], after what this home's own id needs first if it's
/// damaged or was copied along: a step taken here would carry none.
fn after_a_repair(session: &str, course: Course, this: &ThisId) -> String {
    let what_helps = where_it_runs(session, course);
    match this.id {
        HomeId::Unreadable(None) => format!("{}. {what_helps}", this.unusable()),
        HomeId::Copied(_) => format!(
            "This koto home's id was copied from another machine, or this machine's identifier \
             changed. A person can give this koto home an id of its own with `koto session \
             new-home-id`. {what_helps}"
        ),
        HomeId::Ok(_)
        | HomeId::NoSystemIdentifier(_)
        | HomeId::None
        | HomeId::Unreadable(Some(_)) => what_helps,
    }
}

/// Why koto can't tell, and what helps.
fn in_doubt(
    session: &str,
    doubt: &Doubt,
    course: Course,
    nothing_missing: bool,
    as_last_synced: bool,
    this: &ThisId,
) -> (String, String) {
    match doubt {
        Doubt::CopiedHome => (
            "its last step names an id that this koto home shares with the one it was copied \
             from, or this machine's identifier changed"
                .to_string(),
            format!(
                "A person can give this koto home an id of its own with `koto session \
                 new-home-id`{}",
                once_it_has_an_id(session, course)
            ),
        ),
        Doubt::NoSystemIdentifier => (
            format!(
                "this system gives no identifier to check {} against",
                this.file.display()
            ),
            "Answer again once the identifier is back".to_string(),
        ),
        Doubt::HomeIdFile => (
            "this koto home's id can't be read".to_string(),
            format!(
                "{}{}",
                this.unusable(),
                if this.cant_open {
                    ", then answer again".to_string()
                } else {
                    once_it_has_an_id(session, course)
                }
            ),
        ),
        Doubt::VersionRecord => (
            "koto can't read its version record".to_string(),
            if as_last_synced {
                format!(
                    "This replaces the store's copy with the one of the machine it's run on, \
                     and anything newer in the store is lost, so only on the machine where the \
                     session last worked: `koto session resolve {session} --keep local`. Then \
                     answer again"
                )
            } else {
                format!("Waiting doesn't help: see {GUIDE}")
            },
        ),
        Doubt::LogNamesAnother { name } => (
            format!("this machine wrote to it last, but its log names '{name}'"),
            match (&this.id, course) {
                // The file is in order, so `new-home-id` refuses, and a step
                // taken before the identifier is back carries no id either.
                (HomeId::Unreadable(Some(_)), Course::Ticks) => format!(
                    "This system gives no identifier to check {} against. Once the identifier \
                     is back, run `koto next {session}` once on the machine where it runs, then \
                     answer there",
                    this.file.display()
                ),
                _ => after_a_repair(session, course, this),
            },
        ),
        Doubt::Replaced => (
            "it replaced another session, and nothing says in which koto home yet".to_string(),
            after_a_repair(session, course, this),
        ),
        Doubt::AnotherWroteLast if nothing_missing => {
            let carried_on = match course {
                Course::Ticks => format!(
                    ". If it was carried on elsewhere, run `koto next {session}` there and \
                     answer there"
                ),
                Course::Ended => String::new(),
                Course::Anchor | Course::Unsure => {
                    format!(". {}", where_it_runs(session, course))
                }
            };
            (
                "its log names this machine, but another one wrote to it last".to_string(),
                format!(
                    "Only if it runs here: `koto session resolve {session} --keep remote` takes \
                     over the store's copy; then answer again{carried_on}"
                ),
            )
        }
        Doubt::AnotherWroteLast => (
            "its log names this machine, but another one wrote to it last".to_string(),
            format!("Both copies may have changed, or this machine has none: see {GUIDE}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn this(id: HomeId, cant_open: bool) -> ThisId {
        ThisId {
            id,
            file: PathBuf::from("/root/home-id.json"),
            cant_open,
        }
    }

    fn refused(outcome: Outcome, this: &ThisId) -> DecisionError {
        let found = Found {
            session: "s".to_string(),
            outcome,
        };
        refusal(&found, this).unwrap()
    }

    fn doubt(doubt: Doubt, course: Course, holds: bool) -> Outcome {
        Outcome::Unread(Unread::Doubt {
            doubt,
            course,
            nothing_missing: holds,
            as_last_synced: holds,
        })
    }

    #[test]
    fn another_home_is_named_as_far_as_the_log_tells() {
        let ok = this(HomeId::None, false);
        let elsewhere = |machine: Option<&str>, log_names: Option<&str>, may_tick_here| {
            let refusal = refused(
                Outcome::Elsewhere {
                    machine: machine.map(str::to_string),
                    log_names: log_names.map(str::to_string),
                    may_tick_here,
                },
                &ok,
            );
            assert_eq!(refusal.code, "session_elsewhere");
            assert_eq!(
                refusal.details,
                [("session", json!("s")), ("machine", json!(machine))]
            );
            refusal.message
        };
        let named = elsewhere(Some("b"), Some("a"), false);
        assert!(named.contains("on machine 'b'"), "{named}");
        assert!(!named.contains("'a'"), "{named}");
        assert!(!named.contains("koto next"), "{named}");
        let from_log = elsewhere(None, Some("a"), false);
        assert!(from_log.contains("machine not known; "), "{from_log}");
        assert!(from_log.contains("last imported to 'a'"), "{from_log}");
        let unknown = elsewhere(None, None, false);
        assert!(unknown.contains("(machine not known)"), "{unknown}");
        let here = elsewhere(Some("a"), None, true);
        assert!(here.contains("got a new id since"), "{here}");
        assert!(here.contains("`koto next s` here once"), "{here}");
    }

    /// Every reason says that nothing was recorded, and only the commands that
    /// can help are named.
    #[test]
    fn a_place_that_cant_be_read_names_what_helps_and_nothing_else() {
        use Course::{Anchor, Ended, Ticks, Unsure};
        let ok = this(HomeId::None, false);
        let closed = this(HomeId::Unreadable(None), true);
        let damaged = this(HomeId::Unreadable(None), false);
        let copied = this(HomeId::Copied("id".into()), false);
        let unchecked = this(HomeId::Unreadable(Some("id".into())), false);
        let store = |class| Outcome::Unread(Unread::Store(class));
        let far = |course| Outcome::Unread(Unread::TooFarBack { course });
        let named = || Doubt::LogNamesAnother { name: "b".into() };
        let two_places = |folder_is_here| {
            Outcome::Unread(Unread::TwoPlaces {
                session: "s".to_string(),
                folder: PathBuf::from("/work"),
                folder_is_here,
            })
        };
        let no_log = |raised_on: Option<&str>| {
            let raised_on = raised_on.map(str::to_string);
            Outcome::Unread(Unread::NoLog { raised_on })
        };
        let not_followed = |how, name: Option<&str>| {
            let name = name.map(str::to_string);
            Outcome::Unread(Unread::NotFollowed { how, name })
        };
        let next = "`koto next s`";
        let new_id = "`koto session new-home-id`";
        let update = "`koto session update s --execution-dir <new folder>`";
        let local = "`koto session resolve s --keep local`";
        let remote = "`koto session resolve s --keep remote`";
        let flush = "`koto session flush s`";
        let commands = [next, new_id, update, local, remote, flush];
        let (only_next, only_new_id) = ([next], [new_id]);
        let (only_local, only_remote, only_flush) = ([local], [remote], [flush]);
        let (next_and_new_id, next_and_remote) = ([next, new_id], [next, remote]);
        let may_be_two = "The store's log may be another session's than the copy here, so raise \
                          the question again in another session. Run no command that writes to 's' \
                          from this machine";
        type Row<'a> = (Outcome, &'a ThisId, &'a str, &'a [&'a str], &'a str);
        let rows: Vec<Row> = vec![
            (
                store(FailureClass::Unreachable),
                &ok,
                "unreachable",
                &[],
                "once the network is back",
            ),
            (
                store(FailureClass::Timeout),
                &ok,
                "timeout",
                &[],
                "too long. Nothing was recorded. Give the answer on the machine where the \
                 session runs, or try again here once the network is back",
            ),
            (
                store(FailureClass::Throttled),
                &ok,
                "throttled",
                &[],
                "in a few minutes",
            ),
            (
                store(FailureClass::Denied),
                &ok,
                "denied",
                &[],
                "Check this machine's access",
            ),
            (
                Outcome::Unread(Unread::Log),
                &ok,
                "unreadable",
                &[],
                "raise the question again",
            ),
            (
                Outcome::Unread(Unread::BothChanged {
                    session: "s".into(),
                    may_flush: false,
                }),
                &ok,
                "unreadable",
                &[],
                GUIDE,
            ),
            (
                Outcome::Unread(Unread::BothChanged {
                    session: "s".into(),
                    may_flush: true,
                }),
                &ok,
                "unreadable",
                &only_flush,
                "refused when both copies have changed",
            ),
            (
                Outcome::Unread(Unread::AnotherSession {
                    session: "s".into(),
                }),
                &ok,
                "unreadable",
                &[],
                "holds another session of that name than this machine does. Nothing was \
                 recorded. Waiting doesn't help: raise the question again in another session. \
                 Run no command that writes to 's' from this machine",
            ),
            (
                Outcome::Unread(Unread::LogGone {
                    session: "s".into(),
                }),
                &ok,
                "unreadable",
                &[],
                "the store held its log and no longer does. Nothing was recorded. Raise the \
                 question again in another session. Run no command that writes to 's' from this \
                 machine",
            ),
            (
                not_followed(Followed::Superseded, Some("t")),
                &ok,
                "unreadable",
                &[],
                "'t' took its place, and koto didn't find that session. Nothing was recorded. \
                 Raise the question again in another session. If `koto init` broke off while it \
                 started 't', run the same command again on the machine where it was started",
            ),
            (
                not_followed(Followed::Superseded, None),
                &ok,
                "unreadable",
                &[],
                "another session took its place",
            ),
            (
                not_followed(Followed::Replaced, Some("s")),
                &ok,
                "unreadable",
                &[],
                "a new session of that name replaced it, and koto didn't find that session",
            ),
            (
                not_followed(Followed::Replaced, Some("t")),
                &ok,
                "unreadable",
                &[],
                "'t' replaced it, and koto didn't find that session",
            ),
            (
                not_followed(Followed::Replaced, None),
                &ok,
                "unreadable",
                &[],
                "another session replaced it, and koto didn't find that session",
            ),
            (
                not_followed(Followed::Imported, Some("t")),
                &ok,
                "unreadable",
                &[],
                "it was imported as 't', and koto didn't find that session",
            ),
            (
                two_places(true),
                &ok,
                "unreadable",
                &[],
                "On the machine where it runs, go to /work and answer there",
            ),
            (
                two_places(false),
                &ok,
                "unreadable",
                &[],
                "no folder /work on this machine. If this is the machine where it runs, make that \
                 folder again, even an empty one, and answer there. If it runs on another machine",
            ),
            (
                no_log(Some("b")),
                &ok,
                "unreadable",
                &[],
                "own folder. The question was raised on machine 'b'",
            ),
            (
                no_log(None),
                &ok,
                "unreadable",
                &[],
                "from the session's own folder",
            ),
            (far(Ticks), &ok, "unreadable", &only_next, "answer there"),
            (
                far(Ended),
                &ok,
                "unreadable",
                &[],
                "raise the question again",
            ),
            (
                far(Anchor),
                &ok,
                "unreadable",
                &[],
                "where this agent session runs",
            ),
            (far(Unsure), &ok, "unreadable", &[], may_be_two),
            (
                doubt(Doubt::Replaced, Unsure, false),
                &ok,
                "unreadable",
                &[],
                may_be_two,
            ),
            (
                doubt(named(), Unsure, false),
                &ok,
                "unreadable",
                &[],
                may_be_two,
            ),
            (
                doubt(Doubt::CopiedHome, Unsure, false),
                &ok,
                "copied_home",
                &only_new_id,
                may_be_two,
            ),
            (
                doubt(Doubt::HomeIdFile, Unsure, false),
                &damaged,
                "unreadable",
                &only_new_id,
                may_be_two,
            ),
            (
                doubt(Doubt::CopiedHome, Ticks, true),
                &ok,
                "copied_home",
                &next_and_new_id,
                "only if the session runs here",
            ),
            (
                doubt(Doubt::CopiedHome, Ended, true),
                &ok,
                "copied_home",
                &only_new_id,
                "raise the question again",
            ),
            (
                doubt(Doubt::NoSystemIdentifier, Ticks, true),
                &ok,
                "unreadable",
                &[],
                "once the identifier is back",
            ),
            (
                doubt(Doubt::HomeIdFile, Ticks, true),
                &closed,
                "unreadable",
                &[],
                "can't open /root/home-id.json",
            ),
            (
                doubt(Doubt::HomeIdFile, Ticks, true),
                &damaged,
                "unreadable",
                &next_and_new_id,
                "/root/home-id.json, which holds this koto home's id, is damaged",
            ),
            (
                doubt(Doubt::VersionRecord, Ticks, true),
                &ok,
                "unreadable",
                &only_local,
                "only on the machine where the session last worked",
            ),
            (
                doubt(Doubt::VersionRecord, Ticks, false),
                &ok,
                "unreadable",
                &[],
                GUIDE,
            ),
            (
                doubt(named(), Ticks, true),
                &ok,
                "unreadable",
                &only_next,
                "its log names 'b'",
            ),
            (
                doubt(named(), Ended, true),
                &ok,
                "unreadable",
                &[],
                "raise the question again",
            ),
            (
                doubt(named(), Ticks, true),
                &damaged,
                "unreadable",
                &next_and_new_id,
                "/root/home-id.json",
            ),
            (
                doubt(named(), Ticks, true),
                &copied,
                "unreadable",
                &next_and_new_id,
                "This koto home's id was copied from another machine, or this machine's identifier \
                 changed. ",
            ),
            (
                doubt(named(), Ended, true),
                &copied,
                "unreadable",
                &only_new_id,
                "raise the question again",
            ),
            (
                doubt(named(), Ticks, true),
                &unchecked,
                "unreadable",
                &only_next,
                "This system gives no identifier to check /root/home-id.json against. Once the \
                 identifier is back, run `koto next s` once on the machine where it runs, then \
                 answer there",
            ),
            (
                doubt(named(), Ended, true),
                &unchecked,
                "unreadable",
                &[],
                "Nothing was recorded. It has ended: raise the question again",
            ),
            (
                doubt(Doubt::Replaced, Ticks, true),
                &ok,
                "unreadable",
                &only_next,
                "it replaced another session",
            ),
            (
                doubt(Doubt::Replaced, Ended, true),
                &ok,
                "unreadable",
                &[],
                "raise the question again",
            ),
            (
                doubt(Doubt::Replaced, Ticks, true),
                &damaged,
                "unreadable",
                &next_and_new_id,
                "/root/home-id.json",
            ),
            (
                doubt(Doubt::Replaced, Ticks, true),
                &copied,
                "unreadable",
                &next_and_new_id,
                "This koto home's id was copied from another machine, or this machine's identifier \
                 changed. ",
            ),
            // When the log names this machine, one step settles it without an
            // identifier too.
            (
                doubt(Doubt::Replaced, Ticks, true),
                &unchecked,
                "unreadable",
                &only_next,
                "Nothing was recorded. On the machine where it runs, run `koto next s` once, then \
                 answer there",
            ),
            (
                doubt(Doubt::AnotherWroteLast, Ticks, true),
                &ok,
                "unreadable",
                &next_and_remote,
                "Only if it runs here",
            ),
            (
                doubt(Doubt::AnotherWroteLast, Ended, true),
                &ok,
                "unreadable",
                &only_remote,
                "Only if it runs here",
            ),
            (
                doubt(Doubt::AnotherWroteLast, Anchor, true),
                &ok,
                "unreadable",
                &only_remote,
                "where this agent session runs",
            ),
            (
                doubt(Doubt::AnotherWroteLast, Ticks, false),
                &ok,
                "unreadable",
                &[],
                GUIDE,
            ),
        ];
        for (outcome, this, reason, helps, says) in rows {
            let refusal = refused(outcome.clone(), this);
            let message = &refusal.message;
            assert_eq!(refusal.code, "session_place_unread");
            assert_eq!(
                refusal.details,
                [("session", json!("s")), ("reason", json!(reason))],
                "{message}"
            );
            assert!(message.contains("Nothing was recorded. "), "{message}");
            assert!(message.contains(says), "{message}");
            for command in commands {
                assert_eq!(
                    message.contains(command),
                    helps.contains(&command),
                    "{command}: {message}"
                );
            }
        }
    }

    #[test]
    fn only_a_header_that_says_so_is_a_workflow_sessions() {
        let sessions = tempfile::TempDir::new().unwrap();
        let says = |name: &str, header: &str| {
            std::fs::create_dir(sessions.path().join(name)).unwrap();
            let log = sessions.path().join(name).join(state_file_name(name));
            std::fs::write(log, format!("{header}\n")).unwrap();
            says_workflow(sessions.path(), name)
        };
        let header = |kind: &str| {
            format!(
                r#"{{"schema_version":1,"workflow":"s","template_hash":"h","created_at":"2026-01-01T00:00:00Z"{kind}}}"#
            )
        };
        assert!(says("workflow", &header("")));
        assert!(!says("anchor", &header(r#","kind":"anchor""#)));
        assert!(!says("unknown", &header(r#","kind":"a-later-kind""#)));
        assert!(!says("damaged", "{"));
        assert!(!says_workflow(sessions.path(), "missing"));
    }

    #[test]
    fn only_a_persons_answer_is_checked() {
        let answer = |by: Option<&str>, outcome: &str, given_in: Option<&str>| AnswerArgs {
            by: by.map(str::to_string),
            outcome: outcome.to_string(),
            in_session: given_in.map(str::to_string),
            ..AnswerArgs::default()
        };
        let person = Some("person:owner");
        let checked = |answer: &AnswerArgs| is_a_persons("s", "000000000001", answer);
        assert!(checked(&answer(person, "answered", Some("t"))));
        assert!(checked(&answer(person, "answered", None)));
        assert!(!checked(&answer(Some("session"), "answered", Some("t"))));
        assert!(!checked(&answer(None, "answered", Some("t"))));
        assert!(!checked(&answer(None, "settled", Some("s"))));
        assert!(!checked(&answer(None, "withdrawn", Some("s"))));
        assert!(checked(&answer(person, "answered", Some("s"))));
        for outcome in ["settled", "withdrawn"] {
            assert!(!checked(&answer(person, outcome, Some("t"))), "{outcome}");
        }
        let asked = answer(person, "answered", Some("t"));
        assert!(!is_a_persons("s", "1", &asked));
        assert!(!is_a_persons("../s", "000000000001", &asked));
    }
}
