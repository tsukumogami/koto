//! Materialize a session's `/workflows` artifact off the commit funnel.
//!
//! [`materialize_after_commit`] is called at the end of
//! `LocalBackend::append_event` -- the single low-level commit funnel every
//! state mutation passes through -- so it fires uniformly for `koto next`,
//! directed `--to`, `koto rewind`, and error/limit exits without instrumenting
//! individual commands. It is **best-effort**: it never fails the commit
//! (mirroring the cloud backend's swallow-on-side-effect discipline).
//!
//! Rendering is on by default (`workflows.native`, default true): a session
//! writes when it can resolve a target directory -- a published location, the
//! `KOTO_WORKFLOWS_DIR` host handoff, or self-discovery from the Claude Code
//! session environment. When none resolves (fully headless) or the operator has
//! opted out (`workflows.native = false`), the function returns after a cheap
//! probe, writing nothing -- koto's default path is untouched there.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::session::context::ContextStore;
use crate::session::local::LocalBackend;
use crate::session::SessionBackend;

use super::contract::{
    cut_escaped, gate_name_display, workflow_filename, Phase, ProgressNode, RenderStatus,
    WorkflowFile,
};
use super::discover;
use super::project::{self, PhaseEntry, PhaseStatus, StateOutcome};
use super::retention;

/// Max characters in a `promptPreview` / `resultPreview` line before it is
/// truncated with an ellipsis (keeps the entry legible, not a full dump).
const PREVIEW_MAX: usize = 240;

/// Environment variable through which a hosting Claude Code session's
/// `SessionStart` hook hands koto the session's `/workflows` directory.
pub const WORKFLOWS_DIR_ENV: &str = "KOTO_WORKFLOWS_DIR";

// `CLAUDE_SESSION_ID_ENV` is the variable Claude Code sets to the viewing
// session's id in every subprocess. Under `workflows.native` (default on),
// koto self-discovers the session's `/workflows` directory from it -- no
// `SessionStart` hook required.
use crate::host_env::{host_env, CLAUDE_SESSION_ID_ENV};

/// Materialize `session_id`'s `/workflows` artifact after a state-commit.
///
/// Best-effort: any failure is logged and swallowed so the commit itself never
/// fails. `backend` and `store` are the same `LocalBackend`, passed as its two
/// trait faces.
///
/// Not re-entrant: materializing can publish a location, and publishing
/// appends a `context_added` event through the same commit funnel. That
/// nested append does not materialize again; the outer materialization is
/// already writing the session's file.
pub fn materialize_after_commit(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    session_id: &str,
) {
    let Some(_guard) = MaterializeGuard::enter() else {
        return;
    };
    #[cfg(test)]
    MATERIALIZE_RUNS.with(|n| n.set(n.get() + 1));
    if let Err(e) = try_materialize(backend, store, session_id) {
        eprintln!("warning: /workflows materialization skipped for {session_id}: {e}");
    }
}

