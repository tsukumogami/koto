use anyhow::Result;

use crate::cli::ChildrenPolicy;
use crate::engine::types::{ValidatedCoordId, ValidatedSessionId};
use crate::session::cloud::{ChildResolution, CloudBackend};
use crate::session::recover;
use crate::session::Backend;
use crate::session::SessionBackend;

/// Maximum byte length accepted for the `--inputs` JSON payload.
///
/// Caps the parser memory footprint at parse time (Security
/// Considerations defense-in-depth #1, design lines 2007-2010). A
/// 1 MiB ceiling is far more than any legitimate dispatch input and
/// still keeps the worst-case allocation bounded.
pub(super) const INPUTS_MAX_BYTES: usize = 1024 * 1024;

/// Maximum JSON nesting depth accepted for the `--inputs` payload.
///
/// Pairs with [`INPUTS_MAX_BYTES`] to defend against parser-memory
/// bombs that stay under the size cap by recursing through deeply
/// nested arrays / objects.
pub(super) const INPUTS_MAX_DEPTH: usize = 128;

/// Walk a parsed [`serde_json::Value`] and return the maximum
/// nesting depth (an empty leaf has depth 1).
///
/// Used after the size-bounded parse to enforce
/// [`INPUTS_MAX_DEPTH`]. Implemented iteratively (no recursion) so a
/// deeply nested input cannot blow our own stack while we're
/// measuring its depth.
fn json_max_depth(value: &serde_json::Value) -> usize {
    let mut max_depth = 1usize;
    let mut stack: Vec<(&serde_json::Value, usize)> = vec![(value, 1)];
    while let Some((v, d)) = stack.pop() {
        if d > max_depth {
            max_depth = d;
        }
        match v {
            serde_json::Value::Array(items) => {
                for item in items {
                    stack.push((item, d + 1));
                }
            }
            serde_json::Value::Object(map) => {
                for (_, item) in map {
                    stack.push((item, d + 1));
                }
            }
            _ => {}
        }
    }
    max_depth
}

/// Parse the `--inputs` flag value into a [`serde_json::Value`],
/// enforcing the two DoS guards from Security Considerations
/// defense-in-depth #1:
///
/// 1. **Size cap.** Reject before invoking the parser if the raw
///    string exceeds [`INPUTS_MAX_BYTES`]. The check is on the
///    UTF-8 byte length, not the character count, so multi-byte
///    payloads cannot evade it.
/// 2. **Depth cap.** Parse first (the byte cap already bounds the
///    parser's work), then walk the resulting value tree
///    iteratively to enforce [`INPUTS_MAX_DEPTH`].
fn parse_inputs(raw: &str) -> anyhow::Result<serde_json::Value> {
    if raw.len() > INPUTS_MAX_BYTES {
        anyhow::bail!(
            "--inputs payload too large: {} bytes (max {} = 1 MiB)",
            raw.len(),
            INPUTS_MAX_BYTES,
        );
    }
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| anyhow::anyhow!("--inputs is not valid JSON: {}", e))?;
    let depth = json_max_depth(&value);
    if depth > INPUTS_MAX_DEPTH {
        anyhow::bail!(
            "--inputs JSON nests {} levels deep (max {})",
            depth,
            INPUTS_MAX_DEPTH,
        );
    }
    Ok(value)
}

/// Implements `koto session start --parent <p>` (Issue 4).
///
/// Two paths:
///
/// 1. **Plain start** — when `needs_agent` is `false` and none of
///    `role` / `template` / `inputs` / `coordinator_of_record` are
///    set, write a child header with `needs_agent = None`. The
///    session can later be dispatched via a separate authoring
///    flow.
/// 2. **Dispatch-request start** — when `needs_agent` is `true`,
///    require the full `role` / `template` / `inputs` companion
///    set, parse and validate `inputs` (1 MiB max, 128-level
///    nesting max — Security Considerations defense-in-depth #1),
///    and populate the new request-store header fields:
///    `needs_agent = Some(true)`, `role`, `inputs`,
///    `coordinator_of_record`, `requested_by`, `dispatch_epoch = 0`,
///    `template_name` (reusing the existing field per Decision 1
///    line 222 rather than introducing a separate `template`).
///
/// Companion-flag contract: when `needs_agent` is unset and any of
/// `role` / `template` / `inputs` / `coordinator_of_record` is
/// present, reject naming `--needs-agent` as the missing flag.
///
/// All caller-supplied ids — `parent`, `coordinator_of_record`,
/// and the auto-derived `requested_by` — flow through
/// [`ValidatedSessionId`] / [`ValidatedCoordId`] from Issue 3
/// before any path operation, closing the shell-injection and
/// path-traversal surface (Security Considerations N1 / N5).
#[allow(clippy::too_many_arguments)]
pub fn handle_start(
    backend: &dyn SessionBackend,
    name: &str,
    parent: &str,
    needs_agent: bool,
    role: Option<&str>,
    template: Option<&str>,
    inputs: Option<&str>,
    coordinator_of_record: Option<&str>,
) -> Result<()> {
    use crate::engine::types::{now_iso8601, Event, EventPayload, StateFileHeader};

    // -- Companion-flag contract (Decision 1) --
    //
    // Validate the request-store flag set BEFORE we touch the
    // filesystem so parse-time rejection is observable from CLI
    // exit codes without any side effects.
    if needs_agent {
        let mut missing: Vec<&'static str> = Vec::new();
        if role.is_none() {
            missing.push("--role");
        }
        if template.is_none() {
            missing.push("--template");
        }
        if inputs.is_none() {
            missing.push("--inputs");
        }
        if !missing.is_empty() {
            anyhow::bail!(
                "--needs-agent requires {} (missing: {})",
                "--role, --template, --inputs",
                missing.join(", "),
            );
        }
    } else {
        let mut orphans: Vec<&'static str> = Vec::new();
        if role.is_some() {
            orphans.push("--role");
        }
        if template.is_some() {
            orphans.push("--template");
        }
        if inputs.is_some() {
            orphans.push("--inputs");
        }
        if coordinator_of_record.is_some() {
            orphans.push("--coordinator-of-record");
        }
        if !orphans.is_empty() {
            anyhow::bail!("{} requires --needs-agent", orphans.join(", "),);
        }
    }

    // -- Newtype validation of caller-supplied ids --
    //
    // `parent` is operator-controlled and immediately feeds into a
    // path lookup; route it through `ValidatedSessionId::new` first
    // so injection attempts (e.g., `--parent ../etc/passwd`) reject
    // with the newtype's typed error before any filesystem call.
    let validated_parent = ValidatedSessionId::new(parent)?;

    // -- Validate the new session name with the existing rule --
    //
    // The new session name uses the workspace's existing workflow-
    // name validator (it's the same shape as `koto init` requires).
    if let Err(msg) = crate::discover::validate_workflow_name(name) {
        anyhow::bail!(msg);
    }

    if !backend.exists(validated_parent.as_str()) {
        anyhow::bail!("parent workflow '{}' not found", validated_parent);
    }

    // A check that couldn't finish is refused (`session_lookup_failed`), never
    // read as "absent": the name may be in use in the bucket (koto#667).
    if backend.exists_checked(name)? {
        anyhow::bail!(
            "session '{}' already exists; run `koto session cleanup {}` first",
            name,
            name,
        );
    }

    // Read the parent's header so we can default `requested_by` and
    // `coordinator_of_record` from it. The CLI surface treats the
    // *parent* as the spawning context: the parent's session id is
    // the subagent that's requesting the dispatch, and the parent's
    // coordinator (or its session id if pre-request-store) is the default
    // coordinator-of-record.
    let parent_header = backend
        .read_header(validated_parent.as_str())
        .map_err(|e| anyhow::anyhow!("failed to read parent header: {}", e))?;

    let coord_id_str = match coordinator_of_record {
        Some(c) => c.to_string(),
        None => parent_header
            .coordinator_of_record
            .clone()
            .unwrap_or_else(|| parent_header.session_id.clone()),
    };
    // If the parent itself was pre-request-store and carries an empty
    // session_id, fall back to the validated parent name so the
    // newtype constructor still has a non-empty input to validate
    // (and the resulting header records a meaningful identifier).
    let coord_id_str = if coord_id_str.is_empty() {
        validated_parent.as_str().to_string()
    } else {
        coord_id_str
    };
    let validated_coord = ValidatedCoordId::new(&coord_id_str)?;

    // `requested_by` is the spawning subagent's session id (the
    // parent's koto session id). Pre-request-store parents have an empty
    // session_id; fall back to the parent name so the field carries
    // a stable identifier even on legacy state files.
    let requested_by_str = if parent_header.session_id.is_empty() {
        validated_parent.as_str().to_string()
    } else {
        parent_header.session_id.clone()
    };
    let validated_requested_by = ValidatedSessionId::new(&requested_by_str)?;

    // -- Parse and depth-check `--inputs` if present --
    let parsed_inputs = match inputs {
        Some(raw) => Some(parse_inputs(raw)?),
        None => None,
    };

    // -- Recursion-cap enforcement (Issue 17, PRD R29) --
    //
    // The three hard-coded dimensions (depth, fanout, total-unassigned)
    // fire ONLY for --needs-agent spawns; plain `koto session start`
    // doesn't participate in the request-store protocol and isn't
    // subject to the caps. Validation runs BEFORE any disk write so a
    // cap rejection leaves no on-disk side effects.
    if needs_agent {
        // The total-unassigned counter consults the terminal index at
        // `<koto_root>/_terminal_index.jsonl`. `koto_root` is the
        // workspace root the SessionBackend uses; for the LocalBackend
        // that's `<base_dir>/..` (the `.koto` directory containing the
        // `sessions/` subdir). Use the koto root (`~/.koto` unless
        // `KOTO_HOME` moves it) when it resolves; on substrates that
        // don't have one we leave `koto_root` as the literal `.koto`
        // path which simply means the terminal-index filter sees an
        // empty index (safe over-count, never an under-count).
        let koto_root =
            crate::koto_home::koto_home().unwrap_or_else(|| std::path::PathBuf::from(".koto"));
        let outcome = crate::engine::caps::validate_recursion_caps(
            backend,
            validated_parent.as_str(),
            &koto_root,
        )
        .map_err(|e| anyhow::anyhow!("recursion-cap validation failed: {}", e))?;
        // Emit warn-level logs for any soft-cap hits. Each dimension
        // is reported independently so operators reading the log see
        // which threshold was crossed.
        for warn in outcome.warnings() {
            if let crate::engine::caps::CapEvaluation::Warn {
                dimension,
                threshold,
                observed,
            } = warn
            {
                eprintln!(
                    "warning: recursion-cap soft threshold reached ({dimension}): observed {observed}, warn at {threshold}"
                );
            }
        }
        // Hard-reject short-circuit. The orchestrator already evaluated
        // all three dimensions; pull the first rejecting one and
        // surface it as a typed EngineError mapped to exit code 64
        // (EX_USAGE).
        if let Some(crate::engine::caps::CapEvaluation::Reject {
            dimension,
            threshold,
            observed,
        }) = outcome.first_reject()
        {
            return Err(anyhow::anyhow!(
                "recursion cap exceeded ({dimension}): observed {observed}, hard reject at {threshold}"
            ));
        }
    }

    // A child session takes its parent's recorded environment
    // (DESIGN-koto-fixed-environment.md, R8), or records this process's
    // when the parent has none yet. The recording report is dropped on
    // purpose: `koto session start` prints the session's identity, not an
    // init response, and a parent with no record adopts one on its own
    // next tick.
    let (command_environment, _) = crate::cli::init_child::resolve_command_environment(
        backend,
        Some(validated_parent.as_str()),
        false,
    )
    .map_err(|msg| anyhow::anyhow!(msg))?;

    // The session's run identity, fixed now from the parent's header (see
    // `crate::telemetry`).
    let (root_session_id, parent_session_id) =
        crate::session::lineage::child_lineage(backend, validated_parent.as_str());

    // -- Compose the header --
    let ts = now_iso8601();
    let template_name = template.map(|s| s.to_string());

    let header = StateFileHeader {
        command_environment: Some(command_environment),
        schema_version: 1,
        workflow: name.to_string(),
        template_hash: String::new(),
        created_at: ts.clone(),
        parent_workflow: Some(validated_parent.as_str().to_string()),
        template_source_dir: None,
        template_source_file: None,
        origin: None,
        execution_dir: None,
        // Set from the child's registration, just before it is created.
        session_id: String::new(),
        intent: None,
        template_name,
        needs_agent: if needs_agent { Some(true) } else { None },
        role: role.map(|s| s.to_string()),
        inputs: parsed_inputs,
        coordinator_of_record: Some(validated_coord.as_str().to_string()),
        requested_by: Some(validated_requested_by.as_str().to_string()),
        assignment_claim: None,
        dispatch_epoch: 0,
        priority: None,
        deadline: None,
        retry_count: None,
        agent_config: None,
        kind: None,
        holds_recorded: None,
        absorbed: Vec::new(),
        root: None,
        root_session_id,
        parent_session_id,
        respawn_generation: None,
    };

    // For a plain `koto session start` (no `--needs-agent`), the
    // header's coordinator_of_record / requested_by are still
    // populated for traceability but only the dispatch-request
    // branch should expose them. Clear them for the plain path so
    // pre-request-store readers don't observe unexpected fields on a header
    // that isn't requesting dispatch.
    let header = if needs_agent {
        header
    } else {
        StateFileHeader {
            coordinator_of_record: None,
            requested_by: None,
            ..header
        }
    };

    // -- Write a minimal initial event log so the file is well-formed --
    //
    // The first event is a `WorkflowInitialized` marker. We don't
    // have a compiled template at this stage (no `--template` for
    // the plain branch, and the dispatch branch records only the
    // template *name*); the empty `template_path` makes that
    // explicit. Downstream consumers that need a compiled template
    // path can attach one later via the existing init flow.
    let init_payload = EventPayload::WorkflowInitialized {
        template_path: String::new(),
        variables: Default::default(),
        spawn_entry: None,
        machine: Some(crate::session::version::machine_name()),
    };
    let initial_events = vec![Event {
        seq: 1,
        timestamp: ts.clone(),
        event_type: init_payload.type_name().to_string(),
        payload: init_payload,
        idempotency_hash: None,
    }];

    // The child registers in its parent's log, under the parent's lock,
    // before it exists, and is not created when that write fails
    // (DESIGN-parent-child-list.md). The registration's id is the header's.
    let session_id =
        crate::cli::child_list::register_unbatched(backend, validated_parent.as_str(), name)
            .map_err(|e| {
                anyhow::anyhow!(
                    "the child was not created: registering it in parent '{}''s log failed: {}",
                    validated_parent,
                    e
                )
            })?;
    let header = StateFileHeader {
        session_id,
        ..header
    };

    backend
        .create(name)
        .map_err(|e| anyhow::anyhow!("failed to create session directory: {}", e))?;

    backend
        .init_state_file(name, header, initial_events)
        .map_err(|e| anyhow::anyhow!("failed to write session state file: {}", e))?;

    // Echo a small JSON object so CLI consumers can program against
    // the result; mirrors `Command::Init`'s `{name, state}` line.
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": name,
            "parent": validated_parent.as_str(),
            "needs_agent": needs_agent,
        }))?
    );
    Ok(())
}

