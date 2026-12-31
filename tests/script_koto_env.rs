//! Every shell script that CI starts and that runs a koto binary, and every one
//! that compares two koto releases, first unsets `KOTO_HOME` and each `KOTO_SESSION_*` variable it
//! inherited. Those variables choose koto's root and session store and win
//! over a scratch `HOME`, so a script started from a shell configured for a
//! cloud backend would otherwise work on that shell's bucket.
//! `tests/koto_command_env.rs` holds the Rust tests to the same rule.
//!
//! Two kinds of check:
//!
//! - Reading. Each script in scope that has the word koto outside a comment
//!   has the cleanup line, and has it before that word, `koto version`
//!   included. Asking for the word, not for a call, sees a call however it is
//!   written, as long as it names the binary in a way `first_koto_line` lists;
//!   a call through a variable with another name, or through a hook that
//!   starts koto itself, isn't seen. A script that only prints the word goes
//!   in `EXEMPT`.
//!   Scope is `test/compat/`, `scripts/ci/`, and every script those, the
//!   workflows or the suite lists name. Commands written in a workflow or a
//!   suite list itself aren't read.
//! - Running. The scripts that get as far as a koto call without a build, a
//!   download or a credential are run with a stand-in koto, which records the
//!   names of the variables it was given, never a value. No real koto can
//!   start: the environment is empty but for the names set here, and `PATH`
//!   holds only stand-ins, for koto and four other programs, and links to the
//!   few system tools the scripts use.
//!
//! The runs inherit `KOTO_HOME`, naming a scratch directory, and
//! `KOTO_SESSION_TEST_MARKER`, which koto doesn't read. Never use the name of
//! a real `KOTO_SESSION_*` setting here.
#![cfg(unix)]

#[path = "support/test_home.rs"]
mod test_home;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// The line to put in a script, after `set -euo pipefail`. It leaves
/// `KOTO_SESSIONS_BASE`, which only moves the local store and so can't reach a
/// bucket; a script that must not share the caller's local sessions drops or
/// sets that one itself.
const CLEANUP: &str =
    r#"for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done"#;

const MARKER: &str = "KOTO_SESSION_TEST_MARKER";

/// Scripts in scope that have the word koto and need no cleanup, and why.
/// The shipped ones must see their user's settings.
const EXEMPT: &[(&str, &str)] = &[
    ("install.sh", "the installer users run"),
    (
        "plugins/koto-skills/hooks/session-start-workflows.sh",
        "a hook users run",
    ),
    (
        "plugins/koto-skills/hooks/stop-workflows.sh",
        "a hook users run",
    ),
    (
        "plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh",
        "runs each koto under `env -i`",
    ),
    (
        "plugins/koto-skills/hooks/test/session-start-workflows.test.sh",
        "koto stands only in the hook output it compares",
    ),
    (
        "scripts/check-inline-evidence_test.sh",
        "koto stands only in the text it checks",
    ),
    (
        "scripts/check-test-crate-rules.sh",
        "koto stands only in the patterns and messages of its rules",
    ),
    (
        "scripts/check-test-crate-rules_test.sh",
        "koto stands only in the test files it writes and the messages it expects",
    ),
    (
        "scripts/run-evals_test.sh",
        "runs `scripts/run-evals.sh` with a stand-in claude and a stand-in koto",
    ),
    (
        "scripts/ci/session-list-build-checks.sh",
        "reads the koto binary's imports with `nm` and never runs it",
    ),
    (
        "scripts/ci/reader-version.sh",
        "koto stands only in crate names and messages",
    ),
];

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    std::fs::read_to_string(repo().join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"))
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// Every file under `dir`, relative to the repository.
fn files_under(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(repo().join(dir)).unwrap() {
        let entry = entry.unwrap();
        let relative = format!("{dir}/{}", entry.file_name().to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            out.extend(files_under(&relative));
        } else {
            out.push(relative);
        }
    }
    out
}

/// Whether a file is a shell script, by its name or its first line.
fn is_script(path: &str) -> bool {
    if path.ends_with(".sh") {
        return true;
    }
    let bytes = std::fs::read(repo().join(path)).unwrap();
    let first = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
    let first = String::from_utf8_lossy(first);
    first.starts_with("#!") && first.trim_end().ends_with("sh")
}

/// The repository's scripts that `caller` names outside comments, from the
/// repository root or from its own directory. A variable before the path,
/// as in `$ROOT/scripts/x.sh`, leaves a leading slash.
fn scripts_named_in(caller: &str) -> Vec<String> {
    let name = regex::Regex::new(r"[A-Za-z0-9_./-]+\.sh\b").unwrap();
    let beside = Path::new(caller).parent().unwrap();
    let root = repo().canonicalize().unwrap();
    read(caller)
        .lines()
        .filter(|line| !is_comment(line))
        .flat_map(|line| name.find_iter(line))
        .map(|m| m.as_str().trim_start_matches('/'))
        .flat_map(|path| [root.join(path), root.join(beside).join(path)])
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let path = path.canonicalize().unwrap();
            let inside = path.strip_prefix(&root).ok()?;
            Some(inside.to_str().unwrap().to_string())
        })
        .collect()
}

