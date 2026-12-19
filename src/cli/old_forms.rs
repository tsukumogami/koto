//! A host-local record of each run of an old command form.
//!
//! Some lineage forms still work but are on their way out: their job moves
//! to a newer command, and they are removed once nothing runs them. Before
//! that can happen someone has to know whether anything on a host still
//! does, including what no search finds: an agent typing a form from old
//! prose, a script built from an array, an old plugin cache. So each run of
//! one appends a line to `<koto root>/_old_forms.jsonl`, and `koto
//! old-forms` reads the file back.
//!
//! A line records when, which forms, the koto version, the directory, and
//! what ran koto: the parent process's command line and a judgment of its
//! kind ([`CallerKind`]). The judgment comes from the parent alone, so it is
//! a hint, not a proof: a script can be run from a terminal, and an agent
//! can type a command a script would run.
//!
//! The write is best effort. A root that can't be resolved, a file that
//! can't be written or a parent that can't be read never fails the command;
//! the line is left out, or written with what could be read. The file is
//! mode 0600, like the run journal beside it, and lines are bounded so
//! concurrent writers never interleave
//! ([`crate::engine::jsonl_append`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{session_anchor, Command, SessionCommand};

/// The file under the koto root.
pub const FILE: &str = "_old_forms.jsonl";

/// The bound on one line: within `PIPE_BUF`, so an append is atomic.
const MAX_LINE: usize = 4096;

/// The bound on the recorded parent command line and directory, in bytes.
const MAX_TEXT: usize = 400;

/// What ran koto, as judged from its parent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallerKind {
    /// A script file or a program: a shell running a file, an interpreter,
    /// or any other binary. `ran_by` names it.
    Script,
    /// A command line an agent session typed: a shell run with `-c` under
    /// an agent's environment (`CLAUDECODE`, or a `KOTO_ANCHOR`).
    Agent,
    /// A person at a terminal: an interactive shell.
    Person,
    /// None of the above could be told.
    Unknown,
}

impl CallerKind {
    fn as_str(self) -> &'static str {
        match self {
            CallerKind::Script => "script",
            CallerKind::Agent => "agent",
            CallerKind::Person => "person",
            CallerKind::Unknown => "unknown",
        }
    }
}

/// What ran koto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caller {
    pub kind: CallerKind,
    /// The parent process's command line, cut to a bound; `None` when it
    /// couldn't be read.
    pub ran_by: Option<String>,
    /// The agent session's anchor (`KOTO_ANCHOR`) when one is set, so an
    /// agent's run names which session it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
}

/// One recorded run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Use {
    pub v: u32,
    pub at: String,
    pub forms: Vec<String>,
    pub koto: String,
    pub cwd: Option<String>,
    pub caller: Caller,
}

/// The old forms `command` uses, in a fixed order; empty for any other
/// command.
pub(crate) fn forms_of(command: &Command) -> Vec<&'static str> {
    let mut forms = Vec::new();
    match command {
        Command::Init {
            supersede,
            carry,
            expect_state,
            ..
        } => {
            if *supersede {
                forms.push("init --supersede");
            }
            if expect_state.is_some() {
                forms.push("init --expect-state");
            }
            if !carry.is_empty() {
                forms.push("init --carry");
            }
        }
        Command::Session { subcommand } => match subcommand {
            SessionCommand::Import {
                as_name,
                trust_template,
                ..
            } => {
                forms.push("session import");
                if as_name.is_some() {
                    forms.push("session import --as");
                }
                if *trust_template {
                    forms.push("session import --trust-template");
                }
            }
            SessionCommand::Link {
                adopted_by: Some(_),
                ..
            } => forms.push("session link --adopted-by"),
            SessionCommand::Chain { .. } => forms.push("session chain"),
            SessionCommand::Rebind { .. } => forms.push("session rebind"),
            SessionCommand::Anchor {
                action: session_anchor::AnchorCommand::Correct { .. },
            } => forms.push("session anchor correct"),
            _ => {}
        },
        _ => {}
    }
    forms
}