// Run unit tests for the input-validation helpers without setting
// up a backend.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_inputs_accepts_typical_json() {
        let v = parse_inputs(r#"{"draft": "foo", "n": 1}"#).expect("must accept");
        assert_eq!(v["draft"], serde_json::json!("foo"));
        assert_eq!(v["n"], serde_json::json!(1));
    }

    #[test]
    fn parse_inputs_rejects_malformed_json() {
        let err = parse_inputs("{not json}").expect_err("must reject malformed");
        assert!(err.to_string().contains("not valid JSON"), "got {}", err);
    }

    #[test]
    fn parse_inputs_rejects_oversized_payload() {
        // 1 MiB + 1 byte of valid JSON ("a" repeated inside a string)
        let mut s = String::with_capacity(INPUTS_MAX_BYTES + 16);
        s.push('"');
        s.push_str(&"a".repeat(INPUTS_MAX_BYTES));
        s.push('"');
        let err = parse_inputs(&s).expect_err("must reject oversize");
        assert!(err.to_string().contains("too large"), "got {}", err);
    }

    #[test]
    fn parse_inputs_rejects_overnested_json() {
        // Build a 200-level-deep array: "[[[...]]]" wrapping a leaf.
        let mut s = String::new();
        let depth = 200;
        for _ in 0..depth {
            s.push('[');
        }
        s.push('0');
        for _ in 0..depth {
            s.push(']');
        }
        let err = parse_inputs(&s).expect_err("must reject overnest");
        // serde_json's built-in recursion limit (128) typically fires
        // before our own depth walk; either rejection path counts as
        // honoring the AC. Payloads that slip past serde's limit but
        // exceed our cap surface the "nests N levels deep" message.
        let msg = err.to_string();
        assert!(
            msg.contains("nests") || msg.contains("recursion limit"),
            "expected depth rejection, got {}",
            msg
        );
    }

    #[test]
    fn parse_inputs_accepts_boundary_depth() {
        // 128 levels exactly should be the maximum allowed.
        let mut s = String::new();
        let depth = INPUTS_MAX_DEPTH;
        for _ in 0..(depth - 1) {
            s.push('[');
        }
        s.push('0');
        for _ in 0..(depth - 1) {
            s.push(']');
        }
        parse_inputs(&s).expect("128-level nesting must be accepted");
    }

    #[test]
    fn json_max_depth_counts_arrays_and_objects() {
        let v = serde_json::json!({"a": [1, [2, [3]]]});
        // Walk: object(1) → "a"-value array(2) → element array(3) →
        // element array(4) → leaf `3` (5). Containers and scalar
        // leaves alike count, so the deepest path is 5.
        assert_eq!(json_max_depth(&v), 5);
    }

    /// Lives here, not beside `RUN_DEADLINE`, because the session layer
    /// may not name the CLI.
    #[test]
    fn the_ensure_help_text_names_the_run_deadline_and_its_value() {
        use crate::session::ensure::RUN_DEADLINE;
        use clap::CommandFactory;
        let mut app = crate::cli::App::command();
        let session = app.find_subcommand_mut("session").unwrap();
        let help = session
            .find_subcommand_mut("ensure")
            .unwrap()
            .render_long_help()
            .to_string();
        let named = format!("{} seconds (`RUN_DEADLINE`)", RUN_DEADLINE.as_secs());
        assert!(help.contains(&named), "{help}");
    }
}

/// Append an `IntentUpdated` event to the named session's log: the part of
/// `koto session update --intent` that `koto init` also uses to name a new
/// session. Only the event is appended; the header is never written here.
pub fn record_intent(backend: &dyn SessionBackend, name: &str, intent: &str) -> anyhow::Result<()> {
    use crate::engine::types::{now_iso8601, EventPayload};

    if intent.len() > 1024 {
        anyhow::bail!(
            "intent string too long: {} characters (max 1024)",
            intent.len()
        );
    }

    if !backend.exists(name) {
        anyhow::bail!("session '{}' does not exist", name);
    }

    let payload = EventPayload::IntentUpdated {
        intent: intent.to_string(),
    };
    backend.append_event(name, &payload, &now_iso8601())?;
    Ok(())
}

/// The command a session update runs as. Both run [`handle_update`]; they
/// differ in the name their refusals carry and the event a directory change
/// is logged as.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UpdateVerb {
    /// `koto session update`, which logs `execution_dir_changed`.
    #[default]
    Update,
    /// The deprecated `koto session rebind`, which logs
    /// `execution_anchor_rebound`, as it always has: its callers read a
    /// session's directory back from the latest of those events, so a
    /// change logged as the new event would leave them with the old
    /// directory.
    Rebind,
}

impl UpdateVerb {
    /// The command's name, as `command` in its refusals.
    pub fn command(self) -> &'static str {
        match self {
            UpdateVerb::Update => "session update",
            UpdateVerb::Rebind => "session rebind",
        }
    }

    /// The event that records a change of directory from `from` to `to`.
    fn dir_event(
        self,
        from: Option<std::path::PathBuf>,
        to: std::path::PathBuf,
    ) -> crate::engine::types::EventPayload {
        use crate::engine::types::EventPayload;
        match self {
            UpdateVerb::Update => EventPayload::ExecutionDirChanged { from, to },
            UpdateVerb::Rebind => EventPayload::ExecutionAnchorRebound { from, to },
        }
    }
}

/// What one `koto session update` changes. At least one field is set.
#[derive(Debug, Default)]
pub struct UpdateRequest<'a> {
    /// The command this runs as.
    pub verb: UpdateVerb,
    /// `--intent`: the workflow's intent description.
    pub intent: Option<&'a str>,
    /// `--execution-dir`: the directory every tick runs its gates and
    /// actions in.
    pub execution_dir: Option<&'a str>,
    /// `--refresh-environment`: record the command environment again from
    /// this process.
    pub refresh_environment: bool,
    /// With `execution_dir`: change the directory of the session's live
    /// children whose directory differs, each with its own event.
    pub children: bool,
}

/// `koto session update NAME [--intent S] [--execution-dir DIR]
/// [--refresh-environment]`: change session fields, each change an event in
/// the log.
///
/// `--intent` appends an `intent_updated` event. `--execution-dir` sets the
/// session's working directory: an `execution_dir_changed` event, then the
/// header's `execution_dir`, rewritten through the backend so the cloud
/// copy carries it (a local rewrite alone is undone by the next pull,
/// koto#310). The directory change is a setting, not a move: the session
/// keeps its id, name and place in the bucket, and no later write from any
/// directory is refused because of it. A cloud session whose header doesn't
/// record its bucket prefix (one created before koto recorded it) has the
/// prefix it lives under now recorded first, so the change can't move it.
///
/// The directory must exist and be a directory; it is stored canonical, the
/// way the per-tick check reads it. Nothing checks the old one, so a
/// session whose directory was deleted is pointed at a new one from
/// anywhere. A `background: true` run in flight refuses the change, and a
/// tick in progress is waited for, within the bound a tick waits for
/// another. Setting the directory the session already has appends nothing
/// and reports `changed: false`.
///
/// `--refresh-environment` records this process's `PATH`, `HOME` and
/// `XDG_CONFIG_HOME` as the session's command environment, through the same
/// recording `koto init` uses, so a credential-carrying value is never
/// recorded. The pass list stays as it was. An `environment_refreshed` event
/// names the variables whose value changed and the dropped `PATH` entries,
/// never a value; the header's `command_environment` holds the record. A
/// session created with `--legacy-environment` records no environment and is
/// refused before anything is written. A record that comes out the same
/// appends nothing. Both changes in one call wait on the same tick lock and
/// apply one after the other.
///
/// Returns the JSON object the command prints.
pub fn handle_update(
    backend: &Backend,
    name: &str,
    request: &UpdateRequest<'_>,
) -> Result<serde_json::Value> {
    if let Some(intent) = request.intent {
        if intent.len() > 1024 {
            anyhow::bail!(
                "intent string too long: {} characters (max 1024)",
                intent.len()
            );
        }
    }
    // `name` reaches a path join below, so it goes through the newtype
    // before any filesystem call.
    let name = ValidatedSessionId::new(name)?.into_inner();
    let name = name.as_str();
    if !backend.exists(name) {
        anyhow::bail!("session '{}' does not exist", name);
    }

    let target = request
        .execution_dir
        .map(|dir| canonical_execution_dir(name, dir))
        .transpose()?;

    if request.refresh_environment {
        refuse_if_legacy_environment(backend, name)?;
    }

    let mut out = serde_json::json!({ "name": name, "updated": true });

    if let Some(intent) = request.intent {
        record_intent(backend, name, intent)?;
    }

    // The live children whose directory differs from the new one: named in
    // the output, or, with `--children`, changed too.
    let behind = match &target {
        Some(target) => children_behind(backend, name, target)?,
        None => Vec::new(),
    };

    // A run in flight runs its command in the old directory and keeps its
    // locks in the session's directory; a directory change waits until it
    // has ended, the parent's and every carried child's, before anything is
    // written.
    #[cfg(unix)]
    if target.is_some() {
        let carried: &[String] = if request.children { &behind } else { &[] };
        for session in std::iter::once(name).chain(carried.iter().map(String::as_str)) {
            refuse_if_background_run(backend, session, request.verb);
        }
    }
    // A tick holds `tick.lock` shared for its whole run; taking it exclusive
    // waits for one in progress, so a tick never runs half its commands in
    // the old directory or environment and half in the new one.
    #[cfg(unix)]
    let _tick = (target.is_some() || request.refresh_environment)
        .then(|| hold_tick_lock_exclusive(backend, name, request.verb))
        .flatten();

    if let Some(target) = target {
        let mut change = change_execution_dir(backend, name, &target, request.verb)?;
        if request.children {
            let mut carried = Vec::new();
            for child in &behind {
                #[cfg(unix)]
                let _child_tick = hold_tick_lock_exclusive(backend, child, request.verb);
                let mut one = change_execution_dir(backend, child, &target, request.verb)?;
                one["name"] = serde_json::json!(child);
                carried.push(one);
            }
            change["children"] = serde_json::json!(carried);
            change["left"] = serde_json::json!([]);
        } else {
            change["left"] = serde_json::json!(behind);
        }
        out["execution_dir"] = change;
    }

    if request.refresh_environment {
        out["environment"] = refresh_environment(backend, name)?;
    }
    Ok(out)
}

/// Set session `name`'s working directory to `target` and return
/// `{"from", "to", "changed"}`, logging the change as `verb`'s event. Setting
/// the directory it already has writes nothing. On the cloud backend a
/// session that records no home prefix has it recorded first, and the home
/// pointer under `target`'s prefix is written whether or not the directory
/// changed now, so running the update again finishes one whose pointer write
/// failed.
fn change_execution_dir(
    backend: &Backend,
    name: &str,
    target: &std::path::Path,
    verb: UpdateVerb,
) -> Result<serde_json::Value> {
    let from = backend.read_header(name)?.execution_dir;
    let changed = from.as_deref() != Some(target);
    if changed {
        if let Some(cloud) = backend.as_cloud() {
            record_home_prefix(cloud, backend, name)?;
        }
        // Event first, header second: a crash between the two leaves a
        // visible record of the change rather than a silent one, and
        // running the update again finishes it.
        let payload = verb.dir_event(from.clone(), target.to_path_buf());
        backend.append_event(name, &payload, &crate::engine::types::now_iso8601())?;
        backend.rewrite_header(name, &|mut h| {
            h.execution_dir = Some(target.to_path_buf());
            h
        })?;
    }
    if let Some(cloud) = backend.as_cloud() {
        record_home_pointer(cloud, backend, name, target)?;
    }
    Ok(serde_json::json!({
        "from": from,
        "to": target,
        "changed": changed,
    }))
}

/// The direct children of `name` that a change of its directory to `target`
/// would leave behind: every session whose parent is `name`, isn't terminal
/// and doesn't already run in `target`, sorted by name. A child that can't
/// be read counts as live, so it is named rather than passed over.
fn children_behind(backend: &Backend, name: &str, target: &std::path::Path) -> Result<Vec<String>> {
    let mut behind: Vec<String> = backend
        .list()?
        .into_iter()
        .filter(|info| info.parent_workflow.as_deref() == Some(name))
        .map(|info| info.id)
        .filter(|id| super::workspace::terminal_session(backend, id) != Some(true))
        .filter(|id| {
            backend
                .read_header(id)
                .map_or(true, |h| h.execution_dir.as_deref() != Some(target))
        })
        .collect();
    behind.sort();
    Ok(behind)
}

/// Refuse a directory change of `name` while a `background: true` run of
/// it is in flight, exit 2, with nothing written.
#[cfg(unix)]
fn refuse_if_background_run(backend: &Backend, name: &str, verb: UpdateVerb) {
    if let Some(run_id) = crate::engine::background::run_in_flight(&backend.session_dir(name)) {
        super::exit_with_error_code(
            serde_json::json!({
                "error": {
                    "code": "background_run_in_flight",
                    "message": crate::engine::background::in_flight_refusal(name, &run_id),
                    "run_id": run_id,
                },
                "command": verb.command(),
            }),
            super::EXIT_CALLER_ERROR,
        );
    }
}