fn scripts_in_scope() -> BTreeSet<String> {
    let mut pending: Vec<String> = files_under("test/compat");
    pending.extend(files_under("scripts/ci"));
    pending.retain(|path| is_script(path));
    let mut callers = files_under(".github");
    callers.extend(files_under("scripts/ci"));
    callers.retain(|path| [".yml", ".yaml", ".list"].iter().any(|e| path.ends_with(e)));
    for caller in callers {
        pending.extend(scripts_named_in(&caller));
    }

    let mut scope = BTreeSet::new();
    while let Some(script) = pending.pop() {
        if scope.insert(script.clone()) {
            pending.extend(scripts_named_in(&script));
        }
    }
    scope
}

/// The index of the first line that can stand for a koto binary: one with the
/// word koto, also as a default (`${1:-koto}`), a variable such as `KOTO`,
/// `NEW_KOTO`, `koto_bin`, `KOTO_NEW_BIN` or `KOTO_PATH`, a release asset such
/// as `koto-linux-amd64`, or `cargo run`. Other names that only begin or end
/// with koto, such as `koto-session-list`, `koto.toml` or `koto/src`, don't
/// count.
fn first_koto_line(text: &str) -> Option<usize> {
    let names_koto = regex::Regex::new(concat!(
        r"(^|[^A-Za-z0-9_.-])koto([^A-Za-z0-9_./:-]|$)",
        r"|\$\{\w+:?[-=]koto\b|(?i:\$\{?\w*koto\b)|\bkoto-(linux|darwin)-",
        r"|(?i:\bkoto=|\w*koto\w*(bin|binary|path|exe|cmd)\b)|\bcargo run\b",
    ))
    .unwrap();
    text.lines()
        .position(|line| !is_comment(line) && names_koto.is_match(line))
}

/// The index of the line that starts the cleanup, which stands on its own at
/// the left margin so it runs whatever the script is asked to do. The loop
/// may name more variables after the two koto ones. `compgen` is bash's, so
/// the line does nothing in a script another shell runs.
fn cleanup_line(text: &str) -> Option<usize> {
    if !text.lines().next()?.ends_with("bash") {
        return None;
    }
    let cleanup = regex::Regex::new(concat!(
        r"(?m)^for (\w+) in KOTO_HOME \$\(compgen -v KOTO_SESSION_\)[^;\n]*; do",
        r#"(?:\n  | )unset "\$(\w+)"(?:\n|; )done$"#,
    ))
    .unwrap();
    let found = cleanup.captures(text)?;
    if found[1] != found[2] {
        return None;
    }
    Some(text[..found.get(0).unwrap().start()].matches('\n').count())
}