thread_local! {
    static MATERIALIZING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks this thread as materializing for as long as it lives.
struct MaterializeGuard;

impl MaterializeGuard {
    /// `None` when this thread is already materializing.
    fn enter() -> Option<Self> {
        MATERIALIZING.with(|m| {
            if m.get() {
                None
            } else {
                m.set(true);
                Some(MaterializeGuard)
            }
        })
    }
}

impl Drop for MaterializeGuard {
    fn drop(&mut self) {
        MATERIALIZING.with(|m| m.set(false));
    }
}

#[cfg(test)]
thread_local! {
    /// How many materializations this thread has run, for tests.
    static MATERIALIZE_RUNS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn try_materialize(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    session_id: &str,
) -> anyhow::Result<()> {
    // An anchor or an anchor's close session is not a workflow, and
    // resolving a target could publish a location into it.
    if backend
        .read_header(session_id)
        .is_ok_and(|h| h.session_kind().is_koto_owned())
    {
        return Ok(());
    }

    // Render gate: resolve the target directory, or return writing nothing.
    let dir = match resolve_target_dir(backend, store, session_id)? {
        Some(d) => d,
        None => return Ok(()),
    };

    let enriched = match project::derive_enriched_projection(backend, session_id) {
        Some(p) => p,
        None => return Ok(()),
    };
    let proj = &enriched.base;

    // A UUID is required for a non-colliding filename; skip pre-UUID legacy
    // sessions (session_id empty) rather than write an ambiguous file.
    if proj.session_id.is_empty() {
        return Ok(());
    }

    let target = LocalBackend::recorded_path(
        session_id,
        "session_id",
        &dir,
        &workflow_filename(&proj.session_id),
    )?;
    let start_time = match std::fs::read(&target) {
        Ok(entry) => {
            may_replace(backend, session_id, &proj.session_id, &entry)
                .map_err(|why| anyhow::anyhow!("{} is left as it is: {why}", target.display()))?;
            stable_start_time(&entry)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => now_millis(),
        Err(e) => return Err(anyhow::anyhow!("{} can't be read: {e}", target.display())),
    };
    let active = active_step(
        proj.status,
        enriched.blocked_gate.as_deref(),
        proj.cancelled,
        proj.current_state.as_deref().unwrap_or(""),
    );
    let (phases, progress) = build_detail(&enriched.phases, &active);
    let mut file = WorkflowFile::new(
        &proj.session_id,
        &proj.workflow,
        proj.display_name.clone(),
        proj.current_state.clone(),
        proj.status,
        start_time,
    )
    .with_detail(phases, progress)
    .with_holdings(enriched.holdings.clone());
    // The summary names the gate even when the template can't be read and
    // there is no phase list to carry a Blocked step.
    if let Some(gate) = enriched.blocked_gate.as_deref() {
        file = file.with_blocked_gate(gate);
    }
    let bytes = file.to_json_bytes()?;
    atomic_write(&dir, &target, &bytes)?;
    // Bound the directory, and reconcile entries whose sessions went quiet,
    // now that this entry is the newest on disk. The sweep never fails, so
    // it can't turn a written entry into an error.
    retention::apply(
        &dir,
        &target,
        SystemTime::now(),
        &retention::Limits::default(),
    );
    Ok(())
}

/// The shape of the active phase's `workflow_agent` step.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveStep {
    state: &'static str,
    blocked: bool,
    error: String,
}

/// The active step for a session's classification.
///
/// Claude Code 2.1.314 draws a `progress` step on a run that isn't running as
/// Stopped and counts a phase's `done` steps over all its steps, so the step
/// follows the classification rather than the phase's position:
///
/// - blocked: an `error` flagged `blocked`, drawn Blocked with the failing
///   gate as its Outcome;
/// - completed: `done`, so the terminal phase reads 1/1 and nothing reads
///   Stopped;
/// - failed: an `error` without the flag, drawn failed, saying it was
///   cancelled at `state` (`cancelled`) or that it ended at `state`;
/// - running: `progress`.
///
/// `state` is the session's current state; it is cut and escaped like a gate
/// name before it is joined into the `error` line. An empty `state` (a
/// session that failed before it entered any state) gives the bare
/// `cancelled` or `failed`, never a line ending in `at `.
fn active_step(
    status: RenderStatus,
    blocked_gate: Option<&str>,
    cancelled: bool,
    state: &str,
) -> ActiveStep {
    let step = |state: &'static str, blocked: bool, error: String| ActiveStep {
        state,
        blocked,
        error,
    };
    match (status, blocked_gate) {
        (RenderStatus::Blocked, Some(gate)) => step(
            "error",
            true,
            format!("gate {}: FAIL", gate_name_display(gate)),
        ),
        (RenderStatus::Completed, _) => step("done", false, String::new()),
        // A session cancelled before it entered any state has no name to
        // give; it reads the bare reason rather than a dangling `at `.
        (RenderStatus::Failed, _) if state.is_empty() => step(
            "error",
            false,
            if cancelled { "cancelled" } else { "failed" }.to_string(),
        ),
        (RenderStatus::Failed, _) => {
            let how = if cancelled { "cancelled" } else { "ended" };
            step(
                "error",
                false,
                format!("{how} at {}", gate_name_display(state)),
            )
        }
        _ => step("progress", false, String::new()),
    }
}

/// Map the enriched phase list onto the `/workflows` `phases` and
/// `workflowProgress` fields: one `Phase` per phase, a `workflow_phase` marker
/// per phase, and a `workflow_agent` step per visited/active phase (carrying
/// the phase's directive as `promptPreview` and its outcome as `resultPreview`).
/// The active phase's step takes its shape from `active`.
///
/// Every string here comes from the template or the event log and is drawn by
/// Claude Code's own screen, so each is escaped exactly once on its way in:
/// the title (a humanized state name) here, the directive in [`preview`], and
/// the gate name and evidence keys in [`outcome_line`], whose line is already
/// escaped by the time [`phase_detail`] and [`cap_preview`] cut it.
fn build_detail(phases: &[PhaseEntry], active: &ActiveStep) -> (Vec<Phase>, Vec<ProgressNode>) {
    use crate::session_view::{sanitize_capped, FACT_CAP};
    let mut out_phases = Vec::with_capacity(phases.len());
    let mut progress = Vec::new();
    let mut step_index: u32 = 0;

    for (i, entry) in phases.iter().enumerate() {
        let phase_index = (i + 1) as u32;
        let title = sanitize_capped(&entry.title, FACT_CAP).into_string();
        out_phases.push(Phase {
            title: title.clone(),
            detail: phase_detail(entry, active),
        });
        progress.push(ProgressNode::WorkflowPhase {
            index: phase_index,
            title: title.clone(),
        });
        // A step is emitted only for phases the session has entered (done) or
        // is in (active); upcoming phases render as a bare marker.
        let (state, blocked, error) = match entry.status {
            PhaseStatus::Done => ("done", false, String::new()),
            PhaseStatus::Active => (active.state, active.blocked, active.error.clone()),
            PhaseStatus::Upcoming => continue,
        };
        step_index += 1;
        progress.push(ProgressNode::WorkflowAgent {
            index: step_index,
            label: title.clone(),
            phase_index,
            phase_title: title,
            state: state.to_string(),
            prompt_preview: preview(&entry.directive),
            result_preview: cap_preview(&outcome_line(&entry.outcome)),
            blocked,
            error,
        });
    }

    (out_phases, progress)
}

/// The subtitle line for a phase in the `phases` array. A phase's own gate or
/// evidence line wins; with none, the active phase reads what its step says:
/// `done` on a completed session, the failure line on a failed one, and
/// `in progress` otherwise.
///
/// The outcome line arrives escaped from [`outcome_line`]; it is only cut
/// here, at the fact cap, never escaped again.
fn phase_detail(entry: &PhaseEntry, active: &ActiveStep) -> String {
    use crate::session_view::{CUT_MARKER, FACT_CAP};
    let line = outcome_line(&entry.outcome);
    match entry.status {
        PhaseStatus::Active if line.is_empty() => match active.state {
            "done" => "done".to_string(),
            "error" if !active.blocked => active.error.clone(),
            _ => "in progress".to_string(),
        },
        PhaseStatus::Done if line.is_empty() => "done".to_string(),
        PhaseStatus::Upcoming => String::new(),
        _ => match cut_escaped(&line, FACT_CAP) {
            (kept, true) => kept + CUT_MARKER,
            (kept, false) => kept,
        },
    }
}

/// A one-line summary of what a phase produced: its gate outcome if a gate was
/// evaluated, else its evidence field names, else empty. Escaped: the gate name
/// goes through [`gate_name_display`] and each evidence key through the shared
/// sanitizer. The gate's captured output is never part of it.
fn outcome_line(outcome: &StateOutcome) -> String {
    if let Some(gate) = &outcome.gate {
        return format!(
            "gate {}: {}",
            gate_name_display(&gate.name),
            if gate.passed { "PASS" } else { "FAIL" }
        );
    }
    if !outcome.evidence.is_empty() {
        return evidence_summary(&outcome.evidence);
    }
    String::new()
}

/// Summarize submitted evidence by its field names, e.g.
/// `evidence: acknowledgement, diff`, each name escaped. Falls back to a plain
/// marker when the field-sets carry no keys.
fn evidence_summary(evidence: &[serde_json::Value]) -> String {
    use crate::session_view::sanitize_one_line;
    let mut keys: Vec<&str> = Vec::new();
    for entry in evidence {
        if let Some(obj) = entry.as_object() {
            for k in obj.keys() {
                if !keys.contains(&k.as_str()) {
                    keys.push(k);
                }
            }
        }
    }
    if keys.is_empty() {
        "evidence submitted".to_string()
    } else {
        let shown: Vec<String> = keys
            .iter()
            .map(|k| sanitize_one_line(k).into_string())
            .collect();
        format!("evidence: {}", shown.join(", "))
    }
}

/// Collapse raw text (a directive) into a single-line, escaped,
/// length-bounded preview.
fn preview(s: &str) -> String {
    use crate::session_view::sanitize_one_line;
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    cap_preview(sanitize_one_line(&one_line).as_str())
}

/// Bound an already-escaped one-line text at [`PREVIEW_MAX`] characters with
/// an ellipsis, without splitting an escape.
fn cap_preview(escaped: &str) -> String {
    match cut_escaped(escaped, PREVIEW_MAX) {
        (mut kept, true) => {
            kept.push('\u{2026}'); // ellipsis
            kept
        }
        (kept, false) => kept,
    }
}

/// Resolve the target `/workflows` directory, applying the render gate.
///
/// Resolution order:
/// 1. `KOTO_WORKFLOWS_DIR` -- an explicit host handoff (e.g. a SessionStart
///    hook). Wins for this call. Self-published into this session's store
///    only when it has no location yet, so descendants discover it by the
///    ancestor walk.
/// 2. The nearest published ancestor (a location this session self-published on
///    a prior commit, or an ancestor's). A cheap key probe; no config load
///    while the location still belongs to the driving Claude Code session.
///    When it names another Claude Code session's folder and a different
///    session now drives the run (a resume or a directory change, koto#361), the
///    location follows the new driver: see [`follow_driving_session`].
/// 3. `workflows.native` (default on): self-discover the hosting Claude Code
///    session's `/workflows` directory from the environment. Reached when no
///    session in the chain has a location yet, which is a participating
///    session's first commit; skipped when the operator has opted out
///    (`workflows.native = false`).
///
/// `None` means no target resolved: write nothing, default path untouched
/// (fully headless, or opted out).
fn resolve_target_dir(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    session_id: &str,
) -> anyhow::Result<Option<PathBuf>> {
    // 1. Explicit host handoff.
    if let Some(env_dir) = host_env(WORKFLOWS_DIR_ENV) {
        let env_dir = env_dir.trim().to_string();
        if !env_dir.is_empty() {
            self_publish_if_absent(backend, store, session_id, &env_dir);
            return Ok(Some(PathBuf::from(env_dir)));
        }
    }
    // 2. Nearest published ancestor (self-published or hierarchy), moved to
    //    the driving Claude Code session's folder when that has changed.
    if let Some((owner, stored)) = discover::resolve_publish_owner(backend, store, session_id)? {
        if let Some(moved) = follow_driving_session(backend, store, session_id, &owner, &stored) {
            return Ok(Some(moved));
        }
        return Ok(Some(stored));
    }
    // 3. Config gate (on by default): self-discover from the Claude Code
    //    session environment unless the operator opted out.
    if workflows_native_enabled() {
        if let Some(dir) = resolve_from_claude_env() {
            if let Some(s) = dir.to_str() {
                self_publish_if_absent(backend, store, session_id, s);
            }
            return Ok(Some(dir));
        }
    }
    Ok(None)
}

/// The driving Claude Code session's `/workflows` folder, when the stored
/// location `stored` (published on `owner`) belongs to a different Claude
/// Code session and should follow the driver (koto#361). `None` keeps the
/// stored location.
///
/// The session a self-discovered location was resolved for is part of its
/// path, `$HOME/.claude/projects/<project>/<session>/workflows`, so the check
/// starts with a string compare against the current `CLAUDE_CODE_SESSION_ID`
/// and stops there when nothing changed. It moves the location only when all
/// of these hold:
///
/// - the current id is set and non-empty;
/// - `stored` is a Claude Code session folder under this `HOME`'s projects
///   root, for a session other than the current one (a custom directory never
///   moves);
/// - the location wasn't set with `koto workflows publish`
///   ([`discover::is_explicit_location`]);
/// - `workflows.native` is on;
/// - the current session's transcript exists under the projects root (a
///   stale id or a non-Claude agent keeps the stored folder).
///
/// When `session_id` owns the location, the new folder is published on it
/// (which rewrites the key and appends one `context_added`). When the
/// location belongs to an ancestor, nothing is written: the descendant
/// renders into the new folder for this commit only, gets no key of its own
/// to shadow the ancestor's, and no event lands in another session's log.
/// The ancestor's key moves on the ancestor's own next commit.
///
/// The old folder is left as it is.
fn follow_driving_session(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    session_id: &str,
    owner: &str,
    stored: &Path,
) -> Option<PathBuf> {
    let current = host_env(CLAUDE_SESSION_ID_ENV)?;
    let current = current.trim();
    if current.is_empty() {
        return None;
    }
    let projects = claude_projects_root()?;
    let stored_session = claude_session_of(stored, &projects)?;
    if stored_session == std::ffi::OsStr::new(current) {
        return None;
    }
    if discover::is_explicit_location(store, owner, stored) || !workflows_native_enabled() {
        return None;
    }
    let project_dir = find_session_project_dir(&projects, current)?;
    let dir = project_dir.join(current).join("workflows");
    if owner == session_id {
        if let Some(s) = dir.to_str() {
            let _ = discover::publish_location(backend, store, session_id, s);
        }
    }
    Some(dir)
}

/// The Claude Code session a `/workflows` folder belongs to, when `location`
/// has the shape self-discovery gives it:
/// `<projects>/<project>/<session>/workflows`. `None` for any other path.
fn claude_session_of<'a>(location: &'a Path, projects: &Path) -> Option<&'a std::ffi::OsStr> {
    if location.file_name()? != "workflows" {
        return None;
    }
    let session_dir = location.parent()?;
    let project_dir = session_dir.parent()?;
    if project_dir.file_name().is_none() || project_dir.parent()? != projects {
        return None;
    }
    session_dir.file_name()
}

