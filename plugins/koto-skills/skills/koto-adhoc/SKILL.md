---
name: koto-adhoc
description: >-
  Decompose a multi-phase task into a state-machine workflow and run it
  immediately, with no template file to author or commit. Reach for this the
  moment you are handed work with ordered phases or a decision partway through
  and are about to start step one by hand: "snapshot the table first, then
  migrate, then check the row counts match before we cut traffic over",
  "reproduce the nightly failure, classify the cause, then fix whichever one
  it is", "don't touch the changelog until the suite is actually green", "I'll
  probably get interrupted, set it up so you can pick it back up where you
  left off", "keep a record of what you did at each step". None of those name
  a workflow engine and every one of them is this. Driving that work by hand
  is what loses the order: a verification boundary gets stepped over, an
  interrupted run restarts from a phase nobody can name, and nothing records
  what actually ran. Do NOT reach for it when the task is a single linear pass
  with no decision points and no verification boundary - plain step-by-step
  execution is simpler and this only adds overhead. Use koto-author instead
  when you expect to run this same workflow shape again and want a durable
  template, and koto-user when a template for the task already exists and you
  just need to run it.
---

# koto-adhoc

Some tasks are complex enough to want koto's guarantees — ordered phases, recoverable state, an audit trail — but they're one-offs. There's no template, and writing a durable, committed one would be overkill. This skill closes that gap: you decompose the task in front of you into a workflow, pipe it straight into koto, and run it. No scratch file, no separate compile step.

The path is `koto init <name> --from-stdin`: you author a definition, pipe it on standard input, and koto strict-compiles it into the session directory and starts the session in one invocation. From there, running it is identical to any other koto workflow.

## When this applies (and when it doesn't)

Use koto-adhoc when **all** of these hold:

- The task has multiple phases that must run in order, or branches on a decision you'll make partway through.
- You want resumability and an audit trail (the session records every transition).
- No existing template matches the task.
- It's a one-off. You don't expect to run this same shape of workflow repeatedly.

Don't reach for it when:

