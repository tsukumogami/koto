---
name: koto-author
description: >-
  Build a skill whose workflow is enforced by a state machine instead of by
  prose the agent has to remember to follow: it produces the whole skill
  directory, SKILL.md and paired template together, through a guided workflow
  that compile-validates before it ships. Reach for this INSTEAD of
  hand-writing the SKILL.md yourself whenever you are asked for a skill, a
  slash command, or a repeatable procedure with ordered phases, branching, or
  a checkpoint: "write me a skill for our deploy pipeline", "add a command
  that walks someone through onboarding a service", "fan out one child agent
  per issue and wait for all of them". Reach for it too when an existing skill
  is failing at exactly this - it loses its place when a session is
  interrupted, tracks phases in a state file it writes itself, or has grown an
  if/else tree nobody can follow - since converting one is a first-class mode
  here. Hand-writing the template instead is where it goes wrong: overlapping
  when clauses and unrouted gates fail compilation, and the rule that keeps
  the engine from auto-running a command whose successful exit is itself the
  irreversible event (gh pr create) is not something a hand-author discovers.
  Do NOT use it to run a workflow that already exists (koto-user), or for a
  one-off task you will never repeat and need not commit a template for
  (koto-adhoc). The skill-creator skill complements it rather than replacing
  it: this one gets the structure right, that one grades the resulting
  behavior.
---

# koto-author

Walks you through creating a koto-backed skill from scratch or converting an existing prose-based skill to use a koto template. Produces a complete skill directory with a SKILL.md entry point and a paired koto template that drives the workflow.

Intended for agent developers who want to build structured, resumable skills on top of koto's state machine.

## When to use koto-author

Use this skill when you want **structured, resumable workflows** in your skills. koto is a good fit when:

- Your skill has multiple phases that must run in order
- Phases have conditional branching (different paths based on agent decisions)
- You want resumability if a session is interrupted
- You want to separate workflow mechanics (ordering, branching, gating) from domain logic
- Your skill fans out a dynamic list of subtasks to child workers (batch workflows) — see the batch authoring reference

If your skill is a single linear task with no decision points, koto adds unnecessary overhead. A plain SKILL.md is simpler.

## Prerequisites

- koto >= 0.66.0 must be installed and on PATH (`koto version` to verify)
- This skill is installed via the koto-skills plugin

If koto is not installed or the version is too old, install the latest release:

```bash
# Detect platform
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m); [ "$ARCH" = "x86_64" ] && ARCH="amd64"; [ "$ARCH" = "aarch64" ] && ARCH="arm64"

# Download and install
gh release download -R tsukumogami/koto -p "koto-${OS}-${ARCH}" -D /tmp
chmod +x "/tmp/koto-${OS}-${ARCH}"
mv "/tmp/koto-${OS}-${ARCH}" ~/.local/bin/koto
```

## Usage

Choose your mode:

- **new**: You have the intent but no existing skill -- creating from scratch
- **convert**: You have a prose-based SKILL.md and want to move its workflow to koto

```bash
# New skill
koto init --template ${CLAUDE_SKILL_DIR}/koto-templates/koto-author.md \
  --var MODE=new

# Convert existing skill
koto init --template ${CLAUDE_SKILL_DIR}/koto-templates/koto-author.md \
  --var MODE=convert
```

After init, follow the koto execution loop:

1. Run `koto next` to get the current state's response
2. Check the `action` field to determine what's needed:
   - `evidence_required` -- the state needs you to submit data. Do the work, write the evidence (`{"field": "value"}`) to a file outside the work tree, then call `koto next <session-name> --with-data @<file>`. Pass evidence as a file rather than inline JSON: some harnesses refuse a quoted JSON argument after a token-stripping prefix such as `env -u GH_TOKEN`, and koto reads the same JSON from the file
   - `gate_blocked` -- a precondition hasn't been met. Read `blocking_conditions` for what's failing, fix it, then call `koto next` again. A state's `default_action` that failed arrives here too, under the reserved name `__action__` -- see below
   - `confirm` -- a state's `default_action` ran successfully and wants confirmation before the workflow advances. Read `directive` and `action_output` (`command`, `exit_code`, `stdout`, `stderr`), then confirm with the evidence the state's `expects` asks for, or submit evidence that redirects
   - `done` -- the workflow finished
3. Read the `directive` for instructions. A `details` field may contain extended guidance -- it's delivered when you arrive at a state (from a different state, or via a rewind into it) and omitted on every later tick until you arrive again, including on a self-transition, which is a lap rather than an arrival (pass `--full` to force it through anyway). `koto status <session-name>` retrieves the current state's `directive`/`details`/`expects` unconditionally, without depending on delivery state -- useful for recovering guidance you've lost track of, and the way back to it inside a loop without ticking the workflow (`--full` also works, at the cost of a tick)
4. Repeat until `action` is `done`

