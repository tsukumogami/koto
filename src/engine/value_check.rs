//! Whether a variable's value makes a command read from, or start in, a
//! folder koto fills from a bucket ([`crate::cache::in_bucket_filled_folder`]).
//!
//! Every value a tick substitutes into a command is looked at, whichever
//! event recorded it. The two runtime names are not: `{{SESSION_DIR}}` is the
//! session's own folder, which a template may name.
//!
//! A value is judged from the folder the command starts in, both on its own
//! and as the whole word it ends up in, since `scripts/{{X}}` and `{{X}}`
//! name different files. A path is looked for at every place in a word, since
//! a tool may read letters and a path written as one (`-sC{{X}}`). The words
//! are found by a short reading of shell syntax: quotes, `~`, and the
//! variables the command's environment sets. A
//! command that changes folder before it uses a value, or builds a path in a
//! shell variable of its own, can't be judged this way.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use regex::Regex;

use crate::engine::command_env::through_process_path;
use crate::engine::types::{Event, EventPayload};
use crate::template::types::VAR_REF_PATTERN;

/// A command that didn't run because of a variable's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueRefusal {
    /// The part of the state the command belongs to, such as `gate 'tests'`.
    pub place: String,
    /// The field the value is used in: `command` or `working_dir`.
    pub field: &'static str,
    /// The variable, or `None` when the field uses none.
    pub key: Option<String>,
}

impl ValueRefusal {
    /// The error a person reads. It names the session, the variable and what
    /// recorded it, and never prints the value.
    pub fn message(&self, session: &str, state: &str, recorded_by: Option<&str>) -> String {
        let source = match (&self.key, recorded_by) {
            (Some(key), Some(event)) => {
                format!("variable '{key}', recorded in its log by '{event}',")
            }
            (Some(key), None) => format!("variable '{key}', set earlier in this tick,"),
            (None, _) => "its recorded execution directory".to_string(),
        };
        format!(
            "session '{session}': {source} points the {} of {} in state '{state}' into a folder \
             koto keeps session data or compiled templates in, or through a process path, so it \
             did not run. Leave the session as it is, start a new one for the work, and check \
             who can write to the store",
            self.field, self.place,
        )
    }
}

/// The type of the event that last bound `key`, or `None` when no event did.
/// The order is the one `bindings_from_events` folds in.
pub fn recorded_by(events: &[Event], key: &str) -> Option<&'static str> {
    events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { variables, .. } if variables.contains_key(key) => {
            Some("workflow_initialized")
        }
        EventPayload::VariableCaptured { key: k, .. } if k == key => Some("variable_captured"),
        EventPayload::VariablesRebound { variables, .. } if variables.contains_key(key) => {
            Some("variables_rebound")
        }
        _ => None,
    })
}

/// Where one character of a substituted command came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum From {
    /// The template's own text.
    Template,
    /// A runtime name, or a variable of the command's environment.
    Known,
    /// A variable's value; the number is its reference's place in `keys`.
    Value(usize),
}

type Text = Vec<(char, From)>;

/// The variable whose value `command` can't run with, if there is one.
///
/// `runtime` holds the two runtime names, `value_of` gives a variable's value
/// in the tick's lookup order, `start` is the folder the command starts in
/// and `env` reads the command's environment.
pub fn unusable_value(
    command: &str,
    runtime: &HashMap<String, String>,
    value_of: &dyn Fn(&str) -> Option<String>,
    start: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let (text, keys) = substituted(command, runtime, value_of);
    if keys.is_empty() {
        return None;
    }
    let env = |name: &str| match name {
        "PWD" => Some(start.to_string_lossy().into_owned()),
        _ => env(name),
    };
    let home = env("HOME");
    let mut answers = HashMap::new();
    let mut absent = HashMap::new();
    let depth = own_folder_depth();
    for word in words(&text, &env) {
        for (from, to, begins) in pieces(&word) {
            let piece = &word[from..to];
            let Some(at) = piece.iter().position(|c| matches!(c.1, From::Value(_))) else {
                continue;
            };
            if begins == Begins::Inside {
                let first: String = piece
                    .iter()
                    .map(|c| c.0)
                    .take_while(|c| *c != '/')
                    .take(LONGEST_NAME + 1)
                    .collect();
                let gone = |name: &String| {
                    std::fs::symlink_metadata(start.join(name))
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                };
                if first.len() > LONGEST_NAME || *absent.entry(first).or_insert_with_key(gone) {
                    continue;
                }
            }
            let From::Value(key) = piece[at].1 else {
                continue;
            };
            // A number can name a process, as in `/proc/{{PID}}/status`.
            let number = piece
                .iter()
                .filter(|c| matches!(c.1, From::Value(_)))
                .all(|c| c.0.is_ascii_digit());
            let place = Place::of(resolved(piece, start, home.as_deref()), number, depth);
            let refused = *answers.entry(place).or_insert_with_key(Place::is_refused);
            // An earlier path the template itself wrote, with the value after
            // a separator: the value doesn't change what that path is.
            let templates_own = || {
                piece[..at]
                    .iter()
                    .position(|c| separates(*c))
                    .is_some_and(|end| {
                        let written = resolved(&piece[..end], start, home.as_deref());
                        crate::cache::in_bucket_filled_folder(&written)
                    })
            };
            if refused && !templates_own() {
                return Some(keys[key].clone());
            }
        }
    }
    None
}