/// What is wrong with a script's text, if it names koto.
fn problem(text: &str) -> Option<String> {
    let koto = first_koto_line(text)?;
    match cleanup_line(text) {
        None => Some(format!(
            "names koto on line {} and has no cleanup that bash runs",
            koto + 1
        )),
        Some(cleanup) if cleanup > koto => Some(format!(
            "names koto on line {}, before the cleanup on line {}",
            koto + 1,
            cleanup + 1
        )),
        Some(_) => None,
    }
}

/// `text` without its cleanup, which has to be on one line, as it is in every
/// script in `runs()`.
fn without_cleanup(text: &str) -> String {
    let start = cleanup_line(text).expect("the script has the cleanup");
    let mut lines: Vec<&str> = text.lines().collect();
    let cleanup = lines.remove(start);
    assert!(cleanup.ends_with("; done"), "more than one line: {cleanup}");
    lines.join("\n") + "\n"
}

/// `text` with its cleanup moved to just after line `index` of the result.
fn cleanup_after(text: &str, index: usize) -> String {
    let bare = without_cleanup(text);
    let mut lines: Vec<&str> = bare.lines().collect();
    lines.insert(index + 1, CLEANUP);
    lines.join("\n") + "\n"
}

#[test]
fn every_script_that_runs_koto_clears_its_settings_first() {
    let scope = scripts_in_scope();
    let mut wrong = Vec::new();
    let mut checked = 0;
    for script in &scope {
        let text = read(script);
        let exempt = EXEMPT.iter().any(|(path, _)| path == script);
        if first_koto_line(&text).is_some() && !exempt {
            checked += 1;
        }
        if let Some(what) = problem(&text) {
            if !exempt {
                wrong.push(format!("{script} {what}"));
            }
        } else if exempt {
            wrong.push(format!("{script} no longer needs its EXEMPT entry"));
        }
    }
    for (path, _) in EXEMPT {
        if !scope.contains(*path) {
            wrong.push(format!("{path} is in EXEMPT but not in scope"));
        }
    }
    // The eight scripts of test/compat alone make this many. Fewer means the
    // search for scripts, or for the word koto, is broken.
    assert!(checked >= 8, "only {checked} scripts were checked");
    assert!(
        wrong.is_empty(),
        "these scripts can run koto with the caller's KOTO_HOME and KOTO_SESSION_* \
         variables, which can send their sessions to a real bucket. Put this line \
         right after `set -euo pipefail`, before anything names koto:\n  {CLEANUP}\n\
         or, for a script that never runs koto or gives it an environment of its \
         own, add it to EXEMPT in {} with the reason:\n  {}",
        file!(),
        wrong.join("\n  ")
    );
}

/// Ways to start koto that a check for `koto <verb>` at the start of a
/// command would miss.
#[test]
fn any_way_of_starting_koto_is_seen() {
    for call in [
        "KOTO_DECIDER=off koto init x",
        "exec koto next x",
        "timeout 5 koto next x",
        "env -u A koto next x",
        "xargs koto template compile",
        "{ koto version; }",
        "elif koto status x; then",
        "koto --version",
        "\"$ROOT/target/debug/koto\" version",
        "\"$ROOT/target/debug/koto\";",
        "\"$koto_bin\" version",
        "\"$koto\" version",
        "KOTO=\"$1\"",
        "\"$KOTO\" version",
        "\"${KOTO}\" version",
        "bin=\"${1:-koto}\"",
        "bin=\"${1-koto}\"",
        "bin=\"${BIN:=koto}\"",
        "\"${KOTO_NEW_BIN}\" version",
        "\"$NEW_KOTO\" init x",
        "\"$KOTO_BINARY\" next x",
        "$KOTO_PATH next x",
        "./koto-linux-amd64 version",
        "cargo run -- version",
    ] {
        let script = format!("#!/usr/bin/env bash\nset -euo pipefail\n{call}\n");
        assert!(problem(&script).is_some(), "`{call}` isn't seen");
        let late = format!("{script}{CLEANUP}\n");
        assert!(problem(&late).is_some(), "a cleanup after `{call}` passes");
        let clean = script.replace("pipefail\n", &format!("pipefail\n{CLEANUP}\n"));
        assert_eq!(problem(&clean), None, "`{call}`");
        let sh = clean.replace("/usr/bin/env bash", "/bin/sh");
        assert!(problem(&sh).is_some(), "sh can't run the cleanup");
    }
}