/// Refuse `--refresh-environment` for a session created with
/// `--legacy-environment`: its commands run with the ticking process's whole
/// environment, so there is no record to refresh. Exits 2 with nothing
/// written.
fn refuse_if_legacy_environment(backend: &Backend, name: &str) -> Result<()> {
    let header = backend.read_header(name)?;
    if header.command_environment.is_some_and(|env| env.legacy) {
        super::exit_with_error_code(
            serde_json::json!({
                "error": format!(
                    "session '{}' was created with --legacy-environment and records no command \
                     environment: its commands run with the environment of whoever ticks it, so \
                     there is nothing to refresh; nothing was written",
                    name
                ),
                "command": "session update",
            }),
            super::EXIT_CALLER_ERROR,
        );
    }
    Ok(())
}

/// Record session `name`'s command environment again from this process, keep
/// its pass list, and return the `environment` object of the response. An
/// `environment_refreshed` event goes first, then the header, so a crash
/// between the two leaves a visible record; running the update again
/// finishes it. A record that comes out the same as the one held writes
/// nothing.
fn refresh_environment(backend: &Backend, name: &str) -> Result<serde_json::Value> {
    use crate::engine::types::{now_iso8601, EventPayload};

    let old = backend.read_header(name)?.command_environment;
    let (mut record, report) = crate::engine::command_env::record_from_process(false);
    if let Some(old) = &old {
        record.pass = old.pass.clone();
    }
    let changed: Vec<String> = match &old {
        None => vec!["PATH", "HOME", "XDG_CONFIG_HOME"],
        Some(old) => [
            ("PATH", old.path != record.path),
            ("HOME", old.home != record.home),
            (
                "XDG_CONFIG_HOME",
                old.xdg_config_home != record.xdg_config_home,
            ),
        ]
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(var, _)| var)
        .collect(),
    }
    .into_iter()
    .map(str::to_string)
    .collect();
    if old.as_ref() != Some(&record) {
        let payload = EventPayload::EnvironmentRefreshed {
            changed: changed.clone(),
            dropped: report.dropped_path_entries.clone(),
        };
        backend.append_event(name, &payload, &now_iso8601())?;
        backend.rewrite_header(name, &|mut h| {
            h.command_environment = Some(record.clone());
            h
        })?;
    }
    let mut out = report.to_json();
    out["changed"] = serde_json::json!(changed);
    Ok(out)
}

/// `dir` as `--execution-dir` stores it: canonical, and a directory. The
/// per-tick check compares canonical paths, so a directory that doesn't
/// resolve is refused now rather than written and then refused on every
/// tick afterwards.
fn canonical_execution_dir(name: &str, dir: &str) -> Result<std::path::PathBuf> {
    use anyhow::Context;
    let requested = std::path::PathBuf::from(dir);
    let target = std::fs::canonicalize(&requested).with_context(|| {
        format!(
            "cannot set the execution directory of '{}' to {}: no such directory on this machine",
            name,
            requested.display()
        )
    })?;
    if !target.is_dir() {
        anyhow::bail!(
            "cannot set the execution directory of '{}' to {}: not a directory",
            name,
            target.display()
        );
    }
    Ok(target)
}

/// Record, in the header of cloud session `name`, the bucket prefix it lives
/// under now, when the header doesn't record one: a session created before
/// koto recorded its prefix takes its home from its working directory, and
/// a change of directory would otherwise move it. The home is the one the
/// existing rule finds ([`CloudBackend::home_prefix`]) before anything
/// changes, so the session's keys stay where they are. A session whose home
/// can't be located is refused, with nothing written. A header with no
/// origin record gets one: the creation directory it names is the one the
/// session runs in now, and the store is this backend's.
fn record_home_prefix(cloud: &CloudBackend, backend: &Backend, name: &str) -> Result<()> {
    let header = backend.read_header(name)?;
    if header
        .origin
        .as_ref()
        .is_some_and(|o| o.store.prefix.is_some())
    {
        return Ok(());
    }
    let home = cloud.home_prefix(name).map_err(anyhow::Error::new)?.prefix;
    let anchor = header.execution_dir.clone();
    let store = backend.store_identity();
    backend.rewrite_header(name, &|mut h| {
        match h.origin.as_mut() {
            Some(origin) => origin.store.prefix = Some(home.clone()),
            None => {
                if let (Some(anchor), Some(store)) = (anchor.clone(), store.clone()) {
                    h.origin = Some(crate::engine::types::SessionOrigin {
                        anchor,
                        store: crate::engine::types::SessionStoreIdentity {
                            prefix: Some(home.clone()),
                            ..store
                        },
                        pointers: Vec::new(),
                    });
                }
            }
        }
        h
    })
}

/// Write cloud session `name`'s home pointer under the prefix of `dir`, the
/// directory it was just set to run in, when that prefix isn't the
/// session's home: a host running in `dir` with no copy of the session then
/// finds it by name. The header lists the prefix in `origin.pointers` first,
/// so removing the session removes the pointer, even one whose write failed
/// after the list was pushed. A session whose header records no home prefix
/// (the local store), or no session id for a reader to confirm the copy by,
/// writes none.
fn record_home_pointer(
    cloud: &CloudBackend,
    backend: &Backend,
    name: &str,
    dir: &std::path::Path,
) -> Result<()> {
    let header = backend.read_header(name)?;
    let Some(home) = header
        .origin
        .as_ref()
        .and_then(|origin| origin.store.prefix.clone())
    else {
        return Ok(());
    };
    if header.session_id.is_empty() {
        return Ok(());
    }
    let at = crate::session::local::repo_id(dir)?;
    if at == home {
        return Ok(());
    }
    let listed = header
        .origin
        .as_ref()
        .is_some_and(|origin| origin.pointers.contains(&at));
    if !listed {
        backend.rewrite_header(name, &|mut h| {
            if let Some(origin) = h.origin.as_mut() {
                if !origin.pointers.contains(&at) {
                    origin.pointers.push(at.clone());
                }
            }
            h
        })?;
    }
    cloud.put_home_pointer(name, &at, &home, &header.session_id)
}

/// Take `name`'s `tick.lock` exclusive, waiting for a tick in progress
/// within the bound a tick waits for another, and hold it until the
/// returned file is dropped. Past the bound the command refuses with
/// `concurrent_access`, having written nothing. A session with no local
/// directory, or a lock that can't be opened, takes no lock, as a tick
/// does in the same case.
#[cfg(unix)]
fn hold_tick_lock_exclusive(
    backend: &Backend,
    name: &str,
    verb: UpdateVerb,
) -> Option<std::fs::File> {
    let dir = backend.session_dir(name);
    let file = crate::session::tick_lock::open(&dir).ok().flatten()?;
    let wait = super::tick_lock_wait();
    match crate::session::tick_lock::flock_within(&file, wait, std::time::Instant::now()) {
        Ok(Some(_)) => Some(file),
        Ok(None) => super::exit_with_error_code(
            serde_json::json!({
                "error": {
                    "code": "concurrent_access",
                    "message": format!(
                        "session '{}' has a tick in progress, which still held {} after {} ms; \
                         nothing was written. Run the command again once it finishes",
                        name,
                        dir.join(crate::session::TICK_LOCK_FILE).display(),
                        wait.as_millis(),
                    ),
                },
                "command": verb.command(),
            }),
            1,
        ),
        Err(_) => None,
    }
}

/// `koto session rebind NAME [--to DIR]`, the deprecated alias of `koto
/// session update NAME --execution-dir DIR`, `to` defaulting to the current
/// directory. It runs [`handle_update`], so every check and write is the
/// update's; only the event ([`UpdateVerb::Rebind`]) and the object it
/// returns are the old command's own: `{"name", "rebound", "from", "to"}`,
/// `rebound` false when the session already had the directory.
pub fn handle_rebind(backend: &Backend, name: &str, to: Option<&str>) -> Result<serde_json::Value> {
    let out = handle_update(
        backend,
        name,
        &UpdateRequest {
            verb: UpdateVerb::Rebind,
            // A relative path resolves against the current directory.
            execution_dir: Some(to.unwrap_or(".")),
            ..Default::default()
        },
    )?;
    let change = &out["execution_dir"];
    Ok(serde_json::json!({
        "name": out["name"],
        "rebound": change["changed"],
        "from": change["from"],
        "to": change["to"],
    }))
}

/// `koto session link <session> --dispatched-by <name>`: record a
/// dispatched-by link to `dispatched_by` in `session`, and only there.
///
/// Every check runs before anything is written: the session name, the
/// dispatcher name (the session-name rule and the context-key grammar,
/// and not the session itself), that the session exists and, under the
/// cloud backend, that it wasn't imported elsewhere. Each refusal exits 2
/// with `{"error", "command"}`; a write that fails exits 3. Prints
/// `{"name", "kind", "peer", "written"}`, `written: false` when the link
/// was already there and nothing changed.
pub fn handle_link(backend: &Backend, session: &str, dispatched_by: &str) -> Result<()> {
    use crate::session::links::{self, LinkHints, LinkKind};

    let kind = LinkKind::DispatchedBy;
    let refuse = |error: String| -> ! {
        super::exit_with_error_code(
            serde_json::json!({ "error": error, "command": "session link" }),
            super::EXIT_CALLER_ERROR,
        )
    };

    if let Err(e) = ValidatedSessionId::new(session) {
        refuse(e.to_string());
    }
    if let Err(e) = links::validate_peer(kind, dispatched_by) {
        refuse(e.to_string());
    }
    if dispatched_by == session {
        refuse(format!(
            "session '{session}' can't be recorded as dispatched by itself"
        ));
    }
    if !backend.exists(session) {
        refuse(format!("session '{session}' does not exist"));
    }
    if let Err(e) = backend.check_not_migrated(session) {
        refuse(e.to_string());
    }

    record_report_pointer(backend, session, dispatched_by);
    let hints = LinkHints::for_peer(backend, dispatched_by);
    let outcome =
        match links::write_link_via(backend, session, kind, dispatched_by, &hints, Some("link")) {
            Ok(outcome) => outcome,
            Err(e) => super::exit_with_error_code(
                serde_json::json!({
                    "error": format!("could not record the link in '{session}': {e}"),
                    "command": "session link"
                }),
                super::EXIT_INFRASTRUCTURE,
            ),
        };
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": session,
            "kind": kind.as_str(),
            "peer": dispatched_by,
            "written": outcome.written(),
        }))?
    );
    Ok(())
}

/// `koto session link <anchor> --adopted-by <adopter>`: record that `adopter` adopted `anchor`, and make it the
/// anchor's dispatcher ([`crate::session::fleet::record::adopt`]).
///
/// A refusal exits 2 with `{"error", "command"}` and writes nothing; a
/// read or write that fails exits 3. Prints `{"name", "kind":
/// "adopted-by", "peer", "written", "dispatcher_changed"}`. A pointer
/// under the adopter that couldn't be written warns on stderr; it is owed,
/// and the next koto command writes it.
pub fn handle_link_adopted(backend: &Backend, anchor: &str, adopter: &str) -> Result<()> {
    use crate::session::fleet::record::{self, Change, RecordError};
    use crate::session::links::LinkKind;

    let adoption = record::adopt(backend, anchor, adopter, None).unwrap_or_else(|e| {
        let code = match e {
            RecordError::Infrastructure(_) => super::EXIT_INFRASTRUCTURE,
            _ => super::EXIT_CALLER_ERROR,
        };
        super::exit_with_error_code(
            serde_json::json!({ "error": e.to_string(), "command": "session link" }),
            code,
        )
    });
    if let Change::Changed { pointer, .. } = &adoption.change {
        if let Some(w) = record::pointer_warning(anchor, pointer) {
            eprintln!("{w}");
        }
    }
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": anchor,
            "kind": LinkKind::AdoptedBy.as_str(),
            "peer": adopter,
            "written": adoption.link.written(),
            "dispatcher_changed": adoption.change.changed(),
        }))?
    );
    Ok(())
}

/// A predecessor `--continues` named, checked before anything is written:
/// its name and what the relation will record about it (R2).
pub(crate) struct ContinuesTarget {
    pub pred: String,
    hints: crate::session::links::LinkHints,
    /// Under the cloud backend, the predecessor's workspace prefix: where
    /// its back-reference goes and what the relation records.
    prefix: Option<String>,
}

impl ContinuesTarget {
    /// The predecessor's workspace prefix, under the cloud backend.
    pub(crate) fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }
}

/// Why `--continues` was refused: the message and the exit code (2 for
/// what the caller named, 3 for a store that couldn't be read or written).
pub(crate) struct ContinuesError {
    pub message: String,
    pub exit: i32,
    /// The successor's list of keys couldn't be read, so whether it already
    /// holds the relation isn't known.
    pub unread: bool,
}

impl ContinuesError {
    fn caller(message: String) -> Self {
        Self {
            message,
            exit: super::EXIT_CALLER_ERROR,
            unread: false,
        }
    }
}