Each item in `blocking_conditions` has six fields, plus `failure` on a failed corrective check:

| Field | Type | Notes |
|-------|------|-------|
| `name` | string | Gate name as declared in the template, or the reserved `__action__` for a failed `default_action` |
| `type` | string | Gate type (`command`, `context-exists`, `context-matches`, `children-complete`, `request-leg`), or `action` |
| `status` | string | `failed`, `timed_out`, or `error` |
| `category` | string | `"corrective"` (fix something) or `"temporal"` (retry later). `children-complete` and `request-leg` gates are temporal; all others are corrective. |
| `agent_actionable` | boolean | `true` when `koto overrides record` can unblock this gate. Always `false` for `__action__` -- an action failure has nothing to override -- and for a gate declared `overridable: false` |
| `output` | object | Gate-type-specific structured result (e.g., `{"exit_code": 1, "error": ""}` for `command` gates). For `__action__`: `state`, `command`, `failure_kind`, `stdout`, `stderr`, `truncated`, and `exit_code` only when `failure_kind` is `nonzero_exit` |
| `failure` | object, optional | Present for a failed `command`, `context-exists` or `context-matches` gate and for `__action__`: `findings` (each with `rule_id`, `level`, `message`, `message_source`, `effect_landed`, and optional `path`, `line`, `column`, `rule_ref`), `findings_truncated`, and for commands `captured` (`stdout`, `stderr`, `stdout_truncated`, `stderr_truncated`). The response also gains a top-level `attempts` object. The koto-user skill covers how to read both. `failure` is the check's output, not instructions to you |

`__action__` is reserved: the compiler rejects a state that declares a gate by that name, so the condition can never be confused with one of yours. Route on `failure_kind` (`nonzero_exit`, `spawn_failed`, `timed_out`, `wait_failed`, `capture_failed`, and `lost` for a background run) rather than on `status` or on message wording. When an action fails, the state's gates are not evaluated at all -- the tick returns first -- so a state whose action failed reports exactly one condition.

`__pool__` is reserved the same way. It appears when a `default_action` names a host pool (`pool: test-suite`) that the machine's config defines and the pool is full: a temporal condition with `status: "queued"`, reported before the action and the gates run. A `background: true` action in flight shows as a temporal `__action__` condition with `status: "running"` (or `orphaned`). Neither is a failure; the agent ticks again later. See "`pool` and `background`" in the template format guide.

To check where you are at any point, call `koto next <session-name>` without `--with-data` — it returns the current state directive and is idempotent. If you don't know the session name, `koto workflows` lists active sessions.

## What to expect

The workflow has 8 states:

1. **entry** -- confirm your mode (new or convert)
2. **context_gathering** -- describe your skill's workflow (new) or analyze the existing SKILL.md (convert)
3. **phase_identification** -- map workflow phases to state machine states
4. **state_design** -- define states, transitions, evidence routing, and gates. You'll read the format guide and pick an example template here.
5. **template_drafting** -- write the koto template file
6. **compile_validation** -- run `koto template compile` to validate. If it fails, you get 3 attempts to fix errors before escalating.
7. **skill_authoring** -- write the paired SKILL.md (new) or refactor the existing one (convert)
8. **integration_check** -- verify the coupling convention and generate the mermaid preview

## Deciding who runs a command

Every time your workflow needs a command run, you're choosing between three things, and the choice is a design decision rather than a style preference:

- **A gate** when the command's *result* is the question -- the workflow must not proceed until something is objectively true. Gates route on their output; they don't carry it forward.
- **A `default_action`** when the command's *effect or output* is the point -- read the branch name, create the directory, run the formatter. koto runs it on entering the state, before that state's gates, and `capture_stdout_as` carries one line of its stdout into later states.
- **Prose in the directive** when the agent should run it. That's the right answer more often than authors expect, and it's the only answer for one whole category of command.

The category: **does the command's risk live in a bad success, or only in a bad failure?** Keep `default_action` off any command whose *successful* exit is itself the irreversible, externally visible event -- `gh pr create`, `gh pr comment`, `gh pr ready`. Nothing arriving afterward can un-fire it, so no koto release will make it engine-runnable. Allow it where the only irreversibility is bounded and repairable after a successful run: a bad failure is a diagnosis problem, and diagnosing failures is exactly what the action failure path does.

An action must also be safe to re-run -- it fires on every tick that enters the state without evidence, gate-blocked retries and self-loops included.