/// The Go suite isn't part of a pull request's checks, so its scenario can't
/// guard it there; this reads the function that starts its commands.
#[test]
fn the_go_suite_filters_the_environment_it_hands_to_koto() {
    let text = read("test/functional/steps_test.go");
    let start = text
        .find("func iRun(command string) error {")
        .expect("the Go suite runs its commands in iRun");
    let body = &text[start..];
    let body = &body[..body.find("\n}\n").expect("iRun ends")];
    let inherited = body
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains("os.Environ()"))
        .collect::<Vec<_>>();
    assert!(
        inherited
            .iter()
            .all(|line| line.contains("withoutKotoSettings(os.Environ())")),
        "iRun in test/functional/steps_test.go hands koto the caller's KOTO_HOME and \
         KOTO_SESSION_* variables; pass os.Environ() through withoutKotoSettings:\n{}",
        inherited.join("\n")
    );
    assert!(
        body.contains("cmd.Env ="),
        "iRun leaves cmd.Env unset, so its commands inherit everything"
    );
}

/// How to run one script as far as its koto calls.
struct Run {
    script: String,
    args: Vec<String>,
    env: Vec<(&'static str, String)>,
}

/// One call of the stand-in koto.
#[derive(Debug)]
struct Call {
    args: String,
    home: String,
    names: BTreeSet<String>,
}

/// What a script did: its koto calls and its own output.
struct Outcome {
    calls: Vec<Call>,
    output: String,
}

/// The system tools the scripts use before and between koto calls. `sleep`
/// and `seq` are left out, so a script that waits for something the stand-ins
/// never do gives up at once.
const TOOLS: &[&str] = &[
    "basename", "bash", "cat", "chmod", "cp", "cut", "date", "dirname", "env", "find", "grep",
    "head", "ln", "ls", "mkdir", "mktemp", "mv", "rm", "sed", "sh", "sort", "tail", "touch", "tr",
    "wc",
];

/// One script at a time: a stand-in still open for writing in one thread
/// can't be started by a script another thread forked meanwhile.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn system_tool(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
}