/// Check `--continues <pred>` for session `successor` before anything is
/// written (R1, R3): `pred` passes the session-name rule and isn't
/// `successor`; `pred` is a session in the local store, and not
/// an anchor or an anchor's close record. A running, finished or pinned
/// predecessor may be named. Nothing here reads `KOTO_ANCHOR`,
/// `KOTO_AUTHORITY`, a request leg or a dispatcher (R20): a coordinator's
/// successor, an operator by hand and an unrelated agent session record the
/// relation the same way.
///
/// Under the cloud backend the predecessor is looked up in this host's copy
/// when it is held here, under the home that copy records (so a predecessor
/// pulled from another workspace keeps the relation beside it), and
/// otherwise in the bucket under the successor's own workspace: a bucket
/// that can't be listed exits 3, a session the bucket doesn't hold exits 2. On the local backend there is one store,
/// and the predecessor is looked up there.
pub(crate) fn resolve_continues(
    backend: &Backend,
    successor: &str,
    pred: &str,
) -> std::result::Result<ContinuesTarget, ContinuesError> {
    use crate::engine::types::SessionKind;
    use crate::session::links::{self, LinkHints, LinkKind};

    links::validate_peer(LinkKind::Continues, pred)
        .map_err(|e| ContinuesError::caller(format!("--continues: {e}")))?;
    let cloud = backend.as_cloud();
    let own_prefix = cloud.map(|c| c.workspace_prefix().to_string());
    if pred == successor {
        return Err(ContinuesError::caller(format!(
            "--continues: session '{successor}' can't continue itself"
        )));
    }
    let (header, hints, prefix) = match cloud {
        Some(cloud) if !backend.session_dir(pred).is_dir() => {
            let pred_prefix = own_prefix.clone().unwrap_or_default();
            let header = cloud
                .remote_header_at(&pred_prefix, pred)
                .map_err(|e| ContinuesError {
                    message: format!(
                        "--continues: the bucket couldn't be read to look '{pred}' up: {e:#}; \
                         nothing was written"
                    ),
                    exit: super::EXIT_INFRASTRUCTURE,
                    unread: false,
                })?
                .ok_or_else(|| {
                    ContinuesError::caller(format!(
                        "--continues: no session named '{pred}' in workspace {pred_prefix}"
                    ))
                })?;
            let hints = LinkHints {
                session_id: Some(header.session_id.clone()).filter(|id| !id.is_empty()),
                workspace: header
                    .execution_dir
                    .clone()
                    .or_else(|| header.origin.as_ref().map(|o| o.anchor.clone()))
                    .map(|p| p.to_string_lossy().into_owned()),
            };
            (Some(header), hints, Some(pred_prefix))
        }
        _ => {
            if !backend.exists(pred) {
                return Err(ContinuesError::caller(format!(
                    "--continues: no session named '{pred}' in this store"
                )));
            }
            (
                backend.read_header(pred).ok(),
                LinkHints::for_peer(backend, pred),
                // The predecessor's own home, which a copy this host pulled
                // from another workspace records, so the relation and its
                // back-reference land beside it, where the fence goes.
                cloud
                    .and_then(|c| c.home_prefix(pred).ok().map(|h| h.prefix))
                    .or_else(|| own_prefix.clone()),
            )
        }
    };
    if let Some(header) = header {
        match header.session_kind() {
            SessionKind::Anchor => {
                return Err(ContinuesError::caller(format!(
                    "--continues: '{pred}' is an agent session's anchor, which no session \
                     continues"
                )))
            }
            SessionKind::AnchorClose => {
                return Err(ContinuesError::caller(format!(
                    "--continues: '{pred}' is an anchor's close record, which no session \
                     continues"
                )))
            }
            SessionKind::Ordinary => {}
        }
    }
    Ok(ContinuesTarget {
        pred: pred.to_string(),
        hints,
        prefix,
    })
}

/// Write the continues relation `target` names into `successor`, and only
/// there (Decision 1). Returns whether it was written; a relation the
/// session already holds changes nothing. A session already continuing
/// another predecessor is refused with exit 2, writing nothing; a store
/// that can't be read or written exits 3.
///
/// Under the cloud backend the back-reference goes first: it is PUT beside
/// the predecessor before the relation is written, and a PUT the bucket
/// doesn't confirm exits 3 with nothing written. The relation is then
/// pushed strictly; when that fails, the relation and the pointer are taken
/// back and the command exits 3, so running it again works (R19).
pub(crate) fn record_continues(
    backend: &Backend,
    successor: &str,
    target: &ContinuesTarget,
) -> std::result::Result<crate::session::links::LinkWrite, ContinuesError> {
    use crate::session::links::{self, ContinuesHints, ContinuesRefusal};
    let holder_session_id = backend
        .read_header(successor)
        .ok()
        .map(|h| h.session_id)
        .filter(|id| !id.is_empty());
    let cloud = backend.as_cloud();
    let hints = ContinuesHints {
        peer: target.hints.clone(),
        prefix: cloud.and(target.prefix.clone()),
        holder_session_id: holder_session_id.clone(),
        holder_prefix: cloud.map(|c| c.workspace_prefix().to_string()),
    };
    let failed = |e: anyhow::Error| match e.downcast_ref::<ContinuesRefusal>() {
        Some(refusal) => ContinuesError::caller(format!("--continues: {refusal}")),
        None => ContinuesError {
            message: format!(
                "could not record that '{successor}' continues '{}': {e:#}; nothing was written",
                target.pred
            ),
            exit: super::EXIT_INFRASTRUCTURE,
            unread: e.is::<crate::session::context::KeysUnread>(),
        },
    };
    let write = || links::write_continues(backend, successor, &target.pred, &hints);
    let (Some(cloud), Some(pred_prefix)) = (cloud, target.prefix.as_deref()) else {
        let written = write().map_err(failed)?;
        // The pointer beside the predecessor, whether or not the relation
        // changed, so running the command again repairs a missing one. It
        // never fails the command.
        if let Backend::Local(local) = backend {
            crate::session::continued_by::record(local.base_dir(), successor, &target.pred);
        }
        return Ok(written);
    };
    // A session that already continues another predecessor is refused
    // before any pointer is written.
    let held = links::continues_of(backend, successor).map_err(failed)?;
    if let Some(existing) = held.iter().find(|p| **p != target.pred) {
        return Err(failed(
            ContinuesRefusal::OtherPredecessor {
                existing: existing.clone(),
            }
            .into(),
        ));
    }
    let Some(holder_id) = holder_session_id else {
        return Err(failed(anyhow::anyhow!(
            "the session's header records no session id, which its back-reference needs"
        )));
    };
    let owed = cloud.pointer_for(successor, pred_prefix, &target.pred, &holder_id);
    cloud
        .record_continues_with_pointer(successor, &owed, write)
        .map_err(failed)
}

/// Record `koto init --continues` in the session just opened, before the
/// command reports it: the session never exists without its relation
/// unless this write fails, and then the command fails (exit 3, or 2 when
/// an attached session already continues another one) naming the
/// rerun of `koto init --supersede` that records it. A session that was open
/// already may hold the relation; when that can't be read, the message says
/// so instead of calling it missing.
pub(crate) fn record_continues_at_init(backend: &Backend, name: &str, target: &ContinuesTarget) {
    if let Err(e) = record_continues(backend, name, target) {
        let (state, purpose) = if e.unread {
            (
                "is open, and koto couldn't check whether it has the relation already",
                "check it, and to record it if it's missing",
            )
        } else {
            ("was opened without it", "record it")
        };
        super::exit_with_error_code(
            serde_json::json!({
                "error": format!(
                    "{}; session '{name}' {state}: run the same `koto init \
                     {name} --continues {} --supersede` again to {purpose}",
                    e.message, target.pred
                ),
                "command": "init",
            }),
            e.exit,
        )
    }
    // The held-by link to `KOTO_ANCHOR` is written after this, so that
    // anchor is named here.
    follow_continues(
        backend,
        name,
        target,
        crate::session::anchor::anchor_from_env().as_deref(),
    );
}

/// Once `successor` holds its continues relation to `target`, move the
/// anchors holding it under the current dispatcher of the anchor holding
/// the predecessor ([`crate::session::fleet::record::follow_continues`]).
/// The relation stands whatever happens here: a read or a write that fails
/// warns on stderr, and recording the relation again tries again.
fn follow_continues(
    backend: &Backend,
    successor: &str,
    target: &ContinuesTarget,
    also: Option<&str>,
) {
    use crate::session::fleet::record::{self, Change};
    let tried =
        match record::follow_continues(backend, successor, &target.pred, target.prefix(), also) {
            Ok(tried) => tried,
            Err(e) => {
                eprintln!(
                    "warning: the dispatcher of '{}' couldn't be read, so the anchors holding \
                 '{successor}' weren't moved under it: {e}; move each with `koto session anchor \
                 correct --anchor <anchor> --old <recorded> --new <dispatcher>`",
                    target.pred
                );
                return;
            }
        };
    for (anchor, change) in tried {
        match change {
            Ok(Change::Changed { pointer, .. }) => {
                if let Some(w) = record::pointer_warning(&anchor, &pointer) {
                    eprintln!("{w}");
                }
            }
            Ok(Change::Unchanged { .. }) => {}
            Err(e) => eprintln!(
                "warning: anchor '{anchor}' couldn't be moved under the dispatcher of \
                 '{}': {e:#}; move it with `koto session anchor correct --anchor \
                 {anchor} --old <recorded> --new <dispatcher>`",
                target.pred
            ),
        }
    }
}

/// `koto session pin <name> --reason <reason>`: record a pin in `name`.
///
/// Prints `{"name", "pin": {"reason", "set_by", "set_at"}, "store"}`, the
/// existing pin unchanged when the session already held one. A refusal
/// prints `{"error": {"code", "message", ...}}` and exits 2; a store that
/// can't be written exits 3. See [`crate::session::pin::pin`].
pub fn handle_pin(backend: &Backend, name: &str, reason: &str) -> Result<()> {
    use crate::session::hierarchy::display_text;
    use crate::session::pin;

    let outcome = pin::pin(backend, name, reason)
        .unwrap_or_else(|e| super::exit_with_error_code(e.to_json(), e.exit));
    let p = outcome.pin();
    let store = match backend {
        Backend::Local(_) => serde_json::json!("local"),
        Backend::Cloud(_) => serde_json::json!({
            "cloud": backend.store_identity().and_then(|s| s.bucket),
        }),
    };
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": name,
            "pin": {
                "reason": display_text(&p.reason),
                "set_by": p.set_by.as_deref().map(display_text),
                "set_at": display_text(&p.set_at),
            },
            "store": store,
        }))?
    );
    Ok(())
}

/// `koto session unpin <name> [--reason <reason>]`: release `name`'s pin.
///
/// Prints `{"name", "released"}`, where `released` is the release record
/// written, or `null` when the session held no pin. A refusal prints
/// `{"error": {"code", "message", ...}}` and exits 2; a store that can't be
/// written exits 3. See [`crate::session::pin::unpin`].
pub fn handle_unpin(backend: &Backend, name: &str, reason: Option<&str>) -> Result<()> {
    use crate::session::pin;

    let released = pin::unpin(backend, name, reason)
        .unwrap_or_else(|e| super::exit_with_error_code(e.to_json(), e.exit));
    let released = released
        .as_ref()
        .map(crate::session::hierarchy::release_json);
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": name,
            "released": released,
        }))?
    );
    Ok(())
}

/// `koto session new-home-id`: give a copied koto home an id of its own.
/// Runs before the backend, and writes the id's file alone. `replace` asks
/// for a new id over a file that is in order or that koto can't open.
pub fn handle_new_home_id(replace: bool) -> Result<()> {
    use crate::home_id::{HomeId, RenewError};
    const COMMAND: &str = "session new-home-id";

    let refuse = |why: &str, state: &str| {
        super::exit_with_error_code(
            serde_json::json!({
                "error": format!("{why}; nothing was changed"),
                "code": "new_home_id_not_needed",
                "home_id_state": state,
                "command": COMMAND,
            }),
            super::EXIT_CALLER_ERROR,
        )
    };
    let root = crate::koto_home::koto_home_or_err()?;
    match crate::home_id::renew(&root, replace) {
        Ok(renewed) => {
            println!(
                "{}",
                serde_json::json!({
                    "old_home_id": renewed.old_home_id,
                    "home_id": renewed.home_id,
                })
            );
            Ok(())
        }
        Err(RenewError::NotNeeded(state)) => {
            let why = match &state {
                HomeId::None => {
                    "this koto home has no id yet; the next `koto init`, `koto next`, `koto \
                     rewind`, `koto session import` or question raised in it makes one"
                }
                HomeId::NoSystemIdentifier(_) => {
                    "this koto home has an id, and it was made on a system with no identifier, so \
                     koto can't tell whether the home is a copy; if it is one, a person can give it \
                     an id of its own with `--replace`"
                }
                HomeId::Unreadable(_) => {
                    "this koto home's id file is in order, but this system gives no identifier to \
                     check it against; the id is usable again once the identifier is back, and a \
                     person can give it up for a new one with `--replace`"
                }
                _ => {
                    "this koto home's id is in order; if this is a copy made on the same machine, \
                     a person can give it an id of its own with `--replace`"
                }
            };
            refuse(why, state.state())
        }
        Err(RenewError::CantOpen(e)) => refuse(
            &format!(
                "koto can't open this koto home's id file, which may hold a good id: {e}; mend \
                 the access to the file first, or a person can give the home a new id with \
                 `--replace`"
            ),
            HomeId::Unreadable(None).state(),
        ),
        Err(RenewError::Failed(e)) => super::exit_with_error(serde_json::json!({
            "error": format!("{e:#}"),
            "command": COMMAND,
        })),
    }
}

/// Handle `koto session needed <path>`: print one line and exit 0 (not
/// needed), 1 (needed) or 2 (can't decide), as
/// [`crate::session::needed`] judges `path`.
///
/// Builds no backend: constructing one can migrate an old store layout,
/// and the cloud backend's reaches for its bucket. The sessions directory
/// is the one the configured backend keeps on this host: the cloud
/// backend's local copies under the koto root, or for the local backend
/// `KOTO_SESSIONS_BASE` when set. Under the cloud backend the bucket is
/// read through a read-only reader ([`CloudBackend::bucket_reader`]),
/// which is only listed and read. A reader that can't be made keeps every
/// running session it would have been asked about, and leaves a path
/// nothing else keeps undecided. Every bucket read of the call ends within
/// [`BUCKET_LIMIT`]. A configuration that can't be loaded or checked exits
/// 2, like any other undecided answer.
/// `owner_ended` is `--owner-ended`, passed through to the judgment.
///
/// [`CloudBackend::bucket_reader`]: crate::session::cloud::CloudBackend::bucket_reader
/// [`BUCKET_LIMIT`]: crate::session::needed::BUCKET_LIMIT
pub fn handle_needed(path: &str, owner_ended: bool) -> Result<()> {
    use crate::session::cloud::CloudBackend;
    use crate::session::needed::{needed_noted, Answer, Bucket, Limit, BUCKET_LIMIT};
    use std::sync::Arc;

    let limit = Limit::from_now(BUCKET_LIMIT);
    // rust-s3 asks every request that didn't succeed again, a second later,
    // an object that isn't there included, through one process-wide setting.
    // Under the limit that second is most of the time there is. This process
    // only answers this question, and asks a failed read again itself.
    s3::set_retries(0);

    let (answer, notice) = match needed_store() {
        Ok((base, None)) => needed_noted(
            &base,
            std::path::Path::new(path),
            &Bucket::None,
            owner_ended,
        ),
        Ok((base, Some(cloud))) => match CloudBackend::bucket_reader(base.clone(), &cloud) {
            Ok(reader) => needed_noted(
                &base,
                std::path::Path::new(path),
                &Bucket::Reads(Arc::new(reader), limit),
                owner_ended,
            ),
            Err(_) => needed_noted(
                &base,
                std::path::Path::new(path),
                &Bucket::Unavailable,
                owner_ended,
            ),
        },
        Err(e) => (
            Answer::Undecided(format!(
                "can't decide: the sessions directory can't be found: {e:#}"
            )),
            None,
        ),
    };
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    match &answer {
        Answer::Undecided(_) => eprintln!("{}", answer.line()),
        _ => println!("{}", answer.line()),
    }
    crate::exit::exit(answer.exit_code());
}