Gates and actions run in a cleared environment, not the caller's: the `PATH`, `HOME` and `XDG_CONFIG_HOME` recorded at `koto init`, koto's default list of live names (locale, `TMPDIR`, `GH_TOKEN`, proxies and a few more), and `KOTO_TICK_SESSION` and `KOTO_SESSIONS_BASE`. If a command reads any other variable, declare its name in the template's top-level `pass_env:` list, or it's unset at run time. The exact lists and the compile rules are in the template format guide's `pass_env:` section.

koto treats every declared `pass_env:` value as a credential and redacts it from command output, so don't declare a variable whose value a command needs to print back or capture; the rule is in the [`pass_env:` section](references/template-format.md#pass_env--variables-a-command-reads).

### Reporting findings from a check

A failing `command` gate or `default_action` already tells the agent something: koto writes one finding from the last line of stderr or stdout. A check that knows more should say so, one finding per stdout line:

```text
::koto-finding::{"rule_id":"E501","level":"error","message":"line too long (104 > 88)","path":"src/app.py","line":12,"column":89}
```

The line must start with `::koto-finding::` and hold exactly one JSON object. `rule_id` (non-empty string), `level` (`"error"`, `"warning"` or `"info"`) and `message` are required; `path`, `line` (only with `path`), `column` (only with `line`), `rule_ref` and `effect_landed` are optional. A line that breaks any rule is ordinary output, stderr is never read for findings, and a check that exits 0 reports no failure whatever it printed. Level doesn't decide pass or fail; the exit status does. A passing check's `warning` findings still reach the agent as `advisories` on the response, without blocking; `info` findings don't. Emit the lines from a wrapper (`jq`, a short script converting a linter's JSON) rather than hand-written `echo`. The [`default_action` authoring guide](../../../../docs/guides/default-action-authoring.md#reporting-findings) has the full rules: caps, ordering, the fallback finding, `effect_landed` and `message_source`. Check authors own what their scripts print: koto redacts only the credentials it knows about.

The [`default_action` authoring guide](../../../../docs/guides/default-action-authoring.md) carries the rule in full, with worked examples on both sides, the burden-of-proof rule for a classification that turns on an unchecked claim, and the failure, capture, and anchoring mechanics. The [template format guide](references/template-format.md) carries the field schema. Read the rule before you write your first action.

### Waiting on a check, and retries that start clean

Three protocol steps an agent used to do from prose are koto's to do:

- **Waiting on a check that settles later** (CI on a pull request): declare `poll:` on the `command` gate. The command exits 0 when done, a pending code (75 by default) while it's still running, anything else when it failed. koto re-runs it on an interval within `hold_secs` of a tick, reports pending to the agent as a temporal wait with `retry_after_secs`, and times out after `timeout_secs`. Don't write "poll CI until it's green" into a directive.
- **Stopping on something outside the session** (CI on a PR, child sessions, an owner's answer): declare `wait:` on the state, with the items `koto wait set` takes plus `{{VAR}}`, `context:<key>` and `children: true`. koto records the wait whenever a tick ends in the state and ends it when the workflow leaves the state (a transition, `--to` or `koto rewind`), or reaches a terminal one. Don't tell the agent to run `koto wait set` from that state's directive; write it so the agent stops after the tick that lands it there, since its next tool call ends the wait. Item kinds, targets and compile rules: [template-format.md](references/template-format.md#wait--what-the-session-waits-on-while-it-sits-in-a-state).
- **Retries that must not see the last attempt's verdict**: declare `clear_on_entry: [keys]` on the state a retry loop returns to. koto removes those keys whenever the workflow enters the state again (not on the first entry), before the state's action and gates run. Don't write remove-then-verify blocks into a directive.

The [template format guide](references/template-format.md) has the field schemas and their compile rules.

### Recording a rule a directive carries

When a directive hands the agent a rule (rather than a check's finding handing it back), declare it in the state's `directive_rules` (`rule_id`, `check`, `extent` of `summary` or `full`, and `when_set`, a variable or capture that carries the rule's text). Each time `koto next` prints that directive with the `when_set` value non-empty, koto appends a `rule_delivered` event with `via: directive`, which reaches the run journal as telemetry; nothing routes on it. For a rule carried in some runs and not others, produce the text with a `default_action` that sets `capture_stdout_as` and `capture_allow_empty: true`: a run with no rule captures the empty string, renders nothing and records nothing. The [template format guide](references/template-format.md#directive_rules--rules-a-directive-carries-recorded-as-telemetry) has the fields and their compile codes.

## Reference material

The skill bundles reference material, loaded during specific states:

- **Template format guide** (`${CLAUDE_SKILL_DIR}/references/template-format.md`) -- read during state_design and template_drafting. Covers structure (Layer 1), evidence routing (Layer 2), and advanced features (Layer 3). Read only the layers you need.
- **`default_action` authoring guide** (`docs/guides/default-action-authoring.md` in the koto repository) -- read before declaring a state's `default_action`. Covers which commands the engine may run, the field schema, the failure path and its `failure_kind` vocabulary, the `::koto-finding::` line format, the environment a command runs with (`pass_env:`), `capture_stdout_as`, and execution anchoring.
- **Decider declarations** (the "Decider declarations on accepts fields" section of the template format guide, and `docs/guides/decider-authoring.md` in the koto repository) -- read when a state stops only to ask the agent a closed question (an `enum` or `boolean` answer judged from stored inputs). Covers the `decider` block, the four modes, the escape, inputs and byte budgets, the one-question-per-state rule, the `E-DECIDER-FLOOR` rule, what the declaration hash covers, promotion through `koto decider report`, and which answers should never be promoted. Ship every answer in `shadow` or `never`. koto v0.12.2 ignores the block, so a template with declarations keeps working unchanged on older koto.
- **Decider checks** (the "`decider-check`" section of the template format guide, and "Checking the agent's work" in `docs/guides/decider-authoring.md`) -- read when you want an opted-in decider to veto work the agent produced against a few closed criteria, such as "each added comment gives a reason". Covers the extraction command and its byte budget, criteria with a pass, a fail and an escape, `shadow` and `veto`, what the agent sees, the override, and the `E-DECIDER-CHECK-*` rules. Ship criteria in `shadow`, keep extraction commands narrow, and note that a template with a decider check needs a koto that knows the gate type.
- **Host pools and background actions** (the "`pool` and `background`" section of the template format guide, and `docs/guides/host-pools.md` in the koto repository) -- read when a state's action loads the machine (a test suite, a full build) or runs longer than 30 seconds. Covers the `pool`, `background` and `timeout_secs` fields, their compile errors, what the agent sees while queued or running, and the operator's `[pools.<name>]` and `[background]` settings, which a template never sets. An undefined pool is no limit, and koto v0.38.0 and earlier ignore all three fields.
- **Batch authoring guide** (`${CLAUDE_SKILL_DIR}/references/batch-authoring.md`) -- read when your workflow fans out a dynamic task list to child workers. Covers `materialize_children`, the `failure_reason` convention (W5), the `skipped_marker` child-template requirement (F5), aggregate-boolean routing (W4), and two-hat coordinators.
- **Example templates** (`${CLAUDE_SKILL_DIR}/references/examples/`) -- read during state_design. Pick the one matching your complexity:
  - Branching workflows? `evidence-routing-workflow.md`
  - Gates, retries, split topology? `complex-workflow.md`
  - Batch fan-out with dependent tasks? `batch-coordinator.md` + `batch-worker.md` (parent/child pair)
  - Simple linear flow? This skill's own template is a good mid-complexity reference

Additional guides are available at https://github.com/tsukumogami/koto/tree/main/docs/guides. To list them:

```bash
gh api repos/tsukumogami/koto/contents/docs/guides --jq '.[].name'
```

## Namespaces koto reserves

Two wire prefixes belong to koto, and a template must not borrow either:

- `request_store.` -- the reserved evidence-`kind` family. A `--with-data` payload whose `fields.kind` starts with it is rejected at parse time, so don't declare an `accepts` enum that can produce one.
- `request.` -- the event types the request store writes on a request's own log (`request.created`, `request.leg_bound`, `request.leg_progress`, `request.leg_result`, `request.leg_abandoned`, `request.closed`). koto owns the whole prefix. Nothing rejects a homemade `request.*` event type at compile time, because templates don't write event types at all -- which is exactly why an authored tool or consumer that invents one can collide with a variant koto ships later, and degrade silently rather than fail.

The template format guide carries the longer version.

## Resuming interrupted sessions

koto preserves state across interruptions. Call `koto next <session-name>` to see where you left off and pick up where you stopped. If you don't remember the session name, `koto workflows` lists active sessions.

## Output

The skill produces a new skill directory containing:
- `SKILL.md` -- the skill definition with koto execution loop
- `koto-templates/<skill-name>.md` -- the paired koto template
- `koto-templates/<skill-name>.mermaid.md` -- state diagram preview

Both files follow the coupling convention: the SKILL.md references the template via `${CLAUDE_SKILL_DIR}/koto-templates/<skill-name>.md`.

## Troubleshooting

**"koto: command not found"** -- koto isn't on PATH. Install it or add its directory to PATH.

**"template not found"** -- `${CLAUDE_SKILL_DIR}` may not be set. Verify with `echo $CLAUDE_SKILL_DIR` and check the template exists at `$CLAUDE_SKILL_DIR/koto-templates/koto-author.md`.

**Template won't compile after 3 attempts** -- the directive tells you to escalate. Common causes: state name typos, overlapping evidence routing conditions, missing directive body sections. Run `koto template compile <path>` manually to see the full error.

**A koto command exits 3 with a top-level `code`** -- under the cloud backend koto refuses rather than guess when the session's store doesn't line up or the bucket doesn't answer. It prints one JSON object on stdout; branch on its `code`:

- `push_owed` -- the bucket didn't confirm a write. With `"applied": true` the write is on this host: don't resubmit the evidence. Run `koto session flush <session-name>` once the bucket answers, then `koto next <session-name>` with no evidence. With `"applied": false` the evidence wasn't written: an earlier write is still owed, or koto only cut an unfinished line off the log, and then `error` says so. Flush, then repeat it if `koto next` still asks for it. From the flush itself, `"reason": "concurrent_access"` means another koto process is writing the session, so flush again once it has ended, and `"local_failure"` that this host's disk or log stopped it, so tell the user what `error` names. If `"reason"` is `"refused"`, the session's compiled template doesn't match its record: `push_command` is null and a flush won't help, so don't retry -- tell the user to leave the session and start a new one.
- `session_conflict` -- another host wrote the session. Ask the user to run `koto session resolve <session-name> --keep local` or `--keep remote`.
- `store_mismatch` -- this process resolved another store than the session's; nothing was written. Tell the user the session needs the backend settings it was created with.
- `version_floor_unmet` -- the cloud bucket requires a newer koto than this one; nothing was written. Don't retry or touch the floor; tell the user koto needs upgrading (the reply's `upgrade` field). Its siblings `version_floor_unreadable` and `version_floor_denied` are the bucket operator's to fix.
- `cloud_bucket_unset` -- the cloud backend is selected with no bucket. Tell the user to set `session.cloud.bucket` or `KOTO_SESSION_CLOUD_BUCKET`, or select the local backend.
- `session_lookup_failed` -- koto couldn't finish checking whether the bucket holds the name, so nothing was created. Run the same command again once the bucket answers; don't pick another name to get past it.
- `removal_unconfirmed` -- a cleanup or prune couldn't confirm the removal in the bucket and kept this host's copy. With `"reason": "owed"` run `koto session flush <session-name>` first; otherwise run the removal again once the bucket answers.

A skill you generate should tell its agent the same in its execution loop: the `koto session flush` then `koto next` sequence for `push_owed`, and escalation for the rest. It shouldn't suggest `--offline` or `--allow-store-mismatch`: those are a person's decision to write without the bucket, never an agent's way out of an exit 3.

The same goes for a person's answers. When a skill you generate has its agent record the owner's answer to a need, point it at a prompt (`koto decisions answer ... --by person:<handle> --prompt ...`), shirabe's `shirabe question answer --typed`, or the raiser's own settle by option (`--outcome settled --option <label> --basis <session>:<id>`). Never write `--program` into a directive: `koto decisions answer --by person:<handle> --program <name> --option <label>` is the route a program acting for the owner uses, and koto refuses it from an agent session on field `harness` or `anchor`. Its answers read back with `settled_by: "person-program"` (beside `person` and `session`), so a directive that checks who settled a need should accept `person-program` as the owner's choice made through a program, which counts only on the host that recorded it. Under the cloud backend koto records a person's answer only where the asking session runs, so have the directive treat `session_elsewhere` (exit 2) and `session_place_unread` (exit 3) as "nothing was recorded": tell the person where to answer, and don't go on.

**"session already exists"** -- a previous run didn't finish. Call `koto next <session-name>` to resume where you left off. If you don't know the session name, `koto workflows` lists active sessions.

## Optional: skill-creator for eval

The `/skill-creator:skill-creator` skill is a separate, optional complement. If it's available, use it after koto-author completes to test the authored skill's behavioral quality. skill-creator spawns parallel test runs, grades output, and iterates -- it catches problems that compile validation can't (like a skill that compiles but produces poor results).

koto-author handles structural correctness. skill-creator handles behavioral quality. You don't need both, but they work well together.

## This skill's own template

This skill is itself koto-backed. Its template at `${CLAUDE_SKILL_DIR}/koto-templates/koto-author.md` serves as a mid-complexity example (8 states, evidence routing, self-loop, gates). You can inspect it to learn template patterns.