/// Record a run of `command` when it uses an old form. Never fails.
pub(crate) fn note(command: &Command) {
    let forms = forms_of(command);
    if forms.is_empty() {
        return;
    }
    let Some(root) = crate::koto_home::koto_home() else {
        return;
    };
    let mut caller = judge(
        parent_command_line().as_deref(),
        agent_environment(),
        stdin_is_terminal(),
    );
    caller.anchor = std::env::var(crate::session::anchor::ANCHOR_ENV)
        .ok()
        .filter(|a| !a.is_empty())
        .map(|a| bound(&a));
    let entry = Use {
        v: 1,
        at: crate::engine::types::now_iso8601(),
        forms: forms.into_iter().map(str::to_string).collect(),
        koto: crate::buildinfo::build_info().version.to_string(),
        cwd: std::env::current_dir()
            .ok()
            .map(|d| bound(&d.to_string_lossy())),
        caller,
    };
    let _ = write(&root, &entry);
}

fn write(root: &Path, entry: &Use) -> anyhow::Result<()> {
    let mut line = serde_json::to_string(entry)?;
    if line.len() + 1 > MAX_LINE {
        let mut cut = entry.clone();
        cut.caller.ran_by = cut.caller.ran_by.map(|_| "(too long)".to_string());
        cut.cwd = None;
        line = serde_json::to_string(&cut)?;
    }
    crate::koto_home::ensure_private_root(root)?;
    crate::engine::jsonl_append::append_bounded_line_no_follow(
        root,
        &root.join(FILE),
        &line,
        MAX_LINE,
    )
}

/// Whether koto runs under an agent session: Claude Code's `CLAUDECODE`,
/// or an anchor koto's own hook named.
fn agent_environment() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    set("CLAUDECODE") || set(crate::session::anchor::ANCHOR_ENV)
}

fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// The parent process's command line, read with `ps`.
#[cfg(unix)]
fn parent_command_line() -> Option<String> {
    let ppid = std::os::unix::process::parent_id();
    let out = std::process::Command::new("ps")
        .args(["-o", "args=", "-p", &ppid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then(|| bound(&text))
}

#[cfg(not(unix))]
fn parent_command_line() -> Option<String> {
    None
}

/// `text` with control characters replaced and cut to [`MAX_TEXT`] bytes
/// on a character boundary.
fn bound(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if out.len() + c.len_utf8() > MAX_TEXT {
            out.push_str("...");
            break;
        }
        out.push(c);
    }
    out
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "mksh"];

/// Judge what ran koto from its parent's command line, whether an agent's
/// environment is set, and whether stdin is a terminal.
///
/// A shell running a file, or any program that isn't a shell, is a
/// script. A shell given a command string (`-c`) is an agent's command
/// under an agent's environment, and a person's at a terminal. A shell
/// with neither (a login or interactive shell) is a person's, unless an
/// agent's environment is set. Anything left is unknown.
pub(crate) fn judge(parent: Option<&str>, agent_env: bool, tty: bool) -> Caller {
    let ran_by = parent.map(str::to_string);
    let kind = match parent {
        None => {
            if agent_env {
                CallerKind::Agent
            } else if tty {
                CallerKind::Person
            } else {
                CallerKind::Unknown
            }
        }
        Some(line) => {
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            let program = Path::new(first.trim_start_matches('-'))
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !SHELLS.contains(&program.as_str()) {
                CallerKind::Script
            } else {
                let mut command_string = false;
                let mut file = false;
                for w in words {
                    if w == "--" {
                        continue;
                    }
                    if let Some(flags) = w.strip_prefix('-') {
                        if !w.starts_with("--") && flags.contains('c') {
                            command_string = true;
                            break;
                        }
                        continue;
                    }
                    file = true;
                    break;
                }
                if file {
                    CallerKind::Script
                } else if agent_env {
                    CallerKind::Agent
                } else if command_string && !tty {
                    CallerKind::Unknown
                } else {
                    CallerKind::Person
                }
            }
        }
    };
    Caller {
        kind,
        ran_by,
        anchor: None,
    }
}

/// Read every recorded run from `path`, skipping lines that don't parse.
/// A missing file is no runs.
pub fn read(path: &Path) -> std::io::Result<(Vec<Use>, usize)> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(e),
    };
    let mut uses = Vec::new();
    let mut skipped = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Use>(line) {
            Ok(u) => uses.push(u),
            Err(_) => skipped += 1,
        }
    }
    Ok((uses, skipped))
}