- The task is a single linear pass with no decision points or verification boundaries — plain step-by-step execution is simpler, and koto adds overhead.
- You'll run this workflow shape again. That's a durable template; see [Repeated authoring](#repeated-authoring-switch-to-koto-author) below.
- You already have a template for the task — just run it with koto-user.

## Prerequisites

- koto >= 0.66.1 must be installed and on PATH (`koto version` to verify).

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

## The shape of the work

1. **Decompose** the task into states, transitions, and gates against the quality bar below.
2. **Write** the definition in the koto template format. This skill does not re-teach the grammar — read the [template format guide](../koto-author/references/template-format.md), the same reference koto-author uses. You'll usually need Layer 1 (structure) and Layer 2 (evidence routing); reach for Layer 3 (gates, self-loops) when the task has a real verification boundary.
3. **Run** it through `koto init --from-stdin`, then drive the workflow with the standard run loop.

### Authoring and running in one step

Pipe the definition to `koto init` with `--from-stdin`:

```bash
koto init my-task --from-stdin <<'EOF'
---
name: my-task
version: "1.0"
initial_state: first
states:
  first:
    transitions:
      - target: done
  done:
    terminal: true
---

## first

Do the first thing.

## done

Complete.
EOF
```

On success koto prints `{"name": "my-task", "state": "first"}` and the session is live. The full flag contract — mutual exclusion with `--template`, the strict-only rule, error shapes — is in the [koto-user command reference](../koto-user/references/command-reference.md#koto-init). Read it once if you haven't.

A few properties of this path matter while you author:

- **It's strict.** The definition must meet koto's current template standard: every gate that a state declares must be routed with a `gates.<name>.<field>` `when` clause. Legacy boolean-only gates are rejected (no `--allow-legacy-gates` on this path). If compilation fails, koto exits non-zero and names the failing element — fix it and re-pipe.
- **The source is persisted for audit.** koto writes your definition into the session directory. Don't embed secrets (tokens, keys) in `command` gate strings or variable defaults; reference `$VAR` or files read at gate-evaluation time instead. A command sees only koto's default list of variables (including `GH_TOKEN` and `GITHUB_TOKEN`, locale, `TMPDIR` and proxies), so **any other `$VAR` a gate or action reads must be declared** in a top-level `pass_env: [NAME, ...]` list in the definition, or it's unset when the command runs. Declared values are read live and never written to the session. Every declared value is treated as a credential and redacted from command output, so don't declare one a command needs to print back (see the koto-author skill's `pass_env:` section).
- **Commands run in a fixed environment.** `koto init` records `PATH`, `HOME` and `XDG_CONFIG_HOME` from the shell you pipe from, and every gate and action uses those values, not whatever shell later runs `koto next`. `PATH` loses its relative entries, so write `./node_modules/.bin/tool`, not `tool` found through `node_modules/.bin`. The record stays until you refresh it. If a tool moves, koto's response says so and the remedy is `koto session update <name> --refresh-environment` from a shell that has the tool. For one tick's toolchain, job cap or build directory, pass `koto next --tick-env NAME=VALUE` (`CARGO_BUILD_JOBS`, `CARGO_INCREMENTAL`, `RUSTUP_TOOLCHAIN`, `GOMAXPROCS`, `GOTOOLCHAIN`, `CARGO_TARGET_DIR`, `GOTMPDIR` only) or `--tick-path DIR` (a directory under the host's configured `command_env.tick_path_roots`); they reach only that tick's commands. The exact lists are in the koto-author skill's `pass_env:` section.
- **The session is bound to the directory you piped it from.** koto records that directory as the session's execution anchor, and every later `koto next` must run there or beneath it — a tick from a different tree is refused with `execution_anchor_mismatch` before anything runs. Every gate and action of an accepted tick runs at the anchor, so `cd` to the tree the task is about before you pipe. Pass `--execution-dir <path>` to bind somewhere else. The anchor guarantees where a workflow's commands *start*; it is not containment and doesn't bound what a running command can reach.

### Running the workflow

Once the session starts, the run loop is exactly the same as for any koto workflow — this skill does not re-teach it. Follow **koto-user**: call `koto next <name>` in a loop, dispatch on the `action` field, submit evidence with `--with-data`, and stop at `action: "done"`. `koto rewind <name>` walks back a state if you need to redo one. On a state that spawned a batch, the rewind opens a new epoch and moves no child: the old children keep their names and the next submission spawns new ones at `-2` names (koto-user's batch-workflows reference has the details).

**Stopping before the workflow is done.** When your ad-hoc run stops on something outside your session (child sessions you spawned and are waiting on, or a need you raised for the owner to answer), declare what you're waiting on, and do it last: `koto wait set <name> --items '<json>'` is the final command before you end your turn. Any tool call of yours after it, even a file read or a `koto next`, ends the wait as activity, so finish everything else first. A need you named keeps reading as blocking after that, until it's answered; if it stops holding you up, run `koto wait clear <name>`.

```bash
koto wait set <name> --items '[{"kind":"session","sessions":["<name>.child-a","<name>.child-b"]}]'   # waiting on children
koto wait set <name> --items '[{"kind":"need","needs":["<need identity>"]}]'                       # waiting on an answer
```

Name each child as the parent registered it. A child you made yourself with `koto init <child> --parent <name>` has the name you gave it; a batch child's name comes from the gate's `children[].name` or `koto workflows --children <name>`, and may carry a `-2` suffix, so don't compose it as `<name>.<task>`. A child's finish writes only its own log: your session collects a batch child's result on its own next advance.

koto rings your wake file when a named child reaches a terminal state or the need is answered. If a state of your definition is where you always stop, you can put the same items on it as `wait:` instead, and koto records the wait for you; koto-user's "Declaring what you're waiting on" has the item kinds and the read.

If your ad-hoc run raises a need to the owner, its answer comes back the same way it does for any workflow. Two things about it differ from what you might guess:

- **Never call `koto decisions answer ... --program`.** That route (`--by person:<handle> --program <name> --option <label>`) is how a program acting for the owner answers a need by one of its options, or, when its record has none, by one its stored content offers. koto refuses it from an agent session, on field `harness` (your call carries a harness session id) or `anchor` (it runs under an anchor), and writes nothing. Don't retry it or unset variables to get past it. Record the owner's answer through a prompt (`--prompt`) or shirabe's `shirabe question answer --typed`, or, as the need's raiser, settle it yourself by option with an accepted basis: `koto decisions answer <raiser> <id> --in <raiser> --outcome settled --option <label> --basis <session>:<id> --by session` (a need with options takes no `--text` settle).
- **Read `settled_by` to see who settled it.** `person` is the owner at a prompt or in a typed turn, `person-program` the owner through a program (with `reading: "program"` and the program's name in `program`), and `session` a session's answer or the raiser's own settle. A `person-program` answer counts only on the host that recorded it, and once it counts a later prompt or typed answer to a need with recorded options is refused as closed; on a question whose options are only in its content, a typed answer is refused too, but a later prompt answer replaces it. koto-user's command reference has the details.
- **The owner answers where your run runs.** Under the cloud backend an answer given on another machine is refused with `session_elsewhere` (exit 2), or `session_place_unread` (exit 3) when koto can't tell, and nothing is recorded. koto-user's error handling says what to do.

## Decomposition quality bar

A workflow that compiles isn't automatically a good workflow. Run your decomposition through this checklist before you pipe it.

**State granularity**

- One state per distinct phase of *agent work* — a unit you'd hand off, checkpoint, or resume at. Not one state per shell command.
- No monolithic state that hides the whole task behind a single directive. If a state's directive is "do everything," you haven't decomposed.
- No filler states that exist only to pass through. If a state has one unconditional transition and no gate or evidence, fold it into its neighbor.
- Aim for a handful of states (roughly 3–8 for a typical one-off). Far more usually means you're encoding shell steps; far fewer usually means a state is doing too much.

**When to introduce a gate**

- Add a gate at a **real verification boundary** — a point where the workflow must not proceed until something is objectively true (tests pass, a file exists, a service is reachable). The gate is the machine checking, not you asserting.
- Don't gate on things only you can judge ("the code looks clean"). That's an `accepts` evidence field with a `when` route, not a gate.
- Every gate needs `gates.<name>.<field>` routing on the same state's transitions. A gate with no routing is rejected on the strict path.
- Prefer `context-exists` / `context-matches` gates over `command` gates when checking a path or file that comes from a variable — they don't invoke a shell and avoid injection. Their `key` and `pattern` resolve `{{KEY}}` references, so `key: "{{SESSION_NAME}}-note"` finds the key an action beside it stored under the same reference. A value substituted into `pattern` is escaped and matches itself, so put the regex structure in the pattern and let the variable carry the value. Scope such a key on a slug-shaped variable: a value may hold a space, a `:`, an `@` or a `+` and a context key may not, so `key: "{{TITLE}}-note"` with a prose title is a gate that cannot pass.

**When to let koto run the command**

- A state can declare a `default_action` — a command koto runs itself on entering the state, before that state's gates. Reach for it when the command's *effect or output* is the point (read the branch name, create the directory, run the formatter), and `capture_stdout_as` when a later state needs one line of its stdout. A **gate** is the other shape: use it when the command's *result* is the question. Anything else stays in the directive as prose for you to run.
- **Does the command's risk live in a bad success, or only in a bad failure?** Keep `default_action` off any command whose *successful* exit is itself the irreversible, externally visible event — `gh pr create`, `gh pr comment`, `gh pr ready`. Nothing arriving afterward can un-fire it. Allow it where the only irreversibility is bounded and repairable after a successful run: a bad failure is a diagnosis problem, and the action failure path stops the tick and hands you the command's exit status, both streams, a `failure_kind`, the findings koto read from its output (the `failure` object koto-user describes), and the author's `fallback` prose in one response.
- The temptation is sharper here than in a durable template, because you're the author and the runner at once and the command is right there in front of you. The rule doesn't relax for a one-off — a pull request opened by mistake is just as open.
- An action must be safe to re-run. It fires on every tick that enters the state without evidence, gate-blocked retries and self-loops included: `mkdir -p`, not `mkdir`.
- An action that loads the machine, such as a test suite or a full build, can name a host pool (`pool: test-suite`) so other sessions on the machine take turns with it, and one that runs longer than koto's 30-second action limit needs `background: true` with `timeout_secs` (1 to 86400). Don't size the pool in the definition: `size` and the other pool settings are compile errors there, and a pool the machine's config doesn't define is simply no limit. While queued or running, the tick answers `gate_blocked` with a temporal `__pool__` (`queued`) or `__action__` (`running`) condition: nothing failed, tick again after its `retry_after_secs`. The template format guide's "`pool` and `background`" section has the rules.
- The full rule, with worked examples on both sides, is in the [`default_action` authoring guide](../../../../docs/guides/default-action-authoring.md); the field schema is in the [template format guide](../koto-author/references/template-format.md).

**Branching**

- Introduce a branch only where you'll genuinely make a different decision and the downstream work differs. Branches that reconverge immediately with identical work are noise.
- Branch on submitted evidence (an `accepts` field + `when` clauses), and keep the conditions mutually exclusive — the compiler rejects overlapping routes.

**No `decider` blocks**

- Don't declare a `decider` block on an ad hoc field. A declaration only pays off over many runs: every answer ships in `shadow`, and it takes a golden fixture set plus dozens of recorded runs under one unchanged declaration before `koto decider report` can mark an answer eligible for `auto`. A one-off definition never gets there, and for a user who has opted in it would just send your inputs to a third-party provider for nothing. You're the one answering the question anyway: submit the evidence yourself.
- If a closed question in your workflow looks like one a decider could answer, that's a sign the workflow is worth keeping. Make it a durable template with **koto-author**, which covers declarations and promotion (see [Repeated authoring](#repeated-authoring-switch-to-koto-author)).

## Worked examples

Both definitions below compile under the strict `--from-stdin` path and start a session.

### Example A: branching

A flaky-test triage. The agent reproduces the failure, classifies the root cause, and routes to the matching fix — three branches that do genuinely different work, each re-gating on a verified fix or looping back to re-classify. This is a good fit for koto-adhoc: real decision points, a clear "verified" boundary on each branch, and no template worth committing for a one-off triage.

```yaml
---
name: flaky-test-triage
version: "1.0"
description: Reproduce a flaky test, classify the cause, and route to the right fix
initial_state: reproduce

states:
  reproduce:
    accepts:
      reproduced:
        type: boolean
        required: true
    transitions:
      - target: classify
        when:
          reproduced: true
      - target: cannot_reproduce
        when:
          reproduced: false
  classify:
    accepts:
      cause:
        type: enum
        values: [race_condition, ordering_dependency, external_service]
        required: true
    transitions:
      - target: fix_race
        when:
          cause: race_condition
      - target: fix_ordering
        when:
          cause: ordering_dependency
      - target: fix_external
        when:
          cause: external_service
  fix_race:
    accepts:
      verified:
        type: boolean
        required: true
    transitions:
      - target: done
        when:
          verified: true
      - target: classify
        when:
          verified: false
  fix_ordering:
    accepts:
      verified:
        type: boolean
        required: true
    transitions:
      - target: done
        when:
          verified: true
      - target: classify
        when:
          verified: false
  fix_external:
    accepts:
      verified:
        type: boolean
        required: true
    transitions:
      - target: done
        when:
          verified: true
      - target: classify
        when:
          verified: false
  cannot_reproduce:
    terminal: true
  done:
    terminal: true
---

## reproduce

Run the failing test in a loop until it fails at least once. Submit `{"reproduced": true}` once you have a confirmed failure, or `{"reproduced": false}` if it passes consistently across many runs.

## classify

Inspect the failure. Decide the root cause: `race_condition` (shared state without synchronization), `ordering_dependency` (the test relies on another test running first), or `external_service` (a network or service dependency). Submit `{"cause": "..."}`.

## fix_race

Add the missing synchronization, then re-run the test in a loop. Submit `{"verified": true}` if it now passes consistently, or `{"verified": false}` to re-classify.

## fix_ordering

Make the test self-contained so it no longer depends on execution order, then re-run. Submit `{"verified": true}` if stable, or `{"verified": false}` to re-classify.

## fix_external

Stub or mock the external dependency, then re-run. Submit `{"verified": true}` if stable, or `{"verified": false}` to re-classify.

## cannot_reproduce

The test could not be reproduced as failing. Document the runs attempted and close the investigation.

## done

The flake is fixed and verified stable.
```

Why it passes the bar: each state is a distinct phase; the three causes are mutually exclusive enum routes; the `verified` self-loop lets a failed fix re-classify instead of dead-ending; and `cannot_reproduce` is an honest terminal for the no-repro case.

### Example B: linear with a gate

A dependency bump with a verification gate. The work is mostly linear — edit the manifest, run the suite, record the bump — but it must not reach the changelog until the test suite is objectively green. That's a real verification boundary, so it's a `command` gate routed on exit code, with a self-correcting loop back through `fix_breakage`.

```yaml
---
name: dependency-bump
version: "1.0"
description: Bump a dependency, then gate the merge on the test suite passing
initial_state: edit_manifest

states:
  edit_manifest:
    accepts:
      bumped:
        type: boolean
        required: true
    transitions:
      - target: run_tests
        when:
          bumped: true
  run_tests:
    gates:
      suite:
        type: command
        command: "test -f {{SESSION_DIR}}/tests_passed"
    transitions:
      - target: update_changelog
        when:
          gates.suite.exit_code: 0
      - target: fix_breakage
        when:
          gates.suite.exit_code: 1
  fix_breakage:
    accepts:
      fixed:
        type: boolean
        required: true
    transitions:
      - target: run_tests
        when:
          fixed: true
  update_changelog:
    accepts:
      recorded:
        type: boolean
        required: true
    transitions:
      - target: done
        when:
          recorded: true
  done:
    terminal: true
---

## edit_manifest

Update the dependency version in the manifest and lockfile. Submit `{"bumped": true}` once the manifest reflects the new version.

## run_tests

Run the full test suite. The `suite` gate passes when the suite is green: write a marker file with `touch {{SESSION_DIR}}/tests_passed` after a clean run so this gate can verify it. If the gate fails, you'll route to `fix_breakage`.

## fix_breakage

The suite failed against the new version. Diagnose the breakage, apply the fix, re-run the suite, and refresh the marker. Submit `{"fixed": true}` to re-gate.

## update_changelog

The suite is green on the new version. Record the bump in the changelog with the old and new versions. Submit `{"recorded": true}`.

## done

The dependency is bumped, verified against the test suite, and recorded.
```

Why it passes the bar: the gate sits at the real boundary (the suite must be green before the changelog), it routes on `gates.suite.exit_code` so the engine resolves it without an agent assertion, and the `fix_breakage` loop re-runs the gate rather than letting the agent declare success.

## Repeated authoring: switch to koto-author

The `--from-stdin` path is for *one-off* tasks. It is deliberately not a shortcut for building durable workflows — keep the ephemeral path ephemeral.

If you notice you're authoring the **same workflow shape more than once** — re-piping a near-identical definition for tasks that recur, or copying a previous ad-hoc definition as a starting point — stop and author a durable template with **koto-author** instead. koto-author produces a committed template plus a paired SKILL.md, which is the right home for a workflow you'll run repeatedly: it lives in version control, gets reviewed, and is run with koto-user every time. Using `--from-stdin` as a standing substitute leaves no reusable artifact and re-pays the authoring cost on every run.

Rule of thumb: first time, ad-hoc; second time you reach for the same shape, make it durable.

## Troubleshooting

**"koto: command not found"** — koto isn't on PATH. Install it or add its directory to PATH.

**Compilation fails on `--from-stdin`** — koto exits non-zero and names the failing element (a state, transition, or gate). Common causes: a state declared in the frontmatter with no `## state` body section; a gate with no `gates.<name>.<field>` routing on its transitions (rejected on the strict path); overlapping `when` conditions on two transitions from the same state. Fix the named element and re-pipe.

**"execution_anchor_mismatch"** — you piped the definition from one directory and are ticking from another. The message names the directory the session is bound to; `cd` there (or into a subdirectory of it) and re-run. Nothing ran on the refused tick.

**A tick keeps answering `__pool__` with `status: "queued"`** — another session on this machine holds the pool's slots. It isn't stuck: tick again after `retry_after_secs`, and `koto pool status` shows who holds the slots and where you are in the queue. A `__pool__` condition whose `status` is `invalid`, `unavailable` or `unsupported` is the machine's setup, not your definition; report it.

**An answer carries `tail_cut`** — a command was killed while it wrote to the session's log, and koto cut the unfinished line off. Look whether the last command that wrote before that did its work, and run it again only if it didn't. Then follow the answer's `directive` as usual.

**"session already exists"** — a session with this name is already active. Resume it with `koto next <name>`, or cancel and re-init: `koto cancel <name> --cleanup` then re-pipe.

**Starting a session over without losing its record** — `koto session replace <name> --restart` starts a successor under the same name at the first state, carrying the context keys and decisions; the old session stays sealed as `<name>_r<k>`. Without `--restart` the successor resumes where the old one stood. It refuses with `replace_not_alone` and a `ties` list while the session has a running child, an open question, a wait or a background run. Under the cloud backend it reads everything from the bucket and seals only once the bucket's version floor allows it, refusing `replace_floor_unmet` otherwise; a child it can't find in the bucket refuses too, because it may still be running on another host. Other hosts keep using the name: their next command follows it to the successor, or refuses `session_replace_pending` until the replace is released (run its `next` on the host that started it).

**A koto command exits 3 with a top-level `code`** — under the cloud backend koto stops rather than guess when the session's store doesn't line up or the bucket doesn't answer. It prints one JSON object on stdout; branch on its `code`, never on the message:

- `push_owed` — the bucket didn't confirm a write. With `"applied": true` the evidence was applied on this host: don't send it again, since koto would evaluate it against the state it already reached. Run `koto session flush <name>` once the bucket answers, then `koto next <name>` with no evidence to get the current directive. `"applied": false` means your evidence wasn't written: an earlier write is still owed, or koto only cut an unfinished line off the log, and then `error` says so. Flush, then repeat it if `koto next` still asks for it. From the flush itself, `"reason": "concurrent_access"` means another koto process is writing the session (flush again once it has ended) and `"local_failure"` that this host's disk or log stopped it (tell the user what `error` names). A writing command settles what is owed before it writes, so skipping the flush only moves the failure to the next tick. One exception: if `"reason": "refused"`, it isn't the bucket being unreachable — the session's compiled template doesn't match its record, so `push_command` is null and a flush won't help. Don't retry; leave the session as it is, start a new one for the work, and check who can write to the store.
- `session_conflict` — another host wrote the session since this one read it. Don't flush or retry: stop and ask the user, who settles it with `koto session resolve <name> --keep local` or `--keep remote`.
- `store_mismatch` — this process resolved another store than the one the session was created on (the cloud settings are missing, or point at another bucket). Nothing was written. Don't change backend settings yourself; tell the user the session needs the settings it was created with.
- `version_floor_unmet` — the cloud bucket requires a newer koto than this one; nothing was written. Don't retry or touch the floor; tell the user koto needs upgrading (the reply's `upgrade` field). Its siblings `version_floor_unreadable` and `version_floor_denied` are the bucket operator's to fix.
- `cloud_bucket_unset` — the cloud backend is selected but no bucket is set. Don't retry; tell the user to set `session.cloud.bucket` or `KOTO_SESSION_CLOUD_BUCKET`, or to select the local backend.
- `session_lookup_failed` — koto couldn't finish checking whether the bucket already holds a session under the name, so `koto init` created nothing (`"applied": false`). Re-pipe the same definition once the bucket answers; don't switch to another name to get past it.
- `removal_unconfirmed` — `koto session cleanup` or `koto session prune` couldn't confirm the removal in the bucket, so this host's copy was kept. With `"reason": "owed"` run `koto session flush <name>` first; otherwise run the removal again once the bucket answers.

`--offline` and `--allow-store-mismatch` let a person write this host's copy without the bucket. They're a person's decision, never your recovery: don't add either one after an exit 3.

**The workflow runs but a state does nothing useful** — that's a decomposition problem, not a koto error. Re-read the [quality bar](#decomposition-quality-bar): a state with one unconditional transition and no gate or evidence is filler and should be folded into its neighbor.