/// Handle `koto session ensure <PATH> [--owner-ended]`: land the copies the
/// sessions under `path` owe ([`crate::session::ensure`]), print the run's
/// summary as one JSON object, and exit 0 when everything landed, 1 when
/// anything is left, 2 when the sessions under `path` can't be found, and 3
/// (`store_mismatch`) when one of them belongs to another session store.
pub fn handle_ensure(backend: &Backend, path: &str, owner_ended: bool) -> Result<()> {
    use crate::session::ensure::{self, Deadline, SystemClock, RUN_DEADLINE};
    use crate::session::needed::items;

    let clock = SystemClock;
    let deadline = Deadline::new(&clock, RUN_DEADLINE);
    let base = ensure::local_of(backend).base_dir().to_path_buf();
    let sessions = match items::sessions_under(&base, std::path::Path::new(path)) {
        Ok(sessions) => sessions,
        Err(e) => {
            eprintln!("koto: session ensure: can't walk {path}: {e}");
            crate::exit::exit(2);
        }
    };
    // The store guard has no one session to check for this verb, so it
    // checks each one here, as prune does: a session under the path whose
    // header records another store refuses the whole run, exit 3, before
    // anything is put. The sessions of this store are marked unchecked
    // first, so `needed` keeps the path for them; the other store's are left
    // as they are. A receiver outside the path is checked where its copies
    // would be written ([`crate::session::ensure`]).
    if let Some(resolved) = super::store_guard::resolved_store() {
        let mut refused = None;
        let mut ours = Vec::new();
        for s in &sessions {
            match super::store_guard::mismatch_for(&resolved, s) {
                Some(mismatch) if refused.is_none() => refused = Some(mismatch),
                Some(_) => {}
                None => ours.push(s.clone()),
            }
        }
        if let Some(mismatch) = refused {
            ensure::mark_refused(backend, &ours, &deadline).complain("session ensure");
            super::store_guard::exit_with_store_mismatch(&mismatch);
        }
    }
    let report = ensure::ensure(backend, &sessions, &deadline, owner_ended);
    report.complain("session ensure");
    println!("{}", report.summary());
    crate::exit::exit(report.exit_code());
}

/// The sessions directory `koto session needed` reads, resolved the way
/// `build_backend` resolves it, without building the backend, and the
/// cloud configuration when the backend is the cloud one.
pub(super) fn needed_store() -> Result<(std::path::PathBuf, Option<crate::config::CloudConfig>)> {
    use koto_session_reader::source::{sessions_dir, BackendKind};
    let config = crate::config::resolve::load_config()?;
    crate::config::session_env::check(&config)?;
    match config.session.backend.as_str() {
        "cloud" => Ok((
            sessions_dir(Some(BackendKind::Cloud))?,
            Some(config.session.cloud.clone()),
        )),
        "local" => Ok((sessions_dir(Some(BackendKind::Local))?, None)),
        other => anyhow::bail!("unknown backend: {other}"),
    }
}

/// Handle `koto session origin <name>`: print where `name` came from as one
/// JSON object ([`crate::session::origin::OriginReport`]).
///
/// Reads through `backend`, as `koto status` does, and writes nothing to it
/// (under the cloud backend, no push to the bucket either). Every
/// one of the three states exits 0. A malformed name or one with no session
/// exits 2; any other read that fails exits 3.
pub fn handle_origin(backend: &Backend, name: &str) -> Result<()> {
    use crate::session::origin::{origin_of, OriginRefusal};

    match origin_of(backend, name) {
        Ok(report) => {
            println!("{}", serde_json::to_string(&report)?);
            Ok(())
        }
        Err(e) => {
            let (error, code) = match e.downcast_ref::<OriginRefusal>() {
                Some(OriginRefusal::NoSuchSession) => (
                    format!("session '{name}' does not exist"),
                    super::EXIT_CALLER_ERROR,
                ),
                Some(OriginRefusal::InvalidName(_)) => (format!("{e:#}"), super::EXIT_CALLER_ERROR),
                None => (format!("{e:#}"), super::EXIT_INFRASTRUCTURE),
            };
            super::exit_with_error_code(
                serde_json::json!({ "error": error, "command": "session origin" }),
                code,
            )
        }
    }
}

/// Handle `koto session hierarchy <name> [--json]`: judge the hierarchy
/// `name` belongs to and print the verdict, its members and the settings.
///
/// Reads the local sessions directory directly and writes nothing. The one
/// read that grows with the store is a light scan of every session (its
/// header line, its `koto/` context listing and a check for its
/// superseded-by marker); whole logs and decisions
/// are read only for the hierarchy's members and what judging them needs
/// (koto#843). Under the cloud backend the bucket is asked only about the
/// pins of the sessions the judgment looks at (one check each), and no
/// other session's data is listed or read from it.
/// A malformed name or retention setting exits 2, as does a name
/// with no session; a sessions directory that can't be listed exits 3.
///
/// For a pinned session it shows the pin and that the pin keeps that
/// session only; for a session with a release record, the latest one; for
/// any other session whose hierarchy holds a pinned member, that member's
/// name; and for each anchor member, its last activity.
pub fn handle_hierarchy(backend: &Backend, name: &str, json: bool) -> Result<()> {
    use crate::session::hierarchy::{self, Graph, Judge, RetentionSettings, Scope};

    let fail = |error: String, code: i32| -> ! {
        super::exit_with_error_code(
            serde_json::json!({ "error": error, "command": "session hierarchy" }),
            code,
        )
    };
    if let Err(e) = ValidatedSessionId::new(name) {
        fail(e.to_string(), super::EXIT_CALLER_ERROR);
    }
    let settings = RetentionSettings::load()
        .unwrap_or_else(|e| fail(format!("{e:#}"), super::EXIT_CALLER_ERROR));
    let base = backend.local_base_dir();
    let mut graph = Graph::scan(base).unwrap_or_else(|e| {
        fail(
            format!("the sessions directory can't be read, so nothing can be judged: {e:#}"),
            super::EXIT_INFRASTRUCTURE,
        )
    });
    // Under the cloud backend, each pin the judgment looks at is checked in
    // the bucket, so one released on another host isn't shown as in force.
    let reach: Vec<String> = graph.reach(name, &Scope::Whole).into_iter().collect();
    crate::session::pin::reconcile_among(backend, &mut graph, &reach);
    if !graph.contains(name) {
        fail(
            format!("session '{name}' does not exist"),
            super::EXIT_CALLER_ERROR,
        );
    }
    // Decisions are read for this hierarchy only, never the whole store's.
    let mut judge = Judge::new(&graph, settings.clone(), std::time::SystemTime::now()).scoped();
    let judgment = judge
        .judge(name, &Scope::Whole)
        .unwrap_or_else(|e| fail(format!("{e:#}"), super::EXIT_INFRASTRUCTURE));
    let release = crate::session::pin::read_release(base, name);
    // An anchor's authority record, read from its file like `unpin` reads
    // it; an anchor with none, or an unreadable one, shows no block.
    let authority = crate::session::anchor::is_anchor(backend, name)
        .then(|| crate::session::anchor::read_authority(&base.join(name)))
        .and_then(|read| match read {
            crate::session::anchor::AuthorityRead::Record(r) => Some(r),
            _ => None,
        });
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&hierarchy::query_json(
                &judgment,
                &settings,
                release.as_ref(),
                authority.as_ref()
            ))?
        );
    } else {
        print!(
            "{}",
            hierarchy::query_text(&judgment, &settings, release.as_ref(), authority.as_ref())
        );
    }
    Ok(())
}

/// Exit `code` with `{"error", "command"}` on stderr, plus `"unknown"` when
/// given, once the read deadline has settled.
pub(super) fn refuse_read(
    command: &str,
    error: String,
    code: i32,
    unknown: Option<serde_json::Value>,
) -> ! {
    let mut body = serde_json::json!({ "error": error, "command": command });
    if let Some(unknown) = unknown {
        body["unknown"] = unknown;
    }
    crate::read_deadline::settle();
    eprintln!("{}", serde_json::to_string(&body).unwrap_or_default());
    crate::exit::exit(code);
}

/// Exit for a chain or reports read of session `name` that failed: exit 4
/// naming it when there is no such session, else exit 3 (or the error's own
/// code) saying it can't be read.
pub(super) fn refuse_name(
    command: &str,
    name: &str,
    error: &koto_session_reader::chain::ReadError,
) -> ! {
    use crate::session::hierarchy::sanitize;
    use koto_session_reader::chain::ReadError;
    match error {
        ReadError::UnknownName(_) => refuse_read(
            command,
            format!("session '{}' does not exist", sanitize(name)),
            4,
            Some(serde_json::json!([sanitize(name)])),
        ),
        ReadError::InvalidName => refuse_read(
            command,
            format!("invalid session name '{}'", sanitize(name)),
            super::EXIT_CALLER_ERROR,
            None,
        ),
        _ => refuse_read(
            command,
            format!("session '{}' can't be read", sanitize(name)),
            super::EXIT_INFRASTRUCTURE,
            None,
        ),
    }
}

/// Handle `koto session chain NAME [--json]`: the succession chain NAME
/// belongs to, oldest first, read through `koto_session_reader::chain` from
/// the chain's members' own files under the local sessions directory. It
/// never lists the directory and writes nothing. An unknown session exits
/// 4, one whose header can't be read exits 3, a bad name exits 2; every
/// printed chain, stops included, exits 0.
pub fn handle_chain(sessions_dir: &std::path::Path, name: &str, json: bool) -> Result<()> {
    use crate::session::hierarchy::sanitize;
    use koto_session_reader::chain::{holder_chain, ChainOptions};
    use koto_session_reader::source::LocalDirSource;

    if let Err(e) = ValidatedSessionId::new(name) {
        super::exit_with_error_code(
            serde_json::json!({ "error": e.to_string(), "command": "session chain" }),
            super::EXIT_CALLER_ERROR,
        );
    }
    let source = match LocalDirSource::new(sessions_dir) {
        Ok(source) => source,
        Err(e) => refuse_read(
            "session chain",
            format!("the session store can't be read: {e}"),
            super::EXIT_INFRASTRUCTURE,
            None,
        ),
    };
    let chain = match holder_chain(&source, &[name], ChainOptions::default()) {
        Ok(chain) => chain,
        Err(e) => refuse_name("session chain", name, &e),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&chain)?);
        return Ok(());
    }
    for stretch in &chain.stretches {
        for member in &stretch.members {
            let mut line = format!(
                "{}  {}",
                sanitize(&member.name),
                member.joined_by.map_or("-", |j| j.as_str())
            );
            if member.newest {
                line.push_str("  newest");
            }
            println!("{line}");
        }
        if let Some(stop) = stretch.stop {
            println!("stop: {}", stop.as_str());
        }
    }
    Ok(())
}