/// One form's summary: how often it ran, when last, and by what.
#[derive(Debug, Serialize)]
struct FormSummary {
    form: String,
    count: usize,
    last_at: String,
    callers: Vec<CallerSummary>,
}

#[derive(Debug, Serialize)]
struct CallerSummary {
    kind: CallerKind,
    ran_by: Option<String>,
    count: usize,
    last_at: String,
}

fn summarize(uses: &[Use]) -> Vec<FormSummary> {
    use std::collections::BTreeMap;
    // Per form, per (caller kind, ran_by): the count and the last run.
    type Callers<'a> = BTreeMap<(&'a str, Option<&'a str>), (usize, &'a str)>;
    let mut forms: BTreeMap<&str, Callers<'_>> = BTreeMap::new();
    for u in uses {
        for f in &u.forms {
            let callers = forms.entry(f.as_str()).or_default();
            let slot = callers
                .entry((u.caller.kind.as_str(), u.caller.ran_by.as_deref()))
                .or_insert((0, u.at.as_str()));
            slot.0 += 1;
            if u.at.as_str() > slot.1 {
                slot.1 = u.at.as_str();
            }
        }
    }
    forms
        .into_iter()
        .map(|(form, callers)| {
            let callers: Vec<CallerSummary> = callers
                .into_iter()
                .map(|((kind, ran_by), (count, last_at))| CallerSummary {
                    kind: match kind {
                        "script" => CallerKind::Script,
                        "agent" => CallerKind::Agent,
                        "person" => CallerKind::Person,
                        _ => CallerKind::Unknown,
                    },
                    ran_by: ran_by.map(str::to_string),
                    count,
                    last_at: last_at.to_string(),
                })
                .collect();
            FormSummary {
                form: form.to_string(),
                count: callers.iter().map(|c| c.count).sum(),
                last_at: callers
                    .iter()
                    .map(|c| c.last_at.clone())
                    .max()
                    .unwrap_or_default(),
                callers,
            }
        })
        .collect()
}