/// `command` with every reference replaced and each character marked with
/// where it came from, and the variables used, in order. A reference nothing
/// binds stays as written, as it does in the command itself.
fn substituted(
    command: &str,
    runtime: &HashMap<String, String>,
    value_of: &dyn Fn(&str) -> Option<String>,
) -> (Text, Vec<String>) {
    let re = Regex::new(VAR_REF_PATTERN).expect("VAR_REF_PATTERN is a valid regex");
    let mut text = Text::new();
    let mut keys = Vec::new();
    let mut last = 0;
    for caps in re.captures_iter(command) {
        let whole = caps.get(0).expect("a match has a whole");
        text.extend(
            command[last..whole.start()]
                .chars()
                .map(|c| (c, From::Template)),
        );
        last = whole.end();
        let key = &caps[1];
        if let Some(value) = runtime.get(key) {
            text.extend(value.chars().map(|c| (c, From::Known)));
        } else if let Some(value) = value_of(key) {
            let from = From::Value(keys.len());
            keys.push(key.to_string());
            text.extend(value.chars().map(|c| (c, from)));
        } else {
            text.extend(whole.as_str().chars().map(|c| (c, From::Template)));
        }
    }
    text.extend(command[last..].chars().map(|c| (c, From::Template)));
    (text, keys)
}

/// The words of a command: split at unquoted blanks and at the characters
/// that end a command, with quotes removed and environment variables
/// replaced. A quoted word keeps its blanks; [`pieces`] splits it further,
/// because what is inside may be a command itself.
fn words(text: &Text, env: &dyn Fn(&str) -> Option<String>) -> Vec<Text> {
    let mut out = vec![Text::new()];
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < text.len() {
        let (c, from) = text[i];
        i += 1;
        if from == From::Known {
            out.last_mut().expect("never empty").push((c, from));
            continue;
        }
        // Only the template's own characters are syntax: a value holds no
        // quote, `$` or separator (`substitute::VALUE_PATTERN`), but its
        // blanks split a word outside quotes.
        match c {
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '\'' | '"' if quote == Some(c) => quote = None,
            '\'' | '"' => {}
            '\\' => {}
            ' ' | '\t' if quote.is_none() => out.push(Text::new()),
            ';' | '|' | '&' | '<' | '>' | '`' | '\n' => out.push(Text::new()),
            '$' => {
                let braced = text.get(i).is_some_and(|n| n.0 == '{');
                let mut j = i + usize::from(braced);
                let mut name = String::new();
                while let Some((n, From::Template)) = text.get(j) {
                    if !n.is_ascii_alphanumeric() && *n != '_' {
                        break;
                    }
                    name.push(*n);
                    j += 1;
                }
                if name.is_empty() {
                    continue;
                }
                if braced && text.get(j).is_some_and(|n| n.0 == '}') {
                    j += 1;
                }
                i = j;
                if let Some(value) = env(&name) {
                    let word = out.last_mut().expect("never empty");
                    word.extend(value.chars().map(|c| (c, From::Known)));
                }
            }
            _ => out.last_mut().expect("never empty").push((c, from)),
        }
    }
    out
}

/// Whether a character can stand between two paths inside one word.
fn separates(c: (char, From)) -> bool {
    c.1 != From::Known
        && matches!(
            c.0,
            ' ' | '\t' | ':' | '=' | ',' | '@' | '(' | ')' | '[' | ']' | '{' | '}'
        )
}

/// The longest name a file can have, in bytes, on the systems koto runs on.
const LONGEST_NAME: usize = 255;