/// Handle `koto session list --pinned [--json]`: every session in the local
/// store holding a pin, readable or not, sorted by name, each with its pin
/// (or `pin_unreadable`), whether it is `running` or `finished`, and
/// `source: local`. A koto session whose log can't be read is
/// `unreadable`. No pins prints an empty list (`[]`, or `no pinned
/// sessions` as text) and exits 0.
///
/// It reads the local sessions directory directly, as the retention engine
/// does, and writes nothing. A malformed retention setting exits 2 and a
/// sessions directory that can't be listed exits 3.
///
/// Under the cloud backend each local pin is checked in the bucket (one
/// released on another host isn't listed, one the bucket holds is
/// `source: bucket`), and one listing of the workspace's prefix adds every
/// session pinned in the bucket that this host holds no pinned copy of, with
/// `source: bucket` and the `state` `unknown` when no copy is here to read
/// it from. When the bucket can't be listed, the local rows are printed
/// with `bucket_unchecked` (`{"pinned": [...], "bucket_unchecked":
/// {"error"}}` in JSON) and the command exits 3.
pub fn handle_list_pinned(backend: &Backend, json: bool) -> Result<()> {
    use crate::engine::types::SessionKind;
    use crate::session::hierarchy::{self, Graph, Judge, RetentionSettings};
    use crate::session::inventory::{inspect, SessionStatus, TemplateCache};
    use crate::session::pin::{BucketPin, PinFact};

    let fail = |error: String, code: i32| -> ! {
        super::exit_with_error_code(
            serde_json::json!({ "error": error, "command": "session list --pinned" }),
            code,
        )
    };
    let settings = RetentionSettings::load()
        .unwrap_or_else(|e| fail(format!("{e:#}"), super::EXIT_CALLER_ERROR));
    let base = backend.local_base_dir();
    let mut graph = Graph::scan(base).unwrap_or_else(|e| {
        fail(
            format!("the sessions directory can't be read, so no pin can be listed: {e:#}"),
            super::EXIT_INFRASTRUCTURE,
        )
    });
    crate::session::pin::reconcile(backend, &mut graph);
    let mut judge = Judge::new(&graph, settings, std::time::SystemTime::now());
    let mut cache = TemplateCache::new();
    // (name, pin, kind, source); `None` for the kind of a session this host
    // holds no copy of.
    let mut pinned: Vec<(String, PinFact, Option<SessionKind>, &'static str)> = graph
        .names()
        .filter_map(|n| {
            let facts = graph.facts(n)?;
            facts.pin.is_pinned().then(|| {
                (
                    n.to_string(),
                    facts.pin.clone(),
                    Some(facts.kind),
                    facts.pin_source(),
                )
            })
        })
        .collect();
    let mut unchecked: Option<crate::session::pin::BucketError> = None;
    if let Backend::Cloud(cloud) = backend {
        match cloud.bucket_pinned_sessions() {
            Ok(names) => {
                for name in names {
                    if pinned.iter().any(|(n, ..)| *n == name) {
                        continue;
                    }
                    match cloud.bucket_pin(&name, None) {
                        BucketPin::Pin(pin) if pin.is_pinned() => {
                            let kind = graph.facts(&name).map(|f| f.kind);
                            pinned.push((name, pin, kind, crate::session::pin::SOURCE_BUCKET));
                        }
                        BucketPin::Unchecked(e) => {
                            unchecked.get_or_insert(e);
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => unchecked = Some(e),
        }
    }
    pinned.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    for (name, pin, kind, source) in pinned {
        let state = match kind {
            Some(SessionKind::Ordinary) => match inspect(base, &name, &mut cache).status {
                SessionStatus::Running => "running",
                SessionStatus::Terminal | SessionStatus::Cancelled | SessionStatus::Replaced => {
                    "finished"
                }
                SessionStatus::Unreadable => "unreadable",
            },
            // An anchor or close record found pinned (it arrived by
            // import): running while the engine counts it alive.
            Some(SessionKind::Anchor | SessionKind::AnchorClose) => {
                if judge.is_alive(&name) {
                    "running"
                } else {
                    "finished"
                }
            }
            None => "unknown",
        };
        let shown = hierarchy::sanitize(&name);
        let mut row = serde_json::Map::new();
        row.insert("name".to_string(), serde_json::json!(shown));
        row.insert("state".to_string(), serde_json::json!(state));
        for (k, v) in hierarchy::pin_fields(&pin, source) {
            if k != "kept_by_pin" {
                row.insert(k, v);
            }
        }
        row.insert("source".to_string(), serde_json::json!(source));
        rows.push(serde_json::Value::Object(row));
        lines.push(format!(
            "{shown} ({state}): {}",
            hierarchy::pin_text(&pin).unwrap_or_default()
        ));
    }
    if let Some(error) = unchecked {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "pinned": rows,
                    "bucket_unchecked": {"error": error.as_str()},
                }))?
            );
        } else {
            for line in lines {
                println!("{line}");
            }
            println!(
                "bucket not checked for pins ({}); only this host's pins are listed",
                error.as_str()
            );
        }
        crate::exit::exit(super::EXIT_INFRASTRUCTURE);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if lines.is_empty() {
        println!("no pinned sessions");
    } else {
        for line in lines {
            println!("{line}");
        }
    }
    Ok(())
}

/// What an explicit removal (`koto session cleanup`, `koto cancel
/// --cleanup`) broke: every other live member of the removed session's
/// hierarchy, judged just before the removal.
pub(crate) struct LiveMembers {
    /// `{name, kind, observed}` for each live member other than the session
    /// itself. Empty when nothing else is alive, so the rule would not have
    /// kept the session for a live member.
    pub members: Vec<serde_json::Value>,
    /// Why the hierarchy couldn't be judged, when it couldn't; `members` is
    /// then empty and says nothing.
    pub error: Option<String>,
    /// What the continues relation would have kept the session for:
    /// `relation_keepers` and `relation_unreadable`
    /// (`hierarchy::relation_report_json`). Empty when nothing continuing
    /// it has standing.
    pub relation: serde_json::Map<String, serde_json::Value>,
    /// The same as text lines (`kept: continued by <keeper> (<standing>)
    /// via <path>`), for stderr.
    pub relation_lines: Vec<String>,
}

/// Judge `name`'s hierarchy in the local store `base` and list its other
/// live members, and what the continues relation would have kept it for
/// (with, under the cloud backend, the bucket's answer when nothing local
/// keeps it). Never fails: the removal goes ahead whatever this finds. A
/// malformed retention setting falls back to the defaults (it only moves
/// when an unobserved anchor idles out), with a warning.
pub(crate) fn live_members(
    backend: &dyn SessionBackend,
    base: &std::path::Path,
    name: &str,
) -> LiveMembers {
    use crate::session::hierarchy::{
        relation_report_json, relation_text, sanitize, Graph, Judge, RetentionSettings, Scope,
        Verdict,
    };

    let none = |error: Option<String>| LiveMembers {
        members: Vec::new(),
        error,
        relation: Default::default(),
        relation_lines: Vec::new(),
    };
    if ValidatedSessionId::new(name).is_err() {
        return none(None);
    }
    let settings = RetentionSettings::load().unwrap_or_else(|e| {
        eprintln!("warning: {e:#}; judging '{name}''s hierarchy with the default settings");
        let day = std::time::Duration::from_secs(86_400);
        RetentionSettings::from_durations(7 * day, 7 * day, 30 * day)
    });
    let graph = match Graph::scan(base) {
        Ok(graph) => graph,
        Err(e) => {
            return none(Some(format!(
                "the sessions directory can't be read, so the hierarchy wasn't judged: {e:#}"
            )))
        }
    };
    if !graph.contains(name) {
        return none(None);
    }
    let mut judge = Judge::new(&graph, settings, std::time::SystemTime::now());
    match judge.judge(name, &Scope::Whole) {
        Ok(j) => {
            let mut related =
                crate::session::continues_bucket::relation_at_removal(backend, &j, name);
            // The copies it holds are the caller's to report, with what else
            // the removal loses ([`question_holds`]).
            related.copies = Default::default();
            let members = match &j.verdict {
                Verdict::Keep { keepers, .. } => keepers
                    .iter()
                    .filter(|k| k.name != name && k.alive)
                    .map(|k| {
                        serde_json::json!({
                            "name": sanitize(&k.name),
                            "kind": k.kind.as_str(),
                            "observed": k.observed,
                        })
                    })
                    .collect(),
                Verdict::Release { .. } => Vec::new(),
            };
            LiveMembers {
                members,
                error: None,
                relation: relation_report_json(&related),
                relation_lines: relation_text(&related),
            }
        }
        Err(e) => none(Some(format!("{e:#}"))),
    }
}

/// Warn on stderr that removing `name` broke what `live` names.
pub(crate) fn warn_live_members(name: &str, live: &LiveMembers) {
    use crate::session::hierarchy::sanitize;
    if let Some(e) = &live.error {
        eprintln!("warning: removed '{}'; {}", sanitize(name), sanitize(e));
    }
    // What the continues relation would have kept it for, one line per
    // keeper, as every removal by rule prints it.
    for line in &live.relation_lines {
        eprintln!(
            "warning: removed '{}', which the retention rule would have {line}",
            sanitize(name)
        );
    }
    if live.members.is_empty() {
        return;
    }
    let names: Vec<String> = live
        .members
        .iter()
        .filter_map(|m| m["name"].as_str())
        .map(str::to_string)
        .collect();
    eprintln!(
        "warning: removed '{}', which the retention rule would have kept: still alive in its \
         hierarchy: {}",
        sanitize(name),
        names.join(", ")
    );
}

/// What an explicit removal of `name` would orphan: the questions it holds
/// something of (`crate::decisions::questions::holds_of`), and whatever
/// couldn't be read to tell. The questions are read from the local store
/// under `base` only. The copies of its children's items are too, except
/// under the cloud backend, which puts them in the bucket alone: there the
/// bucket is asked, in one listing, and its answer, which counts this
/// host's files as well, stands in place of the local one.
pub(crate) fn question_holds(
    backend: &dyn SessionBackend,
    base: &std::path::Path,
    name: &str,
) -> crate::decisions::questions::Orphans {
    let mut orphans = crate::decisions::questions::orphans(
        &Backend::Local(crate::session::local::LocalBackend::with_base_dir(
            base.to_path_buf(),
        )),
        name,
    );
    if let Some(held) = backend.as_cloud().and_then(|c| c.orphaned_at_removal(name)) {
        orphans.copies = held;
    }
    orphans
}

/// The `orphaned_questions` a forced removal prints: one object per
/// question, its identity and what the removed session held of it, with
/// `answer` (`<holder session id>/<answer decision id>`) for a
/// `person_answer`, and `by` (the later session of its run holding the
/// entry) and `raiser` for a `continued_answer` or `continued_pass_up`.
pub(crate) fn orphaned_json(holds: &[crate::decisions::questions::Hold]) -> serde_json::Value {
    use crate::session::hierarchy::sanitize;
    serde_json::Value::Array(
        holds
            .iter()
            .map(|h| {
                let mut v = serde_json::json!({
                    "question": sanitize(&h.identity),
                    "held": h.held.as_str(),
                });
                if let Some(a) = &h.answer {
                    v["answer"] = serde_json::json!(sanitize(a));
                }
                if let Some(by) = &h.by {
                    v["by"] = serde_json::json!(sanitize(by));
                    v["raiser"] = serde_json::json!(sanitize(&h.raiser));
                }
                v
            })
            .collect(),
    )
}

/// The `decisions_unreadable` a refusal and a forced removal print: each
/// thing that couldn't be read, sanitized.
pub(crate) fn unreadable_json(orphans: &crate::decisions::questions::Orphans) -> serde_json::Value {
    use crate::session::hierarchy::sanitize;
    serde_json::json!(orphans
        .unreadable
        .iter()
        .map(|u| sanitize(u))
        .collect::<Vec<_>>())
}

/// Why an explicit removal of a session holding `orphans` is refused: each
/// question, what the session holds of it and what removing it loses, then
/// what couldn't be read, joined for a message.
pub(crate) fn holds_reasons(orphans: &crate::decisions::questions::Orphans) -> String {
    use crate::session::hierarchy::sanitize;
    let mut each: Vec<String> = orphans
        .holds
        .iter()
        .map(|h| format!("it {} (removing it loses {})", h.describe(), h.held.loss()))
        .collect();
    if !orphans.unreadable.is_empty() {
        let shown: Vec<String> = orphans.unreadable.iter().map(|u| sanitize(u)).collect();
        each.push(format!(
            "decisions that could hold an open question, its answer or a pass-up can't be read, \
             so koto can't tell what removing it loses: {}",
            shown.join("; ")
        ));
    }
    if orphans.copies.keeps() {
        each.push(format!("it {}", orphans.copies.text()));
    }
    each.join("; ")
}

/// What a `holds_question` refusal of `name` tells the caller to do, ending
/// in `koto session cleanup <name> --force`. With holds: the way out
/// [`crate::decisions::questions::way_out`] names, and the inherit or
/// dismissal that settles a removed child's item, and the command that
/// delivers the copies it owes, then `alternative` (how
/// the command is introduced) and the command, after a sentence that
/// `--force` doesn't check what couldn't be read when something couldn't.
/// With nothing but decisions that couldn't be read there is nothing to
/// settle first, so it says only that `--force` removes the session without
/// the check, and gives the command.
pub(crate) fn holds_way_out(
    name: &str,
    orphans: &crate::decisions::questions::Orphans,
    alternative: &str,
) -> String {
    let command = format!(
        "koto session cleanup {} --force",
        crate::session::hierarchy::display_text(name)
    );
    let mut first = Vec::new();
    if !orphans.holds.is_empty() {
        first.push(crate::decisions::questions::way_out(&orphans.holds));
    }
    if let Some((inherit, dismiss)) = orphans.copies.settle_commands(name) {
        first.push(format!(
            "Take each removed child's item over with {inherit} or close it with {dismiss} first"
        ));
    }
    if let Some(command) = orphans.copies.owed.command() {
        first.push(format!("Deliver the copies it owes with {command} first"));
    }
    if first.is_empty() {
        return format!("--force removes the session without checking what it holds: {command}");
    }
    let holds = format!("{}, or {alternative} with: {command}", first.join(". "));
    if orphans.unreadable.is_empty() && orphans.copies.unreadable.is_empty() {
        holds
    } else {
        format!("--force removes the session without checking what couldn't be read. {holds}")
    }
}

/// The `holds_question` error body for session `name` holding `orphans`,
/// with `message`.
pub(crate) fn holds_error(
    name: &str,
    orphans: &crate::decisions::questions::Orphans,
    message: String,
) -> serde_json::Map<String, serde_json::Value> {
    use crate::session::hierarchy::{display_text, sanitize};
    let mut err = serde_json::Map::new();
    err.insert("code".into(), "holds_question".into());
    err.insert("message".into(), message.into());
    err.insert("session".into(), sanitize(name).into());
    err.insert("questions".into(), orphaned_json(&orphans.holds));
    if !orphans.unreadable.is_empty() {
        err.insert("decisions_unreadable".into(), unreadable_json(orphans));
    }
    err.extend(crate::session::hierarchy::held_copies_json(&orphans.copies));
    err.insert(
        "force_command".into(),
        format!("koto session cleanup {} --force", display_text(name)).into(),
    );
    err
}

/// Refuse an explicit removal of `name` that would orphan what `orphans`
/// holds, or whose decisions couldn't be read to tell: exit 2, code
/// `holds_question`, nothing removed. The message names each question,
/// what the session holds of it and what removing it loses, what couldn't
/// be read, and the one command that removes it anyway. A pinned session
/// is refused for its pin first, exactly as it was before questions were
/// kept.
pub(crate) fn refuse_holds(
    backend: &dyn SessionBackend,
    name: &str,
    orphans: &crate::decisions::questions::Orphans,
) -> ! {
    use crate::session::hierarchy::display_text;
    if let Some(refusal) = crate::session::pin::guard_removal(backend, name).refusal(name) {
        super::exit_with_error_code(refusal.to_json(), refusal.exit);
    }
    let message = format!(
        "session '{}' wasn't removed: {}. {}",
        display_text(name),
        holds_reasons(orphans),
        holds_way_out(name, orphans, "remove the session anyway")
    );
    super::exit_with_error_code(
        serde_json::json!({ "error": holds_error(name, orphans, message) }),
        2,
    );
}

/// Warn on stderr that a forced removal of `name` orphaned what `orphans`
/// holds.
pub(crate) fn warn_orphaned(name: &str, orphans: &crate::decisions::questions::Orphans) {
    use crate::session::hierarchy::sanitize;
    for h in &orphans.holds {
        eprintln!(
            "warning: removed '{}' with --force; it {}, and the removal lost {}",
            sanitize(name),
            h.describe(),
            h.held.loss()
        );
    }
    if !orphans.copies.orphaned.is_empty() {
        eprintln!(
            "warning: removed '{}' with --force; it {}, and no record of them is left",
            sanitize(name),
            crate::decisions::children::orphaned::orphaned_text(&orphans.copies.orphaned)
        );
    }
    if orphans.copies.owed.keeps() {
        eprintln!(
            "warning: removed '{}' with --force; it {}, and nothing was delivered",
            sanitize(name),
            orphans.copies.owed.clause()
        );
    }
}

/// Warn on stderr, before a forced removal of `name` starts, about each
/// thing `orphans` couldn't read: what it held there goes unchecked. Said
/// first, since a removal that fails partway never reaches the report.
pub(crate) fn warn_unreadable(name: &str, orphans: &crate::decisions::questions::Orphans) {
    use crate::session::hierarchy::sanitize;
    for u in orphans.unreadable.iter().chain(&orphans.copies.unreadable) {
        eprintln!(
            "warning: removing '{}' with --force without checking what it holds, since this \
             couldn't be read: {}",
            sanitize(name),
            sanitize(u)
        );
    }
}

/// Record a dispatched-by link to `dispatcher` in `session` after the
/// session was opened, warning on stderr instead of failing when it can't
/// be written: the session is already there, and `koto session link`
/// repairs a missing link. `dispatcher` was validated before the session
/// was opened.
pub(crate) fn record_dispatched_by(backend: &Backend, session: &str, dispatcher: &str) {
    record_dispatched_by_via(backend, session, dispatcher, "init");
}

/// Leave the pointer that lets `koto session reports` find `session` under
/// its dispatcher `dispatcher`, before the link is written. Local backend
/// only; a dispatcher with no dispatched directory here gets nothing, and
/// says nothing. Any failure is one warning on stderr: it never changes the
/// command's exit status or stdout, and the link is written as before.
fn record_report_pointer(backend: &Backend, session: &str, dispatcher: &str) {
    if !matches!(backend, Backend::Local(_)) {
        return;
    }
    let warn = |why: &dyn std::fmt::Display| {
        eprintln!(
            "warning: could not record '{session}' under '{dispatcher}' for session reports: {why}"
        );
    };
    let header = match backend.read_header(session) {
        Ok(header) => header,
        Err(e) => return warn(&e),
    };
    // A session from a koto that predates session ids carries none; there
    // is nothing a pointer could verify against.
    if header.session_id.is_empty() {
        return warn(&"its header records no session id");
    }
    if let Err(e) = crate::session::reports::write_pointer(
        backend.local_base_dir(),
        dispatcher,
        session,
        &header.session_id,
    ) {
        warn(&e);
    }
}

/// [`record_dispatched_by`], recording `via` as how the link was written
/// ([`crate::session::links::LinkBody::via`]).
pub(crate) fn record_dispatched_by_via(
    backend: &Backend,
    session: &str,
    dispatcher: &str,
    via: &str,
) {
    use crate::session::links::{self, LinkHints, LinkKind};
    record_report_pointer(backend, session, dispatcher);
    let hints = LinkHints::for_peer(backend, dispatcher);
    if let Err(e) = links::write_link_via(
        backend,
        session,
        LinkKind::DispatchedBy,
        dispatcher,
        &hints,
        Some(via),
    ) {
        eprintln!(
            "warning: could not record that '{session}' was dispatched by '{dispatcher}': {e}; \
             run `koto session link {session} --dispatched-by {dispatcher}` to record it"
        );
    }
}

/// Record the dispatched-by link a leg-bound session gets: `requested_by`,
/// the request's requester, when it passes the session-name rule and isn't
/// the session itself. Any other value writes nothing, silently: a
/// requester need not be a session. A write that fails warns on stderr.
pub(crate) fn record_requester_link(backend: &Backend, session: &str, requested_by: &str) {
    use crate::session::links::{validate_peer, LinkKind};
    if requested_by == session || validate_peer(LinkKind::DispatchedBy, requested_by).is_err() {
        return;
    }
    record_dispatched_by_via(backend, session, requested_by, "leg");
}

/// Import session `name` from the workspace at `from` into the current
/// directory, under the cloud backend, as `as_name` when given.
/// `trust_template` takes the compiled template from the bucket instead of
/// this machine's cache.
///
/// Prints one JSON object on success. A refusal or failure prints
/// `{"error": {"code": ..., "message": ...}}` and exits 2 for the codes a
/// caller acts on and 1 for the rest (see
/// [`crate::session::cloud::ImportErrorCode::exit_code`]).
/// The remote work, and the order that keeps the source untouched until
/// the end, is in [`CloudBackend::import_session`].
pub fn handle_import(
    backend: &Backend,
    name: &str,
    from: &str,
    as_name: Option<&str>,
    trust_template: bool,
) -> Result<()> {
    use crate::session::cloud::{ImportError, ImportErrorCode, ImportRequest};
    use anyhow::Context;

    let refuse = |err: ImportError| -> ! {
        super::exit_with_error_code(
            serde_json::json!({
                "error": {
                    "code": err.code.as_str(),
                    "message": err.message,
                }
            }),
            err.code.exit_code(),
        )
    };

    let cloud = match backend {
        Backend::Cloud(c) => c,
        Backend::Local(_) => refuse(ImportError::new(
            ImportErrorCode::RequiresCloud,
            "session import reads another workspace's copy in the bucket, which needs the \
             cloud backend (session.backend = \"cloud\")",
        )),
    };

    // Both names reach remote keys and a local path join, so they go
    // through the newtype before either.
    let name = ValidatedSessionId::new(name)?.into_inner();
    let target = match as_name {
        Some(n) => ValidatedSessionId::new(n)?.into_inner(),
        None => name.clone(),
    };

    let cwd = std::env::current_dir().context("the current directory could not be read")?;
    let anchor = std::fs::canonicalize(&cwd)
        .with_context(|| format!("cannot resolve the current directory {}", cwd.display()))?;

    // The importing agent session's anchor, which a held-by link whose
    // anchor isn't open here is rewritten to.
    let importer_anchor = crate::session::anchor::anchor_from_env();
    let request = ImportRequest {
        name: &name,
        target: &target,
        from: std::path::Path::new(from),
        anchor: &anchor,
        trust_template,
        explicit_as: as_name.is_some(),
        importer_anchor: importer_anchor.as_deref(),
    };
    let outcome = match cloud.import_session(&request) {
        Ok(outcome) => outcome,
        Err(err) => refuse(err),
    };

    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "name": outcome.name,
            "imported": true,
            "from": {
                "workspace": outcome.from_workspace,
                "session": outcome.from_session,
            },
            "keys": outcome.keys,
            "template": outcome.template.as_str(),
            "marked": true,
        }))?
    );
    Ok(())
}