/// Publish `dir` as `session_id`'s location if it has not already published one
/// (so descendants can discover it by the ancestor walk). Best-effort. It
/// never replaces a location; the only rewrite on the commit path is
/// [`follow_driving_session`]'s, when another Claude Code session drives the
/// run.
fn self_publish_if_absent(
    backend: &dyn SessionBackend,
    store: &dyn ContextStore,
    session_id: &str,
    dir: &str,
) {
    if !discover::has_published_location(store, session_id) {
        let _ = discover::publish_location(backend, store, session_id, dir);
    }
}

/// Whether `workflows.native` is enabled (default true). Best-effort: a
/// config-load failure (a malformed config file) reads as disabled -- the
/// conservative side for a directory koto does not own. Absence of any config
/// file is not a failure; it resolves to the default (on).
fn workflows_native_enabled() -> bool {
    crate::config::resolve::load_config()
        .map(|c| c.workflows.native)
        .unwrap_or(false)
}

/// Derive the hosting Claude Code session's `/workflows` directory from the
/// environment, with no SessionStart hook.
///
/// Claude Code exposes the viewing session's id to every subprocess as
/// [`CLAUDE_SESSION_ID_ENV`] and renders `<projectDir>/<sessionId>/workflows/*.json`,
/// where `<projectDir>` is the directory holding the session transcript
/// `<sessionId>.jsonl` under `~/.claude/projects/`. Returns `None` when the env
/// var is unset/empty or no matching transcript exists (e.g. a fully headless
/// run) -- in which case nothing renders and the dashboard stays the surface.
fn resolve_from_claude_env() -> Option<PathBuf> {
    let session_id = host_env(CLAUDE_SESSION_ID_ENV)?;
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return None;
    }
    let projects = claude_projects_root()?;
    let project_dir = find_session_project_dir(&projects, session_id)?;
    Some(project_dir.join(session_id).join("workflows"))
}

/// `$HOME/.claude/projects`, where Claude Code keeps each project's session
/// transcripts and `/workflows` folders. `None` when `HOME` is unset.
fn claude_projects_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(".claude").join("projects"))
}

/// Find the project directory under `projects` that holds `<session_id>.jsonl`.
/// The workflows directory is keyed to the session's project (where its
/// transcript lives), not the koto process cwd, so the transcript's location is
/// the authority. Returns the first match, or `None`.
fn find_session_project_dir(projects: &Path, session_id: &str) -> Option<PathBuf> {
    let transcript = format!("{session_id}.jsonl");
    for entry in std::fs::read_dir(projects).ok()?.flatten() {
        let dir = entry.path();
        if dir.join(&transcript).is_file() {
            return Some(dir);
        }
    }
    None
}

/// A stable `startTime`: reuse the value already on disk (so the entry's start
/// does not jump on each re-write), else the current epoch-millis.
fn stable_start_time(entry: &[u8]) -> u64 {
    serde_json::from_slice::<serde_json::Value>(entry)
        .ok()
        .and_then(|v| v.get("startTime").and_then(serde_json::Value::as_u64))
        .unwrap_or_else(now_millis)
}

