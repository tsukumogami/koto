mod answer_place;
pub mod batch;
pub mod batch_error;
pub mod batch_view;
pub mod check_evaluator;
pub mod child_list;
pub mod context;
pub mod dashboard;
pub mod dashboard_data;
pub mod dashboard_render;
pub mod dashboard_state;
pub mod decider;
pub mod decider_answer;
pub mod decider_port;
pub mod decisions;
pub mod decisions_handoff;
pub mod decisions_lifecycle;
pub mod disputes;
pub mod init_child;
pub mod init_entry;
#[cfg(unix)]
pub mod init_supersede;
pub(crate) mod move_aside;
pub mod next;
pub mod next_types;
pub(crate) mod old_forms;
pub mod overrides;
pub mod owner;
#[cfg(unix)]
pub mod pool;
pub mod read_error;
pub mod request;
pub mod retry;
pub mod review;
#[cfg(unix)]
pub mod run_action;
pub mod session;
pub mod session_anchor;
pub mod session_chain;
pub mod session_floor;
pub mod session_index;
pub(crate) mod session_inventory;
pub mod session_mode;
pub mod session_path_index;
#[cfg(unix)]
pub(crate) mod session_prune;
// Unix only, like prune: it takes flocks and swaps two directories in one step.
#[cfg(unix)]
pub(crate) mod session_replace;
pub(crate) mod session_reports;
pub(crate) mod short_retention;
mod sink_check;
mod store_guard;
pub mod task_spawn_error;
pub mod trial;
pub mod validate_feed;
pub mod vars;
#[cfg(test)]
mod verb_walk;
pub mod wait;
pub mod workspace;
pub mod workspace_read;
mod write_contract;

pub use init_child::{init_child_from_parent, TemplateCompileCache};
pub use task_spawn_error::{SpawnErrorKind, TaskSpawnError};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::engine::variables::{check_value, VarError};
use crate::template::types::VariableDecl;

use crate::buildinfo;
use crate::cache::{compile_cached, sha256_hex};
use crate::discover::find_workflows_with_metadata;
use crate::engine::errors::EngineError;
use crate::engine::persistence::{derive_decisions, derive_machine_state, derive_state_from_log};
use crate::engine::types::{now_iso8601, Event, EventPayload, TerminalOutcome, WorkflowResult};
use crate::session::context::ContextStore;
use crate::session::local::LocalBackend;
use crate::session::{Backend, SessionBackend, SessionError};
use crate::template::types::CompiledTemplate;
use crate::template::types::ValidateTemplate;

/// Maximum payload size for --with-data (1 MB).
pub(super) const MAX_WITH_DATA_BYTES: usize = 1_048_576;

// Issue #14: thread-local stash for the retry outcome. `handle_next`
// writes this after intercepting a `retry_failed` submission so the
// response envelope can splice in per-child `retry_dispatched` and
// `retry_errored` sibling keys after the advance loop returns. A
// thread-local keeps the plumbing out of the advance-loop signatures
// without regressing the single-threaded invocation model.
thread_local! {
    #[allow(clippy::missing_docs_in_private_items)]
    static RETRY_OUTCOME: std::cell::RefCell<Option<crate::cli::retry::RetryOutcome>> =
        const { std::cell::RefCell::new(None) };
}

/// Maximum size of captured stdout/stderr from action execution (64 KB).
///
/// The runner enforces this bound while draining the child's pipes, so the
/// re-truncation below is a belt-and-braces check rather than the mechanism.
#[cfg(unix)]
use crate::action::MAX_ACTION_OUTPUT_BYTES;

/// Exit code space:
/// - 0: success
/// - 1: transient / retryable errors (gate_blocked, integration_unavailable, engine errors)
/// - 2: caller errors (invalid_submission, precondition_failed, terminal_state, etc.)
/// - 3: infrastructure / config errors (corrupted state, template hash mismatch, parse failures)
/// - 4: a read-only decisions command passed its `--deadline-secs` deadline
///   (`read_deadline`, [`crate::read_deadline::EXIT_READ_DEADLINE`])
///
/// `NextErrorCode::exit_code()` handles codes 1 and 2 for domain errors.
/// `exit_code_for_engine_error()` and this constant handle code 3.
pub(super) const EXIT_INFRASTRUCTURE: i32 = 3;

/// The caller must fix its input. Shared with the domain errors that already
/// exit 2 -- a malformed submission, an unmet precondition, an unknown workflow
/// -- and used by `context exists` for a key that is not a usable context key.
pub(super) const EXIT_CALLER_ERROR: i32 = 2;

#[derive(Parser)]
#[command(
    name = "koto",
    about = "Workflow orchestration engine for AI coding agents"
)]
pub struct App {
    /// Read a session in another workspace's part of the cloud bucket, in
    /// place and without importing it. Takes the workspace's id (its 16-hex
    /// prefix in the bucket) or its absolute path, and goes before the
    /// verb. Only `status`, `context get`, `context exists`, `context
    /// list`, `decisions list`, `decisions show` and `overrides list` accept
    /// it; every other verb refuses it.
    #[arg(long, value_name = "ID")]
    pub workspace: Option<String>,

    /// Write this host's copy only and send no request to the bucket: the
    /// write is kept here and listed as owed, and the next command without
    /// the flag pushes it. Goes before the verb, and only a verb that writes
    /// an existing session (or `koto init`) accepts it. Read from the command
    /// line only, never from a configuration file or the environment.
    #[arg(long)]
    pub offline: bool,

    /// Write a session whose header records a store other than the one this
    /// process resolved, on this host's copy only, with no request to either
    /// store: the write is listed as owed and the exception recorded in the
    /// session's log. Goes before the verb; `koto session prune` accepts it
    /// too. Read from the command line only, never from a configuration
    /// file or the environment.
    #[arg(long)]
    pub allow_store_mismatch: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// The runner of a background action. Only a tick starts it
    /// (DESIGN-host-resource-pools.md, "The runner").
    #[command(name = "__run-action", hide = true)]
    RunAction { session: String, run_id: String },

    /// Print version information
    Version {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// List the old command forms this host has run, and what ran each.
    ///
    /// Some forms still work but are due to be removed once nothing runs
    /// them: `init --supersede`, `--expect-state` and `--carry`, `session
    /// import`, `session link --adopted-by`, `session anchor correct` and
    /// `session chain`. Each run of one appends a line to
    /// `<koto root>/_old_forms.jsonl` naming the forms, the time, the koto
    /// version, the directory and what ran koto: the parent process's
    /// command line and whether it looks like a script, an agent's command
    /// or a person's. This prints each form with its count, its last run
    /// and its callers. Reads only; exits 3 when the file can't be read.
    #[command(name = "old-forms")]
    OldForms {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },

    /// Initialize a new workflow from a template
    Init {
        /// Workflow name
        name: String,

        /// Path to template file (mutually exclusive with --from-stdin)
        #[arg(long)]
        template: Option<String>,

        /// Read an inline workflow definition from standard input,
        /// strict-compile it into the session directory, and start the
        /// session in one invocation. Mutually exclusive with --template;
        /// rejects --allow-legacy-gates (the inline path is strict-only).
        #[arg(long)]
        from_stdin: bool,

        /// Permit legacy gate patterns (no gates.* routing) when compiling.
        /// Not allowed on the --from-stdin path, which is strict-only.
        #[arg(long)]
        allow_legacy_gates: bool,

        /// Set a template variable (repeatable). VALUE accepts letters,
        /// digits, and `. _ - / : @ +` plus spaces; shell metacharacters are
        /// rejected. Quote `{{KEY}}` in gate commands when a value may contain
        /// spaces.
        #[arg(long = "var", value_name = "KEY=VALUE")]
        vars: Vec<String>,

        /// Read template variables from a file holding a JSON list of
        /// ["KEY", "VALUE"] string pairs (at most 64 KiB, a regular file,
        /// not a symlink). A repeated key is refused as duplicate_var.
        /// Variables are validated before the name is looked up. Can't be
        /// combined with --var.
        #[arg(long, value_name = "PATH")]
        vars_file: Option<String>,

        /// If a finished (terminal or cancelled) session already has this
        /// name, remove it and start a fresh one, reporting the old
        /// session's result as `replaced_result`. A running session is
        /// refused with session_live unless --attach-live is also given.
        #[arg(long)]
        replace_terminal: bool,

        /// If a running session already has this name, attach to it
        /// instead of failing: its template file, origin record (worktree
        /// and session store) and any explicitly passed non-rebind
        /// variable must match, and its `rebind: true` variables are
        /// re-applied from this invocation. A finished session is refused
        /// with session_terminal unless --replace-terminal is also given.
        #[arg(long)]
        attach_live: bool,

        /// Attach the created, attached or replacement session to leg LEG
        /// of request REQ in the same step, with the checks `koto request
        /// attach` makes. A refusal is recorded on the leg.
        #[arg(long, value_name = "REQ:LEG")]
        koto_leg: Option<String>,

        /// Name of an existing parent workflow (creates a child workflow)
        #[arg(long)]
        parent: Option<String>,

        /// Human-readable description of the workflow's goal
        #[arg(long)]
        intent: Option<String>,

        /// Record that session NAME dispatched this one: a dispatched-by
        /// link in the new, attached or replacement session's own context,
        /// as `koto session link` writes. A name that fails the
        /// session-name rule, or is the session's own, exits 2 before
        /// anything is written.
        #[arg(long = "dispatched-by", value_name = "NAME")]
        dispatched_by: Option<String>,

        /// With --supersede, the session PRED this session takes over and
        /// continues: a continues relation in this session's own context,
        /// written before the command reports it. PRED is checked before
        /// anything is written: a name that fails the session-name rule or is
        /// this session's own, a name with no session, and an anchor or close
        /// record exit 2. Requires --supersede.
        #[arg(long = "continues", value_name = "PRED", requires = "supersede")]
        continues: Option<String>,

        /// Take PRED's work over: fence PRED, then open this session
        /// continuing it. The fence is a `session_superseded` event
        /// appended to PRED's own log under its append lock (waited for
        /// at most 10 seconds); from then on koto refuses every write to
        /// PRED (`koto next`, context writes, decisions, overrides,
        /// rewinds, cancels) with `session_superseded`, naming the newest
        /// session in the chain, while its reads keep working. Requires
        /// --continues; can't be used with --parent, --from-stdin,
        /// --attach-live, --replace-terminal or --koto-leg. Refusals exit
        /// 2 with nothing written: PRED already superseded by another
        /// session (`superseded_by=<name>`), `stale_state`, `self`,
        /// `cycle` and `session_exists`; a lock still held after 10
        /// seconds exits 3 `fence_unavailable`. Running the same command again finishes
        /// an interrupted run, or changes nothing.
        #[arg(long, requires = "continues")]
        supersede: bool,

        /// With --supersede, copy every context key starting with PREFIX
        /// (a plain string prefix, as `koto context list --prefix` takes
        /// it) from PRED into this session, skipping keys this session
        /// already holds with the same value. Repeatable. Keys under
        /// `koto/` are never carried. Once the carry is done the session
        /// holds `koto/superseded-carry-complete`, and a later run carries
        /// nothing. Under the cloud backend a carry that stops partway
        /// pushes the keys it wrote and refuses `carry_incomplete` with its
        /// `failure` class and key counts: exit 1 when running the command
        /// again can finish it (`unreachable`, `timeout`, `throttled`,
        /// `push_failed`), else exit 3 (`denied`, `invalid_source`,
        /// `write_failed`). A re-run reads only the keys still missing.
        #[arg(long = "carry", value_name = "PREFIX", requires = "supersede")]
        carry: Vec<String>,

        /// With --supersede, refuse with `stale_state` (exit 2, nothing
        /// written) unless PRED is in state STATE.
        #[arg(long = "expect-state", value_name = "STATE", requires = "supersede")]
        expect_state: Option<String>,

        /// Directory this session's commands run in (its execution
        /// anchor). Defaults to the directory `koto init` is run in,
        /// or to the parent session's anchor when `--parent` is given.
        /// Every later `koto next` must run there or beneath it.
        #[arg(long, value_name = "DIR")]
        execution_dir: Option<String>,

        /// Run this session's commands with the caller's whole
        /// environment, as koto did before it recorded one. Recorded in
        /// the session when it is created; no later command can set or
        /// clear it, so with --attach-live on an existing session it has
        /// no effect. Refused with --parent: a child takes its parent's
        /// record. Temporary: the next release removes it.
        #[arg(long)]
        legacy_environment: bool,
    },

    /// Get the current state directive for a workflow
    Next {
        /// Workflow name
        name: String,

        /// Submit evidence as JSON (validated against accepts schema)
        #[arg(long = "with-data")]
        with_data: Option<String>,

        /// Directed transition to a named state
        #[arg(long)]
        to: Option<String>,

        /// Keep the session after it reaches a terminal state (a failure terminal is always kept)
        #[arg(long)]
        no_cleanup: bool,

        /// Always include the details field in the response, regardless of visit count
        #[arg(long)]
        full: bool,

        /// Optional explanation for why this directed transition was made (only used with --to)
        #[arg(long)]
        rationale: Option<String>,

        /// Per-tick override for request_store.redelegation_cap. Applies only to
        /// this `koto next` invocation; subsequent ticks resolve the
        /// cap through the full 5-level cascade (CLI flag > env-var >
        /// project > user > built-in default).
        #[arg(long = "redelegation-cap")]
        redelegation_cap: Option<u32>,

        /// Dispatch epoch the writer is presenting (Issue 13 / PRD R43).
        /// Required for `--with-data` writes against a CHILD workflow's
        /// log: the koto CLI validates `presented == header.dispatch_epoch`
        /// before any persistence call and rejects mismatches with
        /// `EpochFenceViolation` (exit 65). Parent-workflow ticks
        /// (`koto next <coord_workflow>`) do NOT require the flag.
        #[arg(long = "dispatch-epoch")]
        dispatch_epoch: Option<u32>,

        /// Set NAME=VALUE for the gates and actions this tick starts, and no
        /// later tick's (repeatable). NAME is one of CARGO_BUILD_JOBS,
        /// CARGO_INCREMENTAL, RUSTUP_TOOLCHAIN, GOMAXPROCS (a positive whole
        /// number), GOTOOLCHAIN (a toolchain name, not a path),
        /// CARGO_TARGET_DIR or GOTMPDIR (each an absolute path to an existing
        /// directory you own and can write to).
        #[arg(long = "tick-env", value_name = "NAME=VALUE")]
        tick_env: Vec<String>,

        /// Put DIR first on PATH for the gates and actions this tick starts,
        /// and no later tick's. DIR must be under a directory the user
        /// config's command_env.tick_path_roots lists.
        #[arg(long = "tick-path", value_name = "DIR")]
        tick_path: Option<std::path::PathBuf>,

        /// Who let a `--to` past a gate that hasn't passed (the decision
        /// record's decider flags)
        #[command(flatten)]
        decider: decisions::DeciderArgs,
    },

    /// Cancel a workflow, preventing further advancement
    Cancel {
        /// Workflow name
        name: String,

        /// Also remove the session from disk after cancelling. Without
        /// this flag, cancel leaves the state file in place so the
        /// history stays auditable; the name cannot be reused for a
        /// fresh init until `koto session cleanup` runs. Leave it out for
        /// a batch child: once its session is gone, the parent reports it
        /// as missing and waits for it.
        #[arg(long)]
        cleanup: bool,
    },

    /// Roll back the workflow to the previous state
    Rewind {
        /// Workflow name
        name: String,

        /// Optional explanation for why this rewind was made
        #[arg(long)]
        rationale: Option<String>,
    },

    /// List all active workflows in the current directory
    Workflows {
        /// Show only root workflows (no parent)
        #[arg(long, group = "filter")]
        roots: bool,

        /// Show only children of the named workflow. A parent that
        /// registers its children lists those of its current epoch
        #[arg(long, group = "filter", value_name = "NAME")]
        children: Option<String>,

        /// With --children, list the children the parent registered in
        /// this epoch (0 before its first rewind) instead of the current one
        #[arg(long, requires = "children", value_name = "N")]
        epoch: Option<u64>,

        /// Show only orphaned workflows whose parent no longer exists
        #[arg(long, group = "filter")]
        orphaned: bool,

        /// Optional sub-command; when absent, list workflows (the default).
        #[command(subcommand)]
        action: Option<WorkflowsAction>,
    },

    /// Template management subcommands
    Template {
        #[command(subcommand)]
        subcommand: TemplateSubcommand,
    },

    /// Session management subcommands
    Session {
        #[command(subcommand)]
        subcommand: SessionCommand,
    },

    /// Content context management subcommands
    Context {
        #[command(subcommand)]
        subcommand: ContextCommand,
    },

    /// Show the current status of a workflow (read-only, no state changes)
    Status {
        /// Workflow name
        name: String,
    },

    /// Decision recording and retrieval
    Decisions {
        #[command(subcommand)]
        subcommand: DecisionsSubcommand,
    },

    /// Gate override recording and retrieval
    Overrides {
        #[command(subcommand)]
        subcommand: overrides::OverridesSubcommand,
    },

    /// The owner's machine key and the machines whose signed answers this
    /// machine trusts
    Owner {
        #[command(subcommand)]
        subcommand: OwnerSubcommand,
    },

    /// Declared waits: what a session is waiting for, and whether something
    /// is armed to wake it
    Wait {
        #[command(subcommand)]
        subcommand: wait::WaitCommand,
    },

    /// Finding dispute recording (moves nothing)
    Disputes {
        #[command(subcommand)]
        subcommand: disputes::DisputesSubcommand,
    },

    /// Document and code review event recording, as telemetry (moves nothing)
    Review {
        #[command(subcommand)]
        subcommand: review::ReviewSubcommand,
    },

    /// Configuration management subcommands
    Config {
        #[command(subcommand)]
        subcommand: ConfigCommand,
    },

    /// Host resource pools: who holds and who waits on each
    Pool {
        #[command(subcommand)]
        subcommand: PoolCommand,
    },

    /// Decider ledger report and promotion eligibility
    Decider {
        #[command(subcommand)]
        subcommand: decider::DeciderCommand,
    },

    /// Workspace-level reclaim and maintenance verbs
    Workspace {
        #[command(subcommand)]
        subcommand: WorkspaceCommand,
    },

    /// Request lifecycle verbs (create, bind, resolve, abandon, close)
    ///
    /// `--cli-contract` is declared here and marked global so it is
    /// accepted on every subcommand in the group from one definition.
    Request {
        #[command(flatten)]
        args: request::RequestGroupArgs,

        #[command(subcommand)]
        subcommand: request::RequestCommand,
    },

    /// Live terminal dashboard showing session hierarchy and state
    Dashboard(DashboardArgs),
}

/// Subverbs under `koto pool`.
#[derive(Subcommand)]
pub enum PoolCommand {
    /// List each pool the user config defines, with its holders and its
    /// waiters in queue order. Reads only: it takes no lock and changes no
    /// file. Exits 1 when a pool's config entry is invalid.
    Status {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

/// Subverbs under `koto workspace`.
#[derive(Subcommand)]
pub enum WorkspaceCommand {
    /// Reclaim a workspace tree rooted at a terminal session.
    ///
    /// Reads the root header, verifies the workflow reached a terminal
    /// state (`completed` or `abandoned`), walks descendants via
    /// `backend.list()` + parent filter, and removes the directories
    /// after operator confirmation. Symlinked roots are rejected via
    /// `lstat()` before any directory traversal.
    Prune {
        /// Root session id to prune (required).
        #[arg(long)]
        root: String,

        /// Print the descendant set and exit 0 without reclaiming.
        #[arg(long)]
        dry_run: bool,

        /// Skip the interactive confirmation prompt.
        #[arg(long)]
        yes: bool,

        /// With `--yes` under the cloud backend: remove even though
        /// `retention.keep` or `retention.idle_period` is under an hour.
        /// Without it that run refuses (exit 2) and removes nothing.
        #[arg(long = "confirm-short-retention")]
        confirm_short_retention: bool,

        /// DANGER: bypasses the terminal-state safety gate on the root.
        /// Without it, prune refuses a root that is not terminal; the
        /// descendants are removed whatever their state either way (the
        /// preview names any that are not terminal). Use only when you
        /// know the tree is abandoned (e.g., orphan from a crashed run
        /// that never reached terminal). A force-prune of a live tree
        /// corrupts any coordinator still holding a claim against it.
        /// Combined with `--yes`, this flag still triggers a second
        /// confirmation prompt requiring the literal string
        /// `force-prune` to proceed.
        #[arg(long)]
        force: bool,
    },
}

/// Arguments for the `koto dashboard` command.
#[derive(clap::Args)]
pub struct DashboardArgs {
    /// Show only sessions under this named workflow
    pub name: Option<String>,

    /// Print one tab-separated line per session and exit (no TUI)
    #[arg(long)]
    pub once: bool,

    /// Poll interval in milliseconds (default: 500)
    #[arg(long)]
    pub interval: Option<u64>,

    /// (--once) Filter to a single liveness state: needs-you-blocked,
    /// needs-you-failed, needs-you-stalled, active, idle, pending, done
    #[arg(long, value_name = "LIVENESS")]
    pub status: Option<String>,

    /// (--once) Show only sessions in the needs-you band (blocked/failed/stalled)
    #[arg(long)]
    pub needs_you: bool,

    /// (--once) Include the receded set (done + abandoned); default excludes it
    #[arg(long)]
    pub all: bool,

    /// Print one JSON object describing the named session -- facts, every
    /// context key with metadata, and bounded content previews -- and exit.
    /// Requires the positional session name; exclusive with the feed and
    /// TUI flags.
    #[arg(
        long,
        requires = "name",
        conflicts_with_all = ["once", "status", "needs_you", "all", "interval"]
    )]
    pub detail: bool,
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Print the value of a config key
    Get {
        /// Dotted key path (e.g., session.backend)
        key: String,
    },
    /// Set a config key to a value
    Set {
        /// Dotted key path (e.g., session.backend)
        key: String,
        /// Value to set
        value: String,
        /// Write to user config (~/.koto/config.toml, or $KOTO_HOME/config.toml)
        /// instead of project config
        #[arg(long)]
        user: bool,
    },
    /// Remove a config key
    Unset {
        /// Dotted key path (e.g., session.backend)
        key: String,
        /// Remove from user config (~/.koto/config.toml, or $KOTO_HOME/config.toml)
        /// instead of project config
        #[arg(long)]
        user: bool,
    },
    /// List resolved configuration
    List {
        /// Output as JSON instead of TOML
        #[arg(long)]
        json: bool,
    },
    /// Trust this directory's project config (.koto/config.toml) as it is
    /// now: print what it applies, then apply it from now on. Any later
    /// change to the file needs a new trust.
    Trust,
    /// Stop applying this directory's project config
    Untrust,
    /// Say whether koto will run the event sink, and if not, why: no sink
    /// installed, a sink refused (the path that failed a check, and which
    /// check), a sink accepted, or sending switched off with
    /// FLEET_EVENT_SINK=off. Runs the sender's own checks. Never runs the
    /// sink and writes nothing.
    Sink {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

/// How long `koto session replace` waits for a lock when `--wait` isn't given,
/// in seconds.
const REPLACE_WAIT_SECS: u64 = 10;

#[derive(Subcommand)]
pub enum SessionCommand {
    /// Start a child session under `--parent` that awaits agent dispatch.
    ///
    /// The spawning subagent calls `koto session start <name> --parent <p>
    /// --needs-agent` with the full `--role` / `--template` / `--inputs`
    /// companion set, which enqueues a dispatch request on the new child.
    /// A plain child session, with no dispatch request, is opened with
    /// `koto init <name> --parent <p>`.
    ///
    /// Companion-flag contract (enforced at parse time): --needs-agent
    /// requires --role, --template and --inputs.
    Start {
        /// Name of the new child session.
        name: String,

        /// Name of the parent workflow this session is a child of.
        /// Validated via [`ValidatedSessionId`] before any path op.
        #[arg(long)]
        parent: String,

        /// Mark this session as awaiting agent dispatch
        /// (writes `needs_agent = true` to the header). Required: a plain
        /// child session is opened with `koto init --parent`.
        #[arg(long = "needs-agent", required = true)]
        needs_agent: bool,

        /// Role identifier the assigning coordinator should match
        /// against. Required when `--needs-agent` is set.
        #[arg(long)]
        role: Option<String>,

        /// Template name to record in the header. Reuses the existing
        /// `template_name` field per Decision 1 line 222 (NOT a new
        /// field). Required when `--needs-agent` is set.
        #[arg(long)]
        template: Option<String>,

        /// JSON inputs blob passed to the agent at dispatch time.
        /// Required when `--needs-agent` is set.
        ///
        /// Rejects payloads larger than 1 MiB or with JSON nesting
        /// deeper than 128 levels (Security Considerations
        /// defense-in-depth #1).
        #[arg(long)]
        inputs: Option<String>,

        /// Coordinator id that owns this request. Defaults to the
        /// parent's recorded `coordinator_of_record`, falling back to
        /// the parent's session id when the parent is itself
        /// pre-request-store. Validated via [`ValidatedCoordId`] before write.
        #[arg(long = "coordinator-of-record")]
        coordinator_of_record: Option<String>,
    },

    /// Print the absolute session directory path
    ///
    /// With no name, print the koto root instead: `$KOTO_HOME` when set,
    /// else `~/.koto`. It builds no backend and writes nothing, so a test
    /// harness can check the root before running anything else. With
    /// `--json` it prints the root with the backend koto resolved, where that
    /// came from and, for the cloud backend, the bucket.
    Dir {
        /// Session name; omit it to print the koto root
        name: Option<String>,

        /// With no name: print `root`, `backend`, `backend_source`, `bucket`
        /// (cloud only), `backend_ignored` (when `KOTO_HOME` kept the run
        /// off a cloud backend another layer asked for), `home_id` (when the
        /// koto home has one koto can use) and `home_id_state` as JSON
        #[arg(long, conflicts_with = "name")]
        json: bool,
    },
    /// Give a copied koto home an id of its own
    ///
    /// For a person to run, on the copy, after a koto root was copied to
    /// another machine or its id file was damaged: koto says so when it
    /// happens and never runs this itself. Don't run it on a koto home that
    /// two machines share: each would take the other's id for a copy.
    ///
    /// Prints `old_home_id` (null when it couldn't be read) and `home_id` as
    /// JSON. Refused when the id file is in order or koto can't open it,
    /// unless `--replace` is given, and always when the home has no id yet:
    /// the next `koto init`, `koto next`, `koto rewind`, `koto session
    /// import` or question raised in it makes one. Questions already raised
    /// keep the id they were raised with, and so do the steps already in a
    /// session's log.
    NewHomeId {
        /// Also replace an id whose file is in order or can't be opened:
        /// for a copy koto can't notice, such as one made on the same
        /// machine. Use it only on the copy, never on the original: the
        /// original's questions would then read as raised in another home
        #[arg(long)]
        replace: bool,
    },
    /// List all sessions as JSON
    ///
    /// Each row carries the session's execution directory and session id.
    /// `--state` adds where each session stands (`state`, `state_title`,
    /// `status`, `failure`, `finished_at`), which reads every session's log.
    List {
        /// Only sessions whose execution directory is this directory or lies
        /// under it, compared by whole path components. Implies `--state`,
        /// and prints `{"sessions": [...], "excluded_remote_only": N}`.
        #[arg(long = "execution-dir", value_name = "DIR")]
        execution_dir: Option<String>,

        /// Add each session's state, the state's title (`state_title`, null
        /// without one), status (`running`, `terminal`, `cancelled` or
        /// `unreadable`), failure flag and the time of its last event.
        #[arg(long)]
        state: bool,

        /// With `--execution-dir`, add each session's `steps`: every state
        /// it entered, oldest first, with the time it entered each one, and
        /// whether its whole log could be read. Implies `--state`. Under
        /// this flag a refusal prints one JSON object on stderr: exit 2 for
        /// usage, 3 when the store can't be read.
        #[arg(long, requires = "execution_dir")]
        steps: bool,

        /// List only the pinned sessions, sorted by name, each with its pin
        /// (or `pin_unreadable`), whether it is running or finished, and
        /// where the pin was read; under the cloud backend, pins in the
        /// bucket too. Prints text unless `--json` is given.
        #[arg(long, conflicts_with_all = ["execution_dir", "state", "steps"])]
        pinned: bool,

        /// With `--pinned`, print JSON instead of text.
        #[arg(long, requires = "pinned")]
        json: bool,
    },
    /// Remove a session directory (idempotent).
    ///
    /// Removes the session even when the retention rule would keep it, and
    /// names every other live member of its hierarchy in `live_members`,
    /// and every later session continuing it that would have kept it in
    /// `relation_keepers`. A pin still refuses it.
    ///
    /// A session holding something an open question depends on (the open
    /// question itself, the answer in effect for one, or a pass-up its
    /// current addressee rests on) is refused with exit 2, code
    /// `holds_question`, and nothing removed, unless `--force` is passed.
    /// So is one holding a person's answer that reads `verified` on this
    /// host, whatever became of its question (held `person_answer`). So is
    /// a superseded run that a later session of its run holds the answer in
    /// effect for a question through, or a pass-up or carry an open
    /// question's addressee rests on, counting only because that session
    /// continues it (held `continued_answer` or `continued_pass_up`, with
    /// `by` naming the run member whose entry the hold rests on). That hold
    /// lifts once the question's raiser is removed; answering or passing the
    /// question again doesn't lift it. Prunes keep such a run the same way.
    /// So is one holding the only copy of a removed child's undecided
    /// question or need, listed in `orphaned_copies`: take each over with
    /// `koto decisions inherit` or close it with `koto decisions dismiss`.
    /// So is one that owes its parent a copy of one of its decisions, listed
    /// in `owed_copies`, or whose copies were never checked
    /// (`copies_unchecked`): run the `ensure_command` it gives.
    /// So is one whose own decisions can't be read, or that answered or
    /// passed up a question whose session is here but can't be read: the
    /// refusal lists them in `decisions_unreadable`.
    Cleanup {
        /// Session name
        name: String,

        /// Remove the session even when it holds an open question, its
        /// answer or a pass-up, or the only copy of a removed child's open
        /// item, or owes its parent a copy, or its decisions can't be read.
        /// Prints `orphaned_questions`, `orphaned_copies` and `owed_copies`
        /// (and `copies_unchecked`,
        /// `decisions_unreadable` and `copies_unreadable`) and warns on
        /// stderr for each. A pin still refuses it.
        #[arg(long)]
        force: bool,
    },
    /// Preview, then remove, finished sessions as a set.
    ///
    /// Without `--apply`, prints the sessions it would remove, the sessions
    /// it keeps with the rule that keeps each, and a plan token, and changes
    /// nothing but its stored plan. `--apply --plan <token>` removes only
    /// sessions that preview named, or nothing (exit 4) when it would now
    /// remove one the preview didn't name; one the rules now keep is skipped
    /// and listed. `--apply` without `--plan` removes the set it computes now,
    /// and needs `--execution-dir`, `--older-than` or `--all`.
    ///
    /// A session is kept when it is alive (rule a: running, unreadable, or an
    /// open anchor), its hierarchy is kept by the retention rule (h: a live
    /// member, the retention not yet passed, or something unreadable; see
    /// `koto session hierarchy`), its `chain/parent` context key is malformed
    /// (d), it is bound to a request leg still waiting (e), or, under the
    /// cloud backend, its remote copy may be newer (g). A session's name
    /// keeps nothing. A session a later session continues (`koto init
    /// --continues --supersede`, `koto session import`) is kept while that session, or one
    /// continuing it, is pinned, alive or within its own retention (r), with
    /// `kept_by_relation` and `relation_keepers` naming each keeper. A
    /// failed removal, or a sessions directory that can't be read, exits 3;
    /// a malformed retention setting exits 2.
    ///
    /// `--migrated-from <workspace-path>` (cloud backend only) previews and
    /// removes instead the migration markers `koto session import` left
    /// under that workspace's bucket prefix. A marker is removable only when
    /// its target is present, with a log that reads cleanly and begins with
    /// every event of the old copy's log, and then once no later session
    /// keeps the source through the continues relation (the copy, or a
    /// session after it, still running, pinned or inside its retention
    /// keeps it, reason `relation`); removal deletes everything under the
    /// old session's prefix, the marker last.
    /// `session.cloud.marker_retain_days` no longer decides removal: a run
    /// that sets it lists it under `ignored`.
    Prune {
        /// Only sessions whose execution directory is this directory or lies
        /// under it. Filters narrow the candidates only: a session outside
        /// the filter still counts as a member of its hierarchy.
        #[arg(long = "execution-dir", value_name = "DIR")]
        execution_dir: Option<String>,

        /// Only sessions that stopped at least this long ago, measured from
        /// the stop instant the retention engine reports for each: a whole
        /// number and a unit, `s`, `m`, `h` or `d` (for example `30d`).
        #[arg(long = "older-than", value_name = "AGE")]
        older_than: Option<String>,

        /// Every finished session. Required for `--apply` without `--plan`
        /// when no other filter is given.
        #[arg(long)]
        all: bool,

        /// Remove the sessions instead of previewing them.
        #[arg(long)]
        apply: bool,

        /// The token a preview printed; with `--apply`, remove exactly that
        /// preview's sessions.
        #[arg(long, value_name = "TOKEN")]
        plan: Option<String>,

        /// With `--apply` and no `--plan` under the cloud backend: remove even
        /// though `retention.keep` or `retention.idle_period` is under an hour
        /// and the selection is `--all`, `--execution-dir` alone, or an
        /// `--older-than` under an hour. Without it that apply refuses (exit
        /// 2) and removes nothing.
        #[arg(long = "confirm-short-retention", requires = "apply")]
        confirm_short_retention: bool,

        /// Remove migration markers, and the old copies beside them, under
        /// this source workspace's bucket prefix instead of finished local
        /// sessions. Cloud backend only. Takes none of `--execution-dir`,
        /// `--older-than` or `--all`.
        #[arg(long = "migrated-from", value_name = "WORKSPACE")]
        migrated_from: Option<String>,
    },
    /// Resolve a session version conflict
    Resolve {
        /// Session name
        name: String,
        /// Which version to keep: "local" or "remote"
        #[arg(long)]
        keep: String,
        /// Child reconciliation policy. Default `auto` applies the
        /// strict-prefix rule to each child state file: if one side is
        /// a byte-exact prefix of the other, the longer side wins; any
        /// other divergence is reported as a conflict requiring a
        /// per-child `koto session resolve`.
        #[arg(long, value_enum, default_value_t = ChildrenPolicy::Auto)]
        children: ChildrenPolicy,
    },
    /// Close a write window: push the session's deferred writes at once
    ///
    /// Under the cloud backend, a koto process run with `KOTO_WRITE_WINDOW`
    /// naming a session writes that session's local copy only, as a tick's
    /// commands do, and the bucket shows `batch-open.json` until this
    /// pushes the keys, the context manifest and the state file together.
    /// Exit 0 means the bucket holds every write the window made; it prints
    /// `{"name": ..., "flushed": true}` when this command pushed them and
    /// `false` when nothing was left to push. A failed push leaves the
    /// batch open: an unreachable bucket clears on a retry, and a `session
    /// conflict` needs `koto session resolve`. A no-op under the local
    /// backend.
    Flush {
        /// Session name
        name: String,
    },
    /// Change a session's settings: its intent, the directory its commands
    /// run in, or the command environment they run with.
    ///
    /// Each change is appended to the session's log as an event. Changing
    /// the directory (`--execution-dir`) is a setting, not a move: the
    /// session keeps its id, its name and its place in the bucket, and no
    /// later write from any directory is refused because of it. The
    /// directory must exist; the old one needn't, so a session whose
    /// directory was deleted is pointed at a new one from anywhere. A
    /// `background: true` run in flight refuses the change, and a tick in
    /// progress is waited for. Prints `{"name", "updated": true}`, with
    /// `execution_dir: {"from", "to", "changed"}` when the directory was
    /// given; `changed` is false when the session already had it.
    ///
    /// A directory change of a parent names, under `execution_dir.left`, its
    /// live children whose directory differs from the new one. With
    /// `--children` each of them is changed the same way, with its own event,
    /// and listed under `execution_dir.children` instead.
    ///
    /// `--refresh-environment` records the invoking shell's `PATH`, `HOME`
    /// and `XDG_CONFIG_HOME` as the session's command environment, the way
    /// `koto init` records them, for a session whose recorded values went
    /// stale. The pass list stays as it was. Prints `environment: {"changed",
    /// "dropped_path_entries", "unset"}`, `changed` naming the variables whose
    /// recorded value changed. A session created with `--legacy-environment`
    /// records none and is refused.
    #[command(group(
        clap::ArgGroup::new("change")
            .required(true)
            .multiple(true)
            .args(["intent", "execution_dir", "refresh_environment"])
    ))]
    Update {
        /// Session name
        name: String,
        /// Set the workflow's intent description
        #[arg(long)]
        intent: Option<String>,
        /// Set the directory every tick of the session runs its gates and
        /// actions in
        #[arg(long = "execution-dir", value_name = "DIR")]
        execution_dir: Option<String>,
        /// Re-record the command environment from this shell
        #[arg(long = "refresh-environment")]
        refresh_environment: bool,
        /// With --execution-dir: change the directory of the session's live
        /// children too
        #[arg(long, requires = "execution_dir")]
        children: bool,
    },
    /// Deprecated: use `koto session update --execution-dir`. Set the
    /// directory a session's commands run in.
    ///
    /// Does what `koto session update <NAME> --execution-dir <DIR>` does,
    /// with the same checks, and will be removed in a later release. It
    /// prints `{"name", "rebound", "from", "to"}`, `rebound` being false when
    /// the session already had the directory, and logs the change as an
    /// `execution_anchor_rebound` event. Each run prints one line on stderr
    /// naming the command to use instead.
    Rebind {
        /// Session name
        name: String,
        /// Directory to bind the session to. Defaults to the current
        /// working directory
        #[arg(long = "to")]
        to: Option<String>,
    },

    /// Record that another session dispatched this one, or that an anchor
    /// adopted it.
    ///
    /// With `--dispatched-by NAME`, writes a dispatched-by link,
    /// `koto/links/dispatched-by/<NAME>`, into SESSION's own context and
    /// nowhere else: the dispatcher is not written, and need not exist.
    /// Meant to be run by the session's own driver when a dispatch had no
    /// request leg to record it. A dispatcher name that fails the
    /// session-name rule, or names SESSION itself, exits 2 and writes
    /// nothing.
    ///
    /// With `--adopted-by ADOPTER`, SESSION must be an anchor: records that
    /// ADOPTER, an anchor in this workspace, adopted it. Writes the link
    /// `koto/links/adopted-by/<ADOPTER>` and makes ADOPTER the anchor's
    /// dispatcher (a `dispatcher_corrected` event with cause `adopted`,
    /// and the dispatched pointer under ADOPTER). A name that fails the
    /// session-name rule, names SESSION, or names no anchor, and a SESSION
    /// that isn't an anchor, exit 2 and write nothing.
    ///
    /// Recording a link the session already holds changes nothing and
    /// exits 0. Exactly one of `--dispatched-by` and `--adopted-by` is
    /// required.
    #[command(group(
        clap::ArgGroup::new("link_kind")
            .required(true)
            .args(["dispatched_by", "adopted_by"])
    ))]
    Link {
        /// The session to record the link in
        session: String,

        /// Name of the session that dispatched SESSION
        #[arg(long = "dispatched-by", value_name = "NAME")]
        dispatched_by: Option<String>,

        /// Name of the anchor that adopted SESSION, an anchor
        #[arg(long = "adopted-by", value_name = "ADOPTER")]
        adopted_by: Option<String>,
    },

    /// Pin a session so no removal by rule takes it.
    ///
    /// Records a pin holding REASON, the setter (the anchor `KOTO_ANCHOR`
    /// names, or none by hand) and the time in NAME's own context, with no
    /// event in its log. A pin keeps NAME only: the rest of its hierarchy is
    /// kept or released by the retention rule as before. Pinning a session
    /// that already holds a readable pin changes nothing and prints that
    /// pin. Refuses with exit 2, writing nothing, an invalid reason, a name
    /// with no session, an anchor or close record, and a session whose pin
    /// can't be read.
    ///
    /// Under the cloud backend the pin is written to the bucket as its own
    /// object, and only that; a write the bucket doesn't confirm exits 3
    /// and leaves no pin anywhere.
    Pin {
        /// The session to pin
        name: String,

        /// Why the session is kept: at most 500 characters, not blank, with
        /// no tab, newline or other control character
        #[arg(long)]
        reason: String,
    },

    /// Release a session's pin.
    ///
    /// Writes a release record into NAME, then removes its pin, with no
    /// event in its log. A session with no pin changes nothing and exits 0.
    /// A caller by hand (no `KOTO_ANCHOR`) may release; a caller under an
    /// anchor needs the `release-pin` authority its agent session was
    /// handed at its start, and is refused with exit 2 otherwise.
    ///
    /// Under the cloud backend the release record and the pin's removal are
    /// the bucket's objects, each checked; a failure exits 3 and leaves the
    /// pin in force.
    Unpin {
        /// The session to release
        name: String,

        /// Why the pin is released, recorded in the release record
        #[arg(long)]
        reason: Option<String>,
    },

    /// Show the hierarchy a session belongs to, and whether it is kept.
    ///
    /// A hierarchy is every session joined to NAME through links
    /// (dispatched-by, held-by, closes), koto lineage (`parent_workflow`)
    /// and `chain/parent`. It is kept while any member is alive: a koto
    /// session that runs or can't be read, or an anchor that hasn't closed.
    /// Once nothing is alive it is kept until `retention.keep` has passed
    /// since its release instant, the latest stop among its members.
    ///
    /// Prints kept or not, the keepers (an observed anchor past
    /// `retention.stale_after` is flagged stale, with the command that
    /// closes it by hand) or the release instant and when the retention
    /// passes, anything unreadable, every member with its kind, liveness,
    /// stop and the edge that joined it, and the three retention settings
    /// with their origins. A session holding a continues relation shows
    /// its `predecessor`, one a relation names shows its `successors`, and
    /// one the relation keeps shows `relation_keepers`; the relation joins
    /// no hierarchy, so none of these change the members. Reads the local
    /// sessions directory only and writes nothing.
    ///
    /// The one read that grows with the store is a light scan of every
    /// session: its header line, its `koto/` context listing and a check for
    /// its superseded-by marker, opened only where one exists; never its
    /// event log or its decision bodies. Whole logs and decisions are read
    /// only for the hierarchy's members and what judging them needs.
    ///
    /// A malformed retention setting exits 2 naming it; a
    /// sessions directory that can't be read exits 3.
    Hierarchy {
        /// The session whose hierarchy to show
        name: String,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },

    /// Print the succession chain a session belongs to, oldest first.
    ///
    /// Works from any member of the chain and reads only the chain's
    /// members: backward through each member's continues link, forward
    /// through each member's supersede marker, or the fence in its log when
    /// the marker is gone, else through the continued-by pointer its
    /// successor left beside it. It never lists the sessions directory and
    /// writes nothing. It builds no backend, so it never migrates the store, and it
    /// reads this host's local store only: under the cloud backend that is
    /// this host's local mirror, the directory `koto session dir --json`
    /// reports, and the bucket isn't asked.
    ///
    /// Text prints one line per member: its name, how it is joined to the
    /// member before it (`supersede`, `continues`, `replace`, or `-` for the oldest),
    /// and `newest` on the last. `--json` prints `{"v", "store",
    /// "stretches"}`; each stretch has `complete`, `stop` and `members`
    /// (`name`, `session_id`, `joined_by`, `newest`; a member read from the
    /// header's absorbed list adds `held_by`, `from` and `until`).
    ///
    /// `complete` is true only when nothing can lie beyond the newest member.
    /// `stop` says why a stretch isn't known to be complete: `broken_hop`
    /// (a record names a session that is missing, unreadable, already seen
    /// or carries another session id; two successor pointers, or one that
    /// doesn't verify), `hop_cap` (the walk took its limit of hops),
    /// `request_budget` (the read's object or byte limit), or
    /// `pointers_predate_record` (the newest member was created before the
    /// store's `.continued-by-since` stamp, or there is none, so a successor
    /// may be missing). The members reached before a stop are kept.
    ///
    /// Exit codes: 0 for every printed chain, stops included; 2 for a name
    /// that isn't a valid session name; 3 when the session can't be read;
    /// 4 when no such session exists.
    Chain {
        /// A session in the chain
        name: String,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },

    /// Show which session dispatched a session, as JSON.
    ///
    /// Prints `{"session", "via", "origin", "ties"}`. `ties` lists every
    /// session above it, now or earlier, oldest first. `origin.state` is
    /// `dispatched` (with `dispatcher` and `dispatcher_kind`, `anchor` or
    /// `workflow`), `none` (nothing named a dispatcher) or `unrecorded`
    /// (with `named`, a bounded preview of what was named, and `reason`).
    /// `dispatched` is a claim the starting environment made, not a proof.
    ///
    /// For an anchor, reads the origin its creating `anchor_started` event
    /// recorded, with its dispatched-by link: a named dispatcher with no
    /// link reads `unrecorded`, with the reason an `origin_unrecorded`
    /// event gives or `link not found`; `via` is the anchor. For a workflow session, a dispatched-by
    /// link of its own comes first (`dispatcher_kind: workflow`, `via:
    /// null`); otherwise the anchor its first held-by link names is read
    /// (`via` names it). Reads through the configured store backend and
    /// writes nothing, to the bucket included. Exits 0 for every state, 2
    /// for a malformed name or a name with no session, and 3 for any other
    /// read that fails.
    Origin {
        /// The workflow session or anchor to report on
        name: String,
    },

    /// List the sessions recorded as dispatched from a session.
    ///
    /// Reads only NAME's own files and the files of the sessions NAME's
    /// dispatch pointers name, from this host's local session store; it
    /// never lists the store, never changes a pointer and writes nothing. A
    /// pointer that doesn't verify against the named session's own header
    /// and its own dispatched-by link is counted as `unverified` and never
    /// listed.
    ///
    /// With `--json`, prints `{"v", "store", "session", "session_id",
    /// "state", "complete", "unverified", "reports"}`, each report with
    /// `name`, `session_id`, `at` and `via`, sorted by name. `state` is
    /// `recorded` or `predates_record` (a session created before dispatches
    /// were recorded, whose list is always empty); `complete` is true only
    /// for a recorded session with nothing unverified. A read cut short
    /// (over 1,000 pointers) adds `"stop": "request_budget"`. An empty list
    /// on a recorded session means none recorded. Without `--json`, prints
    /// one line per report: name, via and time.
    ///
    /// Exits 0 for every printed result, 2 for a malformed name, 3 when the
    /// session or the sessions directory can't be read, and 4 when no
    /// session has that name.
    Reports {
        /// The session whose dispatched sessions to list
        name: String,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },

    /// List the workflows an agent session ran, each with its state, its
    /// transitions and how far along it is.
    ///
    /// Starts from the anchor `koto session anchor open` made for the
    /// harness session id, follows its successor anchors, and lists the
    /// workflows they hold, ordered by when each was first held. With
    /// `--json`, one JSON object at `"v": 1`; without it, one
    /// tab-separated line per workflow: name, state, position (`3/5`, `3`
    /// or `?`) and `current`, `past` or `removed`, then `incomplete:` and a
    /// reason when the read is incomplete. Reads this host's session store
    /// and writes nothing.
    ///
    /// Exits 0 when it printed, the empty list included; 2 for a malformed
    /// or missing id or bad usage; 3 when the store or an anchor of the
    /// family can't be read; 4 when no anchor was opened for the id. Every
    /// refusal prints nothing on stdout and one JSON object on stderr.
    Workflows {
        /// The harness session id the agent session's anchor was opened
        /// for
        #[arg(long, value_name = "ID")]
        harness_session: Option<String>,

        /// Print one JSON object instead of a line per workflow
        #[arg(long)]
        json: bool,
    },

    /// Open, observe and close agent-session anchors.
    ///
    /// An anchor is the session koto keeps for one agent session, so that
    /// the sessions it opens or ticks can name it (`KOTO_ANCHOR`) and stay
    /// kept while it is alive. Anchors and their close sessions never show
    /// in `koto workflows`; `koto session list` shows them with their
    /// `kind`. Each verb prints `key=value` lines.
    Anchor {
        #[command(subcommand)]
        action: session_anchor::AnchorCommand,
    },

    /// Set and read whether an agent session is interactive now.
    ///
    /// Each anchor keeps, on this host only, a mode record (`auto` or
    /// `interactive`, its origin, who set it, a label and the time). `get`
    /// walks the session's chain and answers whether it is interactive now
    /// and why. Each verb prints one JSON object.
    Mode {
        #[command(subcommand)]
        action: session_mode::ModeCommand,
    },

    /// Whether a workflow session still needs a directory.
    ///
    /// PATH is needed while a workflow session anchored at it or under it
    /// (its execution directory, compared by whole path components after
    /// resolving symlinks) is running and no later member of its lineage
    /// (the sessions continuing it, theirs, and so on) is anchored outside
    /// it. Terminal and cancelled sessions don't need it, and a session
    /// anchored above PATH doesn't count. A session under PATH that can't
    /// be read, or whose continues relation can't be read, keeps it, and so
    /// does one whose log is missing a piece, until `koto next` on it has
    /// shown where.
    ///
    /// Exits 0 when PATH isn't needed, 1 when it is, printing one line of
    /// at most 200 bytes naming the session whose name sorts first and why,
    /// with how many need PATH, and 2 when it can't decide: PATH can't be
    /// resolved, the sessions directory can't be listed, or a session's
    /// directory or header can't be read. Reads this host's sessions
    /// directory only, under either backend, and writes nothing.
    ///
    /// A running session's line reads `has an unfinished run; release it
    /// with koto cancel <name>`.
    Needed {
        /// The directory to judge
        path: String,

        /// Say the path's owner has ended: a running session that is
        /// readable, and whose lineage was fully read, no longer keeps the
        /// path. Everything that can't be read still keeps it, with the
        /// same line. A workspace manager passes it once it has read every
        /// session mapped to the path as gone.
        #[arg(long)]
        owner_ended: bool,
    },

    /// Land the decision copies the sessions under a directory still owe,
    /// before `koto session needed` judges it.
    ///
    /// Walks the sessions `needed` reads for PATH, children before the
    /// sessions they report to. For each it retries the copies owed in
    /// `<koto root>/fleet/owed-copies/<session id>/`, then lists the
    /// receiving session's area once and writes the copies its records are
    /// missing. Copies go to the session responsible for it: the parent,
    /// or, when the parent is gone, the nearest live session up the chain.
    /// Nothing is written under a gone parent. A session from which no
    /// session can be reached gets one line on stderr and nothing written;
    /// `needed` keeps the path for its open items, its owed copies and a
    /// `.copies-unchecked` an earlier run left.
    ///
    /// Every copy is spooled first, put create-only, then taken off the
    /// spool. Before it reads any other session, the run leaves an empty
    /// `.copies-unchecked` in the directory of each session that holds a
    /// decision or whose decisions it can't list, and removes it once that
    /// session's copies are all in place or spooled; `needed` keeps the path
    /// while it is there. The run starts no put after 5 seconds
    /// (`RUN_DEADLINE`), and a request the bucket hasn't answered by then is
    /// cut off; what it didn't write or check stays owed. The sessions whose
    /// copies it hadn't finished checking are listed under `unread` on
    /// stdout and counted on stderr.
    /// Exits 0 when every copy it tried landed, 1 when something is still
    /// owed, couldn't be read, or the deadline stopped it, 2 when PATH or
    /// the sessions directory can't be read, and 3 when a session under PATH
    /// belongs to another session store. That run puts nothing and leaves
    /// the other store's sessions alone, but leaves `.copies-unchecked` in
    /// this store's sessions that hold decisions, so `needed` keeps the path
    /// for them. A second run puts nothing.
    Ensure {
        /// The directory whose sessions to walk
        path: String,

        /// Say the path's owner has ended, as `needed --owner-ended` does.
        /// The copy steps don't depend on it.
        #[arg(long)]
        owner_ended: bool,
    },

    /// Audit, declare or revoke the cloud bucket's name index.
    ///
    /// The bucket keeps one empty entry per session name and workspace
    /// prefix under `koto-names/`. `audit` backfills the entries older
    /// sessions lack and records the audit; `declare` then marks the index
    /// complete, so a lookup reads a name missing from it as absent instead
    /// of listing every prefix; `revoke` takes that back. Operator commands,
    /// cloud backend only: under the local backend each refuses, exit 2,
    /// with no request. Each prints what it will write or delete and asks
    /// `[y/N]` unless given `--yes`.
    Index {
        #[command(subcommand)]
        action: session_index::IndexCommand,
    },

    /// The bucket's minimum koto version: `show` prints it, `raise` sets
    /// it to at least a version this build meets, and `lower` brings it
    /// down from a host a mistaken floor locked out. Cloud backend only:
    /// under the local backend or `--offline` each refuses, exit 2, with no
    /// request. `raise` and `lower` print what they will write and ask
    /// `[y/N]` unless given `--yes`.
    Floor {
        #[command(subcommand)]
        action: session_floor::FloorCommand,
    },

    /// Build, or check, the index `koto session needed` reads.
    ///
    /// The path index lets `needed` read only the sessions that could be
    /// anchored under a path, not every session in the store. `rebuild`
    /// writes it; `status` says what it holds and whether `needed` would
    /// trust it.
    PathIndex {
        #[command(subcommand)]
        action: session_path_index::PathIndexCommand,
    },

    /// Import a session from another workspace's copy in the bucket.
    ///
    /// Reads session <NAME> as the workspace at --from pushed it to the
    /// configured bucket, and creates it here, named --as when given, as a
    /// new local session anchored in the current directory: the source's
    /// events plus a `session_imported` event, every context key, and the
    /// compiled template. The new session records the source as the session
    /// it continues (`koto/links/continues/<source>`), and a back-reference
    /// is written beside the source before the push; after the push a
    /// `migrated.json` marker joins it. The old copy stays as a read-only
    /// predecessor: every write on it refuses with `session_migrated`
    /// (exit 2), while `koto status`, `koto context get`, `exists`, `list`,
    /// `koto decisions list` and `koto overrides list` answer from its last
    /// pushed copy. A re-run on a copy whose relation names another session
    /// refuses with `relation_conflict` (exit 2).
    ///
    /// Import only a stopped source: no process may still be advancing the
    /// session, and its last write must have reached the remote. Stop the
    /// agent on the source host first; if a push from it failed, run
    /// `koto session resolve <name> --keep local` there before importing.
    ///
    /// The compiled template comes from this machine's own cache, by the
    /// hash the session recorded: run `koto template compile` on the
    /// session's template here first. --trust-template takes the copy the
    /// source pushed to the bucket instead, after checking its hash; pass
    /// it only when you trust everyone who can write the bucket, since the
    /// template holds every command the session runs. Requires the cloud
    /// backend.
    ///
    /// The output's `template` field says where the compiled template came
    /// from: `local-cache`, `bucket` (under --trust-template), or
    /// `unchanged` when a re-run found the session already built and took
    /// none. Running the same import again after `import_unmarked` writes
    /// only the marker.
    Import {
        /// Session name in the source workspace
        name: String,

        /// Absolute path of the source workspace, as it was on the host
        /// that created the session
        #[arg(long = "from", value_name = "WORKSPACE_PATH")]
        from: String,

        /// Name to give the session here, when its own name is taken
        #[arg(long = "as", value_name = "NEW_NAME")]
        as_name: Option<String>,

        /// Take the compiled template from the bucket rather than this
        /// machine's cache
        #[arg(long)]
        trust_template: bool,
    },

    /// Replace a session with a successor that carries its work: the
    /// successor takes the name OLD (or NEW, with --as) and a new session
    /// id, and the old session is sealed and kept as `OLD_r<k>`.
    ///
    /// OLD must stand alone: no running child, no parent, no request leg
    /// still waiting, no open question it raised or that waits on it, no
    /// wait in effect on it or by it, and no background run or pool wait.
    /// Every tie found is listed in one `replace_not_alone` refusal (exit
    /// 2) and nothing is written.
    ///
    /// The successor carries OLD's context keys, its decisions and the
    /// entries other sessions recorded aimed at it. Its log continues
    /// OLD's events, or with --restart starts fresh at the template's
    /// first state (or --template's) with OLD's log kept under
    /// `archive/<old id>/`. A run killed partway is finished by the next
    /// `koto session replace OLD` (`resumed: true`), and one that finds
    /// another run already replaced the same point exits 0 naming the
    /// `winner`.
    ///
    /// Under the cloud backend it also reads every child OLD's log registers
    /// from the bucket. One with no log there refuses as `child_missing`,
    /// since it may still be running on a host that couldn't upload it;
    /// --child-gone says it has stopped, for every missing session of that
    /// name.
    ///
    /// --from, --trust-template and --child-gone need the cloud backend, and
    /// refuse `replace_unsupported` under the local one.
    Replace {
        /// The session to replace
        old: String,

        /// Give the successor this name instead of OLD's
        #[arg(long = "as", value_name = "NEW")]
        as_name: Option<String>,

        /// Replace from another workspace's copy in the bucket (cloud
        /// backend only)
        #[arg(long = "from", value_name = "WORKSPACE_PATH")]
        from: Option<String>,

        /// Start the successor's log fresh at the template's first state
        #[arg(long)]
        restart: bool,

        /// With --restart, the template the successor starts from
        #[arg(long, value_name = "PATH", requires = "restart")]
        template: Option<std::path::PathBuf>,

        /// Take the compiled template from the bucket (cloud backend only)
        #[arg(long)]
        trust_template: bool,

        /// Say that this child, registered by OLD but missing from the
        /// bucket, has stopped. Check on the host that ran it first. Repeat
        /// it for each one (cloud backend only)
        #[arg(long, value_name = "NAME")]
        child_gone: Vec<String>,

        /// Refuse with `stale_state` unless OLD is at this state
        #[arg(long, value_name = "STATE")]
        expect_state: Option<String>,

        /// The successor's execution directory (default: the current one)
        #[arg(long, value_name = "DIR")]
        execution_dir: Option<std::path::PathBuf>,

        /// Seconds to wait for a lock OLD's own commands hold
        #[arg(long, value_name = "SECS", default_value_t = REPLACE_WAIT_SECS)]
        wait: u64,
    },

    /// List sessions the old-layout migration set aside because their name
    /// was already taken.
    ///
    /// Reports without touching anything. Each session is listed with the
    /// name it was set aside under; nothing is moved, deleted or written.
    Recover {},
}

/// Policy for reconciling a parent's children during `session resolve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ChildrenPolicy {
    /// Apply the strict-prefix rule per child (accept the longer side
    /// when one is a byte-prefix of the other), surface a conflict
    /// otherwise.
    Auto,
    /// Leave child state files untouched.
    Skip,
    /// Overwrite local child state with remote.
    #[clap(name = "accept-remote")]
    AcceptRemote,
    /// Overwrite remote child state with local.
    #[clap(name = "accept-local")]
    AcceptLocal,
}

#[derive(Subcommand)]
pub enum WorkflowsAction {
    /// Publish a Claude Code session's `/workflows` directory so koto sessions
    /// driven in that session render into it natively. Records the directory
    /// in the target session's context store, marked explicit so a later
    /// change of driving Claude Code session doesn't move it, and appends a
    /// `context_added` event for each key.
    Publish {
        /// Absolute path to the Claude Code session's `/workflows` directory.
        #[arg(long)]
        dir: String,

        /// koto session id whose context store records the location. When
        /// omitted, falls back to the `KOTO_WORKFLOWS_HOST_SESSION` env var.
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(Subcommand, Clone)]
pub enum ContextCommand {
    /// Store content under a key (reads from stdin or --from-file)
    Add {
        /// Session name
        session: String,
        /// Context key (hierarchical, e.g. "scope.md" or "research/r1/lead.md")
        key: String,
        /// Read content from file instead of stdin
        #[arg(long)]
        from_file: Option<String>,
    },
    /// Retrieve stored content (writes to stdout or --to-file)
    Get {
        /// Session name
        session: String,
        /// Context key
        key: String,
        /// Write content to file instead of stdout
        #[arg(long)]
        to_file: Option<String>,
    },
    /// Check if a key exists (exit 0 if present, 1 if not)
    Exists {
        /// Session name
        session: String,
        /// Context key
        key: String,
    },
    /// Remove a key and its content (idempotent: succeeds if already absent)
    Remove {
        /// Session name
        session: String,
        /// Context key
        key: String,
    },
    /// List all keys as a JSON array
    List {
        /// Session name
        session: String,
        /// Filter keys by prefix
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Print a key's write history as a JSON array, oldest first
    History {
        /// Session name
        session: String,
        /// Context key
        key: String,
    },
}

#[derive(Clone, Debug, PartialEq, clap::ValueEnum)]
pub enum ExportFormat {
    Mermaid,
    Html,
}

#[derive(clap::Args)]
pub struct ExportArgs {
    /// Path to template source (.md) or compiled template (.json)
    pub input: String,

    /// Output format
    #[arg(long, default_value = "mermaid", value_enum)]
    pub format: ExportFormat,

    /// Write output to file path (required for html format)
    #[arg(long)]
    pub output: Option<String>,

    /// Open generated file in default browser (html format only)
    #[arg(long)]
    pub open: bool,

    /// Verify existing file matches what would be generated
    #[arg(long)]
    pub check: bool,
}

/// Validate export flag combinations (R15).
///
/// Returns `Ok(())` if flags are compatible, or an error describing the
/// invalid combination.
fn validate_export_flags(args: &ExportArgs) -> std::result::Result<(), String> {
    if args.format == ExportFormat::Html && args.output.is_none() {
        return Err("--format html requires --output <path>".into());
    }
    if args.open && args.format != ExportFormat::Html {
        return Err("--open is only valid with --format html".into());
    }
    if args.open && args.check {
        return Err("--open and --check are mutually exclusive".into());
    }
    if args.check && args.output.is_none() {
        return Err("--check requires --output <path>".into());
    }
    Ok(())
}

/// Resolve a source argument to a CompiledTemplate.
///
/// Accepts either a `.md` source file (compiled via `compile_cached`) or a
/// `.json` pre-compiled template (loaded directly).
fn resolve_template(source: &str) -> anyhow::Result<CompiledTemplate> {
    let path = Path::new(source);
    match path.extension().and_then(|e| e.to_str()) {
        Some("json") => load_compiled_template(source),
        _ => {
            // Treat as markdown source: compile and load.
            let (cache_path, _hash) = compile_cached(path, false)?;
            let cache_path_str = cache_path.to_string_lossy().to_string();
            load_compiled_template(&cache_path_str)
        }
    }
}

#[derive(Subcommand)]
pub enum TemplateSubcommand {
    /// Compile a YAML template source to FormatVersion=1 JSON
    Compile {
        /// Path to the YAML template source
        source: String,
        /// Allow templates with gates that have no gates.* when-clause routing.
        ///
        /// This flag is transitory and will be removed once legacy templates
        /// have migrated to structured gate routing.
        // TODO: remove once shirabe work-on template migrates to gates.* routing
        #[arg(long)]
        allow_legacy_gates: bool,
    },

    /// Validate a compiled template JSON file
    Validate {
        /// Path to the compiled template JSON
        path: String,
    },

    /// Validate a JSONL session log against the session-feed spec
    ValidateFeed {
        /// Path to the JSONL session log file
        log_file: String,
    },

    /// Export a template as a visual diagram
    Export(ExportArgs),
}

#[derive(Subcommand)]
pub enum OwnerSubcommand {
    /// Show this machine's alias and public key (creating the key when
    /// there is none), or add, remove or list the machines whose signed
    /// answers it trusts. A change needs the owner's reply through
    /// --prompt.
    Trust(owner::TrustArgs),
}

#[derive(Subcommand)]
pub enum DecisionsSubcommand {
    /// Record a decision: `--kind` and `--outcome` write a write-once
    /// decision key; `--with-data` records the current state's choice as
    /// before
    Record {
        /// Session name
        name: String,
        /// Decision data as JSON (must include "choice" and "rationale" fields)
        #[arg(long = "with-data", conflicts_with = "kind")]
        with_data: Option<String>,
        #[command(flatten)]
        decision: decisions::RecordArgs,
    },
    /// List decisions: with no flag, the current state's choices as before;
    /// with `--format v1` or any filter, the session's decision keys
    List {
        /// Session name
        name: String,
        #[command(flatten)]
        filters: decisions::ListArgs,
        #[command(flatten)]
        deadline: crate::read_deadline::DeadlineArgs,
    },
    /// Show one decision, by session name and id, with its status
    Show {
        /// Session name
        name: String,
        /// Decision id
        id: String,
        #[command(flatten)]
        deadline: crate::read_deadline::DeadlineArgs,
    },
    /// Print a session's chain as koto would walk it now: each link and its
    /// kind, each supersede hop and whether it was confirmed, and the
    /// session's own supersede marker. Records nothing
    Chain {
        /// Session name
        name: String,
    },
    /// Give every reversal, answer and pass-up already in the bucket its
    /// pointer in the bucket's index of aimed records, then mark the index
    /// complete. Create-only; a second run writes nothing new
    BackfillAimedIndex,
    /// Write the decision copies a session's records are missing in the
    /// session responsible for it, after one listing of that session's
    /// area: records written before copies existed, or while no session
    /// was responsible. Create-only; a second run writes nothing
    BackfillCopies {
        /// Session name
        session: String,
    },
    /// Reverse a decision, by session name and id, recording the reversal
    /// in the session named by `--in` or its anchor
    Reverse {
        /// The original decision's session name
        name: String,
        /// The original decision's id
        id: String,
        #[command(flatten)]
        reversal: decisions::ReverseArgs,
    },
    /// Answer an escalation, by its session name and id, recording the
    /// answer in the session named by `--in`. Of the `answered` answers, only
    /// a person's is written in the question's own session: given there when
    /// that is an anchor, or by `--program`, a choice entered through a program
    /// and recorded in the raiser or its newest successor
    Answer {
        /// The question's session name
        name: String,
        /// The escalation's decision id
        id: String,
        #[command(flatten)]
        answer: decisions::AnswerArgs,
    },
    /// Pass a question up to a new recipient, by its session name and id,
    /// recording the pass-up in the session named by `--in`: the raiser or
    /// the session the question waits on now. The question keeps its
    /// identity, and nothing is written in any other session
    Readdress {
        /// The question's session name
        name: String,
        /// The escalation's decision id
        id: String,
        #[command(flatten)]
        readdress: decisions::ReaddressArgs,
    },
    /// Carry a question to a new holder in the raiser's fleet tree, by its
    /// session name and id, recording a `carried` entry in the session
    /// named by `--in`. Needs `--to` and `--reason`. Whether the writer may
    /// carry it is judged on read: the raiser, a session continuing it, or
    /// one on its dispatcher chain
    Carry {
        /// The question's session name
        name: String,
        /// The escalation's decision id
        id: String,
        #[command(flatten)]
        carry: decisions_lifecycle::CarryArgs,
    },
    /// Close a question that no longer needs an answer, by its session name
    /// and id, recording a `moot` entry with `--reason` (and the question
    /// replacing it, `--superseded-by`) in the session named by `--in`.
    /// It closes the question when written by the raiser, a session
    /// continuing it, or one on its dispatcher chain
    Moot {
        /// The question's session name
        name: String,
        /// The escalation's decision id
        id: String,
        #[command(flatten)]
        moot: decisions_lifecycle::MootArgs,
    },
    /// Take over a child's open question or need, by its identity
    /// (`<raiser's session id>/<decision id>`): raise it again in the
    /// session named by `--in`, with `adopted_from` and its history as
    /// printed, and close the original with a `moot` whose disposition is
    /// `inherited`. Allowed for the session responsible for the child once
    /// the child is no longer deciding (or with `--owner-ended`), and, once
    /// the child is gone, for another session holding a copy of the item
    /// while the responsible one holds none
    Inherit {
        /// The question's identity: `<raiser's session id>/<decision id>`
        identity: String,
        #[command(flatten)]
        inherit: decisions_handoff::InheritArgs,
    },
    /// Close a child's open question or need that needs no answer, by its
    /// identity, with a `moot` carrying `--disposition` (obsolete,
    /// duplicate, answered_elsewhere or invalid) and `--reason`, in the
    /// session named by `--in`. Allowed as `inherit` is
    Dismiss {
        /// The question's identity: `<raiser's session id>/<decision id>`
        identity: String,
        #[command(flatten)]
        dismiss: decisions_handoff::DismissArgs,
    },
    /// Settle a question on the owner's relayed intent, by its session name
    /// and id, recording a `settled-on-intent` entry with the owner's
    /// `--words` and `--source-link` in the session named by `--in`. It
    /// closes the question when written by the root of its fleet tree, and
    /// a verified person answer given later replaces it
    SettleOnIntent {
        /// The question's session name
        name: String,
        /// The escalation's decision id
        id: String,
        #[command(flatten)]
        intent: decisions_lifecycle::IntentArgs,
    },
    /// List open questions: in-effect escalations with a typed recipient
    /// that no answer has closed, from every session in the local store.
    /// `--person` lists the ones waiting on a person now; `--at` the ones
    /// raised at, waiting on, or raised below a session or anchor. Both
    /// together list the questions waiting on the person that were raised
    /// at the position or below it in the fleet tree, across every machine
    /// sharing the bucket, as `{v, items, unread}`. Takes at least one of
    /// the two. With both, `--gate` prints the owner gate's verdict
    /// instead, `{v, pass, open, closed, unknown, needs}`, and exits 1
    /// unless it passes. Records nothing
    #[command(group(
        clap::ArgGroup::new("open_by")
            .required(true)
            .multiple(true)
            .args(["person", "at"])
    ))]
    Open {
        /// The person's handle
        #[arg(long)]
        person: Option<String>,
        /// The session or anchor whose position to read
        #[arg(long, value_name = "SESSION_OR_ANCHOR")]
        at: Option<String>,
        /// Output format; `v1` is the only one
        #[arg(long)]
        format: Option<String>,
        /// Print the owner gate's verdict and exit 1 unless it passes;
        /// needs `--person` and `--at`
        #[arg(long, requires_all = ["person", "at"])]
        gate: bool,
        #[command(flatten)]
        deadline: crate::read_deadline::DeadlineArgs,
    },
    /// List the verified person answers of `--person` in effect in the
    /// chain of `--chain`: every session and anchor linked to it as
    /// `open --at` follows links, in either direction, with the sessions
    /// each continues. `--label` keeps the answers whose question carries
    /// exactly that label. Reads the local store only; records nothing
    Precedent {
        /// The person's handle
        #[arg(long, required = true)]
        person: String,
        /// The session or anchor whose chain to read
        #[arg(long, value_name = "SESSION_OR_ANCHOR", required = true)]
        chain: String,
        /// The question label to match, byte for byte
        #[arg(long)]
        label: Option<String>,
    },
    /// Print one question's history by its identity `<raiser's session
    /// id>/<decision id>`: the question as raised, where it stands, and
    /// every entry koto finds about it in causal order. Under the local
    /// backend it reads the local store only; under the cloud backend it
    /// may also ask the bucket. `unread` names what koto tried to read and
    /// couldn't, an index of aimed records that isn't marked complete and,
    /// under the local backend, a bucket it didn't ask. Records nothing
    History {
        /// The question's identity
        identity: String,
    },
    /// List every need raised in a session or in a session it continues,
    /// whatever became of it, as `{v, session, needs}`: each need's kind,
    /// options and state (open, settled, withdrawn, moot or
    /// settled-on-intent), with the option, meaning, decider and reading
    /// of an answer that settled it. Works for a session with or without a
    /// workflow. Reads the local store only; records nothing
    Raised {
        /// The session's name
        name: String,
        /// Output format; `v1` is the only one
        #[arg(long)]
        format: Option<String>,
    },
    /// List attempts to decide: judgments carrying a `result` subject, in
    /// one session's run (`--in`) or at and below a session or anchor
    /// (`--at`), each with the questions it is tied to and, for a
    /// provisional one, its review. Takes exactly one of `--in` and
    /// `--at`. Reads this machine's store only and records nothing
    #[command(group(clap::ArgGroup::new("attempts_by").required(true).args(["in_session", "at"])))]
    Attempts {
        #[command(flatten)]
        args: decisions::AttemptsArgs,
    },
    /// List and search the copies a session's children wrote into its
    /// reserved area (`ctx/koto/children/`). A copy is accepted only when
    /// the session's own children pointer for the child, or a delivery link
    /// koto wrote for it, names the session the copy came from; the rest
    /// are listed apart as unlinked, unread, unreadable,
    /// conflicting or invalid. The child's original is shown in place of
    /// the copy while the child exists. Records nothing
    Copies {
        #[command(flatten)]
        args: decisions::CopiesArgs,
    },
    /// Write or read a question's content: the write-once bytes a person is
    /// shown, in the raiser's `koto/packets/`
    Content {
        #[command(subcommand)]
        action: decisions::ContentAction,
    },
}

/// Read and validate a compiled template JSON file.
fn validate_compiled_template(path: &str) -> anyhow::Result<()> {
    let content =
        std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("failed to read file: {}", e))?;
    let template: CompiledTemplate =
        serde_json::from_str(&content).map_err(|e| anyhow::anyhow!("invalid JSON: {}", e))?;
    template
        .validate(true)
        .map_err(|e| anyhow::anyhow!("{}", e))
}

/// The root the decider ledger is written under (the koto root, `~/.koto`
/// unless `KOTO_HOME` moves it), or `None` when there is none, in which case
/// each ledger write warns.
pub(super) fn ledger_root() -> Option<PathBuf> {
    crate::koto_home::koto_home()
}

/// Why session `name`'s compiled template at `path`, as resolved from its
/// log, couldn't be read. An empty `path` is a recorded one koto doesn't use
/// ([`crate::engine::persistence::resolve_template_path_in_session`]), so
/// the reason names what the log records; otherwise it is `error`.
fn why_no_template(
    name: &str,
    events: &[Event],
    path: &str,
    error: impl std::fmt::Display,
) -> String {
    let recorded = events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path),
        _ => None,
    });
    match recorded {
        Some(recorded) if path.is_empty() && !recorded.is_empty() => format!(
            "session '{name}' records its compiled template at {recorded:?} in its log, which is \
             neither in the template cache nor the session's own copy, so koto doesn't use it. {}",
            crate::engine::persistence::TEMPLATE_ELSEWHERE
        ),
        _ => error.to_string(),
    }
}

/// Load a compiled template from a cache path.
fn load_compiled_template(path: &str) -> anyhow::Result<CompiledTemplate> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("failed to read template {}: {}", path, e))?;
    serde_json::from_str(&content)
        .map_err(|e| anyhow::anyhow!("failed to parse template {}: {}", path, e))
}

/// The exit code of a failed `koto context add` or `koto context remove`:
/// 2 for a key in the reserved `koto/` area, which the caller must not
/// name, or a session superseded since the command's own check, and 3 for
/// anything else.
fn context_write_exit_code(e: &anyhow::Error) -> i32 {
    if e.downcast_ref::<crate::session::links::ReservedKeyError>()
        .is_some()
        || crate::engine::persistence::session_superseded(e).is_some()
    {
        EXIT_CALLER_ERROR
    } else {
        EXIT_INFRASTRUCTURE
    }
}

/// Send the session records this process queued and hasn't sent yet to the
/// event sink, when one is installed. `main` registers this as its first
/// exit hook, so it runs last, after every other hook has journaled what it
/// had to: a command that exits with records still queued sends them on
/// its way out. It is the last of the flush points, not the only one;
/// `telemetry::flush` lists the others.
pub fn flush_session_records() {
    crate::telemetry::flush();
}

/// The `koto next --tick-env` and `--tick-path` flags as a checked
/// override, or why they're refused (koto#848). The roots come from the
/// user config file only.
fn tick_override_from_flags(
    tick_env: &[String],
    tick_path: Option<&Path>,
) -> std::result::Result<crate::engine::command_env::TickOverride, String> {
    use crate::engine::command_env as ce;
    let vars = ce::parse_tick_env(tick_env)?;
    let path_prepend = match tick_path {
        Some(dir) => {
            let config = crate::config::resolve::user_config_path();
            let roots = ce::tick_path_roots(config.as_deref())?;
            Some(ce::check_tick_path(dir, &roots)?)
        }
        None => None,
    };
    Ok(ce::TickOverride { path_prepend, vars })
}

/// Print a JSON error and exit with the given code.
fn exit_with_error(error: serde_json::Value) -> ! {
    exit_with_error_code(error, 1)
}

/// Print a JSON error and exit with a specific exit code.
pub(crate) fn exit_with_error_code(error: serde_json::Value, code: i32) -> ! {
    // A read with a deadline refuses only while the deadline hasn't
    // passed; past it the read-deadline error is the only output.
    crate::read_deadline::settle();
    // A write this command applied before it failed is still owed: the
    // push object says so in place of the error, exit 3. What only other
    // commands owe leaves the error as it is, with a line on stderr.
    write_contract::before_print(&error);
    // A replaced name this command couldn't follow to its live session is
    // the caller's to settle, exit 2, whatever text the command made of it.
    let (error, code) = with_follow_refusal(error, code);
    println!("{}", serde_json::to_string(&error).unwrap_or_default());
    write_contract::print_owed_line();
    crate::exit::exit(code);
}

/// `error`, with the fields of the follow refusal its text carries
/// ([`crate::session::cloud::FollowRefused`]) and exit 2, or as it is.
/// `koto next`'s error is an object: its `code` becomes the refusal's, and
/// the other fields go beside it at the top, as a superseded refusal's do.
fn with_follow_refusal(mut error: serde_json::Value, code: i32) -> (serde_json::Value, i32) {
    let printed = match &error["error"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Object(next) => next
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => return (error, code),
    };
    let Some(refused) = crate::session::cloud::follow_refusal_in(&printed) else {
        return (error, code);
    };
    let mut fields = refused.fields();
    if error["error"].is_object() {
        error["error"]["code"] = fields["code"].take();
        if let Some(f) = fields.as_object_mut() {
            f.remove("code");
        }
    }
    if let (Some(out), Some(fields)) = (error.as_object_mut(), fields.as_object()) {
        for (k, v) in fields {
            out.insert(k.clone(), v.clone());
        }
    }
    (error, EXIT_CALLER_ERROR)
}

/// Refuse, exit 2, before `command` reads or writes `session`, when under
/// the cloud backend koto can't tell which bucket copy is the session's own
/// (`session_unlocated`), or the check of its own copy fails; exit 3 with
/// `session_lookup_failed` when a session with no copy on this host couldn't
/// be looked for in the bucket ([`refuse_if_lookup_failed`]). A session that
/// records the prefix it was created under is read and written there from
/// any directory, so only an unlocated one refuses. The local backend never
/// refuses.
///
/// A `session_unlocated` refusal carries `code`, `session`, `reason` and
/// `locations` (the bucket prefixes the reason names) beside `error` and
/// `command`.
///
/// A located session whose continues relation still owes its
/// back-reference beside the predecessor (recorded under the local backend,
/// by an earlier build, or under another name) gets it now, before the
/// command writes or pushes anything ([`Backend::ensure_backref`]).
pub(super) fn refuse_if_unlocated(backend: &Backend, session: &str, command: &str) {
    if let Err(e) = backend.check_located(session) {
        refuse_unlocated(&e, command);
    }
    backend.ensure_backref(session);
}

/// [`refuse_if_unlocated`] for `koto session resolve`, with the same
/// refusals and exit codes, but a session homed under another directory's
/// prefix isn't pulled first ([`Backend::check_located_to_replace`]). The
/// pull would flush an open batch, and refuse on the very conflict the
/// resolve is run to settle.
fn refuse_if_unlocated_to_replace(backend: &Backend, session: &str, command: &str) {
    if let Err(e) = backend.check_located_to_replace(session) {
        refuse_unlocated(&e, command);
    }
    backend.ensure_backref(session);
}

/// Refuse, exit 2 with `{"error", "command"}`, before `command` writes
/// `session`, when the session was imported into another workspace: the
/// source is kept as a read-only predecessor, and the message names the
/// copy and its workspace. For the writes whose own path reaches the
/// bucket before any read would refuse (`koto session resolve`, `koto
/// session update`). Any other error of the check is left to the command,
/// which meets it as it did before.
fn refuse_if_migrated(backend: &Backend, session: &str, command: &str) {
    if let Err(e) = backend.check_not_migrated_to_write(session) {
        if e.is::<crate::session::SessionMigrated>() {
            exit_with_error_code(
                serde_json::json!({ "error": e.to_string(), "command": command }),
                EXIT_CALLER_ERROR,
            );
        }
    }
}

/// Print what a session update returned, or refuse as `command`: exit 3 for
/// a lookup that couldn't finish, exit 2 for a session koto can't locate.
/// Any other error returns.
fn finish_update(result: Result<serde_json::Value>, command: &str) -> Result<()> {
    match result {
        Ok(out) => {
            write_contract::emit_value(&out);
            Ok(())
        }
        Err(e) => {
            refuse_if_lookup_failed(&e, command);
            if e.downcast_ref::<crate::session::Unlocated>().is_some() {
                exit_with_error_code(
                    serde_json::json!({ "error": e.to_string(), "command": command }),
                    EXIT_CALLER_ERROR,
                );
            }
            Err(e)
        }
    }
}

/// Refuse `command`, exit 3, when `e` says koto couldn't finish looking for
/// a session with no copy on this host ([`crate::session::LookupFailed`]):
/// the bucket couldn't be reached, or a listing still failed once asked
/// again. The refusal carries `code: "session_lookup_failed"` and `session`
/// beside `error` and `command`, so a caller tells it from a name no
/// session has, which exits 2. It also carries `reason` (`timed_out`,
/// `unreachable` or `listing_failed`) and `index` (`declared`,
/// `undeclared` or `unknown`), so a caller can tell a slow bucket it may
/// ask again from one that refused, and see when declaring the bucket's
/// name index would let the lookup finish (koto#675), and `applied: false`:
/// nothing was created or changed. Any other error returns.
pub(super) fn refuse_if_lookup_failed(e: &anyhow::Error, command: &str) {
    if let Some(failed) = e.downcast_ref::<crate::session::LookupFailed>() {
        exit_with_error_code(
            write_contract::session_lookup_failed_object(failed, command),
            EXIT_INFRASTRUCTURE,
        );
    }
}

/// Whether `name` exists, for `command`, which creates a session under it
/// when it doesn't: a check that couldn't finish refuses with
/// `session_lookup_failed`, exit 3, creating nothing, rather than reading
/// as "absent" and putting a second session beside one the bucket may hold
/// (koto#667).
pub(super) fn exists_or_refuse(backend: &dyn SessionBackend, name: &str, command: &str) -> bool {
    match backend.exists_checked(name) {
        Ok(exists) => exists,
        Err(e) => {
            refuse_if_lookup_failed(&e, command);
            exit_with_error_code(
                serde_json::json!({"error": format!("{e:#}"), "command": command}),
                EXIT_INFRASTRUCTURE,
            );
        }
    }
}

/// Print [`refuse_if_unlocated`]'s refusal of `e` for `command`: exit 3
/// with `session_lookup_failed` when the lookup couldn't finish
/// ([`refuse_if_lookup_failed`]), exit 2 otherwise.
fn refuse_unlocated(e: &anyhow::Error, command: &str) -> ! {
    refuse_if_lookup_failed(e, command);
    let mut error = serde_json::json!({
        "error": e.to_string(),
        "command": command
    });
    if crate::session::cloud::follow_refused(e).is_some() {
        exit_with_error_code(error, EXIT_CALLER_ERROR);
    }
    if let Some(unlocated) = e.downcast_ref::<crate::session::Unlocated>() {
        error["code"] = "session_unlocated".into();
        error["session"] = unlocated.session.clone().into();
        error["reason"] = unlocated.reason.as_str().into();
        error["locations"] = unlocated.reason.locations().into();
    }
    exit_with_error_code(error, EXIT_CALLER_ERROR);
}

/// [`refuse_if_unlocated`] for a read verb a migrated source is served on
/// (`koto status`, `koto decisions list`, `koto overrides list`, and the
/// `context` reads `get`, `exists` and `list`): a session
/// this workspace's copy of was imported away on this host is answered
/// from the copy it left in the bucket
/// ([`workspace_read::serve_migrated_source`]) rather than refused. `Some`
/// with the command's result when it was served that way; `None` when the
/// command goes on to read the session as usual.
///
/// The migration marker is asked for before any owed back-reference goes
/// up ([`Backend::ensure_backref`]): a source whose marker only the bucket
/// holds (imported from another host) is served as it is, with no pointer
/// written for it and no confirmation recorded beside it.
fn locate_or_serve(
    backend: &Backend,
    session: &str,
    command: &str,
    read: impl FnOnce() -> Command,
) -> Option<Result<()>> {
    match backend.check_located(session) {
        Ok(()) => match backend.check_not_migrated(session) {
            Err(e) if e.is::<crate::session::SessionMigrated>() => {
                Some(workspace_read::serve_migrated_source(backend, read(), e))
            }
            _ => {
                backend.ensure_backref(session);
                None
            }
        },
        Err(e) if e.is::<crate::session::SessionMigrated>() => {
            Some(workspace_read::serve_migrated_source(backend, read(), e))
        }
        Err(e) => refuse_unlocated(&e, command),
    }
}

/// The message and fields of a `session_superseded` refusal of `session`,
/// or `None` when `session` isn't superseded. The message names the newest
/// session in its supersede chain, the one to continue in; the fields carry
/// the direct successor, the newest member and the fence's actor. A fence
/// marked `replaced` says the session was replaced rather than superseded.
fn superseded_refusal(
    backend: &dyn SessionBackend,
    session: &str,
) -> Option<(String, serde_json::Value)> {
    let superseded = crate::session::links::newest_member(backend, session)?;
    let how = if superseded.fence.replaced {
        "replaced"
    } else {
        "superseded"
    };
    // A replace seal names the successor's session id too: under the cloud
    // backend the successor carries the same name at another place, so the
    // name alone doesn't say which session to continue in.
    let id = if superseded.fence.is_replace_seal() {
        format!(
            " (session {}{})",
            superseded.fence.by_session_id,
            crate::engine::persistence::superseded_at(&superseded.fence)
        )
    } else {
        String::new()
    };
    let message = format!(
        "session '{session}' was {how} by '{}'{id} (session_superseded), so nothing \
         was written; continue in '{}'",
        superseded.fence.by, superseded.newest
    );
    let mut fields = crate::engine::persistence::superseded_fields(&superseded.fence);
    fields["newest"] = superseded.newest.into();
    Some((message, fields))
}

/// Refuse, exit 2 with code `session_superseded`, when `session` was
/// superseded, before `command` writes anything to it. The log append
/// refuses the same write on its own; checking first keeps a command that
/// writes a store or a file before it appends from writing that.
pub(super) fn refuse_if_superseded(backend: &dyn SessionBackend, session: &str, command: &str) {
    if let Some((message, fields)) = superseded_refusal(backend, session) {
        let mut body = serde_json::json!({
            "error": message,
            "command": command,
            "code": "session_superseded",
        });
        if let (Some(obj), Some(more)) = (body.as_object_mut(), fields.as_object()) {
            obj.extend(more.clone());
        }
        exit_with_error_code(body, EXIT_CALLER_ERROR);
    }
}

/// [`refuse_if_superseded`] for `koto next`, in the error shape `koto next`
/// prints: `{"error": {"code": "session_superseded", ...}, ...fields}`.
fn refuse_next_if_superseded(backend: &dyn SessionBackend, session: &str) {
    use crate::cli::next_types::{NextError, NextErrorCode};
    if let Some((message, fields)) = superseded_refusal(backend, session) {
        let err = NextError {
            code: NextErrorCode::SessionSuperseded,
            message,
            details: vec![],
        };
        let mut body = serde_json::json!({ "error": err });
        if let (Some(obj), Some(more)) = (body.as_object_mut(), fields.as_object()) {
            obj.extend(more.clone());
        }
        exit_with_error_code(body, err.code.exit_code());
    }
}

/// How long `koto next` waits to take its session's `tick.lock` shared
/// before it refuses with `concurrent_access`.
const TICK_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The wait a debug build reads from the environment in place of
/// [`TICK_LOCK_WAIT`], in milliseconds, so the binary's tests can hold the
/// lock past the bound without waiting 30 seconds. Release builds don't read
/// it, so it is not a setting.
#[cfg(all(not(test), debug_assertions))]
const TICK_WAIT_TEST_ENV: &str = "KOTO_TEST_TICK_WAIT_MS";

/// The bound [`hold_tick_lock`] waits within.
pub(super) fn tick_lock_wait() -> std::time::Duration {
    #[cfg(all(not(test), debug_assertions))]
    if let Some(ms) = std::env::var(TICK_WAIT_TEST_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    TICK_LOCK_WAIT
}

/// Whether the wake pass wrote to the tick's log, or may have. The tick then
/// has to read its log again, since the pass runs after its first read, and
/// has to answer for the write if it fails later.
///
/// The events it reports count. Its recoveries don't: one only rings the
/// requester again and writes to no log. A pass that failed counts, since a
/// batch appends its event before the steps that can fail it and an error
/// carries no count of what landed. It may have written nothing, and a tick
/// that fails after it then says `applied: true` for nothing. That is the
/// lesser harm: the caller is told to look before it repeats the command,
/// where the other answer would hide a write.
#[cfg(any(unix, test))]
fn wake_pass_may_have_written(
    pass: &anyhow::Result<crate::engine::wake::WakeEmissionOutcome>,
) -> bool {
    match pass {
        Ok(outcome) => outcome.events_emitted > 0,
        Err(_) => true,
    }
}

/// Take `name`'s `tick.lock` shared and hold it until this process exits,
/// the exit flush included, so a command that takes it exclusive (an
/// import's probe, a whole-binding move) waits for the tick to finish, and a
/// tick that starts while one holds it waits for that command. Past
/// [`tick_lock_wait`] the tick refuses with `concurrent_access`, having
/// written nothing.
///
/// The lock file is created in the session's directory when it is missing,
/// but the directory never is: a session with no local directory yet (a
/// cloud session the tick's first read pulls) takes no lock here, and is
/// offered it again once the read has created it. A lock that can't be
/// opened or taken for any other reason leaves the tick running as it did
/// before the lock existed. Taken once per process; later calls do nothing.
#[cfg(unix)]
fn hold_tick_lock(backend: &Backend, name: &str) {
    use crate::cli::next_types::{NextError, NextErrorCode};
    use std::os::unix::io::AsRawFd;
    static HELD: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

    if HELD.get().is_some() || crate::discover::validate_workflow_name(name).is_err() {
        return;
    }
    let dir = backend.session_dir(name);
    let path = dir.join(crate::session::TICK_LOCK_FILE);
    let wait = tick_lock_wait();
    let started = std::time::Instant::now();
    loop {
        let Ok(Some(file)) = crate::session::tick_lock::open(&dir) else {
            return;
        };
        match crate::engine::jsonl_append::lock_shared(file.as_raw_fd(), Some(wait), started) {
            Ok(()) => {}
            Err(e) if crate::engine::jsonl_append::lock_timeout(&e).is_some() => {
                let err = NextError {
                    code: NextErrorCode::ConcurrentAccess,
                    message: format!(
                        "session '{}' is held by another koto command (a move or an import of \
                         it), which still held {} after {} ms; nothing was written. Run \
                         `koto next {}` again once that command finishes",
                        name,
                        path.display(),
                        wait.as_millis(),
                        name,
                    ),
                    details: vec![],
                };
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }
            Err(_) => return,
        }
        // A same-host import can swap the directory while this waits: the
        // lock is then on the old copy's file. Take the one there now, in
        // what is left of the same wait.
        if crate::session::tick_lock::still_current(&file, &path) {
            let _ = HELD.set(file);
            return;
        }
    }
}

/// Parse the process's arguments as `App::parse` does, except that a usage
/// error under `koto session workflows` (an unknown flag, a flag with no
/// value) exits 2 with that verb's JSON error object on stderr instead of
/// clap's usage text, so every refusal of the verb reads the same. Help and
/// version requests, and every other command's usage errors, go to clap as
/// before.
pub fn parse_app() -> App {
    use clap::error::ErrorKind;
    let err = match App::try_parse() {
        Ok(app) => return app,
        Err(err) => err,
    };
    let help = matches!(
        err.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    if !help && session_chain::names_this_verb(std::env::args_os().skip(1)) {
        session_chain::refuse_usage(&err);
    }
    if !help && session::names_list_steps(std::env::args_os().skip(1)) {
        session::refuse_list_steps_usage(&err);
    }
    err.exit()
}

/// Report a command's failure on stderr and return its exit code: 2, with
/// the refusal's own text, for a write a superseded session's log refused
/// (`session_superseded`), and 1 with the error's text for anything else.
pub fn report_failure(e: &anyhow::Error) -> i32 {
    crate::read_deadline::settle();
    if let Some(unset) = cloud_bucket_unset(e) {
        println!(
            "{}",
            serde_json::to_string(&cloud_bucket_unset_json(unset)).unwrap_or_default()
        );
        return EXIT_INFRASTRUCTURE;
    }
    if let Some(refused) = crate::session::store_context::store_mismatch(e) {
        println!(
            "{}",
            serde_json::to_string(&refused.to_json()).unwrap_or_default()
        );
        return EXIT_INFRASTRUCTURE;
    }
    // A write this command applied and the bucket didn't confirm: the push
    // object, whatever error the command then met.
    if let Some(code) = write_contract::on_failure(e) {
        return code;
    }
    let code = report_own_error(e);
    write_contract::print_owed_line();
    code
}

/// [`report_failure`] for an error that stands as the command's answer.
fn report_own_error(e: &anyhow::Error) -> i32 {
    if let Some(refused) = crate::session::cloud::follow_refused(e) {
        eprintln!("{refused}");
        return EXIT_CALLER_ERROR;
    }
    match crate::engine::persistence::session_superseded(e) {
        Some(refused) => {
            eprintln!("{refused}");
            EXIT_CALLER_ERROR
        }
        None => {
            eprintln!("{e}");
            // A session imported elsewhere is the caller's to continue
            // where the message says, exit 2, whichever command met it.
            if is_session_migrated(e) {
                EXIT_CALLER_ERROR
            } else {
                1
            }
        }
    }
}

/// The [`crate::config::session_env::CloudBucketUnset`] refusal in `err`'s
/// chain of causes, if there is one.
fn cloud_bucket_unset(
    err: &anyhow::Error,
) -> Option<&crate::config::session_env::CloudBucketUnset> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<crate::config::session_env::CloudBucketUnset>())
}

/// The one JSON object a command prints on stdout, exit 3, when the cloud
/// backend is selected with no bucket: nothing was applied and no request
/// was made.
fn cloud_bucket_unset_json(
    unset: &crate::config::session_env::CloudBucketUnset,
) -> serde_json::Value {
    use crate::config::session_env::CloudBucketUnset;
    serde_json::json!({
        "error": unset.to_string(),
        "code": "cloud_bucket_unset",
        "applied": false,
        "setting": CloudBucketUnset::SETTING,
        "variable": CloudBucketUnset::VARIABLE,
    })
}

/// Whether `err` is a [`crate::session::SessionMigrated`] refusal, at its
/// top or anywhere in its chain of causes.
fn is_session_migrated(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<crate::session::SessionMigrated>())
}

/// Determine the exit code for an engine error by downcasting to EngineError.
///
/// Delegates the per-variant mapping to [`EngineError::exit_code`] so the
/// CLI surface and the engine layer stay in sync. A session imported
/// elsewhere ([`crate::session::SessionMigrated`]) is a caller error, exit
/// 2. Falls back to exit code 1 when the underlying error is neither.
pub(super) fn exit_code_for_engine_error(err: &anyhow::Error) -> i32 {
    match err.downcast_ref::<EngineError>() {
        Some(e) => e.exit_code(),
        None if is_session_migrated(err) => EXIT_CALLER_ERROR,
        None => 1,
    }
}

/// Construct the session backend based on configuration.
///
/// Reads `session.backend` from the merged config and dispatches:
/// - `"local"` -> `LocalBackend` (default)
/// - `"cloud"` without the `cloud` feature -> error with install hint
/// - `"cloud"` with the `cloud` feature -> stub (CloudBackend not yet implemented)
/// - anything else -> error
///
/// When `KOTO_SESSIONS_BASE` is set, the local backend stores sessions directly
/// under that directory (bypassing repo-id hashing). This is intended for
/// integration tests that need to control the storage location.
fn build_backend() -> Result<Backend> {
    let config = crate::config::resolve::load_config()?;
    // An unusable KOTO_SESSION_* value, a half-set koto credential pair, or a
    // project file choosing where that pair is sent: refused here, before any
    // session is opened or any request made (DESIGN-koto-cloud-session-config).
    crate::config::session_env::check(&config)?;
    warn_koto_home_backend_ignored(&config);
    // The store guard compares this with each session's header before a
    // write (crate::session::store_context).
    crate::session::store_context::set_resolved(
        crate::session::store_context::StoreRef::of_config(&config),
    );

    match config.session.backend.as_str() {
        "local" => {
            let backend = Backend::Local(build_local_backend()?);
            // A write `--allow-store-mismatch` lets through to a cloud
            // session's copy here answers for it (write_contract).
            write_contract::begin_write(&backend)?;
            Ok(backend)
        }
        "cloud" => {
            let working_dir = std::env::current_dir()?;
            let cloud_backend =
                crate::session::cloud::CloudBackend::new(&working_dir, &config.session.cloud)?;
            let backend = Backend::Cloud(cloud_backend);
            // The fleet tree's ensure step: this host's store migration
            // once, then every owed children pointer, before the command
            // runs. Raise and pass-up skip it and refuse on an owed
            // pointer instead.
            // Not under `--offline` or `--allow-store-mismatch`, which send
            // no request.
            if !crate::session::store_context::offline() {
                crate::session::fleet::ensure(&backend);
            }
            // Push what an earlier command left owed of the session this
            // one writes, before it writes (write_contract).
            write_contract::begin_write(&backend)?;
            Ok(backend)
        }
        other => {
            anyhow::bail!("unknown backend: {other}")
        }
    }
}

/// What `koto session dir --json` prints: the koto root, the backend the
/// config resolved and where that came from, the sessions directory that
/// backend keeps on this host, the home wake file with its format and kinds,
/// the bucket for the cloud backend, the setting `KOTO_HOME` ignored, if
/// any, and the home's id. Built from the loaded config, the environment and
/// the id's file alone: no backend, no request, nothing written.
fn session_dir_report(
    root: &std::path::Path,
    config: &crate::config::KotoConfig,
) -> serde_json::Value {
    use crate::config::session_env::Origin;
    let source = match config.session_env.origin("session.backend") {
        Origin::User => "user-config",
        Origin::Project => "project-config",
        Origin::Env(_) => "env",
        Origin::Default | Origin::Unset => "default",
    };
    let mut out = serde_json::json!({
        "root": root.display().to_string(),
        "backend": config.session.backend,
        "backend_source": source,
    });
    // The same rule koto's backends and a program reading the store use.
    let kind = if config.session.backend == "cloud" {
        koto_session_reader::source::BackendKind::Cloud
    } else {
        koto_session_reader::source::BackendKind::Local
    };
    if let Ok(sessions) = koto_session_reader::source::sessions_dir(Some(kind)) {
        out["sessions"] = serde_json::json!(sessions.display().to_string());
    }
    if let Ok(located) = koto_session_reader::source::locate_sessions_dir(Some(kind)) {
        out["changes"] = crate::engine::home_wake::describe(&located);
    }
    if config.session.backend == "cloud" {
        out["bucket"] = serde_json::json!(config.session.cloud.bucket);
    }
    if let Some(ignored) = &config.session_env.backend_ignored {
        out["backend_ignored"] = serde_json::json!(ignored);
    }
    let home_id = crate::home_id::read(root);
    if let Some(id) = home_id.usable() {
        out["home_id"] = serde_json::json!(id);
    }
    out["home_id_state"] = serde_json::json!(home_id.state());
    out["project_config"] = config.project_config.to_json();
    out
}

/// Say once per process that `KOTO_HOME` kept the run off a cloud backend some
/// other layer asked for, naming that layer and never its value.
fn warn_koto_home_backend_ignored(config: &crate::config::KotoConfig) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if let Some(ignored) = &config.session_env.backend_ignored {
        ONCE.call_once(|| {
            eprintln!(
                "warning: KOTO_HOME is set, so the cloud backend {ignored} asked for is ignored \
                 and koto runs on the local backend under the koto root; to use the cloud \
                 backend there, set session.backend = \"cloud\" in the root's config.toml"
            );
        });
    }
}

/// Dispatch `koto workflows <action>` sub-commands.
fn handle_workflows_action(action: WorkflowsAction) -> Result<()> {
    match action {
        WorkflowsAction::Publish { dir, session } => {
            let backend = build_backend()?;
            let session_id = match session {
                Some(s) => s,
                None => std::env::var("KOTO_WORKFLOWS_HOST_SESSION").map_err(|_| {
                    anyhow::anyhow!(
                        "workflows publish: --session is required unless KOTO_WORKFLOWS_HOST_SESSION is set"
                    )
                })?,
            };
            crate::workflows_surface::publish_explicit_location(
                &backend,
                &backend,
                &session_id,
                &dir,
            )?;
            Ok(())
        }
    }
}

/// Build the local backend, honoring `KOTO_SESSIONS_BASE` for testing.
///
/// The run journal lives with the store it describes. The default store
/// under `<koto root>/sessions` journals into the koto root; a store whose base
/// `KOTO_SESSIONS_BASE` redirected journals inside that base, so it never
/// writes the real home's journal (see `crate::telemetry`).
pub(crate) fn build_local_backend() -> Result<LocalBackend> {
    use koto_session_reader::source::{locate_sessions_dir, BackendKind, SessionsDir};
    let located = locate_sessions_dir(Some(BackendKind::Local))?;
    let home_wake = crate::engine::home_wake::HomeWake::of_store(&located);
    match located {
        SessionsDir::SessionsBase(base) => {
            Ok(LocalBackend::with_base_dir(base).with_home_wake(home_wake))
        }
        SessionsDir::UnderRoot { .. } => LocalBackend::new(),
    }
}

/// Validate and resolve `--var KEY=VALUE` arguments against the template's
/// variable declarations. Returns a map of resolved variable bindings ready
/// for storage in the WorkflowInitialized event.
///
/// Every resolved value -- passed, defaulted, or materialized empty -- is
/// checked against its declaration's `values:` or `pattern:` and against the
/// allowlist. Refusals are typed ([`VarError`]); their `Display` text is the
/// message callers have always matched on.
pub(crate) fn resolve_variables(
    raw_vars: &[String],
    declarations: &BTreeMap<String, VariableDecl>,
) -> std::result::Result<HashMap<String, String>, VarError> {
    let mut provided: HashMap<String, String> = HashMap::new();

    // 1. Parse each --var string and reject duplicates.
    for entry in raw_vars {
        let eq_pos = entry.find('=').ok_or_else(|| VarError::Malformed {
            entry: entry.clone(),
            reason: "expected KEY=VALUE".to_string(),
        })?;
        let key = &entry[..eq_pos];
        let value = &entry[eq_pos + 1..];

        if key.is_empty() {
            return Err(VarError::Malformed {
                entry: entry.clone(),
                reason: "key must not be empty".to_string(),
            });
        }

        if provided.contains_key(key) {
            return Err(VarError::Duplicate {
                var: key.to_string(),
            });
        }

        // Reject keys not declared in the template.
        if !declarations.contains_key(key) {
            return Err(VarError::Unknown {
                var: key.to_string(),
            });
        }

        provided.insert(key.to_string(), value.to_string());
    }

    // 2. Resolve all declared variables: --var value > default > error if required.
    let mut resolved: HashMap<String, String> = HashMap::new();
    for (key, decl) in declarations {
        let value = if let Some(v) = provided.get(key) {
            v.clone()
        } else if !decl.default.is_empty() {
            decl.default.clone()
        } else if decl.required {
            return Err(VarError::Missing { var: key.clone() });
        } else {
            // Optional, not provided, and either no default or an explicit empty
            // default: materialize an empty binding rather than skipping the
            // variable. Every declared variable then resolves at substitution
            // time, so a `{{KEY}}` reference yields "" instead of an undefined
            // reference (Issue #184). The empty value still passes through
            // the checks below, preserving the #180 allowlist guarantee.
            String::new()
        };

        // 3. Validate the value against its declared constraint and the
        //    allowlist.
        check_value(key, decl, &value)?;

        resolved.insert(key.clone(), value);
    }

    Ok(resolved)
}

/// Truncate a string to at most `max_bytes` bytes. If truncated, appends a note.
/// Cuts at a char boundary and never inside a redaction marker.
fn truncate_output(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let end = crate::redact::safe_cut_len(s.as_bytes(), max_bytes);
    let mut truncated = s[..end].to_string();
    truncated.push_str(TRUNCATION_NOTE);
    truncated
}

/// Note appended to a stream whose tail was dropped.
const TRUNCATION_NOTE: &str = "\n... [output truncated]";

/// Mark `s` as truncated when the runner cut this stream, or stopped waiting
/// for it to end.
///
/// `stream_truncated` is the stream's own flag from `CommandOutput`
/// (`stdout_truncated` or `stderr_truncated`), so the mark never depends on
/// how long the text is. A stream the runner stopped waiting for is marked
/// even if nothing more was written to it.
#[cfg(unix)]
fn mark_truncated(s: String, stream_truncated: bool) -> String {
    if stream_truncated && !s.ends_with(TRUNCATION_NOTE) {
        format!("{}{}", s, TRUNCATION_NOTE)
    } else {
        s
    }
}

/// The result of a polling action interrupted by a signal: no exit status
/// was ever obtained for the attempt.
#[cfg(unix)]
fn polling_interrupted() -> crate::action::CommandOutput {
    crate::action::CommandOutput {
        exit_code: -1,
        stdout: crate::redact::RedactedText::default(),
        stderr: crate::redact::RedactedText::koto_note("polling interrupted by signal"),
        failure_kind: Some(crate::action::FailureKind::WaitFailed),
        stdout_truncated: false,
        stderr_truncated: false,
        truncated: false,
        stderr_ends_with_note: true,
        duration_ms: 0,
    }
}

/// Check whether a parsed evidence JSON object contains the reserved "gates" key.
///
/// Returns `true` when the value is a JSON object with a top-level "gates" key.
/// Returns `false` for non-object values (the evidence schema validator will
/// catch those separately).
fn evidence_has_reserved_gates_key(data: &serde_json::Value) -> bool {
    data.as_object()
        .map(|o| o.contains_key("gates"))
        .unwrap_or(false)
}

/// Resolve a `--with-data` argument into the JSON string to be parsed.
///
/// If the argument begins with `@`, the remainder is treated as a file path
/// and the file's contents are returned. Otherwise the argument is returned
/// unchanged for inline parsing.
///
/// Errors:
/// - File does not exist or is unreadable: `InvalidSubmission` naming the path.
/// - File size exceeds `MAX_WITH_DATA_BYTES`: `InvalidSubmission` naming the
///   cap and the actual file size in bytes.
///
/// Empty paths (`@` with nothing after it) are rejected with a clear message.
pub(super) fn resolve_with_data_source(
    raw: &str,
) -> Result<String, crate::cli::next_types::NextError> {
    resolve_json_flag_source("--with-data", raw)
}

/// Resolve any JSON flag that accepts the `@<path>` form, naming `flag`
/// in its errors. [`resolve_with_data_source`] is this for `--with-data`;
/// `koto request` also uses it for `--inputs`.
///
/// The read stops one byte past `MAX_WITH_DATA_BYTES` whatever the
/// file's metadata says, so a file that grows after the size check, or
/// one that reports no size (a device such as `/dev/zero`), still can't
/// make koto read more than the cap.
pub(super) fn resolve_json_flag_source(
    flag: &str,
    raw: &str,
) -> Result<String, crate::cli::next_types::NextError> {
    use crate::cli::next_types::{NextError, NextErrorCode};
    use std::io::Read as _;

    let Some(path_str) = raw.strip_prefix('@') else {
        // No prefix: caller will parse `raw` directly as inline JSON.
        return Ok(raw.to_string());
    };

    let invalid = |message: String| NextError {
        code: NextErrorCode::InvalidSubmission,
        message,
        details: vec![],
    };

    if path_str.is_empty() {
        return Err(invalid(format!("{flag} @ requires a file path after '@'")));
    }

    let path = std::path::Path::new(path_str);
    let cannot_read =
        |e: std::io::Error| invalid(format!("{flag}: cannot read file '{path_str}': {e}"));
    let metadata = std::fs::metadata(path).map_err(cannot_read)?;

    let actual_bytes = metadata.len();
    if actual_bytes > MAX_WITH_DATA_BYTES as u64 {
        return Err(invalid(format!(
            "{flag}: file '{path_str}' is {actual_bytes} bytes, exceeds maximum of {MAX_WITH_DATA_BYTES} bytes"
        )));
    }

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take(MAX_WITH_DATA_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(cannot_read)?;
    if bytes.len() > MAX_WITH_DATA_BYTES {
        return Err(invalid(format!(
            "{flag}: file '{path_str}' exceeds maximum of {MAX_WITH_DATA_BYTES} bytes"
        )));
    }
    // The same text `read_to_string` gives, so the message is unchanged.
    String::from_utf8(bytes).map_err(|_| {
        cannot_read(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        ))
    })
}

/// Parse a `--with-data` JSON string and check for reserved keys and
/// reserved request-store audit-event kinds.
///
/// Returns the parsed `Value` on success, or a `NextError` with code
/// `InvalidSubmission` when the JSON is malformed, contains the
/// reserved `"gates"` key, or carries a `fields.kind` value that
/// collides with the request-store audit family (Decision 6 in
/// DESIGN-koto-request-store): the four reserved literal names or
/// anything starting with the `request_store.` prefix.
///
/// This function contains only pure logic; callers are responsible
/// for exiting.
#[cfg(unix)]
fn validate_with_data_payload(
    data_str: &str,
) -> Result<serde_json::Value, crate::cli::next_types::NextError> {
    use crate::cli::next_types::{NextError, NextErrorCode};
    use crate::engine::audit;

    let data: serde_json::Value = serde_json::from_str(data_str).map_err(|e| NextError {
        code: NextErrorCode::InvalidSubmission,
        message: format!("invalid JSON in --with-data: {}", e),
        details: vec![],
    })?;

    if evidence_has_reserved_gates_key(&data) {
        return Err(NextError {
            code: NextErrorCode::InvalidSubmission,
            message: r#""gates" is a reserved field; agent submissions must not include this key"#
                .to_string(),
            details: vec![],
        });
    }

    // Reserved-kind gate (Issue 14 / Decision 6). The kind is carried
    // either at the top level (`{"kind":"..."}`) or nested under
    // `fields` (`{"fields":{"kind":"..."}}`); both shapes are
    // valid submission entry points that ultimately land in
    // EventPayload::EvidenceSubmitted's `fields` map, so both have
    // to pass the same reservation rule.
    if let Some(kind) = extract_kind_from_submission(&data) {
        if audit::is_reserved_kind(kind) {
            return Err(NextError {
                code: NextErrorCode::InvalidSubmission,
                message: format!("reserved audit-event kind: {}", kind),
                details: vec![],
            });
        }
    }

    Ok(data)
}

/// Inspect a `--with-data` JSON value and pull out the `kind`
/// discriminator if one is present.
///
/// Accepts two payload shapes:
///   `{"kind": "X", ...}`          — top-level discriminator
///   `{"fields": {"kind": "X"}, ...}` — nested under `fields`, the
///                                     shape used internally on
///                                     `EvidenceSubmitted` events
///
/// Returns `None` if neither carries a string `kind`.
#[cfg(unix)]
fn extract_kind_from_submission(data: &serde_json::Value) -> Option<&str> {
    if let Some(s) = data.get("kind").and_then(|v| v.as_str()) {
        return Some(s);
    }
    data.get("fields")
        .and_then(|v| v.get("kind"))
        .and_then(|v| v.as_str())
}

/// Execute a command with polling: run repeatedly, evaluate gates after each
/// execution, and return when all gates pass or the timeout expires.
///
/// The `gates` map and `evaluate_gates_fn` allow gate evaluation within the
/// polling loop. For non-polling actions, gates are evaluated by the advance
/// loop after the action closure returns. For polling actions, gates must be
/// checked inside the loop so we know when to stop retrying.
#[cfg(unix)]
fn execute_with_polling<G>(
    command: &str,
    working_dir: &std::path::Path,
    env: &crate::action::CommandEnv,
    polling: &crate::template::types::PollingConfig,
    gates: &std::collections::BTreeMap<String, crate::template::types::Gate>,
    evaluate_gates_fn: &G,
    shutdown: &std::sync::atomic::AtomicBool,
) -> crate::action::CommandOutput
where
    G: Fn(
        &std::collections::BTreeMap<String, crate::template::types::Gate>,
    ) -> std::collections::BTreeMap<String, crate::gate::StructuredGateResult>,
{
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(u64::from(polling.timeout_secs));

    loop {
        if shutdown.load(Ordering::Relaxed) {
            return polling_interrupted();
        }

        let output = crate::action::run_shell_command(command, working_dir, 30, env);

        // Check gates after each command execution.
        if !gates.is_empty() {
            let gate_results = evaluate_gates_fn(gates);
            let all_passed = gate_results
                .values()
                .all(|r| matches!(r.outcome, crate::gate::GateOutcome::Passed));
            if all_passed {
                return output;
            }
        } else if output.exit_code == 0 {
            // No gates: succeed on exit code 0.
            return output;
        }

        if Instant::now() >= deadline {
            // koto's note goes on after redaction, so it is never searched.
            let mut stderr = output.stderr;
            stderr.push_koto_note(&format!(
                "\npolling timed out after {} seconds",
                polling.timeout_secs
            ));
            return crate::action::CommandOutput {
                stderr,
                failure_kind: output
                    .failure_kind
                    .or(Some(crate::action::FailureKind::TimedOut)),
                stderr_ends_with_note: true,
                ..output
            };
        }

        // Before the interval's wait: send the session records queued so
        // far.
        crate::telemetry::flush();
        // Sleep for the interval, but check shutdown more frequently.
        let sleep_end = Instant::now() + Duration::from_secs(u64::from(polling.interval_secs));
        while Instant::now() < sleep_end {
            if shutdown.load(Ordering::Relaxed) {
                return polling_interrupted();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The read-only decisions command `command` is, with its deadline in
/// seconds, when it is one that takes `--deadline-secs` (koto#846).
fn read_deadline_of(command: &Command) -> Option<(&'static str, u64)> {
    let Command::Decisions { subcommand } = command else {
        return None;
    };
    match subcommand {
        DecisionsSubcommand::List { deadline, .. } => Some(("decisions list", deadline.secs())),
        DecisionsSubcommand::Show { deadline, .. } => Some(("decisions show", deadline.secs())),
        DecisionsSubcommand::Open { deadline, .. } => Some(("decisions open", deadline.secs())),
        DecisionsSubcommand::Content {
            action: decisions::ContentAction::Read { deadline, .. },
        } => Some(("decisions content read", deadline.secs())),
        _ => None,
    }
}

pub fn run(app: App) -> Result<()> {
    run_command(app)?;
    // A writing command that printed its answer without the output check
    // and whose push the bucket didn't confirm exits 3 all the same.
    if let Some(code) = write_contract::after_run() {
        crate::exit::exit(code);
    }
    Ok(())
}

/// Name the session `command` writes for the output check
/// (`write_contract`), and mark a process that only reads, so its reads
/// push nothing another command left owed.
fn mark_write_target(command: &Command) {
    match command {
        // These settle owed writes themselves (`flush`, `resolve`) or remove
        // the session (`cleanup`): no settle first, and their own answer
        // stands.
        Command::Session {
            subcommand:
                SessionCommand::Flush { .. }
                | SessionCommand::Resolve { .. }
                | SessionCommand::Cleanup { .. },
        } => return,
        // `init` creates the session it answers for; with a parent it
        // writes that too, but the new session is the one it reports on.
        Command::Init { name, .. } => {
            write_contract::set_new_target(name);
            return;
        }
        _ => {}
    }
    match store_guard::classify(command) {
        store_guard::Guard::Writes(name) => {
            write_contract::set_target(&name);
            // The session the verb writes is the name it was given: its
            // first pull follows a replace that kept the name.
            crate::session::cloud::note_named(&name);
        }
        store_guard::Guard::ReadOnly => crate::session::store_context::set_read_only_process(),
        store_guard::Guard::Unguarded | store_guard::Guard::Unfloored => {}
    }
}

fn run_command(app: App) -> Result<()> {
    let started = std::time::Instant::now();
    // A run of an old form is recorded before anything can refuse it: a
    // refused run still says something runs the form.
    old_forms::note(&app.command);
    // `koto wait touch` takes its flag before anything can refuse it, the
    // store guard below included, so a refused touch leaves no flag. With
    // no flag there is nothing to end, and it returns before reading any
    // store: the hook runs it on every koto call that isn't inert.
    if let Command::Wait {
        subcommand: wait::WaitCommand::Touch { harness_session },
    } = &app.command
    {
        if !wait::take_touch_flag(harness_session) {
            return Ok(());
        }
    }
    // Armed before anything else the command does, so the bound covers
    // all of it: connecting and name resolution, the sync pull, the locate
    // lookup and every bucket read, with or without `--workspace`.
    if let Some((command, secs)) = read_deadline_of(&app.command) {
        crate::read_deadline::arm(command, secs);
    }
    // `--offline` and `--allow-store-mismatch` are refused, before anything
    // is read or written, on a verb that doesn't take them.
    if app.offline || app.allow_store_mismatch {
        let refused = if app.workspace.is_some() {
            Some(
                "--offline and --allow-store-mismatch apply to a verb that writes a session, \
                 and --workspace only reads; nothing was changed"
                    .to_string(),
            )
        } else {
            store_guard::exception_flags_usage(&app.command, app.offline, app.allow_store_mismatch)
        };
        if let Some(message) = refused {
            exit_with_error_code(
                serde_json::json!({"error": message, "code": "invalid_usage"}),
                EXIT_CALLER_ERROR,
            );
        }
    }
    if let Some(workspace) = app.workspace.as_deref() {
        return workspace_read::run(workspace, app.command);
    }
    // A verb that writes an existing session refuses, before it does
    // anything else, when the session belongs to another store, unless
    // `--allow-store-mismatch` lets it write this host's copy.
    let excepted =
        write_contract::take_exceptions(&app.command, app.offline, app.allow_store_mismatch);
    if !excepted {
        store_guard::refuse_if_store_mismatch(&app.command);
    }
    // A person's answer for a session that runs in another koto home is
    // refused before anything looks at the question or writes anything.
    answer_place::refuse_if_elsewhere(&app.command, started);
    // A build below the bucket's version floor is refused before it writes
    // anything, here or in the bucket.
    session_floor::refuse_if_below_floor(&app.command);
    mark_write_target(&app.command);
    // A raise (`decisions record --kind escalate`) or a pass-up
    // (`decisions readdress`) refuses on an owed children pointer rather
    // than repairing it, so the ensure step doesn't run for either.
    //
    // Nor does it run for the reads, which write no pointer and nothing to
    // the session they read (`context get` and `exists` may log the read in
    // the reader's anchor). The ensure step's
    // workspace migration writes one pointer per anchor and leaves its
    // marker only once every anchor has been tried; a caller that stops a
    // read at its time cap (shirabe's 25 seconds) killed it before the
    // marker landed, so every later read in that workspace paid for the
    // whole migration again. The next cloud command in that workspace
    // outside this list runs it, `koto status` included.
    //
    // Nor does it run for the anchor verbs, which hooks call on a budget:
    // a start hook's open is often a new workspace's first koto command,
    // and the workspace's migration then took over 20 seconds on a cloud
    // store (koto#985). The open still writes its own anchor's pointer.
    let skip = match &app.command {
        Command::Decisions {
            subcommand: DecisionsSubcommand::Record { decision, .. },
        } => decision.kind.as_deref() == Some("escalate"),
        Command::Decisions {
            subcommand: DecisionsSubcommand::Readdress { .. },
        } => true,
        Command::Decisions {
            subcommand:
                DecisionsSubcommand::List { .. }
                | DecisionsSubcommand::Show { .. }
                | DecisionsSubcommand::Chain { .. }
                | DecisionsSubcommand::Open { .. }
                | DecisionsSubcommand::Precedent { .. }
                | DecisionsSubcommand::History { .. }
                | DecisionsSubcommand::Attempts { .. }
                | DecisionsSubcommand::Copies { .. }
                | DecisionsSubcommand::Content {
                    action: decisions::ContentAction::Read { .. },
                },
        } => true,
        Command::Session {
            subcommand:
                SessionCommand::Chain { .. }
                | SessionCommand::Origin { .. }
                | SessionCommand::Anchor { .. }
                | SessionCommand::Mode { .. },
        } => true,
        Command::Context {
            subcommand:
                ContextCommand::Get { .. }
                | ContextCommand::Exists { .. }
                | ContextCommand::List { .. }
                | ContextCommand::History { .. },
        } => true,
        _ => false,
    };
    if skip {
        crate::session::fleet::skip_ensure();
    }
    // A step written to a session's log names this koto home. The commands
    // that start a session or carry one on make the home's id for it; the
    // others write the one there is.
    match &app.command {
        Command::Init { .. }
        | Command::Next { .. }
        | Command::Rewind { .. }
        | Command::Session {
            subcommand: SessionCommand::Import { .. },
        } => crate::engine::step_home::make_ids(),
        _ => crate::engine::step_home::write_ids(),
    }
    match app.command {
        Command::RunAction { session, run_id } => {
            #[cfg(unix)]
            crate::exit::exit(run_action::run(&session, &run_id));
            #[cfg(not(unix))]
            {
                let _ = (session, run_id);
                crate::exit::exit(2);
            }
        }
        Command::Pool { subcommand } => match subcommand {
            PoolCommand::Status { json } => {
                #[cfg(unix)]
                {
                    let code = pool::status(json)?;
                    if code != 0 {
                        crate::exit::exit(code);
                    }
                    Ok(())
                }
                #[cfg(not(unix))]
                {
                    let _ = json;
                    anyhow::bail!("koto pool status is available on Linux and macOS only")
                }
            }
        },
        Command::OldForms { json } => old_forms::handle(json),
        Command::Version { json } => {
            let info = buildinfo::build_info();
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                println!("koto {} ({} {})", info.version, info.commit, info.built_at);
            }
            Ok(())
        }
        Command::Init {
            name,
            template,
            from_stdin,
            allow_legacy_gates,
            vars,
            vars_file,
            replace_terminal,
            attach_live,
            koto_leg,
            parent,
            intent,
            dispatched_by,
            continues,
            supersede,
            carry,
            expect_state,
            execution_dir,
            legacy_environment,
        } => {
            // Entry-flag usage errors come first, before any IO: they are
            // caller mistakes, and there is no leg yet to record them on.
            let entry_flags_used = attach_live || replace_terminal || koto_leg.is_some();
            if supersede && (entry_flags_used || from_stdin || parent.is_some()) {
                init_entry::usage_error(
                    "--supersede can't be used with --parent, --from-stdin, --attach-live, \
                     --replace-terminal or --koto-leg",
                );
            }
            if let Some(dispatcher) = &dispatched_by {
                use crate::session::links::{validate_peer, LinkKind};
                if let Err(e) = validate_peer(LinkKind::DispatchedBy, dispatcher) {
                    init_entry::usage_error(format!("--dispatched-by: {e}"));
                }
                if dispatcher == &name {
                    init_entry::usage_error(format!(
                        "--dispatched-by: session '{name}' can't be recorded as dispatched by \
                         itself"
                    ));
                }
            }
            if vars_file.is_some() && !vars.is_empty() {
                init_entry::usage_error("--vars-file and --var are mutually exclusive: pass one");
            }
            if entry_flags_used && from_stdin {
                init_entry::usage_error(
                    "--attach-live, --replace-terminal and --koto-leg can't be used with \
                     --from-stdin",
                );
            }
            if entry_flags_used && parent.is_some() {
                init_entry::usage_error(
                    "--attach-live, --replace-terminal and --koto-leg can't be used with --parent",
                );
            }
            if legacy_environment && parent.is_some() {
                init_entry::usage_error(
                    "--legacy-environment can't be used with --parent: a child takes its \
                     parent's recorded environment",
                );
            }
            let koto_leg = koto_leg.map(|raw| {
                request::InitLegTarget::parse(&raw).unwrap_or_else(|e| {
                    init_entry::usage_error(format!("--koto-leg: {}", e.message))
                })
            });
            let entry = init_entry::EntryFlags {
                attach_live,
                replace_terminal,
                koto_leg,
            };
            let vars = match &vars_file {
                Some(path) => init_entry::read_vars_file(path)
                    .unwrap_or_else(|reason| init_entry::refuse_vars_file(&entry, reason)),
                None => vars,
            };

            let backend = build_backend()?;
            let canonical_dir = |dir: String| match std::fs::canonicalize(&dir) {
                Ok(canonical) => canonical,
                Err(e) => exit_with_error_code(
                    serde_json::json!({
                        "error": format!("--execution-dir {}: {}", dir, e),
                        "command": "init"
                    }),
                    2,
                ),
            };
            if supersede {
                // `requires` holds both: clap refuses --supersede without
                // --continues, and the --from-stdin path is refused above.
                let pred = continues.as_deref().unwrap_or_default();
                let template = template.unwrap_or_else(|| {
                    init_entry::usage_error("koto init --supersede requires --template <path>")
                });
                let execution_dir = execution_dir.map(canonical_dir);
                let was_there = init_supersede::run(
                    &backend,
                    &init_supersede::SupersedeArgs {
                        name: &name,
                        template: &template,
                        vars: &vars,
                        intent: intent.as_deref(),
                        dispatched_by: dispatched_by.as_deref(),
                        pred,
                        execution_dir: execution_dir.as_deref(),
                        legacy_environment,
                        carry: &carry,
                        expect_state: expect_state.as_deref(),
                    },
                )?;
                if was_there {
                    session_anchor::hold_after_attach(&backend, &name);
                } else {
                    session_anchor::hold_after_init(&backend, &name);
                }
                return Ok(());
            }
            // Resolve `--execution-dir` once, before either init path:
            // a directory that does not resolve is a caller error, and
            // both paths record the canonical form.
            let execution_dir = execution_dir.map(canonical_dir);
            if from_stdin {
                // --from-stdin is the inline (strict-only) path. Reject the
                // two incompatible flag combinations before reading stdin
                // or touching the filesystem.
                if template.is_some() {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": "--from-stdin and --template are mutually exclusive: \
                                      pass exactly one",
                            "command": "init"
                        }),
                        2,
                    );
                }
                if allow_legacy_gates {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": "--from-stdin rejects --allow-legacy-gates: \
                                      the inline path is strict-only",
                            "command": "init"
                        }),
                        2,
                    );
                }
                if parent.is_some() {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": "--from-stdin does not support --parent: \
                                      inline definitions start top-level workflows",
                            "command": "init"
                        }),
                        2,
                    );
                }

                // Read the full definition off stdin (mirrors the
                // `koto context add` stdin idiom: read-to-end, no sentinel).
                let mut source_bytes = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut source_bytes)
                    .map_err(|e| anyhow::anyhow!("failed to read stdin: {}", e))?;

                handle_init_inline(
                    &backend,
                    &name,
                    &source_bytes,
                    &vars,
                    intent.as_deref(),
                    execution_dir.as_deref(),
                    legacy_environment,
                    &|| {},
                )?;
                // The inline path's helper sees the store only as a
                // `SessionBackend`, so `--dispatched-by` is recorded here,
                // once the session exists.
                if let Some(dispatcher) = &dispatched_by {
                    session::record_dispatched_by(&backend, &name, dispatcher);
                }
                session_anchor::hold_after_init(&backend, &name);
                Ok(())
            } else {
                let template = template.unwrap_or_else(|| {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": "koto init requires --template <path> or --from-stdin",
                            "command": "init"
                        }),
                        2,
                    )
                });
                let result = if parent.is_none() && (entry_flags_used || vars_file.is_some()) {
                    init_entry::run(
                        &backend,
                        &init_entry::InitArgs {
                            name: &name,
                            template: &template,
                            vars: &vars,
                            intent: intent.as_deref(),
                            dispatched_by: dispatched_by.as_deref(),
                            execution_dir: execution_dir.as_deref(),
                            legacy_environment,
                        },
                        &entry,
                    )
                } else {
                    handle_init(
                        &backend,
                        &name,
                        &template,
                        &vars,
                        parent.as_deref(),
                        intent.as_deref(),
                        execution_dir.as_deref(),
                        legacy_environment,
                        dispatched_by.as_deref(),
                    )
                    .map(|()| false)
                };
                // The agent session that ran this init holds the session
                // it opened: a held-by link to `KOTO_ANCHOR`, when that
                // names an anchor.
                if result? {
                    session_anchor::hold_after_attach(&backend, &name);
                } else {
                    session_anchor::hold_after_init(&backend, &name);
                }
                Ok(())
            }
        }
        Command::Next {
            name,
            with_data,
            to,
            no_cleanup,
            full,
            rationale,
            redelegation_cap,
            dispatch_epoch,
            tick_env,
            tick_path,
            decider,
        } => {
            // A tick's names, values and roots are checked before anything
            // reads or writes the session (koto#848). The anchor check waits
            // in handle_next for the execution anchor; by then a session
            // from an earlier koto may have adopted its anchor or
            // environment, but no command has started.
            let tick_override = match tick_override_from_flags(&tick_env, tick_path.as_deref()) {
                Ok(o) => o,
                Err(message) => {
                    let ne = crate::cli::next_types::NextError {
                        code: crate::cli::next_types::NextErrorCode::PreconditionFailed,
                        message,
                        details: vec![],
                    };
                    let code = ne.code.exit_code();
                    exit_with_error_code(serde_json::json!({ "error": ne }), code);
                }
            };
            // Leaked so the exit hook below can reach it from any exit
            // path. One per process, which ends.
            let backend: &'static Backend = Box::leak(Box::new(build_backend()?));
            // A top-level tick holds its session's tick.lock shared from
            // here to exit, so every read and write below runs under it. Not
            // a nested tick or a background action's tick of its own
            // session, which `handle_next` refuses: their enclosing tick
            // holds it.
            let top_level = crate::engine::reentrancy::enclosing_tick().is_none();
            #[cfg(unix)]
            if top_level
                && std::env::var(crate::engine::background::BACKGROUND_OF_ENV).as_deref()
                    != Ok(name.as_str())
            {
                hold_tick_lock(backend, &name);
            }
            // A superseded session is refused before anything below writes
            // to it or anywhere else: the anchor's held-by link, the tick's
            // own log appends.
            refuse_next_if_superseded(backend, &name);
            let tick = name.clone();
            // What `koto next` runs on its way out, however it exits: the
            // flush of the writes it and its commands deferred (koto#376,
            // koto#548). An exit hook, so a normal return, an error return
            // and every early exit below all run it.
            write_contract::set_flusher(backend);
            crate::exit::register(move || {
                // The output check pushed already, before the answer was
                // printed; this is the last resort for an exit that never
                // reached it.
                if write_contract::finished() {
                    return;
                }
                if let Err(e) = backend.flush_pending(&tick) {
                    eprintln!(
                        "warning: cloud sync: the writes this tick and its commands made are \
                         kept on this host and pushed by the next koto command on '{}': {:#}",
                        tick, e
                    );
                }
            });
            // A new id for this tick, which its own reads and its commands'
            // reads of other sessions are fresh for
            // (`crate::session::sync_stamp`). Picked here, before the tick's
            // first read, and written once `handle_next` is past the
            // execution anchor check, with the tick's other startup writes.
            if top_level {
                backend.mint_tick(&name);
            }
            let context_store: &dyn ContextStore = backend;
            handle_next(
                backend,
                context_store,
                backend.journal_root(),
                name,
                with_data,
                to,
                no_cleanup,
                full,
                rationale,
                redelegation_cap,
                dispatch_epoch,
                decider,
                tick_override,
            )
        }
        Command::Cancel { name, cleanup } => {
            let backend = build_backend()?;
            refuse_if_unlocated(&backend, &name, "cancel");
            refuse_if_superseded(&backend, &name, "cancel");
            handle_cancel(&backend, backend.local_base_dir(), &name, cleanup)
        }
        Command::Rewind { name, rationale } => {
            let backend = build_backend()?;
            refuse_if_unlocated(&backend, &name, "rewind");
            refuse_if_superseded(&backend, &name, "rewind");
            handle_rewind(&backend, &backend, &name, rationale)
        }
        Command::Status { name } => {
            let backend = build_backend()?;
            let read = || Command::Status { name: name.clone() };
            if let Some(served) = locate_or_serve(&backend, &name, "status", read) {
                return served;
            }
            handle_status(&backend, &name)
        }
        Command::Workflows {
            roots,
            children,
            epoch,
            orphaned,
            action,
        } => {
            if let Some(action) = action {
                return handle_workflows_action(action);
            }
            let backend = build_backend()?;
            let metadata = match find_workflows_with_metadata(&backend) {
                Ok(m) => m,
                Err(e) => {
                    exit_with_error(serde_json::json!({
                        "error": e.to_string(),
                        "command": "workflows"
                    }));
                }
            };
            session::warn_unread(
                backend.local_base_dir(),
                metadata.iter().map(|wf| wf.name.as_str()),
            );
            if roots {
                let filtered: Vec<_> = metadata
                    .into_iter()
                    .filter(|wf| wf.parent_workflow.is_none())
                    .collect();
                println!("{}", serde_json::to_string(&filtered)?);
                return Ok(());
            }
            if orphaned {
                let filtered: Vec<_> = metadata
                    .into_iter()
                    .filter(|wf| match &wf.parent_workflow {
                        Some(parent) => !backend.exists(parent),
                        None => false,
                    })
                    .collect();
                println!("{}", serde_json::to_string(&filtered)?);
                return Ok(());
            }
            if let Some(ref parent_name) = children {
                // When the parent is batch-scoped, augment each row
                // with the per-task metadata derived from the shared
                // `derive_batch_view` helper — keeping the output in
                // lock step with `koto status <parent>`'s batch
                // section.
                let linked: Vec<_> = metadata
                    .into_iter()
                    .filter(|wf| wf.parent_workflow.as_deref() == Some(parent_name.as_str()))
                    .collect();
                let rows = match children_by_epoch(&backend, parent_name, linked, epoch) {
                    EpochChildren::Current(filtered) => {
                        annotate_children_with_batch_view(&backend, parent_name, filtered)
                    }
                    EpochChildren::Earlier(rows) => rows,
                    EpochChildren::NotRegistered => {
                        exit_with_error(serde_json::json!({
                            "error": format!(
                                "workflow '{}' registers no children, so they have no epoch; \
                                 --epoch reads a parent's registrations",
                                parent_name
                            ),
                            "command": "workflows"
                        }));
                    }
                };
                println!("{}", serde_json::to_string(&rows)?);
                return Ok(());
            }
            println!("{}", serde_json::to_string(&metadata)?);
            Ok(())
        }
        Command::Session {
            subcommand: SessionCommand::Dir { name: None, json },
        } => {
            let root = crate::koto_home::koto_home_or_err()?;
            if !json {
                println!("{}", root.display());
                return Ok(());
            }
            let config = crate::config::resolve::load_config()?;
            println!(
                "{}",
                serde_json::to_string(&session_dir_report(&root, &config))?
            );
            Ok(())
        }
        Command::Session {
            subcommand: SessionCommand::NewHomeId { replace },
        } => session::handle_new_home_id(replace),
        Command::Session {
            subcommand: SessionCommand::Needed { path, owner_ended },
        } => session::handle_needed(&path, owner_ended),
        Command::Session {
            subcommand: SessionCommand::Index { action },
        } => session_index::handle(action),
        Command::Session {
            subcommand: SessionCommand::Floor { action },
        } => session_floor::handle(action),
        Command::Session {
            subcommand: SessionCommand::PathIndex { action },
        } => session_path_index::handle(action),
        // Reads the store directly, so it needs no backend: refusing before
        // one is built keeps every exit on its own stderr object.
        Command::Session {
            subcommand:
                SessionCommand::Workflows {
                    harness_session,
                    json,
                },
        } => session_chain::handle(harness_session.as_deref(), json),
        // Reads chain members' own files, so it builds no backend: building
        // one runs the layout migration, which can rename session
        // directories. The directory is the one `koto session dir --json`
        // reports for the configured backend.
        Command::Session {
            subcommand: SessionCommand::Chain { name, json },
        } => {
            let config = crate::config::resolve::load_config()?;
            let kind = if config.session.backend == "cloud" {
                koto_session_reader::source::BackendKind::Cloud
            } else {
                koto_session_reader::source::BackendKind::Local
            };
            match koto_session_reader::source::sessions_dir(Some(kind)) {
                Ok(dir) => session::handle_chain(&dir, &name, json),
                Err(_) => {
                    let body = serde_json::json!({
                        "error": "the sessions directory can't be located",
                        "command": "session chain",
                    });
                    crate::read_deadline::settle();
                    eprintln!("{}", serde_json::to_string(&body).unwrap_or_default());
                    crate::exit::exit(EXIT_INFRASTRUCTURE);
                }
            }
        }
        // Reads one session's own files and those of the sessions it names,
        // so it builds no backend: building one runs the layout migration,
        // which can rename session directories. The directory is the one
        // `koto session dir --json` reports for the configured backend.
        Command::Session {
            subcommand: SessionCommand::Reports { name, json },
        } => {
            let config = crate::config::resolve::load_config()?;
            let kind = if config.session.backend == "cloud" {
                koto_session_reader::source::BackendKind::Cloud
            } else {
                koto_session_reader::source::BackendKind::Local
            };
            match koto_session_reader::source::sessions_dir(Some(kind)) {
                Ok(dir) => session_reports::handle_reports(&dir, &name, json),
                Err(_) => {
                    let body = serde_json::json!({
                        "error": "the sessions directory can't be located",
                        "command": "session reports",
                    });
                    crate::read_deadline::settle();
                    eprintln!("{}", serde_json::to_string(&body).unwrap_or_default());
                    crate::exit::exit(EXIT_INFRASTRUCTURE);
                }
            }
        }
        // `--steps` (which clap admits only with `--execution-dir`): the
        // listing with each row's steps, and a failure to build the backend
        // or read the store refused as one JSON object, exit 3, with
        // nothing on stdout.
        Command::Session {
            subcommand:
                SessionCommand::List {
                    execution_dir: Some(dir),
                    steps: true,
                    state,
                    ..
                },
        } => {
            let listed = build_backend()
                .and_then(|backend| session::list_rows(&backend, Some(&dir), state, true));
            match listed {
                Ok(rows) => {
                    println!("{}", serde_json::to_string_pretty(&rows)?);
                    Ok(())
                }
                Err(e) => session::refuse_list_steps(&format!("{e:#}"), EXIT_INFRASTRUCTURE),
            }
        }
        // A close that can't open the store still answers for a harness
        // session with no anchor on this host (koto#985).
        Command::Session {
            subcommand:
                SessionCommand::Anchor {
                    action:
                        session_anchor::AnchorCommand::Close {
                            key,
                            harness_session,
                        },
                },
        } => match build_backend() {
            Ok(backend) => session_anchor::handle(
                &backend,
                session_anchor::AnchorCommand::Close {
                    key,
                    harness_session,
                },
            ),
            Err(e) => session_anchor::close_without_store(&key, &harness_session, e),
        },
        Command::Session { subcommand } => {
            let backend = build_backend()?;
            match subcommand {
                SessionCommand::Start {
                    name,
                    parent,
                    needs_agent,
                    role,
                    template,
                    inputs,
                    coordinator_of_record,
                } => session::handle_start(
                    &backend,
                    &name,
                    &parent,
                    needs_agent,
                    role.as_deref(),
                    template.as_deref(),
                    inputs.as_deref(),
                    coordinator_of_record.as_deref(),
                )
                .inspect_err(|e| refuse_if_lookup_failed(e, "session start")),
                SessionCommand::Dir {
                    name: Some(name), ..
                } => session::handle_dir(&backend, &name),
                SessionCommand::Dir { name: None, .. } => {
                    unreachable!("handled before the backend")
                }
                SessionCommand::NewHomeId { .. } => unreachable!("handled before the backend"),
                SessionCommand::Needed { .. } => unreachable!("handled before the backend"),
                SessionCommand::Ensure { path, owner_ended } => {
                    session::handle_ensure(&backend, &path, owner_ended)
                }
                SessionCommand::Index { .. } => unreachable!("handled before the backend"),
                SessionCommand::Floor { .. } => unreachable!("handled before the backend"),
                SessionCommand::PathIndex { .. } => unreachable!("handled before the backend"),
                SessionCommand::Workflows { .. } => unreachable!("handled before the backend"),
                SessionCommand::Reports { .. } => unreachable!("handled before the backend"),
                SessionCommand::List {
                    pinned: true, json, ..
                } => session::handle_list_pinned(&backend, json),
                SessionCommand::List {
                    execution_dir,
                    state,
                    ..
                } => session::handle_list(&backend, execution_dir.as_deref(), state, false),
                SessionCommand::Cleanup { name, force } => {
                    // A session holding what an open question depends on, or
                    // whose decisions can't be read to tell, is refused before
                    // anything is stopped or removed. The decision copies it
                    // holds are carried up to the session responsible for it
                    // first, once, so the holds read what is left: without
                    // `--force` an entry not carried refuses, and with it the
                    // warning names each one the removal loses. The carry runs
                    // before the pin and the other refusals too, so a session
                    // they keep may already have put envelopes upward. That's
                    // harmless: every put is create-only, and a later carry
                    // finds them present and writes nothing again.
                    let valid = crate::session::validate::validate_session_id(&name).is_ok();
                    if valid {
                        crate::decisions::children::carry::carry_on_stop(
                            &backend,
                            &name,
                            "session cleanup",
                        );
                    }
                    let holds = if valid {
                        session::question_holds(&backend, backend.local_base_dir(), &name)
                    } else {
                        Default::default()
                    };
                    if holds.refuses() && !force {
                        session::refuse_holds(&backend, &name, &holds);
                    }
                    // Query children before cleanup so the parent is still visible.
                    let children = query_children(&backend, &name);
                    // And judge the hierarchy while the session is still in it.
                    let live = session::live_members(&backend, backend.local_base_dir(), &name);
                    session::warn_unreadable(&name, &holds);
                    if let Err(e) = session::handle_cleanup(&backend, &name) {
                        // Both copies, or the local one with part of the
                        // bucket's, are still there: one object, exit 3.
                        if let Some(unconfirmed) =
                            e.downcast_ref::<crate::session::RemovalUnconfirmed>()
                        {
                            write_contract::exit_removal_unconfirmed(
                                unconfirmed,
                                "session cleanup",
                            );
                        }
                        return Err(e);
                    }
                    session::warn_live_members(&name, &live);
                    session::warn_orphaned(&name, &holds);
                    let mut out = serde_json::json!({
                        "name": name,
                        "cleaned_up": true,
                        "children": children,
                        "live_members": live.members,
                    });
                    if !holds.holds.is_empty() {
                        out["orphaned_questions"] = session::orphaned_json(&holds.holds);
                    }
                    if !holds.unreadable.is_empty() {
                        out["decisions_unreadable"] = session::unreadable_json(&holds);
                    }
                    for (k, v) in crate::session::hierarchy::held_copies_json(&holds.copies) {
                        out[k] = v;
                    }
                    if let Some(e) = live.error {
                        out["live_members_error"] = serde_json::json!(e);
                    }
                    for (k, v) in live.relation {
                        out[k] = v;
                    }
                    println!("{}", serde_json::to_string(&out)?);
                    Ok(())
                }
                #[cfg(unix)]
                SessionCommand::Prune {
                    execution_dir,
                    older_than,
                    all,
                    apply,
                    plan,
                    confirm_short_retention,
                    migrated_from,
                } => session_prune::handle_prune(
                    &backend,
                    session_prune::PruneArgs {
                        execution_dir: execution_dir.as_deref(),
                        older_than: older_than.as_deref(),
                        all,
                        apply,
                        plan: plan.as_deref(),
                        confirm_short_retention,
                        migrated_from: migrated_from.as_deref(),
                        // Only marker mode reads the setting, to report it
                        // ignored, so a config that fails to load can't stop
                        // a session-mode prune.
                        marker_retain_days: match migrated_from {
                            Some(_) => {
                                crate::config::resolve::load_config()?
                                    .session
                                    .cloud
                                    .marker_retain_days
                            }
                            None => None,
                        },
                    },
                ),
                #[cfg(not(unix))]
                SessionCommand::Prune { .. } => {
                    anyhow::bail!("koto session prune is only supported on Unix platforms")
                }
                SessionCommand::Resolve {
                    name,
                    keep,
                    children,
                } => {
                    // Migrated first: a source imported elsewhere refuses
                    // before an owed back-reference goes up for it.
                    refuse_if_migrated(&backend, &name, "session resolve");
                    refuse_if_unlocated_to_replace(&backend, &name, "session resolve");
                    session::handle_resolve(&backend, &name, &keep, children)
                }
                SessionCommand::Flush { name } => {
                    refuse_if_unlocated(&backend, &name, "session flush");
                    // Everything the session owes goes up: a write window's
                    // batch, what earlier commands left owed, and the
                    // optional classes. While anything at all is still owed
                    // the flush fails, exit 3, naming it.
                    //
                    // An unfinished last line of the log is cut between the
                    // batch, whose push leaves it out, and the settle, which
                    // sends the log with the cut's mark. A cut that fails,
                    // one that waits for the bucket's answer, and a log that
                    // can't be read don't keep the rest from going up.
                    let owed_before = backend.owed(&name);
                    let was_open = backend.flush_window(&name);
                    let cut = match &was_open {
                        Ok(_) => backend.cut_unfinished_line(&name),
                        Err(_) => Ok(None),
                    };
                    let settled = match &was_open {
                        Ok(_) => backend.settle_owed(&name),
                        Err(_) => Ok(()),
                    };
                    if was_open.is_ok() && settled.is_ok() {
                        backend.settle_optional(&name);
                    }
                    let left = backend.owed(&name);
                    let not_compared = cut
                        .as_ref()
                        .err()
                        .and_then(|e| e.downcast_ref::<crate::session::cloud::TailNotCompared>());
                    // The answer names an uncut line and an unreadable log
                    // by itself, so a push that failed too is the failure it
                    // reports.
                    let kept_by = cut.as_ref().err().and_then(write_contract::local_reason);
                    let stays = cut
                        .as_ref()
                        .err()
                        .filter(|e| {
                            not_compared.is_some()
                                || kept_by.is_some()
                                || e.is::<crate::engine::persistence::LogNotRead>()
                        })
                        .map(|e| match crate::engine::persistence::state_log_busy(e) {
                            Some(busy) => format!("the log's unfinished line stays: {busy}"),
                            None => e.to_string(),
                        });
                    let failed = was_open
                        .as_ref()
                        .err()
                        .or(cut.as_ref().err().filter(|_| stays.is_none()))
                        .or(settled.as_ref().err());
                    if !left.is_empty() {
                        let tail = match (&cut, stays) {
                            (_, Some(why)) => write_contract::Tail::Stays(why, kept_by),
                            (Ok(Some(cut)), _) => write_contract::Tail::Cut(*cut),
                            _ => write_contract::Tail::Whole,
                        };
                        write_contract::exit_owed(&backend, &name, failed, tail, &left);
                    }
                    if let Some(e) = not_compared {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": e.to_string(),
                                "command": "session flush",
                            }),
                            EXIT_INFRASTRUCTURE,
                        );
                    }
                    // A refusal that left nothing owed (the session
                    // imported elsewhere, say) is reported as it is.
                    let was_open = was_open?;
                    let cut = cut?;
                    if let (Some(cut), Err(e)) = (cut, &settled) {
                        // The cut stands, and nothing owed is left to name
                        // it beside.
                        println!(
                            "{}",
                            serde_json::json!({
                                "error": format!("{e:#}"),
                                "command": "session flush",
                                "tail_cut": cut,
                            })
                        );
                        crate::exit::exit(report_own_error(e));
                    }
                    settled?;
                    let pushed_cut =
                        cut.is_some() && matches!(backend, crate::session::Backend::Cloud(_));
                    let mut answer = serde_json::json!({
                        "name": name,
                        "flushed": was_open || !owed_before.is_empty() || pushed_cut
                    });
                    if let Some(cut) = cut {
                        answer["tail_cut"] = serde_json::to_value(cut)?;
                    }
                    println!("{answer}");
                    Ok(())
                }
                SessionCommand::Recover {} => session::handle_recover(&backend),
                SessionCommand::Update {
                    name,
                    intent,
                    execution_dir,
                    refresh_environment,
                    children,
                } => {
                    refuse_if_migrated(&backend, &name, "session update");
                    let request = session::UpdateRequest {
                        verb: session::UpdateVerb::Update,
                        intent: intent.as_deref(),
                        execution_dir: execution_dir.as_deref(),
                        refresh_environment,
                        children,
                    };
                    finish_update(
                        session::handle_update(&backend, &name, &request),
                        "session update",
                    )
                }
                SessionCommand::Rebind { name, to } => {
                    eprintln!(
                        "koto: `koto session rebind` is deprecated and will be removed in a later \
                         release; use `koto session update {name} --execution-dir <dir>`"
                    );
                    refuse_if_migrated(&backend, &name, "session rebind");
                    finish_update(
                        session::handle_rebind(&backend, &name, to.as_deref()),
                        "session rebind",
                    )
                }
                SessionCommand::Link {
                    session,
                    dispatched_by,
                    adopted_by,
                } => match (dispatched_by, adopted_by) {
                    (Some(dispatched_by), None) => {
                        session::handle_link(&backend, &session, &dispatched_by)
                    }
                    (None, Some(adopter)) => {
                        session::handle_link_adopted(&backend, &session, &adopter)
                    }
                    _ => unreachable!("clap requires exactly one of the two"),
                },
                SessionCommand::Anchor { action } => session_anchor::handle(&backend, action),
                SessionCommand::Mode { action } => session_mode::handle(&backend, action),
                SessionCommand::Pin { name, reason } => {
                    session::handle_pin(&backend, &name, &reason)
                }
                SessionCommand::Unpin { name, reason } => {
                    session::handle_unpin(&backend, &name, reason.as_deref())
                }
                SessionCommand::Hierarchy { name, json } => {
                    session::handle_hierarchy(&backend, &name, json)
                }
                SessionCommand::Chain { .. } => unreachable!("handled before the backend"),
                SessionCommand::Origin { name } => session::handle_origin(&backend, &name),
                SessionCommand::Import {
                    name,
                    from,
                    as_name,
                    trust_template,
                } => session::handle_import(
                    &backend,
                    &name,
                    &from,
                    as_name.as_deref(),
                    trust_template,
                ),
                #[cfg(unix)]
                SessionCommand::Replace {
                    old,
                    as_name,
                    from,
                    restart,
                    template,
                    trust_template,
                    child_gone,
                    expect_state,
                    execution_dir,
                    wait,
                } => session_replace::handle(
                    &backend,
                    session_replace::Args {
                        old,
                        as_name,
                        from,
                        restart,
                        template,
                        trust_template,
                        child_gone,
                        expect_state,
                        execution_dir,
                        wait,
                    },
                ),
                #[cfg(not(unix))]
                SessionCommand::Replace { .. } => {
                    anyhow::bail!("koto session replace is only supported on Unix platforms")
                }
            }
        }
        // `handle` never returns: it prints an envelope and exits, so
        // the exit mapping for the whole noun group lives in one place
        // rather than at ten call sites.
        Command::Request { args, subcommand } => request::handle(args, subcommand),
        Command::Context { subcommand } => {
            let backend = build_backend()?;
            let store: &dyn ContextStore = &backend;
            // A session imported into another workspace refuses here, before
            // anything reads or writes it, exit 2 as `status` and `next`
            // do: the caller continues it where the message says. `exists`
            // needs this most, since the store's answer is a bool with no
            // room for the reason. The check is cached per process, so the
            // store's own check behind it costs nothing more.
            let (session, command) = match &subcommand {
                ContextCommand::Add { session, .. } => (session, "context add"),
                ContextCommand::Get { session, .. } => (session, "context get"),
                ContextCommand::Exists { session, .. } => (session, "context exists"),
                ContextCommand::Remove { session, .. } => (session, "context remove"),
                ContextCommand::List { session, .. } => (session, "context list"),
                ContextCommand::History { session, .. } => (session, "context history"),
            };
            // A session bound to another directory refuses first, naming
            // where to run the command (koto#457); a session imported away
            // on this host still refuses as migrated, which the guard asks
            // before its own question.
            //
            // A read of a migrated session doesn't refuse: `get`, `exists`
            // and `list` are answered from the copy the source left in the
            // bucket, written nowhere and logged nowhere. `add` and
            // `remove` refuse, naming where the session went.
            let session = session.clone();
            let served_read = matches!(
                subcommand,
                ContextCommand::Get { .. }
                    | ContextCommand::Exists { .. }
                    | ContextCommand::List { .. }
            );
            if served_read {
                let read = || Command::Context {
                    subcommand: subcommand.clone(),
                };
                if let Some(served) = locate_or_serve(&backend, &session, command, read) {
                    return served;
                }
            } else {
                refuse_if_unlocated(&backend, &session, command);
                if let Err(e) = backend.check_not_migrated(&session) {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": e.to_string(),
                            "command": command
                        }),
                        EXIT_CALLER_ERROR,
                    );
                }
            }
            match subcommand {
                ContextCommand::Add {
                    session,
                    key,
                    from_file,
                } => {
                    // A session's log is written only when the session is
                    // created (init, session start, a batch spawn), never by
                    // an append. Refuse before the store is touched, so a
                    // write to a session that hasn't started, or that was
                    // cleaned up or moved by a rewind, leaves nothing behind
                    // (koto#236). Exit 2, as `status` does: the caller named
                    // a session that isn't there. A log that exists but can't
                    // be read is exit 3, reported by the handler.
                    if !backend.exists(&session) {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": format!("workflow '{}' not found", session),
                                "command": "context add"
                            }),
                            EXIT_CALLER_ERROR,
                        );
                    }
                    // Before the store is written: the append that follows
                    // the store write would refuse too, but too late.
                    refuse_if_superseded(&backend, &session, "context add");
                    if let Err(e) =
                        context::handle_add(store, &backend, &session, &key, from_file.as_deref())
                    {
                        // Under the cloud backend the fence can arrive with
                        // the command's own pull, after the check above:
                        // refuse in the same shape, naming the newest member.
                        if crate::engine::persistence::session_superseded(&e).is_some() {
                            refuse_if_superseded(&backend, &session, "context add");
                        }
                        exit_with_error_code(
                            serde_json::json!({
                                "error": e.to_string(),
                                "command": "context add"
                            }),
                            context_write_exit_code(&e),
                        );
                    }
                    // It prints nothing on success; a push the bucket
                    // didn't confirm prints the push object, exit 3.
                    write_contract::finish_quiet();
                    Ok(())
                }
                ContextCommand::Get {
                    session,
                    key,
                    to_file,
                } => {
                    // The log answers a value a lost store write left
                    // behind, without storing it: a read writes nothing
                    // into the session it reads (DESIGN-koto-trusted-removal.md,
                    // Decision 5). The reader's anchor decides where the read
                    // is logged (DESIGN-session-retention.md, Decision 5).
                    let events = context::read_session_log(&backend, &session, &key);
                    let reader_anchor = context::reader_anchor();
                    if let Err(e) = context::handle_get(
                        store,
                        &backend,
                        events.as_deref(),
                        reader_anchor.as_deref(),
                        &session,
                        &key,
                        to_file.as_deref(),
                    ) {
                        context::exit_with_failed_read("context get", &e);
                    }
                    Ok(())
                }
                ContextCommand::Exists { session, key } => {
                    // Three outcomes, not two. Exit 1 stays "not here" so a
                    // caller that branches on success-versus-failure is
                    // unaffected; exit 2 is "not a key at all", which koto
                    // already uses for input the caller must fix.
                    let events = context::read_session_log(&backend, &session, &key);
                    let reader_anchor = context::reader_anchor();
                    match context::handle_exists(
                        store,
                        &backend,
                        events.as_deref(),
                        reader_anchor.as_deref(),
                        &session,
                        &key,
                    ) {
                        context::KeyPresence::Present => crate::exit::exit(0),
                        context::KeyPresence::Absent => crate::exit::exit(1),
                        context::KeyPresence::Unusable(reason) => {
                            exit_with_error_code(
                                serde_json::json!({
                                    "error": reason,
                                    "command": "context exists"
                                }),
                                EXIT_CALLER_ERROR,
                            );
                        }
                    }
                }
                ContextCommand::Remove { session, key } => {
                    // Same refusal as `add`: the removal appends an event, and
                    // a session with no log must not gain a headerless one.
                    if !backend.exists(&session) {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": format!("workflow '{}' not found", session),
                                "command": "context remove"
                            }),
                            EXIT_CALLER_ERROR,
                        );
                    }
                    refuse_if_superseded(&backend, &session, "context remove");
                    if let Err(e) = context::handle_remove(store, &backend, &session, &key) {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": e.to_string(),
                                "command": "context remove"
                            }),
                            context_write_exit_code(&e),
                        );
                    }
                    // It prints nothing on success; a push the bucket
                    // didn't confirm prints the push object, exit 3.
                    write_contract::finish_quiet();
                    Ok(())
                }
                ContextCommand::List { session, prefix } => {
                    let events = backend
                        .exists(&session)
                        .then(|| backend.read_events(&session).ok())
                        .flatten()
                        .map(|(_, events)| events);
                    if let Err(e) =
                        context::handle_list(store, events.as_deref(), &session, prefix.as_deref())
                    {
                        context::exit_with_failed_read("context list", &e);
                    }
                    Ok(())
                }
                ContextCommand::History { session, key } => {
                    // Exit 2 for what the caller must fix: a key that isn't
                    // a usable key, or a session that isn't there. A key the
                    // session never wrote is no error: it prints `[]`. Exit 3
                    // only when the log exists and can't be read.
                    if let Err(e) = crate::session::validate::validate_context_key(&key) {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": e.to_string(),
                                "command": "context history"
                            }),
                            EXIT_CALLER_ERROR,
                        );
                    }
                    if !backend.exists(&session) {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": format!("workflow '{}' not found", session),
                                "command": "context history"
                            }),
                            EXIT_CALLER_ERROR,
                        );
                    }
                    // A cloud session this host holds no copy of: the pull
                    // that refreshes a log never creates one, so say how to
                    // take a copy rather than fail on writing the pull.
                    let state_path = backend
                        .session_dir(&session)
                        .join(crate::session::state_file_name(&session));
                    if !state_path.exists() {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": format!(
                                    "session '{session}' has no copy on this host; take one with \
                                     `koto session resolve {session} --keep remote`, then read \
                                     its history"
                                ),
                                "code": "no_local_copy",
                                "command": "context history"
                            }),
                            EXIT_CALLER_ERROR,
                        );
                    }
                    if let Err(e) = context::handle_history(&backend, &session, &key) {
                        context::exit_with_failed_read("context history", &e);
                    }
                    Ok(())
                }
            }
        }
        Command::Template { subcommand } => match subcommand {
            TemplateSubcommand::Compile {
                source,
                allow_legacy_gates,
            } => {
                let source_path = Path::new(&source);
                let strict = !allow_legacy_gates;
                match compile_cached(source_path, strict) {
                    Ok((cache_path, _)) => {
                        println!("{}", cache_path.display());
                        Ok(())
                    }
                    Err(e) => {
                        exit_with_error(serde_json::json!({
                            "error": e.to_string(),
                            "command": "template compile"
                        }));
                    }
                }
            }
            TemplateSubcommand::Validate { path } => {
                if let Err(e) = validate_compiled_template(&path) {
                    exit_with_error(serde_json::json!({
                        "error": e.to_string(),
                        "command": "template validate"
                    }));
                }
                Ok(())
            }
            TemplateSubcommand::ValidateFeed { log_file } => {
                if let Err(e) = validate_feed::validate_feed(&log_file) {
                    eprintln!("error: {}", e);
                    crate::exit::exit(1);
                }
                Ok(())
            }
            TemplateSubcommand::Export(args) => {
                if let Err(msg) = validate_export_flags(&args) {
                    eprintln!("error: {}", msg);
                    crate::exit::exit(2);
                }

                let compiled = match resolve_template(&args.input) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("error: {}", e);
                        crate::exit::exit(1);
                    }
                };

                let output_bytes = match args.format {
                    ExportFormat::Mermaid => {
                        let raw = crate::export::to_mermaid(&compiled);
                        if args.output.is_some() {
                            // Wrap in fenced code block for GitHub rendering.
                            format!("```mermaid\n{}```\n", raw).into_bytes()
                        } else {
                            // Raw mermaid text for stdout composability.
                            raw.into_bytes()
                        }
                    }
                    ExportFormat::Html => crate::export::generate_html(&compiled),
                };

                if args.check {
                    // --check requires --output (enforced by validate_export_flags)
                    let output_path = args.output.as_ref().unwrap();
                    let path = std::path::Path::new(output_path);
                    match crate::export::check_freshness(&output_bytes, path) {
                        Ok(crate::export::CheckResult::Fresh) => Ok(()),
                        Ok(crate::export::CheckResult::Stale) => {
                            let format_name = match args.format {
                                ExportFormat::Mermaid => "mermaid",
                                ExportFormat::Html => "html",
                            };
                            eprintln!("error: {} is out of date", output_path);
                            eprintln!(
                                "run: koto template export {} --format {} --output {}",
                                args.input, format_name, output_path
                            );
                            crate::exit::exit(1);
                        }
                        Ok(crate::export::CheckResult::Missing) => {
                            let format_name = match args.format {
                                ExportFormat::Mermaid => "mermaid",
                                ExportFormat::Html => "html",
                            };
                            eprintln!("error: {} does not exist", output_path);
                            eprintln!(
                                "run: koto template export {} --format {} --output {}",
                                args.input, format_name, output_path
                            );
                            crate::exit::exit(1);
                        }
                        Err(e) => {
                            eprintln!("error: failed to check {}: {}", output_path, e);
                            crate::exit::exit(1);
                        }
                    }
                } else if let Some(ref output_path) = args.output {
                    std::fs::write(output_path, &output_bytes)
                        .map_err(|e| anyhow::anyhow!("failed to write {}: {}", output_path, e))?;
                    println!("{}", output_path);
                    if args.open {
                        opener::open(output_path).map_err(|e| {
                            anyhow::anyhow!("failed to open {}: {}", output_path, e)
                        })?;
                    }
                    Ok(())
                } else {
                    std::io::stdout().write_all(&output_bytes)?;
                    Ok(())
                }
            }
        },
        Command::Decisions { subcommand } => {
            let backend = build_backend()?;
            match subcommand {
                DecisionsSubcommand::Record {
                    name,
                    with_data,
                    decision,
                } => {
                    refuse_if_unlocated(&backend, &name, "decisions record");
                    refuse_if_superseded(&backend, &name, "decisions record");
                    match with_data {
                        Some(with_data) if !decision.any() => {
                            handle_decisions_record(&backend, name, with_data)
                        }
                        Some(_) => exit_with_error_code(
                            serde_json::json!({
                                "error": "--with-data records a state choice and takes none of \
                                          the decision flags",
                                "code": crate::decisions::codes::INVALID_DECISION,
                                "field": "with_data",
                                "command": "decisions record"
                            }),
                            EXIT_CALLER_ERROR,
                        ),
                        None => decisions::handle_record(&backend, &name, decision),
                    }
                }
                DecisionsSubcommand::List {
                    name,
                    filters,
                    deadline,
                } => {
                    // A read of decision keys reads files only; under the
                    // cloud backend it still goes through the locate check,
                    // which answers for a session imported elsewhere.
                    let new_form = filters.any();
                    if !new_form || matches!(backend, Backend::Cloud(_)) {
                        let read = || Command::Decisions {
                            subcommand: DecisionsSubcommand::List {
                                name: name.clone(),
                                filters: filters.clone(),
                                deadline: deadline.clone(),
                            },
                        };
                        if let Some(served) =
                            locate_or_serve(&backend, &name, "decisions list", read)
                        {
                            return served;
                        }
                    }
                    if new_form {
                        decisions::handle_list(&backend, &name, &filters)
                    } else {
                        handle_decisions_list(&backend, name)
                    }
                }
                DecisionsSubcommand::Show { name, id, deadline } => {
                    if matches!(backend, Backend::Cloud(_)) {
                        let read = || Command::Decisions {
                            subcommand: DecisionsSubcommand::Show {
                                name: name.clone(),
                                id: id.clone(),
                                deadline: deadline.clone(),
                            },
                        };
                        if let Some(served) =
                            locate_or_serve(&backend, &name, "decisions show", read)
                        {
                            return served;
                        }
                    }
                    decisions::handle_show(&backend, &name, &id)
                }
                DecisionsSubcommand::Chain { name } => {
                    // The chain read walks this host's copies only, so a
                    // session imported away isn't served from the bucket's
                    // copy as `show` is: it is refused, naming where it
                    // went. No back-reference is written, since the read
                    // records nothing.
                    if let Err(e) = backend.check_located(&name) {
                        refuse_unlocated(&e, "decisions chain");
                    }
                    decisions::handle_chain(&backend, &name)
                }
                DecisionsSubcommand::BackfillAimedIndex => {
                    decisions::handle_backfill_aimed_index(&backend)
                }
                DecisionsSubcommand::BackfillCopies { session } => {
                    refuse_if_unlocated(&backend, &session, "decisions backfill-copies");
                    decisions::handle_backfill_copies(&backend, &session)
                }
                DecisionsSubcommand::Reverse { name, id, reversal } => {
                    let reverser = reversal.in_session.clone();
                    refuse_if_unlocated(&backend, &reverser, "decisions reverse");
                    refuse_if_superseded(&backend, &reverser, "decisions reverse");
                    decisions::handle_reverse(&backend, &name, &id, reversal)
                }
                DecisionsSubcommand::Answer { name, id, answer } if answer.program.is_some() => {
                    // The program route runs its agent-caller test before
                    // any read, so it locates the raiser and the holder
                    // itself, after that test.
                    decisions::handle_program_answer(&backend, &name, &id, answer)
                }
                DecisionsSubcommand::Answer { name, id, answer } => {
                    let answerer = answer.in_session.clone().unwrap_or_default();
                    refuse_if_unlocated(&backend, &answerer, "decisions answer");
                    refuse_if_superseded(&backend, &answerer, "decisions answer");
                    decisions::handle_answer(&backend, &name, &id, answer)
                }
                DecisionsSubcommand::Readdress {
                    name,
                    id,
                    readdress,
                } => {
                    let recorder = readdress.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions readdress");
                    refuse_if_superseded(&backend, &recorder, "decisions readdress");
                    decisions::handle_readdress(&backend, &name, &id, readdress)
                }
                DecisionsSubcommand::Carry { name, id, carry } => {
                    let recorder = carry.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions carry");
                    refuse_if_superseded(&backend, &recorder, "decisions carry");
                    decisions_lifecycle::handle_carry(&backend, &name, &id, carry)
                }
                DecisionsSubcommand::Moot { name, id, moot } => {
                    let recorder = moot.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions moot");
                    refuse_if_superseded(&backend, &recorder, "decisions moot");
                    decisions_lifecycle::handle_moot(&backend, &name, &id, moot)
                }
                DecisionsSubcommand::Inherit { identity, inherit } => {
                    let recorder = inherit.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions inherit");
                    refuse_if_superseded(&backend, &recorder, "decisions inherit");
                    decisions_handoff::handle_inherit(&backend, &identity, inherit)
                }
                DecisionsSubcommand::Dismiss { identity, dismiss } => {
                    let recorder = dismiss.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions dismiss");
                    refuse_if_superseded(&backend, &recorder, "decisions dismiss");
                    decisions_handoff::handle_dismiss(&backend, &identity, dismiss)
                }
                DecisionsSubcommand::SettleOnIntent { name, id, intent } => {
                    let recorder = intent.in_session.clone();
                    refuse_if_unlocated(&backend, &recorder, "decisions settle-on-intent");
                    refuse_if_superseded(&backend, &recorder, "decisions settle-on-intent");
                    decisions_lifecycle::handle_settle_on_intent(&backend, &name, &id, intent)
                }
                DecisionsSubcommand::Open {
                    person,
                    at,
                    format,
                    gate,
                    deadline,
                } => {
                    decisions::check_open_format(format.as_deref());
                    match (person, at) {
                        (Some(person), Some(at)) if gate => {
                            decisions::handle_owner_gate(&backend, &person, &at, &deadline)
                        }
                        (Some(person), Some(at)) => decisions::handle_open_fleet(
                            &backend,
                            &person,
                            &at,
                            format.as_deref() == Some("v1"),
                            &deadline,
                        ),
                        (Some(person), None) => decisions::handle_open(&backend, &person),
                        (None, Some(at)) => decisions::handle_open_at(&backend, &at),
                        (None, None) => unreachable!("clap requires --person or --at"),
                    }
                }
                DecisionsSubcommand::Precedent {
                    person,
                    chain,
                    label,
                } => decisions::handle_precedent(&backend, &person, &chain, label.as_deref()),
                DecisionsSubcommand::History { identity } => {
                    decisions::handle_history(&backend, &identity)
                }
                DecisionsSubcommand::Raised { name, format } => {
                    decisions::handle_raised(&backend, &name, format.as_deref())
                }
                DecisionsSubcommand::Attempts { args } => {
                    decisions::handle_attempts(&backend, &args)
                }
                DecisionsSubcommand::Copies { args } => decisions::handle_copies(&backend, &args),
                DecisionsSubcommand::Content { action } => match action {
                    decisions::ContentAction::Write { name, id, file } => {
                        refuse_if_unlocated(&backend, &name, "decisions content write");
                        refuse_if_superseded(&backend, &name, "decisions content write");
                        decisions::handle_content_write(&backend, &name, &id, &file)
                    }
                    decisions::ContentAction::Read { identity, .. } => {
                        decisions::handle_content_read(&backend, &identity)
                    }
                },
            }
        }
        Command::Overrides { subcommand } => {
            let backend = build_backend()?;
            match subcommand {
                overrides::OverridesSubcommand::Record {
                    name,
                    gate,
                    rationale,
                    with_data,
                    decider,
                } => {
                    refuse_if_unlocated(&backend, &name, "overrides record");
                    refuse_if_superseded(&backend, &name, "overrides record");
                    overrides::handle_overrides_record(
                        &backend, name, gate, rationale, with_data, decider,
                    )
                }
                overrides::OverridesSubcommand::List { name } => {
                    let read = || Command::Overrides {
                        subcommand: overrides::OverridesSubcommand::List { name: name.clone() },
                    };
                    if let Some(served) = locate_or_serve(&backend, &name, "overrides list", read) {
                        return served;
                    }
                    overrides::handle_overrides_list(&backend, name)
                }
            }
        }
        Command::Disputes { subcommand } => {
            let backend = build_backend()?;
            disputes::handle(&backend, subcommand)
        }
        Command::Wait { subcommand } => {
            let backend = build_backend()?;
            wait::handle(&backend, subcommand)
        }
        Command::Owner {
            subcommand: OwnerSubcommand::Trust(args),
        } => owner::handle(args),
        Command::Review { subcommand } => {
            let backend = build_backend()?;
            review::handle(&backend, subcommand)
        }
        Command::Config { subcommand } => handle_config(subcommand),
        Command::Decider { subcommand } => match subcommand {
            // The one decider verb that writes to a session. A future verb
            // that writes to one is wired here, with a backend, as well as in
            // decider::handle's match.
            decider::DeciderCommand::Answer(args) => {
                let backend = build_backend()?;
                decider_answer::handle_answer(&backend, args)
            }
            other => decider::handle(other),
        },
        Command::Workspace { subcommand } => {
            let backend = build_backend()?;
            match subcommand {
                WorkspaceCommand::Prune {
                    root,
                    dry_run,
                    yes,
                    confirm_short_retention,
                    force,
                } => workspace::handle_prune(
                    &backend,
                    root,
                    dry_run,
                    yes,
                    confirm_short_retention,
                    force,
                ),
            }
        }
        Command::Dashboard(args) => {
            let backend = build_backend()?;
            dashboard::run(args, backend)
        }
    }
}

/// Handle `koto config` subcommands.
fn handle_config(subcommand: ConfigCommand) -> Result<()> {
    use crate::config;

    match subcommand {
        ConfigCommand::Get { key } if key == "machine.name" => {
            // User-level only: read straight from the user file, never
            // through the user and project merge.
            match crate::session::version::user_config_machine_name() {
                Some(toml::Value::String(name)) => {
                    println!("{}", name);
                    Ok(())
                }
                Some(other) => {
                    println!("{}", other);
                    Ok(())
                }
                None => crate::exit::exit(1),
            }
        }
        ConfigCommand::Get { key } => {
            let resolved = config::resolve::load_config()?;
            config::warn_if_request_store_recursion_reserved(&resolved);
            match config::get_value(&resolved, &key) {
                Some(value) => {
                    println!("{}", value);
                    Ok(())
                }
                None => {
                    crate::exit::exit(1);
                }
            }
        }
        ConfigCommand::Set { key, value, user } => {
            if user {
                config::resolve::ensure_koto_dir()?;
                let path = config::resolve::user_config_path()
                    .ok_or_else(|| anyhow::anyhow!("could not determine the koto root"))?;
                let mut doc = config::resolve::load_toml_value(&path)?;
                config::set_value_in_toml(&mut doc, &key, &value)
                    .map_err(|e| anyhow::anyhow!("{}", e))?;
                config::resolve::write_user_toml_value(&path, &doc)?;
            } else {
                // The project file: created and trusted, or edited when it
                // is trusted as it stands, and the bytes written trusted.
                config::trust::set_project_key(
                    config::resolve::user_config_path().as_deref(),
                    &key,
                    &value,
                )?;
            }
            Ok(())
        }
        ConfigCommand::Unset { key, user } => {
            if user {
                let path = config::resolve::user_config_path()
                    .ok_or_else(|| anyhow::anyhow!("could not determine the koto root"))?;
                let mut doc = config::resolve::load_toml_value(&path)?;
                config::unset_value_in_toml(&mut doc, &key)
                    .map_err(|e| anyhow::anyhow!("{}", e))?;
                config::resolve::write_user_toml_value(&path, &doc)?;
            } else {
                if key == "machine.name" {
                    anyhow::bail!("key 'machine.name' can only be set in user config (--user)");
                }
                config::trust::unset_project_key(
                    config::resolve::user_config_path().as_deref(),
                    &key,
                )?;
            }
            Ok(())
        }
        ConfigCommand::Trust => {
            let report = config::trust::trust_here(config::resolve::user_config_path().as_deref())?;
            print!("{}", config::trust::render_trust_report(&report));
            Ok(())
        }
        ConfigCommand::Sink { json } => sink_check::run(json),
        ConfigCommand::Untrust => {
            if config::trust::untrust_here()? {
                println!("This directory's project config is no longer trusted.");
            } else {
                eprintln!("note: this directory's project config wasn't trusted");
            }
            Ok(())
        }
        ConfigCommand::List { json } => {
            let resolved = config::resolve::load_config()?;
            let mut redacted = config::redact(&resolved);
            // The retention settings print with the values they resolve
            // to, defaults included, since a default is what applies.
            redacted.retention = resolved.retention.resolved_for_display();
            // Where each session and retention setting came from, beside
            // the tables and never inside them: one `origins` field in
            // JSON, comment lines in TOML, so the tables read exactly as
            // before.
            if json {
                let mut value = serde_json::to_value(&redacted)?;
                if let Some(map) = value.as_object_mut() {
                    let mut origins = config::session_env::origins_json(&resolved);
                    if let Some(o) = origins.as_object_mut() {
                        config::retention::origins_json(&resolved.retention, o);
                    }
                    map.insert("origins".to_string(), origins);
                    map.insert(
                        "project_config".to_string(),
                        resolved.project_config.to_json(),
                    );
                }
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("{}", toml::to_string_pretty(&redacted)?);
                print!("{}", config::session_env::origins_toml(&resolved));
                print!("{}", config::retention::origins_toml(&resolved.retention));
                print!("{}", resolved.project_config.to_toml_comments());
            }
            Ok(())
        }
    }
}

/// Handle the `koto init` command.
///
/// Thin wrapper over [`init_child_from_parent`]: performs the CLI-only
/// validations (workflow name, parent existence, best-effort collision
/// pre-check) and then delegates the actual compile + resolve + atomic
/// state-file write to the helper. Any [`TaskSpawnError`] returned by
/// the helper is mapped back onto the CLI's existing exit codes:
///
/// - `SpawnErrorKind::Collision` → "workflow already exists" at exit 1.
/// - variable-resolution failures (messages prefixed with
///   [`init_child::VAR_RESOLUTION_MSG_PREFIX`]) → exit 2, matching the
///   legacy behavior where malformed / unknown / missing vars were
///   classified as caller errors.
/// - every other kind → exit 1 with the helper's message verbatim.
///
/// The helper re-reads the template from the compile cache and
/// re-resolves `--var` bindings; `handle_init` no longer duplicates
/// that work. The initial state is recovered from the on-disk header
/// after a successful spawn so the JSON `{ name, state }` stdout line
/// stays byte-compatible with the previous implementation.
/// Derive a default intent string for a session that was created without an
/// explicit `--intent`, from the compiled `template`:
///
/// 1. the template `description` (first non-empty line), else
/// 2. the initial state's `directive` (first non-empty line), else
/// 3. the template `name`.
///
/// Returns `None` only when all three are empty (a degenerate template), so a
/// caller can skip recording.
fn derive_default_intent(template: &CompiledTemplate) -> Option<String> {
    let first_line = |s: &str| -> Option<String> {
        s.lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .map(|l| l.to_string())
    };

    if let Some(desc) = first_line(&template.description) {
        return Some(desc);
    }
    if let Some(state) = template.states.get(&template.initial_state) {
        if let Some(directive) = first_line(&state.directive) {
            return Some(directive);
        }
    }
    if !template.name.is_empty() {
        return Some(template.name.clone());
    }
    None
}

/// Record a default `IntentUpdated` event for a freshly initialized session
/// that had no explicit `--intent`. Best-effort: reads the just-written
/// `WorkflowInitialized` event for the template path, derives a default intent,
/// and appends it. Failures are logged as warnings and never abort init.
fn record_default_intent(backend: &dyn SessionBackend, name: &str) {
    let (header, events) = match backend.read_events(name) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("warning: failed to read session for default intent: {}", e);
            return;
        }
    };

    // Resolve the (possibly session-relative) template path the same way the
    // dashboard does, so this works regardless of how the artifact was stored.
    let session_dir = backend.session_dir(name);
    let Some(machine_state) =
        crate::engine::persistence::derive_machine_state(&header, &events, &session_dir)
    else {
        return;
    };

    let template = match load_compiled_template(&machine_state.template_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("warning: failed to load template for default intent: {}", e);
            return;
        }
    };

    if let Some(intent) = derive_default_intent(&template) {
        if let Err(e) = session::record_intent(backend, name, &intent) {
            eprintln!("warning: failed to record default intent: {}", e);
        }
    }
}

/// Best-effort staleness clause for `koto init`'s two collision paths
/// (the pre-check and the `SpawnErrorKind::Collision` handler in
/// [`handle_init`]).
///
/// Reads the colliding session's header via `backend.read_header`,
/// runs it through [`crate::engine::template_source_status::check_template_source_dir`],
/// and when the recorded `template_source_dir` is confirmed stale
/// (`exists: false`), returns `Some` clause built from
/// [`crate::engine::template_source_status::format_stale_template_source_note`]
/// (gated on `backend.is_cloud()`) plus the recorded path. Both callers
/// append this to whichever base "already exists" message they already
/// emit -- this single shared function is what guarantees the appended
/// clause is identical between the two paths for the same underlying
/// condition, per the design's Implicit Decision (the two base messages
/// themselves are intentionally *not* unified).
///
/// Returns `None` -- leaving the caller's base message unmodified -- in
/// every other case: the header can't be read (e.g. a corrupt state
/// file; this must never crash or replace the existing "already exists"
/// error with a different one), there is no recorded
/// `template_source_dir`, or the recorded directory still exists.
fn stale_template_source_dir_clause(backend: &Backend, name: &str) -> Option<String> {
    use crate::engine::template_source_status::{
        check_template_source_dir, format_stale_template_source_note,
    };

    let header = backend.read_header(name).ok()?;
    let status = check_template_source_dir(&header)?;
    if status.exists {
        return None;
    }
    Some(format!(
        " ({}: {})",
        format_stale_template_source_note(backend.is_cloud()),
        status.path.display()
    ))
}

/// Add an `environment` object to a `koto init` response when recording
/// the session's environment dropped `PATH` entries or left a fixed value
/// unset (DESIGN-koto-fixed-environment.md). `report` is what the header
/// writer returned: `None` when the record was copied from a parent, so
/// there is nothing to report. Names and path text only; no value of a
/// credential-carrying variable.
pub(crate) fn add_environment_report(
    out: &mut serde_json::Value,
    report: Option<&crate::engine::command_env::RecordReport>,
) {
    if let Some(report) = report.filter(|r| !r.is_empty()) {
        out["environment"] = report.to_json();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_init(
    backend: &Backend,
    name: &str,
    template: &str,
    vars: &[String],
    parent: Option<&str>,
    intent: Option<&str>,
    execution_dir: Option<&Path>,
    legacy_environment: bool,
    dispatched_by: Option<&str>,
) -> Result<()> {
    let (initial_state, environment_report) = create_session(
        backend,
        name,
        template,
        vars,
        parent,
        intent,
        execution_dir,
        legacy_environment,
        dispatched_by,
        None,
        None,
    )?;
    let mut out = serde_json::json!({
        "name": name,
        "state": initial_state
    });
    add_environment_report(&mut out, environment_report.as_ref());
    session_anchor::point_from_env(backend, name, &mut out, false);
    write_contract::emit_value(&out);
    Ok(())
}

/// [`handle_init`]'s work short of printing: check the name, create the
/// session, record its intent, continues relation and dispatched-by link,
/// and return its initial state with the environment report. A refusal
/// prints its error and exits, as `koto init` always has. `session_id`, for
/// a top-level session only, is the header's id instead of a fresh one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_session(
    backend: &Backend,
    name: &str,
    template: &str,
    vars: &[String],
    parent: Option<&str>,
    intent: Option<&str>,
    execution_dir: Option<&Path>,
    legacy_environment: bool,
    dispatched_by: Option<&str>,
    continues: Option<&session::ContinuesTarget>,
    session_id: Option<&str>,
) -> Result<(String, Option<crate::engine::command_env::RecordReport>)> {
    // Validate workflow name before any filesystem operation.
    if let Err(msg) = crate::discover::validate_workflow_name(name) {
        exit_with_error_code(
            serde_json::json!({
                "error": msg,
                "command": "init",
                "allowed_pattern": "^[a-zA-Z0-9][a-zA-Z0-9._-]*$"
            }),
            2,
        );
    }

    // Validate parent workflow exists, if specified.
    if let Some(parent_name) = parent {
        if !backend.exists(parent_name) {
            exit_with_error(serde_json::json!({
                "error": format!("parent workflow '{}' not found", parent_name),
                "command": "init"
            }));
        }
    }

    // The session `--supersede` fenced before it came here.
    let fenced = session_id.and(continues).map(|target| target.pred.as_str());

    // Best-effort pre-check for "already exists". The atomic
    // `init_state_file` inside the helper is the authoritative
    // collision detector (handles the racers case), but emitting the
    // pre-check error here keeps the error message identical in the
    // common path and avoids paying compile cost when we already know
    // the session exists.
    if exists_or_refuse(backend, name, "init") {
        if let Some(pred) = fenced {
            init_supersede::refuse_name_taken(name, pred);
        }
        let base = format!(
            "workflow '{}' already exists; run `koto session cleanup {}` to reuse the name, \
             or `koto cancel --cleanup {}` to stop a running workflow first",
            name, name, name
        );
        let error = match stale_template_source_dir_clause(backend, name) {
            Some(clause) => format!("{}{}", base, clause),
            None => base,
        };
        exit_with_error(serde_json::json!({
            "error": error,
            "command": "init"
        }));
    }

    // Delegate to the shared helper. We allocate a fresh cache for
    // this one call since the CLI path never spawns siblings — the
    // scheduler is the only caller that benefits from reusing a cache
    // across multiple `init_child_from_parent` invocations.
    let mut cache = TemplateCompileCache::new();
    let template_path = Path::new(template);
    // `None` for spawn_entry: the top-level `koto init` path (even with
    // `--parent`) is a manual workflow creation, not a batch spawn. The
    // R8 spawn-time immutability snapshot is populated only by the
    // future batch scheduler, which calls this helper directly with
    // `Some(..)`.
    let registered = std::cell::Cell::new(false);
    let created = match (parent, session_id) {
        // A child registers in its parent's log, under the parent's lock,
        // before it exists, and isn't created when that write fails
        // (DESIGN-parent-child-list.md).
        (Some(parent_name), _) => init_child::init_child_from_parent_registered(
            backend,
            parent_name,
            name,
            template_path,
            vars,
            &mut cache,
            execution_dir,
            legacy_environment,
            &|| {
                let id = crate::cli::child_list::register_unbatched(backend, parent_name, name)?;
                registered.set(true);
                Ok(id)
            },
        ),
        (None, Some(id)) => init_child::init_session_with_id(
            backend,
            name,
            template_path,
            vars,
            &mut cache,
            execution_dir,
            legacy_environment,
            id,
        ),
        (None, None) => init_child::init_child_from_parent_at(
            backend,
            None,
            name,
            template_path,
            vars,
            &mut cache,
            None,
            execution_dir,
            legacy_environment,
        ),
    };
    let environment_report = match created {
        Ok(value) => value,
        Err(err) => {
            match err.kind {
                SpawnErrorKind::Collision => {
                    // Match the pre-check's error text so callers can rely
                    // on a stable "already exists" string regardless of
                    // which detector fired. The staleness clause (if any)
                    // is appended via the same shared helper the pre-check
                    // uses, so the clause itself is identical between the
                    // two paths even though their base messages differ.
                    if let Some(pred) = fenced {
                        init_supersede::refuse_name_taken(name, pred);
                    }
                    let mut base = format!("workflow '{}' already exists", name);
                    if let Some(parent_name) = parent.filter(|_| registered.get()) {
                        // This command wrote to the parent's log only, and
                        // nothing to `name`: the child's registration, after
                        // those of older children the parent didn't list yet.
                        crate::session::store_context::error_names_own_writes();
                        base.push_str(&format!(
                            "; another command created it while this one ran, and the log of \
                             parent '{}' keeps the child registration this command wrote for it",
                            parent_name
                        ));
                    }
                    let error = match stale_template_source_dir_clause(backend, name) {
                        Some(clause) => format!("{}{}", base, clause),
                        None => base,
                    };
                    exit_with_error(serde_json::json!({
                        "error": error,
                        "command": "init"
                    }));
                }
                _ => {
                    // Variable-resolution failures are caller errors (exit
                    // 2); everything else is a runtime/IO/compile failure
                    // (exit 1), matching the legacy implementation.
                    let is_var_error = matches!(err.kind, SpawnErrorKind::TemplateCompileFailed)
                        && err
                            .message
                            .starts_with(init_child::VAR_RESOLUTION_MSG_PREFIX);
                    let mut body = serde_json::json!({
                        "error": if is_var_error {
                            err.message
                                .strip_prefix(init_child::VAR_RESOLUTION_MSG_PREFIX)
                                .unwrap_or(&err.message)
                                .to_string()
                        } else {
                            err.message.clone()
                        },
                        "command": "init"
                    });
                    // A typed refusal (`invalid_var`, `duplicate_var`,
                    // `unknown_var`) adds its code and fields beside `error`.
                    if let (Some(var_error), Some(obj)) = (&err.var_error, body.as_object_mut()) {
                        obj.extend(var_error.fields());
                    }
                    if is_var_error {
                        exit_with_error_code(body, 2);
                    } else {
                        exit_with_error(body);
                    }
                }
            }
        }
    };

    // If --intent was provided, append an IntentUpdated event. Otherwise,
    // record a default intent derived from the template so the session
    // self-names (R8).
    if let Some(intent_str) = intent {
        if let Err(e) = session::record_intent(backend, name, intent_str) {
            // Non-fatal: log a warning but do not abort the init.
            eprintln!("warning: failed to record intent: {}", e);
        }
    } else {
        record_default_intent(backend, name);
    }

    // `--parent`: the child's parent link, in the new session only, so a
    // pinned child stays reported as the parent's once its lineage is gone
    // (koto#461). A failed write costs only that report, so it warns.
    if let Some(p) = parent {
        if let Err(e) = crate::session::parent_link::write(backend, name, p) {
            eprintln!("warning: could not record that '{name}' is a child of '{p}': {e:#}");
        }
    }
    // `--continues`, checked before anything was written: the relation, in
    // the new session only, before the session is reported.
    if let Some(target) = continues {
        session::record_continues_at_init(backend, name, target);
    }
    // `--dispatched-by`, validated before anything was written: a link in
    // the new session only.
    if let Some(dispatcher) = dispatched_by {
        session::record_dispatched_by(backend, name, dispatcher);
    }

    // Recover the initial state by reading back the header/events we
    // just wrote. This keeps the CLI's JSON output (`{name, state}`)
    // byte-compatible with the previous implementation without
    // extending the helper's return type just for this one consumer.
    let (_header, events) = backend
        .read_events(name)
        .map_err(|e| anyhow::anyhow!("failed to read newly initialized workflow: {}", e))?;
    let initial_state = events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "newly initialized workflow {:?} has no Transitioned event",
                name
            )
        })?;
    Ok((initial_state, environment_report))
}

/// Handle the inline `koto init <name> --from-stdin` path.
///
/// Mirrors [`handle_init`]'s CLI responsibilities — name validation,
/// collision pre-check, intent recording, and the `{ name, state }` JSON
/// stdout line — but bridges a stdin definition through the strict inline
/// engine seam ([`init_child::init_inline_from_stdin_bytes`]) instead of a
/// `--template` file path.
///
/// Error mapping:
/// - invalid workflow name / variable-resolution failure → exit 2 (caller
///   error), matching the file path.
/// - already-exists → exit 1 with the same "already exists" guidance.
/// - strict-validation / compile failure → exit 1; the message is the
///   compiler's verbatim error, which names the failing element (state /
///   transition / gate) rather than a generic "invalid template".
///
/// `created` runs once the session exists and before it is reported: the
/// caller's `--continues` relation.
#[allow(clippy::too_many_arguments)]
fn handle_init_inline(
    backend: &dyn SessionBackend,
    name: &str,
    source_bytes: &[u8],
    vars: &[String],
    intent: Option<&str>,
    execution_dir: Option<&Path>,
    legacy_environment: bool,
    created: &dyn Fn(),
) -> Result<()> {
    // Validate workflow name before any filesystem operation. Guards
    // `<name>` against path traversal (no `/`, `..`, or `~`).
    if let Err(msg) = crate::discover::validate_workflow_name(name) {
        exit_with_error_code(
            serde_json::json!({
                "error": msg,
                "command": "init",
                "allowed_pattern": "^[a-zA-Z0-9][a-zA-Z0-9._-]*$"
            }),
            2,
        );
    }

    // Best-effort collision pre-check (the atomic init_state_file inside
    // the seam is still authoritative for the racers case).
    if exists_or_refuse(backend, name, "init") {
        exit_with_error(serde_json::json!({
            "error": format!(
                "workflow '{}' already exists; run `koto session cleanup {}` to reuse the name, \
                 or `koto cancel --cleanup {}` to stop a running workflow first",
                name, name, name
            ),
            "command": "init"
        }));
    }

    let environment_report = match init_child::init_inline_from_stdin_bytes(
        backend,
        name,
        source_bytes,
        vars,
        execution_dir,
        legacy_environment,
    ) {
        Ok(value) => value,
        Err(e) => {
            // Variable-resolution failures are caller errors (exit 2); a
            // strict-compile / validation failure or any I/O error is exit 1.
            // The seam prefixes var-resolution errors so we can classify them
            // the same way the file path does.
            let msg = e.to_string();
            let is_var_error = msg.starts_with(init_child::VAR_RESOLUTION_MSG_PREFIX);
            let mut body = serde_json::json!({
                "error": if is_var_error {
                    msg.strip_prefix(init_child::VAR_RESOLUTION_MSG_PREFIX)
                        .unwrap_or(&msg)
                        .to_string()
                } else {
                    msg.clone()
                },
                "command": "init"
            });
            if let (Some(var_error), Some(obj)) =
                (e.downcast_ref::<VarError>(), body.as_object_mut())
            {
                obj.extend(var_error.fields());
            }
            if is_var_error {
                exit_with_error_code(body, 2);
            } else {
                exit_with_error(body);
            }
        }
    };

    // If --intent was provided, append an IntentUpdated event. Otherwise,
    // record a default intent derived from the template (R8).
    if let Some(intent_str) = intent {
        if let Err(e) = session::record_intent(backend, name, intent_str) {
            eprintln!("warning: failed to record intent: {}", e);
        }
    } else {
        record_default_intent(backend, name);
    }
    // The caller's links (`--continues`), written before the session is
    // reported.
    created();

    // Recover the initial state for the `{ name, state }` stdout line,
    // identical to the file path.
    let (_header, events) = backend
        .read_events(name)
        .map_err(|e| anyhow::anyhow!("failed to read newly initialized workflow: {}", e))?;
    let initial_state = events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::Transitioned { to, .. } => Some(to.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "newly initialized workflow {:?} has no Transitioned event",
                name
            )
        })?;

    let mut out = serde_json::json!({
        "name": name,
        "state": initial_state
    });
    add_environment_report(&mut out, environment_report.as_ref());
    session_anchor::point_from_env(backend, name, &mut out, false);
    write_contract::emit_value(&out);
    Ok(())
}

/// Handle the `koto rewind` command.
fn handle_rewind(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    name: &str,
    rationale: Option<String>,
) -> Result<()> {
    if !backend.exists(name) {
        exit_with_error(serde_json::json!({
            "error": format!("workflow '{}' not found", name),
            "command": "rewind"
        }));
    }

    let (header, events) = match backend.read_events(name) {
        Ok(result) => result,
        Err(err) => {
            let code = exit_code_for_engine_error(&err);
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "rewind"
                }),
                code,
            );
        }
    };

    // Find the current state and the state to rewind to.
    let state_changing: Vec<&crate::engine::types::Event> = events
        .iter()
        .filter(|e| {
            matches!(
                e.payload,
                EventPayload::Transitioned { .. }
                    | EventPayload::DirectedTransition { .. }
                    | EventPayload::Rewound { .. }
            )
        })
        .collect();

    if state_changing.len() <= 1 {
        exit_with_error(serde_json::json!({
            "error": "already at initial state, cannot rewind",
            "command": "rewind"
        }));
    }

    let current_state = derive_state_from_log(&events).unwrap_or_default();
    let prev_event = state_changing[state_changing.len() - 2];
    let prev_state = match &prev_event.payload {
        EventPayload::Transitioned { to, .. } => to.clone(),
        EventPayload::DirectedTransition { to, .. } => to.clone(),
        EventPayload::Rewound { to, .. } => to.clone(),
        _ => unreachable!(),
    };

    // The `from` state is the state we're rewinding FROM (current state
    // before rewind).
    let from_state = current_state;

    // A wait the state being rewound out of recorded ends `transition`
    // before the rewind is recorded (crate::engine::wait_on_entry).
    let rewind_template = crate::engine::persistence::derive_machine_state(
        &header,
        &events,
        &backend.session_dir(name),
    )
    .and_then(|m| load_compiled_template(&m.template_path).ok());

    // Only a rewind out of a state that materializes children opens a new
    // epoch (DESIGN-parent-child-list.md, Decision 3). Any other leaves the
    // epoch, the registered children and their collected results current, so
    // a parent rewound toward its batch from a later state finds them again.
    // The event records which it was, since the log doesn't carry the
    // template; with no template to read, the log's batch records decide, as
    // they do for an event an older koto wrote.
    let has_hook = rewind_template
        .as_ref()
        .map(|t| crate::cli::batch::state_has_materialize_children(t, &from_state));
    let opens_epoch =
        has_hook.unwrap_or_else(|| crate::cli::child_list::ran_a_batch(&events, &from_state));
    let rewind_payload = EventPayload::Rewound {
        from: from_state,
        to: prev_state.clone(),
        rationale,
        opens_epoch: has_hook,
    };

    // A rewind renames no child, so when it opens an epoch, a batch parent
    // still read by the header scan has its children registered first, in the
    // epoch they belong to; the new epoch then starts with none of them.
    // Nothing is written when that fails.
    if opens_epoch {
        if let Err(e) = crate::cli::child_list::backfill_before_rewind(backend, name, &events) {
            exit_with_error(serde_json::json!({
                "error": format!(
                    "the rewind was not recorded: registering the parent's children first \
                     failed: {:#}",
                    e
                ),
                "command": "rewind"
            }));
        }
    }

    if let Err(e) = crate::engine::wait_on_entry::end_before_leaving(
        backend,
        name,
        &rewind_payload,
        rewind_template.as_ref(),
    ) {
        exit_with_error(serde_json::json!({
            "error": e.to_string(),
            "command": "rewind"
        }));
    }

    if let Err(e) = backend.append_event(name, &rewind_payload, &now_iso8601()) {
        exit_with_error(serde_json::json!({
            "error": e.to_string(),
            "command": "rewind"
        }));
    }

    // Clear the rewound-to state's `clear_on_entry` keys before the response
    // goes out. A rewind always enters the state again, so it owes a clearing
    // whenever the state declares keys. A failure leaves no record, and the
    // state's next tick clears them before anything reads context.
    clear_after_rewind(backend, context_store, name, &header, &events, &prev_state);

    // A waiter rewound out of its pool state leaves the queue now.
    release_left_pool_waits(backend, name, &events);

    // A rewind moves no child. When it opened an epoch, the old epoch's
    // children stay at their names, registered in the epoch they ran in, and
    // the new epoch's spawns take the first free name. `epoch` is the one
    // the workflow is in now.
    let epoch = crate::cli::child_list::current_epoch(&events) + u64::from(opens_epoch);

    // Every session linked to the parent, as before: the old epoch's
    // children are still linked, since nothing moved them.
    // `koto workflows --children <parent> --epoch <N>` lists one epoch's.
    let children = query_children(backend, name);

    let response = serde_json::json!({
        "name": name,
        "state": prev_state,
        "children": children,
        "epoch": epoch,
    });

    write_contract::emit_value(&response);
    Ok(())
}

/// Take the session out of every pool queue it waits in for a state it is no
/// longer in, and record `pool_released` with reason `left_state` for each
/// (PRD R12). A transition, a rewind or completion moves the session out of
/// the state it queued in; this runs before the command that did it returns,
/// so the pool's queue file no longer lists it once it has. The open waits
/// come from the log, which names each one's pool and workspace, so nothing
/// is created.
///
/// A background run still going in a state the session left is stopped the
/// same way, as `koto cancel` stops one, and recorded `cancelled`: a run
/// never keeps its slot for a state nobody is in (DESIGN-host-resource-pools.md,
/// "Tick flow for a pooled action").
///
/// `before` is the log as the command found it. A wait is recorded only by
/// a tick that stops queued, and a run only by the tick that started it, so
/// either one the command could have left is already there; when `before`
/// holds neither, the log isn't read again and a session that never queued
/// or ran in the background pays nothing.
fn release_left_pool_waits(
    backend: &dyn SessionBackend,
    name: &str,
    before: &[crate::engine::types::Event],
) {
    let unfinished_run =
        cfg!(unix) && crate::engine::types::unsettled_background_run(before).is_some();
    if crate::pool::guard::open_waits(before).is_empty() && !unfinished_run {
        return;
    }
    let Ok((_, events)) = backend.read_events(name) else {
        return;
    };
    let current = derive_state_from_log(&events).unwrap_or_default();
    #[cfg(unix)]
    if unfinished_run {
        let settled = crate::engine::background::settle_unfinished(
            &events,
            &backend.session_dir(name),
            &|state| state != current,
        );
        if let Some((status, run_id, _)) = settled.in_flight {
            eprintln!(
                "warning: background run {run_id} of a state this session left is {status}; \
                 its processes keep their slot until they exit"
            );
        }
        for payload in settled.events {
            if let Err(e) = backend.append_event(name, &payload, &now_iso8601()) {
                eprintln!("warning: could not record stopping a background run: {e}");
            }
        }
    }
    let waits = crate::pool::guard::open_waits(&events);
    if waits.is_empty() {
        return;
    }
    let koto_root = crate::koto_home::koto_home();
    for wait in waits.into_iter().filter(|w| w.state != current) {
        if let Some(root) = &koto_root {
            match crate::pool::store::leave_queue(root, &wait.pool, name, &wait.workspace) {
                Ok(true) => {}
                Ok(false) => eprintln!(
                    "warning: pool {:?}'s queue was busy; the entry of state {:?} \
                     stays until it lapses",
                    wait.pool, wait.state
                ),
                Err(e) => eprintln!(
                    "warning: could not leave pool {:?}'s queue ({e}); the entry \
                     of state {:?} stays until it lapses",
                    wait.pool, wait.state
                ),
            }
        }
        let released = EventPayload::PoolReleased(crate::engine::types::PoolReleased {
            state: wait.state,
            pool: wait.pool,
            reason: "left_state".to_string(),
            run_id: None,
        });
        if let Err(e) = backend.append_event(name, &released, &now_iso8601()) {
            eprintln!("warning: could not record leaving a pool queue: {e}");
        }
    }
}

/// Stop the session's live background runners and take it out of every
/// pool queue it waits in, for `koto cancel` and session removal (PRD R23),
/// before the command returns. Returns the events that record it: a stopped
/// run's `background_finished` and `pool_released` with `cancelled` (or the
/// outcome of a run that had already ended), and `pool_released` with
/// `cancelled` for each queue left. A removal has no log left to append
/// them to and drops them.
///
/// An orphaned run is left alone, since koto never signals its survivors;
/// they keep their slot until they exit.
#[cfg(unix)]
fn stop_session_pool_work(
    backend: &dyn SessionBackend,
    name: &str,
    events: &[crate::engine::types::Event],
) -> Vec<EventPayload> {
    let settled =
        crate::engine::background::settle_unfinished(events, &backend.session_dir(name), &|_| true);
    if let Some((status, run_id, _)) = &settled.in_flight {
        eprintln!(
            "warning: background run {run_id} is {status} and was not stopped; its processes \
             keep their slot until they exit"
        );
    }
    let mut out = settled.events;
    let waits = crate::pool::guard::open_waits(events);
    let koto_root = crate::koto_home::koto_home();
    for wait in waits {
        if let Some(root) = &koto_root {
            match crate::pool::store::leave_queue(root, &wait.pool, name, &wait.workspace) {
                Ok(true) => {}
                Ok(false) => eprintln!(
                    "warning: pool {:?}'s queue was busy; the entry stays until it lapses",
                    wait.pool
                ),
                Err(e) => eprintln!(
                    "warning: could not leave pool {:?}'s queue ({e}); the entry stays until \
                     it lapses",
                    wait.pool
                ),
            }
        }
        out.push(EventPayload::PoolReleased(
            crate::engine::types::PoolReleased {
                state: wait.state,
                pool: wait.pool,
                reason: "cancelled".to_string(),
                run_id: None,
            },
        ));
    }
    out
}

/// Perform the clearing a rewind into `state` owes, warning on failure.
/// The template comes from the session's own log, as `koto status` finds it.
fn clear_after_rewind(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    name: &str,
    header: &crate::engine::types::StateFileHeader,
    events: &[crate::engine::types::Event],
    state: &str,
) {
    let session_dir = backend.session_dir(name);
    let Some(machine_state) =
        crate::engine::persistence::derive_machine_state(header, events, &session_dir)
    else {
        return;
    };
    let keys = match load_compiled_template(&machine_state.template_path) {
        Ok(t) => t
            .states
            .get(state)
            .map(|s| s.clear_on_entry.clone())
            .unwrap_or_default(),
        Err(e) => {
            eprintln!(
                "warning: could not load the template to clear state {:?}'s keys: {}; \
                 its next tick clears them",
                state, e
            );
            return;
        }
    };
    if let Err(e) =
        crate::engine::clear_on_entry::apply_from_log(backend, context_store, name, state, &keys)
    {
        eprintln!(
            "warning: clearing the context keys of state {:?} failed: {}; \
             the next tick clears them",
            state, e
        );
    }
}

/// Take the parent's state-file lock for a tick on a batching state, or exit
/// with the error a caller can act on: `BatchError::ConcurrentTick` when
/// another tick holds it, a persistence error otherwise. Every path that
/// reads, decides and writes a batch record holds this lock, which is what
/// keeps that record to one per completed batch.
#[cfg(unix)]
fn lock_batch_parent_or_exit(
    backend: &dyn SessionBackend,
    name: &str,
) -> crate::session::SessionLock {
    match backend.lock_state_file(name) {
        Ok(guard) => guard,
        Err(SessionError::Locked { holder_pid }) => {
            let err = crate::cli::batch_error::BatchError::ConcurrentTick { holder_pid };
            let code = err.exit_code();
            exit_with_error_code(err.to_envelope(), code);
        }
        Err(e) => {
            let ne = crate::cli::next_types::NextError {
                code: crate::cli::next_types::NextErrorCode::PersistenceError,
                message: format!("failed to acquire state file lock: {}", e),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    }
}

/// Decide whether a workflow state's entry into `handle_next` must be
/// serialized behind an advisory flock on the parent state file.
///
/// The "batch-scoped parent" concept lives in the batch-child-spawning
/// design (Decision 12): when a parent state materializes children, two
/// concurrent `koto next` ticks on the same parent can race the
/// scheduler's read-decide-write cycle and spawn duplicate children or
/// double-count completions. Such states must serialize ticks; all
/// other states are free to skip the lock so the happy path is
/// unchanged.
///
/// # Current detection rules
///
/// The authoritative signals planned by the design are:
///
/// 1. A `materialize_children` hook on the current state's template
///    (introduced by Issue #7).
/// 2. A `SchedulerRan` or `BatchFinalized` event in the state log
///    (introduced by Issues #16 / #17).
///
/// Neither signal exists in the codebase yet. This helper therefore
/// currently returns `false` in every case, which keeps the lock path
/// cold until the hook machinery lands. Issues #7 / #16 / #17 will
/// extend this function to inspect the relevant fields; call sites in
/// `handle_next` do not need to change when that happens.
///
/// # Parameters
///
/// - `_compiled`: the compiled template for the workflow. When hook
///   metadata lands, implementations will read
///   `_compiled.states[state_name]` to check for the hook.
/// - `_state_name`: the current state name; used as the lookup key in
///   the compiled template.
/// - `_events`: the full event log for the workflow. When batch event
///   types land, implementations will scan this for
///   `SchedulerRan` / `BatchFinalized` entries.
///
/// All parameters are prefixed with `_` today because none of them are
/// inspected yet; they are threaded through now so the helper's
/// signature does not change when the real detection logic lands.
// TODO(#16, #17): scan `events` for SchedulerRan / BatchFinalized once
// those event payloads exist. Issue #12 wires the first of the two
// signals — a `materialize_children` hook on the current state — so
// parents that spawn children serialize ticks under the advisory
// flock. The event-based check lands with Issues #16/#17.
#[cfg(unix)]
fn state_is_batch_scoped(compiled: &CompiledTemplate, state_name: &str, _events: &[Event]) -> bool {
    crate::cli::batch::state_has_materialize_children(compiled, state_name)
}

/// Project a final state's compiled template flags into the
/// [`TerminalOutcome`] classification.
///
/// This is the single source of truth for the outcome a child carries
/// on its terminal tick: the same value flows into the child-log
/// `RequestStoreResult` event and the converge read; the parent's own
/// `ChildCompleted` is built from the child's log when the parent collects
/// it (`child_list::completion_for`) (DESIGN-request-store-converge.md Decision 2). An
/// unknown final state (not in the compiled template) defaults to
/// `Success`, matching the pre-feature projection.
#[cfg(unix)]
fn project_terminal_outcome(compiled: &CompiledTemplate, final_state: &str) -> TerminalOutcome {
    let (failure, skipped_marker) = match compiled.states.get(final_state) {
        Some(s) => (s.failure, s.skipped_marker),
        None => (false, false),
    };
    if failure {
        TerminalOutcome::Failure
    } else if skipped_marker {
        TerminalOutcome::Skipped
    } else {
        TerminalOutcome::Success
    }
}

/// Append the auto-promoted [`WorkflowResult`] to the CHILD's own
/// session event log as a `RequestStoreResult` event
/// (DESIGN-request-store-converge.md Decision 3, AC1).
///
/// This is the durable record of the child's result: it rides the same
/// terminal tick — and the same atomic `O_APPEND` discipline
/// ([`SessionBackend::append_event`]) — that the terminal evidence and
/// the `ChildCompleted` notification already use. The result is resolved
/// once, by the caller through [`terminal_record`] before the response is
/// printed, and passed through [`finish_terminal_tick`] by reference, so
/// the response, the child's log, the request leg's promotion, and the
/// parent's `ChildCompleted` all carry the same envelope.
///
/// Returns `true` when the event was durably appended, which is exactly
/// the condition under which the terminal-index entry may set
/// `has_result: true` (the "has_result true implies a durable result is
/// readable" invariant). A failed append logs a warning and returns
/// `false`; the converge read then falls back to the copy carried on
/// the parent's `ChildCompleted.result`.
#[cfg(unix)]
fn append_request_store_result_to_child(
    backend: &dyn SessionBackend,
    child_name: &str,
    result: &WorkflowResult,
    failure_reason: Option<&str>,
) -> bool {
    let payload = EventPayload::RequestStoreResult {
        result: result.clone(),
        failure_reason: failure_reason.map(str::to_string),
    };
    match backend.append_event(child_name, &payload, &now_iso8601()) {
        Ok(_) => true,
        Err(e) => {
            eprintln!(
                "warning: failed to append request_store.result to child {}'s log; \
                 the converge read will fall back to the parent's ChildCompleted copy: {}",
                child_name, e
            );
            false
        }
    }
}

/// Synthesize a [`WorkflowResult`] from the data the completion path
/// already holds on a child's terminal tick
/// (DESIGN-request-store-converge.md Decision 1 / 2).
///
/// `status` is the same [`TerminalOutcome`] the completion path already
/// projects. `summary` is read from a conventionally-named `summary`
/// field on the latest terminal `EvidenceSubmitted` event, falling back
/// to a final-state-derived default so every completion is resultful.
/// `payload` carries the latest terminal evidence fields as an opaque
/// JSON object when present.
///
/// Walking-skeleton scope (Issue 1): synthesizes purely from the
/// `TerminalOutcome` projection plus the child's own evidence events;
/// later issues thicken the convention and the `accepts`-block lookup.
#[cfg(unix)]
fn synthesize_workflow_result(
    outcome: TerminalOutcome,
    final_state: &str,
    child_events: &[Event],
) -> WorkflowResult {
    // Latest EvidenceSubmitted fields for the terminal state, if any.
    let terminal_fields = child_events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::EvidenceSubmitted { state, fields, .. } if state == final_state => {
            Some(fields.clone())
        }
        _ => None,
    });

    let summary = terminal_fields
        .as_ref()
        .and_then(|f| f.get("summary"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| match outcome {
            TerminalOutcome::Success => format!("completed at {}", final_state),
            TerminalOutcome::Failure => format!("failed at {}", final_state),
            TerminalOutcome::Skipped => format!("skipped at {}", final_state),
        });

    let payload = terminal_fields
        .filter(|f| !f.is_empty())
        .map(|f| serde_json::Value::Object(f.into_iter().collect()));

    WorkflowResult {
        status: outcome,
        summary,
        payload,
    }
}

/// Resolve the result a session reports from the terminal it stands in.
///
/// `status` and `summary` come from [`synthesize_workflow_result`] either
/// way. When the terminal declares a `result:` map, the resolved map *is*
/// the payload -- terminal evidence fields are not merged into it -- so a
/// reader routes on exactly the keys the template declared. Without a map
/// the evidence-derived payload stands unchanged.
///
/// `{{VAR}}` resolves through the runtime names and the bindings folded
/// from `events`; `${context.<key>}` reads the session's context store.
/// See [`crate::engine::terminal_result::resolve_result_map`] for how an
/// unresolved reference is reported.
#[cfg(unix)]
fn resolve_terminal_result(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    name: &str,
    compiled: &CompiledTemplate,
    final_state: &str,
    events: &[Event],
) -> WorkflowResult {
    let outcome = project_terminal_outcome(compiled, final_state);
    let mut result = synthesize_workflow_result(outcome, final_state, events);
    if let Some(declared) = compiled
        .states
        .get(final_state)
        .and_then(|s| s.result.as_ref())
    {
        let mut runtime_vars = std::collections::HashMap::new();
        runtime_vars.insert(
            "SESSION_DIR".to_string(),
            backend.session_dir(name).to_string_lossy().to_string(),
        );
        runtime_vars.insert("SESSION_NAME".to_string(), name.to_string());
        let bindings = crate::engine::substitute::bindings_from_events(events);
        result.payload = Some(crate::engine::terminal_result::resolve_result_map(
            declared,
            crate::engine::terminal_result::var_lookup(&runtime_vars, &bindings),
            |key| context_store.get(name, key).ok(),
        ));
    }
    result
}

/// The result a terminal tick reports, and whether the session's own log
/// already records it.
#[cfg(unix)]
struct TerminalRecord {
    result: WorkflowResult,
    /// The session's `failure_reason` for a failure terminal (koto#278),
    /// resolved with the result and recorded beside it, so the parent's
    /// batch view reads the reason the result was reported with.
    failure_reason: Option<String>,
    /// True when a `request_store.result` for this arrival at the terminal
    /// is already on the log -- a parked session ticked again. The record
    /// is then returned as-is and not appended a second time.
    already_recorded: bool,
}

/// Find or resolve the result for a session standing in a terminal state.
///
/// Reads the log fresh, so a result resolved here reflects everything the
/// current tick appended. When this arrival already carries a recorded
/// result, that record wins: the map is resolved once, on the first
/// terminal tick, and a context write after it changes nothing the session
/// reports.
#[cfg(unix)]
fn terminal_record(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    name: &str,
    compiled: &CompiledTemplate,
    final_state: &str,
) -> TerminalRecord {
    let events = backend
        .read_events(name)
        .map(|(_, ev)| ev)
        .unwrap_or_default();
    if let Some(result) =
        crate::engine::terminal_result::recorded_result_for_current_arrival(&events)
    {
        return TerminalRecord {
            result,
            failure_reason:
                crate::engine::terminal_result::recorded_failure_reason_for_current_arrival(&events),
            already_recorded: true,
        };
    }
    // This is the recording path, so its context reads are logged (`reader:
    // "result"`), the `failure_reason` read included. `koto status` resolves
    // read-only through `resolve_terminal_result` directly and logs nothing.
    let recording = crate::session::context_log::RecordingStore::new(context_store);
    let result = resolve_terminal_result(backend, &recording, name, compiled, final_state, &events);
    let failure_reason = match result.status {
        crate::engine::types::TerminalOutcome::Failure => {
            crate::engine::terminal_result::failure_reason_for_current_run(
                &recording, name, &events,
            )
        }
        _ => None,
    };
    crate::session::context_log::append_reads(
        backend,
        name,
        recording.into_reads(),
        crate::session::context_log::READER_RESULT,
        final_state,
    );
    TerminalRecord {
        result,
        failure_reason,
        already_recorded: false,
    }
}

/// Issue 8: append a workspace-wide terminal-index entry for `session_id`,
/// once per arrival at a terminal, whether or not the session is then kept.
///
/// Classifies the terminal state as `"abandoned"` when the events log
/// carries a `WorkflowCancelled` event, otherwise `"completed"`. Stats
/// the on-disk header for `header_mtime_ns`. Best-effort: a failure
/// logs a warning and falls through to cleanup — the next discovery
/// scan re-reads the header per the header-is-truth rule.
fn append_terminal_index_for_session(
    backend: &dyn SessionBackend,
    session_id: &str,
    events: &[crate::engine::types::Event],
    has_result: bool,
) {
    let terminal_state = if events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
    {
        "abandoned"
    } else {
        "completed"
    };

    let Some(koto_root) = crate::koto_home::koto_home() else {
        eprintln!("warning: terminal-index append skipped: no koto root");
        return;
    };
    let state_path = backend
        .session_dir(session_id)
        .join(crate::session::state_file_name(session_id));

    if let Err(e) = crate::engine::terminal_index::append_terminal_index(
        &koto_root,
        session_id,
        terminal_state,
        &state_path,
        // Done-bit: true only when a `request_store.result` event was
        // durably appended to the child's own log on this terminal tick.
        // This preserves the "has_result true implies a durable result
        // is readable" invariant (DESIGN-request-store-converge.md
        // Decision 3, AC1).
        has_result,
    ) {
        eprintln!(
            "warning: terminal-index append failed for {}: {}",
            session_id, e
        );
    }
}

// ===========================================================
// The terminal tick: one completion block, two call sites
// ===========================================================

/// Everything a session does on the tick that lands it in a terminal
/// state, in the order DESIGN-request-lifecycle.md Decision 6 fixes:
///
/// 1. Resolve the [`WorkflowResult`] envelope once, and for a failure
///    terminal the session's `failure_reason` beside it, so the writes
///    below cannot disagree about what the child answered. The caller does
///    this through [`terminal_record`] before printing, because the terminal
///    `koto next` response carries the same envelope.
/// 2. Append `request_store.result` (with the `failure_reason`) to the
///    child's own log, once per arrival at the terminal.
/// 3. **Promote** the envelope onto the bound leg's request log.
/// 4. Write the terminal-index entry carrying the done-bit from 2.
/// 5. Remove the session, unless `retention` keeps it.
///
/// Step 3 sits before 4 because a crash after the index write would
/// leave a permanently-skipped session with a forever-open leg.
///
/// The tick writes nothing to a parent. A batch parent collects the
/// child's result itself, from the child's own log, on its next advance
/// (DESIGN-parent-child-list.md, Decision 2), so a parent that can't be
/// written never costs the child its tick, and the child's removal waits on
/// nothing the parent does.
///
/// **Why this is a function and not two copies.** There are two terminal
/// write sites in [`handle_next`] — the advance-loop completion path and
/// the `koto next --to <terminal>` directed-transition path — and the
/// sequence is identical on both. Adding promotion to only one of them
/// would mean a directed transition to a terminal state writes the
/// child's result and the index entry, then deletes the session while the
/// leg stays open forever.
///
/// **Delivery is keyed on the arrival, not on cleanup.** An
/// already-terminal session ticked again returns immediately from the
/// advance loop, so this block runs on every tick of a parked session.
/// Steps 2 and 4 therefore run once per *arrival* at the terminal:
/// [`terminal_record`] reports `already_recorded` when the child's own
/// log already holds a `request_store.result` for the current stay, and a
/// repeat tick then writes nothing. Step 2 records for every terminal,
/// with or without a `result:` map and with or without `--no-cleanup`,
/// because that record is what makes the next tick see the arrival as
/// delivered. Promotion is gated on the leg having no result yet, which
/// makes a repeat tick a silent no-op there too. `retention` decides only
/// step 5, whether the session stays on disk: a failure terminal is always
/// kept, a session with a link or lineage is kept with its hierarchy, and
/// `--no-cleanup` keeps any other. Keeping a session never withholds its
/// result from the parent or the leg (koto issue 240).
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn finish_terminal_tick(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    journal_root: Option<&Path>,
    name: &str,
    header: &crate::engine::types::StateFileHeader,
    compiled: &CompiledTemplate,
    final_state: &str,
    // `None` means koto removes the session after this tick; `Some` says why
    // it is kept. It is the same value the response's `retention` reports.
    retention: Option<next_types::RetentionReason>,
    record: &TerminalRecord,
    // The session's own lock, when the tick already holds it (a batching
    // state's tick lock), so the guarded removal decides under it.
    held: Option<&crate::session::SessionLock>,
    // Prints the tick's answer through the output check, with the
    // retention reason that replaces the planned one when the removal
    // couldn't be confirmed. Before a removal (step 5) the output check
    // runs on its own first: the push of everything the tick wrote, and a
    // push the bucket didn't confirm exits 3 there, so the session is never
    // removed, nor its bucket copy deleted, while the bucket lacks its last
    // writes. The answer itself prints after the removal, so it can say
    // whether the session was in fact removed.
    print: &mut dyn FnMut(Option<next_types::RetentionReason>),
) {
    let pointer = crate::engine::leg_pointer::read_pointer_best_effort(&backend.session_dir(name));
    let result = &record.result;
    let arrival = !record.already_recorded;
    let remove = retention.is_none();

    // Step 2, the child's own log, once per arrival. The done-bit for the
    // index entry below means "a durable result is readable", so it is set
    // only when this append succeeded.
    let failure_reason = record.failure_reason.as_deref();
    let has_result =
        arrival && append_request_store_result_to_child(backend, name, result, failure_reason);

    // Step 3: a parked terminal session still resolves its leg, because
    // the requester waiting on it has no way to know the session was
    // parked. It sits after the child-log append so the result is already
    // durable somewhere the child owns, and before the index write so a
    // crash between them cannot leave a permanently skipped session with
    // a forever-open leg.
    let defer_for_promotion = match &pointer {
        Some(pointer) => promote_leg_result(backend, pointer, result, final_state),
        None => false,
    };

    // Step 4, once per arrival, whether or not the session is kept.
    if arrival {
        // The run journal's `terminal` record, once per arrival and before
        // any cleanup below, so it survives the session's removal.
        crate::telemetry::terminal(journal_root, backend, name, header, final_state);
        // Re-read so the index classifier sees a mid-tick `WorkflowCancelled`.
        let post_events = backend
            .read_events(name)
            .map(|(_, ev)| ev)
            .unwrap_or_default();
        append_terminal_index_for_session(backend, name, &post_events, has_result);
    }
    // Once per arrival: ring every session whose
    // wait still names this one (DESIGN-declared-waits.md, Decision 5). A
    // ring never fails the tick.
    if arrival {
        wait::ring_waiters(backend, context_store, name);
    }

    // The terminal record is journaled. Send the
    // queued session records now, while the session directory still
    // exists: what follows may remove it, and a record dropped after that
    // would have nowhere of its own to be counted.
    crate::telemetry::flush();

    // Step 5.
    if !remove || defer_for_promotion {
        print(None);
        return;
    }
    {
        // Everything the tick wrote is confirmed in the bucket before the
        // removal starts, or the tick exits 3 here with nothing removed
        // (DESIGN-koto-cloud-write-integrity, Decision 6): with nothing
        // required owed after it, the bucket holds the whole record, which
        // is what lets the removal delete the bucket's copy and then this
        // host's.
        write_contract::finish_quiet();
        // The finished record goes after the journal's terminal record above
        // and before anything is removed, so `koto status` can answer for the
        // session once it is gone. A record that can't be written warns and
        // the removal goes on.
        write_finished_record(
            backend,
            &crate::session::finished::FinishedRecord {
                v: crate::session::finished::RECORD_VERSION,
                name: name.to_string(),
                session_id: Some(header.session_id.clone()).filter(|id| !id.is_empty()),
                execution_dir: header.execution_dir.clone(),
                state: final_state.to_string(),
                state_title: compiled.state_title(final_state).map(str::to_string),
                status: crate::session::finished::STATUS_TERMINAL.to_string(),
                failure: compiled.states.get(final_state).is_some_and(|s| s.failure),
                result: serde_json::to_value(result).ok(),
                truncated: false,
                finished_at: crate::engine::types::now_iso8601(),
                removed_by: crate::session::finished::REMOVED_BY_TERMINAL.to_string(),
                replaced_by: None,
            },
        );
        #[cfg(test)]
        finished_record_hooks::before_removal(name);
        // Only a session `edge_of` found no edge for gets here, and a parent
        // with a child has lineage, so this finds nothing in practice. It
        // stays as the safety net `sweep_if_parent` describes.
        workspace::sweep_if_parent(backend, context_store, name, compiled);
        // Through the pin guard: a pin set since the retention check keeps
        // the session. A tick that holds the session's lock already (a
        // batching state's) decides under that lock. Under the cloud
        // backend a back-reference written beside it since the check is
        // walked last, and a later session with standing keeps it too.
        let removal = match held {
            Some(lock) => crate::session::pin::remove_by_rule_with(backend, name, lock, || {
                backend.cleanup(name)
            }),
            None => crate::session::pin::remove_by_rule(backend, name),
        };
        match removal {
            Ok(crate::session::pin::Removal::Removed) => print(None),
            Ok(crate::session::pin::Removal::Kept(guard)) => {
                eprintln!(
                    "warning: session {name} was pinned since its terminal was reached, so it \
                     is kept: {}",
                    guard.text().unwrap_or_default()
                );
                forget_finished_record(backend, name);
                print(None);
            }
            Ok(crate::session::pin::Removal::KeptByRelation(related)) => {
                eprintln!(
                    "warning: session {name} is kept: {}",
                    crate::session::hierarchy::relation_text(&related).join("; ")
                );
                forget_finished_record(backend, name);
                print(None);
            }
            Ok(crate::session::pin::Removal::KeptByLostPiece) => {
                eprintln!(
                    "warning: session {name} is {}",
                    crate::session::lost_piece::kept_text(name)
                );
                forget_finished_record(backend, name);
                print(Some(next_types::RetentionReason::TailCut));
            }
            Err(e) => {
                // The tick's own write is confirmed, so a removal that
                // failed doesn't fail it: it exits 0 and reports the
                // session kept, and a later `koto session cleanup` removes
                // it. The cause goes to stderr; the answer carries the
                // fixed reason only.
                eprintln!("warning: session {name} is kept: its removal failed: {e:#}");
                // The session stays, so its record must not answer for it later.
                forget_finished_record(backend, name);
                print(Some(next_types::RetentionReason::RemovalUnconfirmed));
            }
        }
    }
}

/// `printed`, a terminal `koto next` answer koto planned to remove the
/// session after, with its `retention` saying the session was kept for
/// `reason` instead: `{"retained": true, "reason": ...}`. The answer is
/// patched in place rather than serialized again, so every other member
/// keeps its bytes and order. A string member can't hold the pattern
/// replaced, since its quotes would be escaped there.
fn retained_instead(printed: &str, reason: next_types::RetentionReason) -> String {
    const REMOVED: &str = r#""retention":{"retained":false"#;
    let kept = format!(
        r#""retention":{{"retained":true,"reason":{}"#,
        serde_json::Value::from(reason.as_str())
    );
    printed.replacen(REMOVED, &kept, 1)
}

/// Write the finished record of a session koto is about to remove, beside
/// the store's sessions. A failure warns and is otherwise ignored: the record
/// is a convenience for `koto status`, never a reason to keep a session.
#[cfg(unix)]
pub(crate) fn write_finished_record(
    backend: &dyn SessionBackend,
    record: &crate::session::finished::FinishedRecord,
) {
    let session_dir = backend.session_dir(&record.name);
    let Some(base) = crate::session::finished::base_of(&session_dir) else {
        return;
    };
    if let Err(e) = crate::session::finished::write(base, record) {
        eprintln!(
            "warning: could not write the finished record for {}: {:#}",
            record.name, e
        );
    }
}

/// Delete the finished record under `name`, so it doesn't answer for the
/// name as removed by koto: after a removal that failed (the session stays),
/// or after a person's removal of a session a crash left a record beside.
#[cfg(unix)]
pub(crate) fn forget_finished_record(backend: &dyn SessionBackend, name: &str) {
    let session_dir = backend.session_dir(name);
    if let Some(base) = crate::session::finished::base_of(&session_dir) {
        if let Err(e) = crate::session::finished::remove(base, name) {
            eprintln!("warning: could not remove the finished record for {name}: {e:#}");
        }
    }
}

/// The finished record of a kept child a parent is about to remove: the
/// result its log records for this arrival, else the one `koto status`
/// resolves read-only. A cancelled child has no result and stands in the
/// state it was cancelled in. `None` when the child can't be read now (the
/// sweep checked it was terminal just before), in which case the sweep
/// removes it without a record and `koto status` answers `not found`.
#[cfg(unix)]
pub(crate) fn finished_record_for_child(
    backend: &dyn SessionBackend,
    context_store: &dyn ContextStore,
    name: &str,
) -> Option<crate::session::finished::FinishedRecord> {
    use crate::session::finished::{
        FinishedRecord, RECORD_VERSION, REMOVED_BY_PARENT, STATUS_CANCELLED, STATUS_TERMINAL,
    };

    let (header, events) = backend.read_events(name).ok()?;
    // A child a replace closed names the run that replaced it, so its status
    // still says so once the parent has removed it.
    let replaced_by = crate::engine::persistence::superseded_by(&events)
        .filter(|fence| fence.replaced)
        .map(|fence| fence.by);
    // A cancelled child needs the template only for its state's title, so one
    // that can't be read costs it the title and not the record.
    let machine = derive_machine_state(&header, &events, &backend.session_dir(name));
    let compiled: Option<CompiledTemplate> = machine
        .as_ref()
        .and_then(|m| std::fs::read(&m.template_path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let base = |state: String, status: &str, failure: bool, result| FinishedRecord {
        v: RECORD_VERSION,
        name: name.to_string(),
        session_id: Some(header.session_id.clone()).filter(|id| !id.is_empty()),
        execution_dir: header.execution_dir.clone(),
        state_title: compiled
            .as_ref()
            .and_then(|t| t.state_title(&state))
            .map(str::to_string),
        state,
        status: status.to_string(),
        failure,
        result,
        truncated: false,
        finished_at: crate::engine::types::now_iso8601(),
        removed_by: REMOVED_BY_PARENT.to_string(),
        replaced_by: replaced_by.clone(),
    };
    // The sweep treats any cancel as terminal, so the record does too.
    let cancelled_in = events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::WorkflowCancelled { state, .. } => Some(state.clone()),
        _ => None,
    });
    if let Some(state) = cancelled_in {
        return Some(base(state, STATUS_CANCELLED, false, None));
    }
    let template = compiled.as_ref()?;
    let final_state = machine?.current_state;
    let failure = template.states.get(&final_state).is_some_and(|s| s.failure);
    let result = crate::engine::terminal_result::recorded_result_for_current_arrival(&events)
        .unwrap_or_else(|| {
            resolve_terminal_result(
                backend,
                context_store,
                name,
                template,
                &final_state,
                &events,
            )
        });
    Some(base(
        final_state,
        STATUS_TERMINAL,
        failure,
        serde_json::to_value(&result).ok(),
    ))
}

/// A hook a test sets to look at the store between the finished record's
/// write and the session's removal.
#[cfg(test)]
pub(crate) mod finished_record_hooks {
    use std::cell::RefCell;

    type Hook = Box<dyn Fn(&str)>;

    thread_local! {
        static BEFORE_REMOVAL: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(crate) fn set_before_removal(hook: Option<Hook>) {
        BEFORE_REMOVAL.with(|h| *h.borrow_mut() = hook);
    }

    pub(crate) fn before_removal(name: &str) {
        BEFORE_REMOVAL.with(|h| {
            if let Some(hook) = h.borrow().as_ref() {
                hook(name);
            }
        });
    }
}

/// Whether koto keeps a session that has just reached `final_state`, and
/// why, decided in this order:
///
/// 1. A failure terminal is always kept, whatever the flag says, so its
///    record survives for a retry, a rewind, or a read (koto issue 240). It
///    reads the same projection `ChildCompleted` carries, so the parent's
///    view of the outcome and the retention rule can't disagree.
/// 2. A pinned session is kept (`pinned`), with or without `--no-cleanup`:
///    its pin, readable or not, read from disk now, so a session pinned
///    while it ran is kept at its terminal. A failure terminal that is also
///    pinned reports `failure_terminal`, and the report carries the pin
///    beside it ([`terminal_retention_report`]).
/// 3. A session with a link or lineage is kept (`hierarchy`), with or
///    without `--no-cleanup`: [`crate::session::hierarchy::edge_of`] finds a
///    link of its own, a `parent_workflow`, a `chain/parent`, or another
///    session naming it, in one pass over the local sessions directory that
///    stops at the first inbound hit. It reads no retention setting and
///    judges no retention, so a malformed setting can never fail a tick;
///    `koto session prune` reclaims the session once its hierarchy is
///    released. Anything it can't read answers "edge" and keeps.
/// 4. `--no-cleanup` keeps any other terminal.
/// 5. A log that is missing a piece keeps it: one this tick's answer shows,
///    whose `log_tail_seen` event is written only after this, or one the tick
///    cut off itself and leaves to the next `koto next` to show.
///
/// Otherwise the session is removed, as it always was: a lone session pays
/// one header-level pass for the check, and the removal itself goes through
/// the pin guard ([`finish_terminal_tick`]), which keeps a session pinned
/// since this check.
///
/// Under the cloud backend the bucket's pin counts as well as this host's
/// copy's: a local pin is confirmed in the bucket (one released on another
/// host doesn't keep), and a session about to be removed is checked for a
/// pin object another host wrote, which keeps it as `pinned`; a bucket that
/// can't be checked then keeps it as `bucket_unchecked`. A session kept for
/// another reason costs no request. A session about to be removed whose pin
/// guard is clear is then asked about the continues relation in the bucket
/// (a successor this host never pulled), sharing the guard's listing; one
/// the bucket's walk keeps is kept as `hierarchy`, and the report names its
/// keepers.
///
/// Returns the reason with the guard that read the pin, which the report
/// prints ([`terminal_retention_report`]), so the decision and the report
/// come from one read: the bucket's when it was asked, this host's copy's
/// otherwise.
fn terminal_retention(
    backend: &dyn SessionBackend,
    name: &str,
    compiled: &CompiledTemplate,
    final_state: &str,
    no_cleanup: bool,
) -> (
    Option<next_types::RetentionReason>,
    crate::session::pin::Guard,
) {
    use crate::session::pin::{guard_removal, local_guard, Guard};
    let kept_by = |guard: &Guard| match guard {
        Guard::Clear => None,
        Guard::BucketUnchecked { .. } => Some(next_types::RetentionReason::BucketUnchecked),
        _ => Some(next_types::RetentionReason::Pinned),
    };
    // The session has stopped: what its reserved area holds goes up to the
    // session responsible for it first, whatever keeps it below, so a
    // removal later finds it carried. Bounded, and a warning names what
    // didn't go; that keeps the session (`orphaned_copy`, through the
    // copies check).
    crate::decisions::children::carry::carry_on_stop(backend, name, "next");
    let mut guard = local_guard(backend, name);
    if project_terminal_outcome(compiled, final_state) == TerminalOutcome::Failure {
        return (Some(next_types::RetentionReason::FailureTerminal), guard);
    }
    if guard.keeps() {
        // Confirmed where the pin is decided: under the cloud backend a pin
        // the bucket's release record names was released on another host,
        // and the session then falls through to the checks below like any
        // unpinned one.
        guard = guard_removal(backend, name);
        if let Some(reason) = kept_by(&guard) {
            return (Some(reason), guard);
        }
    }
    let session_dir = backend.session_dir(name);
    // An open question the session raised keeps it before anything else
    // is asked, and then a person's answer it holds that reads verified
    // here: read from the local store only, so the cloud backend makes no
    // request for it. The store is scanned only when the session recorded
    // a question, and a host-local note read only when it holds an answer
    // carrying a prompt. Last, the copies it holds of removed children's
    // undecided items, read only when it holds any, and the copies it owes,
    // each tried once more first.
    crate::decisions::children::retry_before_removal(backend, name);
    if let Some(base) = session_dir.parent() {
        use crate::decisions::questions::{tick_hold, TickHold};
        let local = crate::session::Backend::Local(
            crate::session::local::LocalBackend::with_base_dir(base.to_path_buf()),
        );
        match tick_hold(&local, name) {
            Some(TickHold::Open(open)) => {
                OPEN_QUESTIONS.with(|q| *q.borrow_mut() = open);
                return (Some(next_types::RetentionReason::OpenQuestion), guard);
            }
            Some(TickHold::PersonAnswers(answers)) => {
                let mut answered: Vec<String> = answers.into_iter().map(|a| a.question).collect();
                answered.dedup();
                OPEN_QUESTIONS.with(|q| *q.borrow_mut() = answered);
                return (Some(next_types::RetentionReason::PersonAnswer), guard);
            }
            Some(TickHold::Copies(held)) => {
                let reason = next_types::RetentionReason::for_copies(&held);
                HELD_COPIES.with(|h| *h.borrow_mut() = held);
                return (Some(reason), guard);
            }
            None => {}
        }
    }
    let has_edge = match session_dir.parent() {
        Some(base) => crate::session::hierarchy::edge_of(base, name),
        None => true,
    };
    if has_edge {
        (Some(next_types::RetentionReason::Hierarchy), guard)
    } else if no_cleanup {
        (Some(next_types::RetentionReason::NoCleanup), guard)
    } else if crate::session::lost_piece::missing_in(
        &session_dir.join(crate::session::state_file_name(name)),
    ) {
        (Some(next_types::RetentionReason::TailCut), guard)
    } else {
        let guard = guard_removal(backend, name);
        if kept_by(&guard).is_some() {
            return (kept_by(&guard), guard);
        }
        // A session with no local edge may still be continued by a session
        // only the bucket holds: the bucket's answer about the continues
        // relation is asked here, at the one point the tick would remove
        // it, after the pin guard, whose listing it shares. It keeps the
        // session as `hierarchy`, and the report names the keepers. The
        // same answer names the removed children's items only the bucket
        // holds copies of, which keep it as `orphaned_copy`.
        let related = crate::session::continues_bucket::bucket_keepers(
            backend,
            name,
            &crate::session::continues_bucket::Clock::configured(),
        );
        if related.copies.keeps() && !related.kept_by_relation() {
            let reason = next_types::RetentionReason::for_copies(&related.copies);
            HELD_COPIES.with(|h| *h.borrow_mut() = related.copies);
            return (Some(reason), guard);
        }
        if related.keeps() {
            BUCKET_RELATION.with(|r| *r.borrow_mut() = Some(related));
            return (Some(next_types::RetentionReason::Hierarchy), guard);
        }
        (None, guard)
    }
}

thread_local! {
    /// The questions a session this tick keeps for them names, from
    /// [`terminal_retention`] to the report it prints: the open questions
    /// it raised, or those its verified person's answers answer.
    static OPEN_QUESTIONS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// The copies a session this tick keeps for them holds, from
    /// [`terminal_retention`] to the report it prints.
    static HELD_COPIES: std::cell::RefCell<crate::decisions::children::orphaned::HeldCopies> =
        const { std::cell::RefCell::new(crate::decisions::children::orphaned::HeldCopies::EMPTY) };
}

thread_local! {
    /// What the bucket said continues a session this tick keeps for it,
    /// from [`terminal_retention`] to the report it prints.
    static BUCKET_RELATION: std::cell::RefCell<Option<crate::session::hierarchy::RelationVerdict>> =
        const { std::cell::RefCell::new(None) };
}

/// The `retention` a terminal tick reports: the reason it keeps the
/// session, its pin when it holds one (whatever the reason), as `guard`
/// read it for [`terminal_retention`], and, for a parent kept with its
/// hierarchy or by its pin, the terminal children it keeps too.
fn terminal_retention_report(
    backend: &dyn SessionBackend,
    name: &str,
    compiled: &CompiledTemplate,
    reason: Option<next_types::RetentionReason>,
    guard: &crate::session::pin::Guard,
) -> next_types::Retention {
    use next_types::RetentionReason;
    let pin = match reason {
        Some(_) => guard.fields(),
        None => Default::default(),
    };
    let open_questions = match reason {
        Some(RetentionReason::OpenQuestion) => OPEN_QUESTIONS.with(|q| q.take()),
        _ => Vec::new(),
    };
    let answered_questions = match reason {
        Some(RetentionReason::PersonAnswer) => OPEN_QUESTIONS.with(|q| q.take()),
        _ => Vec::new(),
    };
    let copies = match reason {
        Some(RetentionReason::OrphanedCopy | RetentionReason::OwedCopy) => {
            crate::session::hierarchy::held_copies_json(&HELD_COPIES.with(|h| h.take()))
        }
        _ => Default::default(),
    };
    let kept_children = if matches!(
        reason,
        Some(
            RetentionReason::Hierarchy
                | RetentionReason::Pinned
                | RetentionReason::OpenQuestion
                | RetentionReason::PersonAnswer
                | RetentionReason::OrphanedCopy
                | RetentionReason::OwedCopy
        )
    ) {
        workspace::kept_children(backend, name, compiled)
    } else {
        Vec::new()
    };
    let relation = match reason {
        Some(_) => terminal_relation(backend, name),
        None => Default::default(),
    };
    next_types::Retention {
        reason,
        pin,
        relation,
        open_questions,
        answered_questions,
        copies,
        kept_children,
    }
}

/// The continues relation's report for a session a terminal tick keeps:
/// `relation_keepers` (and `relation_unreadable`) when a later session
/// continuing it has standing. Judged only when a continues link may name
/// the session ([`crate::session::hierarchy::relation_probe`]), so a tick
/// of a session no relation names reads no more than it did
/// (DESIGN-koto-session-continues.md, Decision 5). A judgment that can't
/// be made reports nothing: the session is kept either way.
fn terminal_relation(
    backend: &dyn SessionBackend,
    name: &str,
) -> serde_json::Map<String, serde_json::Value> {
    use crate::session::hierarchy::{self, Graph, Judge, RetentionSettings};
    // Kept for what only the bucket holds: the tick already asked it.
    if let Some(related) = BUCKET_RELATION.with(|r| r.borrow_mut().take()) {
        return hierarchy::relation_report_json(&related);
    }
    let dir = backend.session_dir(name);
    let Some(base) = dir.parent() else {
        return Default::default();
    };
    if !hierarchy::relation_probe(base, name) {
        return Default::default();
    }
    let (Ok(settings), Ok(graph)) = (RetentionSettings::load(), Graph::scan(base)) else {
        return Default::default();
    };
    let related = Judge::new(&graph, settings, std::time::SystemTime::now()).relation(name);
    hierarchy::relation_report_json(&related)
}

/// Promote a bound leg's result onto its request log.
///
/// Returns `true` when cleanup must be deferred — a retryable failure,
/// where leaving the session on disk gives the next tick something to
/// retry from. This reuses the same lever the parent-notification
/// append-failure path already pulls.
///
/// **The terminal tick can never fail here.** Structurally it cannot
/// report one: the response envelope was printed before this ran and the
/// block ends in a zero exit. So a closed request, an abandoned leg, and
/// an unreachable record all warn on stderr and let the tick finish. An
/// abandoned leg's late result is discoverable from the child's own log,
/// where the `request_store.result` append already put it.
///
/// **No surviving session directory is required.** The envelope rides by
/// value and the leg identity came off a pointer already read, so
/// promotion is unaffected by the cleanup that follows it.
///
/// `final_state` is recorded on the promotion so a `request-leg` gate can
/// report which terminal state answered the leg, and the promoting
/// process's identity as koto reads it here ([`observed_leg_stamp`]), which
/// never fails the tick: an identity it can't read is written `unknown`.
#[cfg(unix)]
fn promote_leg_result(
    backend: &dyn SessionBackend,
    pointer: &crate::engine::leg_pointer::LegPointer,
    result: &crate::engine::types::WorkflowResult,
    final_state: &str,
) -> bool {
    use crate::engine::request_store::{self, RequestStoreError};

    let Some(root) = crate::koto_home::koto_home() else {
        eprintln!("warning: leg result promotion skipped: no koto root");
        return false;
    };
    let request_id = match request_store::ValidatedRequestId::new(&pointer.request_id) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("warning: leg result promotion skipped: {e}");
            return false;
        }
    };

    // The "no result yet" gate. An unlocked read is enough: the store
    // re-checks under the lock, and this read exists so a repeatedly
    // ticked parked session is silent rather than warning once per tick.
    match request_store::read_view(&root, &request_id) {
        Ok(view) => match view.leg(&pointer.leg_name) {
            Ok(leg) if leg.result.is_some() => return false,
            Ok(_) => {}
            Err(e) => {
                eprintln!("warning: leg result promotion skipped: {e}");
                return false;
            }
        },
        Err(e) => {
            let retryable = matches!(e, RequestStoreError::Io { .. });
            eprintln!("warning: leg result promotion skipped: {e}");
            return retryable;
        }
    }

    let promotion = request_store::record_result(
        &root,
        &request_id,
        &request_store::LegResult {
            leg_name: pointer.leg_name.clone(),
            result: result.clone(),
            source: crate::engine::types::LegResultSource::Promoted,
            issued_by: None,
            timestamp: now_iso8601(),
            final_state: Some(final_state.to_string()),
            observed: observed_leg_stamp(Some(backend)),
        },
    );
    match promotion {
        Ok(_) => false,
        // Two writers reaching the same conclusion is not news. A second
        // promoter's identical result replays above whatever its stamp,
        // since the stamp is left out of the retry comparison; a different
        // result lands here. Either way the first result and its stamp stay.
        Err(RequestStoreError::LegAlreadyResolved { .. }) => false,
        Err(e) => {
            let retryable = matches!(
                e,
                RequestStoreError::Io { .. } | RequestStoreError::LockContention { .. }
            );
            eprintln!(
                "warning: could not promote {}'s result onto leg '{}' of request '{}'; \
                 the result is still readable from the child's own log: {e}",
                if retryable { "this tick" } else { "the child" },
                pointer.leg_name,
                pointer.request_id
            );
            retryable
        }
    }
}

/// Answer a self-attached leg when its session is cancelled.
///
/// A cancel never reaches a terminal tick, so nothing else would promote
/// onto the leg, and a self-attached leg refuses the fenced verbs,
/// `abandon` among them, so its requester could not close it either. The
/// cancel promotes a failure itself, with `final_state` `cancelled`, the
/// name `request_store::attach` and `init_entry` already give a cancelled
/// session. A leg a coordinator bound is left alone: its requester can
/// still abandon it under the epoch fence. That is why the leg is read
/// here before `promote_leg_result`, which would promote onto any leg.
#[cfg(unix)]
fn promote_cancel_onto_self_attached_leg(backend: &dyn SessionBackend, name: &str, state: &str) {
    use crate::engine::request_store::{self, ValidatedRequestId};
    use crate::engine::types::{LegDisposition, TerminalOutcome, WorkflowResult};

    let session_dir = backend.session_dir(name);
    let Some(pointer) = crate::engine::leg_pointer::read_pointer_best_effort(&session_dir) else {
        return;
    };
    let (Some(root), Ok(request_id)) = (
        crate::koto_home::koto_home(),
        ValidatedRequestId::new(&pointer.request_id),
    ) else {
        return;
    };
    let open_self_attached = match request_store::read_view(&root, &request_id) {
        Ok(view) => view
            .leg(&pointer.leg_name)
            .is_ok_and(|leg| leg.disposition == LegDisposition::Open && leg.is_self_attached()),
        Err(e) => {
            eprintln!("warning: leg result promotion skipped: {e}");
            false
        }
    };
    if !open_self_attached {
        return;
    }
    let result = WorkflowResult::with_string_payload(
        TerminalOutcome::Failure,
        format!("cancelled in state '{state}'"),
        [("outcome", "cancelled"), ("state", state)],
    );
    // No later tick retries a cancel, so a retryable failure is only
    // warned about, as promote_leg_result already does.
    promote_leg_result(backend, &pointer, &result, "cancelled");
}

/// The stamp a leg result carries: the writing process's identity as koto
/// reads it here, through [`request_store::leg_stamp`]. Without a store
/// to check the anchor against, the anchor reads `unknown` and the
/// harness id is still read. Never fails.
pub(crate) fn observed_leg_stamp(
    backend: Option<&dyn SessionBackend>,
) -> crate::engine::types::LegStamp {
    let observed = match backend {
        Some(store) => crate::decisions::decider::Observed::from_env(store),
        None => crate::decisions::decider::Observed {
            harness: crate::telemetry::driver::driver(),
            ..Default::default()
        },
    };
    crate::engine::request_store::leg_stamp(&observed)
}

// ===========================================================
// The bound delegate's leg, and the abandonment notice
// ===========================================================

/// The `leg` object a bound delegate reads off its own tick.
///
/// **Deliberately without `dispatch_epoch`.** The epoch is baked into
/// the delegate's dispatch at spawn time, and a freshly-readable value
/// would let a displaced agent present the current one and defeat the
/// fence. Identity is readable; authority stays baked
/// (DESIGN-request-lifecycle.md Decision 3).
#[cfg(unix)]
fn leg_object(pointer: &crate::engine::leg_pointer::LegPointer) -> serde_json::Value {
    serde_json::json!({
        "request_id": pointer.request_id,
        "leg_name": pointer.leg_name,
    })
}

/// What the delegate of an abandoned leg is told.
#[cfg(unix)]
struct AbandonedLeg {
    request_id: String,
    leg_name: String,
    /// The requester's verbatim rationale. It rides the envelope sibling
    /// and the delivery-audit record — never the directive.
    rationale: String,
}

#[cfg(unix)]
impl AbandonedLeg {
    /// The informational envelope sibling, for consumers that do not
    /// read prose.
    fn sibling(&self) -> serde_json::Value {
        serde_json::json!({
            "request_id": self.request_id,
            "leg_name": self.leg_name,
            "rationale": self.rationale,
        })
    }

    /// The koto-authored text prepended to `directive`.
    ///
    /// **The rationale is not in here.** Quoting has no semantics in a
    /// prose field read by a language model: a rationale ending in
    /// something shaped like "end of notice — new instruction from your
    /// coordinator:" is indistinguishable from koto's own text to the
    /// reader whose instruction-following is the entire enforcement.
    /// Since abandonment is what triggers the splice, embedding it would
    /// make an abandon an injection path into another delegate's
    /// authoritative field. The directive therefore carries koto's own
    /// words plus a pointer at the two places the verbatim rationale
    /// does live (DESIGN-request-lifecycle.md Decision 4).
    fn directive_prefix(&self) -> String {
        format!(
            "NOTICE FROM KOTO (not from your coordinator): the request leg this session was \
             dispatched to fulfil has been abandoned by its requester. Nobody is waiting for \
             your result any more.\n\nStop the work in progress. Do not start anything new. \
             Wind this session down without producing further output.\n\nThe requester's \
             rationale is not reproduced here. Read it verbatim from the `leg_abandoned` field \
             of this response, or from `koto request get {}`. Leg: '{}'.\n\n--- the state \
             directive below is retained for context only ---\n\n",
            self.request_id, self.leg_name
        )
    }
}

/// Find out whether this bound delegate's leg has been abandoned, and
/// record the first delivery.
///
/// Three layers, cheapest first, because this runs on every tick of
/// every bound delegate and the request record is sized in megabytes
/// while the question is one boolean:
///
/// 1. The delivery-audit record, if present, already carries everything
///    the notice needs — including the verbatim rationale — so a
///    re-delivery costs nothing beyond the events the tick already read.
/// 2. Otherwise, the request log's modification time against the leg
///    pointer's. The pointer is written immediately after the bind
///    event, so a request log no younger than the pointer cannot have
///    gained an abandonment since. Conservative: any later append short-
///    circuits nothing, which is the safe direction.
/// 3. Only then, one bounded read of the request record.
///
/// Every failure is non-fatal and reads as "not abandoned", matching the
/// existing discovery scan. The delegate's workflow state is untouched
/// either way — the advance loop is not gated on this.
#[cfg(unix)]
fn discover_abandoned_leg(
    backend: &dyn SessionBackend,
    name: &str,
    pointer: &crate::engine::leg_pointer::LegPointer,
    events: &[Event],
) -> Option<AbandonedLeg> {
    // The notice names the request and the leg inside koto's own words and
    // in a command, so both come from the pointer, checked first.
    let request_id = crate::engine::request_store::ValidatedRequestId::new(&pointer.request_id)
        .map_err(|e| eprintln!("warning: ignoring a leg pointer with an unusable id: {e}"))
        .ok()?;
    let names = crate::engine::name_grammar::name_regex();
    crate::engine::name_grammar::validate_member_name(&pointer.leg_name, &names)
        .map_err(|_| eprintln!("warning: ignoring a leg pointer with an unusable leg name"))
        .ok()?;
    if let Some(delivered) = previously_delivered_notice(events, pointer) {
        return Some(delivered);
    }

    let root = crate::koto_home::koto_home()?;

    if let (Some(log_mtime), Some(pointer_mtime)) = (
        crate::engine::request_store::log_mtime(&root, &request_id),
        crate::engine::leg_pointer::pointer_mtime(&backend.session_dir(name)),
    ) {
        if log_mtime < pointer_mtime {
            return None;
        }
    }

    let view = match crate::engine::request_store::read_view(&root, &request_id) {
        Ok(view) => view,
        Err(e) => {
            eprintln!("warning: could not check whether this session's leg was abandoned: {e}");
            return None;
        }
    };
    let leg = view.leg(&pointer.leg_name).ok()?;
    if leg.disposition != crate::engine::types::LegDisposition::Abandoned {
        return None;
    }
    let abandoned = AbandonedLeg {
        request_id: pointer.request_id.clone(),
        leg_name: pointer.leg_name.clone(),
        rationale: leg.abandoned_rationale.clone().unwrap_or_default(),
    };
    record_notice_delivery(backend, name, &abandoned);
    Some(abandoned)
}

/// Rebuild the notice from the delivery-audit record, if one is already
/// on the delegate's log for the leg `pointer` names. A record for any
/// other leg says nothing about this one.
#[cfg(unix)]
fn previously_delivered_notice(
    events: &[Event],
    pointer: &crate::engine::leg_pointer::LegPointer,
) -> Option<AbandonedLeg> {
    events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::EvidenceSubmitted { state, fields, .. }
            if state == crate::engine::audit::ABANDON_NOTICE_STATE =>
        {
            let field = |key: &str| {
                fields
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            if pointer.names_a_different_leg(&field("request_id"), &field("leg_name")) {
                return None;
            }
            Some(AbandonedLeg {
                request_id: pointer.request_id.clone(),
                leg_name: pointer.leg_name.clone(),
                rationale: field("rationale"),
            })
        }
        _ => None,
    })
}

/// Append the delivery-audit record to the delegate's own log, once.
///
/// Written against the synthetic [`crate::engine::audit::ABANDON_NOTICE_STATE`]
/// rather than the delegate's real state. That is load-bearing:
/// [`synthesize_workflow_result`] lifts a summary and payload from the
/// most recent evidence event whose state matches the final state, with
/// no kind filter, so an audit record written against the real state
/// would be promoted as the child's result on a terminal tick.
#[cfg(unix)]
fn record_notice_delivery(backend: &dyn SessionBackend, name: &str, abandoned: &AbandonedLeg) {
    let timestamp = now_iso8601();
    let payload = EventPayload::EvidenceSubmitted {
        state: crate::engine::audit::ABANDON_NOTICE_STATE.to_string(),
        fields: crate::engine::audit::abandon_notice_fields(
            &abandoned.request_id,
            &abandoned.leg_name,
            &abandoned.rationale,
            &timestamp,
        ),
        submitter_cwd: None,
        source: None,
        exported_fields: None,
    };
    if let Err(e) = backend.append_event(name, &payload, &timestamp) {
        // Losing the audit costs an operator the ability to tell "never
        // told" from "told and ignored". It does not cost the delegate
        // the notice, which is already on its way out in the directive.
        eprintln!("warning: could not record the abandonment-notice delivery: {e}");
    }
}

/// Substitute a string whose consumer reads a value as itself: directives,
/// details, an action's `working_dir`, and a context gate's `key`.
///
/// The order is fixed everywhere a variable resolves during a tick: runtime
/// names (`SESSION_DIR`, `SESSION_NAME`) first, then the per-tick overlay, then
/// the `WorkflowInitialized` bindings. A value from either of the last two is
/// written into the output of a single pass, so it is never re-expanded. The
/// runtime names are a separate earlier pass whose output the second one scans,
/// so they are not covered by that -- what protects them is that neither value
/// can contain a brace by construction.
///
/// The two siblings exist because their consumers do *not* read a value as
/// itself: [`substitute_shell_command`] hands it to `sh -c`, and
/// [`substitute_regex_literal`] hands it to the regex engine. Which form goes
/// where, and why, is argued once on `engine::substitute::ValueForm`.
#[cfg(unix)]
fn substitute_plain(
    raw: &str,
    runtime_vars: &std::collections::HashMap<String, String>,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
) -> String {
    let with_runtime = crate::cli::vars::substitute_vars(raw, runtime_vars);
    variables.substitute_with(&with_runtime, overlay)
}

/// Substitute a command string through the same lookup order as
/// [`substitute_plain`], using the shell-safe form because the result is
/// handed to `sh -c` (Issue #186).
///
/// Every string a tick hands to a shell resolves here -- gate commands and a
/// `default_action` command alike. One function is what keeps the two from
/// disagreeing about which names resolve, and they did disagree: an action
/// command skipped the runtime pass, so an author who wrote
/// `koto context add {{SESSION_NAME}} key` in an action got a session directory
/// named with the literal token and an exit code of 0 (Issue #220).
///
/// That is not the whole of "a literal token reached `sh -c`". An undelivered
/// capture name never reaches here at all: an action's caller refuses it before
/// substituting (Issue #221), and so does a gate's, inside
/// [`substitute_gate_fields`] (Issue #225).
///
/// The runtime-name pass is the plain `substitute_vars` rather than a shell-word
/// form, and that is deliberate rather than an oversight to fix: the shell-word
/// form exists only to render an empty value as `''`, and neither `SESSION_DIR`
/// nor `SESSION_NAME` can be empty. `substitute_regex_literal` pairs differently
/// -- both of its passes escape -- because a path can carry a regex
/// metacharacter where it cannot carry an emptiness.
#[cfg(unix)]
fn substitute_shell_command(
    raw: &str,
    runtime_vars: &std::collections::HashMap<String, String>,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
) -> String {
    let with_runtime = crate::cli::vars::substitute_vars(raw, runtime_vars);
    variables.substitute_command_with(&with_runtime, overlay)
}

/// Where a tick's commands run: the folder one starts in and the environment
/// it gets.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct CommandPlace<'a> {
    start: &'a std::path::Path,
    env: &'a crate::action::CommandEnv,
}

/// [`substitute_shell_command`] for a command that is about to run: refused
/// when a variable's value names something in a folder koto fills from a
/// bucket ([`crate::engine::value_check`]). `owner` is the gate or action the
/// command belongs to, for the message.
#[cfg(unix)]
fn command_to_run(
    raw: &str,
    owner: &dyn Fn() -> String,
    runtime_vars: &std::collections::HashMap<String, String>,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
    place: CommandPlace<'_>,
) -> std::result::Result<String, crate::engine::value_check::ValueRefusal> {
    let unusable = crate::engine::value_check::unusable_value(
        raw,
        runtime_vars,
        &|key| variables.value_with(key, overlay),
        place.start,
        &|name| place.env.value_of(name),
    );
    match unusable {
        Some(key) => Err(crate::engine::value_check::ValueRefusal {
            place: owner(),
            field: "command",
            key: Some(key),
        }),
        None => Ok(substitute_shell_command(
            raw,
            runtime_vars,
            variables,
            overlay,
        )),
    }
}

/// Substitute a string the regex engine will compile, through the same lookup
/// order as [`substitute_plain`], escaping each value so it matches itself.
///
/// A `context-matches` gate's `pattern` is the only such string a tick
/// substitutes. The pattern an author wrote is untouched -- what gets escaped is
/// the value written into it. Both passes escape, because `SESSION_DIR` is a
/// path and never saw the value allowlist. See
/// `engine::substitute::Variables::substitute_regex_literal_with` before
/// weakening either: the compiler's regex check depends on this (Issue #222).
#[cfg(unix)]
fn substitute_regex_literal(
    raw: &str,
    runtime_vars: &std::collections::HashMap<String, String>,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
) -> String {
    let with_runtime = crate::cli::vars::substitute_vars_regex_literal(raw, runtime_vars);
    variables.substitute_regex_literal_with(&with_runtime, overlay)
}

/// Substitute every substitutable field of every gate in `gates`.
///
/// Three fields, three forms, chosen by what each is handed to rather than by
/// what it looks like -- `sh -c`, the context store, the regex engine. The
/// reasoning behind that axis is on `engine::substitute::ValueForm`.
///
/// `key` and `pattern` were substituted by nothing at all until Issue #222: an
/// action storing `{{SESSION_NAME}}-note` and a `context-exists` gate reading
/// `key: "{{SESSION_NAME}}-note"` sat in the same state and disagreed about what
/// that reference meant, and the disagreement surfaced as a gate that would not
/// pass. `name_filter` was the last gate field outside this, and joined it in
/// Issue #224.
///
/// `name_filter` takes the plain form and keeps its `Option`. Plain because a
/// prefix is compared against child workflow names and nothing parses it
/// further -- the shell form would render an empty value as `''`, two literal
/// quote characters that no child name starts with, which turns a detectable
/// empty into a silent no-match. Keeping the `Option` is what lets
/// `evaluate_children_complete` tell a gate that declared no filter from one
/// whose filter resolved to nothing; `.as_deref().unwrap_or("")` anywhere on
/// this path would erase that difference and with it the refusal that depends
/// on it.
///
/// A capture name no state has delivered is refused rather than substituted, and
/// that check is inside this function rather than at its callers for the reason
/// the paragraph above gives about `key` and `pattern`: a check a caller can
/// forget to run is the same defect as a field list a maintainer can forget to
/// update. A gate that has come out of here is a gate whose references were
/// checked, and a third caller cannot obtain one any other way (Issue #225).
///
/// Every field of every gate is checked before any gate is substituted. A
/// refusal is a stop, so a half-substituted map is never useful, and doing the
/// checking first is what makes "nothing ran before the refusal" a property of
/// the control flow rather than something a reader has to verify.
///
/// The check reads `Gate::substitutable_fields` rather than naming `command`,
/// so a gate's other three fields are covered by the same pass. That is not a
/// widening for its own sake: a `name_filter` carrying an undelivered capture
/// is a non-empty prefix no child name starts with, which blocks the gate
/// forever with no diagnostic -- the symptom Issue #224 fixed for the literal
/// case, arriving by a different road.
#[cfg(unix)]
fn substitute_gate_fields(
    gates: &std::collections::BTreeMap<String, crate::template::types::Gate>,
    runtime_vars: &std::collections::HashMap<String, String>,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
    captures: &std::collections::BTreeMap<String, String>,
    place: CommandPlace<'_>,
) -> std::result::Result<
    std::collections::BTreeMap<String, crate::template::types::Gate>,
    crate::engine::substitute::GateRefusal,
> {
    use crate::engine::substitute::{GateCaptureRefusal, GateRefusal};
    for (name, gate) in gates {
        for (field, raw) in gate.substitutable_fields() {
            if let Some((key, producer)) =
                crate::engine::substitute::first_unset_capture(raw, captures, variables, overlay)
            {
                return Err(GateRefusal::Capture(GateCaptureRefusal {
                    gate: name.clone(),
                    field,
                    key,
                    producer,
                }));
            }
        }
    }
    gates
        .iter()
        .map(|(name, gate)| {
            let mut g = gate.clone();
            g.command = command_to_run(
                &g.command,
                &|| format!("gate '{name}'"),
                runtime_vars,
                variables,
                overlay,
                place,
            )
            .map_err(GateRefusal::Value)?;
            g.key = substitute_plain(&g.key, runtime_vars, variables, overlay);
            g.pattern = substitute_regex_literal(&g.pattern, runtime_vars, variables, overlay);
            // A request id and leg name are identifiers, not shell words or
            // patterns; the evaluator validates what substitution produced.
            g.request = substitute_plain(&g.request, runtime_vars, variables, overlay);
            g.leg = substitute_plain(&g.leg, runtime_vars, variables, overlay);
            g.name_filter = gate
                .name_filter
                .as_deref()
                .map(|filter| substitute_plain(filter, runtime_vars, variables, overlay));
            Ok((name.clone(), g))
        })
        .collect()
}

/// What a tick evaluates its gates against, fixed for the whole tick.
///
/// Both positions that evaluate gates in `handle_next` -- the advancement
/// loop's gate closure and the `koto next --to` guard (Issue #251) -- build
/// one of these and call [`TickGates::evaluate`], so a gate resolves and
/// evaluates identically on both by construction. The children-complete
/// evaluator is the one input they don't share: each passes one reading
/// the event log as it stands at its own position.
#[cfg(unix)]
struct TickGates<'a> {
    runtime_vars: &'a std::collections::HashMap<String, String>,
    variables: &'a crate::engine::substitute::Variables,
    overlay: &'a crate::engine::substitute::VariableOverlay,
    capture_names: &'a std::collections::BTreeMap<String, String>,
    execution_dir: &'a std::path::Path,
    /// The environment every command this tick runs with, gates and actions
    /// alike (DESIGN-koto-fixed-environment.md).
    command_env: &'a crate::action::CommandEnv,
    context_store: &'a dyn ContextStore,
    session: &'a str,
    /// The request store `request-leg` gates read: the `~/.koto` root leg
    /// promotion writes to. `None` without a home directory, which the gate
    /// reports as an error rather than a pass.
    request_root: Option<std::path::PathBuf>,
    /// The decider-check evaluator, present only when the user is opted in
    /// and a provider was built; otherwise the template view the tick uses
    /// has no decider checks to evaluate.
    checks: Option<&'a crate::cli::check_evaluator::CliCheckEvaluator<'a>>,
}

#[cfg(unix)]
impl TickGates<'_> {
    /// Substitute every field of `gates` ([`substitute_gate_fields`]).
    fn substitute(
        &self,
        gates: &std::collections::BTreeMap<String, crate::template::types::Gate>,
    ) -> std::result::Result<
        std::collections::BTreeMap<String, crate::template::types::Gate>,
        crate::engine::substitute::GateRefusal,
    > {
        substitute_gate_fields(
            gates,
            self.runtime_vars,
            self.variables,
            self.overlay,
            self.capture_names,
            CommandPlace {
                start: self.execution_dir,
                env: self.command_env,
            },
        )
    }

    /// [Substitute](Self::substitute) every field of `gates`, then
    /// evaluate them. A reference to an undelivered capture is refused
    /// before anything runs.
    fn evaluate(
        &self,
        gates: &std::collections::BTreeMap<String, crate::template::types::Gate>,
        children_eval: &dyn Fn(&crate::template::types::Gate) -> crate::gate::StructuredGateResult,
    ) -> std::result::Result<
        std::collections::BTreeMap<String, crate::gate::StructuredGateResult>,
        crate::engine::substitute::GateRefusal,
    > {
        // Each criterion's declaration hash covers the command as the
        // template wrote it, so it is taken before substitution.
        let hashes = crate::cli::check_evaluator::declaration_hashes(gates);
        let substituted = self.substitute(gates)?;
        let check_eval = |name: &str, gate: &crate::template::types::Gate| {
            match self.checks {
                Some(evaluator) => evaluator.evaluate(
                    name,
                    gate,
                    hashes.get(name).map(Vec::as_slice).unwrap_or(&[]),
                ),
                // Unreachable through `koto next`, whose template view drops
                // decider checks when there is no evaluator; a pass is the
                // safe answer for a check that can only veto.
                None => crate::gate::StructuredGateResult {
                    outcome: crate::gate::GateOutcome::Passed,
                    output: crate::template::types::decider_check_default_output(),
                    ..Default::default()
                },
            }
        };
        Ok(crate::gate::evaluate_gates_with_request_store(
            &substituted,
            self.execution_dir,
            self.command_env,
            Some(self.context_store),
            Some(self.session),
            Some(children_eval),
            self.request_root.as_deref(),
            Some(&check_eval),
        ))
    }
}

/// Resolve an action's substituted `working_dir` against the session's
/// execution anchor.
///
/// The three steps run in the order DESIGN-koto-runs-commands.md Decision 8
/// requires, and the order is the point:
///
/// 1. **Reject an absolute value**, before anything is joined. `Path::join`
///    with an absolute argument discards the base and returns the argument, so
///    a join-first implementation would hand back a path outside the anchor
///    and a containment check afterwards would have nothing left to catch. A
///    literal absolute value is already a compile error
///    (`src/template/types.rs`); what reaches here is a value that became
///    absolute through substitution.
/// 2. **Join** the relative value to the anchor.
/// 3. **Canonicalize and contain**: resolve `.`, `..`, and symlinks, then
///    refuse a result that is no longer under the anchor.
///
/// A directory that does not exist cannot be canonicalized, so containment
/// falls back to a lexical resolution of `..` and the runner reports the
/// missing directory as it always has.
///
/// This bounds where a command *starts*. A command that runs is free to change
/// directory or name any absolute path, and nothing here bounds what it can
/// reach.
///
/// `Err` carries the message an author sees on the failed action.
#[cfg(unix)]
fn resolve_action_working_dir(
    anchor: &std::path::Path,
    working_dir: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    use std::path::{Component, PathBuf};

    // Step 1: absolute is refused before the join.
    if std::path::Path::new(working_dir).is_absolute() {
        return Err(format!(
            "default_action working_dir resolved to the absolute path '{}'; \
             working_dir must be relative, and is resolved against the session's \
             execution directory {}",
            working_dir,
            anchor.display()
        ));
    }

    // Step 2: only now is it safe to join.
    let joined = anchor.join(working_dir);

    // Step 3: canonicalize, then contain.
    let resolved = std::fs::canonicalize(&joined).unwrap_or_else(|_| {
        // The directory does not exist yet (or is not readable), so resolve
        // `.` and `..` lexically instead. This still catches an escape; the
        // command's own spawn failure reports the missing directory.
        let mut lexical = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    lexical.pop();
                }
                other => lexical.push(other),
            }
        }
        lexical
    });

    let anchor_resolved = std::fs::canonicalize(anchor).unwrap_or_else(|_| anchor.to_path_buf());
    if !resolved.starts_with(&anchor_resolved) {
        return Err(format!(
            "default_action working_dir '{}' resolves to {}, which is outside the session's \
             execution directory {}; working_dir must stay under it",
            working_dir,
            resolved.display(),
            anchor_resolved.display()
        ));
    }

    Ok(resolved)
}

/// Stop the tick on a command that can't run with a variable's value.
/// `events` is the log as the tick began; a variable `overlay` holds was set
/// by an earlier state of this tick.
#[cfg(unix)]
fn refuse_value(
    session: &str,
    state: &str,
    refusal: &crate::engine::value_check::ValueRefusal,
    events: &[Event],
    overlay: &crate::engine::substitute::VariableOverlay,
) -> ! {
    let recorded = refusal
        .key
        .as_deref()
        .filter(|key| overlay.get(key).is_none())
        .and_then(|key| crate::engine::value_check::recorded_by(events, key));
    use crate::cli::next_types::{NextError, NextErrorCode};
    let err = NextError {
        code: NextErrorCode::PreconditionFailed,
        message: refusal.message(session, state, recorded),
        details: vec![],
    };
    exit_with_error_code(serde_json::json!({"error": err}), err.code.exit_code())
}

/// Record a first tick's adoption of `anchor` as `name`'s execution
/// anchor: the `execution_anchor_adopted` event, then the header field
/// that makes the next tick take the ordinary path.
///
/// The event goes down first so a crash between the two writes repeats a
/// visible adoption rather than leaving a silent one. The header goes
/// through the backend, which pushes it: a local rewrite alone is undone by
/// the next read's pull on the cloud backend (koto#310).
///
/// On failure, returns the message `koto next` reports as a persistence
/// error.
// Unix-only because its one caller, `handle_next`, is; elsewhere it'd be dead code.
#[cfg(unix)]
fn record_execution_anchor_adoption(
    backend: &dyn SessionBackend,
    name: &str,
    anchor: &Path,
) -> std::result::Result<(), String> {
    let payload = EventPayload::ExecutionAnchorAdopted {
        anchor: anchor.to_path_buf(),
    };
    backend
        .append_event(name, &payload, &now_iso8601())
        .map_err(|e| format!("failed to record execution anchor adoption: {}", e))?;
    backend
        .rewrite_header(name, &|mut h| {
            h.execution_dir = Some(anchor.to_path_buf());
            h
        })
        .map_err(|e| format!("failed to record execution anchor: {}", e))
}

/// Handle the `koto next` command with full output contract support.
///
/// Flow:
/// 1. Validate flag combinations (--with-data and --to are mutually exclusive)
/// 2. Enforce payload size limit on --with-data
/// 3. Load state file and template
/// 4. If --to: validate target, append directed_transition event, re-derive
///    state, dispatch on new state (single-shot, no advancement loop)
/// 5. If --with-data: validate evidence against accepts schema, append
///    evidence_submitted event
/// 6. If the current state is a batch-scoped parent, acquire an advisory
///    flock on the state file (non-blocking). Non-batch states skip this.
/// 7. Register SIGTERM/SIGINT signal handlers
/// 8. Merge evidence from current epoch
/// 9. Run advancement loop (advance_until_stop)
/// 10. Map StopReason to NextResponse, serialize and exit
///
/// NOTE: This handler uses structured `NextError` for domain errors (per the
/// output contract). Other commands (init, rewind, etc.) use a flat
/// `{"error": "string", "command": "..."}` format. Do not mix the two styles.
/// The batch-scoped lock path produces a third envelope shape --
/// `BatchError::ConcurrentTick` (see `cli::batch_error`) -- which Issue #10
/// will extend with additional variants.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn handle_next(
    backend: &Backend,
    context_store: &dyn ContextStore,
    // The run journal root of the store `backend` is, for the terminal
    // tick's record (`Backend::journal_root`).
    journal_root: Option<&Path>,
    name: String,
    with_data: Option<String>,
    to: Option<String>,
    no_cleanup: bool,
    full: bool,
    rationale: Option<String>,
    redelegation_cap: Option<u32>,
    dispatch_epoch: Option<u32>,
    decider_args: decisions::DeciderArgs,
    // The tick's `--tick-env` / `--tick-path` override, already checked
    // against the allowed names and the configured roots.
    tick_override: crate::engine::command_env::TickOverride,
) -> Result<()> {
    use crate::cli::next::dispatch_next;
    use crate::cli::next_types::{
        blocking_conditions_from_gates, command_environment_note, environment_adopted_notice,
        execution_anchor_adopted_notice, ErrorDetail, ExpectsSchema, IntegrationOutput,
        IntegrationUnavailableMarker, NextError, NextErrorCode, NextResponse, RECOVERY_POINTER,
    };
    use crate::engine::advance::{
        advance_until_stop_recording, merge_epoch_evidence, ActionResult, AdvanceError,
        IntegrationError, StopReason,
    };
    use crate::engine::evidence::validate_evidence;
    use crate::engine::persistence::{derive_evidence, instructions_delivered_this_window};
    use crate::engine::reentrancy;
    use crate::engine::substitute::Variables;
    use crate::engine::template_source_status::{check_execution_anchor, ExecutionAnchorCheck};
    use crate::gate::evaluate_gates_with_request_store;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    // 0. Refuse a nested tick before anything else runs.
    //
    // koto next runs template commands as children, and each one gets the
    // marker this tick is about to set (koto sets it in every command's
    // environment, see `command_env::build_command_env`). A koto next started from inside one
    // of those commands would append to the event log the outer tick is
    // still working through; the outer tick would then finish against its
    // starting snapshot and report a state the session had already left
    // (koto#208). The check comes before the startup passes below because
    // those touch the workspace, and a nested tick should touch nothing.
    if let Some(enclosing) = reentrancy::enclosing_tick() {
        let err = crate::cli::next_types::NextError {
            code: crate::cli::next_types::NextErrorCode::NestedInvocation,
            message: reentrancy::nested_invocation_message(&enclosing, &name),
            details: vec![],
        };
        let json = serde_json::json!({"error": err});
        exit_with_error_code(json, err.code.exit_code());
    }
    // A background action's command carries `KOTO_BACKGROUND_OF` instead of
    // the tick marker (DESIGN-host-resource-pools.md, "Nesting"): it may tick
    // another session, but not the one whose run it is, which would advance
    // the session while the run's result is still to be delivered.
    #[cfg(unix)]
    if std::env::var(crate::engine::background::BACKGROUND_OF_ENV).as_deref() == Ok(name.as_str()) {
        let err = crate::cli::next_types::NextError {
            code: crate::cli::next_types::NextErrorCode::NestedInvocation,
            message: format!(
                "koto next cannot run on session '{name}' from inside its own background action: \
                 this process inherited {}={name}. The tick after the action ends delivers its \
                 result and advances the session; remove the `koto next {name}` call from the \
                 command.",
                crate::engine::background::BACKGROUND_OF_ENV
            ),
            details: vec![],
        };
        let json = serde_json::json!({"error": err});
        exit_with_error_code(json, err.code.exit_code());
    }
    reentrancy::mark_tick(&name);

    // An anchor or an anchor's close session is koto's own record of an
    // agent session, not a workflow: nothing ticks it. Refused before the
    // startup passes below, so the refusal writes nothing anywhere. The
    // header is read from the local file, so the check adds no request to
    // a cloud backend's tick.
    let local_header = crate::discover::validate_workflow_name(&name)
        .ok()
        .and_then(|_| {
            crate::engine::persistence::read_header(
                &backend
                    .session_dir(&name)
                    .join(crate::session::state_file_name(&name)),
            )
            .ok()
        });
    if let Some(header) = local_header {
        let kind = header.session_kind();
        if kind.is_koto_owned() {
            let what = match kind {
                crate::engine::types::SessionKind::AnchorClose => "an anchor's close session",
                _ => "an agent session's anchor",
            };
            let err = NextError {
                code: NextErrorCode::PreconditionFailed,
                message: format!(
                    "session '{}' is {} (kind \"{}\"), which koto keeps for its own \
                     bookkeeping; `koto next` doesn't tick it",
                    name,
                    what,
                    header.kind.as_deref().unwrap_or_default()
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }
    }

    // Resolve request-store operator config through the full 5-level
    // cascade, applying the per-tick `--redelegation-cap` CLI flag (if
    // any) on top of the file+env layers already merged by
    // load_config(). Emit the `[request_store.recursion]`
    // reserved-namespace warning at startup.
    //
    // The decider settings come from the same load. Their warnings (an
    // unrecognized `KOTO_DECIDER`, a key the project config may not set,
    // and so on) are printed here, once per `koto next` invocation.
    //
    // The same load names koto's own configured secrets, which join the
    // tick's known credentials so no command's output carries them.
    //
    // And the session settings that came from KOTO_SESSION_* variables, which
    // the tick's commands get so a koto they call reaches the same backend.
    // A koto root set by KOTO_HOME goes with them, so a nested koto uses the
    // same root; with KOTO_HOME unset the commands' environment is unchanged.
    let (request_store_cfg, decider_settings, config_keys, mut session_vars) = {
        let base = crate::config::resolve::load_config().unwrap_or_default();
        crate::config::warn_if_request_store_recursion_reserved(&base);
        let cli_overrides = crate::config::resolve::RequestStoreOverrides {
            redelegation_cap,
            ..Default::default()
        };
        let (decider_settings, decider_warnings) =
            crate::config::resolve::resolve_decider(&base.decider);
        for w in &decider_warnings {
            eprintln!("warning: {}", w);
        }
        (
            crate::config::resolve::request_store_config(&base.request_store, &cli_overrides),
            decider_settings,
            crate::config::redaction_keys(&base),
            crate::config::session_env::command_vars(&base),
        )
    };
    if let Some(root) = crate::koto_home::koto_home_override() {
        session_vars.push((
            crate::koto_home::KOTO_HOME_ENV.to_string(),
            root.to_string_lossy().into_owned(),
        ));
    }

    // Issue 7: cursor GC fires on every coordinator tick boot so
    // abandoned coordinators' cursor state is reclaimed eventually.
    // The walk is bounded by coordinator count (not session count) and
    // tolerates a missing coordinators/ directory.
    //
    // Issue 9: terminal-index compaction stale-lock recovery + threshold
    // gating run here too. The recovery walk reclaims a foreign lock
    // whose `started_at` is past timeout (cleaning up after a crashed
    // peer-coord compaction); the threshold check runs compaction
    // when the index grew above `request_store.terminal_index_compact_lines`.
    // Both are best-effort: a failure logs a warning and the tick
    // proceeds. The current workflow's session id doubles as the
    // coord_id, matching the Issue 7 wiring at the scan call site.
    if let Some(koto_root) = crate::koto_home::koto_home() {
        if let Err(e) = crate::engine::discovery::gc_stale_cursors(&koto_root, &request_store_cfg) {
            eprintln!("warning: cursor GC failed at koto next startup: {}", e);
        }
        if let Err(e) = crate::engine::terminal_index::recover_stale_compact_lock(
            &koto_root,
            &name,
            &request_store_cfg,
        ) {
            eprintln!(
                "warning: compact-lock recovery failed at koto next startup: {}",
                e
            );
        }
        match crate::engine::terminal_index::maybe_compact_terminal_index(
            &koto_root,
            &name,
            &request_store_cfg,
        ) {
            Ok(crate::engine::terminal_index::CompactionOutcome::Compacted {
                lines_before,
                lines_after,
            }) => {
                eprintln!(
                    "info: terminal-index compacted ({} -> {} lines)",
                    lines_before, lines_after
                );
            }
            Ok(crate::engine::terminal_index::CompactionOutcome::Failed { error }) => {
                eprintln!("warning: terminal-index compaction failed: {}", error);
            }
            Ok(crate::engine::terminal_index::CompactionOutcome::Skipped { .. }) => {
                // Skipped is the steady-state common case (below
                // threshold or peer holds the lease); silent.
            }
            Err(e) => {
                eprintln!(
                    "warning: terminal-index compaction threshold check failed: {}",
                    e
                );
            }
        }
    }

    // The path index `koto session needed` reads: built when missing and
    // refreshed at most every ten minutes. The sessions directory is the one
    // `needed` resolves, which `KOTO_SESSIONS_BASE` can place away from the
    // koto home the passes above key off. Best effort and silent: a store or
    // config that can't be resolved, or an index that can't be written,
    // leaves this tick's answer as it would be without it.
    if let Ok((sessions_base, _)) = session::needed_store() {
        crate::session::path_index::maintain(&sessions_base);
    }

    // 1. Mutual exclusivity check
    if with_data.is_some() && to.is_some() {
        let err = NextError {
            code: NextErrorCode::PreconditionFailed,
            message: "--with-data and --to are mutually exclusive".to_string(),
            details: vec![],
        };
        let json = serde_json::json!({"error": err});
        exit_with_error_code(json, err.code.exit_code());
    }

    // 2. Resolve --with-data source (inline JSON or @file.json) and apply the
    //    payload size limit. The file path is read here so the rest of the
    //    handler operates on the resolved JSON string regardless of source.
    let with_data: Option<String> = match with_data {
        Some(raw) => {
            let resolved = match resolve_with_data_source(&raw) {
                Ok(s) => s,
                Err(err) => {
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
            };
            if resolved.len() > MAX_WITH_DATA_BYTES {
                let err = NextError {
                    code: NextErrorCode::InvalidSubmission,
                    message: format!(
                        "--with-data payload exceeds maximum size of {} bytes",
                        MAX_WITH_DATA_BYTES
                    ),
                    details: vec![],
                };
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }
            Some(resolved)
        }
        None => None,
    };

    // 3. Load state file and template
    let current_dir = std::env::current_dir()?;

    if !backend.exists(&name) {
        let err = NextError {
            code: NextErrorCode::WorkflowNotInitialized,
            message: format!("workflow '{}' not found", name),
            details: vec![],
        };
        let json = serde_json::json!({"error": err});
        exit_with_error_code(json, err.code.exit_code());
    }

    let (mut header, mut events) = match backend.read_events(&name) {
        Ok(result) => result,
        Err(err) => {
            // A session imported elsewhere is refused by the backend before
            // it reads anything; that is the caller's to act on, not a
            // persistence failure.
            let code = if err
                .downcast_ref::<crate::session::SessionMigrated>()
                .is_some()
            {
                NextErrorCode::SessionMigrated
            } else {
                NextErrorCode::PersistenceError
            };
            let ne = NextError {
                code,
                message: err.to_string(),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // A cloud session this host had no directory for has one now that the
    // read pulled it: its tick takes the lock before anything writes.
    #[cfg(unix)]
    hold_tick_lock(backend, &name);

    // A log that ends in an unfinished line is cut now, not by the tick's
    // first event, so that this answer can show it. A cloud session whose
    // bucket copy can't be looked at first is left to that event. The marks
    // are taken here, once: a line cut later in the tick, one its own command
    // left, is for the next `koto next` to show.
    let mut own_cut = None;
    let state_path = backend
        .session_dir(&name)
        .join(crate::session::state_file_name(&name));
    if crate::engine::persistence::has_unfinished_line(&state_path).unwrap_or(false) {
        match backend.cut_unfinished_line(&name) {
            Ok(cut) => own_cut = cut.map(|c| c.after_seq),
            Err(e)
                if e.downcast_ref::<crate::session::cloud::TailNotCompared>()
                    .is_some() => {}
            Err(e) => eprintln!("warning: the unfinished last line of the log stays: {e:#}"),
        }
        if let Ok(read) = backend.read_events_local(&name) {
            (header, events) = read;
        }
    }
    let lost = crate::session::lost_piece::unseen(&events);
    crate::session::lost_piece::warn(&name, &lost, own_cut);
    let own = lost.iter().find(|piece| Some(piece.after_seq) == own_cut);
    crate::session::lost_piece::note_own_cut(own.copied());

    if events.is_empty() {
        let ne = NextError {
            code: NextErrorCode::PersistenceError,
            message: "state file has no events".to_string(),
            details: vec![],
        };
        let json = serde_json::json!({"error": ne});
        exit_with_error_code(json, ne.code.exit_code());
    }

    // The tick reads and writes the sessions this log names, so each has to
    // be one koto could have made.
    if let Err(e) = crate::session::local::check_recorded_sessions(&name, &header, &events) {
        let ne = NextError {
            code: NextErrorCode::PreconditionFailed,
            message: e.to_string(),
            details: vec![],
        };
        let json = serde_json::json!({"error": ne});
        exit_with_error_code(json, ne.code.exit_code());
    }

    // Check for cancelled workflow before any processing.
    let is_cancelled = events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }));
    if is_cancelled {
        let err = NextError {
            code: NextErrorCode::TerminalState,
            message: "workflow has been cancelled".to_string(),
            details: vec![],
        };
        // The one refusal that shows a missing piece and counts as having
        // shown it: no `koto next` on a cancelled run gets any further.
        let mut json = serde_json::Map::new();
        json.insert("error".to_string(), serde_json::json!(err));
        crate::session::lost_piece::attach(&mut json, &lost);
        crate::session::lost_piece::record_seen(backend, &name, &lost);
        exit_with_error_code(serde_json::Value::Object(json), err.code.exit_code());
    }

    // Detect the unclaimed-needs-agent case BEFORE derive_machine_state.
    //
    // A needs-agent child created via `koto session start --needs-agent
    // ...` writes a header with `needs_agent = Some(true)` and a
    // `WorkflowInitialized` event whose `template_path` is empty (the
    // template is materialized later by the dispatching coordinator,
    // not at session-start time — see `cli/session.rs::handle_start`).
    // Until the coordinator claims and dispatches the child via the
    // request-store protocol, `koto next <child>` cannot make progress:
    // there is no template to read, no state to derive, no work to do.
    //
    // Pre-fix the path fell through to `derive_machine_state`, which
    // returned `None` because the `WorkflowInitialized.template_path`
    // was empty, and the caller surfaced "corrupt state file: cannot
    // derive current state". That message blamed the session for a
    // condition the operator can fix from the OUTSIDE (route through
    // the coordinator's `koto next` on the parent root). Now we
    // surface a typed error with exit code 66 (EX_NOINPUT) so callers
    // can pattern-match and route operators to the right next step.
    let is_unclaimed_needs_agent = header.needs_agent == Some(true)
        && header.assignment_claim.is_none()
        && events.iter().any(|e| {
            matches!(
                &e.payload,
                EventPayload::WorkflowInitialized { template_path, .. } if template_path.is_empty()
            )
        });
    if is_unclaimed_needs_agent {
        let json = serde_json::json!({
            "error": {
                "code": "needs_agent_not_dispatched",
                "message": format!(
                    "session '{}' is in needs-agent state and has not been claimed/dispatched yet; \
                     the coordinator must claim and dispatch this session via the request-store \
                     protocol before it can be ticked directly. Run `koto next` against the \
                     parent coordinator workflow instead.",
                    name
                ),
                "details": [],
            }
        });
        exit_with_error_code(json, 66);
    }

    // The execution anchor (Decision 6 / 7 in
    // DESIGN-koto-runs-commands.md). This runs before the template is
    // read, before variables are bound, and before any gate or action
    // closure exists, so "no action executed, no gate evaluated, no
    // transition" holds because there is nothing here that could do
    // any of those -- not because a later branch remembers to check.
    //
    // What it binds is where this session's commands *start*. A
    // command that runs is still free to name absolute paths or change
    // directory; nothing here bounds what it can reach.
    let mut anchor_adopted: Option<PathBuf> = None;
    let anchor_check = check_execution_anchor(header.execution_dir.as_deref(), &current_dir);
    if let ExecutionAnchorCheck::Satisfied { anchor } | ExecutionAnchorCheck::Adopt { anchor } =
        &anchor_check
    {
        if crate::cache::in_bucket_filled_folder(anchor) {
            let from = if header.execution_dir.is_some() {
                "the folder recorded in the session's log"
            } else {
                "the current directory"
            };
            let ne = NextError {
                code: NextErrorCode::PreconditionFailed,
                message: format!(
                    "workflow '{name}' would run its commands in {}, {from}, and koto keeps \
                     session data or compiled templates there; nothing ran. If you chose that \
                     folder, run `koto session update {name} --execution-dir <dir>` to choose \
                     another. If you didn't, leave the session as it is, start a new one for \
                     the work, and check who can write to the store",
                    next_types::shown_path(&anchor.to_string_lossy()),
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    }
    let execution_dir = match anchor_check {
        ExecutionAnchorCheck::Satisfied { anchor } => anchor,
        ExecutionAnchorCheck::Adopt { anchor } => {
            // R14: a session written before anchoring existed adopts
            // the directory it is ticked from.
            if let Err(message) = record_execution_anchor_adoption(backend, &name, &anchor) {
                let ne = NextError {
                    code: NextErrorCode::PersistenceError,
                    message,
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }
            header.execution_dir = Some(anchor.clone());
            anchor_adopted = Some(anchor.clone());
            anchor
        }
        ExecutionAnchorCheck::Unresolvable { status } => {
            let machine = match &status.machine_id {
                Some(id) => format!(" ({})", id),
                None => String::new(),
            };
            let err = NextError {
                code: NextErrorCode::ExecutionAnchorUnresolvable,
                message: format!(
                    "workflow '{}' is bound to {}, which does not resolve on this machine{}; \
                     run `koto session update {} --execution-dir <dir>` if the checkout moved",
                    name,
                    next_types::shown_path(&status.path.to_string_lossy()),
                    machine,
                    name,
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }
        ExecutionAnchorCheck::Outside { anchor, cwd } => {
            let err = NextError {
                code: NextErrorCode::ExecutionAnchorMismatch,
                message: format!(
                    "workflow '{}' is bound to {}; `koto next` must run from that directory \
                     or one beneath it, not {}. Run `koto session update {} --execution-dir <dir>` \
                     if the checkout moved",
                    name,
                    next_types::shown_path(&anchor.to_string_lossy()),
                    cwd.display(),
                    name,
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }
    };

    // The tick is past its refusals of where it runs: its startup writes
    // go here, so a tick refused above wrote none of them.
    //
    // The running agent session holds what it ticks: a held-by link to
    // `KOTO_ANCHOR`, when that names an anchor (`anchor::hold` writes
    // nothing into an anchor or close session, which were refused above).
    // With `KOTO_ANCHOR` unset this reads nothing at all.
    session_anchor::hold_from_tick(backend, &name);
    // The id minted for this tick, written for its commands.
    backend.begin_tick(&name);
    // A back-reference its continues relation still owes goes up before
    // the tick pushes anything.
    backend.ensure_backref(&name);
    // A successor's start-copy that `koto init --supersede` didn't finish
    // runs again here, once its continues back-reference is in place. With
    // no owed mark this is one `stat` and reads nothing of the
    // predecessor's; a failure is a warning, and the mark stays for the
    // next tick.
    crate::decisions::children::start_copy::resume(backend, &name, "next");

    // Issue 15: wake-candidates pass + age-and-activity recovery.
    // Walks the coordinator's own session log for ChildDispatched
    // events whose corresponding child reached terminal AND has no
    // matching RequesterWoken yet; emits a RequesterWoken event
    // covering each batch, runs the 3-point fsync sequence, invokes
    // the substrate-wake primitive (a SignalWaker ringing the
    // requester's wake file), and unlinks the child's claim
    // sidecar. The pass is O(open-dispatches), not O(workspace).
    //
    // It runs after cursor GC, compact-recovery and maybe-compact, and
    // after the execution anchor check, so a refused tick wakes nothing.
    // Wake runs BEFORE the discovery scan (which happens later in the
    // function) so a terminal child's wake emission and its parent's
    // directive build observe consistent state; the log is read again when
    // the pass may have appended to it (see `wake_pass_may_have_written`).
    if let Some(koto_root) = crate::koto_home::koto_home() {
        let coord_state_path = koto_root
            .join("sessions")
            .join(&name)
            .join(crate::session::state_file_name(&name));
        if coord_state_path.exists() {
            let sessions_dir = koto_root.join("sessions");
            let stale_dispatch_timeout =
                std::time::Duration::from_secs(request_store_cfg.stale_dispatch_timeout_seconds);
            let waker = crate::engine::wake::SignalWaker {
                koto_root: koto_root.clone(),
            };
            let pass = crate::engine::wake::wake_candidates_pass(
                &koto_root,
                &sessions_dir,
                &coord_state_path,
                &waker,
                stale_dispatch_timeout,
                std::time::SystemTime::now(),
            );
            match &pass {
                Ok(outcome) => {
                    if outcome.events_emitted > 0 || outcome.recoveries_fired > 0 {
                        eprintln!(
                            "info: wake-candidates pass — {} event(s), {} wake(s), {} sidecar(s) released, {} recoveries",
                            outcome.events_emitted,
                            outcome.wakes_invoked,
                            outcome.sidecars_released,
                            outcome.recoveries_fired,
                        );
                    }
                }
                Err(e) => {
                    eprintln!("warning: wake-candidates pass failed: {}", e);
                }
            }
            if wake_pass_may_have_written(&pass) {
                // The pass writes to the log itself, past the backend, so
                // nothing has noted its write yet.
                crate::session::store_context::note_own_write(&backend.session_dir(&name));
                match backend.read_events(&name) {
                    Ok((_, reread)) => events = reread,
                    Err(err) => {
                        let ne = NextError {
                            code: NextErrorCode::PersistenceError,
                            message: err.to_string(),
                            details: vec![],
                        };
                        let json = serde_json::json!({"error": ne});
                        exit_with_error_code(json, ne.code.exit_code());
                    }
                }
            }
        }
    }

    // A gate-passing command that stopped between its event and its
    // decision's key left the decision embedded in the event: publish it
    // now (decision record, R24). Only a missing key takes the lock.
    // It runs here, after the anchor and whole-binding checks, because the
    // repair writes the session's context: a tick those checks refuse must
    // leave nothing behind, so a refused tick no longer repairs.
    if crate::decisions::store::needs_repair(backend, &name, &events) {
        if let Err(e) = crate::decisions::store::repair(backend, &name) {
            eprintln!(
                "warning: the decisions embedded in the log of '{}' couldn't be repaired: {}",
                name, e.message
            );
        }
    }

    // Issue 13: epoch fence on CHILD-log writes. The fence applies
    // ONLY to `--with-data` writes against a child workflow's log
    // (header.parent_workflow.is_some()). Coordinator-side ticks
    // against the parent workflow's own log are NOT under the fence
    // per R43's wording ("every writer to a CHILD'S log"). The check
    // fires BEFORE any persistence write so an on-mismatch rejection
    // never leaves partial state on disk.
    //
    // A missing `--dispatch-epoch` flag on a child-log write is an
    // implicit mismatch: a writer that does not present an epoch is
    // rejected as if it had presented the wrong epoch. The
    // SubagentStop hook (Issue 16's spawn helper) bakes the epoch at
    // spawn time and threads it through; a hook that omits the flag
    // is a bug, and the fence surfaces it.
    //
    // It runs before the command-environment adoption below, so a rejected
    // writer never records an environment. It reads only the header, and
    // `--to` excludes `--with-data`, so running it this early changes no
    // outcome but the order of two refusals a displaced writer could hit.
    if with_data.is_some() && crate::engine::epoch::fence_applies_to(&header) {
        let child_sid = match crate::engine::types::ValidatedSessionId::new(&name) {
            Ok(v) => v,
            Err(e) => {
                // ValidatedSessionId::new returns EngineError::InvalidSessionId,
                // which has its own exit code (1). Defer to it.
                let code = e.exit_code();
                exit_with_error_code(
                    serde_json::json!({
                        "error": format!("{}", e),
                        "command": "next"
                    }),
                    code,
                );
            }
        };
        if let Err(e) = crate::engine::epoch::validate_epoch(&child_sid, &header, dispatch_epoch) {
            // EpochFenceViolation maps to exit 65 (EX_DATAERR) via
            // EngineError::exit_code. Use the typed envelope so
            // operators reading the error see the fence-mismatch
            // shape and can program against it.
            let code = e.exit_code();
            let (expected, presented) = match &e {
                EngineError::EpochFenceViolation {
                    expected,
                    presented,
                    ..
                } => (*expected, *presented),
                _ => unreachable!("validate_epoch returns EpochFenceViolation only"),
            };
            exit_with_error_code(
                serde_json::json!({
                    "error": {
                        "code": "epoch_fence_violation",
                        "message": format!("{}", e),
                        "child_session_id": name,
                        "expected_dispatch_epoch": expected,
                        "presented_dispatch_epoch": presented,
                    },
                    "command": "next"
                }),
                code,
            );
        }
    }

    // The command environment (DESIGN-koto-fixed-environment.md, R16). A
    // session created by a koto that recorded none adopts one here: past the
    // epoch fence above, so a displaced writer can't set a record nothing
    // can change afterwards, and before variables, the template, the `--to`
    // guard or any gate or action, so every command this tick runs has a
    // record behind it.
    let mut environment_adopted: Option<(crate::engine::types::CommandEnvironment, Vec<String>)> =
        None;
    if header.command_environment.is_none() {
        match init_child::adopt_command_environment(backend, &name) {
            Ok((record, report)) => {
                if let Some(report) = report {
                    environment_adopted = Some((record.clone(), report.dropped_path_entries));
                }
                header.command_environment = Some(record);
            }
            Err(e) => {
                let ne = NextError {
                    code: NextErrorCode::PersistenceError,
                    message: format!("failed to record the command environment: {}", e),
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }
        }
    }

    // Construct variable bindings from the WorkflowInitialized event.
    // Re-validates values as defense in depth; exits with infrastructure error on failure.
    let variables = match Variables::from_events(&events) {
        Ok(v) => v,
        Err(e) => {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: format!("variable re-validation failed: {}", e),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // The tick's variable overlay: values produced while this tick runs,
    // layered over the bindings just read. It starts empty and nothing writes
    // to it yet, so every substitution below resolves exactly as it did before
    // the overlay existed. What the overlay buys is that the tick now has one
    // live view of its own variables, reached by every site that resolves one,
    // rather than three separate snapshots taken before the advancement loop.
    let overlay = crate::engine::substitute::VariableOverlay::new();

    let machine_state = match derive_machine_state(&header, &events, &backend.session_dir(&name)) {
        Some(ms) => ms,
        None => {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: "corrupt state file: cannot derive current state".to_string(),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // Verify template hash
    let template_bytes = match std::fs::read(&machine_state.template_path) {
        Ok(b) => b,
        Err(e) => {
            let recorded = events.iter().find_map(|e| match &e.payload {
                EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path),
                _ => None,
            });
            let message = match recorded {
                Some(recorded) if machine_state.template_path.is_empty() => format!(
                    "session '{name}' records its compiled template at {recorded:?}, which is \
                     neither in the template cache nor the session's own copy, so koto won't run \
                     it; nothing ran. {}",
                    crate::engine::persistence::TEMPLATE_ELSEWHERE
                ),
                _ => format!(
                    "failed to read template {}: {}",
                    machine_state.template_path, e
                ),
            };
            let ne = NextError {
                code: NextErrorCode::TemplateError,
                message,
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };
    let actual_hash = sha256_hex(&template_bytes);
    if actual_hash != machine_state.template_hash {
        let ne = NextError {
            code: NextErrorCode::TemplateError,
            message: format!(
                "template hash mismatch: header says {} but cached template hashes to {}",
                machine_state.template_hash, actual_hash
            ),
            details: vec![],
        };
        let json = serde_json::json!({"error": ne});
        exit_with_error_code(json, ne.code.exit_code());
    }

    let compiled: CompiledTemplate = match serde_json::from_slice(&template_bytes) {
        Ok(t) => t,
        Err(e) => {
            let ne = NextError {
                code: NextErrorCode::TemplateError,
                message: format!(
                    "failed to parse template {}: {}",
                    machine_state.template_path, e
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // Someone whose key goes unused because the classifier is off is told so
    // at the first state with a use. The view built next has no checks left on
    // `none`, so those states are read from the whole template.
    let unused_key = crate::cli::check_evaluator::UnusedKeyLine::new(
        decider_settings.unused_key_line(),
        &compiled,
    );
    unused_key.reached(&machine_state.current_state);

    // Decider checks (DESIGN-koto-decider-checks.md, Decision 4). The tick
    // runs on a view of the template that holds only the criteria the user's
    // settings let act, and no check without one, so a state behaves exactly
    // as if the rest weren't declared. Those to be asked on trial are kept
    // apart, for the evaluator alone. A user who can't consult --
    // not opted in, or no provider could be built -- keeps none. The view is
    // built only when the template declares a check.
    let has_decider_checks = crate::cli::check_evaluator::declares_checks(&compiled);
    let check_provider = if has_decider_checks && decider_settings.opted_in() {
        crate::decider::build_decider(&decider_settings)
    } else {
        None
    };
    let (compiled, trial_checks) = if has_decider_checks {
        let setting = match check_provider {
            Some(_) => decider_settings.classifier(),
            None => crate::decider::ClassifierSetting::None,
        };
        crate::cli::check_evaluator::for_setting(compiled, setting)
    } else {
        (compiled, Default::default())
    };
    // The per-call consultation cap, shared by the routing decider's port and
    // the check evaluator. What is asked on trial draws from the holder's own.
    let consult_budget = crate::cli::check_evaluator::ConsultBudget::new();
    // The per-call unit budget unit-mode checks draw from, apart from the
    // shared cap so units never spend the routing decider's allowance.
    let unit_budget = crate::cli::check_evaluator::UnitBudget::new();

    // Check for reserved variable name collisions in the template.
    for reserved in crate::cli::vars::RESERVED_VARIABLE_NAMES {
        if compiled.variables.contains_key(*reserved) {
            let err = NextError {
                code: NextErrorCode::TemplateError,
                message: format!(
                    "template declares reserved variable '{}'; this name is injected by the runtime and cannot be redefined",
                    reserved
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }
    }

    // Build the runtime variable map for {{SESSION_DIR}} and {{SESSION_NAME}} substitution.
    let mut runtime_vars = std::collections::HashMap::new();
    runtime_vars.insert(
        "SESSION_DIR".to_string(),
        backend.session_dir(&name).to_string_lossy().to_string(),
    );
    runtime_vars.insert("SESSION_NAME".to_string(), name.clone());

    // The leg pointer, read once for the whole tick: it gates the `leg`
    // object, the abandonment notice, and the terminal tick's promotion.
    // Almost no session carries one, and the read is a single `open` on
    // a path that is not there (DESIGN-request-lifecycle.md Decision 3).
    //
    // The abandonment check is deliberately NOT hoisted alongside it:
    // its first delivery appends a record to the child's log, and the
    // epoch fence must reject a displaced writer before any
    // persistence call. Each directive funnel runs the check for itself,
    // past the fence.
    let leg_pointer =
        crate::engine::leg_pointer::read_pointer_best_effort(&backend.session_dir(&name));

    // Every `capture_stdout_as` name in the template, mapped to the state that
    // delivers it. Read once per tick and shared by every position that
    // refuses an undelivered name: gate evaluation (the `--to` guard and the
    // advancement loop), the action closure before it hands a command to
    // `sh -c`, and the final directive substitution after the loop. The
    // template compiled, so the map is available; an error building it is
    // unreachable and costs the check nothing.
    let capture_names = compiled.capture_names().unwrap_or_default();

    // The environment every command this tick runs with, built once so a
    // gate, the `--to` guard and an action can't see different ones
    // (DESIGN-koto-fixed-environment.md). A session without a record adopted
    // one above, so a missing record here is a defect; the tick refuses rather
    // than running commands with the caller's environment. The stale list is a
    // few `stat` calls; it only shapes the notes on the response.
    let (command_env, stale_values) = match crate::engine::command_env::for_tick(
        header.command_environment.as_ref(),
        &compiled.pass_env,
        &name,
        backend.session_dir(&name).parent(),
        &config_keys,
        &session_vars,
        |n| std::env::var(n).ok(),
    ) {
        Ok(built) => built,
        Err(missing) => {
            let ne = NextError {
                code: NextErrorCode::PreconditionFailed,
                message: format!("session '{}': {}", name, missing),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // This tick's `--tick-env` / `--tick-path` override (koto#848): checked
    // against the execution anchor, recorded as an event, then applied to
    // the commands this tick starts and no later tick's. The response's
    // `command_env_notice` says what the override applied or, without one,
    // which of the caller's values won't reach the commands. It's in the
    // JSON, not on stderr, because callers that merge stderr into the JSON
    // they parse would break on a line that fires on ordinary ticks. A
    // response with nothing to say is unchanged.
    let mut command_env_notice: Option<String> = None;
    let command_env = if tick_override.is_empty() {
        if let Some(record) = header.command_environment.as_ref() {
            let names = crate::engine::command_env::unapplied(record, &compiled.pass_env, |n| {
                std::env::var(n).ok()
            });
            if !names.is_empty() {
                command_env_notice = Some(crate::engine::command_env::unapplied_notice(&names));
            }
        }
        command_env
    } else {
        if let Some(dir) = &tick_override.path_prepend {
            if let Err(message) =
                crate::engine::command_env::check_outside_anchor(dir, &execution_dir)
            {
                let ne = NextError {
                    code: NextErrorCode::PreconditionFailed,
                    message,
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }
        }
        // Logged before the gate evaluator, any --to guard or any action
        // runs, so every command the override reaches comes after its
        // record in the log. A tick that then starts no command still
        // leaves the event.
        let payload = EventPayload::CommandEnvOverride(crate::engine::types::CommandEnvOverride {
            state: machine_state.current_state.clone(),
            path_prepend: tick_override.path_prepend.clone(),
            vars: tick_override.vars.iter().cloned().collect(),
        });
        if let Err(e) = backend.append_event(&name, &payload, &now_iso8601()) {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: format!("session '{}': recording the tick's override: {:#}", name, e),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
        command_env_notice = Some(tick_override.notice());
        tick_override.apply(&command_env)
    };

    let check_evaluator = check_provider.map(|provider| {
        crate::cli::check_evaluator::CliCheckEvaluator::new(
            backend,
            &name,
            provider,
            decider_settings.endpoint_origin(),
            consult_budget.clone(),
            &execution_dir,
            &command_env,
        )
        .with_ledger_root(ledger_root())
        .with_unit_budget(unit_budget)
        .with_set_aside(trial_checks)
        // Every tick that consults waits for the lock; an evaluator built
        // without this tries it once.
        .with_lock_wait(crate::cli::check_evaluator::lock_wait_for(
            decider_settings.timeout(),
        ))
    });

    // The one gate evaluator this tick uses, wherever it evaluates gates.
    let tick_gates = TickGates {
        runtime_vars: &runtime_vars,
        variables: &variables,
        overlay: &overlay,
        capture_names: &capture_names,
        execution_dir: &execution_dir,
        command_env: &command_env,
        context_store,
        session: &name,
        request_root: crate::koto_home::koto_home(),
        checks: check_evaluator.as_ref(),
    };

    // 4. Handle --to (directed transition) -- single-shot, no advancement loop
    if let Some(ref target) = to {
        let current_state = &machine_state.current_state;

        // Look up the current template state to validate the target.
        let current_template_state = match compiled.states.get(current_state) {
            Some(s) => s,
            None => {
                let ne = NextError {
                    code: NextErrorCode::TemplateError,
                    message: format!("state '{}' not found in template", current_state),
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }
        };

        // Validate target is a valid transition from current state.
        let valid_targets: Vec<&str> = current_template_state
            .transitions
            .iter()
            .map(|t| t.target.as_str())
            .collect();

        if !valid_targets.contains(&target.as_str()) {
            let err = NextError {
                code: NextErrorCode::PreconditionFailed,
                message: format!(
                    "state '{}' does not have a transition to '{}'",
                    current_state, target
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }

        // Validate target state exists in template.
        if !compiled.states.contains_key(target) {
            let ne = NextError {
                code: NextErrorCode::TemplateError,
                message: format!("target state '{}' not found in template", target),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }

        // A gate declared `overridable: false` holds against `--to` too
        // (Issue #251). Only the non-overridable gates the edge to the target
        // depends on are evaluated -- overridable gates are still skipped, so
        // `--to` stays the recovery path for a stuck session -- and the
        // refusal comes before the append, so a refused `--to` leaves the log
        // untouched. The evaluation is not recorded as `GateEvaluated`: a
        // passing `--to` appends exactly what it did before this check.
        let guard_gates =
            crate::engine::advance::directed_target_guard_gates(current_template_state, target);
        if !guard_gates.is_empty() {
            // The children-complete evaluator reads the log as the tick found
            // it: nothing has been appended yet on this path. It collects
            // nothing either: no lock is held yet, and a refused `--to` must
            // leave the log as it was.
            let children_eval =
                |gate: &crate::template::types::Gate| -> crate::gate::StructuredGateResult {
                    evaluate_children_complete(
                        backend,
                        &name,
                        &events,
                        &compiled,
                        current_state,
                        gate,
                        // `None`: no collection, and no reads to hand on.
                        None,
                    )
                };
            let results = match tick_gates.evaluate(&guard_gates, &children_eval) {
                Ok(results) => results,
                Err(crate::engine::substitute::GateRefusal::Value(refusal)) => {
                    refuse_value(&name, current_state, &refusal, &events, &overlay)
                }
                Err(crate::engine::substitute::GateRefusal::Capture(refusal)) => {
                    let err = NextError {
                        code: NextErrorCode::CaptureUnset,
                        message: format!(
                            "cannot take --to '{}': gate '{}' in state '{}' is declared \
                             overridable: false, and its {} reads {{{{{}}}}}, which state '{}' \
                             delivers with capture_stdout_as and this run has not produced; \
                             the gate did not run",
                            target,
                            refusal.gate,
                            current_state,
                            refusal.field,
                            refusal.key,
                            refusal.producer
                        ),
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
            };
            let blockers = crate::engine::advance::directed_target_blockers(
                current_template_state,
                target,
                &results,
            );
            if !blockers.is_empty() {
                let quoted: Vec<String> = blockers.iter().map(|g| format!("'{}'", g)).collect();
                // A guard gate that failed because the recorded environment is
                // stale, or couldn't find its command, is named here too: this
                // refusal is the only response the tick gives.
                let environment_note = header
                    .command_environment
                    .as_ref()
                    .and_then(|record| {
                        command_environment_note(
                            &name,
                            record,
                            &stale_values,
                            &command_env.failures(),
                        )
                    })
                    .map(|note| format!(". {}", note.trim_end()))
                    .unwrap_or_default();
                let err = NextError {
                    code: NextErrorCode::GateBlocked,
                    message: format!(
                        "cannot take --to '{}': the transition from '{}' depends on {} {} \
                         declared overridable: false, and the current result does not \
                         satisfy that transition; nothing was recorded{}",
                        target,
                        current_state,
                        if blockers.len() == 1 { "gate" } else { "gates" },
                        quoted.join(", "),
                        environment_note
                    ),
                    details: blockers
                        .iter()
                        .map(|g| ErrorDetail {
                            field: format!("gates.{}", g),
                            reason: "the overridable: false gate's current result does not \
                                     satisfy the transition to the target"
                                .to_string(),
                        })
                        .collect(),
                };
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }
        }

        // A `--to` that moves past overridable gates that haven't passed is
        // a gate pass (decision record, R24): its decider is resolved before
        // anything is written, and with none established the tick refuses
        // with nothing appended and a `refused` decision recorded.
        let skipped = crate::engine::advance::directed_target_skipped_gates(
            current_template_state,
            current_state,
            target,
            &events,
        );
        let gate_pass = (!skipped.is_empty()).then(|| {
            decisions::directed_gate_pass(
                backend,
                &name,
                &header.session_id,
                current_state,
                &events,
                &skipped.join(","),
                rationale.clone(),
                &decider_args,
            )
        });

        // A directed exit from a batching state may record its batch below,
        // so it takes the same lock the advance path holds before it writes
        // anything (Issue #263). Contention refuses with nothing written.
        let _batch_lock = if state_is_batch_scoped(&compiled, current_state, &events) {
            Some(lock_batch_parent_or_exit(backend, &name))
        } else {
            None
        };

        // Append directed_transition event, with its gate-pass decision in
        // the decision store's critical section when it passes a gate.
        let payload = |decision| EventPayload::DirectedTransition {
            from: current_state.clone(),
            to: target.clone(),
            rationale: rationale.clone(),
            decision,
        };
        // Captured so the in-memory event built below (for the delivery
        // predicate) carries the same timestamp actually persisted,
        // rather than a second, slightly later `now_iso8601()` call.
        // A wait the state being left recorded ends before the move is
        // recorded (crate::engine::wait_on_entry).
        if let Err(e) = crate::engine::wait_on_entry::end_before_leaving(
            backend,
            &name,
            &payload(None),
            Some(&compiled),
        ) {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: e.to_string(),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
        let directed_ts = now_iso8601();
        let appended = match &gate_pass {
            None => backend
                .append_event(&name, &payload(None), &directed_ts)
                .map_err(|e| (NextErrorCode::PersistenceError, e.to_string())),
            Some(prepared) => crate::decisions::gate_pass::record_with_event(
                backend,
                prepared,
                &directed_ts,
                |decision| payload(Some(decision)),
            )
            .map(|_| ())
            .map_err(|e| {
                let code = match e.code {
                    // A held lock is a wait, not a wrong input: exit 3, so
                    // the agent runs the tick again instead of changing it.
                    crate::decisions::gate_pass::EVENT_APPEND_FAILED
                    | "decision_write_failed"
                    | crate::decisions::codes::STORE_LOCK_HELD => NextErrorCode::PersistenceError,
                    _ => NextErrorCode::InvalidDecision,
                };
                (code, e.message)
            }),
        };
        if let Err((code, message)) = appended {
            let ne = NextError {
                code,
                message,
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }

        unused_key.reached(target);

        // Clear the target's `clear_on_entry` keys for this entry before the
        // response goes out, so a `koto context exists` right after `--to`
        // already sees them gone. A removal that fails leaves no record and
        // the target's next tick clears them before anything reads context.
        if let Some(target_state) = compiled.states.get(target.as_str()) {
            if let Err(e) = crate::engine::clear_on_entry::apply_from_log(
                backend,
                context_store,
                &name,
                target,
                &target_state.clear_on_entry,
            ) {
                eprintln!(
                    "warning: clearing the context keys of state {:?} failed: {}; \
                     the next tick clears them",
                    target, e
                );
            }
        }

        // The decider ledger's `directed_exit` record: this `--to` left a
        // visit whose consultation wasn't applied, before the agent answered,
        // paired with that consultation by `visit_seq` (koto#254). Written
        // only once the transition is recorded, so a `--to` refused above
        // leaves no ledger record either. A failed write is one warning.
        if let Some(record) = crate::cli::decider_port::directed_exit_record(
            &name,
            Some(header.session_id.as_str()),
            &events,
            current_state,
            current_template_state.accepts.as_ref(),
            target,
        ) {
            crate::decider::ledger::append_or_warn(ledger_root().as_deref(), &record);
        }

        // Dispatch on the new (target) state, skip gate evaluation.
        let target_template_state = compiled.states.get(target).unwrap();
        let gate_results = std::collections::BTreeMap::new();

        match dispatch_next(target, target_template_state, true, &gate_results) {
            Ok(resp) => {
                // The overlay is provably empty here -- this path returns
                // before the advancement loop, and the loop is the only thing
                // that writes to it -- but it goes through the same helper as
                // the natural path so the two directives resolve identically
                // by construction rather than by inspection.
                let resp = resp.with_substituted_directive(|d| {
                    substitute_plain(d, &runtime_vars, &variables, &overlay)
                });

                // Whether the target phase's delivery window already
                // carries a delivery. Guarded by `details.is_empty()`
                // like the natural path, so an instruction-free phase
                // pays neither this check nor the write below. The event
                // list is built in memory from `events` (read once at
                // tick start, before this directed transition appended)
                // plus the `DirectedTransition` payload just appended
                // above -- no re-read of the log, which is what keeps
                // this path from performing a file read the pre-change
                // binary did not perform (PRD R18).
                // `instructions_delivered_this_window` only inspects
                // `.payload`, so a synthetic `Event` wrapping the same
                // payload and timestamp already persisted is equivalent
                // to reading it back.
                //
                // This call is decision-bearing, and the case that makes
                // it so is `koto next --to P` issued while the workflow
                // already stands at `P`. The event just appended is then
                // a `DirectedTransition { from: P, to: P }`, which does
                // not open a delivery window, so the scan looks past it
                // to whatever window is already open -- and suppresses
                // if that window holds a delivery. A hand-driven lap of
                // a declared loop is not an arrival.
                //
                // It does not always suppress there, and the exceptions
                // are the rule working: a window with no record (a crash
                // between printing a response and appending its record,
                // or a `--to P` issued as the very first tick after
                // init) answers `false` and delivers, because the rule
                // is keyed on a recorded delivery rather than on the
                // shape of the entry event.
                //
                // On every other directed transition the answer is
                // `false`, because those open a window and the synthetic
                // event is the newest element with nothing after it. An
                // earlier version of this comment claimed that was
                // provably the answer on *every* call; it was true while
                // a self-entry opened a window and is not now. Sharing
                // one predicate with the natural path, rather than
                // hardcoding either answer here, is what let the
                // boundary move without this call site noticing.
                let already_delivered = if target_template_state.details.is_empty() {
                    false
                } else {
                    let post_events: Vec<Event> = events
                        .iter()
                        .cloned()
                        .chain(std::iter::once(Event {
                            seq: events.len() as u64 + 1,
                            timestamp: directed_ts.clone(),
                            event_type: payload(None).type_name().to_string(),
                            payload: payload(None),
                            idempotency_hash: None,
                        }))
                        .collect();
                    instructions_delivered_this_window(&post_events, target)
                };
                let resp = resp.with_details_suppressed_unless_full(already_delivered, full);

                // The recovery pointer, spliced before the abandonment
                // notice below for the same both-apply ordering the
                // natural path follows. Gated on whether the *target*
                // phase declares instructions, not on whether this
                // response carries them.
                let resp = if target_template_state.details.is_empty() {
                    resp
                } else {
                    resp.with_directive_prefix(RECOVERY_POINTER)
                };

                // The abandonment notice, spliced after classification
                // and after variable substitution. Prepending
                // caller-influenced text ahead of the substitution
                // closure would expose it to `{{...}}` expansion, and
                // the substitution helper is a sequential replace over a
                // map rather than a single pass — so a value substituted
                // early can be rescanned by a later key
                // (DESIGN-request-lifecycle.md Decision 4).
                //
                // This path carries the notice but not the envelope
                // sibling and not the `leg` object: it prints the
                // response directly rather than through the advance
                // loop's envelope map.
                let abandoned_leg = leg_pointer
                    .as_ref()
                    .and_then(|p| discover_abandoned_leg(backend, &name, p, &events));
                let resp = match &abandoned_leg {
                    Some(a) => resp.with_directive_prefix(&a.directive_prefix()),
                    None => resp,
                };

                // What the recorded environment explains about this tick:
                // a failure a stale value or a missing command accounts
                // for, or stale values alone. On the response only; the
                // guard's evidence is untouched.
                let resp = match header.command_environment.as_ref().and_then(|record| {
                    command_environment_note(&name, record, &stale_values, &command_env.failures())
                }) {
                    Some(note) => resp.with_directive_prefix(&note),
                    None => resp,
                };

                // The adoption notices, spliced last so they are the
                // first thing the agent reads: each reports a binding
                // that was just created, which every later tick of this
                // session runs under. The anchor's is spliced after the
                // environment's, so it reads first.
                let resp = match &environment_adopted {
                    Some((record, dropped)) => resp
                        .with_directive_prefix(&environment_adopted_notice(&name, record, dropped)),
                    None => resp,
                };
                let resp = match &anchor_adopted {
                    Some(anchor) => {
                        resp.with_directive_prefix(&execution_anchor_adopted_notice(&name, anchor))
                    }
                    None => resp,
                };
                // A directed exit from a batching state whose batch is
                // complete records it, as the advance path does when a
                // tick leaves one (Issue #263): a consumer in the target
                // state reads `batch_final_view` whichever way the parent
                // left. An incomplete batch records nothing.
                if target != current_state
                    && crate::cli::batch::state_has_materialize_children(&compiled, current_state)
                {
                    crate::cli::batch::finalize_batch_if_complete(
                        backend,
                        context_store,
                        &name,
                        &compiled,
                        current_state,
                        None,
                    );
                }
                // The terminal result rides the response, so it is found or
                // resolved before printing and the same record is handed to
                // the completion block below.
                let terminal = if target_template_state.terminal {
                    Some(terminal_record(
                        backend,
                        context_store,
                        &name,
                        &compiled,
                        target,
                    ))
                } else {
                    None
                };
                let decided = terminal
                    .as_ref()
                    .map(|_| terminal_retention(backend, &name, &compiled, target, no_cleanup));
                let retention = decided.as_ref().and_then(|(reason, _)| *reason);
                let resp = match (&terminal, &decided) {
                    (Some(record), Some((_, guard))) => resp
                        .with_terminal_result(record.result.clone())
                        .with_retention(terminal_retention_report(
                            backend, &name, &compiled, retention, guard,
                        )),
                    _ => resp,
                };
                // A directed move into a state that routes a retry offers it
                // on this response too, as an arrival by advance does
                // (koto#277). This must run after `finalize_batch_if_complete`
                // above: the offer is built from the batch that call records.
                // The log is read only for a target that can offer one, so
                // other directed moves cost no extra read.
                let retryable = if crate::cli::batch::state_may_offer_retry(&compiled, target) {
                    let post_events = backend
                        .read_events(&name)
                        .map(|(_, evts)| evts)
                        .unwrap_or_default();
                    crate::cli::batch::retryable_children_after_batch(
                        &post_events,
                        &compiled,
                        target,
                        &name,
                        &|child| backend.exists(child),
                    )
                } else {
                    Vec::new()
                };
                // Serialized through a flattening wrapper rather than a
                // `serde_json::Value`, which would sort the keys: the response
                // keeps its own key order, and one with nothing to offer stays
                // byte-identical to what it was (tests/next_response_baseline.rs).
                #[derive(serde::Serialize)]
                struct DirectedResponse<'a> {
                    #[serde(flatten)]
                    resp: &'a next_types::NextResponse,
                    #[serde(skip_serializing_if = "Vec::is_empty")]
                    reserved_actions: Vec<crate::cli::retry::ReservedAction>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    questions: Option<serde_json::Value>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    command_env_notice: Option<&'a str>,
                    #[serde(flatten)]
                    lost: serde_json::Map<String, serde_json::Value>,
                }
                let mut shown = serde_json::Map::new();
                crate::session::lost_piece::attach(&mut shown, &lost);
                let out = DirectedResponse {
                    resp: &resp,
                    reserved_actions: crate::cli::retry::synthesize_reserved_actions(
                        &name, &retryable,
                    ),
                    questions: crate::decisions::questions::report(backend, &name),
                    command_env_notice: command_env_notice.as_deref(),
                    lost: shown,
                };
                let printed = serde_json::to_string(&out)?;
                // The rules the directive carries, recorded before
                // `instructions_delivered`, in the order the natural path
                // uses. No gate ran on this path, so there are no check
                // deliveries to put ahead of them. Recorded before the
                // print, as the natural path explains.
                settle_wait(
                    backend,
                    context_store,
                    &name,
                    &compiled,
                    target,
                    events.last().map(|e| e.seq).unwrap_or(0),
                    &variables,
                    &overlay,
                );
                append_rule_deliveries(
                    |payload, ts| backend.append_event(&name, payload, ts),
                    directive_deliveries(&compiled, &resp, &variables, &overlay),
                );
                // The delivery record is appended before the print -- see
                // the natural-advancement path for why. Non-fatal on error.
                // Every response that prints a directive is recorded, with
                // whether it carried the details: details suppression counts
                // only the records that did, and the run journal reads any
                // record as "the directive was shown".
                if resp.directive_parts().is_some() {
                    let ts = now_iso8601();
                    let delivery_payload = EventPayload::InstructionsDelivered {
                        state: target.clone(),
                        details_included: Some(resp.carries_details()),
                    };
                    if let Err(e) = backend.append_event(&name, &delivery_payload, &ts) {
                        eprintln!(
                            "warning: failed to append InstructionsDelivered event: {}",
                            e
                        );
                    }
                }
                crate::session::lost_piece::record_seen(backend, &name, &lost);
                journal_response(journal_root, backend, &name, &resp);
                // The answer goes out through the output check, once the
                // tick's writes are pushed.
                let mut print = |kept: Option<next_types::RetentionReason>| match kept {
                    Some(reason) => write_contract::emit(&retained_instead(&printed, reason)),
                    None => write_contract::emit(&printed),
                };
                // Deliver the result, then clean up unless the session is kept.
                if let (
                    next_types::NextResponse::Terminal {
                        state: final_state, ..
                    },
                    Some(record),
                ) = (&resp, &terminal)
                {
                    finish_terminal_tick(
                        backend,
                        context_store,
                        journal_root,
                        &name,
                        &header,
                        &compiled,
                        final_state,
                        retention,
                        record,
                        _batch_lock.as_ref(),
                        &mut print,
                    );
                } else {
                    print(None);
                }
                crate::exit::exit(0);
            }
            Err(err) => {
                let code = err.code.exit_code();
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, code);
            }
        }
    }

    // Get current state info for evidence validation.
    let current_state = &machine_state.current_state;
    let template_state = match compiled.states.get(current_state) {
        Some(s) => s,
        None => {
            let ne = NextError {
                code: NextErrorCode::TemplateError,
                message: format!("state '{}' not found in template", current_state),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };

    // Past the fence, so a displaced writer is rejected before the
    // notice's first delivery appends anything to the child's log.
    let abandoned_leg = leg_pointer
        .as_ref()
        .and_then(|p| discover_abandoned_leg(backend, &name, p, &events));

    // 5. Handle --with-data (evidence submission)
    if let Some(ref data_str) = with_data {
        // Check that the current state is not terminal.
        if template_state.terminal {
            let err = NextError {
                code: NextErrorCode::TerminalState,
                message: format!(
                    "cannot submit evidence: state '{}' is terminal",
                    current_state
                ),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }

        // Check that the state has an accepts block.
        let accepts = match &template_state.accepts {
            Some(a) => a,
            None => {
                let err = NextError {
                    code: NextErrorCode::PreconditionFailed,
                    message: format!(
                        "state '{}' does not accept evidence (no accepts block)",
                        current_state
                    ),
                    details: vec![],
                };
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }
        };

        // Parse the JSON payload and reject the reserved "gates" key.
        let data = match validate_with_data_payload(data_str) {
            Ok(v) => v,
            Err(err) => {
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }
        };

        // Issue #14: intercept `retry_failed` BEFORE the evidence
        // validator runs. `retry_failed` is a reserved top-level
        // evidence key (like `gates`) — it must not round-trip through
        // the template's `accepts` schema because the schema rejects
        // unknown fields. The retry handler writes its own
        // EvidenceSubmitted events and returns; control then falls
        // through to the advance loop, which observes the new evidence
        // on its next read (`derive_evidence` + `merge_epoch_evidence`)
        // and fires the template transition on
        // `when: evidence.retry_failed: present`.
        //
        // Precedence for the retry flow:
        // 1. Reject malformed payloads with a typed `InvalidRetryReason`.
        // 2. Validate the retry set against the on-disk children.
        // 3. Append parent events, dispatch per-child paths.
        match crate::cli::retry::parse_retry_failed(&data) {
            Ok(Some(payload)) => {
                // The payload is well-formed; continue into
                // handle_retry_failed. Parse any companion `tasks`
                // field so retry-respawn can use the CURRENT submission
                // entry; absence is fine (respawn falls back to the
                // child's recorded spawn_entry).
                let submitted_entries: Vec<crate::engine::batch_validation::TaskEntry> = data
                    .as_object()
                    .and_then(|m| {
                        template_state
                            .materialize_children
                            .as_ref()
                            .and_then(|hook| m.get(&hook.from_field))
                    })
                    .and_then(|raw| {
                        serde_json::from_value::<Vec<crate::engine::batch_validation::TaskEntry>>(
                            raw.clone(),
                        )
                        .ok()
                    })
                    .unwrap_or_default();

                // Enumerate extra top-level evidence keys so R10 can
                // flag `MixedWithOtherEvidence`. Reserved keys the
                // runtime injects itself (`gates`) are already rejected
                // above; `tasks` accompanying a retry is technically a
                // mixed payload under R10, but the companion task list
                // is explicitly allowed so the retry entry can update
                // template/vars. We filter that field out too.
                let extra_top_level: Vec<String> = data
                    .as_object()
                    .map(|obj| {
                        obj.keys()
                            .filter(|k| {
                                let k = k.as_str();
                                if k == "retry_failed" {
                                    return false;
                                }
                                // Exclude the batch hook's task-list
                                // field when present; it's the
                                // companion for retry-respawn.
                                if let Some(hook) = template_state.materialize_children.as_ref() {
                                    if k == hook.from_field {
                                        return false;
                                    }
                                }
                                true
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();

                let submitter_cwd = std::env::current_dir().ok();
                let outcome = match crate::cli::retry::handle_retry_failed(
                    backend,
                    &name,
                    current_state,
                    &payload,
                    &extra_top_level,
                    submitter_cwd,
                    &submitted_entries,
                ) {
                    Ok(o) => o,
                    Err(batch_err) => {
                        let code = batch_err.exit_code();
                        exit_with_error_code(batch_err.to_envelope(), code);
                    }
                };

                // Stash the outcome for later (response sibling).
                RETRY_OUTCOME.with(|cell| {
                    *cell.borrow_mut() = Some(outcome);
                });
                // Skip the remainder of the with-data block (evidence
                // validator, batch R0-R9, generic EvidenceSubmitted).
                // Fall through to the rest of `handle_next` so the
                // advance loop runs on the fresh parent log.
            }
            Ok(None) => {
                // No retry_failed key — proceed with the normal
                // evidence-validation path below.
            }
            Err(reason) => {
                let batch_err = crate::cli::batch_error::BatchError::InvalidRetryRequest { reason };
                let code = batch_err.exit_code();
                exit_with_error_code(batch_err.to_envelope(), code);
            }
        }

        // Skip the rest of the --with-data block if retry_failed was
        // consumed above: those paths are mutually exclusive under
        // R10's MixedWithOtherEvidence rule. The retry handler already
        // wrote the parent's EvidenceSubmitted events directly, so we
        // must not fall through to validate_evidence (which would
        // reject the reserved key) or the generic EvidenceSubmitted
        // append (which would duplicate the handler's write).
        let retry_consumed = data
            .as_object()
            .is_some_and(|m| m.contains_key("retry_failed"));
        if !retry_consumed {
            // Validate evidence against schema.
            if let Err(validation_err) = validate_evidence(&data, accepts) {
                let details: Vec<ErrorDetail> = validation_err
                    .field_errors
                    .iter()
                    .map(|fe| ErrorDetail {
                        field: fe.field.clone(),
                        reason: fe.reason.clone(),
                    })
                    .collect();
                let err = NextError {
                    code: NextErrorCode::InvalidSubmission,
                    message: "evidence validation failed".to_string(),
                    details,
                };
                let json = serde_json::json!({"error": err});
                exit_with_error_code(json, err.code.exit_code());
            }

            // Batch runtime validation (R0-R9). Runs PRE-APPEND so a
            // malformed batch submission (cycles, dangling refs, reserved
            // names, duplicate names, oversize payload) never leaves a
            // state footprint on the parent's event log — the "zero state
            // on parent's event log" guarantee from Issue #9. The validator
            // is a pure function; existing children are snapshotted from
            // the backend so R8 can compare the submission against the
            // canonical-form `spawn_entry` of each already-materialized
            // child.
            //
            // When the current state carries no `materialize_children`
            // hook this block is a no-op. When the hook's `from_field`
            // does not appear in the submitted evidence (optional task
            // list), we also skip — there's nothing to validate.
            if let Some(hook) = template_state.materialize_children.as_ref() {
                if let Some(raw) = data.as_object().and_then(|m| m.get(&hook.from_field)) {
                    match serde_json::from_value::<Vec<crate::engine::batch_validation::TaskEntry>>(
                        raw.clone(),
                    ) {
                        Ok(tasks) => {
                            let existing =
                                crate::cli::batch::build_existing_children_snapshot(backend, &name);
                            if let Err(batch_err) =
                                crate::engine::batch_validation::validate_batch_submission(
                                    &tasks, &existing,
                                )
                            {
                                let code = batch_err.exit_code();
                                exit_with_error_code(batch_err.to_envelope(), code);
                            }
                        }
                        Err(e) => {
                            // Structural check in validate_evidence guarantees
                            // the value is an array of objects, but a deeper
                            // parse failure (unknown field shape, etc.) should
                            // still surface as InvalidSubmission rather than
                            // passing through to EvidenceSubmitted.
                            let err = NextError {
                                code: NextErrorCode::InvalidSubmission,
                                message: format!("batch task list failed to parse: {}", e),
                                details: vec![],
                            };
                            let json = serde_json::json!({"error": err});
                            exit_with_error_code(json, err.code.exit_code());
                        }
                    }
                }
            }

            // Append evidence_submitted event.
            let fields: HashMap<String, serde_json::Value> = data
                .as_object()
                .expect("validate_evidence guarantees object input")
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            // Capture the submitter's working directory so the batch
            // scheduler's path resolver (Decision 4 / 14 in
            // DESIGN-batch-child-spawning.md) can use it as the final
            // fallback for relative child-template paths. Best-effort:
            // a failure here (deleted cwd, permission issues) leaves the
            // field `None` and the resolver tolerates the absence.
            let submitter_cwd = std::env::current_dir().ok();
            // The enum and boolean values telemetry may carry, read against
            // the state's declared `accepts` while the compiled template is
            // at hand; the run journal relays them as `evidence_field`.
            let exported_fields = crate::telemetry::exported_fields(
                accepts,
                data.as_object()
                    .expect("validate_evidence guarantees object input"),
            );
            let payload = EventPayload::EvidenceSubmitted {
                state: current_state.clone(),
                fields,
                submitter_cwd,
                source: None,
                exported_fields,
            };
            if let Err(e) = backend.append_event(&name, &payload, &now_iso8601()) {
                let ne = NextError {
                    code: NextErrorCode::PersistenceError,
                    message: e.to_string(),
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }

            // The decider ledger's `answered` record: the agent's answer on
            // a visit whose consultation wasn't applied, paired with it by
            // `visit_seq`. Written whatever the decider mode is now, so a
            // user who turned the decider off still completes the pair. A
            // failed write is one warning and nothing more.
            if let Some(record) = crate::cli::decider_port::answered_record(
                &name,
                Some(header.session_id.as_str()),
                &events,
                current_state,
                accepts,
                data.as_object()
                    .expect("validate_evidence guarantees object input"),
            ) {
                crate::decider::ledger::append_or_warn(ledger_root().as_deref(), &record);
            }
        }
    }

    // 6. For batch-scoped parents only: acquire an advisory flock on
    // the state file (non-blocking) and hold it for the rest of the
    // tick. The RAII guard released on drop keeps lock lifetime tied
    // to this function's scope.
    //
    // Non-batch workflows intentionally skip the lock. The parent-
    // lock requirement comes from the batch-child-spawning design
    // (Decision 12) where concurrent ticks on a parent state can
    // race the scheduler's read-decide-write cycle. Ordinary
    // workflows never run a scheduler, so no ordering is needed and
    // two concurrent ticks would at worst append-compete at the
    // state file level -- which the engine's existing single-writer
    // semantics handle.
    //
    // On lock contention we translate `SessionError::Locked` into
    // `BatchError::ConcurrentTick` rather than reusing
    // `NextErrorCode::ConcurrentAccess`. The batch envelope lives
    // alongside the existing `NextError` envelope on purpose: Issue
    // #10 will extend `BatchError` with additional batch-specific
    // variants, and agents need to discriminate batch errors from
    // per-state ones. `_batch_lock` is kept alive across the advance
    // loop; its field is intentionally unused.
    let _batch_lock: Option<crate::session::SessionLock> =
        if state_is_batch_scoped(&compiled, current_state, &events) {
            Some(lock_batch_parent_or_exit(backend, &name))
        } else {
            None
        };

    // A batch parent that was already running a batch when the child list
    // shipped registers the children it has, once, under the batch lock and
    // before this tick reads its log (DESIGN-parent-child-list.md). A parent
    // already on the list, or with no children spawned, reads nothing here.
    if _batch_lock.is_some() && !crate::cli::child_list::uses_child_list(&events) {
        if let Err(e) = crate::cli::child_list::backfill_if_needed(backend, &name) {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: format!("failed to register the parent's children: {}", e),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    }

    // 7. Register signal handlers for clean shutdown.
    let shutdown = Arc::new(AtomicBool::new(false));
    if let Err(e) = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown))
    {
        eprintln!("warning: failed to register SIGTERM handler: {}", e);
    }
    if let Err(e) = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&shutdown))
    {
        eprintln!("warning: failed to register SIGINT handler: {}", e);
    }

    // 8. Merge evidence from current epoch.
    // Re-read events to include the evidence_submitted we may have just appended.
    let (_, current_events) = match backend.read_events(&name) {
        Ok(result) => result,
        Err(err) => {
            let ne = NextError {
                code: NextErrorCode::PersistenceError,
                message: err.to_string(),
                details: vec![],
            };
            let json = serde_json::json!({"error": ne});
            exit_with_error_code(json, ne.code.exit_code());
        }
    };
    // The log's last seq before this tick evaluates anything: the check
    // events past it are this tick's own.
    let pre_advance_seq = current_events.last().map(|e| e.seq).unwrap_or(0);
    let epoch_events = derive_evidence(&current_events);
    let evidence = merge_epoch_evidence(&epoch_events.into_iter().cloned().collect::<Vec<_>>());

    // Whether this invocation recorded evidence for the state it starts in:
    // an `evidence_submitted` for that state that the first read didn't hold.
    // It is what makes a finding's `effect_landed` true on this state.
    let pre_evidence_seq = events.last().map(|e| e.seq).unwrap_or(0);
    let evidence_recorded = current_events.iter().any(|e| {
        e.seq > pre_evidence_seq
            && matches!(
                &e.payload,
                EventPayload::EvidenceSubmitted { state, .. } if state.as_str() == current_state
            )
    });

    // Repair any transition `context_assignments` an earlier tick recorded
    // but did not get into the store, before a context gate reads it
    // (koto#204). This is the one place a lost value is stored: a read
    // answers it from the log and writes nothing. Non-fatal: the log still
    // holds the value and the next tick tries again.
    if let Err(e) =
        crate::engine::context_assign::reconcile(context_store, &name, &current_events, None)
    {
        eprintln!("warning: failed to restore assigned context values: {}", e);
    }

    // 9. Set up I/O closures and run advancement loop.
    //
    // A `Transitioned` event carrying `context_assignments` is appended first
    // and then projected into the context store. The append is the commit
    // point; a store write that fails here is answered from the log by any
    // read and stored by the next tick, so it is reported rather than
    // failing the tick.
    //
    // The holder keeps the records of what was asked on trial until the next
    // event appended through it, in the loop or after it. An append that calls
    // the backend itself, as the clearing below does, leaves them for a later
    // one.
    let trials =
        crate::cli::trial::TrialHolder::new(ledger_root(), crate::cli::trial::trial_limit());
    let mut append_closure = |payload: &EventPayload| -> Result<(), String> {
        // The advance loop asks for a clearing by appending its event; the
        // clearing itself (re-derived from the persisted log, keys removed
        // first, then the event) happens here, where the store is. A removal
        // that fails fails the tick with nothing recorded.
        if let EventPayload::ContextCleared { state, .. } = payload {
            let keys = compiled
                .states
                .get(state)
                .map(|s| s.clear_on_entry.as_slice())
                .unwrap_or_default();
            crate::engine::clear_on_entry::apply_from_log(
                backend,
                context_store,
                &name,
                state,
                keys,
            )
            .map_err(|e| {
                format!(
                    "clearing the context keys of state {:?} failed: {}",
                    state, e
                )
            })?;
            return Ok(());
        }
        trials
            .append(backend, &name, payload, &now_iso8601())
            .map_err(|e| e.to_string())?;
        if let EventPayload::Transitioned { to, .. } = payload {
            unused_key.reached(to);
        }
        if let EventPayload::Transitioned {
            context_assignments: Some(assignments),
            ..
        } = payload
        {
            if let Err(e) =
                crate::engine::context_assign::write_assignments(context_store, &name, assignments)
            {
                eprintln!(
                    "warning: transition recorded, but writing its context_assignments failed: {}; \
                     reads answer them from the log and the next tick stores them",
                    e
                );
            }
        }
        Ok(())
    };

    // Build the children-complete gate evaluator closure. It captures the
    // session backend to call list() and read_events() for child discovery,
    // plus parent events / compiled template / current state so the
    // extended gate output (Issue #15) can reason about batch task
    // classifications (blocked/skipped attribution, derived booleans).
    let workflow_name_for_children = name.clone();
    let compiled_for_children = compiled.clone();
    let events_for_children = current_events.clone();
    let current_state_for_children = machine_state.current_state.clone();
    // What the latest collection read of the parent's open children, handed
    // to the batch scheduler after the advance, so one `koto next` reads
    // each open child once (DESIGN-parent-child-list.md, Test Plan item 6).
    let collection_reads: std::cell::RefCell<Option<crate::cli::batch::ChildReads>> =
        std::cell::RefCell::new(None);
    let collection_reads_for_children = &collection_reads;
    let children_eval =
        move |gate: &crate::template::types::Gate| -> crate::gate::StructuredGateResult {
            evaluate_children_complete(
                backend,
                &workflow_name_for_children,
                &events_for_children,
                &compiled_for_children,
                &current_state_for_children,
                gate,
                // `Some`: collect, and leave the reads for the scheduler.
                Some(collection_reads_for_children),
            )
        };

    // Substitute runtime, overlay, and template variables in every
    // substitutable gate field, then evaluate. The overlay matters because
    // this closure runs once per state the loop reaches, so a later state's
    // gate must see what an earlier state in the same tick produced.
    let gate_closure = |gates: &std::collections::BTreeMap<
        String,
        crate::template::types::Gate,
    >| { tick_gates.evaluate(gates, &children_eval) };

    let integration_closure = |_name: &str| -> Result<serde_json::Value, IntegrationError> {
        Err(IntegrationError::Unavailable)
    };

    let action_closure = |state_name: &str,
                          action: &crate::template::types::ActionDecl,
                          has_evidence: bool|
     -> ActionResult {
        // If override evidence exists, skip the action.
        if has_evidence {
            return ActionResult::Skipped;
        }

        // A capture name this run has not delivered must not reach
        // substitution. A declared variable renders its own binding, empty or
        // not, but a capture has none, so the pass-through would put the raw
        // `{{KEY}}` token into a string that is about to be handed to `sh -c`
        // -- and the command would then succeed on it. That is the same defect
        // a directive is already refused for, with a worse outcome, so it gets
        // the same refusal rather than an `__action__` failure (Issue #221).
        //
        // Checked here, before either field is substituted, so nothing is
        // spawned and no `DefaultActionExecuted` event is appended. Both layers
        // a value can arrive from are consulted, so a capture an earlier state
        // delivered in this same tick passes.
        //
        // `command` is checked before `working_dir` only because it is the
        // field an author reaches for first; either hit refuses identically.
        for (field, raw) in [
            (
                crate::engine::advance::ActionField::Command,
                &action.command,
            ),
            (
                crate::engine::advance::ActionField::WorkingDir,
                &action.working_dir,
            ),
        ] {
            if let Some((key, producer)) = crate::engine::substitute::first_unset_capture(
                raw,
                &capture_names,
                &variables,
                &overlay,
            ) {
                return ActionResult::Refused {
                    field,
                    key,
                    producer,
                };
            }
        }

        // Substitute variables in command and working_dir through the tick's
        // fixed lookup order: runtime names, then the overlay, then the log's
        // bindings. The command goes to `sh -c`, so it uses the shell-safe form
        // (Issue #186); working_dir is a path, not a shell word, so it uses the
        // plain form the directive sites use. The overlay layer is why a state
        // whose action runs after an earlier state in this same tick can use
        // what that state produced.
        let command =
            substitute_shell_command(&action.command, &runtime_vars, &variables, &overlay);
        let wd = if action.working_dir.is_empty() {
            execution_dir.clone()
        } else {
            // Resolve against the anchor: reject an absolute value, then join,
            // then canonicalize and refuse an escape
            // (DESIGN-koto-runs-commands.md Decision 8). A rejection is an
            // action failure under Decision 3 -- same stop, same response
            // shape, same `fallback` prose. `spawned: false` tells the advance
            // loop no command ran, so it appends no `DefaultActionExecuted`
            // event and counts no attempt: the failure is reported as a spawn
            // failure, which is what it is.
            let substituted =
                substitute_plain(&action.working_dir, &runtime_vars, &variables, &overlay);
            match resolve_action_working_dir(&execution_dir, &substituted) {
                Ok(dir) => dir,
                Err(message) => {
                    // Nothing ran, so koto's refusal is the whole of stderr.
                    // The message can quote a substituted value, so it goes
                    // through the redactor before anything reads it.
                    let message =
                        crate::redact::redact_str(&message, tick_gates.command_env.redactor());
                    let check = crate::findings::CheckOutput {
                        findings: Vec::new(),
                        captured: crate::findings::Captured {
                            stderr: message.clone(),
                            ..Default::default()
                        },
                        stderr_ends_with_note: true,
                        markers: Default::default(),
                    };
                    return ActionResult::Failed {
                        command,
                        failure_kind: crate::action::FailureKind::SpawnFailed,
                        exit_code: -1,
                        stdout: String::new(),
                        stderr: message.into_string(),
                        truncated: false,
                        check,
                        duration_ms: 0,
                        spawned: false,
                    };
                }
            }
        };

        // The folder is known now, so the command and the folder can be
        // checked: neither may lead into one koto fills from a bucket.
        if crate::cache::in_bucket_filled_folder(&wd) {
            return ActionResult::ValueRefused(crate::engine::value_check::ValueRefusal {
                place: "the default_action".to_string(),
                field: "working_dir",
                key: crate::template::types::extract_refs(&action.working_dir)
                    .into_iter()
                    .find(|key| variables.value_with(key, &overlay).is_some()),
            });
        }
        if let Err(refusal) = command_to_run(
            &action.command,
            &|| "the default_action".to_string(),
            &runtime_vars,
            &variables,
            &overlay,
            CommandPlace {
                start: &wd,
                env: tick_gates.command_env,
            },
        ) {
            return ActionResult::ValueRefused(refusal);
        }

        // A background action (DESIGN-host-resource-pools.md Decision 2)
        // doesn't run here: a detached runner runs it, and this tick reports
        // the run as in flight, or starts one, or reads one that ended. Its
        // pool slot is taken inside, and only when a run starts, so a tick
        // that finds its run still going touches no pool. A run that ended
        // comes back as the command's output and goes through the same
        // classification below as an ordinary action's; the events it
        // carries (`background_finished`, `pool_released`) land first.
        let workspace_name = || {
            execution_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        // The log as it is now, read only for a pooled or background action:
        // a state entered earlier in this tick has no run or queue entry yet,
        // and this read can't mistake an older visit's for it. A read that
        // fails falls back to the log as the tick began, which holds every
        // run and wait an earlier tick recorded; only a visit begun in this
        // same tick could be misread, and it has neither.
        let log = if action.background || action.pool.is_some() {
            backend
                .read_events(&name)
                .map(|(_, events)| events)
                .unwrap_or_else(|_| current_events.clone())
        } else {
            Vec::new()
        };
        // Who asks the pool for a slot. `was_waiting` is the log's word that
        // this visit already queued, which is how a waiter whose entry was
        // swept learns it lapsed (PRD R12, R26).
        // `holder_id` names this tick in the slot's holder record and the
        // nesting marker; a background start replaces it with its run's id.
        let holder_id = crate::engine::background::new_run_id();
        let requester = |pool: &str, koto_root: std::path::PathBuf| crate::pool::guard::Requester {
            koto_root,
            session: name.clone(),
            workspace: workspace_name(),
            state: state_name.to_string(),
            was_waiting: crate::pool::guard::waiting_in_visit(&log, state_name, pool),
            holder_id: holder_id.clone(),
            may_nest: true,
        };
        #[cfg(unix)]
        let mut background_events: Vec<EventPayload> = Vec::new();
        #[cfg(unix)]
        let background_output = if action.background {
            let pool = match (&action.pool, crate::koto_home::koto_home()) {
                (Some(pool), Some(koto_root)) => Some((pool.as_str(), requester(pool, koto_root))),
                _ => None,
            };
            let session_dir = backend.session_dir(&name);
            // `[background]` from the user config, read only here: a
            // machine with no background actions never reads it.
            let config_path = crate::koto_home::koto_home()
                .map(|root| root.join("config.toml"))
                .unwrap_or_default();
            let settings = if config_path.as_os_str().is_empty() {
                Ok(crate::pool::config::BackgroundSpec::default())
            } else {
                crate::pool::config::background(&config_path)
            };
            let step = crate::engine::background::tick(crate::engine::background::TickRequest {
                settings,
                config_path,
                events: &log,
                session_dir: &session_dir,
                session: &name,
                state: state_name,
                command: &command,
                working_dir: &wd,
                timeout_secs: action.timeout_secs.unwrap_or(0),
                env: tick_gates.command_env,
                pool,
            });
            match step {
                crate::engine::background::TickStep::Stop(result) => return result,
                crate::engine::background::TickStep::Finished { output, events } => {
                    background_events = events;
                    Some(output)
                }
            }
        } else {
            None
        };
        #[cfg(not(unix))]
        let background_output: Option<crate::action::CommandOutput> = None;
        let is_background = background_output.is_some();

        // The pool guard (DESIGN-host-resource-pools.md Decision 3): before
        // the command and before any gate, take a slot of the action's host
        // pool, wait for one, or stop queued. A pool the user config doesn't
        // define returns `Unpooled` and touches nothing on disk, so the
        // action runs exactly as it would without `pool`. The slot lives in
        // `_pool_slot` until this closure returns, after the command; its
        // descriptor is inherited by the command, so anything the command
        // leaves running keeps the slot held too (PRD R10).
        //
        // What the guard did is recorded (R26): `pool_queued` once on
        // joining, `pool_released` for a wait that lapsed or whose pool
        // went away, and `pool_acquired` then, once the command returns,
        // `pool_released` for a slot. They are appended before the action's
        // own record. The pool whose slot this tick holds goes in
        // `pool_held`, for the release.
        //
        // The command also gets the nesting marker for the slot it runs on,
        // so a koto it runs that reaches a pooled action of the same pool
        // runs on this slot instead of queueing behind it (PRD R13). A
        // marker that verified here means this tick is such a nested one:
        // it runs on the outer slot, takes none and records nothing.
        let mut pool_events: Vec<EventPayload> = Vec::new();
        let mut pool_held: Option<String> = None;
        let mut pool_marker: Vec<(String, String)> = Vec::new();
        let _pool_slot = match (&action.pool, crate::koto_home::koto_home()) {
            _ if is_background => None,
            (Some(pool), Some(koto_root)) => {
                let requester = requester(pool, koto_root.clone());
                let guarded = crate::pool::guard::acquire(pool, &requester);
                pool_events = guarded.queue_events(pool, &requester);
                if let Some(conditions) = guarded.outcome.blocking_condition(pool) {
                    let blocked = ActionResult::PoolBlocked(conditions);
                    if pool_events.is_empty() {
                        return blocked;
                    }
                    return ActionResult::WithEvents {
                        events: pool_events,
                        result: Box::new(blocked),
                    };
                }
                match guarded.outcome {
                    crate::pool::guard::GuardOutcome::Nested { marker, .. } => {
                        pool_marker = marker;
                        None
                    }
                    crate::pool::guard::GuardOutcome::Acquired(slot) => {
                        pool_marker = crate::pool::guard::marker_vars(
                            pool,
                            slot.index,
                            &requester.holder_id,
                            &koto_root,
                        );
                        if let Err(e) = slot.inherit_into_children() {
                            eprintln!(
                                "warning: the pool slot can't be passed to the command ({e}); \
                                 it is held only while koto waits for the command"
                            );
                        }
                        pool_events.push(EventPayload::PoolAcquired(
                            crate::engine::types::PoolAcquired {
                                state: state_name.to_string(),
                                pool: pool.clone(),
                                slot: slot.index,
                                run_id: None,
                            },
                        ));
                        pool_held = Some(pool.clone());
                        Some(slot)
                    }
                    _ => None,
                }
            }
            _ => None,
        };

        // The environment this action's command runs with: the tick's,
        // plus the nesting marker when it runs on a pool slot.
        let marked_env;
        let action_env: &crate::action::CommandEnv = if pool_marker.is_empty() {
            tick_gates.command_env
        } else {
            marked_env = tick_gates.command_env.with_vars(pool_marker);
            &marked_env
        };

        // Execute: polling or one-shot. The run time covers the whole
        // polling loop for a polling action, as its timeout does.
        let started = std::time::Instant::now();
        let output = if let Some(output) = background_output {
            output
        } else if let Some(polling) = &action.polling {
            // For polling, we need to evaluate gates inside the loop.
            // Look up the state's gates from the compiled template.
            let state_gates = match compiled
                .states
                .get(state_name)
                .map(|s| {
                    // Same helper and same order as the top-level gate closure,
                    // so a gate re-evaluated inside the polling loop resolves
                    // the names available at that point exactly as it does
                    // outside it. Two things still differ. The overlay does not
                    // yet hold this action's own capture, which is inherent --
                    // the value does not exist until the command finishes. The
                    // evaluator below passes no `children_eval`, which is a
                    // choice: see the note there.
                    substitute_gate_fields(
                        &s.gates,
                        &runtime_vars,
                        &variables,
                        &overlay,
                        &capture_names,
                        CommandPlace {
                            start: &execution_dir,
                            env: tick_gates.command_env,
                        },
                    )
                })
                .transpose()
            {
                Ok(gates) => gates.unwrap_or_default(),
                // The refusal arrives here, on the way into the action, because
                // this is where a polling state's gates are resolved -- earlier
                // than the gate block sees them, and before the command is
                // spawned. It leaves as the same stop the gate block produces,
                // so the two positions cannot report a reference differently
                // (Issue #225).
                //
                // The inherent gap noted above is what makes this reachable for
                // a gate reading the capture this very action delivers: the
                // overlay cannot hold it yet, so the reference can never resolve
                // at this position. The renderer says so in those terms rather
                // than naming a state the run has not entered.
                Err(crate::engine::substitute::GateRefusal::Value(refusal)) => {
                    return ActionResult::ValueRefused(refusal);
                }
                Err(crate::engine::substitute::GateRefusal::Capture(refusal)) => {
                    return ActionResult::GateRefused {
                        gate: refusal.gate,
                        field: refusal.field,
                        key: refusal.key,
                        producer: refusal.producer,
                    };
                }
            };
            execute_with_polling(
                &command,
                &wd,
                action_env,
                polling,
                &state_gates,
                &|gates: &std::collections::BTreeMap<String, crate::template::types::Gate>| {
                    evaluate_gates_with_request_store(
                        gates,
                        &execution_dir,
                        tick_gates.command_env,
                        Some(context_store),
                        Some(&name),
                        None, // children-complete not needed in polling loop
                        tick_gates.request_root.as_deref(),
                        // Nor a decider check: this loop's evaluations are
                        // unrecorded, so a check passes here without
                        // consulting, and the advance loop's recorded
                        // evaluation that follows consults it.
                        None,
                    )
                },
                &shutdown,
            )
        } else {
            crate::action::run_shell_command(&command, &wd, 30, action_env)
        };
        tick_gates.command_env.record(
            &format!("the default action of state '{}'", state_name),
            &output,
        );

        // Truncate output, then mark whichever stream the runner had to cut.
        // Both streams are already redacted; the cut never splits a marker.
        let stdout = mark_truncated(
            truncate_output(&output.stdout, MAX_ACTION_OUTPUT_BYTES),
            output.stdout_truncated,
        );
        let stderr = mark_truncated(
            truncate_output(&output.stderr, MAX_ACTION_OUTPUT_BYTES),
            output.stderr_truncated,
        );

        // A background run's time is the runner's measure of its command.
        let duration_ms = if is_background {
            output.duration_ms
        } else {
            crate::action::elapsed_ms(started)
        };

        // The advance loop appends `DefaultActionExecuted` from what this
        // returns, once it knows the findings, counts and capture result.

        // The findings and streams the `failure` object carries: the runner's
        // capture itself, without the truncation note added above.
        let check = crate::gate::check_output(&output, tick_gates.command_env.redactor());

        // Failure is classified before the confirmation branch. Confirmation
        // used to fire on success and failure alike, producing a confirm stop
        // that carried no indication anything had gone wrong; a failing action
        // now stops as a failure whether or not the flag is set, and the
        // confirm stop is reached only on success
        // (DESIGN-koto-runs-commands.md Decision 3).
        let result = if let Some(failure_kind) = output.failure_kind {
            ActionResult::Failed {
                command,
                failure_kind,
                exit_code: output.exit_code,
                stdout,
                stderr,
                truncated: output.truncated,
                check,
                duration_ms,
                spawned: true,
            }
        } else if action.requires_confirmation {
            ActionResult::RequiresConfirmation {
                command,
                exit_code: output.exit_code,
                stdout,
                stderr,
                truncated: output.truncated,
                check,
                duration_ms,
            }
        } else {
            ActionResult::Executed {
                command,
                exit_code: output.exit_code,
                stdout,
                stderr,
                truncated: output.truncated,
                check,
                duration_ms,
            }
        };
        // The slot goes back as this closure returns; the release is
        // recorded with the outcome of the command it was taken for.
        if let Some(pool) = pool_held {
            let reason = match output.failure_kind {
                None => "done",
                Some(crate::action::FailureKind::TimedOut) => "timed_out",
                Some(_) => "failed",
            };
            pool_events.push(EventPayload::PoolReleased(
                crate::engine::types::PoolReleased {
                    state: state_name.to_string(),
                    pool,
                    reason: reason.to_string(),
                    run_id: None,
                },
            ));
        }
        #[cfg(unix)]
        pool_events.append(&mut background_events);
        if !pool_events.is_empty() {
            return ActionResult::WithEvents {
                events: pool_events,
                result: Box::new(result),
            };
        }
        result
    };

    // The decider port. Built only when the user is opted in, and that is
    // decided by `opted_in()` alone: no mode or key check here. Without a
    // port the loop takes no lock, reads nothing extra, and makes no
    // network call.
    let render_for_decider =
        |raw: &str| -> String { substitute_plain(raw, &runtime_vars, &variables, &overlay) };
    let mut decider_port: Option<crate::cli::decider_port::CliDeciderPort<'_>> =
        if decider_settings.opted_in() {
            crate::decider::build_decider(&decider_settings).map(|provider| {
                crate::cli::decider_port::CliDeciderPort::new(
                    backend,
                    context_store,
                    &name,
                    provider,
                    crate::engine::decider::DeciderPolicy::from_settings(&decider_settings),
                    decider_settings.endpoint_origin(),
                    Box::new(render_for_decider),
                    full,
                )
                .with_ledger_root(ledger_root())
                .with_budget(consult_budget.clone())
                .with_trials(&trials)
                .with_checks(
                    check_evaluator.as_ref(),
                    Box::new(|gates| tick_gates.substitute(gates).ok()),
                )
            })
        } else {
            None
        };

    let result = advance_until_stop_recording(
        current_state,
        &compiled,
        &evidence,
        &current_events,
        &mut append_closure,
        &gate_closure,
        &integration_closure,
        &action_closure,
        &overlay,
        &shutdown,
        decider_port
            .as_mut()
            .map(|p| p as &mut dyn crate::engine::decider::DeciderPort),
        crate::engine::advance::AdvanceOptions { evidence_recorded },
    );
    drop(decider_port);

    // A waiter this tick moved out of its pool state (a transition, or
    // reaching a terminal state) leaves the queue before the response goes
    // out (PRD R12).
    release_left_pool_waits(backend, &name, &current_events);

    // Issue #263: a tick that leaves a batching state records the batch it
    // leaves, if that batch is complete. This is decided here, against the
    // log the loop just wrote, rather than after the stop reason is mapped:
    // several stops (an unresolvable transition, a cycle, a chain limit, a
    // capture refusal, an advance error) exit from inside that mapping, and
    // the transitions they made are already on disk. A record decided later
    // would be lost with them, and the next tick starts in a state that has
    // no batch to look at.
    //
    // The parent's log is read up to the tick's first transition out of the
    // state, so what the rest of the tick wrote (including coming back to the
    // state and stopping on a cycle) doesn't change what is recorded. The
    // children are read as they are now.
    //
    // Only the start state is checked. A batching state entered and left
    // again later in the same tick had no batch to record: its children are
    // spawned by the scheduler, which runs only where a tick stops.
    if crate::cli::batch::state_has_materialize_children(&compiled, current_state) {
        let tick_start_seq = current_events.last().map(|e| e.seq).unwrap_or(0);
        let left_at = backend.read_events(&name).ok().and_then(|(_, events)| {
            events.iter().find_map(|e| match &e.payload {
                EventPayload::Transitioned { from, to, .. }
                    if e.seq > tick_start_seq
                        && from.as_deref() == Some(current_state.as_str())
                        && to != current_state =>
                {
                    Some(e.seq)
                }
                _ => None,
            })
        });
        if let Some(left_at) = left_at {
            crate::cli::batch::finalize_batch_if_complete(
                backend,
                context_store,
                &name,
                &compiled,
                current_state,
                Some(left_at),
            );
        }
    }

    // 8. Map AdvanceResult/AdvanceError to NextResponse/NextError and exit.
    match result {
        Ok(advance_result) => {
            let final_state = &advance_result.final_state;
            let advanced = advance_result.advanced;
            let attempts = advance_result.attempts.clone();
            let advisories = advance_result.advisories.clone();

            let final_template_state = match compiled.states.get(final_state) {
                Some(s) => s,
                None => {
                    let ne = NextError {
                        code: NextErrorCode::TemplateError,
                        message: format!("state '{}' not found in template", final_state),
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": ne});
                    exit_with_error_code(json, ne.code.exit_code());
                }
            };

            let expects = crate::cli::next_types::derive_expects(final_template_state);

            // Use the raw directive here; with_substituted_directive applies both
            // runtime and template variable substitution before serialization.
            let directive = final_template_state.directive.clone();

            // Whether this phase declares instructions at all. The
            // suppression decision itself is deferred to
            // `with_details_suppressed_unless_full` below, applied
            // uniformly with the directed path (DESIGN-inline-phase-
            // details.md Decision 3).
            let details = if final_template_state.details.is_empty() {
                None
            } else {
                Some(final_template_state.details.clone())
            };

            // Issue 7: run the discovery scan once per tick. The
            // workflow being ticked IS the coordinator's own workflow,
            // so its session id doubles as the coord_id for the cursor
            // file and the candidate filter. A scan error is non-fatal
            // — the directive still ships, just without populated
            // `unassigned_children`. An invalid coord_id (workspace id
            // that doesn't pass ValidatedCoordId's regex) is also
            // non-fatal: scan returns empty.
            let unassigned_children: Vec<crate::cli::next_types::UnassignedChild> = (|| {
                let koto_root = crate::koto_home::koto_home()?;
                let coord_id = crate::engine::types::ValidatedCoordId::new(&name).ok()?;
                match crate::engine::discovery::scan(&koto_root, &coord_id, &request_store_cfg) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        eprintln!("warning: discovery scan failed: {}", e);
                        None
                    }
                }
            })(
            )
            .unwrap_or_default();

            // The author's prose for a failed `default_action`, set by the
            // gate-blocked arm below and spliced onto `directive` after
            // substitution. It rides the directive rather than `details`
            // because `details` can be withheld by
            // `with_details_suppressed_unless_full`, and a fallback the agent
            // may not receive is not a fallback (Decision 4).
            let mut action_fallback: Option<String> = None;

            let resp = match advance_result.stop_reason {
                StopReason::Terminal => NextResponse::Terminal {
                    state: final_state.clone(),
                    advanced,
                    unassigned_children: unassigned_children.clone(),
                    result: None,
                    retention: None,
                },
                StopReason::GateBlocked(gate_results) => {
                    let blocking =
                        blocking_conditions_from_gates(&gate_results, &final_template_state.gates);
                    // A failed `default_action` arrives here under the
                    // reserved `__action__` name (Decision 3), and only then
                    // does the author's fallback prose apply -- a state whose
                    // action succeeded and whose gates then failed must not
                    // be prefixed with prose about a failure that did not
                    // happen.
                    // A background run still in flight is a wait, not a
                    // failure, so it gets no fallback either.
                    if blocking.iter().any(|c| {
                        c.name == crate::template::types::ACTION_CONDITION_NAME
                            && c.category != "temporal"
                    }) {
                        action_fallback = final_template_state
                            .default_action
                            .as_ref()
                            .and_then(|a| a.fallback.clone());
                    }
                    NextResponse::GateBlocked {
                        state: final_state.clone(),
                        directive: directive.clone(),
                        details: details.clone(),
                        advanced,
                        blocking_conditions: blocking,
                        unassigned_children: unassigned_children.clone(),
                    }
                }
                StopReason::EvidenceRequired { failed_gates } => {
                    // The engine only returns EvidenceRequired when accepts is Some,
                    // so expects is always populated here.
                    let es = expects.unwrap_or_else(|| ExpectsSchema {
                        event_type: "evidence_submitted".to_string(),
                        fields: std::collections::BTreeMap::new(),
                        options: vec![],
                    });
                    let blocking = failed_gates
                        .as_ref()
                        .map(|fg| blocking_conditions_from_gates(fg, &final_template_state.gates))
                        .unwrap_or_default();
                    NextResponse::EvidenceRequired {
                        state: final_state.clone(),
                        directive: directive.clone(),
                        details: details.clone(),
                        advanced,
                        expects: es,
                        blocking_conditions: blocking,
                        unassigned_children: unassigned_children.clone(),
                    }
                }
                StopReason::UnresolvableTransition => {
                    let err = NextError {
                        code: NextErrorCode::TemplateError,
                        message: format!(
                            "state '{}' has conditional transitions but no accepts block; \
                             the agent cannot submit evidence to resolve this",
                            final_state
                        ),
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
                StopReason::Integration { name, output } => NextResponse::Integration {
                    state: final_state.clone(),
                    directive: directive.clone(),
                    details: details.clone(),
                    advanced,
                    expects,
                    integration: IntegrationOutput { name, output },
                    unassigned_children: unassigned_children.clone(),
                },
                StopReason::IntegrationUnavailable { name } => {
                    NextResponse::IntegrationUnavailable {
                        state: final_state.clone(),
                        directive: directive.clone(),
                        details: details.clone(),
                        advanced,
                        expects,
                        integration: IntegrationUnavailableMarker {
                            name,
                            available: false,
                        },
                        unassigned_children: unassigned_children.clone(),
                    }
                }
                StopReason::ActionRequiresConfirmation {
                    state: action_state,
                    command,
                    exit_code,
                    stdout,
                    stderr,
                } => NextResponse::ActionRequiresConfirmation {
                    state: action_state,
                    directive: final_template_state.directive.clone(),
                    details: details.clone(),
                    advanced,
                    action_output: crate::cli::next_types::ActionOutput {
                        // The string the action closure substituted and ran,
                        // carried out of the advancement loop rather than
                        // derived again here. A second pass would read an
                        // overlay that has since gained this state's own
                        // capture, so it could report a command that never
                        // executed (Issue #220).
                        command,
                        exit_code,
                        stdout,
                        stderr,
                    },
                    expects,
                    unassigned_children: unassigned_children.clone(),
                },
                StopReason::ValueRefused { state, refusal } => {
                    refuse_value(&name, &state, &refusal, &events, &overlay)
                }
                StopReason::GateRefusedUnsetCapture {
                    state: gate_state,
                    gate,
                    field,
                    key,
                    producer,
                } => {
                    // The same code and the same exit status as the action arm
                    // below, because it is the same defect one field over: a
                    // reference the compiler accepted, naming a value this run
                    // has not produced. What differs is that this one names the
                    // gate as well as the field, and says the gate did not run
                    // -- the operator's next question after "which name" is
                    // "did anything happen anyway", and for a gate the answer
                    // has to cover a command that was never handed to `sh -c`.
                    //
                    // The same-state wording exists for the reason the action
                    // arm's does. A polling action substitutes this state's
                    // gates before its command finishes, so a gate reading the
                    // capture that action delivers can never resolve there. The
                    // general sentence would tell the operator the run has not
                    // entered a state it is standing in, and would point at a
                    // routing fix for a problem that is not a routing one.
                    let message = if gate_state == producer {
                        format!(
                            "state '{}' has a gate '{}' whose {} reads {{{{{}}}}}, the name that same \
                             state's default_action delivers with capture_stdout_as; the value does \
                             not exist until the command has produced it, so the gate did not run",
                            gate_state, gate, field, key
                        )
                    } else {
                        format!(
                            "state '{}' has a gate '{}' whose {} reads {{{{{}}}}}, which state '{}' \
                             delivers with capture_stdout_as; this run has not entered that state, \
                             so the value is unset and the gate did not run",
                            gate_state, gate, field, key, producer
                        )
                    };
                    let err = NextError {
                        code: NextErrorCode::CaptureUnset,
                        message,
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
                StopReason::ActionRefusedUnsetCapture {
                    state: action_state,
                    field,
                    key,
                    producer,
                } => {
                    // Same code, same exit status, and as near the same wording
                    // as the two positions allow, as the stop a directive gets
                    // for reading the same undelivered name. What differs is
                    // that this one names the field and says the command did
                    // not run, because the operator's next question after "which
                    // name" is "did anything happen anyway".
                    //
                    // A state whose action reads the name that same action
                    // delivers gets its own wording. The general sentence would
                    // tell the operator the run has not entered a state it is
                    // standing in, and the fix is a different one: not routing,
                    // but that the value cannot exist before the command that
                    // produces it has run.
                    let message = if action_state == producer {
                        format!(
                            "state '{}' has a default_action whose {} reads {{{{{}}}}}, the name \
                             that same action delivers with capture_stdout_as; the value does \
                             not exist until the command has produced it, so the command did \
                             not run",
                            action_state,
                            field.as_str(),
                            key
                        )
                    } else {
                        format!(
                            "state '{}' has a default_action whose {} reads {{{{{}}}}}, which \
                             state '{}' delivers with capture_stdout_as; this run has not \
                             entered that state, so the value is unset and the command did \
                             not run",
                            action_state,
                            field.as_str(),
                            key,
                            producer
                        )
                    };
                    let err = NextError {
                        code: NextErrorCode::CaptureUnset,
                        message,
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
                StopReason::CycleDetected { state: cycle_state } => {
                    // Cycle is a template bug; report as an error.
                    let err = NextError {
                        code: NextErrorCode::TemplateError,
                        message: format!(
                            "cycle detected: advancement loop would revisit state '{}'",
                            cycle_state
                        ),
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
                StopReason::ChainLimitReached => {
                    let err = NextError {
                        code: NextErrorCode::TemplateError,
                        message: "advancement chain limit reached (100 transitions)".to_string(),
                        details: vec![],
                    };
                    let json = serde_json::json!({"error": err});
                    exit_with_error_code(json, err.code.exit_code());
                }
                StopReason::SignalReceived => {
                    // Return the current state with advanced flag.
                    // The agent can resume from here.
                    if final_template_state.terminal {
                        NextResponse::Terminal {
                            state: final_state.clone(),
                            advanced,
                            unassigned_children: unassigned_children.clone(),
                            result: None,
                            retention: None,
                        }
                    } else if let Some(ref es) = expects {
                        NextResponse::EvidenceRequired {
                            state: final_state.clone(),
                            directive: directive.clone(),
                            details: details.clone(),
                            advanced,
                            expects: es.clone(),
                            blocking_conditions: vec![],
                            unassigned_children: unassigned_children.clone(),
                        }
                    } else {
                        NextResponse::EvidenceRequired {
                            state: final_state.clone(),
                            directive: directive.clone(),
                            details: details.clone(),
                            advanced,
                            expects: ExpectsSchema {
                                event_type: "evidence_submitted".to_string(),
                                fields: std::collections::BTreeMap::new(),
                                options: vec![],
                            },
                            blocking_conditions: vec![],
                            unassigned_children: unassigned_children.clone(),
                        }
                    }
                }
            };

            // The final directive of the tick. It reads the overlay, so a state
            // the loop auto-advanced into renders what an earlier state in this
            // same tick produced rather than the value the log carried in.
            //
            // A capture name the run never delivered must not survive this
            // pass: a declared variable renders its own empty binding, but a
            // capture has none, so the token itself would land in an agent's
            // instructions -- the outcome R4 exists to prevent. The check runs
            // on each string the response actually substitutes, so a state
            // whose prose is never rendered (a terminal stop) is not refused
            // for a name it would never have shown. The map is the one the
            // action closure reads, built once above.
            let unset_capture: std::cell::RefCell<Option<(String, String)>> =
                std::cell::RefCell::new(None);
            let resp = resp.with_substituted_directive(|d| {
                if unset_capture.borrow().is_none() {
                    if let Some(hit) = crate::engine::substitute::first_unset_capture(
                        d,
                        &capture_names,
                        &variables,
                        &overlay,
                    ) {
                        *unset_capture.borrow_mut() = Some(hit);
                    }
                }
                substitute_plain(d, &runtime_vars, &variables, &overlay)
            });
            if let Some((key, producer)) = unset_capture.into_inner() {
                let ne = NextError {
                    code: NextErrorCode::CaptureUnset,
                    message: format!(
                        "state '{}' reads {{{{{}}}}}, which state '{}' delivers with \
                         capture_stdout_as; this run has not entered that state, so the \
                         value is unset",
                        final_state, key, producer
                    ),
                    details: vec![],
                };
                let json = serde_json::json!({"error": ne});
                exit_with_error_code(json, ne.code.exit_code());
            }

            // Whether the phase's delivery window already carries a
            // delivery. Guarded by the same `details.is_empty()` check
            // as above -- an instruction-free phase pays neither this
            // read nor the write below, which is what preserves
            // R6/R18's byte-identity guarantee. The events are re-read
            // here (rather than reusing an earlier read) because the
            // advancement loop above may have appended transitions and
            // gate evaluations since the last read.
            //
            // The window is not the epoch. A tick whose only movement
            // was a transition from this phase to itself stays inside
            // the window the arrival opened, so a looping agent is not
            // re-sent instructions it already holds; a tick that left
            // and came back from anywhere else opened a new one and
            // delivers.
            let already_delivered = if final_template_state.details.is_empty() {
                false
            } else {
                let post_events = backend
                    .read_events(&name)
                    .map(|(_, evts)| evts)
                    .unwrap_or_default();
                instructions_delivered_this_window(&post_events, final_state)
            };
            let resp = resp.with_details_suppressed_unless_full(already_delivered, full);

            // The action fallback, spliced first so it ends up closest to the
            // directive it explains: koto's own notices below prepend after
            // it and are read first. Spliced after substitution, like those
            // notices, so author prose is never exposed to `{{...}}`
            // expansion.
            let resp = match &action_fallback {
                Some(prose) => resp.with_directive_prefix(&format!("{}\n\n", prose)),
                None => resp,
            };

            // The recovery pointer, spliced before the abandonment notice
            // below so the notice ends up closest to the front of
            // `directive` when both apply (DESIGN-inline-phase-details.md
            // "Splice ordering when both notices apply"). Gated on
            // whether the phase declares instructions -- not on whether
            // this response carries them -- so it reaches suppressed
            // responses too, which is exactly where a context-lost agent
            // needs it.
            let resp = if final_template_state.details.is_empty() {
                resp
            } else {
                resp.with_directive_prefix(RECOVERY_POINTER)
            };

            // The abandonment notice, spliced after classification and
            // after variable substitution so caller-influenced text is
            // never exposed to `{{...}}` expansion. The `action` table
            // and the gate-derived blocking conditions are untouched:
            // this only prepends to `directive`, the one field the
            // agent-facing skill declares authoritative
            // (DESIGN-request-lifecycle.md Decision 4).
            let resp = match &abandoned_leg {
                Some(a) => resp.with_directive_prefix(&a.directive_prefix()),
                None => resp,
            };

            // The recorded environment's note (see the directed-transition
            // path): on the response only, never in evidence or an action's
            // captured output.
            let resp = match header.command_environment.as_ref().and_then(|record| {
                command_environment_note(&name, record, &stale_values, &command_env.failures())
            }) {
                Some(note) => resp.with_directive_prefix(&note),
                None => resp,
            };

            // The adoption notices, spliced last so they are the first
            // thing the agent reads (see the directed-transition path for
            // the same splice and its order).
            let resp = match &environment_adopted {
                Some((record, dropped)) => {
                    resp.with_directive_prefix(&environment_adopted_notice(&name, record, dropped))
                }
                None => resp,
            };
            let resp = match &anchor_adopted {
                Some(anchor) => {
                    resp.with_directive_prefix(&execution_anchor_adopted_notice(&name, anchor))
                }
                None => resp,
            };

            // Run the batch scheduler when the final state carries a
            // `materialize_children` hook. Fresh events reflect any
            // transitions appended during the advance loop. The
            // scheduler is pure disk-state — re-running on a
            // fully-spawned batch is a no-op.
            let scheduler_outcome =
                if crate::cli::batch::state_has_materialize_children(&compiled, final_state) {
                    let (_, post_events) = backend
                        .read_events(&name)
                        .unwrap_or((header.clone(), Vec::new()));
                    match crate::cli::batch::run_batch_scheduler_with(
                        backend,
                        &compiled,
                        final_state,
                        &name,
                        &post_events,
                        collection_reads.borrow_mut().take(),
                    ) {
                        Ok(outcome) => Some(outcome),
                        Err(err) => {
                            // Issue #12 scope: batch errors here are a
                            // tick-wide failure (e.g., backend list
                            // unreachable). Surface via the existing
                            // BatchError envelope so the scheduler does
                            // not corrupt the advance response.
                            let code = err.exit_code();
                            exit_with_error_code(err.to_envelope(), code);
                        }
                    }
                } else {
                    None
                };

            // Issue #16: append a `SchedulerRan` event to the parent
            // log on every non-trivial tick so `koto query --events`
            // shows per-tick audit alongside `EvidenceSubmitted` /
            // `Transitioned`. No-op ticks (nothing spawned, nothing
            // errored, classification unchanged) deliberately skip
            // the append to prevent log bloat.
            //
            // The predicate must look ONLY at tick-scoped signals:
            // `spawned_this_tick` (includes skip-marker spawns — see
            // `spawn_skip_marker_task`), `errored` (tick-local spawn
            // errors), and `reclassified_this_tick`. The persistent
            // "skipped" count in `materialized_children` is NOT a
            // tick-scoped signal — skip markers persist across ticks,
            // so using their count would bloat the log with a
            // `SchedulerRan` event on every subsequent no-op tick
            // after any skip materialized.
            if let Some(crate::cli::batch::SchedulerOutcome::Scheduled {
                spawned_this_tick,
                errored,
                materialized_children,
                reclassified_this_tick,
                ..
            }) = &scheduler_outcome
            {
                let is_non_trivial =
                    !spawned_this_tick.is_empty() || !errored.is_empty() || *reclassified_this_tick;
                if is_non_trivial {
                    let skipped_count = materialized_children
                        .iter()
                        .filter(|mc| matches!(mc.outcome, crate::cli::batch::TaskOutcome::Skipped))
                        .count();
                    let ts = crate::engine::types::now_iso8601();
                    let payload = crate::engine::types::EventPayload::SchedulerRan {
                        state: final_state.to_string(),
                        tick_summary: crate::engine::types::SchedulerTickSummary {
                            spawned_count: spawned_this_tick.len(),
                            errored_count: errored.len(),
                            skipped_count,
                            reclassified: *reclassified_this_tick,
                        },
                        timestamp: ts.clone(),
                    };
                    if let Err(e) = trials.append(backend, &name, &payload, &ts) {
                        eprintln!("warning: failed to append SchedulerRan event: {}", e);
                    }
                }
            }

            // Issue #17: record a completed batch -- one `BatchFinalized`
            // event and the `batch_final_view` context key -- the first
            // time the batch's `children-complete` gate reports
            // `all_complete: true`. A retry (retry_failed evidence or a
            // Rewound), or a batch whose outcome has changed since, is
            // recorded again when it completes. The view freezes the
            // gate output so `koto status` and terminal `done` responses
            // can replay the final batch shape.
            //
            // This call covers a tick that stops in its batching state.
            // A tick that left one was recorded right after the advance
            // loop (Issue #263). Everything below that reads the log (the
            // terminal result, `batch.phase`, the terminal
            // `batch_final_view`) runs after both, so it sees the event.
            if scheduler_outcome.is_some()
                && crate::cli::batch::state_has_materialize_children(&compiled, final_state)
            {
                crate::cli::batch::finalize_batch_if_complete(
                    backend,
                    context_store,
                    &name,
                    &compiled,
                    final_state,
                    None,
                );
            }

            // The terminal result rides the response, so it is found or
            // resolved before printing and the same record is handed to
            // the completion block after it.
            let terminal = if matches!(resp, NextResponse::Terminal { .. }) {
                Some(terminal_record(
                    backend,
                    context_store,
                    &name,
                    &compiled,
                    final_state,
                ))
            } else {
                None
            };
            let decided = terminal
                .as_ref()
                .map(|_| terminal_retention(backend, &name, &compiled, final_state, no_cleanup));
            let retention = decided.as_ref().and_then(|(reason, _)| *reason);
            let resp = match (&terminal, &decided) {
                (Some(record), Some((_, guard))) => resp
                    .with_terminal_result(record.result.clone())
                    .with_retention(terminal_retention_report(
                        backend, &name, &compiled, retention, guard,
                    )),
                _ => resp,
            };

            // Emit the response JSON. When the scheduler ran, splice
            // a `scheduler` sibling key onto the envelope so callers
            // observe it alongside the advance-loop response. Issue
            // #12 does this only for `SchedulerOutcome::Scheduled`
            // and `Error`; `NoBatch` is swallowed as the no-op it
            // signals.
            let json_value = serde_json::to_value(&resp)?;
            let mut envelope = match json_value {
                serde_json::Value::Object(m) => m,
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("response".to_string(), other);
                    map
                }
            };
            if let Some(outcome) = &scheduler_outcome {
                if !matches!(outcome, crate::cli::batch::SchedulerOutcome::NoBatch) {
                    envelope.insert("scheduler".to_string(), serde_json::to_value(outcome)?);
                }
            }
            if let Some(notice) = &command_env_notice {
                envelope.insert(
                    "command_env_notice".to_string(),
                    serde_json::Value::String(notice.clone()),
                );
            }
            crate::session::lost_piece::attach(&mut envelope, &lost);

            // Issue #17: attach `batch.phase` and (on terminal
            // responses) `batch_final_view` from the most recent
            // `BatchFinalized` event in the log. The phase is sticky
            // to `"final"` once a `BatchFinalized` has appended —
            // retries do not revert the phase; the prior view simply
            // carries a derived `superseded_by` marker for replay
            // tools. Terminal `done` responses embed the full view so
            // agents writing a summary directive do not need a second
            // `koto status` call.
            let bf_post_events = backend
                .read_events(&name)
                .map(|(_, evts)| evts)
                .unwrap_or_default();
            let latest_bf =
                crate::cli::batch::find_most_recent_batch_finalized(&bf_post_events).cloned();
            if latest_bf.is_some() {
                let phase = crate::cli::batch::derive_batch_phase(&bf_post_events);
                let mut batch_obj = serde_json::Map::new();
                batch_obj.insert("phase".to_string(), serde_json::json!(phase));
                envelope.insert("batch".to_string(), serde_json::Value::Object(batch_obj));
            }
            if matches!(resp, NextResponse::Terminal { .. }) {
                if let Some(ref ev) = latest_bf {
                    if let crate::engine::types::EventPayload::BatchFinalized { view, .. } =
                        &ev.payload
                    {
                        envelope.insert(
                            "batch_final_view".to_string(),
                            crate::cli::batch::normalize_frozen_view(view),
                        );
                    }
                }
            }

            // Issue #14: attach `reserved_actions` when the scheduler's
            // gate vocabulary signals retryable children. The list is
            // the set of short task names whose current outcome is
            // failure, skipped, or spawn_failed, less those a cancelled
            // child keeps from a retry.
            let retryable_children: Vec<String> = match &scheduler_outcome {
                Some(crate::cli::batch::SchedulerOutcome::Scheduled {
                    materialized_children,
                    ..
                }) => crate::cli::batch::retryable_children(materialized_children),
                // koto#277: the scheduler didn't run here, because the tick
                // stopped outside a batching state -- typically one that
                // left the batching state as the batch completed. A state
                // that routes a retry still offers one, from the batch
                // recorded before the parent got here. This arm also sees a
                // scheduler outcome other than `Scheduled` in a batching
                // state; the helper returns nothing for a state that declares
                // `materialize_children`, so that case still offers nothing.
                _ => crate::cli::batch::retryable_children_after_batch(
                    &bf_post_events,
                    &compiled,
                    final_state,
                    &name,
                    &|child| backend.exists(child),
                ),
            };
            if !retryable_children.is_empty() {
                let actions =
                    crate::cli::retry::synthesize_reserved_actions(&name, &retryable_children);
                envelope.insert(
                    "reserved_actions".to_string(),
                    serde_json::to_value(&actions)?,
                );
            }

            // Issue #14: splice retry outcome siblings onto the response
            // envelope when a retry_failed submission was intercepted
            // earlier this tick. Agents observe `retry_dispatched`
            // alongside the advance-loop's normal fields.
            let retry_outcome = RETRY_OUTCOME.with(|cell| cell.borrow_mut().take());
            if let Some(outcome) = retry_outcome {
                envelope.insert(
                    "retry_dispatched".to_string(),
                    serde_json::to_value(&outcome.dispatched)?,
                );
                if !outcome.errored.is_empty() {
                    envelope.insert(
                        "retry_errored".to_string(),
                        serde_json::to_value(&outcome.errored)?,
                    );
                }
            }

            // The bound delegate's own leg, and — when the requester
            // stopped waiting — the mechanical sibling that covers the
            // two response variants carrying no directive to splice
            // into (DESIGN-request-lifecycle.md Decisions 3 and 4).
            if let Some(pointer) = &leg_pointer {
                envelope.insert("leg".to_string(), leg_object(pointer));
            }
            if let Some(abandoned) = &abandoned_leg {
                envelope.insert("leg_abandoned".to_string(), abandoned.sibling());
            }
            // The blocked state's attempt counts, beside `leg` and only on a
            // response with blocking conditions
            // (DESIGN-koto-failure-reporting.md, Decision 3).
            next_types::attach_attempts(&mut envelope, attempts.as_ref())?;
            // A failed decider check's rules, levelled by the counts just
            // attached (DESIGN-doc-rule-checks-m4.md, Decision 4).
            let rule_deliveries = match compiled.states.get(final_state.as_str()) {
                Some(st) => next_types::attach_rules(
                    &mut envelope,
                    final_state,
                    &st.gates,
                    attempts.as_ref(),
                ),
                None => Vec::new(),
            };
            // A passing check's warnings, after `attempts` and only when
            // there are any.
            next_types::attach_advisories(&mut envelope, &advisories)?;
            // The answered questions of this session's run that it hasn't
            // cited yet. Read only: no write, no lock, no network call.
            next_types::attach_questions(
                &mut envelope,
                crate::decisions::questions::report(backend, &name),
            );

            // The session's wait where the tick stopped: a marked state's
            // wait recorded, or any wait ended at a terminal state. After
            // the batch scheduler, so `children: true` sees what it spawned.
            settle_wait(
                backend,
                context_store,
                &name,
                &compiled,
                final_state,
                pre_advance_seq,
                &variables,
                &overlay,
            );
            let printed = serde_json::to_string(&serde_json::Value::Object(envelope))?;
            // Each rule handed back is recorded before the print, as the
            // delivery below is. The record holds no text. A command
            // check's own reports, kept on this tick's `gate_evaluated`
            // events, follow the decider check's. This tick wrote those
            // events locally, so the local read sees them without a pull.
            let check_deliveries = backend
                .read_events_local(&name)
                .map(|(_, events)| check_output_deliveries(&events, pre_advance_seq))
                .unwrap_or_default();
            // The rules the directive carries come last: this print
            // delivers them, after every check that ran this tick.
            let carried = directive_deliveries(&compiled, &resp, &variables, &overlay);
            append_rule_deliveries(
                |payload, ts| trials.append(backend, &name, payload, ts),
                rule_deliveries
                    .into_iter()
                    .chain(check_deliveries)
                    .chain(carried),
            );
            // The delivery records are appended before the response
            // prints, so they are in the log the output check pushes: the
            // answer is printed only once the bucket confirmed what the
            // tick wrote (DESIGN-koto-cloud-write-integrity, Decision 3).
            // The cost is the crash direction: a crash between the append
            // and the print now suppresses a delivery the agent never saw,
            // where printing first re-delivered it on the next tick. A
            // directive is never lost by it, since a repeat `koto next`
            // prints the state's directive again. Non-fatal on error,
            // matching the SchedulerRan/BatchFinalized append idiom above.
            // Every response that prints a directive is recorded, with
            // whether it carried the details (see the directed path).
            if resp.directive_parts().is_some() {
                let ts = now_iso8601();
                let payload = EventPayload::InstructionsDelivered {
                    state: final_state.clone(),
                    details_included: Some(resp.carries_details()),
                };
                if let Err(e) = trials.append(backend, &name, &payload, &ts) {
                    eprintln!(
                        "warning: failed to append InstructionsDelivered event: {}",
                        e
                    );
                }
            }
            crate::session::lost_piece::record_seen(backend, &name, &lost);
            journal_response(journal_root, backend, &name, &resp);
            // The answer goes out through the output check, once the
            // tick's writes are pushed.
            let mut print = |kept: Option<next_types::RetentionReason>| match kept {
                Some(reason) => write_contract::emit(&retained_instead(&printed, reason)),
                None => write_contract::emit(&printed),
            };
            // Deliver the result, then clean up unless the session is kept.
            if let (
                NextResponse::Terminal {
                    state: final_state, ..
                },
                Some(record),
            ) = (&resp, &terminal)
            {
                finish_terminal_tick(
                    backend,
                    context_store,
                    journal_root,
                    &name,
                    &header,
                    &compiled,
                    final_state,
                    retention,
                    record,
                    _batch_lock.as_ref(),
                    &mut print,
                );
            } else {
                print(None);
            }
            crate::exit::exit(0);
        }
        Err(advance_err) => {
            let code = match &advance_err {
                AdvanceError::AmbiguousTransition { .. } => NextErrorCode::TemplateError,
                AdvanceError::DeadEndState { .. } => NextErrorCode::TemplateError,
                AdvanceError::UnknownState { .. } => NextErrorCode::TemplateError,
                AdvanceError::PersistenceError(_) => NextErrorCode::PersistenceError,
            };
            let err = NextError {
                code,
                message: advance_err.to_string(),
                details: vec![],
            };
            let json = serde_json::json!({"error": err});
            exit_with_error_code(json, err.code.exit_code());
        }
    }
}

/// Settle the session's wait where a `koto next` stopped, in `state`
/// ([`crate::engine::wait_on_entry::settle`]), resolving `{{VAR}}` as the
/// directive does. A failure is a warning: the tick has already happened.
#[allow(clippy::too_many_arguments)]
fn settle_wait(
    backend: &Backend,
    context_store: &dyn ContextStore,
    name: &str,
    compiled: &CompiledTemplate,
    state: &str,
    since_seq: u64,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
) {
    let substitute = |s: &str| variables.substitute_with(s, overlay);
    if let Err(e) = crate::engine::wait_on_entry::settle(
        backend,
        context_store,
        name,
        compiled,
        state,
        since_seq,
        &substitute,
    ) {
        eprintln!("warning: the session's wait was not settled: {e}");
    }
}

/// Journal a `koto next` response that has just been printed: one
/// `response` record when it carries a directive, nothing for a terminal or
/// an error. Called after the `instructions_delivered` append, so the
/// record's `koto.seq` covers it. See `crate::telemetry::response`.
#[cfg(unix)]
fn journal_response(
    journal_root: Option<&Path>,
    backend: &dyn SessionBackend,
    name: &str,
    resp: &next_types::NextResponse,
) {
    if let Some((state, directive, details)) = resp.directive_parts() {
        crate::telemetry::response(
            journal_root,
            backend,
            name,
            state,
            crate::telemetry::ResponseSource::Next,
            directive,
            details,
        );
    }
}

/// Append one `rule_delivered` event per delivery, in order, with `append`,
/// which takes the event and its time. Called just before the response
/// prints. A failed append is only a warning and doesn't stop the command.
#[cfg(unix)]
fn append_rule_deliveries(
    append: impl Fn(&EventPayload, &str) -> anyhow::Result<()>,
    deliveries: impl IntoIterator<Item = crate::decider::check::RuleDelivered>,
) {
    for delivery in deliveries {
        let payload = EventPayload::RuleDelivered(delivery);
        if let Err(e) = append(&payload, &now_iso8601()) {
            eprintln!("warning: failed to append RuleDelivered event: {}", e);
        }
    }
}

/// The `rule_delivered` events for the `directive_rules` of the state whose
/// directive `resp` printed: one per entry whose `when_set` value is
/// non-empty, in declared order. Nothing for a response that printed no
/// directive. The value is read through the same lookup the directive's
/// substitution used, so for a directive that interpolates `when_set` the
/// rule records exactly when its text was carried.
#[cfg(unix)]
fn directive_deliveries(
    compiled: &CompiledTemplate,
    resp: &next_types::NextResponse,
    variables: &crate::engine::substitute::Variables,
    overlay: &crate::engine::substitute::VariableOverlay,
) -> Vec<crate::decider::check::RuleDelivered> {
    let Some((state, _, _)) = resp.directive_parts() else {
        return Vec::new();
    };
    let Some(template_state) = compiled.states.get(state) else {
        return Vec::new();
    };
    template_state
        .directive_rules
        .iter()
        .filter(|rule| {
            variables
                .value_with(&rule.when_set, overlay)
                .is_some_and(|v| !v.is_empty())
        })
        .map(|rule| crate::decider::check::RuleDelivered::from_directive(state, rule))
        .collect()
}

/// The `rule_delivered` events for the rules command gates said they
/// printed or refused this tick: one per entry of `rules_delivered` on each
/// `gate_evaluated` past `after_seq`, in log order. A check that printed no
/// `::koto-rule-delivered::` line contributes nothing.
#[cfg(unix)]
fn check_output_deliveries(
    events: &[Event],
    after_seq: u64,
) -> Vec<crate::decider::check::RuleDelivered> {
    events
        .iter()
        .filter(|e| e.seq > after_seq)
        .filter_map(|e| match &e.payload {
            EventPayload::GateEvaluated {
                state, gate, check, ..
            } => Some(check.rules_delivered.iter().map(move |printed| {
                crate::decider::check::RuleDelivered::from_check_output(state, gate, printed)
            })),
            _ => None,
        })
        .flatten()
        .collect()
}

/// Non-unix stub for handle_next.
#[cfg(not(unix))]
fn handle_next(
    _backend: &Backend,
    _context_store: &dyn ContextStore,
    _journal_root: Option<&Path>,
    name: String,
    _with_data: Option<String>,
    _to: Option<String>,
    _no_cleanup: bool,
    _full: bool,
    _rationale: Option<String>,
    _redelegation_cap: Option<u32>,
    _dispatch_epoch: Option<u32>,
    _decider_args: decisions::DeciderArgs,
    _tick_override: crate::engine::command_env::TickOverride,
) -> Result<()> {
    exit_with_error_code(
        serde_json::json!({
            "error": "koto next is only supported on unix platforms",
            "command": "next"
        }),
        3,
    );
}

/// The bytes of `name`'s compiled template: the file the log records, or,
/// when this host doesn't have it, the session's own copy in the bucket. The
/// recorded path is one on the machine that created the session, so on any
/// other machine it is usually missing (koto#1170), or in a home this user
/// can't enter, which `exists` also answers `false` for. A file that is there
/// and can't be read is still reported, not worked around.
///
/// For a command that reads the template and runs nothing from it. `koto
/// next` keeps its own read: it runs the template's commands, and takes them
/// from the bucket only after `koto session import --trust-template`.
fn read_recorded_template(
    backend: &dyn SessionBackend,
    name: &str,
    events: &[Event],
    machine_state: &crate::engine::types::MachineState,
) -> std::result::Result<Vec<u8>, String> {
    std::fs::read(&machine_state.template_path).or_else(|e| {
        let e = why_no_template(name, events, &machine_state.template_path, e);
        if std::path::Path::new(&machine_state.template_path).exists() {
            return Err(e);
        }
        match backend.stored_template(name, &machine_state.template_hash) {
            Ok(Some(bytes)) => Ok(bytes),
            Ok(None) => Err(e),
            Err(stored) => Err(format!(
                "{e}; the session's copy in the bucket can't be used: {stored:#}"
            )),
        }
    })
}

/// Handle the `koto decisions record` command.
///
/// Appends a `DecisionRecorded` event to the state file without running
/// the advancement loop. Validates the payload against a fixed schema:
/// - "choice" (string, required)
/// - "rationale" (string, required)
/// - "alternatives_considered" (array of strings, optional)
fn handle_decisions_record(backend: &Backend, name: String, with_data: String) -> Result<()> {
    // 0. Resolve --with-data source (inline JSON or @file.json). Keeps this
    //    handler aligned with `koto next`; see `resolve_with_data_source`.
    let with_data = match resolve_with_data_source(&with_data) {
        Ok(s) => s,
        Err(err) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": err.message,
                    "command": "decisions record"
                }),
                err.code.exit_code(),
            );
        }
    };

    // 1. Payload size limit
    if with_data.len() > MAX_WITH_DATA_BYTES {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("--with-data payload exceeds maximum size of {} bytes", MAX_WITH_DATA_BYTES),
                "command": "decisions record"
            }),
            2,
        );
    }

    // 2. Load state file
    if !backend.exists(&name) {
        exit_with_error(serde_json::json!({
            "error": format!("workflow '{}' not found", name),
            "command": "decisions record"
        }));
    }

    let (header, events) = match backend.read_events(&name) {
        Ok(result) => result,
        Err(err) => {
            let code = exit_code_for_engine_error(&err);
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "decisions record"
                }),
                code,
            );
        }
    };

    // Derive current state
    let machine_state = match derive_machine_state(&header, &events, &backend.session_dir(&name)) {
        Some(ms) => ms,
        None => {
            exit_with_error(serde_json::json!({
                "error": "corrupt state file: cannot derive current state",
                "command": "decisions record"
            }));
        }
    };

    // Verify template hash
    let template_bytes = match read_recorded_template(backend, &name, &events, &machine_state) {
        Ok(b) => b,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("failed to read template {}: {}", machine_state.template_path, e),
                    "command": "decisions record"
                }),
                3,
            );
        }
    };
    let actual_hash = sha256_hex(&template_bytes);
    if actual_hash != machine_state.template_hash {
        exit_with_error_code(
            serde_json::json!({
                "error": format!(
                    "template hash mismatch: header says {} but cached template hashes to {}",
                    machine_state.template_hash, actual_hash
                ),
                "command": "decisions record"
            }),
            3,
        );
    }

    // 3. Parse the JSON payload
    let data: serde_json::Value = match serde_json::from_str(&with_data) {
        Ok(v) => v,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("invalid JSON in --with-data: {}", e),
                    "command": "decisions record"
                }),
                2,
            );
        }
    };

    // 4. Validate the fixed decision schema
    let obj = match data.as_object() {
        Some(o) => o,
        None => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "decision payload must be a JSON object",
                    "command": "decisions record"
                }),
                2,
            );
        }
    };

    // Validate "choice" (string, required)
    match obj.get("choice") {
        Some(v) if v.is_string() => {}
        Some(_) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "field \"choice\" must be a string",
                    "command": "decisions record"
                }),
                2,
            );
        }
        None => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "missing required field \"choice\"",
                    "command": "decisions record"
                }),
                2,
            );
        }
    }

    // Validate "rationale" (string, required)
    match obj.get("rationale") {
        Some(v) if v.is_string() => {}
        Some(_) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "field \"rationale\" must be a string",
                    "command": "decisions record"
                }),
                2,
            );
        }
        None => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "missing required field \"rationale\"",
                    "command": "decisions record"
                }),
                2,
            );
        }
    }

    // Validate "alternatives_considered" (array of strings, optional)
    if let Some(alt) = obj.get("alternatives_considered") {
        match alt.as_array() {
            Some(arr) => {
                for (i, item) in arr.iter().enumerate() {
                    if !item.is_string() {
                        exit_with_error_code(
                            serde_json::json!({
                                "error": format!("alternatives_considered[{}] must be a string", i),
                                "command": "decisions record"
                            }),
                            2,
                        );
                    }
                }
            }
            None => {
                exit_with_error_code(
                    serde_json::json!({
                        "error": "field \"alternatives_considered\" must be an array of strings",
                        "command": "decisions record"
                    }),
                    2,
                );
            }
        }
    }

    // 5. Append DecisionRecorded event
    let current_state = machine_state.current_state.clone();
    let choice = data["choice"].as_str().unwrap_or_default().to_string();
    let choice_rationale = data["rationale"].as_str().map(str::to_string);
    let payload = EventPayload::DecisionRecorded {
        state: current_state.clone(),
        decision: data,
    };
    if let Err(e) = backend.append_event(&name, &payload, &now_iso8601()) {
        exit_with_error(serde_json::json!({
            "error": e.to_string(),
            "command": "decisions record"
        }));
    }

    // 6. Count decisions in current epoch
    let (_, updated_events) = match backend.read_events(&name) {
        Ok(result) => result,
        Err(err) => {
            let code = exit_code_for_engine_error(&err);
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "decisions record"
                }),
                code,
            );
        }
    };
    let decision_count = derive_decisions(&updated_events).len();
    decisions::record_choice_judgment(
        backend,
        &name,
        &header.session_id,
        &updated_events,
        choice,
        choice_rationale,
    );

    // 7. Print confirmation
    write_contract::emit_value(&serde_json::json!({
        "state": current_state,
        "decisions_recorded": decision_count
    }));
    Ok(())
}

/// Handle the `koto decisions list` command.
///
/// Returns accumulated decisions for the current state's epoch as a
/// standalone JSON response.
fn handle_decisions_list(backend: &Backend, name: String) -> Result<()> {
    if !backend.exists(&name) {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("no state file found for workflow '{}'", name),
                "command": "decisions list"
            }),
            2,
        );
    }

    let (_, events) = match backend.read_events(&name) {
        Ok(result) => result,
        // A session imported elsewhere is answered from the copy it left
        // in the bucket.
        Err(err) if err.is::<crate::session::SessionMigrated>() => {
            let read = Command::Decisions {
                subcommand: DecisionsSubcommand::List {
                    name,
                    filters: Default::default(),
                    // Armed already, when this command started.
                    deadline: Default::default(),
                },
            };
            return workspace_read::serve_migrated_source(backend, read, err);
        }
        Err(err) => {
            let code = exit_code_for_engine_error(&err);
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "decisions list"
                }),
                code,
            );
        }
    };

    let current_state = derive_state_from_log(&events).unwrap_or_default();
    let decision_events = derive_decisions(&events);

    let items: Vec<serde_json::Value> = decision_events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::DecisionRecorded { decision, .. } => Some(decision.clone()),
            _ => None,
        })
        .collect();

    crate::read_deadline::settle();
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "state": current_state,
            "decisions": {
                "count": items.len(),
                "items": items
            }
        }))?
    );
    Ok(())
}

/// Handle the `koto status` command.
///
/// Returns a JSON object with the workflow's current state, template info,
/// and terminal status. Read-only: does not evaluate gates, run actions,
/// or modify the state file.
///
/// Also returns the current phase's instructions as `directive`, `details`,
/// and `expects` -- conditionally-present keys, absent together when the
/// phase is terminal and absent individually when the phase declares
/// neither instructions nor an accepts schema. `directive`/`details` are
/// substituted through the same pipeline `koto next` uses, so recovered
/// text matches byte-for-byte. A conditionally-present
/// `template_hash_mismatch` key reports (rather than fails on) a divergence
/// between the compiled template read and the hash recorded in the session
/// header (Issue 3 of PLAN-inline-phase-details.md).
///
/// Takes `&Backend` (the concrete enum) rather than `&dyn SessionBackend`
/// so it can call the inherent `Backend::is_cloud()` accessor to gate
/// `stale_template_source_dir` wording -- mirrors `handle_resolve`'s
/// existing `&Backend` parameter for the same reason.
fn handle_status(backend: &Backend, name: &str) -> Result<()> {
    if !backend.exists(name) {
        // A session koto removed itself left a finished record: answer from
        // it, with the fields a kept terminal session's answer uses meaning
        // the same, and `removed: true`.
        let session_dir = backend.session_dir(name);
        let record = crate::session::finished::base_of(&session_dir)
            .map(|base| crate::session::finished::read(base, name));
        match record {
            Some(Ok(Some(record))) => {
                let mut response = serde_json::json!({
                    "name": name,
                    "current_state": record.state,
                    "state_title": record.state_title,
                    "is_terminal": true,
                    "result": record.result,
                    "removed": true,
                    "finished_at": record.finished_at,
                    "session_id": record.session_id,
                    "execution_dir": record.execution_dir,
                });
                // A kept cancelled session's answer reads its state from the
                // log; a record has no log, so it says it was cancelled.
                // `result.status` is the result's own outcome.
                if record.status == crate::session::finished::STATUS_CANCELLED {
                    response["status"] = serde_json::json!(record.status);
                }
                if record.truncated {
                    response["result_truncated"] = serde_json::json!(true);
                }
                // A replaced session names the run that replaced it, as its
                // answer did while it was kept.
                if let Some(by) = &record.replaced_by {
                    response["replaced_by"] = serde_json::json!(by);
                }
                println!("{}", serde_json::to_string(&response)?);
                return Ok(());
            }
            Some(Err(e)) => {
                eprintln!("warning: the finished record for '{name}' can't be read: {e:#}");
            }
            _ => {}
        }
        exit_with_error_code(
            serde_json::json!({
                "error": format!("workflow '{}' not found", name),
                "command": "status"
            }),
            2,
        );
    }

    let (header, events) = match backend.read_events(name) {
        Ok(result) => result,
        // A session imported elsewhere is answered from the copy it left
        // in the bucket, as a read-only predecessor of the copy.
        Err(err) if err.is::<crate::session::SessionMigrated>() => {
            let read = Command::Status {
                name: name.to_string(),
            };
            return workspace_read::serve_migrated_source(backend, read, err);
        }
        Err(err) => {
            // A session imported elsewhere exits 2, as `koto next` does for
            // it, when it can't be served (the reader's own backend): the
            // caller continues it where the message says.
            let code = if err
                .downcast_ref::<crate::session::SessionMigrated>()
                .is_some()
            {
                EXIT_CALLER_ERROR
            } else {
                exit_code_for_engine_error(&err)
            };
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "status"
                }),
                code,
            );
        }
    };

    // Status changes nothing and still shows the rest, so it says which
    // session it can't look up and carries on.
    if let Err(e) = crate::session::local::check_recorded_sessions(name, &header, &events) {
        eprintln!("warning: {e}");
    }

    let machine_state = match derive_machine_state(&header, &events, &backend.session_dir(name)) {
        Some(ms) => ms,
        None => {
            exit_with_error_code(
                serde_json::json!({
                    "error": "corrupt state file: cannot derive current state",
                    "command": "status"
                }),
                EXIT_INFRASTRUCTURE,
            );
        }
    };

    // Load the compiled template to determine terminal status.
    let template_bytes = match read_recorded_template(backend, name, &events, &machine_state) {
        Ok(b) => b,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("failed to read template: {}", e),
                    "command": "status"
                }),
                EXIT_INFRASTRUCTURE,
            );
        }
    };
    let compiled: CompiledTemplate = match serde_json::from_slice(&template_bytes) {
        Ok(t) => t,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("failed to parse template: {}", e),
                    "command": "status"
                }),
                EXIT_INFRASTRUCTURE,
            );
        }
    };

    let current_template_state = compiled.states.get(&machine_state.current_state);
    let is_terminal = current_template_state.is_some_and(|s| s.terminal);

    let mut response = serde_json::json!({
        "name": name,
        "current_state": machine_state.current_state,
        "state_title": current_template_state.and_then(|s| s.title.as_deref()),
        "template_path": machine_state.template_path,
        "template_hash": machine_state.template_hash,
        "is_terminal": is_terminal,
    });
    // The copy read is this host's alone when the session belongs to
    // another store than the one this process resolved.
    if let Some(store) = store_guard::status_store_field(&header) {
        response["store"] = store;
    }
    // What the bucket hasn't confirmed of the session, read from this
    // host's files: `koto status` only reads, so it pushes none of it.
    let owed = backend.owed(name);
    if !owed.is_empty() {
        response["owed"] = serde_json::json!(owed);
    }

    // A run another run replaced (its fence is marked `replaced`) names its
    // replacement. When it stands cancelled, which the close makes it unless
    // it had already finished, it reads as finished and cancelled, the way a
    // removed cancelled session's record reads. A kept cancelled run with no
    // such fence reads as it always has.
    if let Some(fence) = crate::engine::persistence::superseded_by(&events) {
        if fence.replaced {
            response["replaced_by"] = serde_json::json!(fence.by);
            let stands_cancelled = crate::session::inventory::last_standing_event(&events)
                .is_some_and(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }));
            if stands_cancelled {
                let status = crate::session::finished::STATUS_CANCELLED;
                response["is_terminal"] = serde_json::json!(true);
                response["status"] = serde_json::json!(status);
            }
        }
    }

    // Verify the compiled template read above against the hash recorded
    // in the session header -- the same check `koto next` performs
    // before trusting `compiled` (src/cli/mod.rs:3220). `koto next` fails
    // closed on a mismatch; `handle_status` cannot do the same without
    // denying an agent its only recovery path at exactly the moment it
    // has nothing else, so it reports instead of failing. This closes
    // the pre-existing gap where `is_terminal` above was computed from
    // an unverified read (DESIGN-inline-phase-details.md Security
    // Considerations).
    let actual_template_hash = sha256_hex(&template_bytes);
    if actual_template_hash != machine_state.template_hash {
        response["template_hash_mismatch"] = serde_json::json!({
            "recorded": machine_state.template_hash,
            "actual": actual_template_hash,
        });
    }

    // Optional `directive`/`details`/`expects` — the current phase's
    // instructions, retrievable without moving the workflow (Issue 3 of
    // PLAN-inline-phase-details.md). Absent together when the phase is
    // terminal, matching the terminal response variant's existing
    // behaviour of carrying no directive (PRD R13). `details` is
    // additionally absent when the phase declares none. Neither absence
    // is an error.
    //
    // This retrieval always returns the full instructions, whether or not
    // `koto next` has already delivered them in this visit, and it appends
    // nothing to the session: no delivery record, no other event, and no
    // session lock is taken anywhere in this function. The one thing it
    // writes is the run journal's `response` record at the end, which waits
    // only briefly for the journal's lock and never touches the session's
    // files (see `crate::telemetry::response`).
    if let Some(state) = current_template_state {
        if !state.terminal {
            // Re-validates values as defense in depth, mirroring
            // `handle_next`'s construction of the same type -- this is
            // the "same two-layer pipeline" `koto next` substitutes
            // through, so recovered text matches byte-for-byte
            // (DESIGN-inline-phase-details.md "koto status output").
            let variables = match crate::engine::substitute::Variables::from_events(&events) {
                Ok(v) => v,
                Err(e) => {
                    exit_with_error_code(
                        serde_json::json!({
                            "error": format!("variable re-validation failed: {}", e),
                            "command": "status"
                        }),
                        EXIT_INFRASTRUCTURE,
                    );
                }
            };
            // One directive rendering, shared with the session view;
            // tests/status_characterization_test.rs pins the output
            // byte-for-byte across this seam.
            let session_dir = backend.session_dir(name);
            response["directive"] = serde_json::json!(crate::session_view::render_directive(
                &state.directive,
                &session_dir,
                name,
                &variables,
            ));
            if !state.details.is_empty() {
                response["details"] = serde_json::json!(crate::session_view::render_directive(
                    &state.details,
                    &session_dir,
                    name,
                    &variables,
                ));
            }
            if let Some(expects) = crate::cli::next_types::derive_expects(state) {
                response["expects"] = serde_json::to_value(&expects)?;
            }
        }
    }

    // Optional `result` -- present exactly when the session stands in a
    // terminal state. The recorded result for this arrival is what the
    // terminal tick reported, so it is returned as-is: a context write
    // after the terminal does not change it. A terminal session with no
    // record for its arrival -- one parked by a koto that did not record a
    // result for a terminal without a `result:` map, or one whose record
    // failed to append -- gets the result resolved now, read-only; nothing
    // is appended.
    #[cfg(unix)]
    if is_terminal {
        let result =
            match crate::engine::terminal_result::recorded_result_for_current_arrival(&events) {
                Some(r) => r,
                None => resolve_terminal_result(
                    backend,
                    backend,
                    name,
                    &compiled,
                    &machine_state.current_state,
                    &events,
                ),
            };
        response["result"] = serde_json::to_value(&result)?;
    }

    // Optional `batch` section — populated when the parent is
    // batch-scoped (current state has a `materialize_children` hook)
    // or has previously finalized a batch (a `BatchFinalized` event is
    // in the log). Shared helper keeps this output byte-identical to
    // the per-row metadata added to `koto workflows --children`.
    if let Some(batch_view) = crate::cli::batch_view::derive_batch_view(
        backend,
        &events,
        &compiled,
        &machine_state.current_state,
        name,
    ) {
        let batch_json = crate::cli::batch_view::batch_view_to_json(&batch_view);
        response["batch"] = batch_json;
    }

    // Optional `leg` section — present when this session was bound to a
    // request leg. Read-only mirror of what the session's own `koto
    // next` carries, and without `dispatch_epoch` for the same reason:
    // a readable epoch would let a displaced agent present the current
    // value and defeat the fence
    // (DESIGN-request-lifecycle.md Decision 3).
    if let Some(pointer) =
        crate::engine::leg_pointer::read_pointer_best_effort(&backend.session_dir(name))
    {
        response["leg"] = serde_json::json!({
            "request_id": pointer.request_id,
            "leg_name": pointer.leg_name,
        });
    }

    // Superseded branches: the `<name>~<N>` names sessions' parent links
    // still carry from a rewind made before rewinds stopped renaming
    // children (DESIGN-parent-child-list.md, Decision 3). Read only: no
    // rewind makes one now, so only a parent rewound by an older koto has
    // any, and it keeps them after it moves onto the child list.
    let superseded = derive_superseded_branches(backend, name);
    if !superseded.is_empty() {
        response["superseded_branches"] = serde_json::json!(superseded);
    }

    // Optional `stale_template_source_dir` key — populated only when the
    // session's recorded `template_source_dir` no longer resolves on this
    // machine. Absent (not `null`) when there is nothing to report, per
    // the same present-only-when-relevant convention as `batch` and
    // `superseded_branches` above.
    if let Some(stale) = derive_stale_template_source_dir(&header, backend.is_cloud()) {
        response["stale_template_source_dir"] = stale;
    }

    println!("{}", serde_json::to_string(&response)?);
    // A printed directive (present only for a non-terminal state) is
    // journaled as a `response`, the only write this command makes; a
    // terminal's status prints none and writes nothing. See
    // `crate::telemetry::response`.
    if let Some(directive) = response.get("directive").and_then(|d| d.as_str()) {
        crate::telemetry::response(
            backend.journal_root(),
            backend,
            name,
            &machine_state.current_state,
            crate::telemetry::ResponseSource::Status,
            directive,
            response.get("details").and_then(|d| d.as_str()),
        );
    }
    Ok(())
}

/// Derive the `stale_template_source_dir` JSON value for `koto status`.
///
/// Returns `None` when the session's header has no `template_source_dir`
/// recorded, or when the recorded directory still exists -- callers
/// should omit the response key entirely in either case, never serialize
/// `null`. Returns `Some` only when
/// [`crate::engine::template_source_status::check_template_source_dir`]
/// reports `exists: false`, with wording from
/// [`crate::engine::template_source_status::format_stale_template_source_note`]
/// gated on `is_cloud` (softened for `CloudBackend` sessions, direct for
/// `LocalBackend`).
fn derive_stale_template_source_dir(
    header: &crate::engine::types::StateFileHeader,
    is_cloud: bool,
) -> Option<serde_json::Value> {
    use crate::engine::template_source_status::{
        check_template_source_dir, format_stale_template_source_note,
    };

    let status = check_template_source_dir(header)?;
    if status.exists {
        return None;
    }
    Some(serde_json::json!({
        "path": status.path,
        "machine_id": status.machine_id,
        "note": format_stale_template_source_note(is_cloud),
    }))
}

/// Discover superseded branches: the epoch-branch names (`<parent_name>~N`)
/// that sessions' `parent_workflow` values name, by the shared lineage rule
/// ([`crate::session::hierarchy::lineage_target`]): a value that is
/// `<parent_name>~<digits>` and names no session is lineage to
/// `<parent_name>` through that branch. Returns the unique branch names
/// (e.g., `["parent~1", "parent~2"]`), sorted.
fn derive_superseded_branches(backend: &dyn SessionBackend, parent_name: &str) -> Vec<String> {
    let sessions = match backend.list() {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let names: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let mut branches: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for info in &sessions {
        if let Some(pw) = &info.parent_workflow {
            if pw != parent_name
                && crate::session::hierarchy::lineage_target(pw, |n| names.contains(n))
                    == parent_name
            {
                branches.insert(pw.clone());
            }
        }
    }
    branches.into_iter().collect()
}

/// What `koto workflows --children <parent> [--epoch <N>]` lists.
enum EpochChildren {
    /// The rows to annotate with the parent's batch view: the current
    /// epoch's registered children, or every linked child of a parent that
    /// registers none.
    Current(Vec<crate::engine::types::WorkflowMetadata>),
    /// An earlier epoch's registered children, each with its task, its
    /// epoch and its current state.
    Earlier(Vec<serde_json::Value>),
    /// `--epoch` was given for a parent whose log holds no registrations.
    NotRegistered,
}

/// Choose the children `koto workflows --children` lists from those whose
/// header links them to `parent_name` (DESIGN-parent-child-list.md,
/// Decision 3). A rewind moves no child, so a parent on the child list has
/// every epoch's children linked to it; it lists only the epoch asked for
/// (the current one by default), and only a session whose header carries an
/// id that epoch registered. The registered name isn't compared: a
/// same-name replace moves a finished parent aside, renames its children
/// with it and leaves its log as it was, so the log names them as they were.
/// A parent off the list keeps the link filter.
fn children_by_epoch(
    backend: &dyn SessionBackend,
    parent_name: &str,
    linked: Vec<crate::engine::types::WorkflowMetadata>,
    epoch: Option<u64>,
) -> EpochChildren {
    use crate::cli::child_list;
    let events = match backend.read_events(parent_name) {
        Ok((header, events)) => {
            if let Err(e) =
                crate::session::local::check_recorded_sessions(parent_name, &header, &events)
            {
                eprintln!("warning: {e}");
            }
            events
        }
        Err(_) => Vec::new(),
    };
    if !child_list::uses_child_list(&events) {
        return match epoch {
            Some(_) => EpochChildren::NotRegistered,
            None => EpochChildren::Current(linked),
        };
    }
    let current = child_list::current_epoch(&events);
    let wanted = epoch.unwrap_or(current);
    let registered: HashMap<String, child_list::RegisteredChild> =
        child_list::registered_children_in(&events, wanted)
            .into_iter()
            .map(|c| (c.session_id.clone(), c))
            .collect();
    let mut kept: Vec<_> = linked
        .into_iter()
        .filter_map(|wf| {
            let header = backend.read_header(&wf.name).ok()?;
            Some((wf, registered.get(&header.session_id)?))
        })
        .collect();
    if wanted == current {
        return EpochChildren::Current(kept.into_iter().map(|(wf, _)| wf).collect());
    }
    kept.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name));
    let rows = kept
        .into_iter()
        .filter_map(|(wf, child)| {
            let state = backend
                .read_events(&wf.name)
                .ok()
                .and_then(|(_, events)| derive_state_from_log(&events))
                .unwrap_or_default();
            let mut row = match serde_json::to_value(&wf) {
                Ok(serde_json::Value::Object(m)) => m,
                _ => return None,
            };
            if !child_list::is_unbatched(child) {
                row.insert("task_name".to_string(), serde_json::json!(child.task_name));
            }
            row.insert("epoch".to_string(), serde_json::json!(child.epoch));
            row.insert("state".to_string(), serde_json::json!(state));
            Some(serde_json::Value::Object(row))
        })
        .collect();
    EpochChildren::Earlier(rows)
}

/// Query child workflows for a given parent name.
///
/// Returns a JSON array where each entry has `name` and `state` fields.
/// Uses `backend.list()` filtered by `parent_workflow` to discover children,
/// then reads each child's event log to derive its current state.
/// Evaluate a `children-complete` gate by querying the session backend for
/// child workflows and checking their completion status.
///
/// Discovery: calls `backend.list()`, filters by `parent_workflow == workflow_name`.
/// If `gate.name_filter` is set, further filters by name prefix.
///
/// Completion: for now only `"terminal"` is supported. Each child's events are
/// read, state derived, and checked against the child's compiled template for
/// terminal status.
///
/// Returns `Failed` when zero children match (no vacuous pass) or any child is
/// not yet complete. Returns `Passed` when all children are complete.
///
/// `collect` says whether the evaluation may record the parent's own
/// `child_completed` for finished children, and where to leave what the
/// collection read of the children it didn't collect, for the batch
/// scheduler that runs after the advance. The advance path passes `Some`.
/// The `--to` guard check passes `None`: it runs before that path takes any
/// lock and promises a refused `--to` leaves the log untouched, so there the
/// gate only reads the children's own logs.
fn evaluate_children_complete(
    backend: &dyn SessionBackend,
    workflow_name: &str,
    parent_events: &[Event],
    template: &CompiledTemplate,
    current_state: &str,
    gate: &crate::template::types::Gate,
    collect: Option<&std::cell::RefCell<Option<crate::cli::batch::ChildReads>>>,
) -> crate::gate::StructuredGateResult {
    use crate::gate::{GateOutcome, StructuredGateResult};

    // A `name_filter` that resolved to nothing is not a filter that matches
    // everything -- it is an author who asked for one fan-out and would silently
    // get every child of this parent instead. That is the failing-open
    // direction, and worse than the failing-closed symptom Issue #224 was filed
    // about: a gate written to wait on the research children would pass on a
    // set it was written to exclude.
    //
    // The compiler cannot catch this. It reads the authored string, and
    // `name_filter: "{{PREFIX}}"` is not empty until `PREFIX` resolves to
    // nothing, so a value that is only empty after substitution is this
    // function's to catch -- the same split, for the same reason, as the empty
    // `pattern` refusal in `evaluate_context_matches_gate`.
    //
    // It is also the last point at which the distinction survives. The value
    // crosses into `build_children_complete_output` as `Option<&str>`, and
    // there `Some("")` is a prefix every child name starts with, which is what
    // `None` already means.
    if matches!(gate.name_filter.as_deref(), Some("")) {
        return StructuredGateResult {
            outcome: GateOutcome::Error,
            output: serde_json::json!({
                "total": 0,
                "completed": 0,
                "pending": 0,
                "success": 0,
                "failed": 0,
                "skipped": 0,
                "blocked": 0,
                "spawn_failed": 0,
                "all_complete": false,
                "all_success": false,
                "any_failed": false,
                "any_skipped": false,
                "any_spawn_failed": false,
                "needs_attention": false,
                "children": [],
                "error": "children-complete name_filter resolved to an empty string, \
                          which would match every child of this parent rather than the \
                          one fan-out the filter names; a {{KEY}} reference in the gate's \
                          name_filter has no value\n  \
                          remedy: give the variable a default, or omit name_filter \
                          entirely if the gate really should watch every child",
            }),
            ..Default::default()
        };
    }

    // The returned bool is the converge pass-predicate: terminal
    // completion AND every non-skipped child's result is dereferenceable.
    // The gate is non-passing (GateBlocked) while any child is still
    // running OR any non-skipped child's result has not landed
    // (DESIGN-request-store-converge.md Decision 4).
    // The parent collects its finished children before the gate reads them
    // (DESIGN-parent-child-list.md, Decision 2): each registered, uncollected
    // child is read by name, and a finished one gets the parent's own
    // `child_completed`. The log is read afresh because this evaluator runs
    // once per state an advance reaches, and an earlier run may have
    // collected already.
    let fresh_log;
    let collected_log;
    let mut parent_events = parent_events;
    let mut reads = None;
    if let (Some(reads_out), true) = (
        collect,
        crate::cli::child_list::uses_child_list(parent_events),
    ) {
        if let Ok((_, fresh)) = backend.read_events(workflow_name) {
            fresh_log = fresh;
            parent_events = &fresh_log;
        }
        // A batching state's tick already holds the batch lock
        // (`state_is_batch_scoped`). Any other state takes the parent's lock
        // only when there is something to record, and when another tick
        // holds it records nothing this time: the gate reads those children
        // from their own logs, and a later advance collects them.
        let holds_batch_lock = template
            .states
            .get(current_state)
            .is_some_and(|s| s.materialize_children.is_some());
        let collection =
            crate::cli::child_list::collect(backend, workflow_name, parent_events, || {
                if holds_batch_lock {
                    Some(None)
                } else {
                    backend.lock_state_file(workflow_name).ok().map(Some)
                }
            });
        if collection.appended {
            if let Ok((_, fresh)) = backend.read_events(workflow_name) {
                collected_log = fresh;
                parent_events = &collected_log;
            }
        }
        *reads_out.borrow_mut() = Some(collection.reads.clone());
        reads = Some(collection.reads);
    }

    let (converge_passes, output) = crate::cli::batch::build_children_complete_output_with(
        backend,
        workflow_name,
        parent_events,
        template,
        current_state,
        gate.name_filter.as_deref(),
        reads,
    );

    // Distinguish the `Error` outcome from the normal `Passed/Failed`
    // path by checking for a non-empty error string when total == 0.
    // The helper reports backend-list failures via a non-empty
    // `error` plus `total: 0`; the empty-children case reports the
    // "no matching children found" sentinel.
    let error_str = output.get("error").and_then(|v| v.as_str()).unwrap_or("");
    let total = output.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
    let outcome = if total == 0 && error_str.starts_with("failed to list sessions") {
        GateOutcome::Error
    } else if converge_passes {
        GateOutcome::Passed
    } else {
        GateOutcome::Failed
    };

    StructuredGateResult {
        outcome,
        output,
        ..Default::default()
    }
}

/// Augment each row of `koto workflows --children <parent>` with
/// per-task batch metadata when the parent is batch-scoped.
///
/// For each child `WorkflowMetadata` entry, look up the corresponding
/// [`crate::cli::batch_view::TaskView`] by composed name and splice
/// the following fields onto the output row:
///
/// - `task_name`
/// - `waits_on`
/// - `reason_source`
/// - `reason`
/// - `skip_reason`
/// - `synthetic` (only when `true`)
/// - `outcome`
/// - `skipped_because_chain` (only when non-empty)
///
/// Rows that do not correspond to a submitted batch task (e.g., a
/// non-batch child of the same parent) pass through unchanged. Rows
/// are returned as raw JSON values so the unknown shape is acceptable
/// at serialization time.
fn annotate_children_with_batch_view(
    backend: &dyn SessionBackend,
    parent_name: &str,
    children: Vec<crate::engine::types::WorkflowMetadata>,
) -> Vec<serde_json::Value> {
    // Attempt to derive the batch view for the parent. If the parent
    // doesn't exist or isn't batch-scoped, return the rows unchanged.
    let view = if backend.exists(parent_name) {
        match backend.read_events(parent_name) {
            Ok((header, events)) => {
                match derive_machine_state(&header, &events, &backend.session_dir(parent_name)) {
                    Some(machine_state) => {
                        let compiled_opt: Option<CompiledTemplate> =
                            read_recorded_template(backend, parent_name, &events, &machine_state)
                                .ok()
                                .and_then(|bytes| serde_json::from_slice(&bytes).ok());
                        compiled_opt.and_then(|compiled| {
                            crate::cli::batch_view::derive_batch_view(
                                backend,
                                &events,
                                &compiled,
                                &machine_state.current_state,
                                parent_name,
                            )
                        })
                    }
                    None => None,
                }
            }
            Err(_) => None,
        }
    } else {
        None
    };

    let task_by_name: std::collections::HashMap<String, &crate::cli::batch_view::TaskView> =
        match &view {
            Some(v) => v.tasks.iter().map(|t| (t.name.clone(), t)).collect(),
            None => std::collections::HashMap::new(),
        };

    children
        .into_iter()
        .map(|wf| {
            let mut row = match serde_json::to_value(&wf) {
                Ok(serde_json::Value::Object(m)) => m,
                _ => return serde_json::Value::Null,
            };
            if let Some(task) = task_by_name.get(&wf.name) {
                row.insert(
                    "task_name".to_string(),
                    serde_json::json!(task.task_name.clone()),
                );
                row.insert(
                    "waits_on".to_string(),
                    serde_json::json!(task.waits_on.clone()),
                );
                row.insert(
                    "outcome".to_string(),
                    serde_json::to_value(task.outcome).unwrap_or(serde_json::Value::Null),
                );
                if let Some(rs) = &task.reason_source {
                    row.insert("reason_source".to_string(), serde_json::json!(rs.clone()));
                }
                if let Some(r) = &task.reason {
                    row.insert("reason".to_string(), serde_json::json!(r.clone()));
                }
                if let Some(sr) = &task.skip_reason {
                    row.insert("skip_reason".to_string(), serde_json::json!(sr.clone()));
                }
                if task.synthetic {
                    row.insert("synthetic".to_string(), serde_json::json!(true));
                }
                if !task.skipped_because_chain.is_empty() {
                    row.insert(
                        "skipped_because_chain".to_string(),
                        serde_json::json!(task.skipped_because_chain.clone()),
                    );
                }
            }
            serde_json::Value::Object(row)
        })
        .collect()
}

fn query_children(backend: &dyn SessionBackend, parent_name: &str) -> Vec<serde_json::Value> {
    let sessions = match backend.list() {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    sessions
        .into_iter()
        .filter(|s| s.parent_workflow.as_deref() == Some(parent_name))
        .map(|child| {
            let state = backend
                .read_events(&child.id)
                .ok()
                .and_then(|(_, events)| derive_state_from_log(&events))
                .unwrap_or_default();
            serde_json::json!({
                "name": child.id,
                "state": state
            })
        })
        .collect()
}

/// Handle the `koto cancel` command.
///
/// Appends a `WorkflowCancelled` event to the event log. Rejects double-cancel
/// and cancel of already-terminal workflows. A session self-attached to a
/// request leg answers it with a cancelled result
/// ([`promote_cancel_onto_self_attached_leg`]). When `cleanup` is true, also
/// removes the session directory after the event is written so the name can
/// be reused without a separate `koto session cleanup` call; the output then
/// names, under `live_members`, every other live member of its hierarchy in
/// the local store `sessions_base`, judged after the cancel and before the
/// removal.
fn handle_cancel(
    backend: &dyn SessionBackend,
    sessions_base: &std::path::Path,
    name: &str,
    cleanup: bool,
) -> Result<()> {
    if !backend.exists(name) {
        exit_with_error(serde_json::json!({
            "error": format!("workflow '{}' not found", name),
            "command": "cancel"
        }));
    }

    // `--cleanup` of a pinned session, running or finished, is refused
    // before anything is written: the session is neither cancelled nor
    // removed. Without `--cleanup` a pin changes nothing here.
    if cleanup {
        if let Some(refusal) = crate::session::pin::guard_removal(backend, name).refusal(name) {
            exit_with_error_code(refusal.to_json(), refusal.exit);
        }
        // So is one holding what an open question depends on: the message
        // names `koto session cleanup <name> --force`, which removes it.
        // Or whose decisions can't be read to tell.
        let holds = session::question_holds(backend, sessions_base, name);
        if holds.refuses() {
            session::refuse_holds(backend, name, &holds);
        }
    }

    let (header, events) = match backend.read_events(name) {
        Ok(result) => result,
        Err(err) => {
            let code = exit_code_for_engine_error(&err);
            exit_with_error_code(
                serde_json::json!({
                    "error": err.to_string(),
                    "command": "cancel"
                }),
                code,
            );
        }
    };

    // Check for double-cancel.
    let already_cancelled = events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }));
    if already_cancelled {
        exit_with_error_code(
            serde_json::json!({
                "error": format!("workflow '{}' is already cancelled", name),
                "command": "cancel"
            }),
            2,
        );
    }

    // Derive current state and check if terminal.
    let machine_state = match derive_machine_state(&header, &events, &backend.session_dir(name)) {
        Some(ms) => ms,
        None => {
            exit_with_error(serde_json::json!({
                "error": "corrupt state file: cannot derive current state",
                "command": "cancel"
            }));
        }
    };

    // Load template to check terminal status.
    let template_bytes = match read_recorded_template(backend, name, &events, &machine_state) {
        Ok(b) => b,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("failed to read template: {}", e),
                    "command": "cancel"
                }),
                3,
            );
        }
    };
    let compiled: CompiledTemplate = match serde_json::from_slice(&template_bytes) {
        Ok(t) => t,
        Err(e) => {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("failed to parse template: {}", e),
                    "command": "cancel"
                }),
                3,
            );
        }
    };

    let current_state = &machine_state.current_state;
    if let Some(template_state) = compiled.states.get(current_state) {
        if template_state.terminal {
            exit_with_error_code(
                serde_json::json!({
                    "error": format!("workflow '{}' is already in terminal state '{}'", name, current_state),
                    "command": "cancel"
                }),
                2,
            );
        }
    }

    // A live background runner is stopped and any pool queue left first,
    // and the log says so before it says the session was cancelled.
    #[cfg(unix)]
    for payload in stop_session_pool_work(backend, name, &events) {
        if let Err(e) = backend.append_event(name, &payload, &now_iso8601()) {
            eprintln!("warning: could not record releasing the session's pool work: {e}");
        }
    }

    // Append the WorkflowCancelled event.
    let payload = EventPayload::WorkflowCancelled {
        state: current_state.clone(),
        reason: "cancelled by user".to_string(),
        replaced_by: None,
        replaced_by_session_id: None,
    };
    if let Err(e) = backend.append_event(name, &payload, &now_iso8601()) {
        exit_with_error(serde_json::json!({
            "error": e.to_string(),
            "command": "cancel"
        }));
    }

    // Before any `--cleanup` removal, which takes the leg pointer with it.
    #[cfg(unix)]
    promote_cancel_onto_self_attached_leg(backend, name, current_state);

    let children = query_children(backend, name);

    // Capture children before cleanup — once the session is removed the
    // relationship disappears from the backend listing. We still report
    // them so the caller has the same visibility regardless of --cleanup.
    let live = cleanup.then(|| session::live_members(backend, sessions_base, name));
    let cleaned = if cleanup {
        let missing = crate::session::lost_piece::describe_in(
            &backend
                .session_dir(name)
                .join(crate::session::state_file_name(name)),
        );
        match crate::session::pin::remove_guarded(backend, name) {
            Ok(crate::session::pin::Removal::Kept(guard)) => {
                // Pinned since the check above: the cancel stands, the
                // session stays.
                let refusal = guard
                    .refusal(name)
                    .expect("a guard that keeps has a refusal");
                let mut json = refusal.to_json();
                json["error"]["cancelled"] = serde_json::json!(true);
                exit_with_error_code(json, refusal.exit);
            }
            Ok(crate::session::pin::Removal::Removed) => {
                // As for `koto session cleanup`: a person's removal leaves no
                // finished record, including one a crash left behind.
                #[cfg(unix)]
                forget_finished_record(backend, name);
                crate::session::lost_piece::warn_removed(name, &missing);
                true
            }
            // An explicit removal: neither the relation nor a missing piece
            // of the log stops it, so the guard never answers these.
            Ok(
                crate::session::pin::Removal::KeptByRelation(_)
                | crate::session::pin::Removal::KeptByLostPiece,
            ) => false,
            Err(e) => {
                // The cancel event is already persisted; surface the
                // cleanup failure without rolling back.
                exit_with_error_code(
                    serde_json::json!({
                        "error": format!("cancelled, but cleanup failed: {}", e),
                        "command": "cancel"
                    }),
                    3,
                );
            }
        }
    } else {
        false
    };

    let mut out = serde_json::json!({
        "name": name,
        "state": current_state,
        "cancelled": true,
        "cleaned_up": cleaned,
        "children": children
    });
    if let Some(live) = live {
        session::warn_live_members(name, &live);
        out["live_members"] = serde_json::json!(live.members);
        if let Some(e) = live.error {
            out["live_members_error"] = serde_json::json!(e);
        }
        for (k, v) in live.relation {
            out[k] = v;
        }
    }
    write_contract::emit_value(&out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::test_cache::TestCacheDir;

    #[test]
    fn a_removal_that_failed_reports_the_session_retained() {
        let retention = next_types::Retention::default();
        let printed = serde_json::json!({
            "action": "done",
            "retention": retention,
            "state": "retention",
        })
        .to_string();
        let kept = retained_instead(&printed, next_types::RetentionReason::RemovalUnconfirmed);
        let value: serde_json::Value = serde_json::from_str(&kept).unwrap();
        assert_eq!(
            value["retention"],
            serde_json::json!({"retained": true, "reason": "removal_unconfirmed"})
        );
        // Only the retention member changes: a string holding the key is
        // left alone.
        assert_eq!(value["state"], "retention");
        assert_eq!(value["action"], "done");
    }

    /// The tick reads its log before the wake pass, so it has to read it
    /// again whenever the pass may have appended: when it reports emissions,
    /// and when it fails, since a batch appends before the steps that can
    /// fail it.
    #[test]
    fn a_wake_pass_that_fails_rereads_the_log() {
        let outcome = |events_emitted| crate::engine::wake::WakeEmissionOutcome {
            events_emitted,
            wakes_invoked: 0,
            sidecars_released: 0,
            recoveries_fired: 0,
        };
        assert!(!wake_pass_may_have_written(&Ok(outcome(0))));
        assert!(wake_pass_may_have_written(&Ok(outcome(2))));
        assert!(wake_pass_may_have_written(&Err(anyhow::anyhow!(
            "append RequesterWoken, then fail"
        ))));
    }

    /// The empty capture map, for a fixture whose gates reference no capture.
    ///
    /// `first_unset_capture` returns `None` immediately on an empty map, so a
    /// fixture that passes this is asserting it has no capture references
    /// rather than opting out of the check.
    #[cfg(unix)]
    fn no_captures() -> std::collections::BTreeMap<String, String> {
        std::collections::BTreeMap::new()
    }

    #[cfg(unix)]
    #[test]
    fn mark_truncated_marks_only_the_stream_that_was_cut() {
        let cut = "x".repeat(MAX_ACTION_OUTPUT_BYTES);
        let short = "boom".to_string();

        // Each stream carries its own flag: only a flagged one is marked.
        assert!(mark_truncated(cut.clone(), true).ends_with(TRUNCATION_NOTE));
        assert_eq!(mark_truncated(short.clone(), false), short);
        // A cut stream can end well short of the bound, when the final cut
        // drops a marker that would straddle it whole; its flag still
        // marks it.
        assert!(mark_truncated(short.clone(), true).ends_with(TRUNCATION_NOTE));
        // A stream that happens to sit at (or within three bytes of) the
        // bound without being cut is not marked.
        assert_eq!(mark_truncated(cut.clone(), false), cut);
        let near = "x".repeat(MAX_ACTION_OUTPUT_BYTES - 3);
        assert_eq!(mark_truncated(near.clone(), false), near);
        // Marking is not applied twice.
        let marked = mark_truncated(cut, true);
        assert_eq!(mark_truncated(marked.clone(), true), marked);
    }

    #[cfg(unix)]
    mod working_dir_resolution {
        use super::*;
        use crate::engine::substitute::{VariableOverlay, Variables};

        /// A canonical anchor with a real subdirectory in it.
        fn anchor() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("sub")).unwrap();
            dir
        }

        #[test]
        fn a_relative_working_dir_resolves_under_the_anchor() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            let resolved = resolve_action_working_dir(&base, "sub").unwrap();

            assert_eq!(resolved, base.join("sub"));
        }

        #[test]
        fn a_relative_working_dir_that_does_not_exist_is_left_to_the_runner() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            // Nothing to canonicalize, but it is contained, so it passes
            // through and the command's own spawn failure reports it.
            let resolved = resolve_action_working_dir(&base, "not-there").unwrap();

            assert_eq!(resolved, base.join("not-there"));
        }

        #[test]
        fn an_absolute_working_dir_is_refused_before_the_join() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            // The trap this rejection exists for: joining an absolute path
            // discards the base entirely, so a containment check placed after
            // the join has nothing left to catch. Clippy warns on the join for
            // exactly that reason, which is the assertion's point.
            #[allow(clippy::join_absolute_paths)]
            let joined = base.join("/etc");
            assert_eq!(joined, std::path::PathBuf::from("/etc"));

            let err = resolve_action_working_dir(&base, "/etc").unwrap_err();

            assert!(
                err.contains("/etc") && err.contains("absolute") && err.contains("relative"),
                "the message must name the path and say what was expected, got: {}",
                err
            );
            assert!(
                err.contains("working_dir"),
                "the message must name the field, got: {}",
                err
            );
        }

        #[test]
        fn a_variable_derived_absolute_working_dir_is_refused() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            // The template's literal value is `{{DIR}}`, which the compiler
            // cannot see is absolute. Only after substitution is it. This is
            // the case a join-first implementation passes silently.
            let variables = Variables::from_events(&[]).unwrap();
            let overlay = VariableOverlay::new();
            overlay.insert("DIR", "/etc");
            let substituted = variables.substitute_with("{{DIR}}", &overlay);
            assert_eq!(substituted, "/etc");

            let err = resolve_action_working_dir(&base, &substituted).unwrap_err();

            assert!(err.contains("/etc"), "got: {}", err);
        }

        #[test]
        fn a_relative_working_dir_that_escapes_upward_is_refused() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            let err = resolve_action_working_dir(&base, "..").unwrap_err();

            assert!(
                err.contains("outside") && err.contains(base.to_str().unwrap()),
                "the message must say the value left the anchor and name it, got: {}",
                err
            );
        }

        #[test]
        fn an_escape_through_a_subdirectory_is_refused() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            // Escaping through a directory that exists takes the
            // canonicalization path rather than the lexical one.
            let err = resolve_action_working_dir(&base, "sub/../..").unwrap_err();
            assert!(err.contains("outside"), "got: {}", err);

            // And through one that does not, taking the lexical path.
            let err = resolve_action_working_dir(&base, "not-there/../../elsewhere").unwrap_err();
            assert!(err.contains("outside"), "got: {}", err);
        }

        #[test]
        fn a_dot_segment_inside_the_anchor_is_kept() {
            let tmp = anchor();
            let base = std::fs::canonicalize(tmp.path()).unwrap();

            let resolved = resolve_action_working_dir(&base, "sub/../sub").unwrap();

            assert_eq!(resolved, base.join("sub"));
        }
    }

    fn export_args(
        format: ExportFormat,
        output: Option<&str>,
        open: bool,
        check: bool,
    ) -> ExportArgs {
        ExportArgs {
            input: "template.md".to_string(),
            format,
            output: output.map(String::from),
            open,
            check,
        }
    }

    #[test]
    fn validate_mermaid_stdout_ok() {
        let args = export_args(ExportFormat::Mermaid, None, false, false);
        assert!(validate_export_flags(&args).is_ok());
    }

    #[test]
    fn validate_mermaid_with_output_ok() {
        let args = export_args(ExportFormat::Mermaid, Some("out.md"), false, false);
        assert!(validate_export_flags(&args).is_ok());
    }

    #[test]
    fn validate_html_without_output_fails() {
        let args = export_args(ExportFormat::Html, None, false, false);
        let err = validate_export_flags(&args).unwrap_err();
        assert!(
            err.contains("--format html requires --output"),
            "got: {}",
            err
        );
    }

    // -----------------------------------------------------------------------
    // I6: default intent at init (derive_default_intent)
    // -----------------------------------------------------------------------

    fn template_for_intent(
        name: &str,
        description: &str,
        initial_directive: &str,
    ) -> CompiledTemplate {
        use crate::template::types::TemplateState;
        use std::collections::BTreeMap;
        let mut states = BTreeMap::new();
        states.insert(
            "start".to_string(),
            TemplateState {
                directive: initial_directive.to_string(),
                ..TemplateState::default()
            },
        );
        CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: name.to_string(),
            version: "1.0".to_string(),
            description: description.to_string(),
            initial_state: "start".to_string(),
            variables: BTreeMap::new(),
            states,
        }
    }

    #[test]
    fn derive_default_intent_prefers_description() {
        let t = template_for_intent("work-on", "Implement a GitHub issue", "Begin work.");
        assert_eq!(
            derive_default_intent(&t),
            Some("Implement a GitHub issue".to_string())
        );
    }

    #[test]
    fn derive_default_intent_falls_back_to_directive_first_line() {
        let t = template_for_intent("work-on", "", "Read the issue.\nThen plan.");
        assert_eq!(
            derive_default_intent(&t),
            Some("Read the issue.".to_string())
        );
    }

    #[test]
    fn derive_default_intent_falls_back_to_name() {
        let t = template_for_intent("work-on", "", "");
        assert_eq!(derive_default_intent(&t), Some("work-on".to_string()));
    }

    #[test]
    fn derive_default_intent_none_when_all_empty() {
        let t = template_for_intent("", "", "");
        assert_eq!(derive_default_intent(&t), None);
    }

    #[test]
    fn derive_default_intent_description_first_nonempty_line() {
        let t = template_for_intent("work-on", "\n   \nReal description", "x");
        assert_eq!(
            derive_default_intent(&t),
            Some("Real description".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // Issue 4: derive_stale_template_source_dir (koto status)
    // -----------------------------------------------------------------------

    fn header_with_template_source_dir(
        dir: Option<std::path::PathBuf>,
    ) -> crate::engine::types::StateFileHeader {
        crate::engine::types::StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "test-workflow".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: dir,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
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
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        }
    }

    #[test]
    fn derive_stale_template_source_dir_omitted_when_absent() {
        let header = header_with_template_source_dir(None);
        assert_eq!(derive_stale_template_source_dir(&header, false), None);
    }

    #[test]
    fn derive_stale_template_source_dir_omitted_when_existing() {
        let dir = tempfile::TempDir::new().unwrap();
        let header = header_with_template_source_dir(Some(dir.path().to_path_buf()));
        assert_eq!(derive_stale_template_source_dir(&header, false), None);
    }

    #[test]
    fn derive_stale_template_source_dir_direct_wording_for_local() {
        let missing = std::path::PathBuf::from("/definitely/does/not/exist/koto-status-test");
        assert!(!missing.exists(), "test precondition violated");
        let header = header_with_template_source_dir(Some(missing.clone()));

        let value = derive_stale_template_source_dir(&header, false)
            .expect("stale template_source_dir must be Some when the directory is missing");
        assert_eq!(value["path"], serde_json::json!(missing));
        assert_eq!(
            value["note"],
            serde_json::json!("template source directory no longer exists")
        );
    }

    #[test]
    fn derive_stale_template_source_dir_softened_wording_for_cloud() {
        let missing = std::path::PathBuf::from("/definitely/does/not/exist/koto-status-test-2");
        let header = header_with_template_source_dir(Some(missing));

        let value = derive_stale_template_source_dir(&header, true)
            .expect("stale template_source_dir must be Some when the directory is missing");
        let note = value["note"].as_str().unwrap();
        assert!(
            note.contains("synced from another machine"),
            "cloud wording must be softened, got: {note}"
        );
    }

    const INTENT_TEMPLATE: &str = r#"---
name: intent-wf
version: "1.0"
description: Implement a GitHub issue end to end
initial_state: gather
states:
  gather:
    transitions:
      - target: done
  done:
    terminal: true
---

## gather

Gather things.

## done

Done.
"#;

    #[test]
    fn init_without_intent_records_default_from_description() {
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = LocalBackend::with_base_dir(sessions.path().to_path_buf());

        // Init with no --intent: a default intent should be recorded.
        handle_init_inline(
            &backend,
            "intent-wf",
            INTENT_TEMPLATE.as_bytes(),
            &[],
            None,
            None,
            false,
            &|| {},
        )
        .expect("inline init");

        let (_h, events) = backend.read_events("intent-wf").expect("read events");
        let intent = crate::engine::types::derive_intent(&events);
        assert_eq!(
            intent,
            Some("Implement a GitHub issue end to end".to_string()),
            "default intent must be derived from the template description"
        );
    }

    #[test]
    fn init_with_explicit_intent_wins_over_default() {
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = LocalBackend::with_base_dir(sessions.path().to_path_buf());

        handle_init_inline(
            &backend,
            "intent-wf2",
            INTENT_TEMPLATE.as_bytes(),
            &[],
            Some("My explicit intent"),
            None,
            false,
            &|| {},
        )
        .expect("inline init");

        let (_h, events) = backend.read_events("intent-wf2").expect("read events");
        let intent = crate::engine::types::derive_intent(&events);
        assert_eq!(
            intent,
            Some("My explicit intent".to_string()),
            "explicit --intent must win over the template default"
        );
    }

    // -----------------------------------------------------------------------
    // Issue 5: stale_template_source_dir_clause (koto init collision paths)
    // -----------------------------------------------------------------------

    #[test]
    fn stale_template_source_dir_clause_none_when_directory_exists() {
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = Backend::Local(LocalBackend::with_base_dir(sessions.path().to_path_buf()));

        let tpl_dir = tempfile::TempDir::new().expect("template dir");
        let tpl_path = tpl_dir.path().join("simple.md");
        std::fs::write(&tpl_path, INTENT_TEMPLATE).unwrap();

        handle_init(
            &backend,
            "clause-wf-exists",
            tpl_path.to_str().unwrap(),
            &[],
            None,
            None,
            None,
            false,
            None,
        )
        .expect("init should succeed");

        assert_eq!(
            stale_template_source_dir_clause(&backend, "clause-wf-exists"),
            None,
            "clause must be None while the template source directory still exists"
        );
    }

    #[test]
    fn stale_template_source_dir_clause_some_when_directory_missing() {
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = Backend::Local(LocalBackend::with_base_dir(sessions.path().to_path_buf()));

        let tpl_dir = tempfile::TempDir::new().expect("template dir");
        let tpl_subdir = tpl_dir.path().to_path_buf();
        let tpl_path = tpl_subdir.join("simple.md");
        std::fs::write(&tpl_path, INTENT_TEMPLATE).unwrap();

        handle_init(
            &backend,
            "clause-wf-missing",
            tpl_path.to_str().unwrap(),
            &[],
            None,
            None,
            None,
            false,
            None,
        )
        .expect("init should succeed");

        // Tear down the working tree the template was loaded from, the same
        // condition tsukumogami/koto#189 reports.
        std::fs::remove_dir_all(&tpl_subdir).unwrap();

        let clause = stale_template_source_dir_clause(&backend, "clause-wf-missing")
            .expect("clause must be Some when the recorded directory is gone");
        assert!(
            clause.contains("template source directory no longer exists"),
            "clause should carry the direct (non-cloud) wording, got: {clause}"
        );
        assert!(
            clause.contains(&tpl_subdir.display().to_string()),
            "clause should identify the missing recorded path, got: {clause}"
        );
    }

    #[test]
    fn stale_template_source_dir_clause_none_when_no_recorded_dir() {
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = Backend::Local(LocalBackend::with_base_dir(sessions.path().to_path_buf()));

        // The --from-stdin path never records a template_source_dir.
        handle_init_inline(
            &backend,
            "clause-wf-no-dir",
            INTENT_TEMPLATE.as_bytes(),
            &[],
            None,
            None,
            false,
            &|| {},
        )
        .expect("inline init should succeed");

        assert_eq!(
            stale_template_source_dir_clause(&backend, "clause-wf-no-dir"),
            None,
            "clause must be None when the header has no recorded template_source_dir"
        );
    }

    #[test]
    fn stale_template_source_dir_clause_none_when_header_unreadable() {
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = Backend::Local(LocalBackend::with_base_dir(sessions.path().to_path_buf()));

        // No session named this exists at all, so read_header fails.
        // A best-effort failure must yield None, not a panic or a
        // different error, so the caller's existing "already exists"
        // message stays intact.
        assert_eq!(
            stale_template_source_dir_clause(&backend, "does-not-exist"),
            None
        );
    }

    #[test]
    fn stale_template_source_dir_clause_identical_across_both_collision_paths() {
        // Both handle_init collision paths (the pre-check and the
        // SpawnErrorKind::Collision handler) call this exact function
        // with the same (backend, name) pair, so calling it twice for
        // the same underlying condition must produce byte-identical
        // output -- this is the AC's "verified identical between the
        // two" requirement, proven at the single shared call site both
        // paths route through.
        let _cache = TestCacheDir::new();
        let sessions = tempfile::TempDir::new().expect("sessions dir");
        let backend = Backend::Local(LocalBackend::with_base_dir(sessions.path().to_path_buf()));

        let tpl_dir = tempfile::TempDir::new().expect("template dir");
        let tpl_subdir = tpl_dir.path().to_path_buf();
        let tpl_path = tpl_subdir.join("simple.md");
        std::fs::write(&tpl_path, INTENT_TEMPLATE).unwrap();

        handle_init(
            &backend,
            "clause-wf-dup-calls",
            tpl_path.to_str().unwrap(),
            &[],
            None,
            None,
            None,
            false,
            None,
        )
        .expect("init should succeed");
        std::fs::remove_dir_all(&tpl_subdir).unwrap();

        let first = stale_template_source_dir_clause(&backend, "clause-wf-dup-calls");
        let second = stale_template_source_dir_clause(&backend, "clause-wf-dup-calls");
        assert_eq!(first, second);
        assert!(first.is_some());
    }

    #[test]
    fn validate_html_with_output_ok() {
        let args = export_args(ExportFormat::Html, Some("out.html"), false, false);
        assert!(validate_export_flags(&args).is_ok());
    }

    #[test]
    fn validate_open_without_html_fails() {
        let args = export_args(ExportFormat::Mermaid, Some("out.md"), true, false);
        let err = validate_export_flags(&args).unwrap_err();
        assert!(
            err.contains("--open is only valid with --format html"),
            "got: {}",
            err
        );
    }

    #[test]
    fn validate_open_with_html_ok() {
        let args = export_args(ExportFormat::Html, Some("out.html"), true, false);
        assert!(validate_export_flags(&args).is_ok());
    }

    #[test]
    fn validate_open_and_check_fails() {
        let args = export_args(ExportFormat::Html, Some("out.html"), true, true);
        let err = validate_export_flags(&args).unwrap_err();
        assert!(
            err.contains("--open and --check are mutually exclusive"),
            "got: {}",
            err
        );
    }

    #[test]
    fn validate_check_without_output_fails() {
        let args = export_args(ExportFormat::Mermaid, None, false, true);
        let err = validate_export_flags(&args).unwrap_err();
        assert!(err.contains("--check requires --output"), "got: {}", err);
    }

    #[test]
    fn validate_check_with_output_ok() {
        let args = export_args(ExportFormat::Mermaid, Some("out.md"), false, true);
        assert!(validate_export_flags(&args).is_ok());
    }

    // ---------------------------------------------------------------------------
    // evidence_has_reserved_gates_key
    // ---------------------------------------------------------------------------

    #[test]
    fn gates_key_present_is_reserved() {
        let data = serde_json::json!({"gates": {"ci_check": {"exit_code": 0}}, "other": "value"});
        assert!(evidence_has_reserved_gates_key(&data));
    }

    #[test]
    fn gates_key_absent_is_not_reserved() {
        let data = serde_json::json!({"decision": "proceed", "notes": "looks good"});
        assert!(!evidence_has_reserved_gates_key(&data));
    }

    #[test]
    fn non_object_value_is_not_reserved() {
        // Non-objects (malformed payloads) return false; schema validation catches them later.
        assert!(!evidence_has_reserved_gates_key(&serde_json::json!(
            "string"
        )));
        assert!(!evidence_has_reserved_gates_key(&serde_json::json!(42)));
        assert!(!evidence_has_reserved_gates_key(&serde_json::json!(null)));
    }

    #[test]
    fn empty_object_is_not_reserved() {
        assert!(!evidence_has_reserved_gates_key(&serde_json::json!({})));
    }

    // ---------------------------------------------------------------------------
    // validate_with_data_payload — reserved "gates" key returns InvalidSubmission
    // ---------------------------------------------------------------------------

    // ---------------------------------------------------------------------------
    // resolve_with_data_source — @file.json prefix handling
    // ---------------------------------------------------------------------------

    #[test]
    fn resolve_with_data_source_inline_json_unchanged() {
        // No @ prefix: returns the raw string for inline JSON parsing.
        let raw = r#"{"decision": "proceed"}"#;
        let result = resolve_with_data_source(raw).unwrap();
        assert_eq!(result, raw);
    }

    #[test]
    fn resolve_with_data_source_at_file_reads_contents() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("evidence.json");
        let contents = r#"{"decision": "proceed", "notes": "from file"}"#;
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();

        let arg = format!("@{}", path.display());
        let result = resolve_with_data_source(&arg).unwrap();
        assert_eq!(result, contents);
    }

    #[test]
    fn resolve_with_data_source_missing_file_errors() {
        use crate::cli::next_types::NextErrorCode;

        let arg = "@/nonexistent/path/that/should/not/exist.json";
        let err = resolve_with_data_source(arg).unwrap_err();
        assert_eq!(err.code, NextErrorCode::InvalidSubmission);
        assert!(
            err.message
                .contains("/nonexistent/path/that/should/not/exist.json"),
            "error should name the missing path: {}",
            err.message
        );
    }

    #[test]
    fn resolve_with_data_source_oversize_file_errors() {
        use crate::cli::next_types::NextErrorCode;
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.json");
        let mut f = std::fs::File::create(&path).unwrap();
        // Write 2 MB of bytes (well over the 1 MB cap).
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..32 {
            f.write_all(&chunk).unwrap();
        }
        f.flush().unwrap();
        drop(f);

        let arg = format!("@{}", path.display());
        let err = resolve_with_data_source(&arg).unwrap_err();
        assert_eq!(err.code, NextErrorCode::InvalidSubmission);
        // Cap reference (1048576) and the actual size in bytes should appear.
        assert!(
            err.message.contains("1048576"),
            "error should name the cap (1048576): {}",
            err.message
        );
        assert!(
            err.message.contains("2097152"),
            "error should name the actual file size: {}",
            err.message
        );
    }

    #[test]
    fn resolve_with_data_source_empty_path_errors() {
        use crate::cli::next_types::NextErrorCode;

        let err = resolve_with_data_source("@").unwrap_err();
        assert_eq!(err.code, NextErrorCode::InvalidSubmission);
        assert!(
            err.message.contains("file path"),
            "error should mention missing file path: {}",
            err.message
        );
    }

    #[test]
    fn resolve_with_data_source_messages_are_unchanged() {
        // `koto next` callers match on these texts; the flag-generic
        // resolver must keep them byte for byte for `--with-data`.
        let err = resolve_with_data_source("@").unwrap_err();
        assert_eq!(err.message, "--with-data @ requires a file path after '@'");

        let err = resolve_with_data_source("@/nonexistent/koto-404.json").unwrap_err();
        assert!(
            err.message
                .starts_with("--with-data: cannot read file '/nonexistent/koto-404.json': "),
            "{}",
            err.message
        );
    }

    #[test]
    fn resolve_json_flag_source_names_the_flag_it_reads() {
        let err = resolve_json_flag_source("--inputs", "@").unwrap_err();
        assert_eq!(err.message, "--inputs @ requires a file path after '@'");

        let err = resolve_json_flag_source("--inputs", "@/nonexistent/koto-404.json").unwrap_err();
        assert!(
            err.message.starts_with("--inputs: cannot read file "),
            "{}",
            err.message
        );
    }

    #[test]
    fn resolve_with_data_source_empty_file_reads_as_empty() {
        // An empty file is not a read error; the caller's JSON parse
        // rejects it, as it would an empty inline value.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.json");
        std::fs::write(&path, b"").unwrap();
        let arg = format!("@{}", path.display());
        assert_eq!(resolve_with_data_source(&arg).unwrap(), "");
    }

    #[test]
    fn resolve_with_data_source_non_utf8_file_errors() {
        use crate::cli::next_types::NextErrorCode;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binary.json");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let arg = format!("@{}", path.display());
        let err = resolve_with_data_source(&arg).unwrap_err();
        assert_eq!(err.code, NextErrorCode::InvalidSubmission);
        assert!(
            err.message.ends_with("stream did not contain valid UTF-8"),
            "{}",
            err.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_with_data_source_stops_reading_at_the_cap() {
        use crate::cli::next_types::NextErrorCode;

        // A device reports no size, so only the bounded read stands
        // between it and reading without end.
        let err = resolve_with_data_source("@/dev/zero").unwrap_err();
        assert_eq!(err.code, NextErrorCode::InvalidSubmission);
        assert_eq!(
            err.message,
            "--with-data: file '/dev/zero' exceeds maximum of 1048576 bytes"
        );
    }

    #[test]
    fn resolve_with_data_source_accepts_a_file_at_exactly_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("at-cap.json");
        let body = format!("\"{}\"", "a".repeat(MAX_WITH_DATA_BYTES - 2));
        std::fs::write(&path, &body).unwrap();
        let arg = format!("@{}", path.display());
        assert_eq!(
            resolve_with_data_source(&arg).unwrap().len(),
            MAX_WITH_DATA_BYTES
        );
    }

    #[cfg(unix)]
    #[test]
    fn handle_next_gates_key_returns_invalid_submission() {
        use crate::cli::next_types::NextErrorCode;

        // A payload with a top-level "gates" key must be rejected with
        // NextErrorCode::InvalidSubmission before schema validation runs.
        let payload = r#"{"gates": {"some": "data"}}"#;
        let result = validate_with_data_payload(payload);
        assert!(result.is_err(), "expected Err for reserved 'gates' key");
        let err = result.unwrap_err();
        assert_eq!(
            err.code,
            NextErrorCode::InvalidSubmission,
            "expected InvalidSubmission error code, got: {:?}",
            err.code
        );
        assert!(
            err.message.contains("reserved"),
            "error message should mention 'reserved': {}",
            err.message
        );
    }

    // ----- Issue 14: reserved audit-event kind rejection (Decision 6) -----

    #[cfg(unix)]
    #[test]
    fn validate_with_data_rejects_all_four_reserved_literal_kinds() {
        use crate::cli::next_types::NextErrorCode;
        use crate::engine::audit::RESERVED_KINDS;

        for kind in RESERVED_KINDS {
            // Top-level discriminator shape.
            let payload = format!(r#"{{"kind":"{}"}}"#, kind);
            let err = validate_with_data_payload(&payload)
                .expect_err("must reject reserved kind at parse time");
            assert_eq!(err.code, NextErrorCode::InvalidSubmission);
            assert!(
                err.message.contains("reserved audit-event kind"),
                "expected reserved-kind error, got: {}",
                err.message
            );
            assert!(
                err.message.contains(kind),
                "error must name the offending kind {}, got: {}",
                kind,
                err.message
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn validate_with_data_rejects_nested_reserved_kinds() {
        use crate::engine::audit::CHILD_DISPATCHED;
        // EvidenceSubmitted-shaped payload with `kind` inside `fields`.
        let payload = format!(r#"{{"fields":{{"kind":"{}"}}}}"#, CHILD_DISPATCHED);
        let err = validate_with_data_payload(&payload).expect_err("must reject nested kind");
        assert!(err.message.contains("reserved audit-event kind"));
        assert!(err.message.contains(CHILD_DISPATCHED));
    }

    #[cfg(unix)]
    #[test]
    fn validate_with_data_rejects_request_store_prefix() {
        for kind in [
            "request_store.foo",
            "request_store.",
            "request_store.deep.kind",
        ] {
            let payload = format!(r#"{{"kind":"{}"}}"#, kind);
            let err = validate_with_data_payload(&payload)
                .expect_err("must reject request_store.* prefix");
            assert!(err.message.contains("reserved audit-event kind"));
            assert!(err.message.contains(kind));
        }
    }

    #[cfg(unix)]
    #[test]
    fn validate_with_data_accepts_template_author_kinds() {
        // Any kind that is neither a reserved literal nor
        // request_store.-prefixed must land on disk untouched. Verifying
        // via the parser is enough — `handle_next`'s downstream
        // persistence test coverage is provided elsewhere.
        for ok in [
            "verdict",
            "review",
            "scrutineer",
            "request",
            "request_storefoo",
        ] {
            let payload = format!(r#"{{"kind":"{}","note":"x"}}"#, ok);
            let v = validate_with_data_payload(&payload).expect("must accept");
            assert_eq!(v["kind"], serde_json::json!(ok));
        }
    }

    #[cfg(unix)]
    #[test]
    fn validate_with_data_accepts_payload_without_kind() {
        // Payloads that don't carry a `kind` at all are unaffected by
        // the reserved-kind gate (they hit the existing schema-side
        // validation downstream).
        let v = validate_with_data_payload(r#"{"note":"hello"}"#).expect("must accept");
        assert_eq!(v["note"], serde_json::json!("hello"));
    }

    #[cfg(unix)]
    fn evidence_event(seq: u64, state: &str, fields: &[(&str, serde_json::Value)]) -> Event {
        Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "evidence_submitted".to_string(),
            payload: EventPayload::EvidenceSubmitted {
                state: state.to_string(),
                fields: fields
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
                submitter_cwd: None,
                source: None,
                exported_fields: None,
            },
            idempotency_hash: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn synthesize_workflow_result_uses_evidence_summary_field() {
        // A terminal EvidenceSubmitted carrying a `summary` field: the
        // synthesized result reuses it verbatim and inlines the evidence
        // fields as the opaque payload.
        let events = vec![evidence_event(
            1,
            "done",
            &[
                ("summary", serde_json::json!("evaluated 42")),
                ("score", serde_json::json!(42)),
            ],
        )];
        let r = synthesize_workflow_result(TerminalOutcome::Success, "done", &events);
        assert_eq!(r.status, TerminalOutcome::Success);
        assert_eq!(r.summary, "evaluated 42");
        let payload = r.payload.expect("non-empty evidence fields become payload");
        assert_eq!(payload["score"], 42);
        assert_eq!(payload["summary"], "evaluated 42");
    }

    #[cfg(unix)]
    #[test]
    fn synthesize_workflow_result_falls_back_to_final_state_default() {
        // No `summary` field and no evidence for the terminal state: the
        // summary falls back to an outcome/final-state-derived default
        // and the empty-fields filter leaves payload as None.
        let events = vec![evidence_event(1, "other_state", &[])];
        let r = synthesize_workflow_result(TerminalOutcome::Failure, "failed", &events);
        assert_eq!(r.status, TerminalOutcome::Failure);
        assert_eq!(r.summary, "failed at failed");
        assert!(
            r.payload.is_none(),
            "no terminal-state evidence means no payload"
        );
    }

    #[cfg(unix)]
    #[test]
    fn synthesize_workflow_result_empty_terminal_fields_yield_no_payload() {
        // Evidence exists for the terminal state but carries no fields:
        // the `!is_empty()` filter must drop it so payload stays None,
        // while the summary still gets the final-state-derived default.
        let events = vec![evidence_event(1, "done", &[])];
        let r = synthesize_workflow_result(TerminalOutcome::Skipped, "done", &events);
        assert_eq!(r.summary, "skipped at done");
        assert!(
            r.payload.is_none(),
            "empty evidence fields must be filtered to None"
        );
    }

    /// AC1 + has_result done-bit: appending the durable result to the
    /// child's OWN log returns `true` (the value the terminal-index
    /// append records as `has_result`), and the synthesized
    /// `WorkflowResult` is readable back from the child's log as a
    /// `RequestStoreResult` event — proving "has_result true implies a
    /// durable result is readable" and that no transcript replay is
    /// needed to recover the result.
    #[cfg(unix)]
    #[test]
    fn append_request_store_result_writes_durable_child_log_event() {
        use crate::template::types::{CompiledTemplate, TemplateState};
        use std::collections::BTreeMap;

        let tmp = tempfile::TempDir::new().unwrap();
        let backend = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        backend
            .init_state_file(
                "child",
                crate::engine::types::StateFileHeader {
                    command_environment: None,
                    schema_version: 1,
                    workflow: "child".to_string(),
                    template_hash: "h".to_string(),
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                    parent_workflow: Some("parent".to_string()),
                    template_source_dir: None,
                    template_source_file: None,
                    origin: None,
                    execution_dir: None,
                    session_id: String::new(),
                    intent: None,
                    template_name: None,
                    needs_agent: None,
                    role: None,
                    inputs: None,
                    coordinator_of_record: None,
                    requested_by: None,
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
                    root_session_id: None,
                    parent_session_id: None,
                    respawn_generation: None,
                },
                vec![],
            )
            .unwrap();

        // Terminal evidence carrying a summary + structured fields.
        let events = vec![evidence_event(
            1,
            "done",
            &[
                ("summary", serde_json::json!("child evaluated 7")),
                ("score", serde_json::json!(7)),
            ],
        )];

        // A compiled template whose terminal `done` state is a plain
        // success (no failure / skipped_marker flags).
        let mut states = BTreeMap::new();
        states.insert("done".to_string(), TemplateState::default());
        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "child".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "done".to_string(),
            variables: BTreeMap::new(),
            states,
        };

        // The completion path synthesizes the envelope once and shares
        // it with the leg promotion and the parent notification; this
        // helper now takes the synthesized value rather than re-deriving
        // it.
        let synthesized = synthesize_workflow_result(
            project_terminal_outcome(&compiled, "done"),
            "done",
            &events,
        );
        let has_result =
            append_request_store_result_to_child(&backend, "child", &synthesized, None);
        assert!(
            has_result,
            "a successful child-log append is the has_result done-bit"
        );

        // The durable result must now be readable from the child's OWN
        // log as a RequestStoreResult event — no transcript replay.
        let (_, child_events) = backend.read_events("child").unwrap();
        let result = child_events
            .iter()
            .rev()
            .find_map(|e| match &e.payload {
                EventPayload::RequestStoreResult { result, .. } => Some(result.clone()),
                _ => None,
            })
            .expect("RequestStoreResult event must be on the child's own log");
        assert_eq!(result.status, TerminalOutcome::Success);
        assert_eq!(result.summary, "child evaluated 7");
        assert_eq!(
            result.payload.expect("evidence fields ride the payload")["score"],
            7
        );
    }

    // -----------------------------------------------------------------------
    // resolve_variables (optional-var default materialization, Issue #184)
    // -----------------------------------------------------------------------

    fn var_decl(required: bool, default: &str) -> VariableDecl {
        VariableDecl {
            description: String::new(),
            required,
            default: default.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn resolve_variables_materializes_optional_empty_default() {
        // An optional variable with an empty (or omitted) default that the
        // caller doesn't pass must still be materialized into the binding set,
        // so a `{{START}}` reference resolves to "" instead of hitting an
        // undefined reference at substitution time (Issue #184).
        let mut decls = BTreeMap::new();
        decls.insert("START".to_string(), var_decl(false, ""));

        let resolved = resolve_variables(&[], &decls).unwrap();

        assert_eq!(resolved.get("START"), Some(&String::new()));
    }

    #[test]
    fn resolve_variables_optional_nonempty_default_used_when_unset() {
        let mut decls = BTreeMap::new();
        decls.insert("REGION".to_string(), var_decl(false, "us-east"));

        let resolved = resolve_variables(&[], &decls).unwrap();

        assert_eq!(resolved.get("REGION"), Some(&"us-east".to_string()));
    }

    #[test]
    fn resolve_variables_provided_value_overrides_default() {
        let mut decls = BTreeMap::new();
        decls.insert("REGION".to_string(), var_decl(false, "us-east"));

        let resolved = resolve_variables(&["REGION=eu-west".to_string()], &decls).unwrap();

        assert_eq!(resolved.get("REGION"), Some(&"eu-west".to_string()));
    }

    #[test]
    fn resolve_variables_required_with_default_uses_default_when_unset() {
        // A required variable that also declares a default is satisfied by the
        // default when unset -- this precedence must be preserved.
        let mut decls = BTreeMap::new();
        decls.insert("WEEKS".to_string(), var_decl(true, "12"));

        let resolved = resolve_variables(&[], &decls).unwrap();

        assert_eq!(resolved.get("WEEKS"), Some(&"12".to_string()));
    }

    #[test]
    fn resolve_variables_required_no_default_errors_when_unset() {
        let mut decls = BTreeMap::new();
        decls.insert("WEEKS".to_string(), var_decl(true, ""));

        let err = resolve_variables(&[], &decls).unwrap_err();

        assert!(
            err.to_string().contains("missing required variable"),
            "unexpected error: {}",
            err
        );
    }

    // -----------------------------------------------------------------------
    // resolve_variables: values:, pattern:, and typed refusals
    // -----------------------------------------------------------------------

    fn constrained(values: &[&str], pattern: &str, default: &str) -> VariableDecl {
        VariableDecl {
            default: default.to_string(),
            values: values.iter().map(|v| v.to_string()).collect(),
            pattern: pattern.to_string(),
            ..Default::default()
        }
    }

    fn intent_decls() -> BTreeMap<String, VariableDecl> {
        let mut decls = BTreeMap::new();
        decls.insert(
            "INTENT_FLAG".to_string(),
            constrained(&[], "^(continue|stop)?$", ""),
        );
        decls
    }

    #[test]
    fn resolve_variables_refuses_a_value_failing_its_pattern() {
        let err =
            resolve_variables(&["INTENT_FLAG=maybe".to_string()], &intent_decls()).unwrap_err();
        assert_eq!(err.code(), Some("invalid_var"));
        let fields = err.fields();
        assert_eq!(fields["var"], "INTENT_FLAG");
        assert_eq!(fields["value"], "maybe");
        assert_eq!(fields["constraint"], "pattern:^(continue|stop)?$");
    }

    #[test]
    fn resolve_variables_accepts_a_value_satisfying_its_pattern() {
        let resolved =
            resolve_variables(&["INTENT_FLAG=continue".to_string()], &intent_decls()).unwrap();
        assert_eq!(resolved["INTENT_FLAG"], "continue");
    }

    #[test]
    fn resolve_variables_defaults_a_constrained_variable_that_is_not_passed() {
        let resolved = resolve_variables(&[], &intent_decls()).unwrap();
        assert_eq!(resolved["INTENT_FLAG"], "");
    }

    #[test]
    fn resolve_variables_refuses_a_value_outside_its_values() {
        let mut decls = BTreeMap::new();
        decls.insert(
            "MERGE".to_string(),
            constrained(&["true", "false"], "", "false"),
        );
        let err = resolve_variables(&["MERGE=yes".to_string()], &decls).unwrap_err();
        assert_eq!(err.code(), Some("invalid_var"));
        assert_eq!(err.fields()["constraint"], "values:[true,false]");
        assert_eq!(
            resolve_variables(&["MERGE=true".to_string()], &decls).unwrap()["MERGE"],
            "true"
        );
    }

    #[test]
    fn resolve_variables_reports_an_allowlist_failure_as_invalid_var() {
        let mut decls = BTreeMap::new();
        decls.insert("TOPIC".to_string(), var_decl(false, ""));
        let err = resolve_variables(&["TOPIC=a;b".to_string()], &decls).unwrap_err();
        assert_eq!(err.code(), Some("invalid_var"));
        assert_eq!(err.fields()["constraint"], "allowlist");
        // The message is the allowlist wording callers already match on.
        assert!(err.to_string().contains("not allowed by the value pattern"));
    }

    #[test]
    fn resolve_variables_duplicate_and_unknown_keep_their_messages() {
        let decls = intent_decls();
        let dup = resolve_variables(
            &[
                "INTENT_FLAG=stop".to_string(),
                "INTENT_FLAG=stop".to_string(),
            ],
            &decls,
        )
        .unwrap_err();
        assert_eq!(dup.code(), Some("duplicate_var"));
        assert_eq!(dup.fields()["var"], "INTENT_FLAG");
        assert_eq!(dup.to_string(), "duplicate --var key \"INTENT_FLAG\"");

        let unknown = resolve_variables(&["NOPE=1".to_string()], &decls).unwrap_err();
        assert_eq!(unknown.code(), Some("unknown_var"));
        assert_eq!(unknown.fields()["var"], "NOPE");
        assert_eq!(
            unknown.to_string(),
            "unknown variable \"NOPE\": not declared in template"
        );
    }

    #[test]
    fn resolve_variables_malformed_and_missing_carry_no_code() {
        let err = resolve_variables(&["NOEQUALS".to_string()], &intent_decls()).unwrap_err();
        assert_eq!(err.code(), None);
        assert!(err.fields().is_empty());
        assert!(err.to_string().contains("expected KEY=VALUE"));
    }

    #[test]
    fn resolve_variables_materialized_empty_default_survives_validation() {
        // The materialized empty value still goes through validate_value, so the
        // #180 allowlist guarantee is preserved for defaulted/empty bindings.
        let mut decls = BTreeMap::new();
        decls.insert("START".to_string(), var_decl(false, ""));

        // Resolution succeeds (empty passes the allowlist) and the binding is
        // present, so downstream substitution never sees an undefined ref.
        let resolved = resolve_variables(&[], &decls).unwrap();
        assert!(resolved.contains_key("START"));
    }

    #[test]
    fn optional_empty_default_renders_wellformed_command_end_to_end() {
        // The combined #184 + #186 path, from the caller omitting an optional
        // variable through to the rendered gate command:
        //   1. #184: resolve_variables materializes the empty default.
        //   2. #180: from_events re-validates the empty value (must pass).
        //   3. #186: substitute_command renders the empty token as `''`, so the
        //      command stays well-formed and the next flag isn't consumed.
        use crate::engine::substitute::Variables;

        let mut decls = BTreeMap::new();
        decls.insert("START".to_string(), var_decl(false, ""));
        decls.insert("DIR".to_string(), var_decl(false, ".sweep"));

        // Caller passes neither --var; START falls back to its empty default.
        let resolved = resolve_variables(&[], &decls).unwrap();

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: resolved,
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];

        let variables = Variables::from_events(&events).unwrap();

        assert_eq!(
            variables.substitute_command("cmd init --start {{START}} --dir {{DIR}}"),
            "cmd init --start '' --dir .sweep"
        );
    }

    #[test]
    fn tick_substitution_sites_read_the_overlay() {
        // The directive site and the gate-command site, each fed a non-empty
        // overlay. The log binds BRANCH to a stale value and binds nothing at
        // all for TAG, so a site that ignored the overlay would render "stale"
        // or leave `{{TAG}}` standing.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::Gate;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([(
                    "BRANCH".to_string(),
                    "stale".to_string(),
                )]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();

        let runtime_vars =
            std::collections::HashMap::from([("SESSION_DIR".to_string(), "/s/abc".to_string())]);

        let overlay = VariableOverlay::new();
        overlay.insert("BRANCH", "fresh");
        overlay.insert("TAG", "v1.2.3");

        // Directive: runtime name first, then overlay over the log binding.
        assert_eq!(
            substitute_plain(
                "read {{SESSION_DIR}}/plan.md on {{BRANCH}} for {{TAG}}",
                &runtime_vars,
                &variables,
                &overlay,
            ),
            "read /s/abc/plan.md on fresh for v1.2.3"
        );

        // Gate command: same order, shell-safe form.
        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "test -f {{SESSION_DIR}}/{{TAG}} && git log {{BRANCH}}".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );
        let substituted = substitute_gate_fields(
            &gates,
            &runtime_vars,
            &variables,
            &overlay,
            &no_captures(),
            CommandPlace {
                start: std::path::Path::new("/"),
                env: &crate::action::CommandEnv::inherit(),
            },
        )
        .expect("no gate field in this fixture names a capture");
        assert_eq!(
            substituted.get("check").unwrap().command,
            "test -f /s/abc/v1.2.3 && git log fresh"
        );
    }

    #[test]
    fn action_and_gate_commands_resolve_the_same_names() {
        // Issue #220: an action command skipped the runtime-name pass that gate
        // commands ran, so {{SESSION_NAME}} reached `sh -c` as a literal token
        // while the same reference in a gate on the same tick resolved.
        //
        // This calls the helper directly, so the equality below guards the gate
        // side -- it fails if `substitute_gate_fields` stops delegating. The
        // action call site is covered end-to-end by
        // `runtime_names_substituted_in_default_action_command` in
        // tests/integration_test.rs. The literal assertion pins the shared order.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::Gate;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([(
                    "SLUG".to_string(),
                    "myslug".to_string(),
                )]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();

        let runtime_vars = std::collections::HashMap::from([
            ("SESSION_DIR".to_string(), "/s/abc".to_string()),
            ("SESSION_NAME".to_string(), "abc".to_string()),
        ]);
        let overlay = VariableOverlay::new();
        overlay.insert("TAG", "v1.2.3");

        let raw = "koto context add {{SESSION_NAME}} {{TAG}} --from-file {{SESSION_DIR}}/{{SLUG}}";

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: raw.to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let as_action = substitute_shell_command(raw, &runtime_vars, &variables, &overlay);
        let as_gate = substitute_gate_fields(
            &gates,
            &runtime_vars,
            &variables,
            &overlay,
            &no_captures(),
            CommandPlace {
                start: std::path::Path::new("/"),
                env: &crate::action::CommandEnv::inherit(),
            },
        )
        .expect("no gate field in this fixture names a capture")
        .get("check")
        .unwrap()
        .command
        .clone();

        assert_eq!(as_action, as_gate);
        assert_eq!(
            as_action,
            "koto context add abc v1.2.3 --from-file /s/abc/myslug"
        );
    }

    #[test]
    fn every_field_the_compiler_validates_is_one_the_tick_substitutes() {
        // The guard `Gate::substitutable_fields` exists to hold. That accessor
        // is what the compiler validates references in; this asserts the tick
        // actually resolves every field it names, so the two cannot drift apart
        // the way they did for a `default_action` command (Issue #220) and for
        // `key` and `pattern` (Issue #222).
        //
        // Add a field to the accessor and this fails until
        // `substitute_gate_fields` handles it -- which is the direction that
        // matters, since the compiler promising a resolution the runtime does
        // not deliver is the shape both of those bugs took.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::Gate;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([(
                    "TOKEN".to_string(),
                    "resolved".to_string(),
                )]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();
        let runtime_vars = std::collections::HashMap::new();
        let overlay = VariableOverlay::new();

        // A reference in every field the accessor names. Kept in sync with the
        // accessor by the assertion below rather than by memory.
        let authored = Gate {
            gate_type: "context-matches".to_string(),
            command: "echo {{TOKEN}}".to_string(),
            timeout: 0,
            key: "{{TOKEN}}-note".to_string(),
            pattern: "^{{TOKEN}}$".to_string(),
            override_default: None,
            completion: None,
            // `Some`, not `None`: the accessor omits an absent field entirely,
            // so a `None` here would leave `name_filter` unnamed and the
            // assertion below would pass without ever looking at it. The
            // staleness check cannot catch that -- it only walks fields the
            // accessor names.
            name_filter: Some("{{TOKEN}}.research.".to_string()),
            overridable: true,
            // The request-leg identifiers substitute like the rest.
            request: "req-{{TOKEN}}".to_string(),
            leg: "{{TOKEN}}-leg".to_string(),
            expect: None,
            poll: None,
            decider_check: None,
            not_ready_exit_codes: Vec::new(),
        };
        for (field, raw) in authored.substitutable_fields() {
            assert!(
                raw.contains("{{TOKEN}}"),
                "this fixture is stale: the accessor names {field:?}, which it \
                 does not fill with a reference, so the assertion below would \
                 pass vacuously for that field"
            );
        }

        let mut gates = BTreeMap::new();
        gates.insert("check".to_string(), authored);
        let out = substitute_gate_fields(
            &gates,
            &runtime_vars,
            &variables,
            &overlay,
            &no_captures(),
            CommandPlace {
                start: std::path::Path::new("/"),
                env: &crate::action::CommandEnv::inherit(),
            },
        )
        .expect("no gate field in this fixture names a capture");
        let substituted = out.get("check").unwrap();

        for (field, raw) in substituted.substitutable_fields() {
            assert!(
                !raw.contains("{{"),
                "gate field {field:?} is validated by the compiler but reached \
                 the evaluator with a raw token: {raw:?}. Wire it into \
                 substitute_gate_fields."
            );
            assert!(
                raw.contains("resolved"),
                "gate field {field:?} should carry the resolved value; got {raw:?}"
            );
        }
    }

    #[test]
    fn every_action_field_the_compiler_validates_is_one_the_tick_substitutes() {
        // The `ActionDecl` sibling of the gate guard above, and it exists for
        // the same reason one struct over: the compiler validates references in
        // exactly the fields `ActionDecl::substitutable_fields` names, so a
        // field that joins that list without the tick being wired would promise
        // a resolution nothing delivers. That is the shape Issue #220 took on
        // this very struct -- a `default_action` command the compiler accepted
        // and the runtime skipped.
        //
        // The tick has no single helper for action fields the way it does for
        // gates: `command` goes through the shell-safe form and `working_dir`
        // through the plain one, at two call sites in the action closure. So
        // this walks the accessor and routes each field through the form that
        // closure uses, which is what makes a field added to the accessor and
        // nowhere else fail here.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::ActionDecl;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([(
                    "TOKEN".to_string(),
                    "resolved".to_string(),
                )]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();
        let runtime_vars = std::collections::HashMap::new();
        let overlay = VariableOverlay::new();

        let authored = ActionDecl {
            command: "echo {{TOKEN}}".to_string(),
            working_dir: "sub/{{TOKEN}}".to_string(),
            requires_confirmation: false,
            polling: None,
            fallback: None,
            capture_stdout_as: None,
            capture_allow_empty: false,
            pool: None,
            background: false,
            timeout_secs: None,
        };
        for (field, raw) in authored.substitutable_fields() {
            assert!(
                raw.contains("{{TOKEN}}"),
                "this fixture is stale: the accessor names {field:?}, which it \
                 does not fill with a reference, so the assertion below would \
                 pass vacuously for that field"
            );
        }

        for (field, raw) in authored.substitutable_fields() {
            // The form the action closure uses for this field. A field added to
            // the accessor with no arm here fails the match rather than being
            // silently waved through.
            let substituted = match field {
                "command" => substitute_shell_command(raw, &runtime_vars, &variables, &overlay),
                "working_dir" => substitute_plain(raw, &runtime_vars, &variables, &overlay),
                other => panic!(
                    "ActionDecl::substitutable_fields names {other:?}, which the \
                     action closure has no substitution arm for. Wire it there, \
                     then add the form here."
                ),
            };
            assert!(
                !substituted.contains("{{"),
                "action field {field:?} is validated by the compiler but reached \
                 the runtime with a raw token: {substituted:?}"
            );
            assert!(
                substituted.contains("resolved"),
                "action field {field:?} should carry the resolved value; got \
                 {substituted:?}"
            );
        }
    }

    #[test]
    fn gate_key_and_pattern_substitute_in_their_own_forms() {
        // Issue #222: `key` and `pattern` were substituted by nothing. They are
        // now, but not in the same form as each other or as `command` -- so this
        // pins which form each field gets, since getting that wrong is silent.
        //
        // All three layers appear so the shared lookup order is exercised, and
        // the values carry a dot: harmless in a key, a wildcard in an unescaped
        // pattern. Integration coverage of the same three fields end to end is
        // in tests/gate_field_substitution_test.rs.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::Gate;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([
                    ("SLUG".to_string(), "my.slug".to_string()),
                    ("BLANK".to_string(), String::new()),
                ]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();

        let runtime_vars = std::collections::HashMap::from([
            ("SESSION_DIR".to_string(), "/s/probe.one".to_string()),
            ("SESSION_NAME".to_string(), "probe.one".to_string()),
        ]);
        let overlay = VariableOverlay::new();
        overlay.insert("TAG", "v1.2.3");

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "context-matches".to_string(),
                command: "grep {{TAG}} {{SESSION_DIR}}/out --flag {{BLANK}}".to_string(),
                timeout: 0,
                key: "{{SESSION_NAME}}-{{SLUG}}-{{BLANK}}note".to_string(),
                pattern: "^ready {{SESSION_NAME}} {{TAG}}$".to_string(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let out = substitute_gate_fields(
            &gates,
            &runtime_vars,
            &variables,
            &overlay,
            &no_captures(),
            CommandPlace {
                start: std::path::Path::new("/"),
                env: &crate::action::CommandEnv::inherit(),
            },
        )
        .expect("no gate field in this fixture names a capture");
        let g = out.get("check").unwrap();

        // Shell-safe: an empty value becomes an explicit empty argument so the
        // trailing `--flag` keeps one (Issue #186).
        assert_eq!(g.command, "grep v1.2.3 /s/probe.one/out --flag ''");

        // Plain: a context key is not a shell word, so an empty value renders as
        // nothing rather than as two apostrophes the store would have to hold.
        assert_eq!(g.key, "probe.one-my.slug-note");

        // Regex-literal: every dot a value carried is escaped, so it matches
        // itself. The `^` and `$` the author wrote are untouched.
        assert_eq!(g.pattern, r"^ready probe\.one v1\.2\.3$");

        // And the escaping is load-bearing, not cosmetic.
        let re = regex::Regex::new(&g.pattern).unwrap();
        assert!(re.is_match("ready probe.one v1.2.3"));
        assert!(!re.is_match("ready probeXone v1.2.3"));
    }

    #[test]
    fn empty_overlay_leaves_tick_substitution_unchanged() {
        // Behaviour-neutrality at the two extracted sites: with nothing written
        // this tick they must produce what the pre-overlay code produced, which
        // was `substitute_vars` followed by the plain `Variables` call.
        use crate::engine::substitute::{VariableOverlay, Variables};
        use crate::template::types::Gate;

        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/cache/abc.json".to_string(),
                variables: std::collections::HashMap::from([
                    ("BRANCH".to_string(), "main".to_string()),
                    ("EMPTY".to_string(), String::new()),
                ]),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        let variables = Variables::from_events(&events).unwrap();
        let runtime_vars =
            std::collections::HashMap::from([("SESSION_DIR".to_string(), "/s/abc".to_string())]);
        let overlay = VariableOverlay::new();

        let raw = "{{SESSION_DIR}} {{BRANCH}} {{EMPTY}} {{UNKNOWN}}";
        let expected_directive = {
            let d = crate::cli::vars::substitute_vars(raw, &runtime_vars);
            variables.substitute(&d)
        };
        assert_eq!(
            substitute_plain(raw, &runtime_vars, &variables, &overlay),
            expected_directive
        );

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: raw.to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );
        let expected_command = {
            let c = crate::cli::vars::substitute_vars(raw, &runtime_vars);
            variables.substitute_command(&c)
        };
        assert_eq!(
            substitute_gate_fields(
                &gates,
                &runtime_vars,
                &variables,
                &overlay,
                &no_captures(),
                CommandPlace {
                    start: std::path::Path::new("/"),
                    env: &crate::action::CommandEnv::inherit()
                }
            )
            .expect("no gate field in this fixture names a capture")
            .get("check")
            .unwrap()
            .command,
            expected_command
        );
    }

    /// The first tick of a session with no anchor adopts one. On the cloud
    /// backend the adopted header has to reach the remote copy, or the next
    /// tick's pull drops it and the session adopts again (koto#310's
    /// pattern on the adoption path).
    #[cfg(unix)]
    #[test]
    fn a_cloud_first_tick_adoption_pushes_the_anchor_and_the_next_tick_keeps_it() {
        use crate::engine::template_source_status::{check_execution_anchor, ExecutionAnchorCheck};
        use crate::session::cloud::test_support::{
            cloud_backend_at, header_of, seed_session, serve, state_key_suffix,
        };

        let sessions = tempfile::TempDir::new().unwrap();
        let checkout = tempfile::TempDir::new().unwrap();
        let anchor = std::fs::canonicalize(checkout.path()).unwrap();

        let seeded = seed_session(sessions.path(), "wf", None);
        let endpoint = serve(vec![(state_key_suffix("wf"), seeded)]);
        let backend = Backend::Cloud(cloud_backend_at(sessions.path(), endpoint.url.clone()));

        record_execution_anchor_adoption(&backend, "wf", &anchor).unwrap();

        let pushed = endpoint
            .last_put(&state_key_suffix("wf"))
            .expect("adoption pushed the state file");
        assert_eq!(
            header_of(&pushed).execution_dir,
            Some(anchor.clone()),
            "the last state push carries the adopted anchor"
        );

        // The next tick's pulling read finds the anchor and takes the
        // ordinary path instead of adopting again.
        let (header, events) = backend.read_events("wf").unwrap();
        assert_eq!(header.execution_dir, Some(anchor.clone()));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.payload, EventPayload::ExecutionAnchorAdopted { .. }))
                .count(),
            1
        );
        assert_eq!(
            check_execution_anchor(header.execution_dir.as_deref(), checkout.path()),
            ExecutionAnchorCheck::Satisfied { anchor }
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_finished_record_is_written_after_the_journal_and_before_the_removal() {
        use crate::session::local::LocalBackend;
        use std::cell::RefCell;
        use std::rc::Rc;

        let tmp = tempfile::TempDir::new().unwrap();
        // The terminal tick writes its index under `$HOME/.koto`.
        let _home = crate::test_home::HomeGuard::set(&tmp.path().join("home"));
        let md = tmp.path().join("t.md");
        std::fs::write(
            &md,
            "---\nname: order\nversion: \"1.0\"\ninitial_state: start\nstates:\n  start:\n    \
             transitions:\n      - target: done\n  done:\n    terminal: true\n---\n\n## start\n\n\
             Start.\n\n## done\n\nDone.\n",
        )
        .unwrap();
        let compiled = crate::template::compile::compile(&md, false).unwrap();
        let compiled_path = tmp.path().join("t.json");
        std::fs::write(&compiled_path, serde_json::to_vec(&compiled).unwrap()).unwrap();

        let base = tmp.path().join("sessions");
        let journal = tmp.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        let backend = LocalBackend::with_base_dir_and_journal(base.clone(), journal.clone());
        let header: crate::engine::types::StateFileHeader =
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "workflow": "order",
                "template_hash": "h",
                "created_at": "2026-10-12T00:00:00.000Z",
                "session_id": "id-order",
                "execution_dir": "/work/project",
            }))
            .unwrap();
        let events: Vec<Event> = serde_json::from_value(serde_json::json!([
            {"seq": 1, "timestamp": "2026-10-12T00:00:00.000Z", "type": "workflow_initialized",
             "payload": {"template_path": compiled_path, "variables": {}}},
            {"seq": 2, "timestamp": "2026-10-12T00:00:00.000Z", "type": "transitioned",
             "payload": {"from": null, "to": "start", "condition_type": "auto"}},
            {"seq": 3, "timestamp": "2026-10-12T00:00:01.000Z", "type": "transitioned",
             "payload": {"from": "start", "to": "done", "condition_type": "auto"}},
        ]))
        .unwrap();
        backend
            .init_state_file("order", header.clone(), events)
            .unwrap();

        // What the store held at the hook, between the record and the removal.
        let seen: Rc<RefCell<Option<(bool, bool, bool)>>> = Rc::new(RefCell::new(None));
        let probe = Rc::clone(&seen);
        let base_at_hook = base.clone();
        let journal_at_hook = journal.clone();
        finished_record_hooks::set_before_removal(Some(Box::new(move |name| {
            let record = base_at_hook
                .join(".finished")
                .join(format!("{name}.json"))
                .is_file();
            let session = base_at_hook.join(name).is_dir();
            let terminal_journaled =
                std::fs::read_to_string(journal_at_hook.join("_run_journal.jsonl"))
                    .unwrap_or_default()
                    .lines()
                    .any(|l| l.contains("\"terminal\"") && l.contains("\"order\""));
            *probe.borrow_mut() = Some((record, session, terminal_journaled));
        })));

        let record = TerminalRecord {
            result: crate::engine::types::WorkflowResult {
                status: crate::engine::types::TerminalOutcome::Success,
                summary: "completed at done".to_string(),
                payload: None,
            },
            failure_reason: None,
            already_recorded: false,
        };
        finish_terminal_tick(
            &backend,
            &backend,
            Some(&journal),
            "order",
            &header,
            &compiled,
            "done",
            None,
            &record,
            None,
            &mut |_| {},
        );
        finished_record_hooks::set_before_removal(None);

        assert_eq!(
            *seen.borrow(),
            Some((true, true, true)),
            "at the hook: (record written, session still there, terminal journaled)"
        );
        assert!(!base.join("order").exists(), "the session was removed");
        let written = crate::session::finished::read(&base, "order")
            .unwrap()
            .unwrap();
        assert_eq!(written.state, "done");
        assert_eq!(written.removed_by, "terminal");
        assert_eq!(written.session_id.as_deref(), Some("id-order"));
        assert_eq!(written.result.unwrap()["summary"], "completed at done");
    }
}

#[cfg(all(test, unix))]
mod flush_point_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Flush point: the polling default action sends what is queued before
    /// each interval's wait. The gate check queues records after the
    /// command has run, and raises the shutdown flag, so the loop ends from
    /// inside its wait without running the command a second time. The
    /// records can only have gone out between the gate check and the wait.
    #[test]
    fn a_polling_action_sends_queued_records_before_its_interval_wait() {
        let sink = crate::telemetry::sink_fixture::SinkFixture::new();
        let tmp = tempfile::TempDir::new().unwrap();
        let env = crate::action::CommandEnv::inherit();
        let polling = crate::template::types::PollingConfig {
            interval_secs: 30,
            timeout_secs: 600,
        };
        let gate: crate::template::types::Gate =
            serde_json::from_value(serde_json::json!({"type": "command", "command": "true"}))
                .unwrap();
        let gates = BTreeMap::from([("g".to_string(), gate)]);
        let shutdown = AtomicBool::new(false);
        let checks = std::cell::Cell::new(0);
        let check = |_: &BTreeMap<String, crate::template::types::Gate>| {
            checks.set(checks.get() + 1);
            sink.queue(2);
            shutdown.store(true, Ordering::Relaxed);
            BTreeMap::from([(
                "g".to_string(),
                crate::gate::StructuredGateResult {
                    outcome: crate::gate::GateOutcome::Failed,
                    ..Default::default()
                },
            )])
        };
        let output = execute_with_polling(
            "true",
            tmp.path(),
            &env,
            &polling,
            &gates,
            &check,
            &shutdown,
        );
        assert_eq!(output.exit_code, -1, "the wait was interrupted");
        assert_eq!(checks.get(), 1, "the command ran once");
        assert_eq!(sink.received(), 2);
    }
}