/// How sure it is that a path begins at a place in a word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Begins {
    /// After a separator, where a value starts, at a `/` or a `..`, or
    /// anywhere in text that begins with `-`.
    Here,
    /// Inside other text, such as the `b` of `ab/c`. It counts when its first
    /// part exists: no file is reached through a name that isn't there.
    Inside,
}

/// The parts of `word` that may each be a path: from every character, to the
/// next separator, to the next blank, and to the word's end.
///
/// A tool may read letters and a path written as one, such as `-sCsub` or
/// `xfsub/a.tar`. Which letters stand before the path is the tool's own rule,
/// so no place is left out.
fn pieces(word: &Text) -> Vec<(usize, usize, Begins)> {
    let blank = |i: usize| separates(word[i]) && matches!(word[i].0, ' ' | '\t');
    let mut starts = Vec::new();
    let mut in_option = false;
    for i in 0..word.len() {
        in_option &= !blank(i);
        let after_break = i == 0 || separates(word[i - 1]);
        let value_starts =
            matches!(word[i].1, From::Value(_)) && (i == 0 || word[i - 1].1 != word[i].1);
        in_option |= (after_break || value_starts) && word[i].0 == '-';
        let path_starts =
            word[i].0 == '/' || (word[i].0 == '.' && word.get(i + 1).is_some_and(|c| c.0 == '.'));
        let here = after_break || value_starts || in_option || path_starts;
        starts.push((i, if here { Begins::Here } else { Begins::Inside }));
    }
    let last_value = word
        .iter()
        .rposition(|c| matches!(c.1, From::Value(_)))
        .unwrap_or(0);
    let mut out = Vec::new();
    for (s, begins) in starts.into_iter().filter(|s| s.0 <= last_value) {
        let end = |stop: &dyn Fn(usize) -> bool| (s..word.len()).find(|i| stop(*i));
        let n = word.len();
        let mut last = s;
        // Each end is at or after the one before it.
        for e in [
            end(&|i| separates(word[i])).unwrap_or(n),
            end(&blank).unwrap_or(n),
            n,
        ] {
            if e > last {
                out.push((s, e, begins));
                last = e;
            }
        }
    }
    out
}

/// The path `piece` names for a command that starts in `start`.
fn resolved(piece: &[(char, From)], start: &Path, home: Option<&str>) -> PathBuf {
    let text: String = piece.iter().map(|c| c.0).collect();
    if let (Some(rest), Some(home)) = (text.strip_prefix('~'), home) {
        if rest.is_empty() || rest.starts_with('/') {
            return Path::new(home).join(rest.trim_start_matches('/'));
        }
    }
    start.join(text)
}

/// A path a command may use, cut down to what decides whether it can have it,
/// so that the many paths one long value can hold are mostly the same few.
#[derive(PartialEq, Eq, Hash)]
struct Place {
    /// The path as written, and with its links followed when it has a `..`:
    /// those two can then lead to different folders.
    spellings: Vec<PathBuf>,
    /// The whole path, when it has a `..`.
    with_ups: Option<PathBuf>,
    /// Whether the variables' part of it is only digits.
    number: bool,
}

impl Place {
    /// `depth` is [`own_folder_depth`].
    fn of(path: PathBuf, number: bool, depth: usize) -> Self {
        let ups = path.components().any(|c| c == Component::ParentDir);
        if !ups {
            return Place {
                spellings: vec![as_far_as_it_exists(&path, depth)],
                with_ups: None,
                number,
            };
        }
        let spellings = crate::engine::persistence::spellings(&path);
        Place {
            spellings: spellings
                .iter()
                .map(|p| as_far_as_it_exists(p, depth))
                .collect(),
            with_ups: Some(path),
            number,
        }
    }

    /// Whether a command can't have it: it is in a folder koto fills from a
    /// bucket, or runs through a process path. The three standard streams are
    /// ordinary file arguments.
    fn is_refused(&self) -> bool {
        let whole = self.with_ups.as_ref().unwrap_or(&self.spellings[0]);
        let stream = ["/dev/stdin", "/dev/stdout", "/dev/stderr"]
            .iter()
            .any(|s| whole == Path::new(s));
        let in_folder = |p: &PathBuf| crate::cache::in_bucket_filled_folder(p);
        let lost = |p: &PathBuf| !crate::engine::persistence::links_end(p);
        self.with_ups.as_ref().is_some_and(lost)
            || self.spellings.iter().any(in_folder)
            || (!self.number && !stream && through_process_path(&whole.to_string_lossy()))
    }
}