/// Whether `session` may write over the entry `entry` kept under its id
/// ([`crate::session::same_id`]). Every koto that writes entries names the
/// session in them, and writes them whole, so one that names none isn't
/// koto's and is left.
fn may_replace(
    backend: &dyn SessionBackend,
    session: &str,
    id: &str,
    entry: &[u8],
) -> Result<(), String> {
    let entry: serde_json::Value =
        serde_json::from_slice(entry).map_err(|_| "it isn't an entry koto wrote".to_string())?;
    let named = entry
        .pointer("/koto/workflow")
        .and_then(serde_json::Value::as_str)
        .ok_or("it doesn't name the session it is for")?;
    crate::session::same_id::may_change(|name| backend.session_dir(name), session, id, named)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Write `bytes` to `target` atomically (temp file in the same directory, then
/// rename), creating `dir` when absent, so a concurrent `/workflows` reopen
/// never observes a half-written file.
fn atomic_write(dir: &Path, target: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    stage(dir, bytes)?
        .persist(target)
        .map_err(|e| anyhow::anyhow!("persist /workflows file: {}", e.error))?;
    Ok(())
}

/// Write `bytes` to a new `.koto-wf-*.tmp` file in `dir` (created fresh,
/// owner-only), synced, for the caller to rename over its target. Dropping
/// it unrenamed removes it. Every koto write into a `/workflows` directory
/// goes through here: an entry write and the retention sweep's reconcile,
/// which checks the entry between staging and renaming.
pub(super) fn stage(dir: &Path, bytes: &[u8]) -> std::io::Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-wf-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{Event, EventPayload, StateFileHeader};
    use crate::host_env::set_host_env_for_test;
    use tempfile::TempDir;

    /// The name an inline session's log records for the compiled template
    /// in its own directory.
    const OWN_TEMPLATE: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json";

    fn make_header(workflow: &str) -> StateFileHeader {
        let mut h: StateFileHeader = serde_json::from_str(
            r#"{"schema_version":1,"workflow":"x","template_hash":"h","created_at":"2026-01-01T00:00:00Z"}"#,
        )
        .expect("minimal header deserializes");
        h.workflow = workflow.to_string();
        h.session_id = format!("{workflow}-uuid");
        h
    }

    fn init_session(backend: &LocalBackend, workflow: &str) {
        let header = make_header(workflow);
        let init = Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: OWN_TEMPLATE.to_string(),
                variables: Default::default(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        };
        backend
            .init_state_file(workflow, header, vec![init])
            .expect("init session");
    }

    fn transition(backend: &LocalBackend, id: &str, to: &str) {
        let payload = EventPayload::Transitioned {
            from: None,
            to: to.to_string(),
            condition_type: "evidence".to_string(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        };
        backend
            .append_event(id, &payload, "2026-01-01T00:01:00Z")
            .expect("append transition");
    }

    /// A four-state linear template (gather_context -> implement -> verify ->
    /// review[terminal]) with a directive per state and a gate on `verify`.
    const MULTI_PHASE_TEMPLATE: &str = r#"{
        "format_version": 1,
        "name": "impl-feature",
        "version": "1.0",
        "initial_state": "gather_context",
        "states": {
            "gather_context": {
                "directive": "Read the issue and map the module.",
                "transitions": [{"target": "implement"}]
            },
            "implement": {
                "directive": "Implement the change per the gathered context.",
                "transitions": [{"target": "verify"}]
            },
            "verify": {
                "directive": "Run the test suite and submit the result.",
                "transitions": [{"target": "review"}],
                "gates": {"tests-pass": {"type": "command", "command": "cargo test"}}
            },
            "review": {
                "directive": "Review the change and finish.",
                "terminal": true
            }
        }
    }"#;

    /// Write a compiled template at the session's own copy (the path the
    /// init event references, resolved relative to the session dir).
    fn write_template(backend: &LocalBackend, id: &str, json: &str) {
        let path = backend.session_dir(id).join(OWN_TEMPLATE);
        std::fs::write(path, json).expect("write template");
    }

    fn submit_evidence(backend: &LocalBackend, id: &str, state: &str, key: &str, value: &str) {
        let mut fields = std::collections::HashMap::new();
        fields.insert(
            key.to_string(),
            serde_json::Value::String(value.to_string()),
        );
        let payload = EventPayload::EvidenceSubmitted {
            state: state.to_string(),
            fields,
            submitter_cwd: None,
            source: None,
            exported_fields: None,
        };
        backend
            .append_event(id, &payload, "2026-01-01T00:01:00Z")
            .expect("append evidence");
    }

    fn evaluate_gate(backend: &LocalBackend, id: &str, state: &str, gate: &str, outcome: &str) {
        let payload = EventPayload::GateEvaluated {
            state: state.to_string(),
            gate: gate.to_string(),
            output: serde_json::json!({}),
            outcome: outcome.to_string(),
            timestamp: "2026-01-01T00:01:00Z".to_string(),
            check: Default::default(),
            streams: None,
            poll: None,
        };
        backend
            .append_event(id, &payload, "2026-01-01T00:01:00Z")
            .expect("append gate");
    }

    /// AC1 + AC2: a multi-phase running session renders its phases in order with
    /// the active one marked, completed phases carrying their outcomes, and the
    /// active phase's directive legible.
    #[test]
    fn ac1_ac2_multi_phase_ordered_active_marked_with_detail() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        // Drive through gather_context (with evidence) and implement, landing on
        // verify as the active (non-terminal) phase.
        submit_evidence(
            &backend,
            "solo",
            "gather_context",
            "files",
            "auth/provider.rs",
        );
        transition(&backend, "solo", "implement");
        transition(&backend, "solo", "verify");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");

        // Non-terminal -> running.
        assert_eq!(v["status"], "running");

        // Phases in structural order.
        let titles: Vec<&str> = v["phases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            titles,
            vec!["Gather context", "Implement", "Verify", "Review"]
        );

        // The progress tree marks every phase, in order.
        let progress = v["workflowProgress"].as_array().unwrap();
        let phase_markers: Vec<&str> = progress
            .iter()
            .filter(|n| n["type"] == "workflow_phase")
            .map(|n| n["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            phase_markers,
            vec!["Gather context", "Implement", "Verify", "Review"]
        );

        // The active phase (verify) is a `progress` step carrying its directive.
        let active = progress
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Verify")
            .expect("active verify step");
        assert_eq!(active["state"], "progress");
        assert!(active["promptPreview"]
            .as_str()
            .unwrap()
            .contains("Run the test suite"));

        // A completed phase (gather_context) is `done` and shows its evidence.
        let done = progress
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Gather context")
            .expect("done gather step");
        assert_eq!(done["state"], "done");
        assert!(done["resultPreview"]
            .as_str()
            .unwrap()
            .contains("evidence: files"));

        // Upcoming phase (review) has a marker but no agent step.
        assert!(!progress
            .iter()
            .any(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Review"));
    }

    /// AC3: a session whose latest current-epoch gate did not pass is written
    /// top-level `running` (the only status Claude Code doesn't count as
    /// completed), with `koto.status` `blocked`, its active step an `error`
    /// flagged `blocked` that names the gate, and a summary saying so.
    #[test]
    fn ac3_gate_blocked_renders_blocked() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "implement");
        transition(&backend, "solo", "verify");
        evaluate_gate(&backend, "solo", "verify", "tests-pass", "failed");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "running");
        assert_eq!(v["koto"]["status"], "blocked");
        assert_eq!(
            v["summary"],
            "koto \u{b7} solo \u{b7} verify \u{b7} blocked on gate tests-pass"
        );

        let step = v["workflowProgress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Verify")
            .expect("active verify step")
            .clone();
        assert_eq!(step["state"], "error");
        assert_eq!(step["blocked"], true);
        assert_eq!(step["error"], "gate tests-pass: FAIL");
        assert_eq!(step["resultPreview"], "gate tests-pass: FAIL");

        // The active phase's outcome shows the failed gate.
        let verify_detail = v["phases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "Verify")
            .unwrap()["detail"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(verify_detail, "gate tests-pass: FAIL");
    }

    /// A passed gate does not block: the session stays running (and the phase's
    /// outcome shows the PASS).
    #[test]
    fn passed_gate_is_not_blocked() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "implement");
        transition(&backend, "solo", "verify");
        evaluate_gate(&backend, "solo", "verify", "tests-pass", "passed");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "running");
        assert_eq!(v["koto"]["status"], "running");
        assert_eq!(v["summary"], "koto \u{b7} solo \u{b7} verify");
        let step = v["workflowProgress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Verify")
            .expect("active verify step")
            .clone();
        assert_eq!(step["state"], "progress");
        assert!(step.get("blocked").is_none());
        assert!(step.get("error").is_none());
    }

    #[test]
    fn active_step_follows_the_classification() {
        assert_eq!(
            active_step(RenderStatus::Blocked, Some("tests-pass"), false, "verify"),
            ActiveStep {
                state: "error",
                blocked: true,
                error: "gate tests-pass: FAIL".to_string(),
            }
        );
        let running = ActiveStep {
            state: "progress",
            blocked: false,
            error: String::new(),
        };
        assert_eq!(
            active_step(RenderStatus::Running, None, false, "verify"),
            running
        );
        // A gate name with a control character is escaped in the error.
        assert_eq!(
            active_step(RenderStatus::Blocked, Some("a\u{7}b"), false, "verify").error,
            "gate a\\u{7}b: FAIL"
        );
    }

    #[test]
    fn active_step_on_a_completed_session_is_done() {
        assert_eq!(
            active_step(RenderStatus::Completed, None, false, "review"),
            ActiveStep {
                state: "done",
                blocked: false,
                error: String::new(),
            }
        );
    }

    #[test]
    fn active_step_on_a_failed_session_says_why() {
        assert_eq!(
            active_step(RenderStatus::Failed, None, true, "verify"),
            ActiveStep {
                state: "error",
                blocked: false,
                error: "cancelled at verify".to_string(),
            }
        );
        assert_eq!(
            active_step(RenderStatus::Failed, None, false, "failed"),
            ActiveStep {
                state: "error",
                blocked: false,
                error: "ended at failed".to_string(),
            }
        );
        // The state name is escaped and cut at the shared gate-name cap.
        assert_eq!(
            active_step(RenderStatus::Failed, None, true, "a\u{7}b").error,
            "cancelled at a\\u{7}b"
        );
        let long = "s".repeat(crate::workflows_surface::GATE_NAME_CAP + 10);
        let error = active_step(RenderStatus::Failed, None, false, &long).error;
        assert_eq!(error, format!("ended at {}", gate_name_display(&long)));
        assert!(!error.contains(&long), "the long state name is cut");
    }

    /// A failed session with no current state never gets an `error` line
    /// that ends in `at ` with an empty name.
    #[test]
    fn active_step_on_a_failed_session_with_no_state_reads_a_reason() {
        for (cancelled, want) in [(true, "cancelled"), (false, "failed")] {
            let step = active_step(RenderStatus::Failed, None, cancelled, "");
            assert_eq!(step.state, "error");
            assert!(!step.blocked);
            assert_eq!(step.error, want);
            assert!(!step.error.trim_end().ends_with(" at"), "{:?}", step.error);
        }
    }

    /// A session cancelled at a non-terminal state writes its active step as
    /// an unflagged `error` naming the state, and the phase shows that line.
    #[test]
    fn a_cancelled_session_renders_its_active_step_failed() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "implement");
        backend
            .append_event(
                "solo",
                &EventPayload::WorkflowCancelled {
                    state: "implement".to_string(),
                    reason: "operator".to_string(),
                    replaced_by: None,
                    replaced_by_session_id: None,
                },
                "2026-01-01T00:02:00Z",
            )
            .expect("append cancel");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "failed");
        assert_eq!(v["koto"]["status"], "failed");
        let step = v["workflowProgress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Implement")
            .expect("active implement step")
            .clone();
        assert_eq!(step["state"], "error");
        assert!(step.get("blocked").is_none());
        assert_eq!(step["error"], "cancelled at implement");
        let detail = v["phases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "Implement")
            .unwrap()["detail"]
            .clone();
        assert_eq!(detail, "cancelled at implement");
    }

    /// A session that ended at a failure-named terminal state writes its
    /// active step as an unflagged `error` saying where it ended.
    #[test]
    fn a_failure_terminal_renders_its_active_step_failed() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(
            &backend,
            "solo",
            r#"{"format_version":1,"name":"n","version":"1","initial_state":"build",
                "states":{
                  "build":{"directive":"Build it.","transitions":[{"target":"failed"}]},
                  "failed":{"directive":"It failed.","terminal":true}
                }}"#,
        );
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "failed");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "failed");
        assert_eq!(v["koto"]["status"], "failed");
        let progress = v["workflowProgress"].as_array().unwrap();
        let step = progress
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Failed")
            .expect("active failed step");
        assert_eq!(step["state"], "error");
        assert!(step.get("blocked").is_none());
        assert_eq!(step["error"], "ended at failed");
        let build = progress
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Build")
            .expect("done build step");
        assert_eq!(build["state"], "done");
    }

    /// A blocked session whose template can't be read has no phase list, but
    /// its summary still names the gate.
    #[test]
    fn a_blocked_session_without_a_template_names_the_gate_in_its_summary() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "verify");
        evaluate_gate(&backend, "solo", "verify", "tests-pass", "failed");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "running");
        assert_eq!(v["koto"]["status"], "blocked");
        assert!(v.get("workflowProgress").is_none());
        assert_eq!(
            v["summary"],
            "koto \u{b7} solo \u{b7} verify \u{b7} blocked on gate tests-pass"
        );
    }

    /// Reaching the terminal state renders `completed` and still carries the
    /// full ordered phase list, with every step `done`: the terminal phase
    /// reads finished, not `in progress` (koto#554).
    #[test]
    fn terminal_renders_completed_with_phases() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "implement");
        transition(&backend, "solo", "verify");
        evaluate_gate(&backend, "solo", "verify", "tests-pass", "passed");
        transition(&backend, "solo", "review");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["status"], "completed");
        assert_eq!(v["koto"]["status"], "completed");
        assert_eq!(v["phases"].as_array().unwrap().len(), 4);
        // The terminal phase is the active one now, and it reads done.
        let progress = v["workflowProgress"].as_array().unwrap();
        let review = progress
            .iter()
            .find(|n| n["type"] == "workflow_agent" && n["phaseTitle"] == "Review")
            .expect("review step");
        assert_eq!(review["state"], "done");
        assert!(review.get("blocked").is_none());
        assert!(review.get("error").is_none());
        assert!(progress
            .iter()
            .filter(|n| n["type"] == "workflow_agent")
            .all(|n| n["state"] == "done"));
        let review_detail = v["phases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "Review")
            .unwrap()["detail"]
            .clone();
        assert_eq!(review_detail, "done");
    }

    /// The enriched file carries the holdings summary -- key names and sizes
    /// folded from the event log alone -- and never the keys' hashes or any
    /// content byte. No context file exists on disk here, so a fold that
    /// reached for the store instead of the log would have nothing to read.
    #[test]
    fn holdings_in_file_carry_names_and_sizes_never_hashes_or_content() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        let add = |key: &str, hash: &str, size: u64| {
            let payload = EventPayload::ContextAdded {
                key: key.to_string(),
                hash: hash.to_string(),
                size,
                writer: Some("agent".to_string()),
            };
            backend
                .append_event("solo", &payload, "2026-01-01T00:02:00Z")
                .expect("append context_added");
        };
        add("notes.md", "aaaa1111deadbeef", 64);
        add("research/long.md", "bbbb2222deadbeef", 1_000);
        // A removed key must not linger in the summary.
        add("scratch.md", "cccc3333deadbeef", 9);
        backend
            .append_event(
                "solo",
                &EventPayload::ContextRemoved {
                    key: "scratch.md".to_string(),
                    writer: Some("agent".to_string()),
                },
                "2026-01-01T00:03:00Z",
            )
            .expect("append context_removed");

        let path = wf.path().join(workflow_filename("solo-uuid"));
        let bytes = std::fs::read(&path).expect("file written");
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        let holdings = &v["koto"]["holdings"];
        // Three live keys: the two added above plus koto's own
        // `workflows/publish-location`, a real context key `publish_location`
        // wrote -- the summary reports what the session holds, koto's
        // plumbing included. Its size tracks the temp path, so the byte
        // total is checked relative to it.
        assert_eq!(holdings["keyCount"], 3);
        assert_eq!(holdings["keysTruncated"], false);
        let keys = holdings["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 3);
        let publish_size = keys
            .iter()
            .find(|k| k["key"] == "workflows/publish-location")
            .expect("publish-location key listed")["size"]
            .as_u64()
            .unwrap();
        assert_eq!(
            holdings["totalBytes"].as_u64().unwrap(),
            1_064 + publish_size
        );
        for k in keys {
            let obj = k.as_object().unwrap();
            assert_eq!(
                obj.keys().collect::<Vec<_>>(),
                vec!["key", "size"],
                "a holdings key row carries the name and size and nothing else"
            );
        }
        assert!(keys
            .iter()
            .any(|k| k["key"] == "notes.md" && k["size"] == 64));
        assert!(keys
            .iter()
            .any(|k| k["key"] == "research/long.md" && k["size"] == 1_000));
        assert!(!keys.iter().any(|k| k["key"] == "scratch.md"));

        // Content safety: the hashes logged for the keys never reach the file.
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("deadbeef"), "no key hash in the file");
    }

    /// The `/workflows` entry is labelled with the session's intent, which
    /// koto records as `intent_updated` events (the header field stays
    /// empty); the latest event wins.
    #[test]
    fn label_uses_the_intent_koto_records_as_events() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();
        for text in ["first intent", "second intent"] {
            backend
                .append_event(
                    "solo",
                    &EventPayload::IntentUpdated {
                        intent: text.to_string(),
                    },
                    "2026-01-01T00:01:00Z",
                )
                .expect("append intent");
        }
        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["name"], "second intent");
        // The /workflows screen titles the entry from workflowName.
        assert_eq!(v["workflowName"], "second intent");
        assert!(v["summary"]
            .as_str()
            .unwrap()
            .starts_with("koto \u{b7} solo"));
    }

    /// Two sessions whose headers hold one id: the entry stays with the one
    /// it names. A session that was renamed, with or without a new session
    /// under its old name, keeps its entry.
    #[test]
    fn an_entry_stays_with_the_session_it_names() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        let publish = |name: &str| {
            discover::publish_location(&backend, &backend, name, wf.path().to_str().unwrap())
                .unwrap();
        };
        let entry = || std::fs::read(wf.path().join(workflow_filename("solo-uuid"))).unwrap();
        let named = || read_file(wf.path(), "solo-uuid").unwrap()["koto"]["workflow"].clone();
        init_session(&backend, "solo");
        write_template(&backend, "solo", MULTI_PHASE_TEMPLATE);
        publish("solo");
        assert_eq!(named(), "solo");
        let before = entry();

        let mut header = make_header("copied");
        header.session_id = "solo-uuid".to_string();
        backend.init_state_file("copied", header, vec![]).unwrap();
        publish("copied");
        transition(&backend, "copied", "implement");
        assert_eq!(entry(), before, "the other session's entry is unchanged");
        backend.cleanup("copied").unwrap();

        backend.relocate("solo", "moved").unwrap();
        init_session(&backend, "solo");
        backend
            .rewrite_header("solo", &|mut h| {
                h.session_id = "a-new-uuid".to_string();
                h
            })
            .unwrap();
        transition(&backend, "moved", "implement");
        assert_eq!(named(), "moved");
        backend.cleanup("solo").unwrap();
        backend.relocate("moved", "again").unwrap();
        transition(&backend, "again", "verify");
        assert_eq!(named(), "again");
    }

    /// An entry whose session can't be checked is left as it is.
    #[test]
    fn an_entry_whose_session_cant_be_checked_is_left() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();
        let broken = backend.session_dir("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(crate::session::state_file_name("broken")), "no").unwrap();
        let path = wf.path().join(workflow_filename("solo-uuid"));
        for (i, text) in [
            r#"{"koto":{"workflow":"broken"}}"#,
            r#"{"koto":{"workflow":"../solo"}}"#,
            r#"{"koto":{}}"#,
            "not an entry",
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(&path, text).unwrap();
            transition(&backend, "solo", ["implement", "verify"][i % 2]);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    fn read_file(dir: &Path, uuid: &str) -> Option<serde_json::Value> {
        let path = dir.join(workflow_filename(uuid));
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// RAII guard that overrides `$HOME` for the duration of a test and restores
    /// it on drop, so the config load and env self-discovery resolve against a
    /// controlled directory. Env mutation is process-global, but nextest runs
    /// each test in its own process, so the override can't race another test.
    /// Locally, `scripts/run-tests.sh` falls back to a serial `cargo test`
    /// when nextest isn't installed, which keeps that true.
    struct HomeGuard {
        prev: Option<std::ffi::OsString>,
    }

    impl HomeGuard {
        fn set(path: &Path) -> Self {
            let prev = std::env::var_os("HOME");
            std::env::set_var("HOME", path);
            HomeGuard { prev }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    #[test]
    fn ac1_file_appears_with_current_state() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "building");

        let v = read_file(wf.path(), "solo-uuid").expect("file written");
        assert_eq!(v["id"], "koto-solo-uuid");
        assert_eq!(v["koto"]["currentState"], "building");
        assert_eq!(v["status"], "running");
    }

    #[test]
    fn ac2_file_updates_on_advance() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "building");
        assert_eq!(
            read_file(wf.path(), "solo-uuid").unwrap()["koto"]["currentState"],
            "building"
        );

        transition(&backend, "solo", "review");
        assert_eq!(
            read_file(wf.path(), "solo-uuid").unwrap()["koto"]["currentState"],
            "review"
        );
    }

    /// A session quiet past the stale window reads `killed` after another
    /// session's commit into the same directory, and `running` again, with
    /// no trace of the reconcile, on its own next commit.
    #[test]
    fn a_reconciled_entry_reads_running_again_on_its_sessions_next_commit() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        let dir = wf.path().to_str().unwrap();
        init_session(&backend, "quiet");
        discover::publish_location(&backend, &backend, "quiet", dir).unwrap();
        transition(&backend, "quiet", "building");
        init_session(&backend, "busy");
        discover::publish_location(&backend, &backend, "busy", dir).unwrap();

        let quiet_path = wf.path().join(workflow_filename("quiet-uuid"));
        let three_hours_ago = SystemTime::now() - std::time::Duration::from_secs(3 * 60 * 60);
        filetime::set_file_mtime(
            &quiet_path,
            filetime::FileTime::from_system_time(three_hours_ago),
        )
        .unwrap();

        transition(&backend, "busy", "building");
        let v = read_file(wf.path(), "quiet-uuid").unwrap();
        assert_eq!(v["status"], "killed");
        assert!(v["koto"]["staleSince"].is_u64());
        assert!(v["summary"].as_str().unwrap().contains("no activity since"));

        transition(&backend, "quiet", "review");
        let v = read_file(wf.path(), "quiet-uuid").unwrap();
        assert_eq!(v["status"], "running");
        assert_eq!(v["koto"]["currentState"], "review");
        assert!(v["koto"].get("staleSince").is_none());
        assert!(!v["summary"].as_str().unwrap().contains("no activity since"));
        assert_eq!(v["koto"]["contractVersion"], 6);
    }

    #[test]
    fn ac4_no_write_when_headless_and_unpublished() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        // Rendering is on by default, but point HOME at an empty directory so
        // env self-discovery finds no session transcript. With no published
        // location and no KOTO_WORKFLOWS_DIR either, the fully-headless case
        // writes nothing -- koto's default path is untouched.
        let _home = HomeGuard::set(home.path());
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        transition(&backend, "solo", "building");

        assert!(read_file(wf.path(), "solo-uuid").is_none());
        let entries: Vec<_> = std::fs::read_dir(wf.path()).unwrap().collect();
        assert!(entries.is_empty(), "no koto-*.json written");
    }

    #[test]
    fn native_gate_default_on_and_respects_explicit_optout() {
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        // No config file: the gate resolves to the default (on).
        assert!(workflows_native_enabled(), "default is on");

        // An explicit opt-out in user config turns the gate off.
        let koto_dir = home.path().join(".koto");
        std::fs::create_dir_all(&koto_dir).unwrap();
        std::fs::write(
            koto_dir.join("config.toml"),
            "[workflows]\nnative = false\n",
        )
        .unwrap();
        assert!(
            !workflows_native_enabled(),
            "explicit opt-out disables the gate"
        );
    }

    #[test]
    fn start_time_is_stable_across_rewrites() {
        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        transition(&backend, "solo", "building");
        let first = read_file(wf.path(), "solo-uuid").unwrap()["startTime"]
            .as_u64()
            .unwrap();
        transition(&backend, "solo", "review");
        let second = read_file(wf.path(), "solo-uuid").unwrap()["startTime"]
            .as_u64()
            .unwrap();
        assert_eq!(first, second, "startTime is preserved across rewrites");
    }

    #[test]
    fn creates_absent_target_directory() {
        let base = TempDir::new().unwrap();
        let wf_parent = TempDir::new().unwrap();
        let nested = wf_parent.path().join("does/not/exist/workflows");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", nested.to_str().unwrap()).unwrap();

        transition(&backend, "solo", "building");

        assert!(nested.join(workflow_filename("solo-uuid")).exists());
    }

    #[test]
    fn find_session_project_dir_matches_transcript_owner() {
        let projects = TempDir::new().unwrap();
        let sid = "abc-123";
        // Two encoded project dirs exist for the session id (e.g. cwd changed),
        // but only one holds the `<sid>.jsonl` transcript.
        let owner = projects.path().join("-home-user-proj");
        let other = projects.path().join("-home-user-proj-sub");
        std::fs::create_dir_all(&owner).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(owner.join(format!("{sid}.jsonl")), b"{}").unwrap();
        // The `other` dir has a same-named directory but no transcript file.
        std::fs::create_dir_all(other.join(sid)).unwrap();

        let got = find_session_project_dir(projects.path(), sid);
        assert_eq!(got, Some(owner));
    }

    #[test]
    fn find_session_project_dir_none_without_transcript() {
        let projects = TempDir::new().unwrap();
        std::fs::create_dir_all(projects.path().join("-home-user-proj")).unwrap();
        assert_eq!(
            find_session_project_dir(projects.path(), "missing-sid"),
            None
        );
    }

    #[test]
    fn find_session_project_dir_none_when_projects_absent() {
        let tmp = TempDir::new().unwrap();
        let absent = tmp.path().join("no-such-projects");
        assert_eq!(find_session_project_dir(&absent, "any"), None);
    }

    fn materialize_runs() -> u32 {
        MATERIALIZE_RUNS.with(|n| n.get())
    }

    /// Publishing appends a `context_added` through the commit funnel. When
    /// that happens inside a materialization, the nested append must not
    /// materialize again; outside one, the append materializes as any commit
    /// does.
    #[test]
    fn a_publish_inside_a_materialization_does_not_materialize_again() {
        use crate::session::context::ContextStore;

        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        let before = materialize_runs();
        {
            let _outer = MaterializeGuard::enter().expect("not yet materializing");
            discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
                .unwrap();
        }
        assert_eq!(materialize_runs(), before, "the nested append materialized");
        assert!(read_file(wf.path(), "solo-uuid").is_none());

        // The publish was still recorded: in the store with writer koto, and
        // in the log.
        let meta = backend
            .meta("solo", discover::PUBLISH_LOCATION_KEY)
            .expect("published");
        assert_eq!(meta.writer.as_deref(), Some("koto"));
        let (_, events) = backend.read_events("solo").unwrap();
        let added: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::ContextAdded { key, writer, .. }
                    if key == discover::PUBLISH_LOCATION_KEY =>
                {
                    Some(writer.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(added, vec![Some("koto".to_string())]);

        // Outside a materialization, the next commit materializes once.
        transition(&backend, "solo", "building");
        assert_eq!(materialize_runs(), before + 1);
        assert!(read_file(wf.path(), "solo-uuid").is_some());
        assert!(
            MaterializeGuard::enter().is_some(),
            "the guard was released"
        );
    }

    /// The host handoff publishes from inside a materialization: the publish
    /// is logged once, the nested append doesn't materialize again, and the
    /// outer materialization writes the file.
    #[test]
    fn a_host_handoff_publishes_once_from_inside_a_materialization() {
        use crate::session::context::ContextStore;

        let base = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        set_host_env_for_test(WORKFLOWS_DIR_ENV, wf.path().to_str());

        let before = materialize_runs();
        transition(&backend, "solo", "building");
        set_host_env_for_test(WORKFLOWS_DIR_ENV, None);

        assert_eq!(materialize_runs(), before + 1, "one materialization");
        assert!(read_file(wf.path(), "solo-uuid").is_some());
        assert_eq!(
            backend
                .meta("solo", discover::PUBLISH_LOCATION_KEY)
                .and_then(|m| m.writer),
            Some("koto".to_string())
        );
        let (_, events) = backend.read_events("solo").unwrap();
        let published = events
            .iter()
            .filter(|e| {
                matches!(&e.payload, EventPayload::ContextAdded { key, .. }
                    if key == discover::PUBLISH_LOCATION_KEY)
            })
            .count();
        assert_eq!(published, 1);
    }

    /// A session self-discovers its view's folder from the driving Claude Code
    /// session. When a different Claude Code session takes over driving it,
    /// the next commit writes the view into the new driver's folder, and the
    /// stored location follows. The old driver's file is left alone.
    #[test]
    fn a_new_driving_session_moves_the_view_to_its_own_folder() {
        use crate::session::context::ContextStore;

        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let proj = home.path().join(".claude").join("projects").join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("sess-one.jsonl"), b"").unwrap();
        std::fs::write(proj.join("sess-two.jsonl"), b"").unwrap();
        let one_dir = proj.join("sess-one").join("workflows");
        let two_dir = proj.join("sess-two").join("workflows");

        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        // Driven by sess-one: the view lands in sess-one's folder.
        set_host_env_for_test(CLAUDE_SESSION_ID_ENV, Some("sess-one"));
        transition(&backend, "solo", "building");
        let one_before = read_file(&one_dir, "solo-uuid");
        assert!(
            one_before.is_some(),
            "the view renders under sess-one while it drives"
        );

        // sess-two takes over driving and commits.
        set_host_env_for_test(CLAUDE_SESSION_ID_ENV, Some("sess-two"));
        transition(&backend, "solo", "review");
        set_host_env_for_test(CLAUDE_SESSION_ID_ENV, None);

        let stored = backend
            .get("solo", discover::PUBLISH_LOCATION_KEY)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        assert!(
            read_file(&two_dir, "solo-uuid").is_some(),
            "Expected: the file appears under sess-two. Actual: it keeps going to sess-one \
             (stored {}: {:?})",
            discover::PUBLISH_LOCATION_KEY,
            stored
        );
        assert_eq!(
            stored.as_deref().map(str::trim),
            two_dir.to_str(),
            "the stored location names sess-two's folder"
        );
        assert_eq!(
            read_file(&one_dir, "solo-uuid"),
            one_before,
            "sess-two's commit does not update sess-one's file"
        );
    }

    // ----- Following the driving Claude Code session (koto#361) -----

    /// A temporary `HOME` holding Claude Code transcripts: `<project>/<sid>.jsonl`
    /// for each `(project, sid)` pair. Returns the projects root.
    fn claude_home(home: &Path, transcripts: &[(&str, &str)]) -> PathBuf {
        let projects = home.join(".claude").join("projects");
        for (project, sid) in transcripts {
            let dir = projects.join(project);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{sid}.jsonl")), b"").unwrap();
        }
        projects
    }

    /// The `/workflows` folder self-discovery gives `sid` in `project`.
    fn session_folder(projects: &Path, project: &str, sid: &str) -> PathBuf {
        projects.join(project).join(sid).join("workflows")
    }

    fn init_child(backend: &LocalBackend, workflow: &str, parent: &str) {
        let mut header = make_header(workflow);
        header.parent_workflow = Some(parent.to_string());
        let init = Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: OWN_TEMPLATE.to_string(),
                variables: Default::default(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        };
        backend
            .init_state_file(workflow, header, vec![init])
            .expect("init child session");
    }

    /// `id`'s own stored location, trimmed.
    fn stored_location(backend: &LocalBackend, id: &str) -> Option<String> {
        use crate::session::context::ContextStore;
        backend
            .get(id, discover::PUBLISH_LOCATION_KEY)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
    }

    /// How many `context_added` events for the location `id`'s log holds.
    fn location_publishes(backend: &LocalBackend, id: &str) -> usize {
        let (_, events) = backend.read_events(id).unwrap();
        events
            .iter()
            .filter(|e| {
                matches!(&e.payload, EventPayload::ContextAdded { key, .. }
                    if key == discover::PUBLISH_LOCATION_KEY)
            })
            .count()
    }

    fn state_in(dir: &Path, uuid: &str) -> Option<String> {
        read_file(dir, uuid).and_then(|v| v["koto"]["currentState"].as_str().map(str::to_string))
    }

    fn driver(sid: Option<&str>) {
        set_host_env_for_test(CLAUDE_SESSION_ID_ENV, sid);
    }

    #[test]
    fn the_same_driver_publishes_once_and_keeps_one_folder() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        for state in ["building", "testing", "review"] {
            transition(&backend, "solo", state);
        }
        driver(None);

        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("review"));
        assert_eq!(location_publishes(&backend, "solo"), 1);
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());
        let sessions: Vec<_> = std::fs::read_dir(projects.join("proj"))
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_dir())
            .collect();
        assert_eq!(sessions.len(), 1, "one session folder: {sessions:?}");
    }

    #[test]
    fn no_driver_keeps_the_stored_folder() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        transition(&backend, "solo", "building");
        driver(None);
        transition(&backend, "solo", "review");

        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("review"));
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());
        assert_eq!(location_publishes(&backend, "solo"), 1);
    }

    #[test]
    fn a_new_driver_without_a_transcript_keeps_the_stored_folder() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        transition(&backend, "solo", "building");
        driver(Some("sess-stale"));
        transition(&backend, "solo", "review");
        driver(None);

        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("review"));
        assert!(!session_folder(&projects, "proj", "sess-stale").exists());
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());
        assert_eq!(location_publishes(&backend, "solo"), 1);
    }

    #[test]
    fn opting_out_of_native_rendering_keeps_the_stored_folder() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one"), ("proj", "sess-two")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let two = session_folder(&projects, "proj", "sess-two");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        transition(&backend, "solo", "building");
        let koto_dir = home.path().join(".koto");
        std::fs::create_dir_all(&koto_dir).unwrap();
        std::fs::write(
            koto_dir.join("config.toml"),
            "[workflows]\nnative = false\n",
        )
        .unwrap();
        driver(Some("sess-two"));
        transition(&backend, "solo", "review");
        driver(None);

        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("review"));
        assert!(read_file(&two, "solo-uuid").is_none());
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());
    }

    #[test]
    fn the_host_handoff_wins_and_leaves_the_stored_key_alone() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one"), ("proj", "sess-two")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let two = session_folder(&projects, "proj", "sess-two");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        transition(&backend, "solo", "building");
        driver(Some("sess-two"));
        set_host_env_for_test(WORKFLOWS_DIR_ENV, wf.path().to_str());
        transition(&backend, "solo", "review");
        set_host_env_for_test(WORKFLOWS_DIR_ENV, None);
        driver(None);

        assert_eq!(state_in(wf.path(), "solo-uuid").as_deref(), Some("review"));
        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("building"));
        assert!(read_file(&two, "solo-uuid").is_none());
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());
        assert_eq!(location_publishes(&backend, "solo"), 1);
    }

    #[test]
    fn a_custom_folder_never_moves_with_the_driver() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let wf = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-two")]);
        let two = session_folder(&projects, "proj", "sess-two");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");
        discover::publish_location(&backend, &backend, "solo", wf.path().to_str().unwrap())
            .unwrap();

        driver(Some("sess-two"));
        transition(&backend, "solo", "building");
        driver(None);

        assert_eq!(
            state_in(wf.path(), "solo-uuid").as_deref(),
            Some("building")
        );
        assert!(read_file(&two, "solo-uuid").is_none());
        assert_eq!(
            stored_location(&backend, "solo").as_deref(),
            wf.path().to_str()
        );
    }

    #[test]
    fn an_explicit_publish_stays_until_something_else_rewrites_the_location() {
        use crate::session::context::ContextStore;

        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(
            home.path(),
            &[
                ("proj", "sess-one"),
                ("proj", "sess-two"),
                ("proj", "sess-three"),
            ],
        );
        let one = session_folder(&projects, "proj", "sess-one");
        let two = session_folder(&projects, "proj", "sess-two");
        let three = session_folder(&projects, "proj", "sess-three");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        // `koto workflows publish` of sess-one's folder, then sess-two drives.
        driver(Some("sess-two"));
        discover::publish_explicit_location(&backend, &backend, "solo", one.to_str().unwrap())
            .unwrap();
        transition(&backend, "solo", "building");
        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("building"));
        assert!(read_file(&two, "solo-uuid").is_none());
        assert_eq!(stored_location(&backend, "solo").as_deref(), one.to_str());

        // The location is removed and self-discovered again under sess-two;
        // the marker still names sess-one's folder, so it no longer counts.
        backend
            .remove("solo", discover::PUBLISH_LOCATION_KEY)
            .unwrap();
        transition(&backend, "solo", "testing");
        assert_eq!(stored_location(&backend, "solo").as_deref(), two.to_str());
        assert_eq!(state_in(&two, "solo-uuid").as_deref(), Some("testing"));

        // So the next driver change moves it.
        driver(Some("sess-three"));
        transition(&backend, "solo", "review");
        driver(None);
        assert_eq!(state_in(&three, "solo-uuid").as_deref(), Some("review"));
        assert_eq!(stored_location(&backend, "solo").as_deref(), three.to_str());
    }

    #[test]
    fn only_the_owner_moves_its_key_and_a_child_renders_without_one() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(home.path(), &[("proj", "sess-one"), ("proj", "sess-two")]);
        let one = session_folder(&projects, "proj", "sess-one");
        let two = session_folder(&projects, "proj", "sess-two");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "root");
        init_child(&backend, "kid", "root");

        // Under sess-one the parent publishes and the child inherits.
        driver(Some("sess-one"));
        transition(&backend, "root", "plan");
        transition(&backend, "kid", "work");
        assert_eq!(state_in(&one, "kid-uuid").as_deref(), Some("work"));
        assert_eq!(stored_location(&backend, "kid"), None);

        // sess-two drives the child: it renders into sess-two's folder, gets
        // no key of its own, and nothing lands in the parent's log.
        driver(Some("sess-two"));
        let (_, root_events) = backend.read_events("root").unwrap();
        transition(&backend, "kid", "check");
        assert_eq!(state_in(&two, "kid-uuid").as_deref(), Some("check"));
        assert_eq!(state_in(&one, "kid-uuid").as_deref(), Some("work"));
        assert_eq!(stored_location(&backend, "kid"), None);
        assert_eq!(location_publishes(&backend, "kid"), 0);
        assert_eq!(stored_location(&backend, "root").as_deref(), one.to_str());
        assert_eq!(
            backend.read_events("root").unwrap().1.len(),
            root_events.len(),
            "the child's commit appended to the parent's log"
        );

        // The parent's own commit under sess-two moves the parent's key.
        transition(&backend, "root", "wait");
        assert_eq!(stored_location(&backend, "root").as_deref(), two.to_str());
        assert_eq!(location_publishes(&backend, "root"), 2);
        assert_eq!(state_in(&two, "root-uuid").as_deref(), Some("wait"));

        // The child now finds a location that already names sess-two.
        transition(&backend, "kid", "done");
        driver(None);
        assert_eq!(state_in(&two, "kid-uuid").as_deref(), Some("done"));
        assert_eq!(stored_location(&backend, "kid"), None);
    }

    #[test]
    fn a_driver_in_another_project_moves_the_location_across_project_folders() {
        let base = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let _home = HomeGuard::set(home.path());
        let projects = claude_home(
            home.path(),
            &[("proj-a", "sess-one"), ("proj-b", "sess-two")],
        );
        let one = session_folder(&projects, "proj-a", "sess-one");
        let two = session_folder(&projects, "proj-b", "sess-two");
        let backend = LocalBackend::with_base_dir(base.path().to_path_buf());
        init_session(&backend, "solo");

        driver(Some("sess-one"));
        transition(&backend, "solo", "building");
        driver(Some("sess-two"));
        transition(&backend, "solo", "testing");
        transition(&backend, "solo", "review");
        driver(None);

        assert_eq!(state_in(&two, "solo-uuid").as_deref(), Some("review"));
        assert_eq!(stored_location(&backend, "solo").as_deref(), two.to_str());
        assert_eq!(location_publishes(&backend, "solo"), 2);
        // The old folder's file stays, with the state it had when it was
        // last written.
        assert_eq!(state_in(&one, "solo-uuid").as_deref(), Some("building"));
    }

    #[test]
    fn claude_session_of_reads_only_self_discovered_paths() {
        let projects = Path::new("/home/u/.claude/projects");
        let of = |p: &str| claude_session_of(Path::new(p), projects).map(|s| s.to_owned());
        assert_eq!(
            of("/home/u/.claude/projects/proj/sess-one/workflows"),
            Some("sess-one".into())
        );
        assert_eq!(
            of("/home/u/.claude/projects/proj/sess-one/workflows/"),
            Some("sess-one".into())
        );
        for other in [
            "/srv/wf",
            "/home/u/.claude/projects/proj/sess-one/other",
            "/home/u/.claude/projects/sess-one/workflows",
            "/home/u/.claude/projects/a/b/sess-one/workflows",
            "/home/v/.claude/projects/proj/sess-one/workflows",
            "workflows",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }
}