fn write_program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A tree under `tree` that looks like the repository, with `text` in place
/// of `script`: real directories down to the script, links for the rest.
fn tree_with(tree: &Path, script: &str, text: &str) {
    let mut from = repo().to_path_buf();
    let mut to = tree.to_path_buf();
    for part in Path::new(script) {
        std::fs::create_dir_all(&to).unwrap();
        for entry in std::fs::read_dir(&from).unwrap() {
            let entry = entry.unwrap();
            // Without `target`, no script finds a koto the suite built.
            if entry.file_name() != part && entry.file_name() != "target" {
                std::os::unix::fs::symlink(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
        from.push(part);
        to.push(part);
    }
    std::fs::write(&to, text).unwrap();
}

/// Runs `text` in place of `run.script`, with `KOTO_HOME` and the marker set
/// and stand-ins for koto and the tools that aren't on every machine.
fn run_script(run: &Run, text: &str) -> Outcome {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let tree = root.join("tree");
    tree_with(&tree, &run.script, text);
    let bin = root.join("bin");
    let record = root.join("record");
    let home = root.join("caller-home");
    let tmp = root.join("tmp");
    for dir in [&bin, &home, &tmp] {
        std::fs::create_dir_all(dir).unwrap();
    }

    for tool in TOOLS {
        if let Some(path) = system_tool(tool) {
            std::os::unix::fs::symlink(path, bin.join(tool)).unwrap();
        }
    }
    let bash = system_tool("bash").expect("bash is installed");
    // The stand-in answers `version` as the release the script asks for, and
    // refuses everything else, so a script ends soon after its first calls. A
    // script that takes several releases (FLOOR_VERSIONS) gets 0.0.0 and ends
    // at its version check, so only its `version` calls are seen here.
    let version = regex::Regex::new(r#"(?m)^FLOOR_VERSION="([0-9.]+)""#)
        .unwrap()
        .captures(text)
        .map_or("0.0.0".to_string(), |c| c[1].to_string());
    let koto = format!(
        "#!{}\n{{ printf '== %s\\nHOME %s\\n' \"${{1-}}\" \"${{HOME-}}\"; compgen -e; }} >>'{}'\n\
         [ \"${{1-}}\" = version ] || exit 1\necho 'koto {version}'\n",
        bash.display(),
        record.display()
    );
    for path in [
        bin.join("koto"),
        root.join("floor/koto"),
        root.join("new/koto"),
        root.join("target/release/koto"),
        root.join("runner/koto-floor-v0.14.1/bin/koto"),
    ] {
        let text = if path.starts_with(root.join("runner")) {
            koto.replace("koto 0.0.0", "koto 0.14.1")
        } else {
            koto.clone()
        };
        write_program(&path, &text);
    }
    // The scripts need these to get as far as koto. Only yq's answer matters
    // on the way there, for its version, so all four give that one.
    for tool in ["jq", "python3", "tsuku", "yq"] {
        write_program(
            &bin.join(tool),
            "#!/bin/sh\necho 'yq (https://github.com/mikefarah/yq/) version v4.0.0'\n",
        );
    }

    let expand = |value: &str| value.replace("{root}", root.to_str().unwrap());
    let out = Command::new(&bash)
        .arg(&run.script)
        .args(run.args.iter().map(|arg| expand(arg)))
        .current_dir(&tree)
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("KOTO_HOME", root.join("caller-koto-home"))
        .env(MARKER, "1")
        .envs(run.env.iter().map(|(name, value)| (name, expand(value))))
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let recorded = std::fs::read_to_string(&record).unwrap_or_default();
    let calls = recorded
        .split("== ")
        .skip(1)
        .map(|call| {
            let mut lines = call.lines();
            Call {
                args: lines.next().unwrap_or_default().to_string(),
                home: lines
                    .next()
                    .and_then(|line| line.strip_prefix("HOME "))
                    .map(|path| path.replace(home.to_str().unwrap(), "the caller's home"))
                    .unwrap_or_default(),
                names: lines.map(str::to_string).collect(),
            }
        })
        .collect();
    Outcome {
        calls,
        output: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// Every compat script, and the CI scripts that can be run. Left to the
/// reading check: `scripts/decider-live-smoke.sh`, which stops without a
/// credential, `plugins/koto-skills/hooks/test/session-start.test.sh`, which
/// needs a working koto, and `scripts/run-evals.sh`, which starts koto only
/// through a Claude session; `scripts/run-evals_test.sh` runs that one with a
/// stand-in.
fn runs() -> Vec<Run> {
    let mut runs: Vec<Run> = files_under("test/compat")
        .into_iter()
        .filter(|path| path.ends_with(".sh"))
        .map(|script| Run {
            script,
            args: Vec::new(),
            env: vec![
                ("KOTO_FLOOR_BIN", "{root}/floor/koto".to_string()),
                ("KOTO_NEW_BIN", "{root}/new/koto".to_string()),
            ],
        })
        .collect();
    runs.sort_by(|a, b| a.script.cmp(&b.script));
    let target = vec![("CARGO_TARGET_DIR", "{root}/target".to_string())];
    runs.push(Run {
        script: "scripts/ci/hook-smoke-test.sh".to_string(),
        args: Vec::new(),
        env: target.clone(),
    });
    runs.push(Run {
        script: "scripts/ci/template-compilation.sh".to_string(),
        args: Vec::new(),
        env: target,
    });
    runs.push(Run {
        script: "scripts/ci/floor-koto.sh".to_string(),
        args: ["run", "v0.14.1", "{root}/new/koto", "version"]
            .map(str::to_string)
            .to_vec(),
        env: vec![("RUNNER_TEMP", "{root}/runner".to_string())],
    });
    runs.push(Run {
        script: "scripts/ci/tsuku-distributed-install.sh".to_string(),
        args: Vec::new(),
        env: vec![("SUITE_EVENT", "push".to_string())],
    });
    runs
}

/// The settings a call was given that the script should have removed.
fn settings_seen(call: &Call) -> Vec<&str> {
    call.names
        .iter()
        .map(String::as_str)
        .filter(|name| *name == "KOTO_HOME" || name.starts_with("KOTO_SESSION_"))
        .collect()
}

#[test]
fn no_koto_a_script_starts_sees_the_callers_settings() {
    let mut wrong = Vec::new();
    for run in runs() {
        let outcome = run_script(&run, &read(&run.script));
        assert!(
            !outcome.calls.is_empty(),
            "{} never called the stand-in koto, so nothing was checked:\n{}",
            run.script,
            outcome.output
        );
        for call in &outcome.calls {
            let seen = settings_seen(call);
            if !seen.is_empty() {
                wrong.push(format!(
                    "{}: `koto {}` was given {seen:?}",
                    run.script, call.args
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "these koto calls still had the caller's KOTO_HOME and KOTO_SESSION_* \
         variables:\n  {}",
        wrong.join("\n  ")
    );
}

/// The Stop reminder reads the koto config of whoever runs the check unless
/// the script gives it a `HOME` of its own.
#[test]
fn the_hook_smoke_test_runs_koto_away_from_the_callers_home() {
    let script = "scripts/ci/hook-smoke-test.sh";
    let run = runs().into_iter().find(|r| r.script == script).unwrap();
    let outcome = run_script(&run, &read(script));
    assert!(!outcome.calls.is_empty(), "{}", outcome.output);
    let at_home: BTreeMap<_, _> = outcome
        .calls
        .iter()
        .filter(|call| call.home.is_empty() || call.home == "the caller's home")
        .map(|call| (&call.args, &call.home))
        .collect();
    assert!(
        at_home.is_empty(),
        "{script} runs koto with the caller's HOME: {at_home:?}"
    );
}

/// Takes the cleanup out of every script, and then puts it back too late.
/// Both checks have to notice both.
#[test]
fn a_missing_or_late_cleanup_is_caught() {
    for run in runs() {
        let text = read(&run.script);
        let missing = without_cleanup(&text);
        let first = first_koto_line(&missing).expect("the script names koto");
        let end = missing.lines().count() - 1;
        for (what, broken) in [
            ("missing", missing.clone()),
            ("after the first koto line", cleanup_after(&text, first)),
            ("at the end", cleanup_after(&text, end)),
        ] {
            assert!(
                problem(&broken).is_some(),
                "{}: reading it doesn't notice the cleanup {what}",
                run.script
            );
        }
        for (what, broken) in [
            ("missing", missing.clone()),
            ("at the end", cleanup_after(&text, end)),
        ] {
            let outcome = run_script(&run, &broken);
            let first = outcome
                .calls
                .first()
                .unwrap_or_else(|| panic!("{} called no koto:\n{}", run.script, outcome.output));
            assert_eq!(
                settings_seen(first),
                ["KOTO_HOME", MARKER],
                "{}: running it doesn't notice the cleanup {what}",
                run.script
            );
        }
    }
}