/// Print the absolute session directory path.
pub fn handle_dir(backend: &dyn SessionBackend, name: &str) -> Result<()> {
    let dir = backend.session_dir(name);
    println!("{}", dir.display());
    Ok(())
}

/// Print all sessions as a JSON array.
///
/// Each row's `template_source_status` is checked here, one `stat` of its
/// recorded `template_source_dir` per printed row (the backend's `list()`
/// leaves it out), and gains a `note` field when its `exists` is
/// `false`, worded via `format_stale_template_source_note` and gated on
/// `backend.is_cloud()` -- softened for `CloudBackend` sessions, direct for
/// `LocalBackend`. Takes `&Backend` (the concrete enum) rather than `&dyn
/// SessionBackend` so it can call that inherent accessor, mirroring
/// `handle_resolve`'s existing `&Backend` parameter.
///
/// `execution_dir` keeps only sessions whose recorded execution directory is
/// that directory or lies under it (see
/// [`crate::cli::session_inventory::under_dir`]); it implies `with_state` and
/// wraps the rows as `{"sessions": [...], "excluded_remote_only": N}`, where N
/// counts the cloud backend's remote-only rows, which have no header to
/// match. `with_state` adds each row's `state`, `status`, `failure` and
/// `finished_at` from one inspection per session; the filter runs on the
/// header first, so only matching rows are inspected. `with_steps` (given
/// only with `execution_dir`) adds each non-anchor row's `steps`, read with
/// its state from one read of its log.
pub fn handle_list(
    backend: &Backend,
    execution_dir: Option<&str>,
    with_state: bool,
    with_steps: bool,
) -> Result<()> {
    let rows = list_rows(backend, execution_dir, with_state, with_steps)?;
    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}

/// Warn on stderr, one line each, of every session on this host that a
/// listing of `listed` leaves out because it can't be read, so a listing
/// never passes over one in silence. One that reads fine was left out for
/// another reason (`koto workflows` hides koto's own anchor sessions, and a
/// listing skips a symlinked directory), so it gets no line.
pub(super) fn warn_unread<'a>(base: &std::path::Path, listed: impl Iterator<Item = &'a str>) {
    let listed: std::collections::BTreeSet<&str> = listed.collect();
    for name in crate::session::hierarchy::session_names(base).unwrap_or_default() {
        if listed.contains(name.as_str()) {
            continue;
        }
        let state = base
            .join(&name)
            .join(crate::session::state_file_name(&name));
        if crate::engine::persistence::read_header(&state).is_err() {
            let cause = crate::session::path_index::unread_cause(base, &name);
            eprintln!("warning: {cause}, so it isn't listed");
        }
    }
}

/// The rows [`handle_list`] prints. Nothing goes to stdout; a session that
/// can't be read is warned of on stderr.
pub fn list_rows(
    backend: &Backend,
    execution_dir: Option<&str>,
    with_state: bool,
    with_steps: bool,
) -> Result<serde_json::Value> {
    use crate::cli::session_inventory::{
        inspect, inspect_with_steps, normalize_filter, under_dir, TemplateCache,
    };

    let mut sessions = backend.list()?;
    let base = backend.local_base_dir().to_path_buf();
    warn_unread(&base, sessions.iter().map(|s| s.id.as_str()));
    let remote_only = |id: &str| backend.is_cloud() && !base.join(id).is_dir();

    let mut excluded_remote_only = 0usize;
    if let Some(arg) = execution_dir {
        let filter = normalize_filter(arg);
        sessions.retain(|s| {
            if remote_only(&s.id) {
                excluded_remote_only += 1;
                return false;
            }
            s.execution_dir
                .as_deref()
                .is_some_and(|dir| under_dir(dir, &filter))
        });
    }
    let with_state = with_state || execution_dir.is_some();
    // The backend leaves this out of its walk; it is checked here, for the
    // rows this command prints and no others.
    for s in &mut sessions {
        s.template_source_status =
            crate::engine::template_source_status::check_template_source_path(
                s.template_source_dir.as_deref(),
            );
    }

    let mut rows = serde_json::to_value(&sessions)?;
    if let serde_json::Value::Array(rows) = &mut rows {
        let is_cloud = backend.is_cloud();
        let mut cache = TemplateCache::new();
        for row in rows.iter_mut() {
            if with_state {
                let id = row["id"].as_str().unwrap_or_default().to_string();
                if remote_only(&id) {
                    for key in ["state", "status", "failure", "finished_at"] {
                        row[key] = serde_json::Value::Null;
                    }
                } else {
                    // An anchor or its close session is bookkeeping, not a
                    // run, and has no steps.
                    let anchor = row.get("kind").is_some_and(|k| !k.is_null());
                    let seen = if with_steps && !anchor {
                        let (seen, steps) = inspect_with_steps(&base, &id, &mut cache);
                        row["steps"] = serde_json::to_value(steps)?;
                        seen
                    } else {
                        inspect(&base, &id, &mut cache)
                    };
                    row["state"] = serde_json::json!(seen.state);
                    row["status"] = serde_json::json!(seen.status);
                    row["failure"] = serde_json::json!(seen.failure);
                    row["finished_at"] = serde_json::json!(seen.finished_at);
                }
            }
            let exists_false = row
                .get("template_source_status")
                .and_then(|s| s.get("exists"))
                == Some(&serde_json::Value::Bool(false));
            if exists_false {
                if let Some(status) = row.get_mut("template_source_status") {
                    status["note"] = serde_json::json!(
                        crate::engine::template_source_status::format_stale_template_source_note(
                            is_cloud
                        )
                    );
                }
            }
        }
    }
    if execution_dir.is_some() {
        rows = serde_json::json!({
            "sessions": rows,
            "excluded_remote_only": excluded_remote_only,
        });
    }
    Ok(rows)
}

/// Whether `args` (the process's arguments after the program name) run
/// `koto session list` with `--steps`: their first two words, past a global
/// `--workspace` and its value, are `session list`, and `--steps` is among
/// the rest.
///
/// `parse_app` asks this before clap prints a usage error, because under
/// `--steps` a refusal must be one JSON object on stderr and clap only
/// renders text. `--workspace` is the one flag that goes before the verb,
/// so it is the only one skipped.
pub(super) fn names_list_steps(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    let mut words = Vec::new();
    let mut args = args.into_iter().map(|a| a.to_string_lossy().into_owned());
    while words.len() < 2 {
        let Some(arg) = args.next() else {
            return false;
        };
        if words.is_empty() && arg == "--workspace" {
            args.next();
            continue;
        }
        if words.is_empty() && arg.starts_with("--workspace=") {
            continue;
        }
        words.push(arg);
    }
    words == ["session", "list"] && args.any(|a| a == "--steps")
}

/// Refuse `koto session list --steps`: one JSON object on stderr naming the
/// error, nothing on stdout, and exit `code`.
pub(super) fn refuse_list_steps(error: &str, code: i32) -> ! {
    let body = serde_json::json!({ "error": error, "command": "session list" });
    crate::read_deadline::settle();
    eprintln!("{body}");
    crate::exit::exit(code);
}

/// Refuse a usage error clap found in `koto session list --steps`, exit 2.
/// The message is clap's first line, without its usage text; a `--steps`
/// given without `--execution-dir` is named as such.
pub(super) fn refuse_list_steps_usage(err: &clap::Error) -> ! {
    use clap::error::ErrorKind;
    let message = match err.kind() {
        ErrorKind::MissingRequiredArgument => {
            "--steps is valid only with --execution-dir".to_string()
        }
        _ => {
            let rendered = err.render().to_string();
            let first = rendered.lines().next().unwrap_or_default();
            first.strip_prefix("error: ").unwrap_or(first).to_string()
        }
    };
    refuse_list_steps(&message, super::EXIT_CALLER_ERROR)
}