/// `path`, which has no `..`, up to its first part that doesn't exist and
/// `depth` parts more. Nothing further in exists, so nothing there is a link
/// or a session's folder. What is left is long enough to compare with koto's
/// own folders, which needn't exist either.
fn as_far_as_it_exists(path: &Path, depth: usize) -> PathBuf {
    let mut out = PathBuf::new();
    let mut left = None;
    for part in path.components() {
        if left == Some(0) {
            break;
        }
        out.push(part);
        left = match left {
            Some(n) => Some(n - 1),
            None => std::fs::symlink_metadata(&out)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                .then_some(depth),
        };
    }
    out
}

/// The most parts a path of one of koto's own folders has, however spelled.
fn own_folder_depth() -> usize {
    let sessions = crate::koto_home::koto_home().map(|root| root.join("sessions"));
    [Some(crate::cache::cache_dir()), sessions]
        .iter()
        .flatten()
        .flat_map(|folder| crate::engine::persistence::spellings(folder))
        .map(|p| p.components().count())
        .max()
        .unwrap_or(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A project folder beside a session's folder. The session's is known by
    /// the log it holds, so the test needs no koto home of its own.
    struct Folders {
        _tmp: TempDir,
        root: PathBuf,
        start: PathBuf,
        session: String,
    }

    impl Folders {
        fn new() -> Self {
            let tmp = TempDir::new().unwrap();
            let root = std::fs::canonicalize(tmp.path()).unwrap();
            let session = root.join("sessions/s");
            std::fs::create_dir_all(session.join("ctx")).unwrap();
            std::fs::write(session.join("koto-s.state.jsonl"), "{}\n").unwrap();
            let start = root.join("ws");
            std::fs::create_dir_all(start.join("tasks")).unwrap();
            Folders {
                _tmp: tmp,
                start,
                session: session.to_string_lossy().into_owned(),
                root,
            }
        }

        fn refused(&self, command: &str, value: &str) -> bool {
            let runtime = HashMap::from([
                ("SESSION_DIR".to_string(), self.session.clone()),
                ("SESSION_NAME".to_string(), "s".to_string()),
            ]);
            let value_of = |k: &str| match k {
                "X" => Some(value.to_string()),
                "OTHER" => Some("plain".to_string()),
                _ => None,
            };
            let home = self.root.to_string_lossy().into_owned();
            let env = |n: &str| (n == "HOME").then(|| home.clone());
            let got = unusable_value(command, &runtime, &value_of, &self.start, &env);
            assert!(got.is_none() || got.as_deref() == Some("X"), "{got:?}");
            got.is_some()
        }
    }

    #[test]
    fn a_value_that_names_a_file_in_a_session_folder_is_refused() {
        let f = Folders::new();
        let abs = format!("{}/ctx/p.sh", f.session);
        for (command, value) in [
            ("sh {{X}}", abs.as_str()),
            ("sh \"{{X}}\"", &abs),
            ("sh '{{X}}'", &abs),
            ("true; sh {{X}} > out", &abs),
            ("sh -c 'exec sh \"{{X}}\"'", &abs),
            ("echo \"$(cat {{X}})\"", &abs),
            ("tool --config={{X}}", &abs),
            ("sh {{X}}", "../sessions/s/ctx/p.sh"),
            ("sh ./{{X}}", "../sessions/s/ctx/p.sh"),
            // One value holding several paths.
            ("tool {{X}}", &format!("a.sh {abs}")),
            ("tool \"{{X}}\"", &format!("a.sh:{abs}")),
            ("tool {{X}}", &format!("-C{}/ctx", f.session)),
            // Only the whole word leads there.
            ("sh tasks/{{X}}", "../../sessions/s/ctx/p.sh"),
            ("sh \"$HOME/{{X}}\"", "sessions/s/ctx/p.sh"),
            ("sh ${HOME}/{{X}}", "sessions/s/ctx/p.sh"),
            ("sh \"$HOME\"/{{X}}", "sessions/s/ctx/p.sh"),
            ("sh ~/{{X}}", "sessions/s/ctx/p.sh"),
            ("sh \"$PWD/{{X}}\"", "../sessions/s/ctx/p.sh"),
            ("make -Ctasks/{{X}}", "../../sessions/s/ctx"),
            // Short options written as one, in the value or split between
            // the template and the value.
            ("make {{X}}", &format!("-sC{}/ctx", f.session)),
            ("make {{X}}", &format!("-sf{}/ctx/mk", f.session)),
            ("make -s{{X}}", &format!("C{}/ctx", f.session)),
            ("make -sC{{X}}", &format!("{}/ctx", f.session)),
            ("make {{X}}", "-sC../sessions/s/ctx"),
            ("make -s{{X}}", "C../sessions/s/ctx"),
            ("make {{X}}", "-ksCtasks/../../sessions/s/ctx"),
            ("make -{{X}}", "sC../sessions/s/ctx"),
            ("make -sCtasks/{{X}}", "../../sessions/s/ctx"),
            ("make \"-s{{X}}\"", "C../sessions/s/ctx"),
            ("sh -c 'make -s{{X}}'", "C../sessions/s/ctx"),
            ("make {{X}}", "-j8 -sC../sessions/s/ctx"),
            ("MAKEFLAGS={{X}} make", "-sC../sessions/s/ctx"),
            ("make {{X}}", "-sC/proc/self/cwd"),
            // Joined to letters with no `-` before them.
            ("tar {{X}}", &format!("xf{}/ctx/a.tar", f.session)),
            ("tar {{X}}", "xf../sessions/s/ctx/a.tar"),
            ("sh {{SESSION_DIR}}/{{X}}", "ctx/p.sh"),
            // A process path is read from the command's side, not koto's.
            ("sh {{X}}", "/proc/self/cwd/p.sh"),
            ("sh /proc/{{X}}", "self/cwd/p.sh"),
        ] {
            assert!(f.refused(command, value), "{command} with {value}");
        }
    }

    #[test]
    fn an_ordinary_value_is_used() {
        let f = Folders::new();
        for (command, value) in [
            ("sh {{X}}", "tasks/run-it"),
            ("sh tasks/{{X}}", "../build.sh"),
            ("tool --topic \"{{X}}\"", "a title: with words"),
            ("tool {{X}}", ""),
            ("tool {{X}} >&2", "https://example.com/a/b"),
            ("test -d /proc/{{X}}", "4242"),
            ("cat {{X}}", "/dev/stdin"),
            ("jq '.a[] | select(.b == \"{{X}}\")' f.json", "x"),
            // The session's own folder, named by the template.
            ("test -f {{SESSION_DIR}}/tests_passed", ""),
            (
                "LOG=\"{{SESSION_DIR}}/koto-{{SESSION_NAME}}.state.jsonl\" tool \"{{X}}\"",
                "v",
            ),
            ("sh -c \"tool {{SESSION_DIR}}/log {{X}}\"", "v"),
            ("run -v {{SESSION_DIR}}/data:{{X}}", "/data"),
            ("tool {{X}} {{UNBOUND}}", "v"),
        ] {
            assert!(!f.refused(command, value), "{command} with {value}");
        }
    }

    #[test]
    fn everyday_values_are_used_in_every_position() {
        let f = Folders::new();
        let inside = format!("{}/tasks/run-it", f.start.display());
        for value in [
            "",
            "https://example.com/a/b?c=d&e=f#g",
            "name=value",
            "user@host:path/to/file",
            "git@github.com:owner/repo.git",
            r#"{"path":"src/lib.rs","list":["a","b/c"]}"#,
            r#"She said "it's done", then left"#,
            "owner/repo#12",
            "/usr/bin/env",
            "/etc/hosts",
            "../sibling/file",
            "~/notes.md",
            inside.as_str(),
            "-j8",
            "-abc",
            "-Isrc",
            "-Isrc/include",
            "-I../include",
            "-I/usr/include",
            "-sCtasks",
            "-czf../out/a.tgz",
            "--log-level=debug",
            "-j8 -sCtasks -Isrc",
            "v1.2..v1.3",
            "a/../b/./c",
            "at-cap 2/2 0/3 sealed:8894:c7ec0c42",
            "handoff-ready keyseal:12:c7ec0c42",
        ] {
            for command in [
                "tool {{X}}",
                "tool \"{{X}}\"",
                "tool '{{X}}'",
                "tool --opt={{X}}",
                "tool --capture \"{{X}}\"",
                "tool -s{{X}}",
                "tool -o{{SESSION_DIR}}/log:{{X}}",
                "tool \"title: {{X}}\" --log {{SESSION_DIR}}/log",
                "sh -c 'tool \"{{X}}\"'",
                "test -n \"{{X}}\" && tool",
            ] {
                assert!(!f.refused(command, value), "{command} with {value}");
            }
        }
    }

    #[test]
    fn a_link_from_the_project_into_a_session_folder_is_followed() {
        let f = Folders::new();
        std::os::unix::fs::symlink(&f.session, f.start.join("link")).unwrap();
        assert!(f.refused("sh {{X}}", "link/ctx/p.sh"));
        assert!(f.refused("sh link/{{X}}", "ctx/p.sh"));
        // Joined to letters, where the path begins with neither `/` nor `..`.
        assert!(f.refused("make {{X}}", "-sClink/ctx"));
        assert!(f.refused("make -s{{X}}", "Clink/ctx"));
        assert!(f.refused("tar {{X}}", "xflink/ctx/a.tar"));
        assert!(f.refused("tool {{X}}", "a+link/ctx/p.sh"));
    }

    #[test]
    fn a_path_below_the_starting_folder_is_found_after_other_letters() {
        let mut f = Folders::new();
        f.start = f.root.clone();
        assert!(f.refused("tar {{X}}", "xfsessions/s/ctx/a.tar"));
        assert!(f.refused("tar x{{X}}", "fsessions/s/ctx/a.tar"));
        assert!(!f.refused("tar {{X}}", "xfws/tasks/a.tar"));
    }

    /// Values and templates put together in other ways than a plain argument.
    #[test]
    fn a_path_is_found_however_the_word_is_put_together() {
        let f = Folders::new();
        let abs = format!("{}/ctx", f.session);
        let up = "../sessions/s/ctx";
        for path in [abs.as_str(), up] {
            for (command, value) in [
                ("tool {{X}}", format!("--file={path}/a")),
                ("tool {{X}}", format!("--file:{path}/a")),
                ("tool {{X}}", format!("--file{path}/a")),
                ("tool {{X}}", format!("-xf={path}/a")),
                ("tool {{X}}", format!("-Wl,-rpath,{path}")),
                ("tool -Wl,{{X}}", format!("-T{path}/a")),
                ("tool {{X}}", format!("a=b,src={path},ro")),
                ("tool {{X}}", format!("@{path}/a")),
                ("tool {{X}}", format!("-d@{path}/a")),
                ("tool {{X}}", format!("+{path}/a")),
                ("tool -v{{X}}", format!("data:{path}:ro")),
                ("tool --a{{X}}", format!("b={path}")),
                ("tool a{{X}}", format!("b{path}/a")),
                ("tool {{X}}/a", path.to_string()),
                ("tool {{X}}.sh", format!("{path}/p")),
                ("tool -sC{{X}}/deep", path.to_string()),
                ("tool {{OTHER}}{{X}}", format!("{path}/a")),
                ("tool -{{OTHER}}{{X}}", format!("C{path}")),
                ("tool {{X}}{{OTHER}}", format!("-sC{path}/")),
                ("tool \"-s\"{{X}}", format!("C{path}")),
                ("tool '-s''{{X}}'", format!("C{path}")),
                ("tool \"a b -s{{X}}\"", format!("C{path}")),
                ("tool \"${NONE:-{{X}}}\"", format!("{path}/a")),
                ("D={{X}}; tool $D/a", path.to_string()),
                ("tool <{{X}}", format!("{path}/a")),
            ] {
                assert!(f.refused(command, &value), "{command} with {value}");
            }
        }
    }

    /// Each place asks the disk, so a long value must not ask without end.
    #[test]
    fn a_long_value_is_checked_in_ordinary_time() {
        let f = Folders::new();
        let began = std::time::Instant::now();
        for value in [
            "a title with words, and a/b in it. ".repeat(300),
            "x".repeat(4000),
            format!("-{}", "x".repeat(4000)),
            "a/b/".repeat(1000),
        ] {
            assert!(!f.refused("tool \"{{X}}\"", &value));
        }
        assert!(began.elapsed().as_secs() < 30, "{:?}", began.elapsed());
    }

    #[test]
    fn a_refusal_names_the_variable_and_not_its_value() {
        let r = ValueRefusal {
            place: "gate 'g'".into(),
            field: "command",
            key: Some("X".into()),
        };
        for by in [Some("variable_captured"), None] {
            let m = r.message("s1", "work", by);
            assert!(m.contains("session 's1'") && m.contains("'X'"), "{m}");
            assert!(
                m.contains("gate 'g'") && m.contains("start a new one"),
                "{m}"
            );
            assert!(!m.contains("--keep") && !m.contains("replace"), "{m}");
        }
    }
}