/// `koto old-forms [--json]`: print which old forms this host has run,
/// each with its count, its last run and what ran it.
pub(crate) fn handle(json: bool) -> anyhow::Result<()> {
    let root: PathBuf = crate::koto_home::koto_home_or_err()?;
    let path = root.join(FILE);
    let (uses, skipped) = match read(&path) {
        Ok(r) => r,
        Err(e) => super::exit_with_error_code(
            serde_json::json!({
                "error": format!("could not read {}: {e}", path.display()),
                "command": "old-forms",
            }),
            super::EXIT_INFRASTRUCTURE,
        ),
    };
    let forms = summarize(&uses);
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "v": 1,
                "file": path.display().to_string(),
                "runs": uses.len(),
                "unreadable_lines": skipped,
                "forms": forms,
            }))?
        );
        return Ok(());
    }
    if forms.is_empty() {
        println!("no old forms recorded in {}", path.display());
    }
    for f in &forms {
        println!("{}\t{} runs\tlast {}", f.form, f.count, f.last_at);
        for c in &f.callers {
            println!(
                "  {}\t{} runs\tlast {}\t{}",
                c.kind.as_str(),
                c.count,
                c.last_at,
                c.ran_by.as_deref().unwrap_or("(parent not read)")
            );
        }
    }
    if skipped > 0 {
        println!("{skipped} unreadable lines skipped in {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(parent: Option<&str>, agent: bool, tty: bool) -> CallerKind {
        judge(parent, agent, tty).kind
    }

    #[test]
    fn a_shell_running_a_file_is_a_script() {
        assert_eq!(
            kind(Some("bash /x/coordinate-open.sh --scope a"), true, false),
            CallerKind::Script
        );
        assert_eq!(
            kind(Some("/bin/sh -e ./run.sh"), false, true),
            CallerKind::Script
        );
    }

    #[test]
    fn a_program_that_isnt_a_shell_is_a_script() {
        assert_eq!(
            kind(Some("python3 tool.py"), true, false),
            CallerKind::Script
        );
        assert_eq!(
            kind(Some("/usr/local/bin/shirabe question raise"), false, false),
            CallerKind::Script
        );
    }

    #[test]
    fn a_command_string_is_an_agents_under_an_agents_environment() {
        assert_eq!(
            kind(Some("/bin/zsh -c koto session chain x"), true, false),
            CallerKind::Agent
        );
        assert_eq!(
            kind(Some("bash -lc koto session chain x"), true, false),
            CallerKind::Agent
        );
    }

    #[test]
    fn an_interactive_shell_is_a_person() {
        assert_eq!(kind(Some("-zsh"), false, true), CallerKind::Person);
        assert_eq!(kind(Some("bash"), false, false), CallerKind::Person);
        assert_eq!(
            kind(Some("bash -c koto x"), false, true),
            CallerKind::Person
        );
    }

    #[test]
    fn what_cant_be_told_is_unknown() {
        assert_eq!(
            kind(Some("sh -c koto x"), false, false),
            CallerKind::Unknown
        );
        assert_eq!(kind(None, false, false), CallerKind::Unknown);
        assert_eq!(kind(None, true, false), CallerKind::Agent);
    }

    #[test]
    fn the_bound_cuts_on_a_character_and_replaces_controls() {
        let long = "é".repeat(MAX_TEXT);
        let cut = bound(&long);
        assert!(cut.len() <= MAX_TEXT + 3);
        assert!(cut.ends_with("..."));
        assert_eq!(bound("a\tb\nc"), "a b c");
    }

    #[test]
    fn a_summary_groups_by_form_and_caller() {
        let u = |at: &str, forms: &[&str], kind: CallerKind, by: &str| Use {
            v: 1,
            at: at.to_string(),
            forms: forms.iter().map(|f| f.to_string()).collect(),
            koto: "0".to_string(),
            cwd: None,
            caller: Caller {
                kind,
                ran_by: Some(by.to_string()),
                anchor: None,
            },
        };
        let uses = [
            u(
                "2026-01-01T00:00:00Z",
                &["init --supersede", "init --carry"],
                CallerKind::Script,
                "bash a.sh",
            ),
            u(
                "2026-01-02T00:00:00Z",
                &["init --supersede"],
                CallerKind::Script,
                "bash a.sh",
            ),
            u(
                "2026-01-03T00:00:00Z",
                &["init --supersede"],
                CallerKind::Agent,
                "zsh -c koto",
            ),
        ];
        let s = summarize(&uses);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].form, "init --carry");
        assert_eq!(s[1].form, "init --supersede");
        assert_eq!(s[1].count, 3);
        assert_eq!(s[1].last_at, "2026-01-03T00:00:00Z");
        assert_eq!(s[1].callers.len(), 2);
        let script = s[1]
            .callers
            .iter()
            .find(|c| c.kind == CallerKind::Script)
            .unwrap();
        assert_eq!(
            (script.count, script.last_at.as_str()),
            (2, "2026-01-02T00:00:00Z")
        );
    }
}