/// Report the sessions the old-layout migration moved into quarantine
/// because their name was already taken at the flat level.
///
/// Reads the quarantine and writes nothing. Each row names the directory,
/// the session it held and the name it would come back under
/// (`recovered_as`), or why it can't (`skipped`).
pub fn handle_recover(backend: &Backend) -> Result<()> {
    let base = backend.local_base_dir().to_path_buf();
    let entries = recover::scan(&base);

    let mut rows = Vec::with_capacity(entries.len());
    let mut skipped = 0usize;
    for entry in &entries {
        let mut row = serde_json::json!({
            "repo_id": entry.repo_id,
            "session": entry.session_id,
            "path": entry.path.display().to_string(),
            "recovered_as": entry.proposed_id(),
        });
        match entry.proposed_id() {
            Some(_) => row["status"] = serde_json::json!("pending"),
            None => {
                skipped += 1;
                row["status"] = serde_json::json!("skipped");
                row["reason"] = serde_json::json!(
                    "no state file, or a name that would not be a valid session id"
                );
            }
        }
        rows.push(row);
    }

    let report = serde_json::json!({
        "quarantine_dir": recover::quarantine_root(&base).display().to_string(),
        "sessions": rows,
        "summary": {
            "total": entries.len(),
            "skipped": skipped,
        },
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Remove a session directory. Idempotent: succeeds even if the session doesn't exist.
pub fn handle_cleanup(backend: &dyn SessionBackend, name: &str) -> Result<()> {
    // Whether a session directory was there to remove. Cleanup is idempotent,
    // and on a name koto already removed itself the record is the answer
    // `koto status` gives, so it must stay.
    let had_session = backend.session_dir(name).is_dir();
    // The session to remove is the one here now. The reads below can pull the
    // bucket's log over it, and that may be another session's: one a replace
    // put under this name, say. Its copy in the bucket isn't this one's to
    // delete.
    let state_path = backend
        .session_dir(name)
        .join(crate::session::state_file_name(name));
    if let Ok(header) = crate::engine::persistence::read_header(&state_path) {
        crate::session::id_check::note_id(&state_path, &header.session_id);
    }
    // A session about to be removed stops its live background runner and
    // leaves any pool queue first (PRD R23); with no log left afterwards,
    // the events that would record it are dropped. A pinned session is
    // refused below and keeps both, so the pin is checked first.
    #[cfg(unix)]
    if had_session
        && crate::session::pin::guard_removal(backend, name)
            .refusal(name)
            .is_none()
    {
        if let Ok((_, events)) = backend.read_events(name) {
            let _ = super::stop_session_pool_work(backend, name, &events);
        }
    }
    // A finished child its parent hasn't collected yet is collected now,
    // while its log can still be read (DESIGN-parent-child-list.md,
    // Decision 4). When the parent can't be written the removal goes ahead,
    // and the uncollected record is what tells the parent's gate the child
    // finished and its result was lost.
    #[cfg(unix)]
    let lost_record = if had_session
        && crate::session::pin::guard_removal(backend, name)
            .refusal(name)
            .is_none()
    {
        collect_before_cleanup(backend, name)
    } else {
        false
    };
    // Through the pin guard: a pinned session is refused with exit 2 and
    // nothing removed, naming the pin and saying to unpin first.
    let removal = crate::session::pin::remove_guarded(backend, name);
    #[cfg(unix)]
    if lost_record && !matches!(removal, Ok(crate::session::pin::Removal::Removed)) {
        // The child is still there, so its parent can collect it.
        forget_uncollected_record(backend, name);
    }
    if let crate::session::pin::Removal::Kept(guard) = removal? {
        let refusal = guard
            .refusal(name)
            .expect("a guard that keeps has a refusal");
        super::exit_with_error_code(refusal.to_json(), refusal.exit);
    }
    // A person's removal leaves no finished record: one a crash left beside
    // the session (written just before a removal that never happened) must
    // not answer for it as removed by koto.
    #[cfg(unix)]
    if had_session {
        super::forget_finished_record(backend, name);
    }
    Ok(())
}

/// Run the parent's collection of `name` before cleanup removes it. Returns
/// true when the child is finished and uncollected and its parent couldn't
/// be written: then a warning naming the parent is on stderr and the
/// uncollected record is written (or a second warning says it couldn't be).
#[cfg(unix)]
fn collect_before_cleanup(backend: &dyn SessionBackend, name: &str) -> bool {
    use crate::cli::child_list::{collect_before_removal, RemovalCollection};
    use crate::session::uncollected;
    let RemovalCollection::Lost {
        parent,
        child,
        reason,
    } = collect_before_removal(backend, name)
    else {
        return false;
    };
    eprintln!(
        "warning: {name} finished but its parent {parent} couldn't record its result, \
         so the result is not collected; the parent will report it as lost: {reason}"
    );
    let session_dir = backend.session_dir(name);
    let Some(base) = crate::session::finished::base_of(&session_dir) else {
        return false;
    };
    let record = uncollected::UncollectedRecord {
        v: uncollected::RECORD_VERSION,
        name: name.to_string(),
        session_id: child.session_id,
        parent,
        task_name: child.task_name,
        removed_at: crate::engine::types::now_iso8601(),
    };
    if let Err(e) = uncollected::write(base, &record) {
        eprintln!("warning: could not write the uncollected record for {name}: {e:#}");
        return false;
    }
    true
}

/// Delete the uncollected record under `name`, after a removal that didn't
/// happen.
#[cfg(unix)]
fn forget_uncollected_record(backend: &dyn SessionBackend, name: &str) {
    let session_dir = backend.session_dir(name);
    if let Some(base) = crate::session::finished::base_of(&session_dir) {
        if let Err(e) = crate::session::uncollected::remove(base, name) {
            eprintln!("warning: could not remove the uncollected record for {name}: {e:#}");
        }
    }
}

/// Resolve a session version conflict by keeping either the local or
/// remote state. Under `CloudBackend`, a `--children` policy reconciles
/// the parent's direct children using the strict-prefix rule (default)
/// or an explicit side-selection.
///
/// `sync_status` and `machine_id` fields in the JSON response are
/// emitted only under `CloudBackend` per Decision 12 Q5 of the batch
/// child-spawning design — under `LocalBackend` those fields have no
/// meaningful value and are elided.
pub fn handle_resolve(
    backend: &Backend,
    name: &str,
    keep: &str,
    children: ChildrenPolicy,
) -> Result<()> {
    match keep {
        "local" | "remote" => {}
        other => anyhow::bail!(
            "invalid --keep value: '{}'. Must be 'local' or 'remote'.",
            other
        ),
    }

    let cloud = match backend {
        Backend::Cloud(c) => c,
        Backend::Local(_) => {
            anyhow::bail!("session resolve requires cloud backend (session.backend = \"cloud\")")
        }
    };

    // Push-parent-first ordering: parent reconciliation commits before
    // we touch any child. `resolve_conflict` runs the parent leg and
    // pushes to S3 first; only after that succeeds do we enumerate
    // children and apply the policy. This preserves Decision 12 Q6:
    // children never appear "ahead" of the parent log on S3.
    // The parent leg's time is reported: on a large session it is the one
    // that moves every object (koto#428).
    let started = std::time::Instant::now();
    if let Err(e) = cloud.resolve_conflict(name, keep) {
        // An object `--keep remote` couldn't fetch: nothing was written
        // here, and the conflict stays to settle once the bucket answers.
        if let Some(not_moved) = e.downcast_ref::<crate::session::ObjectsNotMoved>() {
            super::exit_with_error_code(
                serde_json::json!({
                    "error": format!(
                        "{} object(s) of session '{}' couldn't be fetched from the bucket, so \
                         this host's copy was left as it was; run the resolve again once the \
                         bucket answers",
                        not_moved.objects.len(),
                        not_moved.session
                    ),
                    "command": "session resolve",
                    "applied": false,
                    "session": not_moved.session,
                    "objects": not_moved.objects,
                }),
                super::EXIT_INFRASTRUCTURE,
            );
        }
        return Err(e);
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;

    let children_result = apply_children_policy(cloud, backend, name, children);

    let machine_id = crate::session::version::get_or_create_machine_id()?;
    let sync_status = parent_remote_presence_label(cloud, name);

    let response = serde_json::json!({
        "name": name,
        "keep": keep,
        "children_policy": children_policy_label(children),
        "sync_status": sync_status,
        "machine_id": machine_id,
        "elapsed_ms": elapsed_ms,
        "children": children_result,
    });

    println!("{}", serde_json::to_string_pretty(&response)?);

    // Return an error only if the `auto` policy hit at least one
    // true conflict — that's the case the design reserves for per-child
    // `koto session resolve <child>`. Errored children are reported in
    // the JSON body but do not abort (mirrors per-task spawn-error
    // accumulation elsewhere in the codebase).
    if children == ChildrenPolicy::Auto
        && children_result
            .iter()
            .any(|r| matches!(r.resolution, ChildResolution::Conflict))
    {
        anyhow::bail!(
            "one or more children are in conflict; run `koto session resolve <child>` on each \
             flagged child"
        );
    }

    Ok(())
}

/// Per-child row in the response body, pairing the child's name with
/// its reconciliation outcome. Kept a flat struct so the JSON shape is
/// `{"name": "...", "action": "...", "message": "..."}` rather than a
/// nested object.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChildResolutionRow {
    /// Child session name (fully-qualified `<parent>.<task>`).
    pub name: String,
    /// Flattened `ChildResolution` so the JSON is a single object.
    #[serde(flatten)]
    pub resolution: ChildResolution,
}

/// Enumerate the parent's direct children and apply `policy` to each.
///
/// Runs under `CloudBackend` only; the `handle_resolve` caller has
/// already verified that. Errors from the per-child call surface as
/// `ChildResolution::Errored` entries so siblings continue to process.
fn apply_children_policy(
    cloud: &CloudBackend,
    backend: &Backend,
    parent: &str,
    policy: ChildrenPolicy,
) -> Vec<ChildResolutionRow> {
    let policy_str = children_policy_label(policy);

    // Known v1 limitation: `Backend::list()` on CloudBackend merges
    // remote-only session IDs into the returned `Vec<SessionInfo>`, but
    // the placeholder entries it produces have an empty
    // `parent_workflow` (the remote state file isn't downloaded here).
    // That means the `filter` below drops any child that exists only
    // on S3 (e.g., initialized on another host that hasn't yet synced
    // back locally) because its parent_workflow cannot be recovered.
    // Running `session resolve --children` therefore reconciles only
    // children this host has already observed. A future revision
    // should either (a) HEAD the remote state header to populate
    // parent_workflow, or (b) add a dedicated `list_children(parent)`
    // on the backend so we can enumerate S3 prefixes directly.
    let sessions = match backend.list() {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "warning: session resolve: failed to enumerate children: {}",
                e
            );
            return Vec::new();
        }
    };

    sessions
        .into_iter()
        .filter(|s| s.parent_workflow.as_deref() == Some(parent))
        .map(|child| {
            let resolution = cloud.reconcile_child(&child.id, policy_str);
            ChildResolutionRow {
                name: child.id,
                resolution,
            }
        })
        .collect()
}

/// Map the `ChildrenPolicy` enum to the wire string accepted by
/// `CloudBackend::reconcile_child` and echoed in the JSON response.
fn children_policy_label(p: ChildrenPolicy) -> &'static str {
    match p {
        ChildrenPolicy::Auto => "auto",
        ChildrenPolicy::Skip => "skip",
        ChildrenPolicy::AcceptRemote => "accept-remote",
        ChildrenPolicy::AcceptLocal => "accept-local",
    }
}

/// Probe whether the parent's state file is visible on the remote
/// after reconciliation.
///
/// The returned label (`"fresh"` or `"local_only"`) describes only
/// whether a HEAD on the remote state object succeeded; it does NOT
/// compare bytes or versions. After `resolve_conflict` succeeds, local
/// and remote normally converge on the same content, so the expected
/// label is `"fresh"`. `"local_only"` surfaces the narrow case where
/// S3 was unreachable when the parent leg wrote locally, so the caller
/// doesn't mistake an offline push-back for a clean sync. Downstream
/// machinery that needs byte-level parity must perform its own
/// reconciliation — this label exists purely to flag a missing remote.
fn parent_remote_presence_label(cloud: &CloudBackend, name: &str) -> &'static str {
    if cloud.remote_state_exists(name) {
        "fresh"
    } else {
        "local_only"
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use crate::engine::template_source_status::{check_execution_anchor, ExecutionAnchorCheck};
    use crate::engine::types::EventPayload;
    use crate::session::cloud::test_support::{
        cloud_backend_at, header_of, seed_session, serve, state_key_suffix,
    };

    /// koto#310: on the cloud backend a directory change reported success
    /// and the next command's pull restored the old directory, because the
    /// header rewrite never left the machine. The remote copy has to carry
    /// the new directory, and the read `koto next` makes from there has to
    /// find it.
    #[test]
    fn a_cloud_execution_dir_change_pushes_the_new_dir_and_next_from_there_proceeds() {
        let sessions = tempfile::TempDir::new().unwrap();
        let old = tempfile::TempDir::new().unwrap();
        let new = tempfile::TempDir::new().unwrap();
        let old_anchor = std::fs::canonicalize(old.path()).unwrap();
        let new_anchor = std::fs::canonicalize(new.path()).unwrap();

        // The session as `koto init` left it: the same bytes locally and
        // remotely, anchored at the old directory.
        let seeded = seed_session(sessions.path(), "wf", Some(old_anchor.clone()));
        let endpoint = serve(vec![(state_key_suffix("wf"), seeded)]);
        let backend = Backend::Cloud(cloud_backend_at(sessions.path(), endpoint.url.clone()));

        let request = UpdateRequest {
            execution_dir: Some(new.path().to_str().unwrap()),
            ..Default::default()
        };
        handle_update(&backend, "wf", &request).unwrap();

        let pushed = endpoint
            .last_put(&state_key_suffix("wf"))
            .expect("the update pushed the state file");
        assert_eq!(
            header_of(&pushed).execution_dir,
            Some(new_anchor.clone()),
            "the last state push carries the new anchor"
        );

        // What `koto next` does first: a pulling read, then the anchor
        // check against the directory it runs in.
        let (header, events) = backend.read_events("wf").unwrap();
        assert_eq!(header.execution_dir, Some(new_anchor.clone()));
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::ExecutionDirChanged { from, to }
                if from.as_deref() == Some(old_anchor.as_path()) && *to == new_anchor
        )));
        assert_eq!(
            check_execution_anchor(header.execution_dir.as_deref(), new.path()),
            ExecutionAnchorCheck::Satisfied { anchor: new_anchor }
        );
    }
}
