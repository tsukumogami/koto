# CLI Usage Guide

koto's CLI manages workflow state for AI coding agents. All commands output JSON. All commands exit with code 0 on success and non-zero on failure. Errors are printed to stdout as JSON:

```json
{"error":"workflow 'my-workflow' not found","command":"next"}
```

## Session storage

Each workflow's state lives in a dedicated session directory under `~/.koto/sessions/<name>/`. The namespace is flat and shared across repositories: a session name identifies a session on this machine, wherever it was started.

`~/.koto` is the koto root, and everything koto keeps for itself lives under it: sessions, the request store, the user config (`config.toml`), the terminal index, coordinator cursors, wake files, the decider ledger and the run journal. Set `KOTO_HOME` to move the whole root at once, for example to run a test or a trial against a scratch directory without touching your real store:

```bash
export KOTO_HOME=$(mktemp -d)
koto session dir    # prints the root, here the scratch directory
```

A relative `KOTO_HOME` is taken against the current directory; an empty one counts as unset. When `KOTO_HOME` is set, the commands a session's gates and default actions run get it too, so a koto they call uses the same root.

Under `KOTO_HOME`, only the root's own config file can select the cloud backend. A `KOTO_SESSION_BACKEND=cloud` inherited from the environment, or `session.backend = "cloud"` in a project's `.koto/config.toml`, is ignored: koto runs on the local backend under the root and prints one warning naming the setting it ignored (never its value). That keeps a scratch run off a bucket the shell it was started from happens to configure. To use the cloud backend under a moved root on purpose, put one line in the root's config:

```bash
printf '[session]\nbackend = "cloud"\n' > "$KOTO_HOME/config.toml"
```

The bucket, endpoint and credentials still come from the environment or the other config layers as usual, so no secret has to be written into the root. Keep credentials out of that file.

`koto session dir --json`, with no session name, reports what koto resolved without building a backend, making a request or writing anything:

```json
{"root": "/tmp/tmp.x1/koto", "backend": "local", "backend_source": "default", "backend_ignored": "KOTO_SESSION_BACKEND", "sessions": "/tmp/tmp.x1/koto/sessions", "changes": {"path": "/tmp/tmp.x1/koto/_changes.jsonl", "format": 1, "kinds": ["step", "session", "question"]}, "home_id_state": "none"}
```

`root` is the koto root. `backend` is `local` or `cloud`. `backend_source` says where the backend came from: `default`, `user-config` (the root's `config.toml`), `project-config` or `env`. `sessions` is the sessions directory that backend keeps on this host: `<root>/sessions`, or `KOTO_SESSIONS_BASE` when that is set on the local backend. It is what a program reading koto's store with `koto-session-reader` gets from `sessions_dir`, and computing it creates nothing. `changes` is the file koto adds a line to after each change to a step, a session or a question on this host: its `path`, the version of its line format, and the kinds of line this koto writes. `bucket` appears for the cloud backend. `backend_ignored` appears when `KOTO_HOME` kept the run off a cloud backend another layer asked for, and names that layer. `home_id` and `home_id_state` are the [koto home's id](#the-koto-homes-id) and what koto can say about it. A test harness can check `root` and `backend` before running anything else. Bare `koto session dir` still prints the root alone. `KOTO_SESSIONS_BASE` still moves only the local session directory, and wins over `<root>/sessions` when both are set. The compiled-template cache moves to `$KOTO_HOME/cache` when `KOTO_HOME` is set; unset, it stays at `$XDG_CACHE_HOME/koto` (or `~/.cache/koto`).

A program that follows many sessions can watch the `changes` file instead of running koto's reads on a timer. After a session is made, linked, unlinked or moved in the tree, takes a step or is cancelled, after an anchor closes, and after each change to a question, koto appends one JSON line naming the session:

```json
{"kind": "step", "session": {"name": "my-workflow", "id": "4f9c..."}, "token": "1766700000000000000.4242.0"}
```

On a line of kind `question` that is the session that raised the question, or the one that got a copy of it. The line says where to look, never what changed: every change to a question leaves the same kind of line, and none says that it was answered. Two lines together, a change's and its copy's, can hint that a session other than the raiser acted. A line can be missing, so ask koto for the state and keep a slow full read as the fallback. A file koto can't write is one warning and doesn't change the command's result. koto empties the file once it holds 256 KiB. ["Home wake file" in `docs/STABILITY.md`](../STABILITY.md#home-wake-file) has the fields, how to notice a cut, and the changes that write no line.

Older koto versions namespaced sessions by repository (`~/.koto/sessions/<repo-id>/<name>/`). koto migrates that layout on first use. A name that was reused across repositories has several old-layout sources and one flat destination, so only one of them can keep the name; the rest are moved aside into `~/.koto/sessions/.migration-conflicts/<repo-id>/<name>/` and are not listed. [`koto session recover`](#session-recover) reports them without moving anything.

The state file inside each session directory is named `koto-<name>.state.jsonl` and uses an event log format:

- **Line 1 (header):** JSON object with `schema_version`, `workflow`, `template_hash`, and `created_at`.
- **Lines 2+:** Typed events, each with a monotonic `seq` number, `timestamp`, `type`, and a type-specific `payload`.

The current state is derived by replaying the log -- it's the `to` field of the last state-changing event (`transitioned`, `directed_transition`, or `rewound`).

```
~/.koto/sessions/my-workflow/koto-my-workflow.state.jsonl
~/.koto/sessions/task-42/koto-task-42.state.jsonl
```

There are no `--state` or `--state-dir` flags. All commands take the workflow name as a positional argument and resolve the session directory automatically.

### The koto home's id

Each koto root gets a random id, so a question can say which koto home it was raised in, and a session's log in which one the session was started, imported or carried on. koto keeps it in `home-id.json` in the root, readable by its owner only, beside a check value made from the operating system's own identifier (`/etc/machine-id` on Linux, the host UUID on macOS). The identifier itself isn't stored. When the root has no id yet, `koto init`, `koto next`, `koto rewind` and `koto session import` make it with the first step they write, and so does raising a question, with `koto decisions record --kind escalate` or `koto decisions inherit`. No other command does.

Besides its file, koto writes the id to two places. A question carries it in `raised_in`, see [decisions open](#decisions-open). In a session's log, the lines that start, import, replace or carry on the session, or open its anchor, have it as `home_id`, with the machine's name as `home_machine`, beside `payload`. When the id can't be made or used, the question or the line goes without it. Raising a question then says so on stderr; the other commands don't. koto compares the id on a session's last step with this home's before it records a person's answer, see [where a person's answer is recorded](#where-a-persons-answer-is-recorded).

`koto session dir --json` prints it. `home_id` is there when koto can use the id, and `home_id_state` always is:

| `home_id_state` | Meaning |
|-----------------|---------|
| `ok` | The id is in order: the check fits this system |
| `no_system_identifier` | The id was made on a system that had no identifier, so koto can't tell whether the home was copied. It stays that way when the system gets one later |
| `none` | No id has been made yet |
| `unreadable` | The file is damaged or can't be read, or the system gives no identifier now to compare the check with |
| `copied` | The check belongs to another system: the root was copied here from another machine, or this machine's identifier changed |

In a home that reads `copied` or `unreadable`, or that has no id yet and whose root can't be written, commands work as before, and a question raised there carries no id; the command that raises it says so in one line on stderr. A person can give the home a new id with [`koto session new-home-id`](#session-new-home-id).

A system identifier can change without a copy, for example when the system is reinstalled and the home directory kept, or a container is rebuilt around a koto root it keeps. koto can't tell that from a copy, and the same command mends it; questions raised before then read as raised in another home, and a session's steps from before then read as another home's until one `koto next` here adds a step. When the file is in order and the system only gives no identifier at the moment, bring the identifier back instead: the id then reads `ok` again, while a new one made without an identifier stays `no_system_identifier`. The command refuses there unless it's told to replace the id. When koto isn't allowed to open the file, mend the access first; it may hold a good id.

The id is a label, not proof. Anyone who can write the file can write any id into it. koto doesn't notice a root copied on the same machine: the copy reads `ok` with the original's id. Nor does it notice a disk cloned whole, since the copy has the same system identifier, or a root copied between containers whose image carries the same `/etc/machine-id`. A person who knows of such a copy runs `koto session new-home-id --replace` on it.

### Writing without the bucket

Under the cloud backend a writing command fails with `push_owed` or `session_conflict`, exit 3, when the bucket doesn't confirm what it wrote (see the [cloud sync guide](cloud-sync-setup.md#when-a-push-fails)). Two flags, given before the verb and only on the command line, let a person write this host's copy anyway:

```bash
koto --offline next review --with-data @evidence.json
koto --allow-store-mismatch next review --with-data @evidence.json
```

- `--offline` -- Send no request to the bucket, the existence check of `koto init` included. The one exception is a person's answer, which still looks up [where the asking session runs](#where-a-persons-answer-is-recorded). The write is kept here and listed as owed.
- `--allow-store-mismatch` -- Write a session whose header records a store other than the one this process resolved, which would otherwise be refused with `store_mismatch`. No request goes to either store. On a session of this process's own store it changes nothing; `--offline` alone on a mismatched session is still refused.

Under either flag the command exits 0, appends a `store_exception_recorded` event to the session's log, and adds `"store": {"local_only": true, "exception": "offline" | "store_mismatch", "recorded": {...}, "resolved": {...}}` and an `owed` list to its answer. The next command without the flag pushes what is owed, or fails with `session_conflict` if another host wrote the bucket's copy meanwhile. A verb that writes an existing session takes either flag, and so does `koto init`. A verb that only reads, `koto session cleanup`, `koto session flush`, `koto session resolve`, `koto workspace prune` and the verbs that name no existing session refuse both with `invalid_usage`, exit 2, and change nothing. `koto session prune` takes `--allow-store-mismatch` and refuses `--offline` (see [session prune](#session-prune)). Neither flag is read from a configuration file or an environment variable.

## Commands

### init

Creates a new workflow from a template file.

```bash
koto init <name> --template <path>
```

**Positional argument:**
- `<name>` -- Workflow name. Used as the session directory name and in the state file name (`koto-<name>.state.jsonl`).

**Required flags:**
- `--template` -- Path to the workflow template file.

**Variables:**
- `--var KEY=VALUE` -- Set a template variable (repeatable). A value may hold letters, digits, `.`, `_`, `-`, `/`, `:`, `@`, `+` and spaces, because it can land unquoted in a gate command run through `sh -c`. Every other character, including `;` `|` `&` `$` `(` `)` `<` `>` `*` `?`, quotes, backticks and newlines, is refused with `invalid_var` (`constraint: "allowlist"`). A variable that declares `values:` or `pattern:` narrows that set further. The same check runs wherever a value is set later: `--vars-file`, a rebind through `--attach-live`, and `--replace-terminal`.

**Dispatcher:**
- `--dispatched-by <name>` -- Record that session `<name>` dispatched this one: a dispatched-by link in the new (or attached, or replacement) session's own context, the same link [`koto session link`](#session-link) writes. When `<name>` is a session of the local store that records dispatches, a pointer to this session is also left under it, for [`koto session reports`](#session-reports); nothing else of `<name>` changes, and `<name>` need not exist. A name that fails the session-name rule, or that is the session's own, exits 2 with `invalid_usage` before anything is created. A link that can't be written after the session was created prints a warning on stderr and leaves the session in place; `koto session link` records it later. Works with every init path, `--from-stdin` and `--parent` included.

**Predecessor:**
- `--continues <pred> --supersede [--carry <prefix>]... [--expect-state <state>]` -- Take session `<pred>`'s work over: fence `<pred>` so nothing drives it again, and record in the new session's own context that it continues `<pred>`. `--continues` and `--supersede` each require the other. See [Superseding a session](#superseding-a-session). These flags are among the [old forms](#old-forms) due to be removed once nothing runs them.

**Agent-session anchor:**
- `KOTO_ANCHOR` -- When this variable names an anchor (see [session anchor](#session-anchor)) other than the session being created, init writes a held-by link, `koto/links/held-by/<anchor>`, into the new session's context, unless it already holds one, and appends an `anchor_activity` event to that anchor. When the anchor reads closed by an observed close and its family has a later anchor (`<anchor>-s2` and so on), the session also gets a held-by link to that one, and the activity goes there. Activity is throttled: at most one event per tenth of the idle period (`retention.idle_period`, default `7d`, see [config](#config-keys-reference)), judged from the anchor's last event; a malformed value falls back to the default here and never fails the command. A variable that is unset, empty, or names no anchor does nothing and prints nothing. koto reads only `KOTO_ANCHOR`, never `KOTO_DISPATCHER_ANCHOR`. No other session is written. Under the cloud backend init also writes the session's holds pointer, and its JSON carries `pointer_owed` when the bucket didn't take it; for a session it attached to, only a warning says so (see [holds pointers](#holds-pointers)).

**Output (JSON):**

```json
{"name":"my-workflow","state":"assess"}
```

This creates a session directory at `~/.koto/sessions/<name>/` and writes a state file inside it. The state file starts with three lines: a header, a `workflow_initialized` event (seq 1), and an initial `transitioned` event (seq 2, from: null, to: the template's initial state).

Exits non-zero if a workflow with that name already exists or if the template is invalid.

Under the cloud backend, a name with no copy on this host is checked in the bucket before anything is created. When that check can't finish (the bucket doesn't answer in time, can't be reached, or answers with an error), `koto init` creates nothing and exits 3 with `code: "session_lookup_failed"` and `applied: false`, since the name may be in use; run it again once the bucket answers. `koto session start` checks the same way. See the [error code reference](../reference/error-codes.md#removal_unconfirmed-and-session_lookup_failed).

Every new session's header carries an **origin record**, `origin`: the session's execution anchor (the canonical directory its commands run in) and the identity of the session store that holds it (`kind`, `local` or `cloud`, and the canonical sessions directory `base`). Session names are machine-wide, so the record is what tells two same-named sessions from different worktrees or stores apart. The record's anchor never changes after it's written: it names where the session was created, and `koto session update --execution-dir` changes only the directory the session runs in. Sessions created before this field existed have none, and nothing backfills it. The machine that created the session is recorded on its `workflow_initialized` event, not in the header; see `machine.name` under [Config keys reference](#config-keys-reference) for where the name comes from.

#### Command environment

`koto init` also records the environment the session's gates and default actions will run with. It records `PATH` (with empty and relative entries dropped), `HOME` and `XDG_CONFIG_HOME` from its own process, plus koto's default list of variable names whose values are read live on each tick. Every command then runs as `/bin/sh -c` in a cleared environment holding those names' live values, the names the template declares in `pass_env:`, the three recorded values, and `KOTO_TICK_SESSION` and `KOTO_SESSIONS_BASE` (plus `KOTO_HOME` when it's set). Nothing else from your shell reaches it. A child, whether spawned by a batch, `koto init --parent` or `koto session start`, copies its parent's record, and records from its own process only when the parent has none yet. The default-action guide's [What a command's environment is](default-action-authoring.md#what-a-commands-environment-is) publishes the lists.

When recording drops a `PATH` entry, or leaves a value unset because it was relative or contained a token's or proxy URL's value, the response carries an `environment` report naming them:

```json
{"name":"my-workflow","state":"assess","environment":{"dropped_path_entries":["node_modules/.bin"],"unset":[]}}
```

No tick or other command changes the record on its own. If a tool moves off the recorded `PATH`, or you need different values, run `koto session update <name> --refresh-environment` from a shell that has them: it records that shell's values the way `koto init` does and keeps the session (see [session update](#session-update)). When a gate or action fails and a recorded value no longer exists, or the command wasn't found, the `koto next` response's `directive` opens with a note naming the gate or action, the missing values, and that remedy.

- `--legacy-environment` -- Run this session's commands with the caller's whole environment, plus `KOTO_TICK_SESSION`, as koto did before it recorded one. It's recorded in the session at creation, children copy it, and no later command can set or clear it, so it has no effect when `--attach-live` attaches to an existing session. It's refused with `--parent`, since a child takes its parent's record. **Temporary:** it will be removed in the next release, once the test harnesses of shirabe (a workflow skills plugin built on koto) have migrated off it. Declare what your commands need in the template's `pass_env:` instead.

A session created by an earlier koto has no record. Its first `koto next` adopts one from the ticking process, appends an `environment_adopted` event, and opens that response's `directive` with a one-time notice showing the recorded `PATH`, `HOME` and `XDG_CONFIG_HOME` and any dropped entries.

##### Overriding one tick's toolchain or build settings

Two `koto next` flags change the environment of the gates and actions one tick starts, and no other tick's. They don't change the record, and nothing else from the caller's shell gets through them:

- `--tick-env NAME=VALUE` (repeatable) sets one of `CARGO_BUILD_JOBS`, `CARGO_INCREMENTAL`, `RUSTUP_TOOLCHAIN`, `GOMAXPROCS`, `GOTOOLCHAIN`, `CARGO_TARGET_DIR` or `GOTMPDIR`. Any other name, a name given twice, or an argument without `=` is refused with `precondition_failed` (exit 2), and the message lists the names it accepts. A `RUSTUP_TOOLCHAIN` value with a `/` in it is refused, since rustup reads that as a toolchain directory; put the directory on `PATH` with `--tick-path` instead. `GOTOOLCHAIN` is checked the same way: it takes a toolchain name, such as `go1.24.1`, `go1.24.1+auto`, `local` or `auto`, and never a path. `GOMAXPROCS` takes a positive whole number, digits only, up to 2147483647, since Go ignores a value it can't read and runs one job per core. A refused value is never repeated in the message.

  `CARGO_TARGET_DIR` says where a Rust build puts its files, and `GOTMPDIR` where a Go build puts its temporary ones, so a host can keep them on another disk. Go's compiled packages stay in its own cache (`GOCACHE`), which this flag doesn't set. Each takes an absolute path to an existing directory that the user running the tick owns and can write to; a symbolic link to one is fine. koto refuses a path it recognizes as one of its own folders: the `sessions` folder, a session's folder or its template cache. It also refuses a path it recognizes as a process path, such as `/proc/self` or `/dev/fd`. Keep the directory outside koto's folders yourself. koto doesn't create the directory, and the message for a refused value says which of these it fails. A build reuses the compiled files it finds in `CARGO_TARGET_DIR`, so give each checkout its own.

  `GOMAXPROCS` is how to limit a Go suite's jobs: Go takes the default for its `-p` flag from it. `GOFLAGS` isn't accepted, though it could set `-p` too, because it can also make Go run other programs (`-toolexec`, `-exec`).
- `--tick-path DIR` puts `DIR` first on `PATH`. `DIR` must be an absolute, existing directory, outside the session's execution anchor, and under one of the roots listed in the user config file (`$KOTO_HOME/config.toml`, never a project file):

  ```toml
  [command_env]
  tick_path_roots = ["~/.rustup/toolchains"]
  ```

  The path is resolved first, so a `..` or a symbolic link that leaves a root is outside it. No roots are configured by default, and with none the flag is refused with a message naming `command_env.tick_path_roots`. `~/.rustup/toolchains` is only an example.

  The roots come from the config file the ticking process's `KOTO_HOME` names, and a `~/` root is expanded with that process's `HOME`. They keep a project-supplied file, or a mistyped directory, from putting something on `PATH`. They don't guard against the same user's own processes: a caller that can set `KOTO_HOME` or `HOME` can edit that config file too.

A refused flag starts no command and records no override. A name, a value or a root is refused before the session is read; a directory inside the execution anchor is refused once the tick knows the anchor, so a session from an earlier koto may already have recorded its anchor or environment by then. An accepted override is appended to the log as a `command_env_override` event (the state the tick started in, `path_prepend` as the resolved directory, and `vars` as given; the override applies to every state the tick passes through) before any command starts, and the response's `command_env_notice` field says what it applied. A background action the tick starts carries `tick_override: true` on its `background_started` event; a relaunch on a later tick without the flags gets the recorded environment. A session created with `--legacy-environment` applies the override on top of the caller's environment.

A tick without the flags runs its commands with exactly the recorded environment. When the caller's `PATH` differs from the recorded one, or the caller sets one of the `--tick-env` names above that neither the record nor the template's `pass_env:` passes, the response names them (names only, never values) in a `command_env_notice` field. A response with nothing to say has no such field, and the exit code is unchanged either way. The notice is part of the JSON, not a stderr line, so a caller that merges stderr into the output it parses still reads one JSON document.

#### Entry flags

A skill that enters the same session on every invocation passes these flags instead of reading the session first and deciding what to do. With any of them, or with `--vars-file`, one `koto init` call ends in one of four outcomes:

- a new session (`"outcome": "created"`);
- an attached live session (`"outcome": "attached"`), with its `rebind: true` variables re-applied;
- a fresh session replacing a finished one (`"outcome": "replaced"`);
- a refusal with a typed `code`, almost always exit 2, that changes nothing.

```bash
koto init <name> --template <path> --vars-file <file> [--attach-live] [--replace-terminal] [--koto-leg <request-id>:<leg>]
```

- `--vars-file <path>` reads the variables from a JSON list of `["KEY", "VALUE"]` string pairs, such as `[["TOPIC","t1"],["MERGE","true"]]`. A list rather than an object, so a repeated key survives to be refused as `duplicate_var`. Values pass the same checks as `--var`. The file must be a regular file of at most 64 KiB and not a symlink; anything else, including malformed JSON or a pair that isn't two strings, is refused with `invalid_vars_file`. It can't be combined with `--var`. With `--vars-file` or any entry flag, variables are validated before the name is looked up, so a bad value against an existing session is reported as the variable error, not "already exists".
- `--replace-terminal` replaces a session that is finished (in a terminal state, or cancelled) with a fresh one under the same name. The output carries the old session's `replaced_state` and `replaced_result`, its workflow result (`null` for a cancelled session that recorded none). What happens to the old run depends on the retention rule (see [session hierarchy](#session-hierarchy)):
  - **Released** (nothing in its hierarchy is alive and `retention.keep` has passed since the release instant): koto removes it, with its terminal descendants, as it always did. Removing the session removes its override log too.
  - **Kept** (anything else, including a run that only just finished): the old run moves aside instead, so whoever holds it can still read it. It is renamed `<name>_r<N>`, N the lowest value that leaves every name the move needs free, in the local store and, under the cloud backend, in the bucket. Its koto descendants (found by `parent_workflow`, whatever their names) move with it: one named `<name>.<rest>` or `<name>~<rest>` becomes `<name>_r<N>.<rest>` or `<name>_r<N>~<rest>`, and one with any other name keeps it. Each moved session's `parent_workflow` is re-pointed under the new name; the old run keeps its own. Logs, keys and links are not touched, and the new run starts with no children. The output gains `moved_to` (the old run's new name), `moved_reason` (why the rule keeps it) and `moved`, every rename as `{"from", "to"}`. A released run whose log is missing a piece no `koto next` has shown moves aside too, with `"moved_reason": "its log is missing a piece"` and a line on stderr naming the `koto next` that shows it (see [a log that ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line)). A retention setting that is malformed, or a store that can't be read, counts as kept, with a warning on stderr.
  - A descendant that is still running, waits to promote its result to a request leg, or can't be read refuses the replace with `replace_held_live`, exit 2, naming them under `live`; nothing changes. If any step of the move fails, koto moves everything back, restoring the original headers, and refuses with `replace_failed`, exit 1. Under the cloud backend the move copies each renamed session's objects to its new prefix, pushes every changed header, and deletes the old prefixes only after all of that succeeded; an old prefix it then can't empty is reported under `undeleted_remote_prefixes` with a warning, and the new run is still created.
  - A running session is refused with `session_live`, whatever the rule says.
  - A session an older koto closed as replaced by another run (its log holds a fence marked `replaced`) reads finished, but its name stays its replacement's to point back at, so a fresh run under it is refused with `session_replaced`, exit 2, carrying `replaced_by` and `newest`. Nothing is judged, moved or removed. Continue in the session `newest` names.
  - A finished session that holds what an open question depends on is refused rather than moved aside: one that raised an open question, holds the answer in effect for a question whose raiser is in the store, holds a pass-up that counts and that an open question's current addressee rests on, holds a person's answer that reads `verified` on this host, holds the only copy of a removed child's open item, or owes its parent a copy, or one whose decisions can't be read. The replace exits 2 with code `holds_question` and the same lists and `force_command` as [session cleanup](#session-cleanup) prints, and nothing is moved, removed or written. To replace it anyway, run `koto session cleanup <name> --force` and then the `init` again.
- `--attach-live` attaches to a running session instead of refusing the name. koto checks, in order, that the session was built from a template file with the same name as `--template` (`template_mismatch`, with `recorded` and `requested`); that its origin record equals this invocation's, meaning the same execution anchor (`--execution-dir` or the working directory) and the same session store, including the same bucket for the cloud store (`origin_mismatch`); and that every non-`rebind` variable passed explicitly equals the recorded value (`var_mismatch`, naming `var`, `recorded` and `requested`). Variables the caller doesn't pass aren't compared. An `origin_mismatch` for a session from another worktree or store names where it was started and where this invocation runs: use another session name, or run the command from the directory the session belongs to (against its own session store when only the store differs). A session with no origin record is refused with `origin_mismatch` and a message that says so: finish it with the koto version that started it, or use another session name. A session the local store started, attached once the host runs on the cloud backend, from the same anchor and over the same sessions directory, is the same session: koto uploads it whole to the bucket and records the cloud origin, so later attaches compare cloud to cloud. If the upload fails, the attach refuses with `persistence_error` (exit 3) and the record stays local. A session the cloud store started is still refused under the local backend. On acceptance every `rebind: true` variable is re-applied from this invocation (its value, else the declared default), recorded as one `variables_rebound` event, and the output lists the changes under `rebound`. A finished session is refused with `session_terminal`. `--intent` is not applied to an attached session. If the caller's `PATH`, `HOME` or `XDG_CONFIG_HOME` differs from the session's recorded values, the attach still succeeds: koto prints one warning on stderr and adds `environment_drift`, an array naming the differing variables (never their values), to the output. The session's commands keep running with the recorded values. A session with no record yet, or one created with `--legacy-environment`, isn't compared.
- With both `--attach-live` and `--replace-terminal`, a running session is attached, a finished one is replaced, and a missing one is created.
- `--koto-leg <request-id>:<leg>` attaches the created, attached or replacement session to a request leg in the same call, with every check `koto request attach` makes (see [request attach](#request-attach)). A value that doesn't match the request-id and leg-name grammars is a usage error. The output gains `leg`: `{"request_id", "leg", "written"}`. Once the leg is bound, the session gets a dispatched-by link naming the request's `requested_by`, as `--dispatched-by` would record it; a `requested_by` that a link can't name (one that fails the session-name rule, makes a key over 255 characters, or is the session itself) gets no link.

Without `--attach-live` or `--replace-terminal`, an existing session still gets the "already exists" message and exit 1. The three entry flags are rejected with `--from-stdin` and with `--parent` (`invalid_usage`, exit 2).

**Order of checks and writes.** Every check runs before anything is written: variables, then the existing session's template, origin and fixed variables, then the leg checks. Writes follow in a fixed order: create or replace the session, bind the leg, then re-apply the rebind variables, and last the dispatched-by links. So a refused invocation leaves the session and its variables as they were; a stale invocation that names an abandoned leg, or a leg another session holds, can't flip a rebind variable such as `MERGE`. If the leg bind loses a race after the checks passed, the invocation exits with the bind's error, removes a session it just created, and leaves an attached session's variables unchanged.

**Refusals recorded on the leg.** Under `--koto-leg`, every refusal is also written onto the named leg when that leg is open and unbound: it resolves with `result_source: refused`, status `failure`, and a payload `{"outcome": "refused", "reason", "var", "recorded", "requested"}`. `reason` is `invalid-var:<V>`, `duplicate-var:<V>`, `unknown-var:<V>`, `var-mismatch:<V>`, `template-mismatch`, `origin-mismatch`, or, for any other refusal, its error code in the same kebab form (`session-terminal`, `session-live`, `leg-abandoned`, `input-mismatch`, and so on). The other three keys are empty strings when they don't apply. A leg that is bound, resolved or abandoned, or a request that is closed or doesn't exist, gets nothing, and a refusal never binds the leg or writes a leg pointer. The exit code and the printed error are the same with and without `--koto-leg`.

```json
{"name":"scope-t1","state":"work","outcome":"attached","rebound":{"MERGE":"false"},"leg":{"request_id":"req-...","leg":"scope","written":true}}
```

#### Superseding a session

`--continues <pred> --supersede` takes a run over, so that only the new session goes on. The two flags go together: `koto init` refuses either one alone. They, `--carry` and `--expect-state` are [old forms](#old-forms), still accepted but due to be removed once nothing runs them.

```bash
koto init <succ> --template <path> --continues <pred> --supersede [--carry <prefix>]... [--expect-state <state>]
```

The command works in five steps, and the successor's session id is chosen before anything is written:

1. **Check.** koto reads `<pred>`'s log. If `<pred>` is already superseded by `<succ>`, this is a re-run: it writes the supersede marker if an earlier run stopped before writing it, and goes on to step 3. If it's superseded by another session, or `--expect-state` names a state `<pred>` isn't in, or the command would loop, it refuses with nothing written.
2. **Fence.** koto appends a `session_superseded` event to `<pred>`'s own log: `{"by", "by_session_id", "actor": {"claude_session", "host", "user"}, "at"}`, naming the successor by name and session id and recording who ran the command (`CLAUDE_CODE_SESSION_ID`, the host name, and `USER` or `LOGNAME`). Before the append koto takes `<pred>`'s context manifest lock, the one every context and decision write in `<pred>` takes, and reads the highest decision id `<pred>` holds under it. The append then takes the same per-append lock every write to that log takes, inside the manifest lock. koto waits for each lock at most 10 seconds. The log is checked again under the lock, so when two successors race for one predecessor the first append wins and the second is refused.

   Then koto writes the supersede marker, `koto/superseded-by`, in `<pred>`: `{"v": 1, "successor": {"name", "id"}, "actor", "time", "decisions_through"}`, naming `<succ>` by name and session id, with the fence's actor and time, and the highest decision id it read (12 digits) or `null` when `<pred>` held none. The marker is write-once: it's published create-only, sits outside the context manifest (so `koto context list` doesn't show it), and `koto context add` and `koto context remove` refuse it for every writer. A `<pred>` holding decision files koto can't read is refused `persistence_error` before the fence, since the marker couldn't say which decisions came before it. If the marker can't be written, the command exits 3 `persistence_error` before `<succ>` is created; running it again writes the marker and finishes. [`koto decisions chain`](#decisions-chain) reads it.
3. **Create.** koto creates `<succ>` with its continues relation, the context key `koto/links/continues/<pred>`, unless an earlier run of the same command already created it.
4. **Carry.** For each `--carry <prefix>` (repeatable), koto copies every context key of `<pred>` starting with `<prefix>` into `<succ>`. The match is a plain string prefix, as [`koto context list --prefix`](#context-list) matches it, so `--carry taken_legs` takes `taken_legs/a` and `taken_legs.idx` alike. A key `<succ>` already holds with the same value is skipped, keys under `koto/` are never carried, and reading `<pred>` for the carry logs no read in it. Each copied key is written with writer `koto` and logged as a `context_added` event in `<succ>`. Then koto writes `koto/superseded-carry-complete` in `<succ>`; a later run that finds it carries nothing.
5. **Ring.** koto rings `<pred>`'s wake file once, best-effort, so anything waiting on it looks again.

Nothing is created before the fence, so a refusal leaves both sessions as they were. Running the same command again finishes a run that was interrupted (a crash after the fence creates `<succ>` with the session id the fence recorded) or, when everything is done, changes nothing and reports `"outcome": "unchanged"`.

**Under the cloud backend.** `<pred>` may live under another workspace's bucket prefix, and `<succ>` lives under this directory's. Steps 1 and 2 work on the bucket's copy of `<pred>`, not on a local one: koto pulls `<pred>`'s state file from its prefix along with its ETag, checks that copy, lists `<pred>`'s decision objects under that prefix for the marker's `decisions_through`, and pushes it back with the fence appended as a PUT conditional on that ETag (`If-Match`), the conditional write every cloud state push makes. The supersede marker then goes up beside `<pred>`'s state object as a create-only PUT (`If-None-Match: *`); a marker already there is left alone. If the decision listing fails, the bucket refuses that push (`<pred>` moved since the pull), the push fails, or the bucket doesn't support conditional writes, the command exits 3 `fence_unavailable` with nothing written in either prefix; it never falls back to an unconditional write. When two successors race, the first push wins; the other's push is refused, it reads the winner's fence and refuses `superseded_by`. In step 4 koto reads `<pred>`'s context manifest from its prefix once, skips each key this host's copy of `<succ>` already holds with the hash the manifest gives it (the skip trusts only this host's store, never `<succ>`'s copy in the bucket), and reads the rest eight at a time, each read asked again on a transient failure and each value checked against its manifest hash. Each batch of eight is written into `<succ>` as it lands, and when every key is in, the marker is written last and everything goes up under this directory's prefix as one push. A carry that stops partway pushes the keys it wrote, without the marker, once and best-effort, and refuses `carry_incomplete`; running the same command again skips the keys it holds and reads only what's left.

What each prefix gets: under `<pred>`'s, its state file with the fence appended, the one conditional write, the supersede marker, and the back-reference a continues relation puts beside a predecessor; under `<succ>`'s, `<succ>` itself with its relation, the carried keys and the marker. So the host running the command needs write access to both prefixes. A host holding a copy of `<pred>` refuses writes to it once it pulls the fence: `koto context add` and every log append check the fence after their pull, and a push from a copy that predates the fence is refused `session_superseded` rather than reported as a conflict. A copy of `<pred>` on the host that ran the command takes the fence at once.

Names read from `<pred>`'s log or the bucket are checked before koto builds a path or key from them: a fence naming an invalid session refuses `invalid_fence` (exit 2), and a manifest naming an invalid key fails the carry as `carry_incomplete` with `failure` `invalid_source` (exit 3), before any key is read.

**Output (JSON):**

```json
{"name":"coord-2","state":"plan","outcome":"superseded","superseded":"coord-1","carried":9,"forward":"coord-2","marker":"written"}
```

`outcome` is `superseded` on the run that wrote the fence and `unchanged` on a re-run; `carried` counts the keys this run copied. `marker` is `written` when this run wrote the supersede marker, `present` when one was already there, and `unreadable` when one was there that koto can't read; an existing marker is never replaced. When `<pred>`'s log is missing a piece no `koto next` has shown, the output also has `tail_cut`, and `tail_cuts` when there are several, as [`koto next`](#next) prints them.

**After the fence.** koto refuses every attempt to drive `<pred>`: `koto next`, `koto context add` and `koto context remove`, `koto decisions record`, `koto overrides record`, `koto rewind`, `koto cancel`, and any other append to its log. The refusal has error code `session_superseded`, exits 2, writes nothing (a `koto context add` doesn't store the value either), and names the newest session in the chain, found by following each session's fence forward (up to 64 hops). It carries `superseded_by` (the direct successor), `newest` and the fence's `actor`. `koto next` prints it in its usual error shape:

```json
{"error":{"code":"session_superseded","message":"session 'coord-1' was superseded by 'coord-2' (session_superseded), so nothing was written; continue in 'coord-2'","details":[]},"superseded_by":"coord-2","newest":"coord-2","actor":{"host":"build-1","user":"dev"}}
```

Reads keep working: `koto context get`, `koto context exists`, `koto context list`, `koto status`, `koto workflows` and `koto session hierarchy` all answer for `<pred>` as before.

A run an older koto closed as replaced by another run carries the same fence, marked `replaced`, and is refused the same way, with the same code and fields; only the message changes, saying the session `was replaced by` its replacement where it would say `was superseded by`.

**Refusals.** Each prints `{"error", "command": "init", "code", ...}` on stdout. All write nothing, except where the table says so, or where the message says `<pred>` is fenced:

| Code | Exit | When |
|------|------|------|
| `superseded_by` | 2 | `<pred>` is already superseded by another session. The message reads `superseded_by=<other>`, and the body carries `superseded_by`, `newest` and `actor`. |
| `session_replaced` | 2 | `<pred>` was closed as replaced by an older koto: its log holds a fence marked `replaced`, whichever session it names, `<succ>` included. The run was closed, not continued, so no supersede takes it over. The body carries `replaced_by`, `newest` and `actor`. |
| `stale_state` | 2 | `--expect-state` names a state `<pred>` isn't in. The body carries `expected` and `actual`. |
| `self` | 2 | `<succ>` and `<pred>` are the same session. |
| `cycle` | 2 | `<succ>` exists and `<pred>` already descends from it, through continues relations or supersede fences. |
| `session_exists` | 2 | `<succ>` exists and no earlier run of this command opened it. When another command created `<succ>` while this one ran, `<pred>` is already fenced and its log names `<succ>`: the message says so, and the body carries `fenced`, the name of `<pred>`. The same holds when koto finds `<succ>` only after the fence, with another session id than `<pred>`'s log names. |
| `invalid_fence` | 2 | `<pred>`'s log already holds a fence naming a session or session id koto doesn't accept. |
| `invalid_usage` | 2 | `--supersede` with `--parent`, `--from-stdin`, `--attach-live`, `--replace-terminal` or `--koto-leg`, or a `--carry` prefix under `koto/`. `--carry` and `--expect-state` require `--supersede`, and `--continues` and `--supersede` each require the other. |
| `fence_unavailable` | 3 | `<pred>`'s context manifest or log stayed locked by another writer for 10 seconds, or, under the cloud backend, its decisions couldn't be listed, or the bucket refused or failed the fence's conditional push, can't write conditionally, or holds no copy of `<pred>`. Run the command again. |
| `persistence_error` | 3 | `<pred>`'s log or decision files can't be read, or the fence can't be written; nothing was written. Or the fence is in place but the supersede marker couldn't be written; `<succ>` wasn't created, and running the same command again writes the marker and finishes. |
| `carry_incomplete` | 1 or 3 | Cloud backend only: `<pred>` is fenced and `<succ>` exists, but the carry stopped before its marker reached the bucket. The body carries `superseded`, `name`, `failure`, `retryable`, `keys` (the keys `<pred>`'s manifest names for the carry), `held` (how many of them `<succ>` holds on this host, already held or written by this run), `remaining` (`keys` minus `held`) and `carried` (this run's writes). `failure` is `unreachable`, `timeout` or `throttled` (a bucket read failed), `push_failed` (every key and the marker are written, but the push failed), `denied` (a read was answered 401 or 403), `invalid_source` (`<pred>`'s manifest or a value in the bucket doesn't check out) or `write_failed` (a write into this host's copy of `<succ>` failed). The first four are retryable and exit 1; the rest exit 3. When the manifest itself couldn't be read or trusted, `keys`, `held` and `remaining` are left out and `carried` is 0. The `error` text names at most the key that stopped the carry, never the bucket's own error text. Run the same command again to finish the carry. |
| `start_copy_over_cap` | 3 | `<pred>` is fenced and `<succ>` exists, but the start-copy would take `<succ>`'s decision-copy area past its cap. The body carries `cap` and `entries`. |
| `start_copy_unrecorded` | 1 | `<pred>` is fenced and `<succ>` exists, but the start-copy didn't finish and couldn't be queued for retry on this host. The body carries `superseded`, `name` and `retryable`. Run the same command again to finish it. |

`<pred>` is also checked before anything is written: a name that fails the session-name rule or is the session's own, a name with no session, and an anchor or close record exit 2. Under the cloud backend a bucket that can't be read to look `<pred>` up exits 3.

### next

Returns the directive for the current state. This is the main agent-facing command -- it tells the agent what to do next, what evidence to submit, and whether any gates are blocking.

```bash
koto next <name> [--with-data @<file>] [--to <target>] [--no-cleanup]
```

**Positional argument:**
- `<name>` -- Workflow name.

**Optional flags:**
- `--with-data @<file>` -- Submit evidence as a JSON object read from `<file>` (or given inline; see below), validated against the state's `accepts` schema. On success, appends an `evidence_submitted` event and sets `advanced: true` in the response.
- `--to <target>` -- Directed transition to a named state. The target must be a valid transition from the current state. Appends a `directed_transition` event, then dispatches on the new state. Gates are skipped, except a non-overridable gate the edge to the target depends on; see [Directed transitions and non-overridable gates](#directed-transitions-and-non-overridable-gates).

The `--with-data` and `--to` flags are mutually exclusive. Passing both produces a `precondition_failed` error with exit code 2. The `--with-data` payload is capped at 1 MB.

**Agent-session anchor.** `koto next` reads `KOTO_ANCHOR` the way [init](#init) does: a held-by link to the named anchor in the ticked session when it has none, the same successor rule, and a throttled `anchor_activity` event in the anchor. A second tick under the same anchor adds no link; a tick under another anchor adds a second one. A nested tick writes nothing. `koto next` on an anchor or an anchor's close session is refused with `precondition_failed` (exit 2) and changes nothing.

**Questions.** When the session's run (the session and the predecessors it continues through `--continues --supersede`) raised a question with `koto decisions record --kind escalate`, and the question has an answer no decision in the run cites yet, the response carries a top-level `questions` array, one element per such question:

```json
"questions":[{"identity":"58eabc99-.../000000000001","session":"A","id":"000000000001","question":"q1","state":"answered","answer":{"session":"B","id":"000000000001","text":"SQLite","decider":{"kind":"session",...},"run_mode":{"source":"observed","value":"unknown"},"time":"2026-11-26T14:35:45.667Z"}}]
```

`identity` is the asking session's id and the question's decision id; `answer` is the entry [decisions answer](#decisions-answer) recorded. `raised_in`, `raised_in_this_home` and `raised_in_this_home_reason` say where the question was raised, as [decisions open](#decisions-open) describes. The array repeats on every call, a terminal workflow's included, until a decision in the run names the answer in its `basis` (`--basis B:<answer id>`), recorded after the answer. Reading it writes nothing, makes no network call and never blocks or changes the exit code. A response with nothing to report has no `questions` key. A recorded answer also rings the raiser's wake file, so a harness watching it with `koto request watch` knows to tick; the wake carries nothing, and this array is where the answer is read. While a question is still unanswered, its raiser's terminal tick keeps the session with reason `open_question` (below).

**A missing piece of the log.** When an unfinished last line was cut off the session's log, the next answer says so in a top-level `tail_cut`: `{"bytes": 57, "after_seq": 12}` is how much was cut and the `seq` of the last event before it. With more than one such cut, `tail_cut` is the newest and `tail_cuts` lists them all, oldest first. stderr says the same in one line per cut. Look whether the last command that wrote to the session before the cut did its work, and run it again if it didn't. The answer that shows the cut records that it did, so the next `koto next` no longer carries the field. A cancelled session's refusal carries it too, beside `error`, and so does whatever is printed in place of the answer when the tick's push fails or is refused: a `push_owed` or `session_conflict` object, or an error such as `session_migrated`. See [a log that ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line).

**Advisories.** A check that passes while printing `warning` findings doesn't block, but its warnings still reach you: the response carries a top-level `advisories` list with one entry per such check this call evaluated, as `{"state": ..., "gate": ..., "findings": [...]}` (`gate` is `__action__` for a default action), at most 100 findings in all; when that cap leaves warnings out, the response also carries `advisories_truncated: true` (absent otherwise). A response with none has no `advisories` key. `--to` and `koto status` never carry it. To say a warning is wrong, use [`koto disputes record`](#disputes-record).

#### Directed transitions and non-overridable gates

`--to` skips a state's gates, so it stays the way out of a stuck state, with one exception: a gate declared `overridable: false` that the edge to the target depends on is evaluated first. If its result doesn't satisfy that edge, `--to` exits 1 with `gate_blocked`, names the gate in the message and in `details`, and appends nothing. A `--to` that proceeds appends exactly the `directed_transition` event it always did.

An edge depends on a gate the way `koto next` would route it:

- An edge whose `when` clause reads `gates.<gate>.*` is checked against the gate's real output. An edge that routes on the gate failing stays open while it fails, and an edge that needs a particular output is refused while the gate produces a different one, even if the gate passed.
- An unconditional edge needs the gate to pass.
- In a state that has no `accepts` and doesn't route on gate output, every edge needs the gate to pass.
- Any other edge, such as an evidence-conditioned edge in a state with `accepts`, doesn't depend on the gate.

When several edges lead to the target, `--to` is refused only if every one is blocked. A gate that reads a `capture_stdout_as` value this run hasn't produced can't be evaluated, so `--to` refuses with `capture_unset`. Overridable gates are never evaluated on this path.

The `--with-data` value can be a file reference or inline JSON. Prefix a path with `@` to read the payload from disk. Prefer the file form: agents often run koto behind a prefix that strips a token (`env -u GH_TOKEN koto ...`), and some agent harnesses refuse a quoted JSON argument after that prefix because they can't tell what the command runs. The file gives them nothing quoted to misread, and koto reads the same JSON from it. It also suits batch task lists and any payload large enough to be awkward on the command line:

```bash
# Read from a file (preferred)
koto next coord --with-data @tasks.json

# Inline JSON, also accepted
koto next task-42 --with-data '{"decision":"proceed"}'
```

The 1 MB cap applies to both forms (file size is checked before reading). Use `@-` is **not** supported; only file paths are accepted after `@`.

- `--full` -- Include the `details` field in the response regardless of delivery state. By default, `details` is delivered when the workflow arrives at a state -- entering it from a different state, or being rewound into it -- and omitted on every later tick until it arrives again. Going around a loop it is already in is not an arrival: a self-transition, and a `--to` transition into the state the workflow already occupies, both repeat nothing. What decides it is whether the entry event that landed the workflow records a different source state -- so a tick that leaves a state, passes through another, and comes back within the same tick does deliver. This flag forces inclusion every time.
- `--no-cleanup` -- Keep the session after it reaches a terminal state. A terminal declared `failure: true` is always kept, and so is a session with a link or lineage, so the flag matters only for a lone session. Keeping a session changes nothing else about the tick: the result still reaches the parent and any bound request leg. The flag applies to the tick it's passed on: a kept lone success terminal ticked again without it is removed.

**What a terminal tick does with the session.** On the tick a session arrives at a terminal state, koto records the result on the session's own log, promotes it to a bound request leg, and writes the terminal-index entry. It no longer writes to a parent: a batch parent collects the result itself, appending its own `ChildCompleted` on its next advance (see [Child names and collection](#child-names-and-collection)). It does each once per arrival, whether or not the session is then kept; ticking a session already standing in a terminal writes nothing. A session that leaves its terminal (through `retry_failed`, `koto rewind`, or a `--to` from one terminal to another the template declares) and reaches one again is a new arrival.

Then koto decides whether to keep the session, and says so in the response's `retention` field. It checks, in this order:

| `retention` | When |
|---|---|
| `{"retained": true, "reason": "failure_terminal"}` | The terminal is declared `failure: true`. The session is always kept, flag or not, so the parent's `retry_failed`, `koto rewind`, `koto status` and `koto context get` still work on it. |
| `{"retained": true, "reason": "pinned", "kept_by_pin": true, "pin": {...}}` | The session holds a pin (see [session pin](#session-pin)), readable or not (`pin_unreadable`). Kept with or without `--no-cleanup`. A failure terminal that is also pinned reports `failure_terminal` with the pin beside it. Under the cloud backend the bucket's pin object counts, with `source: bucket`. |
| `{"retained": true, "reason": "open_question", "open_questions": ["<session id>/<decision id>"]}` | The session raised a question (`koto decisions record --kind escalate` with a typed recipient), an ask rather than an `action`, `check` or `review` need, that is still open: in effect, with no answer, settle or withdrawal that counts closing it (see [decisions answer](#decisions-answer)). Kept with or without `--no-cleanup`, with no expiry, until the question is closed, reversed or fenced; a question its raiser withdrew or settled keeps nothing. `open_questions` lists each open question's identity. |
| `{"retained": true, "reason": "person_answer", "answered_questions": ["<session id>/<decision id>"]}` | The session holds a person's answer (`koto decisions answer --by person:<handle>`) whose `reading` is `verified` on this host, as `koto decisions show` prints it. Kept with or without `--no-cleanup`, with no expiry, whether or not the question is still open or its raiser still in the store, until it is removed with `koto session cleanup <name> --force`: the answer is the precedent a later settle cites, and removing a replacing answer would make the one it replaced look current again. A session's answer, or a person's answer that reads remote here, keeps nothing this way. `answered_questions` lists the identities of the questions those answers answered. |
| `{"retained": true, "reason": "orphaned_copy", "orphaned_copies": [{"identity": "<session id>/<decision id>", "kind": "question", "child": "<name>"}]}` | The session holds the only copy of an undecided question or need (`kind` `question` or `need`) whose child has been removed. Kept with or without `--no-cleanup`, with no expiry, until each item is taken over with `koto decisions inherit`, closed with `koto decisions dismiss`, or answered by a person in an accepted copy. A copy whose child is still there keeps nothing. Copies that can't be read keep the session too, listed in `copies_unreadable`. |
| `{"retained": true, "reason": "owed_copy", "owed_copies": ["<session id>/<decision id>"], "copies_unchecked": true, "ensure_command": "koto session ensure <path>"}` | The session owes its parent copies of the decisions in `owed_copies`, or carries the mark saying its copies were never checked or one was refused by the session it was sent to (`copies_unchecked`); each field appears only when it applies. The tick tried each owed copy once more first. Kept with or without `--no-cleanup`, with no expiry, until `ensure_command` delivers them. The command is absent when the session records no directory. A session that also holds a removed child's item reads `orphaned_copy` and carries these fields beside `orphaned_copies`. |
| `{"retained": true, "reason": "bucket_unchecked", "bucket_unchecked": {"error"}}` | Under the cloud backend only: the session would have been removed, and the bucket couldn't be checked for a pin (`unreachable` or `unparseable`). |
| `{"retained": true, "reason": "hierarchy"}` | The session has a link or lineage: a link of its own (`koto/links/`), a `parent_workflow`, a `chain/parent`, or another session naming it through one of those, a link's session-id hint included. An answer or pass-up is an edge too: one the session holds aimed at another session's question, or one another session holds aimed at a question this session raised (matched by session id). Kept with or without `--no-cleanup`; `koto session prune` reclaims it once its hierarchy is released (see [session hierarchy](#session-hierarchy)). |
| `{"retained": true, "reason": "no_cleanup"}` | Any other terminal, ticked with `--no-cleanup`. |
| `{"retained": true, "reason": "tail_cut"}` | An unfinished line was cut off the session's log, and this answer is the first to show it, or the tick itself cut it off. The session stays so that whoever wrote that line can look. A later `koto next` without `--no-cleanup` that finds nothing new to show removes it. |
| `{"retained": false}` | Any other terminal, ticked without the flag. koto removes the session directory after the response. |

The `open_question` check reads the session's own decisions first, and scans the local store only when the session recorded a question; it never asks the bucket. A session that raised no question pays for reading and parsing its own decisions and nothing more. What counts as open is the same test [decisions open](#decisions-open) applies, so the tick and that read never disagree about a question. Only asks hold the tick: a question raised without a typed need is an ask, and an open `action`, `check` or `review` need leaves the tick as though it weren't there, though it still lists in the reads, still keeps its raiser from `koto session cleanup`, and still keeps a finished child in its parent's sweep. The `person_answer` check comes next and looks only at the session's own answers and this host's verified-answer notes, never the rest of the store or the bucket, since the raiser's presence doesn't matter. The `orphaned_copy` and `owed_copy` check comes after both. It reads the copies the session holds on this host, and nothing when it holds none, and the copies it owes, which only this host records. Unlike an open need of the session's own, a removed child's open need does hold the tick, since its copy is the only record left. Under the cloud backend copies are written to the bucket, so a tick about to remove the session asks the bucket for them last, and looks up each child this host doesn't hold once, at the workspace prefix its copy records.

The `hierarchy` check reads the local sessions directory in one pass that stops at the first session naming this one, and reads no retention setting, so a malformed setting never fails a tick and a lone session is removed as it always was. The pass reads each session's header line and each link body (at most 4 KiB apiece), because a link can name a session by the id it recorded rather than by its name, as it does once a re-run moves its peer aside; `koto session prune` counts that link, so the tick does too, and never removes what a prune would keep. Anything it can't read counts as an edge and keeps the session.

A parent with children always has an edge, so it is kept at its own terminal, and its children with it. The sweep that would have removed its terminal children removes nothing; the response lists them instead, beside `retention`, in `kept_children`:

```json
"kept_children": [
  {"name": "plan-7.task-1", "reason": "hierarchy",
   "detail": "kept with its hierarchy (its dispatched-by link names coord; its parent_workflow names plan-7); koto session prune removes it once the hierarchy is released"}
]
```

It walks the parent's koto descendants the way the sweep does, without going below a child that is still running, and appears only on a parent's terminal tick that keeps it for `hierarchy`, `pinned`, `open_question`, `person_answer`, `orphaned_copy` or `owed_copy` (one whose template has a batch hook or whose log holds a `ChildCompleted`) and has a terminal child. A finished pinned session that lineage no longer reaches is listed too, with `kept_by_pin` and its pin, when a log in the parent's tree records it or the parent link `koto init --parent` wrote into it names the parent or one of its lineage descendants; a parent whose log holds no `ChildCompleted` still lists those its children's links name. `detail` names the links and lineage that keep each child, so the listing says which sessions a later prune will wait on. A child that raised a question still open is kept for it, as a pinned child is, and keeps nothing above it: its entry reads `"reason": "open_question"`, carries `open_questions` with the identities, and its `detail` says it is kept until the question is answered, reversed or fenced. A child holding a person's verified answer is kept the same way, with `"reason": "person_answer"` and its `answered_questions`; its `detail` says it is kept until it is removed with `--force`. A child holding the only copy of a removed child's open item is kept too, with `"reason": "orphaned_copy"` and its `orphaned_copies`; its `detail` names each item and says it is kept until each is inherited or dismissed. A child that owes a copy is kept with `"reason": "owed_copy"`, its `owed_copies`, `copies_unchecked` and `ensure_command`, and a `detail` naming the command. A child whose log is missing a piece no `koto next` has shown yet is kept with `"reason": "tail_cut"`, and its `detail` is `kept: its log is missing a piece; koto next <child> shows where`.

`retained: false` is koto's intent for the tick. If the request store can't be written, koto keeps the session so the next tick can retry, and says so on stderr. The child's tick writes nothing to its parent, so a parent that can't be written doesn't hold the child; the parent collects the result on its own next advance.

A kept session stays until one of these removes it:

- it is retried or rewound and then, as a lone session, reaches a success terminal without `--no-cleanup`, and is removed on that tick;
- `koto init --attach-live --replace-terminal` replaces it, or its parent, once the retention rule releases their hierarchy; the replace removes the replaced session's terminal descendants first. It never removes a descendant that is still running, one with anything running under it, one it can't read, or one whose request leg still waits for its result. While the rule keeps the hierarchy, the replace moves the old run and its subtree aside instead, unless the old run holds what an open question depends on, which refuses the replace with `holds_question` (see [entry flags](#entry-flags));
- `koto workspace prune --root <root>` removes the members of a finished root's subtree that the retention rule releases (see [workspace prune](#workspace-prune));
- `koto session prune` removes finished sessions as a previewed set, keeping any whose hierarchy the retention rule keeps or that something else still needs (see [session prune](#session-prune));
- `koto session cleanup <name>` removes one session, and names any live member of its hierarchy the removal broke; a session holding what an open question depends on, or a person's verified answer, needs `--force` (see [session cleanup](#session-cleanup)).

A kept session costs its directory on disk, typically tens of kilobytes. A hierarchy stays until a prune finds it released past `retention.keep`; one holding an open question stays until the question is closed (answered, settled or withdrawn), reversed or fenced; one holding a person's verified answer stays until that session is removed with `koto session cleanup <name> --force`, so those accumulate on a host until someone removes them.

A kept session occupies its name: `koto init` on it is refused with a message naming `koto session cleanup`, and `koto init --attach-live --replace-terminal` replaces it or moves it aside, or refuses with `holds_question` when it holds what an open question depends on. `koto session cleanup` on a kept parent removes only that session and leaves its kept children naming a parent no session holds; they show in `koto workflows --orphaned` and are removed one at a time, or with the whole tree by pruning the finished root above them. Children moved aside by a `koto rewind` of their batch parent (renamed `<parent>~N.<task>`) are in the same position.

**Runtime variable substitution:**

Before running a `default_action` command, resolving its `working_dir`, evaluating a gate's `command`, `key`, `pattern` or `name_filter`, or serializing directives and details, `koto next` replaces two tokens: `{{SESSION_DIR}}` with the absolute path to the workflow's session directory, and `{{SESSION_NAME}}` with the name the session was created under. This lets templates reference session-local files, and address the session itself, without hard-coding either:

```markdown
## plan

Write an implementation plan to {{SESSION_DIR}}/plan.md.

**Gate**: cat {{SESSION_DIR}}/plan.md | head -1
```

`SESSION_DIR` and `SESSION_NAME` are reserved variable names and can't be overridden by template-defined variables.

A `context-matches` gate's `pattern` is a regex, so a value substituted into it is escaped and matches itself. Anchors, classes and quantifiers you write around a `{{KEY}}` still mean what they say -- what changes is that the value can no longer contribute regex syntax of its own. A session name may contain a dot, so `pattern: "^ready {{SESSION_NAME}}$"` against a session named `probe.one` matches `ready probe.one` and not `ready probeXone`.

A `children-complete` gate's `name_filter` resolves references in the plain form: it is a name prefix compared against child workflow names, not a shell word and not a regex. Scoping a gate to your own fan-out is what it is for -- children spawned as `{{SESSION_NAME}}.research.1` are matched by `name_filter: "{{SESSION_NAME}}.research."`.

A reference in any of these fields can still resolve to a value the gate cannot use, and the compiler cannot see that because the value does not exist yet. Three cases are reported as a gate error carrying the reason, rather than as a mismatch you would have to diagnose: a `key` that resolves to something the context store refuses; a `pattern` that resolves to an empty string, which would otherwise match every input and pass the gate on anything at all; and a `name_filter` that resolves to an empty string, which would not narrow the gate but remove the filter, so a gate written to watch one fan-out would silently watch every child. Declaring no `name_filter` is how you ask to watch every child, and is unaffected.

One field deliberately does not resolve a reference: a `default_action`'s `fallback`. It is spliced onto the failure response after substitution has run, so the prose reaches the agent as written -- and because a reference there would never resolve, the compiler now refuses one rather than letting it through in silence. Put the reference in the state's directive instead.

**Response variants:**

Every successful response is a JSON object with an `action` field and an `error` field set to `null`. The `action` value identifies the response type -- dispatch on it directly.

| Field | EvidenceRequired | GateBlocked | Integration | IntegrationUnavailable | Confirm | Terminal |
|-------|:---:|:---:|:---:|:---:|:---:|:---:|
| `action` | `"evidence_required"` | `"gate_blocked"` | `"integration"` | `"integration_unavailable"` | `"confirm"` | `"done"` |
| `state` | yes | yes | yes | yes | yes | yes |
| `directive` | yes | yes | yes | yes | yes | -- |
| `details` | optional | optional | optional | optional | optional | -- |
| `advanced` | yes | yes | yes | yes | yes | yes |
| `expects` | object | `null` | object or `null` | object or `null` | object or `null` | `null` |
| `blocking_conditions` | array | array | -- | -- | -- | -- |
| `action_output` | -- | -- | -- | -- | object | -- |
| `integration` | -- | -- | object | object | -- | -- |
| `unassigned_children` | array | array | array | array | array | array |
| `result` | -- | -- | -- | -- | -- | object |
| `retention` | -- | -- | -- | -- | -- | object |
| `error` | `null` | `null` | `null` | `null` | `null` | `null` |

"yes" = always present. "--" = absent from the JSON (not `null`, just missing). "object or `null`" = present as an object when the state has an `accepts` block, `null` otherwise. "optional" = present when the workflow arrives at the state (or when `--full` is passed), absent on every later tick until it arrives again and when the state has no details content. Use `koto status <name>` to retrieve `directive`/`details`/`expects` unconditionally regardless of delivery state -- see the `status` command below.

The `unassigned_children` array is present on every `NextResponse` variant (including Terminal `done` and Error) so coordinator-side consumers branch uniformly on the field rather than on the action label. Each element describes a child workflow waiting on agent dispatch with fields `child_session_id`, `role`, `template`, `inputs` (optional), `requested_by`, `created_at`, and `dispatch_epoch`. The discovery scan populates the list from headers under `~/.koto/sessions/*` whose request-store fields name the workflow being ticked as their `coordinator_of_record` and that have not yet been claimed; the list caps at `request_store.directive_batch_size` (default 50) per tick, with overflow surfaced on subsequent ticks.

The `advanced` field is a boolean indicating that at least one state transition occurred during this invocation. It's informational only -- dispatch on `action`, not on `advanced`.

**EvidenceRequired** -- the state expects the agent to do work and submit evidence:

```json
{
  "action": "evidence_required",
  "state": "review",
  "directive": "Review the code changes.",
  "advanced": false,
  "expects": {
    "event_type": "evidence_submitted",
    "fields": {
      "decision": {"type": "enum", "required": true, "values": ["proceed", "escalate"]}
    },
    "options": [
      {"target": "implement", "when": {"decision": "proceed"}}
    ]
  },
  "blocking_conditions": [],
  "error": null
}
```

The `expects.options` array is omitted when no transitions have `when` conditions. The `values` array on a field is omitted when empty.

The `blocking_conditions` array is always present on `evidence_required` responses. When gates fail on a state with an `accepts` block, the array is populated with the failing gates. Fix the conditions first, then call `koto next` again -- once gates pass, submit evidence normally. When no gates are blocking, the array is empty.

**GateBlocked** -- one or more command gates failed, timed out, or errored on a state without an `accepts` block:

```json
{
  "action": "gate_blocked",
  "state": "deploy",
  "directive": "Deploy to staging.",
  "advanced": false,
  "expects": null,
  "blocking_conditions": [
    {
      "name": "ci_check",
      "type": "command",
      "status": "failed",
      "agent_actionable": false,
      "output": {"exit_code": 1, "error": ""}
    }
  ],
  "error": null
}
```

Each entry in `blocking_conditions` includes structured gate output in the `output` field. The shape of `output` depends on the gate type -- see the [gate output schemas](#gate-output-schemas) in the custom skill authoring guide for details. Passing gates don't appear in the array.

`status` reflects the `GateOutcome`: `"failed"` (pass condition not met), `"timed_out"` (command exceeded its timeout), `"error"` (spawn or evaluation error).

**Why a check failed: `failure` and `attempts`.** The example above shows only the fields routing reads. A failed `command`, `context-exists` or `context-matches` gate, and a failed `default_action` (the `__action__` condition), also carry a `failure` object beside `output`, and a response with blocking conditions carries a top-level `attempts` object. Here's the second tick of a state whose lint gate prints two findings and exits 1 (the finding line in `captured.stdout` is shortened):

```json
{
  "action": "gate_blocked",
  "advanced": false,
  "attempts": {
    "rules": {
      "ruff": {
        "E501": {"session": 2, "visit": 2}
      }
    },
    "session": 2,
    "visit": 2
  },
  "blocking_conditions": [
    {
      "agent_actionable": true,
      "category": "corrective",
      "failure": {
        "captured": {
          "stderr": "",
          "stderr_truncated": false,
          "stdout": "::koto-finding::{\"rule_id\":\"E501\",...}\n::koto-finding::{\"rule_id\":\"W291\",...}\nFound 2 errors.\n",
          "stdout_truncated": false
        },
        "findings": [
          {
            "column": 89,
            "effect_landed": false,
            "level": "error",
            "line": 12,
            "message": "line too long (104 > 88)",
            "message_source": "check",
            "path": "app/views.py",
            "rule_id": "E501",
            "rule_ref": "https://docs.example.org/rules/E501"
          },
          {
            "effect_landed": false,
            "level": "warning",
            "line": 40,
            "message": "trailing whitespace",
            "message_source": "check",
            "path": "app/views.py",
            "rule_id": "W291"
          }
        ],
        "findings_truncated": false
      },
      "name": "ruff",
      "output": {"error": "", "exit_code": 1},
      "status": "failed",
      "type": "command"
    }
  ],
  "directive": "Fix the lint errors.",
  "error": null,
  "expects": null,
  "state": "lint",
  "unassigned_children": []
}
```

`output` is unchanged, so nothing in `failure` or `attempts` can be routed on or overridden, and a passing or evidence-only response has neither field. The field reference, the order an agent works through a failed check, and why `failure` is treated as data rather than instructions are in [Reading why a check failed](../../plugins/koto-skills/skills/koto-user/references/response-shapes.md#reading-why-a-check-failed); a check reports its own findings with the `::koto-finding::` line format in the [`default_action` authoring guide](default-action-authoring.md#reporting-findings).

**Integration / IntegrationUnavailable** -- the state declares an integration. When the runner is available, you get `"integration"` with the output. When unavailable, you get `"integration_unavailable"` with `available: false`:

```json
{
  "action": "integration_unavailable",
  "state": "delegate",
  "directive": "Run the integration.",
  "advanced": false,
  "expects": null,
  "integration": {"name": "code_review", "available": false},
  "error": null
}
```

**Confirm** -- a default action ran and needs review before the engine records its result:

```json
{
  "action": "confirm",
  "state": "context_injection",
  "directive": "Review the action output.",
  "advanced": false,
  "action_output": {
    "command": "extract-context.sh --issue 42",
    "exit_code": 0,
    "stdout": "...",
    "stderr": ""
  },
  "expects": {
    "event_type": "evidence_submitted",
    "fields": {
      "status": {"type": "enum", "required": true, "values": ["accepted", "rejected"]}
    }
  },
  "error": null
}
```

Review the `action_output` and submit evidence if the state accepts it.

**Terminal** -- the workflow has ended:

```json
{
  "action": "done",
  "state": "done",
  "advanced": true,
  "expects": null,
  "error": null
}
```

Terminal responses don't include `directive`, `details`, `blocking_conditions`, `action_output`, or `integration`.

**Dispatcher classification order:**

The dispatcher evaluates the current state in this order and returns the first match:

1. Terminal state -> `Terminal`
2. Any gate failed/timed_out/errored (no accepts block) -> `GateBlocked`
3. Integration declared -> `Integration` or `IntegrationUnavailable`
4. Accepts block exists -> `EvidenceRequired`
5. Gates failed but accepts block exists -> `EvidenceRequired` (with populated `blocking_conditions`)
6. Fallback -> `EvidenceRequired` with empty `expects` (auto-advance candidate)

**Error responses:**

All errors use a structured JSON format with `code`, `message`, and `details` fields:

```json
{"error": {"code": "<string>", "message": "<string>", "details": [...]}}
```

| Exit code | Error codes | Agent action |
|-----------|-------------|--------------|
| 1 | `gate_blocked`, `integration_unavailable`, `concurrent_access` | Retry after fixing or wait |
| 2 | `invalid_submission`, `precondition_failed`, `terminal_state`, `workflow_not_initialized` | Change your approach |
| 3 | `template_error`, `persistence_error` | Report to user |

`template_error` covers structural template problems: cycle detected, chain limit reached, ambiguous transition, dead-end state, unresolvable transition, unknown state. `persistence_error` covers disk I/O failures. `concurrent_access` means another koto command (a move or an import of the session) held the session's `tick.lock` for the whole of the tick's 30-second wait -- wait and retry. Ticks of one session share that lock, so two `koto next` calls never refuse each other with it.

### rewind

Rolls back the workflow to the previous state by appending a `rewound` event to the state file.

```bash
koto rewind <name>
```

**Output (JSON):**

```json
{"name":"my-workflow","state":"assess","children":[],"epoch":0}
```

The `rewound` event payload contains `from` (the current state) and `to` (the state being rewound to). Exits non-zero if the workflow is already at the initial state (only one state-changing event exists). Rewind is non-destructive -- it appends a new event rather than truncating history, so the full event log is preserved.

`epoch` is the workflow's epoch after the rewind: the number of its rewinds that left a state with `materialize_children`, so 0 for a workflow with no batch. Only such a rewind opens an epoch; after any other, the epoch, its children and their collected results stay current. The event's `opens_epoch` records which it was. A rewind renames no child. The earlier epoch's children keep their names and stay registered in the epoch they ran in; the next task submission spawns each task's new child at the first free name (`<parent>.<task>-2`, then `-3` after a second rewind). The `children-complete` gate and `koto workflows --children <parent>` read only the current epoch's children, and `koto workflows --children <parent> --epoch <N>` lists an earlier epoch's. `children` lists every session linked to the workflow, earlier epochs included. An older koto renamed a rewound batch's children aside to `<parent>~<N>.<task>` and reported `superseded_branch` and `children_relocated`; this koto reports neither.

### workflows

Lists all active workflows for the current repository.

```bash
koto workflows
```

**Output (JSON):**

```json
[{"name":"my-workflow","created_at":"2026-03-15T10:00:00Z","template_hash":"a1b2c3..."},{"name":"task-42","created_at":"2026-03-15T11:30:00Z","template_hash":"d4e5f6..."}]
```

Each object contains the workflow name, creation timestamp, and template hash read from the state file header. Returns an empty array `[]` when no workflows are found. Anchors and anchor close sessions (see [session anchor](#session-anchor)) are not workflows and never appear here; `koto session list` shows them.

### status

Read-only view of a workflow's current state metadata. No gates are evaluated, no actions run, and no state changes happen -- and, unlike every other command in this reference, it takes no lock on the session at all.

```bash
koto status <name>
```

**Output (JSON):**

```json
{"name":"my-workflow","current_state":"assess","state_title":"Assess the request","template_path":".koto/plan.template.json","template_hash":"a1b2c3...","is_terminal":false}
```

`state_title` is the readable name the session's template gives `current_state`, and `null` when it gives none. It's for display: every command takes the state's name. The other reads that carry `state_title` ([session list](#session-list) and [session workflows](#session-workflows)) follow the same rule. Titles come from the template the session was opened with, so a session opened before its template gained titles shows `null`.

When `is_terminal` is `false`, the response also carries the current state's `directive`, `details`, and `expects` -- the same content `koto next` would show for that state, substituted through the identical pipeline so the text matches byte-for-byte. This is the retrieval to reach for when an agent has lost track of a state's instructions: it always returns them in full, independent of whatever delivery state `koto next` is tracking (see the `--full` note above), and calling it appends nothing and records no delivery. `directive`/`details`/`expects` are absent together when `is_terminal` is `true`; `details` is also absent on its own when the current state declares no details content.

Every `koto next` response whose current state declares instructions carries a short pointer to `koto status` in its `directive`, regardless of whether that response happened to include `details` -- so an agent that has lost everything else still learns the command exists.

If the template read from disk no longer matches the hash recorded in the session header, the response gains a `template_hash_mismatch` key rather than failing:

```json
{"template_hash_mismatch":{"recorded":"a1b2c3...","actual":"d4e5f6..."}}
```

Under the cloud backend, when this machine doesn't have that file, `status` reads the copy in the bucket, which must match the hash -- see [Reading a session's template on another machine](cloud-sync-setup.md#reading-a-sessions-template-on-another-machine).

`koto next` fails closed on the same mismatch; `status` reports it instead, because this command is often the only recovery path left to an agent, and failing here would deny it exactly when it's needed most.

For batch parents and sessions bound to a request leg, `koto status` also carries additional fields -- see [Batch workflows](#batch-workflows) below.

**A replaced run.** A run an older koto closed as replaced by another run, whose log holds a fence marked `replaced`, carries `replaced_by`, naming the run that replaced it. When it stands cancelled, which the close makes it unless it had already finished, it also reads `"is_terminal": true` and `"status": "cancelled"`, the way a removed cancelled session's record reads, and has no `result`:

```json
{"name":"deploy","current_state":"implement","state_title":null,"template_path":".koto/deploy.template.json","template_hash":"a1b2c3...","is_terminal":true,"replaced_by":"deploy-r2","status":"cancelled","directive":"..."}
```

It still carries the `directive` and `expects` of the state it was cancelled in, though every write to it is refused, so nothing can act on them. A run that had finished before it was replaced keeps its terminal state and `result` and gains `replaced_by`. A kept cancelled run with no such fence reads as it always has, with `is_terminal` from its state and no `status`. Older koto releases read a replaced run in that kept-cancelled shape too, without `replaced_by`.

**A session koto removed.** koto removes a lone session at its success terminal (unless the tick passed `--no-cleanup`), and a replace of a released parent (`koto init --attach-live --replace-terminal`) removes its kept terminal children. Before either removal it writes a finished record, so `koto status` on that name still answers, exit 0:

```json
{"name":"deploy","current_state":"done","state_title":null,"is_terminal":true,"result":{"status":"success","summary":"completed at done"},"removed":true,"finished_at":"2026-10-11T23:44:36.123Z","session_id":"<session-id>","execution_dir":"/work/project"}
```

`current_state`, `state_title`, `is_terminal` and `result` mean what they mean for a kept terminal session, so the same run kept with `--no-cleanup` answers the same four. The record keeps the title, so it's still there once the template is gone; a record an older koto wrote has none, and `state_title` is `null`. The answer isn't a superset of a kept session's, though: with no session left to read, it has no `template_path`, `template_hash`, `batch` or `leg`. A child that had been cancelled before its parent removed it answers with its cancel state, a null `result` and `"status": "cancelled"`. A child another run replaced keeps `replaced_by` in its record and answers with it, so the name still says where the work went; the field is absent from records written before it existed, and from every record of a run that wasn't replaced. A result too large for the record (over 64 KiB) keeps its `status` and `summary`, and the answer carries `"result_truncated": true`. A session removed by a person (`koto session cleanup`, `koto cancel --cleanup`) leaves no record. When those verbs remove a session, they also delete a record a crash left beside it, written just before a removal that never happened. A session whose removal failed keeps no record either, since koto deletes it again. So a name that never existed, a name a person removed, and a name whose record was pruned all answer `not found`, exit 2. Creating a session under the name deletes its record. The record keeps the session's whole result, including any payload its terminal state's result map carries, in a file only the user can read (mode 0600), until the name is reused or `koto session prune` removes it.

### wait

Declared waits: what a stopped session is waiting for, and whether something is armed to wake it. A wait is two kinds of event on the session's own log, `wait_recorded` and `wait_ended`, so it travels with the session and an older koto skips them.

```bash
koto wait set <name> --items <json | @file> [--ended-by-host <program>]
koto wait clear <name>
koto wait show <name> [--format v1] [--dialog-text <text | @file>]
koto wait show --harness-session <id> [--format v1] [--dialog-text <text | @file>]
```

#### wait set

Records a wait. `--items` is a JSON array, inline or `@<file>`, of `{kind, <target fields>, signal?}` objects:

| `kind` | Target fields | Met when |
|--------|---------------|----------|
| `checks` | `ref` (a PR URL or a commit), `checks` (names) | koto can't see CI: always `"unknown"` |
| `session` | `sessions` (names) | every named session is terminal, or gone from the store |
| `need` | `needs` (identities your run raised) | every named need is closed |
| `event` | `event` (text, at most 200 characters) | koto can't tell: `"unknown"` |
| `time` | `at` (RFC 3339) | the time has passed |
| `task` | `task` (a harness background task id) | koto can't tell: `"unknown"` |
| `next-instruction` | none | koto can't tell: `"unknown"`; the owner's next instruction wakes the session |

A `signal` says what will wake the session: `{"kind":"task","id":...}`, `{"kind":"schedule"}` or `{"kind":"watcher","name":...}`. A wait holds at most 64 items. koto checks the shape (kinds, fields, no unknown field, control characters, no credentials in a `ref`), then that each named session exists and each named need is open and was raised by the session's run. Any failure exits 2 with `invalid_items` and writes nothing.

A wait in effect is ended first with `wait_ended{replaced}`. Under `KOTO_ANCHOR`, the record carries the harness session's id, and koto writes `koto/wait/pointer` on the root anchor and the flag file `<koto home>/waits/<id>` that the koto plugin's tool-call hook tests. A `session` item writes `koto/links/waited-by/<name>` on each named session; that session's terminal tick rings the waiter's wake file while the waiter's wait in effect still names it. Retention ignores those links: waiting on a session doesn't keep it.

**Declare last.** The plugin's tool-call hook ends the wait (`activity`) on the session's next tool call, unless that call is a single inert koto command (`koto wait`, `koto status`, `koto context get`/`exists`/`list`, the `koto decisions` and `koto session` reads) or the harness's question tool. A tool call made by a subagent doesn't end the wait either: the session that started it may be waiting for just that work. The hook knows such a call by the `agent_id` in the harness's payload and needs `jq` to look; without `jq` the call ends the wait. So an agent runs `koto wait set` as the last command before it stops, and as a command of its own: in `cd <dir> && koto wait set …` the hook doesn't see a koto command, and the wait can read `activity_hook: unseen`. A session's own koto writes (evidence, a transition, a context write outside `koto/`) end the wait too, with nothing extra written: the read derives the end from the log.

**A host program ending the wait itself.** A session that runs no koto hook, such as one a host program starts and resumes in a container, records `activity_hook: unseen`, which readers treat as "can't tell". When the program that starts and resumes the session takes over ending its wait, it records the wait from the host with `--ended-by-host <program>`. The record carries `activity_hook: host` and `ended_by: <program>`, and readers trust its `armed` and `blocking` as they do a `seen` wait's. In return the program must end the wait (`koto wait clear`, or a new `koto wait set`) before or as it sends the session back to work. The session's own koto writes still end it as `activity`. `<program>` is 1 to 64 ASCII letters, digits, `.`, `_` or `-` (else exit 2, `invalid_ended_by`). The flag is refused whenever `KOTO_ANCHOR` is set, exit 2 with `ended_by_host_under_anchor` and nothing written, because a session with its own hook records `seen` the normal way.

The program can only end the wait before turns it sends itself. If a person types into the session directly, the wait stays in effect until the program's next pass sees the session working and clears it, so a host wait can read armed while the session works, for up to that program's pass interval. The record doesn't carry the interval: koto can't check it, a reader trusts the wait the same way whatever it is, and the program's documentation is where its bound belongs. `ended_by` names the program, so a reader can say whose promise it trusted.

What a host program does never makes an open question non-blocking, neither its `clear` nor a new wait of its own that doesn't name the question: it ends its wait to send the session back to work, and that answers nothing. To take such a question back, the session itself runs `koto wait set` with a wait that doesn't name it. koto tells the two apart by the record, so a program that leaves out `--ended-by-host` counts as the session. And a `clear` counts as the act of whoever recorded the wait it ends.

**A wait recorded by a subagent.** When a subagent runs `koto wait set`, or a `koto next` that enters a state with a `wait:` marker, under its parent's `KOTO_ANCHOR`, the wait is recorded on the session it names with `activity_hook: unseen` and no harness session. The parent's own wait keeps its place under `--harness-session`. No tool call ends the subagent's wait, neither its own nor its parent's: a koto write to that session, a `clear` or a new `set` does. koto goes by the variable `KOTO_AGENT_ID`, which the plugin's hook sets on a call that starts with `koto`, and only where `jq` is installed. In `cd <dir> && koto wait set …`, or without `jq`, the variable is missing, and the wait takes the parent's place as one of the parent's own would.

#### wait clear

Ends the wait in effect with `wait_ended{cleared}` and removes its flag file. Open questions that the session's own wait named stop reading as `blocking`. That also works when the wait is over already, by a tool call for example: `clear` then writes the same event once more, only for the questions, and the read keeps the wait's first end. In every other case with no wait in effect it writes nothing. When a question reads blocking all the same, because of a host program's wait, one line on stderr names it and the `koto wait set` that takes it back. It exits 0 either way, on a finished session too.

#### wait show

Prints the read. `set` and `clear` print it too, after their write.

```json
{"v":1,"session":"work-x","armed":true,"reason":"task",
 "wait":{"id":"w-3f9a1c2b7d4e","source":"declared","recorded_at":"2026-12-17T20:40:00Z","harness_session":"h1",
         "activity_hook":"seen","items":[{"kind":"checks","ref":"https://github.com/o/r/pull/12","checks":["build"],
         "signal":{"kind":"task","id":"b7"},"met":"unknown"}],"ended_at":null,"ended_reason":null},
 "needs":[{"identity":"a1b2/000000000007","need_kind":"ask","blocking":false,"dialog_tag":"[need a1b2/000000000007]"}]}
```

`armed` and `reason` sit at the top level whether or not a wait exists. Armed reasons, in the order that breaks a tie: `koto` (an unmet `session` or `need` item koto will ring for), `task`, `schedule`, `watcher` (an unmet item with that signal; a `task` item counts as `task`), `owner` (a `next-instruction` item). Unarmed: `none-declared` (no wait in effect), `no-signal` (unmet items, nothing armed), `all-met`. `wait` is `null` only when nothing was ever recorded; after an end it stays, with `ended_at` and `ended_reason` (`replaced`, `cleared`, `transition`, `session-ended`, `activity`). `source` is `declared`, or `{"state": "<state>"}` for a template state's `wait:` marker. A `session` item whose session was cleaned up reads `met: true` with `note: "gone"`; one whose standing can't be read reads `"unknown"` and arms nothing.

`activity_hook` is `seen` when the hook stamped this harness session within the last 60 seconds of the record, `host` when a host program recorded the wait with `--ended-by-host`, else `unseen`. A `host` wait also carries `ended_by`, the program's name; no other wait has the field. A reader trusts `armed` and every `blocking` on a `seen` or `host` wait, and treats an `unseen` wait, or any value it doesn't know, as "can't tell".

`needs` lists the open typed needs the session's run raised, each with its `dialog_tag` and with `blocking`. A need is blocking from the wait that names it in a `need` item until it's answered or withdrawn, or until the session takes that back. The wait's end doesn't take it back: after the next tool call a need can read `blocking: true` beside a wait that ended as `activity`. So `armed` says whether the session is stopped now, and `blocking` whether a question still holds its work up. These take it back:

- a new wait the session itself declares without the need;
- `koto wait clear` on a wait of the session's own, unless a host program's wait named the need too;
- leaving the state whose `wait:` marker named it, for that marker's naming only.

While the workflow stays in a state with a `wait:` marker, each `koto next` that records the state's wait again adds what the marker names then, and drops nothing it named before. So a `clear` in such a state, or a `set` without the need, holds only until the next `koto next` that stays there and records the state's wait: if the marker still names the need, it reads blocking again.

A run that continues an earlier session can read `"wait": null` beside `"blocking": true`. This session hasn't recorded a wait yet, and the mark comes from one an earlier session of the run recorded. Take the need as blocking: it was named and nobody has taken that back. `koto wait clear` on the newest session does that.

When a wait newly makes needs blocking, `koto wait set` and `koto next` say so in one line on stderr, with the way to take it back.

If koto can't tell whether an open need is blocking, because it can't read a wait event or an earlier log of the run, the read refuses with `store_unreadable` until the session declares its wait again. A wait event it can't read may have named any need, so that covers a need raised after it too. An earlier member of the run that isn't on this machine at all is no part of the run here, so its needs aren't listed.

- `--harness-session <id>` reads the wait the harness session with that id recorded last, through the pointer on `anchor-<id>`. A root anchor with no pointer reads `none-declared` with `session: null`.
- `--dialog-text <text | @file>` adds `dialog_need`: the identity of the first blocking need whose `dialog_tag` the text carries, else `null`. The text is capped at 64 KiB (over it: exit 2, `invalid_dialog_text`), searched only for the tags, and neither stored nor printed.

The read stays at `"v": 1` with host waits: `host` is a new value of `activity_hook` and `ended_by` a new field that appears only beside it, so a reader that trusts only the values it knows (`seen`) stays correct, and a log with no host wait reads exactly as before.

A read that can't answer prints `{"v":1,"error":{"code":"<code>","message":"..."}}` and exits non-zero: `unknown_session` or `no_anchor` (1), `store_unreadable` (3). A `set` or `clear` that couldn't append exits 3 with `write_failed`. When the append landed and only the read after it failed, `set` and `clear` exit 0 and print `{"v":1,"written":"recorded"|"ended","error":{"code":"store_unreadable","message":"..."}}`. A reader treats any error object, any non-zero exit and any `v` it doesn't know as "can't tell".

The read is `koto_session_reader::waits::read`, so a program that links the reader crate computes the same answer from the log.

### session

The `session` subcommand group provides direct access to session directories. These are useful for skills that need to read or write session-local artifacts, and for manual cleanup during development.

#### session dir

Prints the absolute path to a session's directory. This is the primary way skills discover where to store artifacts.

```bash
koto session dir <name>
```

**Output (plain text):**

```
/home/user/.koto/sessions/my-workflow
```

The path is printed even if the directory doesn't exist yet (no I/O validation). This lets callers check the path before or after `koto init`.

With no name, it prints the koto root instead: `KOTO_HOME` when it's set, otherwise `~/.koto`. It reads no config and writes nothing, so a test harness can run it first and refuse to go on unless the root is under its scratch directory. The root doesn't cover a `KOTO_SESSIONS_BASE` set elsewhere, so a harness that checks the root should also unset that variable or check it.

```bash
koto session dir
```

#### session new-home-id

Gives a koto home a new id when the one it has was copied along from another machine or its file is damaged. See [The koto home's id](#the-koto-homes-id).

```bash
koto session new-home-id [--replace]
```

```json
{"old_home_id": "5f0c...", "home_id": "a91e..."}
```

`old_home_id` is `null` when the old file couldn't be read. Questions already raised keep the id they were raised with, and so do the lines already in a session's log. A person's answer to a session that took its last step before then is refused with `session_elsewhere` until one `koto next <session>` here adds a step.

This command is for a person who knows the home was copied, or that its machine's identifier changed; koto never runs it. Run it on the copy, not on the original. Don't run it on a koto home that two machines share: each would then see the other's id as a copy.

`new-home-id` changes only the home's id. It doesn't make a copied home independent of the one it came from. For an independent home, start with an empty one.

Without `--replace` it changes nothing and exits 2 with `new_home_id_not_needed` when the id file is in order, so running it twice does no harm. That is so when `home_id_state` is `ok` or `no_system_identifier`, and when it is `unreadable` only because the system gives no identifier at the moment. It refuses in the same way when koto can't open the file, which may hold a good id.

`--replace` replaces the id in those cases too. It's for a copy koto can't notice, such as one made on the same machine. Use it only on the copy, never on the original: the original's own questions would then read as raised in another home.

At `none` the command refuses the same way, with the option too. The next `koto init`, `koto next`, `koto rewind` or `koto session import` in the home makes its id, and so does the next question raised there.

#### session list

Lists all sessions for the current repository as a JSON array.

```bash
koto session list
```

**Output (JSON):**

```json
[
  {
    "id": "my-workflow",
    "created_at": "2026-03-15T10:00:00Z",
    "template_hash": "a1b2c3..."
  },
  {
    "id": "task-42",
    "created_at": "2026-03-15T11:30:00Z",
    "template_hash": "d4e5f6..."
  }
]
```

Each object contains the session id (same as the workflow name), creation timestamp, and template hash read from the state file header. Returns an empty array `[]` when no sessions exist. Directories without a valid state file are skipped.

The listing reads the first line of every session's state file and checks every recorded template directory, so its time grows with the number of sessions in the store. With the files in the page cache that's a fraction of a second for a couple of thousand sessions; on a cold first call, when every state file has to come off the disk, it can wait tens of seconds. Finished sessions stay in the store until they are pruned: `koto session prune --older-than 30d` previews the finished sessions it would remove, and the same command with `--apply` removes them, which shortens every walk of the store, this one included.

Each row also carries `template_source_status`, describing whether the directory the session's template was loaded from (at `koto init` time) still resolves on this machine: `{"path": "...", "exists": true|false, "machine_id": "..."}`, or `null` when the session recorded no `template_source_dir` (or, under a cloud backend, when the row is a remote-only placeholder that has not been synced locally yet). When `exists` is `false`, the object gains a `note` field explaining the staleness. The wording is backend-aware: a local session gets a direct note ("template source directory no longer exists"), while a cloud-backed session gets a softened note, since the directory may simply be missing because the session came from another host: `koto session import` keeps the template directory the source host recorded (see "Moving a session to another host" in `docs/guides/cloud-sync-setup.md`).

Every row also carries `execution_dir`, the directory the session's ticks run in, and `session_id`, both from the session's header. Either is `null` when the header doesn't record it, and both are `null` on a remote-only placeholder row.

A row for a session koto keeps for its own bookkeeping also carries `kind`: `anchor` for an agent session's anchor and `anchor-close` for an anchor's close session (see [session anchor](#session-anchor)). Ordinary sessions have no `kind`.

A session on this machine whose directory or header can't be read has no row. Each one gets a line on stderr, `warning: the directory of session <name> can't be read, so it isn't listed` (or `the header of`), and the rest are still listed. `koto workflows` warns the same way. Under the cloud backend, one that has a copy in the bucket is listed from there, with no line.

**Optional flags:**
- `--state` -- Add where each session stands: `state` (the current state's name), `state_title` (the readable name its template gives that state, or `null`), `status` (`running`, `terminal`, `cancelled` or `unreadable`), `failure` (`true` for a terminal declared `failure: true`) and `finished_at` (the time of the last event in its log, which for a finished session is when it finished). This reads every session's log, where the plain listing reads only headers. A session is `cancelled` when its log records a cancellation that no later transition or rewind follows, and `unreadable` when its log or template can't be read; `state` and `state_title` are `null` for an unreadable session. All five are `null` on a remote-only placeholder row.
- `--execution-dir <dir>` -- List only the sessions whose execution directory is `<dir>` or lies under it, compared by whole path components: `/work/a` matches `/work/a` and `/work/a/b`, not `/work/ab`. `<dir>` is resolved (symlinks included) when it exists on this machine and compared as given otherwise, and a trailing slash makes no difference; `/` matches every session that records an execution directory, and a session that records none matches no filter. Implies `--state`, and the output becomes an object:

```json
{
  "sessions": [
    {
      "id": "issue_42",
      "created_at": "2026-10-11T23:44:36.123Z",
      "template_hash": "a1b2c3...",
      "parent_workflow": null,
      "template_source_status": null,
      "execution_dir": "/work/repo",
      "session_id": "<session-id>",
      "state": "done",
      "state_title": null,
      "status": "terminal",
      "failure": false,
      "finished_at": "2026-10-11T23:50:02.410Z"
    }
  ],
  "excluded_remote_only": 0
}
```

`excluded_remote_only` counts the cloud backend's remote-only placeholder rows the filter left out: they have no header on this machine, so their execution directory isn't known. A teardown that wants the sessions a piece of work left runs `koto session list --execution-dir <its directory>` and reads `status` to tell the finished ones from the running ones.
- `--steps` -- With `--execution-dir` only (exit 2 otherwise). Adds `steps` to each row that isn't an anchor or an anchor close session: every state the session entered, oldest first, with the time it entered each one. It reads the same logs `--state` reads, from the same store, and writes nothing.

```json
"steps": {
  "complete": true,
  "entries": [
    {"state": "plan", "state_title": "Write the plan", "entered_at": "2026-12-13T14:00:01.123Z"},
    {"state": "implement", "state_title": null, "entered_at": "2026-12-13T14:05:40.002Z"},
    {"state": "plan", "state_title": "Write the plan", "entered_at": "2026-12-13T14:20:11.917Z"}
  ]
}
```

Each `transitioned`, `directed_transition` and `rewound` event in the log is one entry: the initial state through the transition `koto init` writes, and a state entered again by a loop or a rewind once more each time. `entered_at` is that event's timestamp as the log records it, the same form as `finished_at`; evidence, context writes and gate checks never add an entry or move a time. On a readable session the last entry is the row's `state`. `state_title` is the title the session's template gives that state; it's `null` when the template gives none, no longer has the state, or can't be read.

`complete` is `false` when part of the log can't be read, with `reason` naming where the read stopped, and `entries` holds what was read before it, which may be nothing: `truncated_tail` for a final line cut short (the row is still read, as `--state` always has), `malformed_event` for a line before the last that isn't an event, and `sequence_gap` for an event out of sequence (both of which leave the row `unreadable`, as before). A session whose log can't be read at all is `unreadable` with `"steps": {"complete": false, "reason": "unreadable", "entries": []}`. `reason` is absent when `complete` is `true`.

Under `--steps` a refusal prints nothing on stdout and one JSON object, `{"error": "...", "command": "session list"}`, on stderr: exit 2 for a usage error, 3 when the store can't be opened (a user or project config that doesn't parse, say). Without `--steps` the listing's errors are unchanged.

#### A log that ends in an unfinished line

A koto that is killed while it writes an event, or a disk that fills up, can leave the last line of a session's log unfinished. No event can follow such a line, so the next command that writes one to the session cuts the line off first, on either backend, and puts a `log_tail_cut` event in its place. The event's `bytes` says how much was cut and `after_seq` which event came before it. stderr says it too:

```
warning: <path of the log> ended in an unfinished line: 57 bytes after the event with seq 12 were cut off, and a log_tail_cut event says so in their place
```

koto doesn't print or keep what the line held. The command that was writing it may not have done its work, so look, and run it again if it didn't. A command whose own write fails takes back what it wrote and leaves no such event. A second warning, that the log's folder couldn't be synced to the disk, means the cut stands, but a power loss soon after could bring back the log from before it. The warning says nothing about the command's own write, which comes after it: when the command succeeded, that write is there too, so don't run the command again for the warning.

Until a `koto next` on the session has shown the cut (`tail_cut` in its answer), the session stays: a last tick, a parent's sweep and every prune keep it, [`koto session needed`](#session-needed) keeps its directory, and `koto init --replace-terminal` moves it aside. A `koto next` that fails before it gets to its answer names the cut on stderr, and in `tail_cut` too when a push stopped it, and the session stays; if every one fails that way, `koto session cleanup` releases it. [`koto session cleanup`](#session-cleanup) and `koto cancel --cleanup` remove it all the same, with a warning, and so does a batch tick that puts a skip marker in the place of a running child: a task that child waits on failed or was skipped, so it isn't to go on, and keeping it would hold up the tasks behind it. When another session takes over, by `koto init --supersede` or `koto session replace --restart`, that command's answer carries `tail_cut`; after a `koto session replace` without `--restart`, the successor's own first `koto next` shows it. An anchor, its close session and a session imported elsewhere aren't kept for this, since no `koto next` runs on them.

Commands that only read leave the line as it is and answer from the events before it. [`koto session list --steps`](#session-list) then says `truncated_tail`, and so does the `stop` of [`koto session workflows`](#session-workflows). Most other commands that print a state, such as `koto status` and `koto session list --state`, warn on stderr. `koto workflows` without `--children`, a plain `koto session list` and most of the decision listings, such as `koto decisions raised` and `koto decisions history`, say nothing: none of them prints a session's state. A `koto session replace` refuses such a log with `replace_unreadable` and names the flush that cuts the line off. Under the cloud backend it goes by the bucket's copy instead: an unfinished line that is only on this host is neither refused nor named.

To have the line cut off without writing anything else, run:

```bash
koto session flush <name>
```

It prints `{"name": "review", "flushed": false, "tail_cut": {"bytes": 57, "after_seq": 12}}` under the local backend. Under the cloud backend it asks the bucket for a longer copy first, cuts only when there is none, and pushes the result, with `"flushed": true`; see [An unfinished last line](cloud-sync-setup.md#an-unfinished-last-line). When a flush fails, it has cut nothing unless its answer has `tail_cut`. With something owed to the bucket, a flush that can't cut the line on this host exits 3 with `push_owed` and `reason: concurrent_access` or `local_failure`; see [the error reference](../reference/error-codes.md#push_owed-and-session_conflict).

Only an unfinished line is cut. A last line that is finished but can't be read stays, and every command that writes to the session refuses: report the session and the error.

#### session needed

Answers whether any workflow session still needs a directory, for a tool deciding whether it may remove it (a workspace manager reclaiming an instance or a worktree, say).

```bash
koto session needed [--owner-ended] <path>
```

The path is needed while a workflow session anchored at it or under it is running and no later member of its lineage is anchored outside it. A session's anchor is its execution directory, matched the way [session list](#session-list) matches `--execution-dir`: by whole path components, after resolving symlinks, so `/a/repo-2` is not under `/a/repo`, and a symlinked spelling of the path gives the same answer. A session anchored above the path doesn't count. The lineage is the continues relation (see [Continuing a session](#continuing-a-session)): the sessions continuing a session, the ones continuing those, and so on. A later member anchored outside the path releases it whatever that member's own state, so a run taken over in another directory, or one that went on to finish there, stops holding its old directory; a later member with no recorded execution directory releases nothing. A copy `koto session import` made of a session is a later member too, so a run imported into another workspace releases its old path once the copy is anchored outside it. A terminal or cancelled session doesn't need a path for its run, only for a question or need that is still open, or for a missing piece of its log nobody was shown (both below). Anchors and their close sessions aren't workflows and don't count.

| Exit | Meaning | Output |
|------|---------|--------|
| 0 | Not needed | `not needed` on stdout |
| 1 | Needed | One line on stdout naming the session whose name sorts first and why, with the count of sessions that need the path when there is more than one: `needed (3 sessions): session v1 has an unfinished run; release it with koto cancel v1` |
| 2 | Can't decide | One line on stderr saying why: the path can't be resolved, the sessions directory can't be listed, a session's header or its whole directory can't be read, so where it is anchored is unknown (`can't decide: session v1's directory can't be read, so where it is anchored is unknown`), the decisions of any session can't be read, so whom it asked is unknown (`can't decide: session v1's decisions can't be read; make its ctx/koto readable or restore it: ...`), a decision of a session under the path, or of one that may hold records about its questions, can't be read (`can't decide: decision 000000000003 of session v1 can't be read or fixed by koto: ...`), or, under the cloud backend, the bucket couldn't be asked whether a session under the path holds a removed child's open question or need: `can't decide: 3 of 41 sessions' bucket copies weren't checked (the 3500 ms limit was reached); session v1: no answer before the limit` |

Each line is at most 200 bytes. What can't be judged keeps the path: a session under it whose log or template can't be read (`is unreadable`), a running one whose continues relation can't be read, and, under the cloud backend, a running one whose later members the bucket can't answer for (`its successors in the bucket can't be checked`), are needed and named. A session whose header or directory can't be read gives exit 2 unless another session already needs the path.

A session whose log is missing a piece keeps the path as well, finished or cancelled ones included, and with `--owner-ended` too: `needed: session v1 has a log that is missing a piece; koto next v1 shows where`. That holds while the log ends in an unfinished line, and after such a line was cut off until a `koto next` on the session has shown it (see [a log that ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line)). A superseded or replaced session keeps nothing for this, since its successor shows it. Under the cloud backend neither does one that was imported into another workspace, where `koto next` refuses it: the import's marker in the bucket frees the path, unless the marker can't be read or the bucket doesn't answer. A run that was only continued elsewhere keeps it. An older koto doesn't know the event a cut leaves and can answer `not needed` beside it.

A question or need that is still open keeps the path too, whatever the state of the session under the path that raised it, that it was first addressed to, or that it was passed up or carried to since: `needed: session v1 has undecided question <session id>/<decision id> for v0`. It doesn't matter who dispatched the session that raised it. When another run took over the session a question waits on from another directory (`koto init --continues <session> --supersede`), the question keeps the old directory and not the new one, until [koto#1267](https://github.com/tsukumogami/koto/issues/1267) is fixed. An answer that counts, from the session the question waits on, one standing for it, or a person, releases it wherever on this machine it was recorded and however often the question was passed up, unless the session recording it had been superseded by then. `needed` reads each session holding records about the question, and each holding records about any other decision of a session that recorded something about it. If one of those or a session under the path is damaged, or one that keeps copies of others' records is, or a replace of one stopped halfway, a question that looks answered may not be, so `needed` can't decide and exits 2. A question that still looks open keeps the path either way.

Whether an answer, a pass-up or a carry counts depends on other sessions too: the runs the sessions concerned continue, the sessions above them, and which run took over an anchor. When a question looks answered, `needed` checks that the logs, links and supersede markers it relied on for this can be read, along with the close record of an anchor that may have been taken over, the templates of the runs it held, the note of the answers verified on this host and this host's id. For a question with an attested answer it checks the question's packet, this machine's signing key and its list of trusted machines too. An attested answer can only be checked beside the question it answers. When a question looks answered, but `needed` had to pass over an answer signed by this machine or one it trusts because no session here holds the question that answer is to, it exits 2, whatever the passed-over answer would have changed: `can't decide: question <session id>/<decision id> isn't here, so whether a signed answer to it counts isn't known`. For the copy of a child's question it looks only in the session that asked, not in one holding that session's records under another name, and the line says `isn't here under its own session's name` in place of `isn't here`. Once every copied question there that looks answered was dismissed or inherited, there is no such line. If the session that asked is still here without the question, the line says instead that its record of a question can't be read, and that line stays after a dismissal too. A file that was never made is no trouble: a host without a key or a list has nothing to read there. If one of them is there and can't be read, it exits 2 with a line such as `can't decide: session v1's links can't be read, so who may close question <session id>/<decision id> isn't known`. For a file of the koto home the line starts with `this koto home's`, as in `this koto home's list of trusted machines can't be read`. A broken session that none of this rests on changes nothing, with these exceptions. An earlier member of a run that a session under the path continues, finished or not, may have asked something that is still open, so its log, `continues` links, supersede marker and decision records have to be readable whether or not any question is known. A session whose header or directory can't be read may be anchored anywhere, as said above. One whose decision records can't be read may have asked anybody, or passed a question on to anybody, so a single such session holds up every directory with a session under it that nothing else keeps, until its records can be read again. A single record koto refuses counts this way too, unless what it says can be relied on and it names no session under the path. It can't be relied on when it isn't whole JSON, is over the size limit, has a format version this koto doesn't know, gives no kind, gives an id other than its file name, or should name somebody and doesn't, or when its file name isn't a decision id. A pass-up or a carry to a session under the path counts this way too when the session that raised the question is here without it, or holds it where koto can't take it as its own because its log is gone or gives another id. A session that `koto session replace` sealed is passed over only as far as a successor here holds the same records. Any other record of its is read like any other session's: one its successor lost, or all of them once no successor is here any more. A question its successor lost keeps the successor's directory too, until something closes it. When the sealed session's record was left unfinished, or the successor has another name (`--as`) and is gone, a question that rests on the sealed session's records and looks answered leaves the answer undecided. When the directory asked about is the sealed session's own, `needed` can't decide. A session whose `ctx/koto` is a link, or whose `ctx` is a link to nothing, counts as one whose records can't be read until the link is repaired. One that keeps copies of others' records, or whose list of the sessions its records are about can't be read, may hold a record about any question. And every session's links say which anchor it ran under, so when the question turns on whether an anchor was taken over, one session on this host whose links can't be read is enough for exit 2.

A file that is gone leaves nothing to notice, and `needed` can then answer `not needed` while the question is open. That goes for a session's log too: only the log says which directory the session ran in, so without it the session's own open question no longer keeps that directory ([koto#1269](https://github.com/tsukumogami/koto/issues/1269)). It still keeps the directory of the session it waits on, as long as that session's own log is there. The same holds for a whole session: once the session that raised a question isn't on this machine any more, the question no longer keeps the directory of the session it waits on, though it may still be open where that session is now. When a run continues a replaced session and the successor is removed, the run's directory isn't kept by a question that only the sealed session still holds ([koto#1284](https://github.com/tsukumogami/koto/issues/1284)). Without a session's supersede marker (`ctx/koto/superseded-by`), an answer that session recorded after it was superseded counts. Without the record that opened a question again, such as a later answer to the one it was settled on or a reversal of it, or the note that such an answer was verified here, the question reads closed. The same goes for a pass-up, a carry or a session's `continues` link that is gone. Somebody can delete these by hand. koto's own removal of a session can do it too: `koto session cleanup`, for one, removes a session that holds such a reversal without naming the question (koto#1239).

**After a `can't decide`.** The directory stays until the trouble the line names is settled. If the line names a command, ask whoever runs that session first, then run it, adding the `--template` and any other options it was first run with. If it says the bucket couldn't be read or wasn't fully checked, ask again. If it says a newer koto may read the record, use one. koto doesn't repair a damaged file: `koto session dir <name>` prints where the named session is kept, and without a name it prints the koto home; its own decisions are files named by their id under `ctx/koto/decisions` there, its records about other sessions' questions under `ctx/koto/aimed`. If the file only can't be opened, put its permissions right. If it is damaged, put back a whole copy from a backup. Then ask again. Don't delete the file: a file that is gone leaves nothing to notice, so the next answer can be `not needed` while a question is open. Only when the file can't be saved, look for yourself whether the directory is still wanted, and if it isn't, remove it with the command of your workspace manager that overrides this check, such as `niwa destroy --force <instance>`. That comes last because it skips the check for open questions, and work in the directory can be lost with it.

A single record koto refuses counts only for the question it names, or one whose answer rests on that record, as long as it is whole JSON in a format version this koto knows. A question held only as the copy of a removed child's counts too, wherever that copy is kept, and the records inside a copy are judged the same way. That covers a kind or outcome only a newer koto knows, and a copied record filed under an id that it doesn't name. The line gives the record, the session holding it and the question, or the decision the record names when `needed` doesn't read that as a question: `can't decide: decision 000000000003 in session v1 on question <session id>/<decision id> has a kind this koto doesn't know; a newer koto may`. Nothing in koto repairs or removes a record that is damaged or filed wrongly, and the line says so. A record in another format version, one that doesn't say which question it is about, one of a session's own whose id or target isn't the one it is filed under, or one over the 16 KiB koto reads of a record, may be about any, so it counts for every question `needed` reads that session for. So does a copy that is damaged as a whole or filed under a name koto can't read.

The copy of a child's question held by the session responsible for the child is judged on what that session holds: its own records and the copies it accepted, a person's answer among them included. An answer recorded only in some other session doesn't release it.

A running session is named as one that `has an unfinished run`. koto can't tell whether anyone will drive it again, so it keeps the path and names `koto cancel` as the way to release it.

`--owner-ended` is for a caller that knows the path's owner has ended: a workspace manager that has read every session mapped to the path as gone. Under it, a running session that is readable, and whose lineage was fully read (here, and under the cloud backend in the bucket), no longer keeps the path, so the answer is exit 0 when nothing else does. Everything that can't be judged answers exactly as it does without the flag, with the same exit code and line: a store that can't be listed, a session whose directory, log, header or template can't be read, a continues relation that can't be read, and successors the bucket can't be asked about. Terminal sessions, and runs continued outside the path, answer the same either way. The flag writes nothing: the run stays in the store as it was, listed and with its log, and can be cancelled, continued elsewhere or pointed at another directory later.

The verb reads this host's sessions directory: the local store, or under the cloud backend the local copies it keeps. Under the cloud backend it also asks the bucket about each running session under the path that nothing on this host releases, because the later member that releases it may be one this host never pulled: a successor started on another host, or a copy imported into another workspace. It lists the session's prefix in the bucket once and follows the back-references its successors keep there (see [Continuing a session](#continuing-a-session)) and the migration marker an import leaves, counting a successor only when its own continues relation names the session by its session id, and a copy only when the marker's target checks out. For each later member it reads the execution directory from the first line of that member's state file in the bucket, and goes on through that member's own back-references and marker. The walk stops at the limits the continues relation's bucket walk uses: a listing with more than 64 back-references isn't followed, and a walk reaches at most 16 later members and makes at most 50 requests. A prefix it can't list, a member it can't read, a session whose header doesn't record its bucket prefix, or a walk that runs past those limits keeps the path.

Under the cloud backend a child's question or need is copied to the session responsible for it in the bucket alone, so nothing on this host shows it once the child is removed. When nothing else keeps the path, the verb therefore asks the bucket which copies the sessions under the path hold, anchors and finished sessions included, whichever host wrote them. It lists `koto/children/` once for each session, reads any copies it finds with the pointers and links that vouch for them, and keeps the path (exit 1) for one that is still open, as it does under the local backend, with or without `--owner-ended`. It asks too when a session's header can't be read here, or something that shows whether a question is answered can't be read or is missing: an open copy, or copies not yet carried up to the session responsible for them, then gives exit 1; otherwise the line about what is here stays, whatever the bucket answered. A session whose header names no bucket prefix is looked for under its directory's prefix and the one its sync record names; one recorded by a local store is looked for too. A copy whose question was dismissed or inherited releases the path once this host has the responsible session's decision; until then the path stays.

All the bucket reads of one call, the walks above included, share one limit of 3.5 seconds, with at most 64 of these requests at once, and a request that fails is made once more. A session whose copies can't be listed or read, because the bucket refused, throttled or didn't answer in time, counts as not checked and gives exit 2 with the count, never `not needed`. A path with very many sessions can reach the limit on every call: 316 sessions took 2.0 seconds when one listing took 174 ms.

The verb builds no backend, since constructing one can migrate an old store layout. Under the cloud backend it opens a read-only reader of the configured bucket instead, which only lists and reads: it never pulls, spools or restores a session, writes nothing, here or in the bucket, and logs no context read. Each running session under the path that nothing on this host releases costs at least one listing, and each session under a path that nothing keeps costs one more, unless a walk already showed it holds no copy. A path with no session under it, or one something on this host already keeps, costs no request for copies.

**The path index.** `needed` answers from `.path-index.jsonl` in the sessions directory while that file is trusted, reading only the sessions that could be anchored under the path, the sessions their lineage reaches, those holding records about their questions or about any other decision of a session that recorded something about one, the sessions those records cite, the runs and the sessions above them that decide whether those records count, the sessions responsible for them, and every session that holds decision records, and from a scan of every session when it isn't, with one line on stderr before the answer, `koto: the path index can't be used (<cause>), so this answer comes from a full scan ...`. The answer, its line and its exit code are the same either way. `koto next` builds a missing index and refreshes it at most every ten minutes; `koto session path-index rebuild` builds it on demand and `koto session path-index status` says what it holds (see below).

#### session path-index

The verbs for the index `koto session needed` reads. Both work on the sessions directory `needed` reads, under either backend.

```bash
koto session path-index rebuild
koto session path-index status [--json]
```

`rebuild` reads every session's state log and header, writes the index under an exclusive lock by temporary file and rename, prints one line saying what it wrote and exits 0. It exits 3 when the index can't be written.

`status` writes nothing: it takes no lock, and the index and the lock file keep their bytes and mtimes, whether the index is trusted or not. It reports the number of rows per row type (`built`, `session`, `unreadable`, `long`, `continues`, `import`, `witness`), the sessions the store lists, and how many of them `needed` would read whatever the path, because the index has no witness for them, the witness differs from the state log, or a fact row follows the newest witness. It also reports the last rebuild (the `built` row's koto version and time) and the age of the refresh clock, which is the lock file's mtime.

The verdict is `trusted` exactly when `needed` would answer from the index, and is computed by the code `needed` runs. Otherwise it is `untrusted` and names the cause the notice on `needed`'s stderr names: no index, a damaged one (an unknown format version, an unknown row type, a line that doesn't parse), a filesystem whose change time isn't trusted, a session entry that isn't a real directory, or a session the index can't vouch for whose header can't be read. A session the index does vouch for but whose anchor falls under the path asked about is read when `needed` is asked, so it isn't part of the verdict. Two more facts sit beside the verdict and never make it untrusted: an oversized index (more than twice as many fact rows as sessions, which the next refresh rebuilds) and an expired refresh clock (the next `koto next` refreshes). With `--json`, `status` prints one object: `verdict` (`trusted` or `untrusted`), `cause` (`null` when trusted), `rows` (count per type), `sessions` (`listed`, `no_witness`, `witness_differs`, `fact_after_witness`; the last three are `null` when the index can't be read), `built` (`koto` and `at`, or `null`), `clock` (`age_seconds`, `null` when there is no lock file or its mtime is in the future, and `expired`) and `oversized`.

| Exit | Meaning |
|------|---------|
| 0 | The store could be read, whatever the verdict |
| 2 | The sessions directory can't be found or listed |

#### session index

Operator commands for the cloud bucket's name index, `koto-names/`: the empty entry `koto-names/<name>/<prefix>` koto keeps for each session copy, which lets a lookup find a name with one listing instead of one per workspace prefix.

```bash
koto session index audit [--prune [--revoke]] [--yes]
koto session index declare [--no-probation] [--yes]
koto session index revoke [--yes]
```

- `audit` walks every workspace prefix and session in the bucket, PUTs the entry each state object lacks, and writes the audit record `koto-names/_audit`. Entries whose prefix no longer holds their session are counted as stale; `--prune` deletes them. On a declared bucket `--prune` needs `--revoke`, which deletes the declaration first. An audit that finds, on a declared bucket, a state object with no entry newer than the declaration's audit deletes the declaration and names the object.
- `declare` walks the bucket again and writes the declaration, `koto-names/_complete`, after which a lookup reads a name missing from the index as absent. It refuses unless every listing answered, an audit record exists, no state object lacks its entry, and the newest state object is at least 7 days younger than the audit record, as the bucket timestamps them. `--no-probation` lifts only that 7-day wait.
- `revoke` deletes `koto-names/_complete` and nothing else.

Each prints the keys it will write or delete, then asks `[y/N]` unless given `--yes`; any answer but `y` or `yes`, end of input included, exits 2 and writes nothing. Under the local backend each refuses with exit 2 and makes no request. A refusal exits 2; a listing that still fails after its retries, or a failed write, exits 3. Keys read from the bucket are printed escaped and cut to a fixed length.

See [Indexing the bucket's older sessions](cloud-sync-setup.md#indexing-the-buckets-older-sessions) for what a declared bucket trades, when to run the audit, and how to secure `koto-names/`.

#### session floor

Operator commands for the cloud bucket's minimum koto version: keys `koto-floor.v1.<X.Y.Z>` at the bucket's root, the highest of which is the floor. A build below it is refused with `version_floor_unmet`, exit 3, before any command that can write the bucket writes anything.

```bash
koto session floor show [--json]
koto session floor raise <X.Y.Z> [--yes]
koto session floor lower <X.Y.Z> [--yes]
```

- `show` prints the floor, when it was raised and takes effect (8 minutes after the bucket wrote its key, on the bucket's clock), and whether this build meets it. It only reads.
- `raise` makes the floor at least the version, with one create-only PUT, and writes nothing when it already is. A version this build doesn't meet is refused with `floor_above_build`, exit 2.
- `lower` puts the lower key, then deletes every floor key above it and every `koto-floor.v1.` key this build can't read. It works from a host the floor locks out.

A version that isn't three numbers with no leading zeros is refused, exit 2, before anything runs. `raise` and `lower` print what they will write, then ask `[y/N]` unless given `--yes`; any answer but `y` or `yes`, end of input included, exits 2 and writes nothing. Under the local backend each refuses with exit 2 and makes no request; a listing or write the bucket didn't answer exits 3.

See [Requiring a minimum koto version](cloud-sync-setup.md#requiring-a-minimum-koto-version) for when to raise it and how hosts pick it up.

#### session recover

Lists the sessions the old-layout migration moved aside because their name was already taken. See [Session storage](#session-storage) for how they get there. It only reports: nothing is moved, deleted or written.

```bash
koto session recover
```

**Output (JSON):**

```json
{
  "quarantine_dir": "/home/user/.koto/sessions/.migration-conflicts",
  "sessions": [
    {
      "repo_id": "0123456789abcdef",
      "session": "deploy",
      "path": "/home/user/.koto/sessions/.migration-conflicts/0123456789abcdef/deploy",
      "recovered_as": "r0123456789abcdef-deploy",
      "status": "pending"
    }
  ],
  "summary": {"total": 1, "skipped": 0}
}
```

`recovered_as` is the name the session would come back under: `r<repo-id>-<name>`, where `<repo-id>` identifies the repository its old-layout directory belonged to. The leading `r` is there because a session id has to start with a letter, and the repo-id leads rather than trails because a session's parent is the dotted prefix of its own name, so `deploy` and `deploy.stage-2` would come back as `r<id>-deploy` and `r<id>-deploy.stage-2` and the child would still point at its own parent. A quarantined directory with no state file, or one whose name wouldn't make a valid session id, is listed with `"status": "skipped"`, a `reason`, and a `null` `recovered_as`.

The command reads only the local session store, under either backend.

#### session link

Records that another session dispatched this one, or that an anchor adopted it.

```bash
koto session link <session> --dispatched-by <name>
koto session link <anchor> --adopted-by <adopter>
```

Exactly one of `--dispatched-by` and `--adopted-by` is required.

For example, a run started with no request leg records the coordinator that dispatched it, either afterwards or as it is created:

```bash
koto session link work-on-12 --dispatched-by deliver-a
koto init work-on-13 --template ./work-on.md --dispatched-by deliver-a
```

Writes one dispatched-by link, the context key `koto/links/dispatched-by/<name>`, into `<session>`'s own context. The dispatcher's context keys and manifest aren't written and it need not exist; when it is a session of the local store that records dispatches, a pointer to `<session>` is left under it first, for [`koto session reports`](#session-reports), and a pointer that can't be written prints one warning on stderr and changes neither the output nor the exit status. The command is meant for the session's own driver, when a dispatch had no request leg to record it; `koto init --dispatched-by` does the same as the session is created, and a leg-bound session gets its link from the request (see [init](#entry-flags) and [request attach](#request-attach)).

The link's value is one JSON object:

```json
{"v":1,"session":"deliver-a","session_id":"3f2c...","workspace":"/home/me/repo","at":"2026-10-22T18:01:02.000Z"}
```

`session_id` and `workspace` are hints taken from the dispatcher's header when it is in the local store, and `null` when it isn't. The key is written with writer `koto`, and a `context_added` event naming that writer goes into the session's log.

Prints `{"name", "kind", "peer", "written"}`. Recording a link the session already holds changes nothing, prints `"written": false` and exits 0. A dispatcher name that fails the session-name rule (`~` included), makes a key longer than 255 characters, or is `<session>` itself, exits 2 and writes nothing, as does a session that doesn't exist. A failed write exits 3.

`--adopted-by <adopter>` is for an anchor (see [session anchor](#session-anchor)): it records that `<adopter>`, another anchor in this workspace, adopted it. It writes the link `koto/links/adopted-by/<adopter>` and makes `<adopter>` the anchor's dispatcher, with a `dispatcher_corrected` event whose cause is `adopted` and a dispatched pointer under `<adopter>`. A name that fails the session-name rule, names `<session>` itself or names no anchor, and a `<session>` that isn't an anchor, exit 2 and write nothing. `--adopted-by` is one of the [old forms](#old-forms) due to be removed once nothing runs it.

##### Continuing a session

A session that takes over another's work names it once, so the earlier session isn't removed while the work goes on. The one command that records it is `koto init <succ> --continues <pred> --supersede` (see [Superseding a session](#superseding-a-session)):

```bash
koto init coord-2 --template ./coordinate.md --continues coord-1 --supersede
```

It writes one relation, the context key `koto/links/continues/<pred>`, into the successor's own context before the session is reported. Nothing reads `KOTO_ANCHOR`, `KOTO_AUTHORITY`, a request leg or a dispatcher, and the relation grants no authority. Its value records the predecessor's name, session id and workspace path, its bucket prefix (`null` under the local backend) and the successor's own session id:

```json
{"v":1,"session":"coord-1","session_id":"3f2c...","workspace":"/home/me/repo","prefix":null,"holder_session_id":"9a1b...","at":"2026-10-25T18:01:02.000Z"}
```

A session continues at most one predecessor; a predecessor can have any number of successors. A session that `koto session import` copied from another workspace holds the same relation to the session it was copied from.

Under the cloud backend the successor also writes a back-reference beside its predecessor, `<prefix>/<pred>/ctx/koto/continued-by/<own prefix>/<session>`, so every host sharing the bucket finds the relation. It is written first: a bucket that can't be listed, a back-reference the bucket doesn't confirm (no write access to the predecessor's prefix, say), or a relation whose push fails exits 3, and nothing is left behind, so running the command again works. The [session retention guide](session-retention.md#the-continues-relation-in-the-bucket) says what a removal reads and what it needs.

Under the local backend the successor leaves a pointer beside its predecessor instead, `<pred>/ctx/koto/continued-by/<prefix>/<session>`, holding the successor's session id, so [`koto session chain`](#session-chain) can read the chain forward from the predecessor. It is written after the relation; if it can't be written, the command warns on stderr and still exits 0, and the successor's next tick writes it. A predecessor whose `ctx` directory is gone gets none. The pointer goes when the successor is removed and moves when it is moved aside. It keeps nothing: retention reads only the successor's own relation.

What the relation keeps, and how each removal reports it, is in the [session retention guide](session-retention.md#the-continues-relation).

#### session anchor

Opens, observes and closes the anchor koto keeps for one agent session. An agent session's start hook opens it and exports its name as `KOTO_ANCHOR`, so every `koto init` and `koto next` the session runs records a held-by link to it (see [init](#init)). Anchors are sessions whose header has `kind: "anchor"`, made from a one-state template embedded in koto that never finishes; `koto next` refuses them, and `koto workflows`, the dashboard and the native `/workflows` file leave them out.

The three verbs print `key=value` lines on stdout. A refusal (a malformed id, key or name, or a name held by a session that isn't an anchor) prints `{"error", "command"}` and exits 2; any other failure exits 3. A failed `open` prints no `anchor=` line.

```bash
koto session anchor open --harness-session <id> --source <startup|resume|compact|clear|other> \
  [--process <token>] [--dispatched-by <name>] [--dispatcher-prefix <prefix>] \
  [--observed-key <key>] [--workspace <dir>] [--transcript-path <path>]
koto session anchor observe --anchor <name> (--key=<key> | --inherit)
koto session anchor close --key=<key> --harness-session=<id>
```

**open.** The anchor for harness session `<id>` is `anchor-<id>`. `<id>` must match `^[A-Za-z0-9_-]{1,128}$` and may not end in `-closed` or `-s<n>`. Runs under the anchor's lock and never reads `KOTO_ANCHOR`, so an anchor never holds a held-by link. Every call appends an `anchor_started` event recording the source, the harness id, a SHA-256 prefix of `--process` and of `--transcript-path` (never the token or the path), the workspace (`--workspace`, or the current directory), and the predecessor, reason and dispatcher when there are any.

- A first open creates the anchor (`opened=new`). A repeat continues it (`continued`), opening no second anchor; an idle anchor reads open again once that event lands. An anchor that was removed is created again under its name (`reopened`); koto knows it existed when its close session or a successor is still there, or when the start is a `compact`, or a `resume` whose transcript path's stem is the harness id.
- An anchor that reads closed by an observed close stays closed: the open creates the next free successor, `anchor-<id>-s2`, `-s3` and so on, holding a dispatched-by link to the one before it (`successor`). The family's current anchor is the highest suffix contiguous from `-s2` whose link names the one before. A migrated anchor (one whose log records an import) gets a successor the same way.
- `--source clear` (a `/clear` gives the agent session a new id) looks for the anchor the same process ran before: among `anchor-*` sessions whose log changed since the start time in the token `<host>:<pid>:<epoch-start>`, the one created last of those with an `anchor_started` that carries the token's digest. Two created at the same time, or a log among them that can't be read, give no match. On a match the new anchor holds a dispatched-by link to it and copies its observed marker, and the output adds `previous=<name>` and `inherit_until=<rfc3339>`, three minutes on. No match opens an unlinked anchor.
- `--source resume` with no anchor of its own looks for a predecessor through hints only: an anchor whose `anchor_started` recorded the same transcript path digest, or else the current anchor of the family whose harness id is the transcript path's stem. On a match the new anchor holds a dispatched-by link to it; it never copies the predecessor's marker. No match opens a fresh anchor. The hint never replaces the name match.
- `--dispatched-by` falls back to `KOTO_DISPATCHER_ANCHOR` when the flag is absent. `--dispatcher-prefix` names the workspace prefix the dispatcher lives under in the bucket (16 lowercase hex digits); it falls back to `KOTO_DISPATCHER_PREFIX`, then to this anchor's own workspace prefix, and is recorded as `dispatcher_prefix` in `anchor_started` beside `dispatched_by`. A value of the wrong shape is dropped, never refused.
- Under the cloud backend, an open that creates an anchor with a dispatcher writes its children pointer, `<dispatcher-prefix>/<dispatcher>/ctx/koto/dispatched/<own-prefix>/<anchor>`, holding `{"v":1,"holder_session_id","machine","at"}`, as a create-only write that never replaces one already there. A failed write prints a warning on stderr and the open still succeeds, and the pointer is left owed: a mark under `~/.koto/fleet/owed/<anchor>` names its key (the open writes the mark before it creates the anchor and clears it once the pointer is there, so an open cut off in between leaves the pointer owed too), and the next koto command run under the cloud backend in that anchor's workspace writes it and clears the mark, unless that command is a `session anchor` verb or one of the reads that skip this step (below). While a pointer is owed and the bucket answers, a raise (`decisions record --kind escalate`) or a pass-up (`decisions readdress`) recorded in that anchor, or in a session it holds, exits 2 with code `pointer_owed`, naming the pointer and writing nothing; run any koto command outside those reads, such as `koto status <session>`, then the raise again. When the bucket doesn't answer either, the raise goes ahead. The first cloud command run in a workspace, other than a `session anchor` verb (which a start hook runs on a time budget the migration can exceed) or one of those reads, also writes, once, the pointers owed by that workspace's anchors created before koto wrote them (those whose `anchor_started` names a dispatcher), and leaves `~/.koto/fleet/migrated-v1/<workspace-prefix>` so it doesn't run there again. It lists each dispatcher's pointers first and writes only the missing ones, so a run cut off before the marker picks up where it stopped, and it makes no request about anchors whose own records place them in another workspace. The reads (`decisions open`, `list`, `show`, `chain`, `precedent`, `history`, `attempts` and `content read`, `session chain`, `identity` and `origin`, and `context get`, `exists`, `list` and `history`) neither write owed pointers nor run this migration. They write nothing to the session they read and no pointer, though `context get` and `exists` still log the read in the anchor `KOTO_ANCHOR` names when that anchor isn't the session read: a caller that stops a read at a time limit would otherwise kill it before the marker is written, and every later read in the workspace would start the migration over. [decisions open](#decisions-open) follows these pointers across machines.
- `--dispatched-by` is written as a dispatched-by link only when the open creates an anchor; on a continue it goes into the event alone. A continue writes one link of its own: when the link the creating open owed is missing (the creating event names a dispatcher and no link to it is there, whether the open was cut off before its link or recorded the link's write as failed in an `origin_unrecorded` event), it writes the link to the dispatcher that event names, whatever its own `--dispatched-by` says, and adds no event. It does this last, after its output is printed. A dispatcher changed since (`continues`, `correction` or `adopted`) is left as it is, with no link written. When the check or the write fails, the open warns on stderr, records nothing and keeps its exit code, and the next continue tries again. `--observed-key` is written as the observed marker, `koto/anchor/observed`, only when the anchor has none.
- An open that creates an anchor records its origin in that `anchor_started` event: `dispatched` by the `--dispatched-by` name, `none` when the flag is absent or empty, or `unrecorded` with a fixed reason. The dispatcher value never refuses the open: a value over 256 bytes or not a valid session name creates the anchor and records `malformed: not an anchor name`, and one naming the anchor itself (or its family's first anchor) records `self: names this anchor`; neither becomes a link. When the dispatched-by link write fails after the anchor exists, the open appends one `origin_unrecorded` event (`link write failed: store error`, never the store's error text) and still succeeds. The event only explains the missing link: the next continue writes the link, as does `koto session link <anchor> --dispatched-by <dispatcher>`, and the anchor then reads `dispatched`. `dispatched` records what the starting environment claimed; it isn't authenticated.

<a id="holds-pointers"></a>**Holds pointers.** Under the cloud backend, a session started or ticked under `KOTO_ANCHOR` also gets a holds pointer below that anchor, `<anchor's prefix>/<anchor>/ctx/koto/holds/<session's prefix>/<session>`. A read in another koto home, such as `koto decisions open --person <handle> --at <position>`, finds the session only through it. When a pointer is missing from the bucket, because its write was refused or because it was lost later, koto writes it again by itself:

- `koto init` records on this home's disk that the anchor holds the new session, writes the pointer before it prints, and waits 5 seconds at most for the bucket to take it. While the bucket doesn't answer, the JSON comes that much later. If init is stopped while it waits, a comparison (below) writes the pointer. When only that write fails, init still exits 0 and prints one warning on stderr, and its JSON carries `pointer_owed`, `{"anchor","reason"}`. There's no command to run for it. That also holds when the bucket's version floor was raised above this koto just before the pointer. If the floor refuses the held-by link too, which init uploads after its answer, init ends with exit 3 after printing it. When the bucket refuses every write, init ends with exit 3 and `push_owed`, as it does without an anchor; it then sends no pointer and doesn't name it. In both cases the next `koto next` under the anchor writes it once the bucket takes writes again. For a running session it attaches to (`--attach-live`), and for a successor that an earlier run of the same `koto init --supersede` created, init prints first and writes the pointer after that: its JSON never carries `pointer_owed`, and a refused pointer is a warning on stderr alone. It waits for the bucket as long as any other write does, about a minute at most. `koto next` writes a missing pointer of its own session before it prints, so it too waits 5 seconds at most; after that it warns on stderr, and a later `koto next` writes the pointer.
- `koto next` under the anchor, and `koto session anchor open`, compare the sessions the anchor holds in this home with the pointers in the bucket and write the missing ones. That includes an anchor opened again after `koto session cleanup` removed it and its pointers. A question raised under such an anchor still isn't listed from another koto home, though, and nothing says so. It's still listed in the koto home where it was raised. A closed anchor is neither ticked under nor opened again, so its successor compares the sessions it holds: at the open that creates the successor and, when that one wasn't complete, at the same commands under the successor until one is. The first of these commands after an update to this version does the same for the anchors that were succeeded before it. Of several closed anchors only the one directly before is compared at once; an older one whose last complete comparison is less than 10 minutes old waits until that time has passed. Once a closed anchor's comparison was complete, koto doesn't compare it again, so a pointer the bucket loses after that stays missing. The way back to earlier anchors ends at one that was removed from this home, and after 64 of them: what the anchors beyond that held is never compared, and koto doesn't say so. An anchor whose comparison fails doesn't stop the ones after it, as long as time is left. The order is the same each time, so while failing ones use up the time at every comparison, the closed anchors behind them wait, and the line on stderr doesn't count those. No other command compares.
- A comparison costs one listing per 1,000 pointers of the anchor and one write per missing pointer. A command compares for 5 seconds at most, all anchors together, and later ones write what is left. For an anchor whose header records no workspace prefix, koto first looks up its place in the bucket, which can add up to 10 seconds, to `koto init` too. The time for a session's own pointer starts only after that. A comparison's 5 seconds include the lookup: one that takes longer leaves nothing compared that time. When the lookup fails, the pointer isn't sent and counts as owed. When it finds two copies of the anchor in the bucket, a comparison doesn't guess which one is meant: it writes no missing pointer, and the line on stderr comes back each time it's due, until one copy is gone.
- Under `--offline`, and under `--allow-store-mismatch` for a session of another store, nothing is compared or written, and the next ordinary command does it. `koto --offline init` names the pointer of a new session as `pointer_owed`; `koto --offline next`, and an offline init that attaches, say nothing about it.
- A pointer written again keeps the time the session was first held, as far as this home recorded it, so `koto session workflows` shows the same `first_held_at` as before.
- After a complete comparison the next is due in 10 minutes; after one that wasn't complete, once `session.cloud.check_window_secs` has passed; and after a tick or an init whose own pointer was refused, at once. A check window of `0` compares every time.
- When the listing fails or the bucket doesn't take a pointer, one line on stderr says so. When that happens for several anchors, the line names the first and says how many there are. The command's output and exit code stay the same, with one exception: writing a pointer asks for the bucket's version floor, as every write does. When the comparison is the first to learn that the floor was raised above this koto, or that the bucket doesn't say what it is, the command ends with exit 3, as it does when one of its own writes learns that. koto keeps such an answer for the rest of the command, so a short failure of the bucket at that moment can hold back the command's own writes too: `koto next` then ends with `push_owed` and names the flush that sends them.
- koto says nothing about a pointer it can never write, such as that of a session whose header has no session id. The same goes for a session whose own state file in this home can't be read at that moment, and for an anchor whose state file is a symlink. A closed anchor's comparison counts as complete then, also when the file is repaired later. A closed anchor whose state file is there but can't be read is compared once it can be.
- koto writes no pointer under an anchor whose holds folder in this home, `ctx/koto/holds` in the anchor's session folder, can't be used: because it or a folder above it is a symlink, say, or can't be opened. While a pointer is missing there, the line on stderr names the folder and what's wrong with it, and it comes back at each comparison, once per `session.cloud.check_window_secs`, until the folder is repaired. The next comparison then writes the pointers. `koto init` doesn't name such a pointer.
- An anchor that another home removed from the bucket still gets pointers from a home that has it. A read ignores them, and they stay in the bucket.
- A read follows at most 256 pointers of one anchor, in the order of their keys, and names each session past that under `unread`. Pointers written again count too, so a list that was complete can lose sessions this way, and each of them is then named there. A session that is still in this home but gone from the bucket gets a pointer as well: the read passes over it without a word, but it counts towards the 256.

Until the pointer is written, a read in another home can't tell that the session exists, so it neither lists its questions nor names it under `unread`. That stays so for a home where koto no longer runs under the anchor, since only the home that holds the session writes its pointer. To check such a home, run `koto decisions open --at <session>` there for each session in question. The same is true of a run that another run dispatched from a different koto home while no anchor holds it: it has no pointer at all, and the read neither lists it nor names it. A session whose header records no bucket prefix, one created under the local backend for example, isn't compared either.

Prints `anchor=<name>`, `opened=new|continued|reopened|successor` and `observed=yes|no`, then `origin=dispatched|none|unrecorded` when the open created the anchor, plus `previous=` and `inherit_until=` after a `clear` that found its predecessor. Under the cloud backend it ends with `prefix=<hex>`, the anchor's own workspace prefix (16 lowercase hex digits), which the plugin's start hook exports as `KOTO_DISPATCHER_PREFIX` beside the anchor's name; the local backend prints no `prefix=` line. A continue that then writes the link an earlier open was cut off before writing prints `origin=dispatched` after all of these.

**observe.** Writes an observed marker into the named anchor and nowhere else: `--key` writes the key given, `--inherit` copies the marker of the predecessor the anchor's own `anchor_started` recorded (nothing when that one has none yet). The anchor must have `kind: "anchor"`; an anchor that already holds a marker keeps it, so a repeat changes nothing. A key that doesn't match `^[A-Za-z0-9_-]{1,128}$` is refused. Prints `anchor=<name>` and `observed=yes|no`.

**close.** Records as closed, at the current time, the anchor `anchor-<id>` whose `anchor_started` recorded that harness id, and the anchors that succeeded it after a `/clear` or a resume under a new id, each only when its observed marker equals the key. A child anchor that records the session as its dispatcher, and a successor opened because its predecessor already read closed, are never matched. Each record is a separate close session, `<anchor>-closed`, with `kind: "anchor-close"`, a terminal initial state, and the context keys `koto/links/closes/<anchor>` and `koto/anchor-close` (`{"v":1,"anchor","anchor_session_id","kind":"observed","key","at"}`). The anchor itself is never written. Prints `closed=<n>`, the number of anchors this call recorded; run again, or with a harness id that has no anchor on this host, it prints `closed=0`, changes nothing and exits 0. When the harness session's own anchor is still open and was observed with another key, nothing would ever close it, so the close doesn't report success: it records nothing for that anchor and exits 2 with an error object that adds `anchor`, `reason` (`marker_mismatch`) and `closed`, the number of successors it did record. An anchor with no marker at all (a start hook cut off before it wrote one) closes by itself once `retention.idle_period` passes, so a close of it prints `closed=0` and exits 0. There is no caller-supplied time. When the configured store can't be opened (a reap that passes the cloud backend's bucket and endpoint but not its key pair, say), a harness id with no anchor on this host still prints `closed=0` and exits 0, with no request made, since there is nothing to close; an anchor on this host needs the store to be closed, so that close exits 3 with the usual error object and the anchor stays open. A malformed key or id is refused with exit 2 either way.

A close session counts only when its header has `kind: "anchor-close"`, its name is `<anchor>-closed`, the manifest lists its record, the record's `anchor_session_id` is the anchor's header id and its key is the anchor's marker. So a close left for an earlier anchor of the same name doesn't close a reopened one; the next close replaces it.

The close session is written whole under a reserved `.koto-staging-` entry in the sessions directory and renamed into place, so no reader sees a partial one; replacing a stale one is a single exchange of the two directories. Listing, prune and every other walk of the store ignore staging entries. A later close sweeps an entry once it is older than 10 minutes, and never a fresher one, which may be a close in progress; an entry dated in the future is reset to now so it is swept in time. A staged entry that is gone at rename time fails the run (exit 3) and leaves no close session; running the close again completes it. Two closes at once both exit 0 and leave one valid close session.

The guarded form a workspace runs when an agent session is reaped:

```bash
[ -n "$NIWA_REAP_KEY" ] || exit 0; command -v koto >/dev/null 2>&1 || exit 0
koto session anchor close --help >/dev/null 2>&1 || exit 0
exec koto session anchor close --key="$NIWA_REAP_KEY" --harness-session="$NIWA_SESSION_ID"
```

Each guard exits 0 quietly: with no reap key, with no koto on the `PATH`, and with a koto older than the anchor verbs, whose `koto session anchor close --help` fails. So the same command is safe on a host that hasn't upgraded. In niwa's workspace configuration, declare `KOTO_DISPATCHER_ANCHOR` and nothing else in the dispatch pass-through list, so a dispatched worker's start hook links its anchor to the dispatcher's, and `KOTO_ANCHOR` in the list of variables removed from the worker's environment, so a worker never acts under its dispatcher's anchor.

An agent session, a run it holds, and the close its reap would run, by hand:

```bash
koto session anchor open --harness-session demo-1 --source startup --observed-key demo-key
# anchor=anchor-demo-1
# opened=new
# observed=yes
KOTO_ANCHOR=anchor-demo-1 koto init demo-run --template ./demo.md
koto session hierarchy demo-run      # kept: anchor-demo-1 is alive
koto session anchor close --key=demo-key --harness-session=demo-1
# closed=1
```

**The koto-skills start hook.** With the koto-skills plugin, Claude Code runs `hooks/session-start.sh` at every start, resume, compaction and `/clear`. It opens `anchor-<session id>` with the agent process's token, the transcript path and the working directory, passing the anchor it inherited (`KOTO_DISPATCHER_ANCHOR`, else `KOTO_ANCHOR`) as `--dispatched-by`, whatever the value holds, cut to 256 bytes on a character boundary (koto decides whether it names an anchor and records the origin either way; when a koto from before the origin record refuses a value that isn't an anchor name, the hook opens again without it), and niwa's `NIWA_REAP_KEY` as `--observed-key` only when no `KOTO_ANCHOR` was inherited, so a process started from another agent session's shell never takes that session's key. It then replaces its own block, between `# >>> koto-skills` and `# <<< koto-skills`, in the hook's `CLAUDE_ENV_FILE`, which Claude Code sources before every shell command: `export KOTO_ANCHOR='<anchor>'` and `export KOTO_DISPATCHER_ANCHOR='<anchor>'`, both naming the session's own anchor, then `unset NIWA_REAP_KEY` and `unset KOTO_AUTHORITY`, so no shell of the session, and nothing it launches, carries an authority handed to the start (the open records that authority in the anchor). Each koto call the hook makes gets 20 seconds before a watchdog cuts it off, and the start's calls together get 25 seconds, so the hook ends inside the 30-second timeout `hooks/hooks.json` gives it; an anchor open on a cloud store under load takes about five seconds. Every call, the watchers' included, appends a line to `anchor-hook/<session id>.log` under the koto root (`KOTO_HOME`, else `~/.koto`): the time, the start's source, the verb, its exit status, the milliseconds it took, the seconds it was allowed, `watchdog=fired` when the watchdog cut it off (`skipped` when the deadline left it no time), and koto's first line on stderr. The start then appends a `result` line naming the anchor the open printed and the one the shells got. Past about 64 KiB a log moves whole to `<session id>.log.1`, and a start removes the logs untouched for 15 days or more. The log is never written through a symlinked directory. When the open prints no anchor because it was cut off, or failed without a refusal, both variables name `anchor-<session id>`, the anchor family's first name, so a store slower than the hook's limit doesn't erase the dispatcher a worker launched from those shells records. Only a refused open (exit 2 with no `anchor=` line) makes the block unset both variables instead, so the shells never keep a dispatcher's anchor. When `CLAUDE_ENV_FILE` is unset, a symlink, or in another session's directory, nothing is written and the hook returns the `KOTO_ANCHOR` export line as `additionalContext`, and only for an anchor the open printed. On a start with no key (and a resume that opened a successor), a detached watcher reads, and never sources, the session's other env files for niwa's `export NIWA_REAP_KEY='<value>'` line for three minutes and runs `observe --key` with it; after a `/clear`, one runs `observe --inherit` until `inherit_until`. The watchers run only for an anchor the open printed. The hook always exits 0, and does nothing without koto or `jq`; with a koto that has no anchor verbs, which refuses the open, it unsets both variables. Every koto call it makes, its watchers' included, keeps the `KOTO_SESSION_*` variables, so the anchor lives in the store the session's own koto commands use: the one those variables name, or the one koto's config files name when none is set. A cloud backend chosen through those variables alone puts the anchor in the bucket, where `koto session import` finds it, and so does a backend in a config file with the credentials in `KOTO_SESSION_CLOUD_ACCESS_KEY` and `KOTO_SESSION_CLOUD_SECRET_KEY`. The hook's block never sets a `KOTO_SESSION_*` variable. Don't run the anchor verbs yourself in such a session; `koto session hierarchy` says why a session is kept.

#### session hierarchy

Shows the hierarchy a session belongs to, and whether koto keeps it.

```bash
koto session hierarchy <name> [--json]
```

A hierarchy is every session joined to `<name>` through a link (`koto/links/dispatched-by/`, `held-by/` or `closes/`), koto lineage (a header's `parent_workflow`; a value of the form `<p>~<digits>` that names no session counts as lineage to `<p>`) or a well-formed `chain/parent` context key. A link whose `session_id` hint names a session other than the one its name resolves to (a predecessor moved aside under a new name) joins that one too. An answer or pass-up stored under `ctx/koto/aimed/<raiser id>/` (see [decisions answer](#decisions-answer) and [decisions readdress](#decisions-readdress)) joins the session holding it to the session whose header id is `<raiser id>`, matched by id and never by name, so a later session that takes a removed raiser's name joins nothing; a reversal there, or an entry that can't be read, joins nothing. A member's `joined_by` names that edge with via `answer aimed at its question` or `pass-up aimed at its question`. A name with no session behind it is listed as `absent` and joins nothing. A session another session's import copied into this store is `migrated`: links naming it resolve to the copy, and it keeps nothing itself. A session counts as migrated only when the copy's `koto/imported-from` names it with its session id, the copy's log holds the matching `session_imported` event, and its own last event is no later than that one.

The hierarchy is kept while any member is alive:

- A koto session is alive while it runs, and while its log can't be read.
- An anchor with no observed marker (one never observed, or an imported one) closes once `retention.idle_period` has passed since its last activity. Activity is what its own agent session writes to it: its `anchor_started` events, the `anchor_activity` events `init` and `next` record, the read records it logs of other sessions, and, for an anchor copied in by `koto session import`, the `session_imported` event the import appended. A read of the anchor or of a session it holds from anywhere else, a child's completion record, or a `koto context add` from a bare shell never counts.
- An observed anchor closes only through a valid observed close (`koto session anchor close`); nothing else closes it. Past `retention.stale_after` since its last activity it is reported `stale`, with the command that closes it by hand, `koto session anchor close --key='<marker>' --harness-session='<id>'`, its own values filled in. The command is printed only when both values match `^[A-Za-z0-9_-]{1,128}$`; otherwise the anchor is listed as stale with a malformed marker and no command. A stale report closes nothing.
- An anchor's close session is never alive; it stops at its record's time.

A member that raised a question still open (by the test [decisions open](#decisions-open) applies) keeps the hierarchy too, alive or not, with no expiry: it is a keeper until the question is closed (answered, settled or withdrawn), reversed or fenced. Its keeper object adds `"open_questions"`, the questions' identities, and `"alive": false` when it isn't alive; a keeper holding no question prints as before. The reason reads `kept: an open question is held in its hierarchy: <name> holds open question <id>`, or, when a member is also alive, the alive text followed by `; and an open question is held in it: <name> holds open question <id>`. A member holding a person's answer that reads `verified` on this host is a keeper the same way, alive or not, with no expiry and whatever became of the question: its keeper object adds `"answered_questions"`, the identities of the questions it answered, and `"alive": false` when it isn't alive, and the hierarchy is kept until that member is removed with `koto session cleanup <name> --force`. The reason reads `kept: a verified person answer is held in its hierarchy: <name> holds a verified person answer to question <id>`, or, after the alive or open-question text, `; and a verified person answer is held in it: <name> holds a verified person answer to question <id>`. A member holding the only copy of a removed child's undecided question or need is a keeper too, alive or not, with no expiry, until each item is inherited or dismissed: its keeper object adds `"orphaned_copies"`, each `{"identity", "kind", "child"}`, and `"alive": false` when it isn't alive. The reason reads `kept: a removed child's undecided item is held in its hierarchy: <name> holds the only copy of open question <id> from removed child <child>`, or follows the others as `; and a removed child's undecided item is held in it: ...`. A member that owes its parent a copy, or whose copies were never checked, is a keeper the same way until `koto session ensure` delivers them: its keeper object adds `"owed_copies"`, `"copies_unchecked"` and `"ensure_command"`, each only when it applies, and `"alive": false` when it isn't alive. The reason reads `kept: an undelivered copy is owed in its hierarchy: <name> owes its parent a copy of <id> (deliver with: koto session ensure <path>)`, or follows the others as `; and an undelivered copy is owed in it: ...`.

```json
"keepers": [{"name": "A", "kind": "koto_session", "observed": false, "alive": false,
             "open_questions": ["58eabc99-.../000000000001"]}]
```

Once nothing is alive and no open question is held, the release instant is the latest stop among the members: the transition into a terminal state, a trailing cancel, an observed close, or an idle close. The hierarchy is kept until `retention.keep` has passed since then, and released after.

Everything fails toward keeping. A malformed link, close record or `chain/parent`, a log that can't be read, a symlink or anything other than a regular file under a session's `ctx/koto/`, a link body over 4 KiB, or a timestamp more than five minutes in the future keeps its hierarchy, and is listed under `unreadable` with the session it belongs to. A header, manifest or links directory that can't be read keeps every hierarchy in the store, since that session could name any of them. Instants in the future are clamped to now and the members they came from are listed under `clamped`.

The text form says kept or released and why, then lists the keepers (a stale anchor with its close command), the release instant and when the retention passes, anything unreadable, each member with its kind, liveness, stop and the edges that joined it, and the three settings with their origins. `--json` prints:

```json
{
  "session": "worker",
  "kept": true,
  "keepers": [{"name": "anchor-1f3c", "kind": "anchor", "observed": true,
               "stale": true, "close_command": "koto session anchor close --key='K' --harness-session='1f3c'"}],
  "retention": null,
  "unreadable": [],
  "members": [{"name": "worker", "kind": "koto_session", "alive": false,
               "stopped_at": "2026-10-22T18:01:02.000Z", "close_kind": "terminal",
               "absent": false, "migrated": false, "observed": false, "imported": false,
               "stale": false, "clamped": false,
               "joined_by": [{"holder": "worker", "via": "held-by link", "named": "anchor-1f3c", "target": "anchor-1f3c"}]}],
  "clamped": [],
  "now": "2026-10-22T19:00:00.000Z",
  "settings": {"retention.keep": {"value": "7d", "origin": "default"}, "...": {}}
}
```

A session holding a continues relation (see [continuing a session](#continuing-a-session)) also carries `predecessor`, the session it names; one that relations name carries `successors`, the sessions holding them; and one the relation keeps carries `kept_by_relation` and `relation_keepers` (and `relation_unreadable`), as a prune entry does. The text form prints `continues: <pred>`, `continued by: <names>` and one `kept: continued by <keeper> (<standing>)` line per keeper. The relation joins no hierarchy, so `members`, `keepers` and `retention` are what they'd be without it.

When nothing is alive, `keepers` is empty and `retention` is `{"release": {"at", "member", "close_kind"}, "passes_at"}`, with `close_kind` one of `terminal`, `cancelled`, `replaced`, `observed` or `idle`; `kept` stays `true` until `passes_at`. A stale keeper whose marker or harness session id fails the pattern carries `"malformed_marker": true` and no `close_command`. Each anchor member also carries `last_activity`, the instant its idle close and stale report count from (`null` when it can't be read); the `hierarchy` object a prune entry carries leaves it out.

The command reads the local sessions directory directly and writes nothing; under the cloud backend it asks the bucket only about the pins the scan found, and lists and reads no other session through it. A malformed retention setting, a malformed name, or a name with no session exits 2; a sessions directory that can't be listed exits 3. koto assumes `~/.koto` is private to its user: anyone who can write the store can forge the records this command reads.

#### session chain

Prints the succession chain a session belongs to, oldest first, from any member of it.

`koto session chain` is one of the [old forms](#old-forms) due to be removed once nothing runs it.

```bash
koto session chain <name> [--json]
```

The walk goes backward through each member's continues link and forward through each member's supersede records: the `koto/superseded-by` marker, or the `session_superseded` fence in the member's log when the marker is gone. A member with neither is followed forward through the pointer its successor left beside it, `ctx/koto/continued-by/<prefix>/<successor>`, which koto writes under the local backend when a session is started with `--continues`. The hop counts only when the pointer's id is the successor's own id and the successor's continues link records this member's id. It reads only the chain's own members under the local sessions directory, and the store's `.continued-by-since` stamp once. It never lists the directory and writes nothing, so its cost grows with the chain and not with the store. It builds no backend, so it never migrates or renames anything in the store. It reads this host's local store only: under the cloud backend that is this host's local mirror, the directory `koto session dir --json` reports as `sessions`, and it doesn't ask the bucket.

`--json` prints `{"v": 1, "store": "local", "stretches": [...]}`. Each stretch has `complete`, `stop` and `members`, and each member has `name`, `session_id`, `joined_by` (`supersede`, `continues`, `replace`, or `null` for the oldest) and `newest`. A member read from the header's absorbed list (an earlier session a `koto session replace` took over, listed whether or not it still exists) also has `held_by` when an agent session's anchor held it, and `from` and `until`: when it was created and when its package was cut. Text prints one line per member (name, join, `newest` on the last) and a `stop:` line when the stretch has one.

`stop` says why a stretch isn't known to be complete, and `complete` is `false` whenever it is set:

- `broken_hop`: a record names a name that isn't a session name, a session that is missing or unreadable, one already seen (a cycle), or one whose id differs from the id the record carries, or a forward record (marker) that can't be read. A successor whose header has no session id is also a broken hop. A predecessor whose header has no id (written before v0.9.0) is accepted by name when the link recorded no id. The members reached before it are kept.
  A member with more than one successor pointer (two sessions continuing it), or a pointer that doesn't verify, is also a broken hop; the read leaves the pointer as it is.
- `hop_cap`: the walk took 1024 hops.
- `request_budget`: the read reached its limit of objects or bytes before the chain ended. A chain of any length koto wrote reaches `hop_cap` first.
- `pointers_predate_record`: the newest member was created before the store's `.continued-by-since` stamp, or the store has none. koto records a successor beside its predecessor only from the first one it recorded in this store on, so an older successor may be missing and the newest member is the newest one the records show. koto writes no stamp into the cloud backend's local mirror.

A pointer koto couldn't write (a permissions error beside the predecessor, say) is owed: the command that recorded the relation warns and still exits 0, and the successor's next tick writes it. Until then the predecessor reads as the newest member of a complete chain.

Exit codes: 0 for every printed chain, stops included; 2 for a name that isn't a valid session name; 3 when the session can't be read; 4 when no such session exists (the error JSON on stderr carries `unknown`).

#### session origin

Shows which session dispatched a session: an anchor, or a workflow session.

```bash
koto session origin <name>
```

It prints one JSON object:

```json
{"session": "work-on-12", "via": "anchor-1f3c",
 "origin": {"state": "dispatched", "dispatcher": "anchor-9a07", "dispatcher_kind": "anchor"},
 "ties": [{"peer": "anchor-9a07", "kind": "dispatch", "since": "2026-01-01T10:00:00.000Z"}]}
```

`origin.state` is one of three values, and every one of them exits 0:

- `dispatched` -- the starting environment named `dispatcher`, and the link that records it is there. `dispatcher_kind` says what the name is: `anchor` when the answer came through an anchor (the anchor of the agent session that dispatched it), `workflow` when it came from a dispatched-by link on the workflow session itself, as `koto init --dispatched-by` and `koto session link` write it. `dispatched` is a claim, not an authenticated fact: any process in the starting environment could have set the name.
- `none` -- nothing named a dispatcher: the anchor was opened without `--dispatched-by` (or with an empty value), or the workflow session holds neither a dispatched-by nor a held-by link.
- `unrecorded` -- a dispatcher may have been named and wasn't recorded. `named` is the bounded preview the record kept (empty when nothing was named) and `reason` a fixed text: the anchor's own `malformed: not an anchor name`, `self: names this anchor` (see [session anchor](#session-anchor)); `link write failed: store error` or `link not found` when the anchor's creating event names a dispatcher and holds no dispatched-by link to it, the first when the open recorded the link's write as failed and the second when nothing did, as an open cut off before its link leaves it. For either, the next open that continues the anchor writes the link and the anchor reads `dispatched` from then on, but an anchor that closed or was migrated first gets a successor instead and keeps its reason. While the link is missing, the decision lists place the anchor under the dispatcher its creating event names (see `decisions open --at`); `anchor not found` when a workflow session's held-by link names an anchor the store no longer holds, or a session that isn't an anchor; and `recorded before koto tracked origin` for an anchor created by a koto that wrote no `origin` and whose creating event names no dispatcher, since its dispatcher may have been lost.

For an anchor, `via` is the anchor itself, and the answer is the `origin` its creating `anchor_started` event recorded (the first one opened `new`, `reopened` or `successor`; a `continued` event never counts), read together with its dispatched-by link to that dispatcher: with the link there it reads `dispatched`, and without it `unrecorded`, with the reason an `origin_unrecorded` event gives or `link not found`. Only the link to the named dispatcher counts, so a successor's link to its predecessor is never taken for its dispatcher's. An anchor with no `origin` reads as `dispatched` when its creating event's `dispatched_by` names a dispatcher with its link beside it.

For a workflow session, a dispatched-by link of its own comes first, with `via` `null`. Otherwise the answer is the origin of the anchor its held-by link names, and `via` names that anchor. With several links of one kind, the one with the earliest `at` wins (for held-by, the link written when the session was opened). A link whose `at` can be read comes before one whose `at` can't, so a body damaged later never displaces the link written first, and links whose `at` is equal, or both unreadable, fall back to the lowest name.

`ties` is always printed. It lists every session above `via` (above the session itself when `via` is `null`), now or earlier, oldest first; `[]` means koto knows of none. Each entry has:

- `peer` -- the session above, `null` when no name is known.
- `kind` -- `dispatch` (named when the session was opened), `succession` (an earlier anchor of the same agent session), `continues`, `correction` or `adopted` (a later change of dispatcher), or `unknown`.
- `reason` -- on a succession, `clear`, `resume`, `closed`, `migrated` or `skipped` (an earlier anchor that no recorded predecessor leads to). On an `unknown` entry, what isn't known: `predecessor not recorded`, `skipped anchors not checked`, `link of unknown kind`, `dispatcher change not readable`, `bucket not read`, or one of `origin`'s reasons.
- `since` -- since when it has held, left out when that isn't known.
- `replaced` -- on the three changes, the dispatcher before, `null` when there was none.

The command reads through the configured store backend, as `koto status` does, and writes nothing to it. Under the cloud backend it may refresh this host's copy of what it reads, as every read does, but it never pushes to the bucket: where `koto context get` would push this host's newer copy of a key, this command leaves it. A malformed name or a name with no session exits 2; a read that fails otherwise exits 3, a held-by anchor whose log is there but can't be read included, so a store that can't be read is never reported as a lost dispatcher. That includes a bucket that answers but whose list of the session's or its anchor's links can't be read; run the command again. When the bucket can't be asked at all, the command answers from this host's copy and exits 0: `origin` is what that copy shows, which may be out of date, and `ties` ends with an `unknown` entry whose `reason` is `bucket not read`. For a session whose recorded home is another workspace it exits 3 instead, since koto never answers for one from a copy it couldn't check.

#### session reports

Lists the sessions recorded as dispatched from a session: its direct reports.

```bash
koto session reports <name> [--json]
```

A session started with `koto init --dispatched-by <name>` (or given `koto session link <session> --dispatched-by <name>`) writes its dispatched-by link in its own context, and its own process also leaves a small pointer under `<name>`. This command lists `<name>`'s pointers and keeps one only after the named session agrees: its own header carries the session id the pointer records, and it holds a dispatched-by link whose body names `<name>`'s session id (matched by id, so a dispatcher that was moved aside still verifies). It reads `<name>`'s header and pointer directory and, for each pointer, that one session's header and links. It never lists the sessions directory, so its cost grows with the number of reports and not with the store, and it never writes, removes or repairs anything. A pointer that doesn't verify is counted as `unverified` and left exactly as it is.

With `--json` it prints one pretty-printed object:

```json
{
  "v": 1,
  "store": "local",
  "session": "coordinate-1",
  "session_id": "5f0c...",
  "state": "recorded",
  "complete": true,
  "unverified": 0,
  "reports": [
    {"name": "work-on-12", "session_id": "9b21...", "at": "2026-11-03T15:01:02Z", "via": "init"}
  ]
}
```

Each report has `name`, `session_id` (the reported session's own id), and `at` and `via` from its verifying dispatched-by link (`null` when the link has none). `via` says how the link was written: `init`, `link`, `leg`. Reports are sorted by name. Without `--json`, each report prints as one line, `name  via  at`, with `-` for a missing field, then `state: predates_record` for a session that predates the record and `unverified: <n>` when `n` is above zero.

`state` is `recorded` when the session was created by a koto that gives each new local session a directory for these pointers, and `predates_record` when it wasn't; a session that predates the record lists nothing, whatever was dispatched from it. On a `recorded` session an empty list means none recorded, not none dispatched: a session dispatched by an older koto, one dispatched without a dispatcher name, or one started on another host leaves no pointer. `complete` is true only for a recorded session with nothing unverified and no `stop`. A read cut short carries `"stop": "request_budget"` (and the text a `stop: request_budget` line): the session has more than 1,000 pointers, or the read reached its limit of objects or bytes, so the list may be missing reports. The key is left out of a read that wasn't cut.

Only sessions of this host's local store are recorded, and the pointer is written only when the dispatcher is a session of that same store. Under the cloud backend the command reads this host's local copy of the store; no pointer is written for a cloud-backed session. Anyone who can write the store can plant a pointer, so a report is what the named session says about itself, not an authenticated fact.

It exits 0 for every printed result, the empty list included, 2 for a malformed name, 3 when the session or the sessions directory can't be read, and 4 when no session has that name. A refusal prints nothing on stdout and one JSON object on stderr: `{"error", "command": "session reports"}`, plus `"unknown": ["<name>"]` on exit 4.

#### session workflows

Lists the workflows an agent session ran, each with the state it's in, the state changes it made, and how far along it is.

```bash
koto session workflows --harness-session <id> [--json]
```

The read starts at the anchor `koto session anchor open` made for `<id>` (`anchor-<id>`), follows its successors (`-s2`, `-s3` and on) by name, and lists the workflows those anchors hold. An anchor holds a workflow through a pointer under its own `ctx/koto/holds/`, and a pointer counts only when the workflow's held-by link names the same anchor; one with no such link is dropped. A workflow held by several anchors of the family is listed once, under the earliest. The list is ordered by when each workflow was first held, then by name.

`--json` prints one object, at `"v": 1`:

```json
{"v": 1, "harness_session": "1f3c", "store": "local",
 "complete": true, "stop": null, "refused": 0,
 "anchors": [{"name": "anchor-1f3c", "holds": "recorded"}],
 "current": "deploy",
 "workflows": [{"name": "deploy", "session_id": "5a1c0f6e-...", "anchor": "anchor-1f3c",
                "first_held_at": "2026-11-30T09:12:00Z", "read": "ok", "unreadable": [],
                "current_state": "verify", "state_title": "Verify the deploy", "terminal": false, "finished_at": null,
                "transitions": [{"from": null, "to": "plan", "at": "2026-11-30T09:12:00.120Z", "kind": "ordinary", "state_title": null},
                                {"from": "plan", "to": "verify", "at": "2026-11-30T09:20:41.003Z", "kind": "ordinary", "state_title": "Verify the deploy"}],
                "position": {"state": "with_total", "n": 2, "m": 5}}]}
```

- `store` says what the read listed and read. It's `local` on the local backend, the sessions directory on this host. Under the cloud backend it's `bucket`: anchors, holds, links and logs come from the bucket itself, under the workspace prefix of the directory the command runs in, so workflows another host ticked show as the bucket has them. A program that links the reader crate and reads the cloud backend's local copy gets `local_mirror`, which can trail the bucket. On either backend the template and a removed workflow's finished record are this host's own files.
- `transitions` is every state change the workflow's log holds, in order, with `at` exactly as the log records it. `kind` is `ordinary` (the initial entry, an evidence or gate transition, a skip), `directed` (`koto next --to`) or `rewind` (`koto rewind`). `state_title` is the title the workflow's template gives `to`.
- `state_title` on the workflow is the title of `current_state`. Both are `null` when the template gives none or can't be read. A removed workflow's comes from its finished record.
- `position` is `with_total` when the template is one fixed path from its initial state to a single terminal and the workflow is on it: state `n` of `m`. Otherwise it's `without_total`, with `n` the number of states on the route the workflow took (a rewind cuts the route back), or `unknown`, with both null, when the template or the log can't be read.
- `read` is `ok`, `partial` when something couldn't be read (`unreadable` names it: `template`, `log` or `link`), or `removed` when the workflow's state file is gone and only the anchor's pointer is left. A partial entry carries whatever still read: with only the template missing, its state and transitions are there and its position is `unknown`.
- The template is read only from koto's template cache, the one `koto init` compiles into, or from the session's own copy under its content hash, which an inline or imported session keeps. A log that records a template path anywhere else, or one with `..` in it, gets `template` unreadable; that path is never opened and never printed.
- A removed workflow has null transitions. When koto removed it at its terminal and the finished record it wrote then (the one `koto status` answers from) names the session the pointer held, the entry carries that record's state as `current_state`, `terminal: true` and its `finished_at`. With no record, or one written for another session of the same name, those three are null. A record that's there but can't be used (over 64 KiB, not JSON, naming another workflow, or reached through a symlink) leaves them null too, and counts in `refused`. Finished records stay on the host that wrote them, and the read takes nothing else from them: a record's `result` and `execution_dir` never appear, nor do event payloads or context values.
- `first_held_at` is the time the anchor's pointer recorded. A workflow removed and created again under the same name keeps the old pointer, so when the pointer names an earlier session, or names none, `first_held_at` is the new session's own creation time instead, which lists it after everything held before it. Such a workflow never sorts before its old pointer's time, which only matters when a clock was wrong or the pointer's time was forged. A time later than the read's clock sorts as the read's clock, and one that doesn't parse is null and sorts last.
- `current` is the workflow the agent session is in now: of the workflows that read whole (`read: ok`) and whose state isn't terminal, the one with the newest state change. A state change stamped later than the read's clock counts as unknown, so it never outranks one that happened. A partial or removed workflow is never current. It's null when there is none, and when the read stopped at a limit.
- `complete` is true only when the read has no `stop` and `refused` is 0. `stop` says why it isn't: `hop_cap` (more than 1024 anchors in the family), `request_budget` (an anchor holds more than 1000 pointers, or the read reached 4096 objects or 1 GiB in all), `broken_hop` (a successor's name is held by a session that isn't an anchor), `truncated_tail` (the log of an anchor of the family, or of a workflow it lists, [ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line), so what that line recorded is in no entry; a last line that has its newline and can't be read counts too; `current` is still picked) or `pointers_predate_record`. When both of the last two apply, `truncated_tail` is the one named. A read cut at 4096 objects or 1 GiB lists the start of the list a read with no limit gives, in the same order, and each workflow it lists reads exactly as it would with no limit. Each anchor's `holds` says whether it records every workflow it holds: `recorded` for an anchor koto opened as new or as a successor, `predates_record` for one opened by an earlier release or reopened after it was removed. A workflow such an anchor held may have no pointer until it's ticked again under the anchor, so the read says `pointers_predate_record` unless a limit stopped it first or `truncated_tail` is named in its place. `refused` counts holds entries with a name no session can have, pointers that couldn't be read or had a malformed body (over 4 KiB, not JSON, a symlink), and finished records that couldn't be used. In the bucket it also counts a pointer written under another workspace's prefix, which the read never follows. A complete read doesn't prove nothing is missing: a deleted pointer leaves no trace.

Without `--json` it prints one tab-separated line per workflow (its name, its state or `?`, its position as `3/5`, `3` or `?`, and `current`, `past` or `removed`), then `incomplete: <stop>` when the read isn't complete. Control characters in a name or state are escaped. The text form isn't a stable shape; the JSON is.

Every field is always present, `null` where it doesn't apply. A new field, or a new value of an enumerated field, leaves `v` at 1; a field that is renamed, removed or changes meaning raises it.

The command reads the store directly and writes nothing: this host's sessions directory on the local backend, the bucket on the cloud backend, which it only lists and reads (one request per listing page of 1000 entries and one per object, each counted against the 4096).

| Exit | Meaning |
|------|---------|
| 0 | Printed, an empty list included |
| 2 | A missing, empty or malformed id (the rule `session anchor open` applies), or bad usage |
| 3 | The store, or an anchor of the family or its holds, can't be read (a symlinked holds directory included) |
| 4 | No anchor was opened for `<id>` |

Every refusal prints nothing on stdout and one JSON object on stderr, `{"error": "...", "command": "session workflows"}`, with `"unknown": ["<id>"]` added for exit 4. That differs from the older `koto session` reads such as `session origin`, which print their refusals on stdout. A workflow that can't be read never fails the command; its entry says what's missing.

#### session replace

Replaces a session with a successor that carries its work. The successor takes the session's name and a new session id; the old session is sealed and kept beside it as `<name>_r<k>`, the lowest `k` free.

```bash
koto session replace OLD [--as NEW] [--restart [--template PATH]]
    [--expect-state STATE] [--execution-dir DIR] [--wait SECS]
    [--from DIR] [--trust-template] [--child-gone NAME]...
```

OLD must stand alone. Before writing anything the command looks for every tie and refuses with all of them at once, as `replace_not_alone` (exit 2) with a `ties` array, one `{kind, session?, detail}` per tie:

- `child`: a session below OLD is running, or waits to promote its result to a request leg. Under the cloud backend this includes a child running on another host (below);
- `child_missing`: under the cloud backend, OLD's log registers a child the bucket has no log for (below);
- `dispatched`: a session OLD dispatched is still running;
- `parent`: OLD is itself a child;
- `request_leg`: OLD is bound to a request leg that is still open, or opened a request that is still open;
- `question`: OLD raised an open question or holds something of one, or an open question waits on it;
- `waiter`: OLD has a wait in effect, or another session's wait in effect names it;
- `background`: a background run is in flight or never settled, or OLD is queued on a pool;
- `copies`: OLD holds something in an area a replace doesn't carry yet, one tie per area, named in `area`: `koto/children` (decision copies its children sent it, or that it took over from a run it superseded), `koto/children-start-complete` (the marker that its predecessor's copies arrived) or `koto/children-start-owed` (the signal that they're owed).

There's no way round a `copies` tie yet. The children's area and the completion marker stay for as long as OLD does, so waiting or running the replace again doesn't clear them, and deleting them would lose the decisions they hold. A session that has them can't be replaced until a replace carries them ([koto#1155](https://github.com/tsukumogami/koto/issues/1155)). These areas are read again just before the seal, since a copy arrives without a line in OLD's log: one that landed during the copy refuses `replace_not_alone` with `stage: "sealing"` and nothing sealed.

The successor gets OLD's context keys, each checked against the last `context_added` the log holds for it (a key the log cleared isn't carried), OLD's decisions, and a copy of every entry another session recorded aimed at OLD's ids, under `ctx/koto/copies/<recorder id>/`. Host-local keys, continues and closes links, anchor keys and the supersede-carry marker stay behind. Its header lists OLD in `absorbed`, after whatever OLD had absorbed itself, with `from` and `until` times, the `through_seq` of the cut, the holder at the cut, who ran the replace and the package digest; `koto session chain` lists those ids in order, and every earlier session's decisions and answers read in the successor with the earlier sessions gone. The successor runs in the current directory, or `--execution-dir DIR`.

Without `--restart` the successor's log is OLD's events followed by a `session_absorbed` event, so `koto next` continues from the same state. With `--restart` it starts fresh at the template's first state, or at `--template PATH`'s, with OLD's variables; OLD's whole log and compiled template are kept under `archive/<old id>/` and named on the `session_absorbed` event. When OLD's log is missing a piece no `koto next` has shown, the output of a `--restart` also has `tail_cut`, and `tail_cuts` when there are several. `--as NEW` puts the successor at NEW instead and leaves OLD sealed under its own name.

The copy is built in `.replace-<name>-<id>/` beside the store's sessions and checked part by part against its index. Only then does the command take OLD's tick lock, state lock and context-manifest lock, waiting up to `--wait` seconds (default 10), check that OLD's log is still exactly the copied one, and seal it with a `session_superseded` event marked `replaced: true`. From then on every write to the sealed session is refused with `session_superseded` naming the successor, and a writer that was queued on one of its locks is refused rather than writing into the successor. The successor is swapped into the name in one step, so the name never goes missing. A kill before the seal leaves OLD as it was, and the next run removes the dead copy (`swept`); a kill after it leaves an attempt the next `koto session replace OLD` finishes, reporting `resumed: true`. The successor's name is checked again just before the seal, so a session that took NEW during the copy refuses `replace_name_taken` with nothing sealed. A session that takes the name after the seal is never written over: the command refuses `replace_name_taken` with `sealed: true` and keeps the successor in the `.replace-` directory. Free the name and run the same replace again to finish. `koto session cleanup <name>` frees it by deleting the session there, so finish or save that one first. Two replaces of one name on one host run one at a time: the second waits up to `--wait` and refuses `session_busy`, or, when the first replaced the same point of the log it read, exits 0 with `winner` naming the successor.

stderr shows one line per stage, `koto session replace: <stage> <n>/7` (`checking`, `sweeping`, `copying`, `verifying`, `sealing`, `carrying`, `releasing`), then `koto session replace: successor <name> <id> at local:<name>`. stdout prints:

```json
{"replaced":true,"successor":{"name":"n","id":"...","place":{"prefix":"local","name":"n"}},"source":{"name":"n","id":"...","sealed_at":"n_r1"},"restart":false,"template":"unchanged","resumed":false,"swept":0}
```

A refusal prints `{"error":{"code","message","sealed","stage",...},"command":"session replace"}`, with `successor`, `next`, `ties` or `children` where they apply (`next` is the command to run again, with every option you gave, quoted for a shell); [the error-code reference](../reference/error-codes.md#session-replace) lists the codes.

Under the cloud backend the bucket is the copy that counts. The command reads OLD's log, its listing and every part it copies from the bucket, never from this host's mirror, and refuses `replace_unreadable` when an object is missing or differs from what the log says (exit 3), or when the bucket can't be reached (exit 1, so run it again). It also reads, from the bucket, the log of every child OLD's log registers, and of every child those registered, so a child running on another host is a `child` tie even when this host has no copy of it. It looks for them under the prefix OLD is read from, the places OLD's earlier sessions lived, the workspaces OLD was imported from, and this workspace. When OLD was moved aside by a later run of its name (`run` to `run_r1`), its children moved with it and its log still has their old names, so each is looked for by session id under the old name and then under the new one (`run.a`, then `run_r1.a`), and a child found under the new name is reported by it. A child whose log can't be read refuses too, as `replace_unreadable` naming it, or as one more `child` tie when there are others. The other ties are read on this host alone: a request leg, a wait, a dispatched session or a question that only another host holds isn't seen.

A registered child the bucket has no log for is a `child_missing` tie, unless OLD's log already records its result. The tie names the prefixes it looked under, and when the name was given to more than one session, how many session ids it has and which of them are missing. The child may have been removed, or it may still be running on a host whose uploads fail; the bucket looks the same either way. Check the host that ran it, and anything it started. Once you know it has stopped, pass `--child-gone NAME` with the name the refusal printed, once per child; it speaks for every missing session of that name. The flag takes only a child that is missing: a name that is running, finished or not registered below OLD refuses `replace_child_not_missing` (exit 2), one that can't be read refuses `replace_unreadable`, and `children` lists each refused name with its `status` and `detail`. One refused name refuses them all, with nothing written. The named children are read again just before the seal, so one that reaches the bucket in the meantime refuses with nothing sealed. That still leaves a gap: koto can't see an upload another host has yet to make, so for such a child the flag is your word that it has stopped. The names are printed as `children_gone` and kept on the successor's `session_absorbed` event. When a missing child had children of its own, koto can't list them. If OLD's log records that child's result there is no refusal at all, so a child it left running goes unreported. Replacing the successor later asks about the same missing child again, except after `--restart`, whose log starts without the old registrations.

The successor gets its own place in the bucket: the prefix is the first 16 hex characters of the SHA-256 of its session id, so it never shares objects with OLD, which stays sealed at its own prefix and name (`sealed_at` is `<prefix>/<name>`). `--as NEW` puts the successor at NEW under the current workspace's prefix instead, after claiming the name with a create-only `<prefix>/NEW/replace-target.json`; a claim another replace holds refuses `replace_name_taken`, and so does anything else already at that place. That includes the marker of a session that moved to another workspace and the records left by one that another session continues, which stay after a cleanup: the message says which it found. A session this host holds at the successor's name, NEW or a kept OLD, is never written over or deleted unless it's OLD itself or one OLD replaced. That covers a session whose upload never reached the bucket. Found before the seal, it refuses `replace_name_taken` with nothing sealed. Found after it, the refusal says `sealed: true`, the successor is kept in the bucket, and the same command finishes once the name is free on this host. `koto session cleanup <name>` frees it and leaves the successor in the bucket. If a replace is killed while it's swapping this host's copy, the next replace of OLD puts back the session that held the name; when the successor has been used since, it refuses with the same code and names the directory that holds that session's only copy. `--from DIR` replaces the copy of OLD that belongs to the workspace at DIR and puts the successor under this workspace's prefix, and `--trust-template` takes OLD's compiled template from the bucket, checked against the hash in its log, when this host doesn't have it cached.

Its first write is a create-only attempt record, `<prefix>/OLD/replace/<id>.json`, naming the host, the cut and the options; a run killed at any point before its release leaves that record, and the next `koto session replace OLD` from the same host finishes the attempt (`resumed: true`), or removes it when OLD moved on or `--child-gone` no longer names the same children. A run killed after this host took the successor keeps this host's copy, with anything written to it since and any upload it still owes the bucket, and deletes only the attempt's records: it never fetches the successor again. If the attempt's record can't be deleted then, the next run deletes it. A re-run may leave out the `--as` the attempt was given, but one that names another `--as` refuses `replace_source_sealed`, with `next` naming the command that finishes the earlier attempt. A successor that kept OLD's name is replaced again the same way, at a prefix of its own. An attempt whose files can't all be deleted keeps its record, so a later `koto session replace OLD` deletes the rest. The seal is a conditional PUT of OLD's log on the ETag the command read, so an event another host appended after the cut refuses it and the attempt is deleted; two hosts replacing at once land one seal, and the other exits 0 with `winner`. Just before the seal the command reads the bucket's version floor, and seals only when the floor is at least the release whose readers honour a replace: otherwise it refuses `replace_floor_unmet`, keeps the attempt, and seals nothing. An import of OLD that lands after the seal withdraws it: the command appends a `seal_revoked` event to OLD's log, deletes the successor, and refuses `replace_source_migrated`, since the imported copy is the live one. A bucket that doesn't support conditional writes refuses `replace_unsupported` before anything is written. `--offline` and `--allow-store-mismatch` are usage errors (exit 2): a replace is only as good as its reads of the bucket. Under the local backend, `--from`, `--trust-template` and `--child-gone` refuse `replace_unsupported`; there a child the store doesn't hold was removed, and is no tie.

Every other host in the workspace reaches the successor by the name alone. The first pull of a command that names OLD reads the seal's `place`, and from the second replace on the newest `name_forwarded` line on the name's first log, and walks to the live session. A place is taken only when it checks out: its name is OLD, since every replace walked kept the name, and its prefix is the hash of the session id the seal or forward names, or the workspace's own; its log carries that id and names OLD's first place as its `root`; its last `absorbed` entry carries the package digest the seal names and the session the seal was read from (for a forward, the first session's id anywhere in `absorbed`); and it has been released. This host's copy is then swapped for the live log, with nothing of the old copy's context left beside it. The walk costs a host at most two requests more than the same command on a session never replaced (four from a copy of an older successor), once, and nothing from the next command on. A place that doesn't check out, holds no log, comes round again or lies more than the hop limit away refuses `session_follow_refused` (exit 2) with the `place` it stopped at, and changes no copy. A successor still pending refuses `session_replace_pending` with `next`, `koto session replace OLD`, to run again on the host that started the replace: that run releases the successor, even after a pending header was planted on it again. A copy holding writes the bucket never took is kept whole at `.kept-follow/<name>-<session id>` under the sessions directory (`<name>-unknown-<time>` when the copy's session id isn't one koto would generate), the command says where on stderr, and it runs on the live session. The name and prefix are checked before koto reads the place at all. A command that read OLD before another host replaced it and then writes refuses `session_superseded` naming the successor's id and `place`, and writes nothing; the next command follows. With OLD's first log removed by hand, a host with no copy finds the successor through the name index, by a copy under a synthetic prefix whose `root` is this workspace's. From another workspace the command still refuses `session_unlocated`, and its message and `locations` name the live session's place.

Only a command that names OLD follows it. koto's own reads of other sessions (a parent's status, the tie scan, retention) read the sealed log as replaced. A fleet walk from a seat (`koto decisions open --at`) shows a child or held workflow that was replaced at its live session, and lists one it can't reach as unread, saying so; an answer delivered with `koto decisions answer` to a replaced asker reaches the live one.

#### session update

Changes a session's settings: its intent, the directory its commands run in, or the environment they run with.

```bash
koto session update <name> [--intent <text>] [--execution-dir <dir> [--children]] [--refresh-environment]
```

Give at least one of the flags; with none, clap refuses the command with exit 2. `--intent` appends an `intent_updated` event, replacing the last description. `--execution-dir` is for a checkout that moved, or a session whose directory was deleted.

The directory change is a setting, not a move. The session keeps its id, its name and its place in the bucket, and no later write from any directory is refused because the directory changed. The new directory must exist and be a directory, and it's stored canonical; one that names nothing or names a file is refused on stderr, exit 1, with nothing written. The old directory needn't exist, so you can point a session at its new checkout from any directory. An `execution_dir_changed` event records `from` (absent when the session recorded none) and `to`, and it's written before the header's `execution_dir`, so a crash between the two leaves a visible record of the change; running the update again finishes it. `origin.anchor` doesn't change: it names where the session was created, not where it runs.

```json
{"name":"deploy","updated":true,"execution_dir":{"from":"/home/dev/repo","to":"/home/dev/work/repo","changed":true,"left":["deploy.build"]}}
```

`execution_dir` appears only when `--execution-dir` was given. Setting the directory the session already has appends nothing and prints `"changed": false`.

`left` names the session's live children (those not in a terminal state) whose directory isn't the new one, sorted: the ones the change leaves running where they were. It's an empty array when there are none. Pass `--children` to change theirs too. Each gets its own `execution_dir_changed` event, and under the cloud backend its own home pointer. They're listed under `children`, each as `{"name", "from", "to", "changed"}`, and `left` is then empty. Only direct children count: a grandchild is neither changed nor named, and a terminal child is left as it was. `--children` needs `--execution-dir` (exit 2 otherwise). A carried child with a `background: true` run in flight refuses the whole update, as the parent's own run does, before anything is written.

A `background: true` run of the session still in flight refuses the directory change with `background_run_in_flight`, exit 2, and the body adds `run_id`; let the run finish, or cancel it, then run the update again. A tick in progress is waited for, within the same bound one tick waits for another; past it the update refuses with `concurrent_access`, exit 1, having written nothing. An unknown session name exits 1 on stderr.

Under the cloud backend, a session whose header doesn't record its bucket prefix (one an older koto created) has the prefix it lives under now recorded first, so the change can't move it; a header with no origin at all gets one, anchored at the directory the session had at that point. When the new directory's bucket prefix isn't the session's own, the update writes a home pointer under it, so a second host running from the new directory finds the session by name. The [cloud sync guide](cloud-sync-setup.md#changing-a-sessions-directory) covers the rest.

`--refresh-environment` records the command environment again, from the shell you run it in. Use it when a recorded `PATH` directory, `HOME` or `XDG_CONFIG_HOME` went stale, or the session should run with different values. It records `PATH`, `HOME` and `XDG_CONFIG_HOME` under the same rules as `koto init` (relative and empty `PATH` entries dropped, a value carrying a credential recorded unset) and keeps the record's `pass` list. An `environment_refreshed` event names the variables whose value changed and the dropped `PATH` entries, never a value, and it's written before the header's `command_environment`. A record that comes out the same appends nothing. A session created with `--legacy-environment` has no record to refresh and is refused, exit 2, with nothing written. The tick lock is waited for as for a directory change.

```json
{"name":"deploy","updated":true,"environment":{"changed":["PATH"],"dropped_path_entries":["node_modules/.bin"],"unset":[]}}
```

`environment` appears only when `--refresh-environment` was given. Both flags in one call apply the directory change first and the refresh second, each with its own event; either alone leaves the other's field as it was.

#### session rebind

Deprecated: use [`koto session update --execution-dir`](#session-update). It will be removed in a later release.

```bash
koto session rebind <name> [--to <dir>]
```

`koto session rebind <name> --to <dir>` does what `koto session update <name> --execution-dir <dir>` does, with the same checks, refusals and exit codes; a refusal's `command` is `"session rebind"`. Without `--to` it takes the current directory. It prints the object it always has, where `rebound` is false when the session already had the directory and nothing was written:

```json
{"name":"deploy","rebound":true,"from":"/home/dev/repo","to":"/home/dev/work/repo"}
```

It logs the change as an `execution_anchor_rebound` event, not `execution_dir_changed`, because callers of the old command find a session's directory by the latest of those events. Both events record the same change (see the [session feed](../reference/session-feed.md#execution_anchor_rebound)). Live children left in another directory aren't named, and there is no `--children`; use `session update` for those.

Each run prints one line on stderr naming the command to use instead, which changes neither stdout nor the exit code, and is recorded for [`koto old-forms`](#old-forms).

#### session cleanup

Removes a session directory and all its contents. Idempotent -- succeeds even if the session doesn't exist.

Under the cloud backend it deletes the bucket's copy first and this host's copy last. A copy that still owes the bucket a required object (see `koto session flush`) is refused before any delete, since it's the only whole copy. When the bucket doesn't confirm the removal, the session stays on this host and the command exits 3 with `code: "removal_unconfirmed"`, `applied: false` and `reason` (`owed`, `delete_failed`, `listing_failed` or `copy_unreadable`); see the [error code reference](../reference/error-codes.md#removal_unconfirmed-and-session_lookup_failed). The bucket's copy is deleted only when it's the session this host held as the command started. Another session's copy under the name stays, and so does either side of a `koto session replace` that hasn't finished; this host's copy is removed all the same, with a warning. Run the replace again to finish it. Before its own objects go, the delete removes every attempt to replace the session that hasn't sealed, record and place alike, since none can seal once the session's log is gone; it removes an attempt's place only when that place holds the attempt's own pending log, or nothing at all under a prefix made from the attempt's id. A session a replace sealed keeps its tombstone in the bucket, the sealed log and `ctx/koto/packs/replaced`, so the name's history still reads. Under the local backend cleanup first removes the `.replace-<name>-<id>/` staging of every replace of the session that can never finish; a sealed one still to finish is kept for the replace to finish. A session's last `koto next` removes it the same way, after pushing its own writes; when that removal fails, the tick still exits 0 and reports `"retention": {"retained": true, "reason": "removal_unconfirmed"}`.

```bash
koto session cleanup <name> [--force]
```

When the session is a finished child its parent registered and hasn't collected yet, cleanup first appends the child's `child_completed` to the parent's log, under the parent's lock, so the parent's `children-complete` gate still reports the result after the child is gone. When the parent can't be written, the child is still removed, the command exits 0, and a warning on stderr names the parent; the gate then reports the child with `child_missing: true` and `result_lost: true`. A running child, one already collected, and a session no parent registered are removed with nothing written to a parent.

When it removes a session, it also deletes a finished record a crash left under the name; on a name koto already removed itself it removes nothing, and the record stays the `koto status` answer.

Under the cloud backend, removing a session leaves its name in the bucket's name index: the entry `koto-names/<name>/<prefix>` stays, readable by anyone who can list `koto-names/`, until an operator runs `koto session index audit --prune` (see [session index](#session-index)). Keep that in mind when you remove a session because its name shouldn't be seen. This is the manual equivalent of the removal `koto next` performs at a terminal state, and the way to remove a session koto kept: one at a failure terminal, or one ticked with `--no-cleanup`. It removes only the named session; a kept parent's kept children are left for `koto workflows --orphaned` and `koto workspace prune`.

An explicit removal still removes when the retention rule would keep the session, and says what it broke, unless it would orphan a question (below). Just before removing, it judges the session's hierarchy (see [session hierarchy](#session-hierarchy)) and lists every other live member under `live_members`, each with its `kind` (`koto_session` or `anchor`) and, for an anchor, whether it is `observed`. The removed session itself is never named, nor is a member kept only for the open questions it holds, and a session nothing alive keeps gets an empty list, including one kept only because its retention hasn't passed. A non-empty list also prints a warning on stderr. When the sessions directory can't be read, the session is still removed, the list is empty, and `live_members_error` says why. A malformed retention setting falls back to the defaults here, with a warning, so it never blocks a removal.

```json
{"name": "worker", "cleaned_up": true, "children": [],
 "live_members": [{"name": "coord", "kind": "koto_session", "observed": false}]}
```

`koto cancel --cleanup <name>` does the same after appending the cancel: its output gains `live_members` (and `live_members_error` when the judgment failed), naming every other live member of the cancelled session's hierarchy, such as a dispatcher that is still running. A `koto cancel` without `--cleanup` removes nothing and carries neither field.

Don't use `--cleanup` on a child whose parent is still waiting for it, and don't clean up a cancelled child before its parent's batch has ended and no `retry_failed` will open it again. The parent counts a cancelled child as failed only while the child's session is there. Once it's gone, the parent reports the child as missing and waits for it again.

Both also remove a session the [continues relation](#continuing-a-session) keeps, exit 0, and say what they passed over: the output carries `relation_keepers` (and `relation_unreadable`) as a prune entry does, and stderr prints one `kept: continued by <keeper> (<standing>)` line per keeper.

Both remove a session whose log is missing a piece no `koto next` has shown, exit 0, and warn on stderr: `warning: the log of session 'worker', now removed, was missing a piece: 57 bytes after the event with seq 12 were an unfinished line and were cut off; check whether the last command before that did its work` (see [a log that ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line)).

A pinned session is refused: both commands exit 2 with code `pinned` (or `pin_unreadable`), name the pin's reason, setter and time, and change nothing, so `koto cancel --cleanup` doesn't cancel it either. Unpin it first with `koto session unpin <name>`. A migrated source is the exception: `koto session import` carried its pin to the moved copy, so the source's pin keeps nothing and cleanup removes it, while `koto session unpin` refuses it. If an older release ran the import, check that the moved copy is pinned before removing the source. Under the cloud backend a bucket that can't be checked for a pin refuses with exit 3, code `bucket_unchecked`.

**A session an open question depends on.** `koto session cleanup <name>` refuses a session that holds one of four things: an open question it raised (`raised`), the answer in effect for a question whose raiser is still in the store (`answer`), a pass-up that counts and that an open question's current addressee rests on (`pass_up`), or a person's answer that reads `verified` on this host (`person_answer`). It also refuses a superseded run that a later session of its run counts through: that session holds the answer in effect for a question, or a pass-up or carry an open question's current addressee rests on, and the entry counts only because that session continues this one, as an answer to a question waiting on a superseded run, or on an anchor its run took over, counts from the successor (`continued_answer`, `continued_pass_up`). This holds for a run in the middle of a longer succession too. Its entry in `questions` adds `by`, the later session of the run whose entry the hold rests on (the one that passed the question up, when the answer in effect was written by the session it passed it to), and `raiser`, the question's raiser, and the message names both. The hold lifts by itself once the question's raiser is removed. Answering or passing the question again doesn't lift it, since what is written next counts through the same succession. For `continued_pass_up` the raiser withdrawing the question lifts it too, and the question then reads withdrawn; a question already answered can't be withdrawn. After `--force`, the question waits on the removed run again, the later sessions of the run are refused as not its addressee, and only its raiser can close it or pass it to a person. Every prune keeps such a run the same way while the raiser and `by` stay (see [session prune](#session-prune)). Open, counted and in effect mean what [decisions answer](#decisions-answer) says they mean, judged as the cleanup runs; cleanup adds no rule of its own. A `person_answer` hold asks none of them: it stands whether or not the question is open, the answer is still in effect or the raiser is in the store. Its entry in `questions` adds `answer`, the answer's identity (the holding session's id and the answer's decision id), beside the `question` it answered, and the message names both. The refusal is decided before anything is stopped, written or removed, exits 2, and prints:

```json
{"error": {"code": "holds_question",
  "message": "session 'A' wasn't removed: it raised the open question 58eabc99-.../000000000001 (removing it loses the question itself: no open read returns it once its raiser is gone). Answer, reverse or pass the question first, or remove the session anyway with: koto session cleanup A --force",
  "session": "A",
  "questions": [{"question": "58eabc99-.../000000000001", "held": "raised"}],
  "force_command": "koto session cleanup A --force"}}
```

A pinned session is refused for its pin first, with code `pinned`, with or without `--force`. `koto cancel <name> --cleanup` on such a session is refused with the same error before the cancel is written, so the session isn't cancelled either; its `force_command` is the cleanup command above. Holds are matched by identity, never by name, and these hold nothing: a question its raiser withdrew or settled, so the raiser is removed without `--force` (and at its terminal tick); an answer that reads `counted` false, such as a session's answer from a session the question doesn't wait on; an answer that counts but doesn't govern, so when a person's verified answer outranks a session's, the session holding the person's answer is refused with `held: "person_answer"` and the session holding the outranked answer is removed without `--force`; a session's answer, or a person's answer reading remote here, whose raiser is no longer in the store; a pass-up that reads `counted` false, which no open question rests on; and a pass-up of a question since closed. So a raiser and a session that answered it can both be removed without `--force`, raiser first; a session holding a person's verified answer never can. The check reads the session's own decisions, and scans the local store only when they hold a question or an answer or pass-up aimed at one; it never asks the bucket.

A session holding the only copy of a removed child's undecided question or need is refused with the same code, by cleanup, `cancel --cleanup` and `--replace-terminal` alike. The error carries `orphaned_copies`, each `{"identity", "kind", "child"}`, and its message names each item and says to take it over with `koto decisions inherit <identity> --in <name>` or close it with `koto decisions dismiss <identity> --in <name>` first. After an inherit, the session holds the item as its own open question and is kept for that until it's closed. [Session retention](session-retention.md) says which session may settle an item when the one holding the copy was moved aside by `--replace-terminal`, or when the child is on another machine. Copies that can't be read refuse too, listed in `copies_unreadable`. `--force` removes the session, adds the same fields to the output, and warns on stderr that no record of the items is left.

So is a session that owes its parent a copy of one of its decisions, or whose copies were never checked or were refused. The error carries `owed_copies` (the decisions' identities), `copies_unchecked` and `ensure_command`, each only when it applies, and its message names the owed copy and says to deliver it with `koto session ensure <path>` first. `--force` removes the session anyway, adds the same fields, and warns that nothing was delivered.

When koto can't tell, it refuses too. If the session's own decisions can't be read, or a question one of its answers or pass-ups points at can't be read in the raiser's session, both commands refuse without `--force` with code `holds_question` and exit 2, and the message names what couldn't be read: the session's decisions, or the raiser and the question's identity. `--force` removes it as below. `koto init <name> --replace-terminal` makes the same check on a finished predecessor and refuses with the same error instead of moving it aside (see [entry flags](#entry-flags)).

Under the cloud backend the check for questions reads only the local store; only the check for a removed child's copies asks the bucket, where that backend writes them. A host that has the answering session but not the asker sees no hold, since as far as its store knows the answer's raiser is gone, and cleanup there deletes the local and bucket copies as it always has. A person's answer reads `verified` only on the host that verified it, so a host where it reads remote judges it as a session's answer, and a cleanup there deletes the bucket copy too.

`--force` removes the session anyway, exits 0, and adds `orphaned_questions`, one object per question in the same shape as `questions`, beside `live_members`. stderr carries one warning per question, saying what the removal lost.

```json
{"name": "B", "cleaned_up": true, "children": [], "live_members": [],
 "orphaned_questions": [{"question": "58eabc99-.../000000000001", "held": "answer"}]}
```

A cleanup of a session that holds nothing prints what it always printed, with or without `--force`: `orphaned_questions` appears only on a forced removal that orphaned a question, and lists a person's verified answer it removed with `held: "person_answer"` and its `answer`. The reads then show what a forced removal left. Removing the session holding the answer in effect hands the question to the next entry that counts; when none does, the question reopens: `koto decisions open` returns it again, the raiser's `koto next` has no `questions` key, and its terminal tick keeps it for `open_question` again. Removing the session holding a pass-up returns the question to the addressee it had before, with `addressees` one shorter. Removing a run held for `continued_answer` or `continued_pass_up` puts the question back on the removed run: it reads open again, or goes back to the addressee it had before the later session's pass-up or carry, and only its raiser can then close it or pass it to a person. Removing the raiser drops the question from every open read, while the answers and pass-ups aimed at it still list in their holders with `koto decisions list <holder> --format v1`.

#### session pin

Pins a session so no removal by rule takes it, until it is unpinned. The [session retention guide](session-retention.md) covers what a pin keeps and which releases honour it.

```bash
koto session pin <name> --reason <text>
koto session unpin <name> [--reason <text>]
koto session list --pinned [--json]
```

`koto session pin` prints `{"name", "pin": {"reason", "set_by", "set_at"}, "store"}`, with `store` `"local"` or `{"cloud": "<bucket>"}`, and exits 0; a session already pinned keeps its pin and prints it. It refuses with exit 2, writing nothing, a reason that is blank, longer than 500 characters or holds a control character (`invalid_reason`), a name with no session (`no_session`), an anchor, a close record or a migrated source (`not_pinnable`), and a session whose pin can't be read (`pin_unreadable`). Under the cloud backend the pin is written to the bucket as its own object and nothing else; a write the bucket refuses exits 3 (`pin_not_pushed`) and leaves no pin anywhere, and a bucket that can't be listed exits 3 (`bucket_unchecked`).

`koto session unpin` prints `{"name", "released"}`: the release record (`released_by`, `authority`, `authority_at`, `authority_source`, `reason`, `released_at`, and the released pin's `reason`, `set_by` and `set_at`), or `null` when the session held no pin. A call with no `KOTO_ANCHOR` may unpin. Under an anchor it needs the `release-pin` authority that anchor's agent session was handed at its start, and is refused otherwise with exit 2, `authority_required`, naming the authority and the anchor. Under the cloud backend the release record and the pin's removal are the bucket's objects; either one failing exits 3 with the pin still in force.

`koto session list --pinned` lists every pinned session, sorted by name, with its pin or `pin_unreadable`, whether it is `running` or `finished`, and `source`. Under the cloud backend it also lists sessions pinned in the bucket, with `source: bucket` and `state` `unknown` when this host holds no copy; when the bucket can't be listed it prints this host's pins as `{"pinned": [...], "bucket_unchecked": {"error"}}` and exits 3.

#### session prune

Removes finished sessions as a set, after showing the set first.

```bash
koto session prune [--execution-dir <dir>] [--older-than <age>] [--all]
koto session prune --apply --plan <token>
koto session prune --apply (--execution-dir <dir> | --older-than <age> | --all)... [--confirm-short-retention]
koto session prune --migrated-from <workspace> [--apply [--plan <token>]]
```

Without `--apply` nothing is removed. The command prints the finished sessions and finished records it would remove, every session it keeps with the rule that keeps it, the stale anchors it found, and a plan token, and stores the would-remove list as `.prune-plans/<token>.json` under the sessions directory (a private file in a private directory; a preview removes stored plans older than a day).

**Optional flags:**
- `--execution-dir <dir>` -- Only sessions whose execution directory is `<dir>` or lies under it, matched the way [session list](#session-list) matches it.
- `--older-than <age>` -- Only sessions that stopped at least `<age>` ago: a whole number and a unit, `s`, `m`, `h` or `d`, such as `30d`. The age is measured from the stop instant the retention engine reports for the session (the transition into its terminal state, its trailing cancel, or an anchor's close), not from its last event, which a later read or context write moves. A session that hasn't stopped is left out.
- `--all` -- No filter: every session is judged. A preview without filters already covers them all; `--all` is what an `--apply` without `--plan` names when no other filter is given.
- `--apply` -- Remove instead of previewing.
- `--plan <token>` -- With `--apply`, remove only sessions the preview that printed `<token>` listed.

Every session is judged by the retention rule over one scan of the store, with one set of [retention settings](#config-keys-reference) and one `now`: the same judgment [`koto session hierarchy`](#session-hierarchy) prints. The filters narrow which sessions are candidates, never which sessions count as members of a hierarchy: a finished session dispatched by a session that is alive in another execution directory is kept, and named, whatever the filters select. A candidate is kept, and listed under `kept` with the first rule that applies, when:

| Rule | Keeps a session that |
|------|----------------------|
| `p` | holds a pin, readable or not (see [session pin](#session-pin)). The entry carries `kept_by_pin` and `pin` or `pin_unreadable`, and a `hierarchy` object when the hierarchy is kept as well. A pin keeps its own session only. Under the cloud backend a preview checks the bucket for each session it would remove, and the apply checks again just before each delete: a pin object there keeps the session (`source: bucket`), and a bucket that can't be checked keeps it with `bucket_unchecked` |
| `a` | is alive: a koto session that runs, or can't be read (its header, log or template is unreadable, or its directory is a symlink), or an anchor that is open |
| `h` | belongs to a hierarchy the retention rule keeps: another member is alive, `retention.keep` hasn't passed since the hierarchy's release instant, or something in it can't be read (a malformed link, close record or `chain/parent`, an unreadable log, a timestamp more than five minutes in the future, or any session's header, which could name any other) |
| `r` | is continued by a later session ([continuing a session](#continuing-a-session)) that has standing of its own, directly or through the sessions continuing it: a pin, alive, or `retention.keep` not yet passed since its own stop; or a relation naming it can't be judged. The `detail` is `kept: continued by <keeper> (<standing>)`, with `via <path>` when the keeper is further down the chain, and the entry carries `kept_by_relation`, `relation_keepers` and `relation_unreadable`. An entry kept by `p`, `a` or `h` that the relation keeps too carries the same fields |
| `l` | has a log that is missing a piece: it [ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line), or one was cut off it and no `koto next` has shown that yet. The `detail` is `kept: its log is missing a piece; koto next <name> shows where` |
| `d` | has a `chain/parent` context key that isn't exactly one session name |
| `e` | is bound to a request leg that is still waiting, or whose leg pointer or request can't be read |
| `o` | (with `--allow-store-mismatch` only) belongs to another store, and this host's copy still owes that store writes it hasn't confirmed: removing it would lose them |
| `g` | under the cloud backend, has a remote copy that may be newer: a pushed log longer than the local one, a `version.json` ahead of or diverged from the local one, or a remote copy that can't be checked |

A session's name keeps nothing. The earlier rule `f`, which kept every session whose name starts with `coordinate-`, is retired: a coordinator's finished session is kept by the rules above like any other, most often by `r` while its successor continues it (see [Session retention and pins](session-retention.md#coordinator-sessions-and-the-retired-name-rule)). Rule `h` replaced the earlier rules `b` and `c`, which looked one reference away: it keeps the whole hierarchy, joined through links, `parent_workflow`, `chain/parent` and answers or pass-ups aimed at a question. Its `detail` is the rendered verdict: the live members keeping it, each with its kind and whether an anchor is observed; the members holding an open question, each with the questions' identities (a stopped session kept for its own open question is listed here under `h`, not as alive under `a`); the members holding a person's verified answer, each with the questions it answered; or the release instant, the member and close kind it came from, and when the retention passes; or what can't be read. The entry also carries a `hierarchy` object, the JSON `koto session hierarchy <name> --json` prints for the same judgment. Rule `a` carries it too. Since the engine taints a hierarchy whose `chain/parent` is malformed, rule `h` usually keeps such a session before `d` is reached. A close session whose anchor stays in the store (kept, or left out by a filter) is kept by `h`: a close session goes only with its anchor, which would otherwise read open again. A request that no longer exists releases a session bound to it. Everything the rules read is on this host (the sessions directory, and the request store for rule e) except rule g. Without a remote `version.json`, rule g compares only the pushed log's length, so a remote log that diverged without growing longer than the local one isn't caught.

**Answers and pass-ups whose question stays.** A filter can pick some members of a component and not others, so `--older-than` and `--execution-dir` could otherwise remove a session holding an answer or pass-up and leave the question's raiser behind. They don't: a session holding the answer in effect for a question, or a pass-up that counts and that an open question's current addressee rests on, is kept and listed with a detail naming the question whenever the question's raiser isn't removed in the same run. When the raiser goes in that run too, both are removed. `--all`, which judges every session, removes them together once their hierarchy is released.

**A person's verified answer.** A session holding a person's answer that reads `verified` on this host is a keeper of its hierarchy with no expiry, so no prune removes it or its hierarchy, under any filter or with `--all`, however long ago it stopped: it's listed under rule `h` with a detail naming the questions it answered. `koto session cleanup <name> --force` is the only way to remove it; a later prune then removes the rest of its hierarchy once that hierarchy is released.

**Sessions of another store.** A candidate whose header records a store other than the one this process resolved (a cloud session seen from a process on the local backend, say) refuses the whole run with `store_mismatch`, exit 3, before a plan is stored or anything removed. With `koto --allow-store-mismatch session prune ...` such a candidate is judged by the same rules as any other; one that is removed goes from this host only, with no request to either store, after a `store_exception_recorded` event is appended to its log. Each is listed under `store_exceptions` as `{"session", "recorded", "resolved"}`. `--offline` is refused with `invalid_usage`, exit 2.

**Stale anchors.** An observed anchor past `retention.stale_after` since its last activity keeps what it holds, and the prune closes nothing. Each one any judgment names is listed under `stale_anchors`, with the `close_command` that closes it by hand, `koto session anchor close --key='<marker>' --harness-session='<id>'`, its real values filled in, the same command `koto session hierarchy` prints; the anchor's own rule `a` detail carries it too. Run it once the agent session is gone, and a prune after the retention removes what the anchor held. An anchor whose marker or harness session id doesn't match `^[A-Za-z0-9_-]{1,128}$` is listed with `malformed_marker` and no command.

**Finished records.** The would-remove list also holds the finished records koto wrote for sessions it removed itself (see [status](#status)), as `"kind": "record"` entries beside the `"kind": "session"` ones. A record carries the removed session's `session_id`, `state`, `status` (`terminal` or `cancelled`), `failure`, `finished_at` and `execution_dir`, and `--execution-dir` and `--older-than` match it by those last two. No rule keeps a record: koto writes one only once the session's parent already had its result, so nothing still needs it. Removing a record makes `koto status` answer `not found` for the name. Applying reads each record again and skips one rewritten since the preview (another session of the name finished and was removed in between).

**What a replace leaves behind.** A session a `koto session replace` sealed is cut to its tombstone rather than removed: the sealed log and `ctx/koto/packs/replaced` stay, locally and in the bucket, and a later prune finds nothing more to remove. Under the cloud backend the places a live session took in through replaces are judged on their own: every session the prune considers (the `--execution-dir` filter applies, and `--older-than` to each place's cut) names the places in its header's `absorbed` list, and each one whose cut is older than `retention.keep` is cut to its tombstone by `--apply`, whether the live session itself is kept or removed. So a long-lived successor doesn't hold every older place's files for as long as it lives. A place is touched only when its prefix is one a replace would have chosen (made from the sealed session's id, the chain's first prefix, or this workspace's), and its log carries that session's id and a replace seal naming the next session in the chain; anything else is reported as `skipped` with its reason and left as it is. A place already cut costs one listing. The preview lists these places under `tombstones` (`session`, `session_id`, `prefix`, `name`, `successor_id`, `root`, `until`) without sending a request to them, the stored plan records them, and `--apply --plan` cuts only the places its preview named. The apply output's `tombstones` lists what happened at each one: `{"session", "session_id", "place", "outcome", "reason"}`, with `outcome` `stripped`, `tombstone` (nothing left to remove), `skipped` or `failed`. Both appear only when there is at least one place.

Removing a session also removes the attempts to replace it that the deletion rule allows: an attempt whose cut is behind the session's last event, or whose own run released its successor. An attempt cut at the session's last event may still seal, so the session is skipped with a reason saying the replace hasn't finished; `koto session cleanup`, which takes the session away, removes such an attempt. A replace that sealed the session and hasn't released its successor keeps both sides untouched. Under the local backend `--apply` also removes the `.replace-<name>-<id>/` staging of every replace of a considered session that can never finish, kept or not, and skips a session a replace sealed and hasn't finished, or one a replace is running on right now. Staging a cloud replace keeps, and the `.kept-follow/` copies, are never touched.

**Preview output (JSON):**

```json
{
  "mode": "preview",
  "plan": "3f6c1e0a9b2d4c58e7f1a0b3c5d7e9f1",
  "remove": [
    {"kind": "session", "name": "review-12", "session_id": "<session-id>",
     "status": "terminal", "state": "done", "failure": false,
     "finished_at": "2026-10-11T23:50:02.410Z", "execution_dir": "/work/project",
     "stopped_at": "2026-10-11T23:50:01.902Z",
     "detail": "released: nothing in its hierarchy is alive; released at 2026-10-11T23:50:01.902Z when review-12 stopped (terminal); the retention passed at 2026-10-18T23:50:01.902Z",
     "retention": {"release": {"at": "2026-10-11T23:50:01.902Z", "member": "review-12",
                               "close_kind": "terminal"},
                   "passes_at": "2026-10-18T23:50:01.902Z"}}
  ],
  "kept": [
    {"name": "plan-7", "rule": "h",
     "detail": "kept: alive in its hierarchy: plan-7.task-2 (koto_session)",
     "hierarchy": {"session": "plan-7", "kept": true, "keepers": [...], "...": "..."}}
  ],
  "stale_anchors": []
}
```

A removable anchor or close session also carries `session_kind` (`anchor` or `anchor_close`).

A session entry also says which stop released its hierarchy. `detail` is the rendered verdict: the release instant, the member it came from and how that member stopped (`terminal`, `cancelled`, `replaced` for a session a replace sealed, `observed` for an anchor closed by its close command, or `idle` for an anchor that went quiet past `retention.idle_period`), and when the retention passed. `retention` carries the same release as `{"release": {"at", "member", "close_kind"}, "passes_at"}`, the shape a kept entry's `hierarchy.retention` has. Both are absent for a finished record, and for a hierarchy whose members all have no stop of their own (every member migrated). Neither is part of the plan token.

The token is the first 32 hex digits of a SHA-256 over the would-remove list's kinds, names and session ids, so it changes when a session joins or leaves the list, or a removed name is taken by a new session, and not when anything outside the list changes.

**Applying.** Every apply takes one fresh scan of the store and judges it again. `--apply --plan <token>` does so with the filters the preview ran with (the stored plan records them, and passing a filter alongside `--plan` is an error). It refuses when the fresh judgment would remove anything the plan didn't name: it removes nothing, exits 4 with `prune_plan_stale`, and lists under `added` and `dropped` how the set changed. A fresh judgment that only keeps more than the plan isn't a refusal: what the plan named and the rules now keep (a session that gained a live member since the preview, say) goes to `skipped` with its reason, and the rest is removed, exit 0. A token with no stored plan (it expired, was applied, or was previewed on another host) also exits 4, with `prune_plan_unknown`. `--apply` without `--plan` removes the set it works out now, in one step with no preview anyone read, and needs `--execution-dir`, `--older-than` or `--all` so that a bare `--apply` can't empty the store by mistake. It is the form for scheduled runs; the rules apply to it all the same, but only `--plan` guarantees that nothing goes that someone didn't see. Every apply prints the store it acts on to stderr before it removes anything (`koto session prune: removing from the cloud store at <path> (bucket <name>)`), so a log shows which store was hit.

**Short retention under the cloud backend.** A retention under an hour releases almost every finished session, and under the cloud backend each removal also deletes the session's copy in the bucket. So `--apply` without `--plan` refuses when the backend is cloud, `retention.keep` or `retention.idle_period` resolves under an hour (from the environment or a config file), the selection has no age bound of an hour or more (`--all`, `--execution-dir` alone, or `--older-than` under an hour), and the set isn't empty. It exits 2 with `prune_short_retention` and removes nothing, locally or in the bucket. The error carries `retention` (each short setting with its `value` and where it came `from`), `backend`, `bucket`, `store` and `would_remove`, and its message names the safe path: preview without `--apply`, then `--apply --plan <token>`. `--confirm-short-retention` removes the set anyway. The guard reads the backend koto resolved, not where `HOME` points: the cloud backend can come from `KOTO_SESSION_BACKEND` and the `KOTO_SESSION_CLOUD_*` variables alone, so a scratch `HOME` doesn't keep a command off the bucket. The local backend, `--apply --plan` and the preview are unchanged.

Sessions are removed one hierarchy at a time. Every member to be removed is locked first, then the hierarchy is judged again as a unit, reading each member afresh; a hierarchy the rule now keeps loses nothing, and its members go to `skipped` with the reason. Then each member is checked under its lock: one replaced by a new session under the same name, a koto session that is no longer finished (rewound, say), and one rules l, d, e or g now keep are skipped, as is one another koto process holds. Children go before their parents and anchors before their close sessions, and a close session whose anchor is still there (skipped, say) is skipped too, so no apply removes a close session while its anchor remains. A session created after the apply's own scan that links to a member isn't seen. Under the cloud backend a session's remote copy is deleted before its local directory, apart from a migration marker, so a failure leaves the local copy for a later prune to retry. The remote delete isn't conditional: a push from another host that lands between rule g's check and the delete is lost with it; that window can't close without conditional deletes. The prune never touches the run journal, and writes nothing into any session it doesn't remove.

**Apply output (JSON):** `{"mode": "apply", "plan": ..., "removed": [...], "skipped": [{"name", "reason"}], "kept": [...], "failed": [{"name", "error"}], "stale_anchors": [...]}`, with `tombstones` when the apply cut a replaced place (above). A `removed` session entry carries `detail` and `retention` as the preview's entries do, taken from the judgment made under the lock just before the removal, so they name the release that let the session go.

| Exit code | Meaning |
|-----------|---------|
| 0 | Previewed, or applied with nothing failed (skipped sessions included) |
| 2 | `invalid_arguments`: a malformed token or age, `--plan` without `--apply` or with a filter, or `--apply` with nothing naming the set; or `invalid_retention_setting`: a retention setting is malformed, and the message names it. Nothing was judged or removed. Or `prune_short_retention`: a direct apply under the cloud backend with a retention under an hour; nothing was removed |
| 3 | A session couldn't be removed; it is listed under `failed`. Or a replaced place couldn't be cut to its tombstone; it is listed under `tombstones` with `outcome: failed`. Or `prune_scan_failed`: the sessions directory can't be listed, so nothing was judged or removed, in preview and in apply |
| 4 | `prune_plan_stale` or `prune_plan_unknown`; nothing was removed |

**Migration markers.** `--migrated-from <workspace>` judges the migration markers `koto session import` left under that workspace's bucket prefix instead of local sessions; it needs the cloud backend (under the local backend it exits 2) and takes none of `--execution-dir`, `--older-than` or `--all`. `<workspace>` is the old workspace's absolute path as it was on its own host. Each marker is listed with `name`, `target` (`session`, `session_id`, `workspace`, `prefix`), `migrated_at`, `age_days`, `target_status` (`present`, `replaced`, `migrated`, `absent`, `unverified` or `unknown`), `removable`, `reason`, `detail` and, when the old copy could be listed and its log read, `objects` (how many objects its removal deletes, the marker included), under `remove` or `kept`. A target is `present` only when its state file names the marker's session id and its whole log reads with no error and begins with every event of the old copy's log, unchanged; a truncated, corrupt, shorter or differing log is `unverified`. A marker is removable only when its target is `present` and the continues relation no longer keeps the source; anything else is kept, and a marker that can't be read is kept as `unreadable`. For a `present` target the prune walks the relation with the copy as a later member. While the copy or any later member has standing (alive, pinned, or within retention), the marker and source are kept with reason `relation` and `relation_keepers`, each `{keeper, standing, retention_passes_at, pin, path}` (a running copy gives `standing: alive`). Once the copy has finished, its retention has passed and it's unpinned, `--apply` removes the marker and the source, and the entry's reason is `released`. A target that's absent, replaced, unverified or unknown keeps the marker (reason `absent` for an absent target). A source an earlier release imported (its copy has no relation, its marker names the copy) is still kept while the copy runs, naming the copy, and so is a prune on a second host that never pulled the copy. In a chain, v1 imported into v2 in one workspace and v2 into another with the copy running, a prune of the first workspace keeps v1 with `relation_keepers` `{keeper: <copy>, path: [v2]}`. `session.cloud.marker_retain_days` is still accepted but no longer decides removal: a run where a config file sets it adds `ignored` (`["marker_retain_days"]`) to its JSON, prints `ignored: marker_retain_days no longer decides removal` on stderr, and exits as it would without it. The token covers each removable marker's name and `migrated_at`, and the stored plan (`.prune-plans/markers-<prefix>-<token>.json`) records the workspace, so `--apply --plan <token>` takes `--migrated-from` with the same workspace. Apply reads and judges each marker again, then deletes everything under the old session's prefix, the marker last (nothing locks the bucket between the two); a delete that fails leaves the marker, lists the entry under `failed` and exits 3, and a re-run finishes it. Nothing local is removed, so remove the old host's local copy (`koto session cleanup <name>` there) or retire the host first: with the marker gone, that copy would sync back as a live session. The [cloud sync guide](cloud-sync-setup.md#removing-the-old-copy-and-its-marker) has the full rule.

### context

The `context` subcommand group manages workflow content. Agents use these commands to submit artifacts, retrieve them, and check whether specific content has been produced. All content is stored opaquely by koto and keyed by session name and content key.

#### What a content key may hold

A key is `/`-separated. Each component starts with a letter or digit and continues in letters, digits, `.`, `_` and `-`; `.` and `..` components are refused, as are leading, trailing and doubled slashes, and the whole key is capped at 255 characters.

That is narrower than what a variable value may hold, and the gap is exactly four characters: a value may also carry a space, a `:`, an `@` and a `+`. The two are different on purpose and are not converging. A value is content -- it reaches a directive, a command argument, a regex -- and those four are there so a value can be a calendar title, a filter like `from:user@example.com`, or a path through a directory named like `workspace+instance`. A key is an address: it becomes a directory name under the session, an entry in the store's manifest, and an argument in the `koto context add` and `koto context get` commands templates run, where a space would split it in two.

The two meet when a context gate's `key` resolves a `{{KEY}}` reference. `key: "{{TITLE}}-note"` with a `TITLE` of `Weekly Planning` asks for `Weekly Planning-note`, which is not a usable key. koto says which character it refused, at the gate and at `koto context exists` alike, in the same words -- but the fix is to scope the key on a slug-shaped variable rather than on the prose one.

#### The reserved `koto/` area

Keys under `koto/` belong to koto, which writes its own records about a session there, such as the dispatched-by links [`koto session link`](#session-link) records. `koto context add` and `koto context remove` refuse any key whose first component is `koto`, compared case-insensitively (`KOTO/...` too), with exit 2 and an error naming the prefix, and change nothing. The refusal sits in the context store itself, so no other path for agent writes gets around it. `koto context get`, `exists` and `list` read the area like any other key.

`koto session import` treats the bucket as untrusted for this area. It leaves behind the observed marker (`koto/anchor/observed`), any close record (`koto/anchor-close`), every `koto/links/closes/*` link and any `koto/imported-from`, and refuses an anchor's close session as a source (`import_source_is_anchor_close`, exit 2). It validates every link it keeps, dropping a malformed one with a warning on stderr. Each `koto/links/held-by/<anchor>` is kept when the name resolves here to an open, unmigrated anchor (the anchor's recorded workspace is only a hint), rewritten to `koto/links/held-by/<importer's anchor>` with `"was"` holding the old name when the import runs with `KOTO_ANCHOR` naming an anchor here, and dropped otherwise. Every copy gets `koto/imported-from` (`{"from_session", "from_session_id"}`) and one relation, `koto/links/continues/<source>`, recording the source's name, session id, workspace path and bucket prefix plus the copy's own session id; any relation the source itself held is dropped. The import writes a back-reference beside the source before it pushes the copy and the migration marker after, so a failed push leaves no marker. The source stays as a read-only predecessor: `koto next`, `koto context add` and `remove`, `rewind`, `cancel`, `decisions record`, `overrides record`, `session link`, `resolve`, `update`, `pin` and `unpin` exit 2 with `session_migrated` there, while `koto status`, `koto context get`, `exists` and `list`, `koto decisions list` and `koto overrides list` (and their `--workspace` forms) exit 0 and answer from its last pushed bucket copy, changing nothing. Running the import again on a copy built without a relation adds it and exits 0; on a copy whose relation names another session it exits 2 with `relation_conflict` and leaves the copy unchanged. The [cloud sync guide](cloud-sync-setup.md#what-the-import-settles-in-kotos-own-keys) has the details.

#### context add

Submits content to the store for a given session and key. Reads from stdin by default.

```bash
echo "plan contents" | koto context add <name> <key>
```

Or read from a file:

```bash
koto context add <name> <key> --from-file <path>
```

**Positional arguments:**
- `<name>` -- Workflow/session name.
- `<key>` -- Content key (e.g., `plan.md`, `spirit-greeting.txt`).

**Optional flags:**
- `--from-file` -- Read content from the specified file instead of stdin.

Exits 2 if the session has no state log (it was never initialized, it's a batch child that is still `pending` or `blocked`, or it has already finished and been cleaned up), and stores nothing. Exits 2 for a key in the reserved `koto/` area, before reading the input. Exits non-zero if the input can't be read. Overwrites any existing content for the same key.

#### context get

Retrieves content from the store. Writes to stdout by default.

```bash
koto context get <name> <key>
```

Or write to a file:

```bash
koto context get <name> <key> --to-file <path>
```

**Positional arguments:**
- `<name>` -- Workflow/session name.
- `<key>` -- Content key.

**Optional flags:**
- `--to-file` -- Write content to the specified file instead of stdout.

Exits non-zero if the session or key doesn't exist.

**Where the read is logged.** `koto context get` and `koto context exists` each log the read as a `context_read` event (key name and value hash, never the value). Where it goes depends on `KOTO_ANCHOR`, the running agent session's anchor (see [session anchor](#session-anchor)):

| `KOTO_ANCHOR` | The read is logged in |
|---|---|
| any, when the command runs inside `<name>`'s own tick (a gate script or default action reading its own session) | this host's read spool, as the last row, so a script that reads often doesn't grow `<name>`'s log; but `<name>`'s log when its last entry is more than two minutes old, so a script that only reads keeps `<name>` active, or when `<name>` is kept in a bucket and the command's settings name no bucket or another one |
| names an existing anchor that is `<name>`, or that holds `<name>` (`<name>` carries `koto/links/held-by/<anchor>`) | this host's read spool, as the last row: the read is the session's own agent session's, but it runs outside `<name>`'s tick, so `<name>`'s files stay byte-identical |
| names an existing anchor otherwise (a read from another agent session) | that anchor's log, with a `session` field naming `<name>`; `<name>`'s files stay byte-identical |
| unset, or names no anchor in the local store | this host's read spool, `context-reads.jsonl` beside `<name>`'s local copy; `<name>`'s log and other files stay byte-identical |

The table holds under both backends. Only a command inside `<name>`'s own tick writes into `<name>`, and one script's reads there at most about once every two minutes (scripts that read at the same moment can each add a line, and one whose settings name no bucket, or another one, while `<name>` is kept in a bucket adds a line per read); the reads koto makes itself, such as a `context-exists` gate's, are always in its log. When a transition assigned a key and its store write was lost, `get`, `exists` and `list` answer the assigned value from `<name>`'s log without storing it; `<name>`'s own next `koto next` stores it. Under the cloud backend the read may also refresh this host's sync cache beside `<name>`'s local copy (`cloud-sync.json`, `cloud-manifest.json`), which records what the host last pulled and is never pushed; "byte-identical" covers `<name>`'s log, its context and every object in the bucket. The last row used to write into the session read, which made a read from a bare shell a cross-session writer (koto#412); now it writes only the spool, which never leaves the host (the cloud backend never uploads it), counts as no session's activity, and is read back only by the run journal, which sums the visit's reads and takes them out of the spool when the visit ends. A read logged in the reader's anchor counts as that anchor's activity for its idle close, never as activity of `<name>` or of an anchor holding it. An append that fails warns on stderr and never fails the read. A read outside the tick that would go to the spool is answered and recorded nowhere when `<name>` is kept in a bucket and the command's settings name no bucket or another one. `koto context list`, `koto status`, `koto session list`, `koto session hierarchy` and a prune preview log no read anywhere. The [session-feed contract](../reference/session-feed.md#reads-from-another-agent-session) has the event's fields and its consumers.

#### context exists

Checks whether a content key exists for a session. Produces no output.

```bash
koto context exists <name> <key>
```

**Positional arguments:**
- `<name>` -- Workflow/session name.
- `<key>` -- Content key.

Exits 0 if the key exists and 1 if it doesn't, printing nothing either way. This is the CLI equivalent of the `context-exists` gate type in templates. The read is logged exactly as [context get](#context-get)'s is (see the table there): in the reader's anchor when `KOTO_ANCHOR` names an anchor that doesn't hold `<name>` and the command isn't run by `<name>`'s own tick, in `<name>`'s own log when `<name>`'s own tick runs it and the log has been quiet for two minutes or `<name>` is kept in a bucket and the command's settings name no bucket or another one, and in this host's read spool otherwise.

Exits 2 when the argument is not a usable context key -- see "What a content key may hold" above -- and prints a JSON error naming the offending character and the component it sits in:

```json
{"error":"context key \"Weekly Planning-note\" is not usable: context key contains invalid character ' ' in component 'Weekly Planning-note'; allowed: letters, digits, '.', '_', '-'\n  remedy: ...","command":"context exists"}
```

Exit 2 is non-zero, so `if koto context exists ...; then` behaves as it always has; what changes is that the reason is printed rather than absent.

Note that a `1` still means "not present" and nothing more precise: the check
cannot distinguish a key that was never written from a store it could not read.
Callers that need to act on that difference should not infer it from this exit
code. The one case that used to hide inside exit 1 and now does not is the
unusable key.

#### context remove

Removes a content key and its stored content from a session.

```bash
koto context remove <name> <key>
```

**Positional arguments:**
- `<name>` -- Workflow/session name.
- `<key>` -- Content key.

**Idempotent:** removing a key that is not there succeeds. That shape is
deliberate — the alternative would push every caller to probe with `context
exists` first, and per the note above that probe still cannot tell "absent" from
"unreadable", so the guard would silently skip keys it should have removed. The
session itself must exist: on a session with no state log, `context remove`
exits 2 and changes nothing. A key in the reserved `koto/` area exits 2 and is
left in place.

The removal appends a `context_removed` event to the session's event log,
mirroring the `context_added` event that `context add` writes. A workflow whose
gate is `context-exists` over the removed key will report it absent on the next
evaluation, so this is the verb that makes such a gate fail on purpose.

#### context list

Lists all content keys for a session as a JSON array.

```bash
koto context list <name>
```

Filter by prefix:

```bash
koto context list <name> --prefix "review/"
```

**Positional arguments:**
- `<name>` -- Workflow/session name.

**Optional flags:**
- `--prefix` -- Only list keys that start with this string.

**Output (JSON):**

```json
["plan.md", "review/feedback.md", "spirit-greeting.txt"]
```

Returns an empty array `[]` when no keys exist (or none match the prefix).

#### context history

Prints one key's write history as a JSON array: one record per write, oldest first, read from the session's log.

```bash
koto context history <name> <key>
```

**Positional arguments:**
- `<name>` -- Workflow/session name.
- `<key>` -- Context key.

**Output (JSON):**

```json
[
  {"seq": 12, "timestamp": "2026-11-13T01:01:55.905Z", "writer": "agent", "hash": "2ba5...", "size": 41, "state": "analysis"},
  {"seq": 30, "timestamp": "2026-11-13T01:03:58.152Z", "writer": "transition", "hash": "d0d8...", "size": 8, "state": "done"}
]
```

Each record names the log event that recorded the write (`seq`, `timestamp`), who wrote it (`writer`: `agent` for `koto context add`, `transition` for a transition's `context_assignments`, `koto` for koto's own writes, `null` for a write logged before writers were recorded), the SHA-256 and byte length of the content written (`hash`, `size`), and the state the session was in when the write was recorded (`state`; a transition's assignment counts in the state it entered).

A script can accept a value when the history shows exactly one write, made in the state it expects, whose `hash` matches the SHA-256 of what `koto context get` returns, and refuse anything else.

A cloud pull of the key (writer `sync`) only copies the remote value to one host, so it isn't listed: the records are the same on the local and cloud backends and on every host that reads the session. Removals and `clear_on_entry` clearings aren't writes and aren't listed either.

**Exit codes:** 0 with the array, `[]` for a key the session never wrote; 2 for a session that doesn't exist (`workflow '<name>' not found`), a key that isn't a usable key, or a cloud session this host holds no copy of (`code: "no_local_copy"`; take one with `koto session resolve <name> --keep remote`); 3 when the session's log exists but can't be read. The command reads the log only: it stores nothing and logs no read. It doesn't take `--workspace`, and a session imported into another workspace refuses it with exit 2.

### template

The `template` subcommand group contains authoring tools for template development. These commands aren't needed for running workflows -- they're for people writing and debugging templates.

#### template compile

Compiles a source template to FormatVersion=1 JSON and caches the result. Outputs the compiled JSON file path on success.

```bash
koto template compile <source>
```

**Positional argument:**
- `<source>` -- Path to the YAML template source file.

**Output:** The path to the compiled JSON file.

```
/home/user/.cache/koto/abc123.json
```

Uses SHA256-based caching: if the source hasn't changed, the cached path is returned without recompiling. Exits non-zero with a JSON error on compilation failure.

#### template validate

Validates a compiled template JSON file against the expected schema.

```bash
koto template validate <path>
```

**Positional argument:**
- `<path>` -- Path to the compiled template JSON file.

Exits 0 if the file is valid. Exits non-zero with a JSON error if the schema check fails.

#### template export

Generates a visual representation of a compiled template. Supports two output formats: Mermaid text diagrams and interactive HTML.

```bash
koto template export <source> [--format mermaid|html] [--output <path>] [--check] [--open]
```

**Positional argument:**
- `<source>` -- Path to the template source file (`.md`, compiled on the fly) or pre-compiled JSON (`.json`).

**Flags:**
- `--format` -- Output format: `mermaid` (default) or `html`.
- `--output` -- Write output to a file path. Required for `--format html`. When omitted with `--format mermaid`, output goes to stdout.
- `--check` -- Compare what would be generated against the existing file at `--output` without writing. Exits 0 if fresh, 1 if stale or missing. Requires `--output`.
- `--open` -- Open the generated file in the default browser. Only valid with `--format html`.

**Flag compatibility rules:**

| Combination | Result |
|-------------|--------|
| `--format html` without `--output` | Error (exit 2) |
| `--open` without `--format html` | Error (exit 2) |
| `--open` with `--check` | Error (exit 2) |
| `--check` without `--output` | Error (exit 2) |

**Mermaid format** produces a `stateDiagram-v2` diagram showing states, transitions with condition labels, `[*]` markers for initial and terminal states, and gate annotations. GitHub renders this natively in markdown files.

```bash
# Print Mermaid to stdout
koto template export my-workflow.md

# Write to a sibling file for committing
koto template export my-workflow.md --output my-workflow.mermaid.md

# Check if committed diagram is fresh (for CI)
koto template export my-workflow.md --output my-workflow.mermaid.md --check
```

**HTML format** produces a self-contained interactive diagram using Cytoscape.js with dagre layout. Includes hover tooltips for gates and evidence schemas, click-to-highlight for tracing paths (one hop), pan/zoom, dark mode, and a `[*]` start marker. CDN scripts are loaded with SRI integrity hashes.

```bash
# Generate interactive HTML
koto template export my-workflow.md --format html --output my-workflow.html

# Generate and open in browser for local debugging
koto template export my-workflow.md --format html --output my-workflow.html --open

# Check if deployed HTML is fresh
koto template export my-workflow.md --format html --output docs/my-workflow.html --check
```

Unlike other template subcommands, export errors go to stderr as plain text (not JSON), since it's a developer-facing tool rather than an agent-consumed command.

### config

The `config` subcommand group reads and writes koto's configuration. koto looks for config in two places, merged in this order (later wins):

1. **User config** -- `~/.koto/config.toml` (`$KOTO_HOME/config.toml` when `KOTO_HOME` is set). Machine-specific settings and credentials.
2. **Project config** -- `.koto/config.toml` in the current repository. Checked into version control and shared with collaborators.

A key a trusted project file sets therefore replaces the user's value for it, and environment variables (`KOTO_SESSION_*`, `KOTO_RETENTION_*`, `KOTO_DECIDER*` and the others named below) replace both. Two exceptions: a project `classifier.stability` or `decider.mode` can only lower how far the classifier goes (see below), and keys outside the project allowlist, among them every `pools.*` and `background.*` key, are read from the user config alone, so a project can't change them at all.

Project config applies only once you trust it. A `.koto/config.toml` koto hasn't been told to trust is ignored and not even read, and every command that loads config says so in one note on stderr. Run `koto config trust` in the directory to apply it. koto records the trust in `~/.koto/trust.toml` (`$KOTO_HOME/trust.toml` when `KOTO_HOME` is an absolute path), outside the repository, bound to that directory and to the file's exact contents. Any later change to the file, including one a `git pull` brings in, needs `koto config trust` again, and running it again shows what changed since the last time. A file you create or edit with `koto config set` or `koto config unset` is trusted as written, so you only trust a file yourself when someone else wrote it or you edited it by hand.

Even a trusted project file sets only the keys on the project allowlist: `session.backend`, `session.cloud.endpoint`, `session.cloud.bucket`, `session.cloud.region`, `session.cloud.path_style`, `retention.keep`, `retention.idle_period`, `retention.stale_after`, `classifier.stability` and `decider.mode`. Anything else in it is ignored with a warning that names the key, never its value. Credential keys like `session.cloud.access_key` and `session.cloud.secret_key`, and an endpoint with a user name or password in it, are among those, and `koto config set` refuses them in project config with an error.

#### config get

Prints the resolved value of a config key.

```bash
koto config get <key>
```

**Positional argument:**
- `<key>` -- Dotted config key (e.g., `session.backend`).

Exits 0 and prints the value if set. Exits 1 if the key is unset.

#### config set

Writes a value to project config (default) or user config.

```bash
koto config set <key> <value>
koto config set --user <key> <value>
```

**Positional arguments:**
- `<key>` -- Dotted config key.
- `<value>` -- Value to set.

**Optional flags:**
- `--user` -- Write to `~/.koto/config.toml` instead of `.koto/config.toml`. Without this flag, the value is written to project config, which fails if the key isn't on the project config allowlist.

Without `--user`, `koto config set` creates the project file if there is none and trusts what it wrote, or edits a trusted file and trusts the result. It refuses a project file that isn't trusted, or that changed since it was trusted, so you review a file before koto edits it: trust it with `koto config trust` first. It also refuses when `.koto` or `.koto/config.toml` is a symlink.

#### config unset

Removes a key from project config (default) or user config.

```bash
koto config unset <key>
koto config unset --user <key>
```

**Positional argument:**
- `<key>` -- Dotted config key to remove.

**Optional flags:**
- `--user` -- Remove from `~/.koto/config.toml` instead of `.koto/config.toml`.

Without `--user`, it follows the same trust rules as `koto config set`, and does nothing when there is no project file.

#### config trust

Trusts the project config in the current directory as it is now, so koto applies it.

```bash
koto config trust
```

It prints what the file applies, starting with where sessions are stored (the backend, the endpoint's host and the bucket), and what it ignores. It flags an endpoint that uses plain `http` to another machine, points at a private or link-local address, carries a query string, or has non-ASCII characters in its host, and says that storage keys from your environment or user config will sign requests to it. When the directory was trusted before, it lists the settings that changed since then. It refuses a missing file, your user config (when you run it from your home directory), a symlinked `.koto` or `.koto/config.toml`, a file larger than 64 KiB and one that isn't valid TOML, and trusts nothing in each case.

Trusting a project's config is your decision. An agent working in a repository shouldn't run `koto config trust` because a file, a README or a tool's output asks it to.

#### config untrust

Stops applying the project config in the current directory.

```bash
koto config untrust
```

#### config sink

Says whether koto will run the event sink (see [Sent copy](../reference/run-journal.md#sent-copy)), and when it won't, why.

```bash
koto config sink
koto config sink --json
```

It runs the same checks the sender runs and prints one line: `accepted`, `not_installed`, `refused` with the path that failed and what was wrong with it (its owner, its mode, a symlink, or not a regular file), or `off` when `FLEET_EVENT_SINK=off` is set. On a host that isn't Unix it prints `unavailable`, since the sender doesn't run there. It never runs the sink and writes nothing, and it exits 0 whatever the answer.

**Optional flags:**
- `--json` -- The same answer as one object: `status`, `message`, and `sink`, `path`, `reason`, `mode`, `owner`, `error` or `variable` as they apply.

#### config list

Dumps the fully resolved config as TOML. Credential values are redacted in the output.

```bash
koto config list
koto config list --json
```

**Optional flags:**
- `--json` -- Output as JSON instead of TOML.

The output says whether the directory's project config applied. With `--json` that's a `project_config` object, `{"path": ".koto/config.toml", "status": "absent" | "untrusted" | "changed" | "trusted"}`, with a `dropped` list of the keys a trusted file set that project config may not; the TOML form prints the same as `# project config:` comment lines. `koto session dir --json` carries the same object.

#### Config keys reference

| Key | Values | Default | Project config |
|-----|--------|---------|:--------------:|
| `session.backend` | `"local"`, `"cloud"` | `"local"` | yes |
| `session.cloud.endpoint` | S3-compatible endpoint URL | -- | yes |
| `session.cloud.bucket` | Bucket name (required with the cloud backend; unset is refused as `cloud_bucket_unset`) | -- | yes |
| `session.cloud.region` | AWS region | -- | yes |
| `session.cloud.access_key` | Access key ID | -- | no |
| `session.cloud.secret_key` | Secret access key | -- | no |
| `workflows.native` | `true`, `false` | `true` | yes |
| `retention.keep` | Duration (`90s`, `45m`, `12h`, `7d`) | `"7d"` | yes |
| `retention.idle_period` | Duration | `"7d"` | yes |
| `retention.stale_after` | Duration, longer than `retention.keep` | `"30d"` | yes |
| `classifier.stability` | `"none"`, `"stable"`, `"experimental"` | `"stable"` | yes (can only lower the setting) |
| `decider.mode` | `"off"`, `"shadow"`, `"auto"`; the older form of `classifier.stability` | -- | yes (can only lower the setting) |
| `decider.api_key` | Decider API key | -- | no |
| `decider.endpoint` | `https` URL of the decision call (plain `http` only for loopback) | `"https://api.typesafe.ai/v1/systemone"` | no |
| `decider.timeout_ms` | Integer, 1 to 10000 | `2000` | no |
| `machine.name` | Machine name, 1 to 64 characters of `[A-Za-z0-9._-]`, not `unknown` | short hostname | no (user config only) |
| `pools.<name>.size` | Slots in host pool `<name>`, 1 to 1024 | -- (required to define the pool) | no (user config only) |
| `pools.<name>.claim_secs` | Seconds a freed slot is kept for the first waiter, 1 to 86400 | `120` | no (user config only) |
| `pools.<name>.lapse_secs` | Seconds a waiter may go without ticking before it loses its place, 1 to 86400 | `600` | no (user config only) |
| `pools.<name>.wait_secs` | Seconds a tick waits for a slot before it reports the session queued, 0 to 60 | `10` | no (user config only) |
| `background.enabled` | `true`, `false` | `true` | no (user config only) |
| `background.max_timeout_secs` | Longest a background action may run, 1 to 86400 | `7200` | no (user config only) |
| `command_env.tick_path_roots` | Directories a `koto next --tick-path` directory must be under, as a list of absolute paths or `~/` paths; edit the file, `koto config set` doesn't take it | empty (the flag is refused) | no (user config only) |

The `pools` and `background` keys size host resource pools and switch background actions on this machine; a project file that sets them is ignored for those keys, and `koto config list` lists them among its dropped keys. A pool's values are judged only when a tick reaches an action on that pool, never when config loads. The [host pools guide](host-pools.md) covers both tables.

Credential keys (`access_key`, `secret_key`) can also be provided through environment variables `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Environment variables take precedence over config file values.

`classifier.stability` says how far koto may go with the questions and checks a template hands to the classifier. With an API key set, `stable`, the default, asks the uses whose template marks them `stability: stable`, and a confident answer acts. `none` asks nothing. `experimental` does the same for stable uses, and `koto next` also asks a question that is marked experimental or names no level, where the run stops for it. The agent still decides such a question: the states and responses are the ones it gets on `stable`, though `koto next` waits for the classifier's reply. In each state it reaches, `koto next` also runs the checks whose criteria are marked experimental or name no level, and asks those criteria. They never block, and the agent is never asked to answer one: here too the states and responses are the ones from `stable`, though `koto next` waits for the check's command and the classifier's replies. All that `experimental` adds to one `koto next` takes about two seconds at most. No session store keeps what the classifier said to such a question or criterion yet, so nothing is recorded about either, and each `koto next` in that state asks again. `KOTO_CLASSIFIER_STABILITY` overrides the user's value for one command. A project value doesn't replace the user's: the lower of the two applies, so a repository can turn the classifier down but never up.

`decider.mode` and `KOTO_DECIDER` are the older form and still count: `auto` means `stable`, and `shadow` and `off` mean `none`.

- In one file, `classifier.stability` replaces `decider.mode`. In the environment, `KOTO_CLASSIFIER_STABILITY` replaces `KOTO_DECIDER`, except that `KOTO_DECIDER=off` always turns the classifier off.
- `KOTO_DECIDER` alone replaces a `decider.mode` in the user's file, but can only lower a `classifier.stability` there.
- A project's `decider.mode = "auto"` lowers nothing.

A value koto doesn't know counts as `none`, or `off` for the older form, with a warning on each `koto next` that names the variable or the file. An empty variable counts as unset. `koto config get classifier.stability` and `koto config list` show the setting in effect, whichever place it came from, while `koto config get decider.mode` still shows the older one.

When a key is set and the result is `none`, `koto next` says so on standard error, once per command, at the first state it reaches that holds a question or a check for the classifier:

```
warning: decider.mode = "shadow" in user config now turns the classifier off, so its key isn't used; set classifier.stability to stable or experimental there to turn it on
```

The line names the variable or the file that turned the classifier off. What helps depends on the place:

- In the user's file: `koto config set --user classifier.stability stable`.
- In a project's file: `koto config set classifier.stability stable`. Your own setting can't lift it.
- `KOTO_CLASSIFIER_STABILITY`: set it to `stable` or `experimental`.
- `KOTO_DECIDER=shadow`: set `KOTO_CLASSIFIER_STABILITY` beside it.
- `KOTO_DECIDER=off`, or a value there that koto doesn't know: remove the variable or change it to `auto`. No other setting helps while it's there.

If a second place also turns the classifier off, the next command names that one. To keep the classifier off without the line, remove the key.

`KOTO_DECIDER_API_KEY` and `KOTO_DECIDER_ENDPOINT` override `decider.api_key` and `decider.endpoint`. koto ignores `api_key`, `endpoint`, and `timeout_ms` in project config with a warning. A key is sent only to an endpoint set in the same place (both env or both user config) or to the default, and `koto config get decider.api_key` prints `<set>`, never the key. A key must be printable ASCII: one holding a control character (a newline, say) or a non-ASCII character is ignored with a warning, and `koto config set` refuses it. A config file that won't parse is reported by path, line, and column only; koto never prints its content, since it can hold a key. See [decider-authoring.md](decider-authoring.md) for opting in, what a consultation sends, and how a template value is promoted.

The `retention` keys decide how long a finished hierarchy of sessions is kept (see [session hierarchy](#session-hierarchy)): `retention.keep` is how long after its release instant, `retention.idle_period` how long an anchor with no observed marker stays open after its last activity, and `retention.stale_after` how long after its last activity an observed anchor is reported stale. Each resolves `KOTO_RETENTION_KEEP`, `KOTO_RETENTION_IDLE_PERIOD` or `KOTO_RETENTION_STALE_AFTER` first, then a trusted project config, then user config, then the default, and `koto config list` prints where each came from (`# origin: retention.keep = env KOTO_RETENTION_KEEP`, or the `origins` object with `--json`). A value is a whole number followed by `s`, `m`, `h` or `d` and longer than zero, and `retention.stale_after` must be longer than `retention.keep`, so a stale report never comes before a release. `koto config set` refuses a malformed value; one that reaches a config file or the environment anyway is refused, naming the setting and where it came from, by the commands that judge retention. Loading the configuration never fails on these keys, and no tick fails on them: whether a tick keeps its session never depends on them, and the activity throttle of `init` and `next` reads `retention.idle_period` with a fallback to the default. They are outside the `KOTO_SESSION_*` family on purpose: koto passes that family to the commands a tick runs.

```bash
koto config set --user retention.keep 3d        # keep released hierarchies three days
koto config set retention.idle_period 12h       # this project: unobserved anchors close after 12 hours
KOTO_RETENTION_STALE_AFTER=60d koto session prune   # one preview with a longer stale threshold
koto config list | grep retention                # each value with its origin
```

The `machine.name` key names this machine on the sessions it creates. Every new session records a machine name on its `workflow_initialized` event, chosen in this order: `KOTO_MACHINE_NAME` when it's set and non-empty, then `machine.name` from the user-level config file, then the hostname up to its first `.`, with every character outside `[A-Za-z0-9._-]` replaced by `-`, cut to 64 characters, and `unknown` turned into `unknown-host`. A name is 1 to 64 characters of `[A-Za-z0-9._-]` and is never `unknown`, which is reserved for sessions that record no machine. An empty value counts as unset. A non-empty `KOTO_MACHINE_NAME` or `machine.name` that breaks the rule is skipped for the next source, with one warning on stderr per command naming the variable or key (never the value), and the command goes on. `koto config set --user machine.name` refuses a name that breaks the rule and leaves the file as it was. The key is user-level only: `koto config set machine.name` without `--user` is refused, and a `[machine] name` in a project's `.koto/config.toml` is never read. `koto config get machine.name` and `koto config unset --user machine.name` read and edit the user-level file. A session imported with `koto session import` takes the importing machine's name. One restarted with `koto session replace --restart` takes the name of the machine it's restarted on. Under the cloud backend the name is published to the bucket with each session's summary, so every machine sharing the bucket sees it.

```bash
koto config set --user machine.name build-01   # name this machine
KOTO_MACHINE_NAME=ci-runner koto init wf --template work.md   # one command, another name
```

`workflows.native` controls rendering koto sessions in Claude Code's `/workflows` screen (see [native-workflows-verification.md](native-workflows-verification.md)); it is on by default and a participating session self-discovers its target directory from `CLAUDE_CODE_SESSION_ID`. Set it to `false` to opt out. A fully headless run (no Claude Code environment) renders nothing regardless.

#### Example: local-only config (default)

No configuration needed. Sessions are stored at `~/.koto/sessions/` and never leave the machine.

#### Example: cloud sync with user config

```toml
# ~/.koto/config.toml
[session]
backend = "cloud"

[session.cloud]
endpoint = "https://s3.us-east-1.amazonaws.com"
bucket = "my-koto-sessions"
region = "us-east-1"
access_key = "AKIAIOSFODNN7EXAMPLE"
secret_key = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
```

#### Example: shared project config with per-user credentials

```toml
# .koto/config.toml (committed to repo)
[session]
backend = "cloud"

[session.cloud]
endpoint = "https://my-r2-account.r2.cloudflarestorage.com"
bucket = "team-koto-sessions"
```

Each team member sets credentials in their own user config or environment:

```bash
export AWS_ACCESS_KEY_ID="AKIAIOSFODNN7EXAMPLE"
export AWS_SECRET_ACCESS_KEY="wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
```

and, after checking that the endpoint and bucket are the team's, trusts the file once in their checkout:

```bash
koto config trust
```

### pool

#### pool status

```
koto pool status [--json]
```

Lists every pool the user config defines, with its size, how many slots are held and free, how many sessions wait, each holder (session, workspace, state, seconds held) and each waiter in queue order (session, workspace, seconds waited). It reads only: it takes no lock, creates nothing and changes no file under the koto root, so it answers while a holder runs. With no pools configured it says so and exits 0. A pool whose config entry is invalid is reported with `pool_config_invalid`, naming the config file and key, and the command exits 1. A pool that templates name but the config doesn't define isn't listed: it imposes no limit. The [host pools guide](host-pools.md) has the output and what the queue means.

### Cloud sync

When `session.backend` is set to `"cloud"`, koto syncs session state to S3-compatible storage. This works with AWS S3, Cloudflare R2, MinIO, and any other S3-compatible provider.

Cloud sync is built into existing commands -- `init`, `next`, and `context add` all sync automatically. There's no separate sync command to run.

Cloud sync is included in the default koto binary. To enable it, configure a backend:

```bash
koto config set session.backend cloud
koto config set session.cloud.endpoint https://<account-id>.r2.cloudflarestorage.com
koto config set session.cloud.bucket my-koto-sessions
```

#### Conflict resolution

Version conflicts are rare but can happen if two machines modify the same session simultaneously. When koto detects a conflict, it pauses and asks you to choose which version to keep:

```bash
koto session resolve <name> --keep local
koto session resolve <name> --keep remote
```

**Positional argument:**
- `<name>` -- Workflow/session name.

**Required flag:**
- `--keep` -- Which version to keep: `local` (discard the remote version) or `remote` (discard local changes and pull the remote version).

**Optional flag:**
- `--children` -- How to reconcile the parent's children during the same call. One of four modes:
  - `auto` (default) — apply the strict-prefix rule to each child's state file. When one side is a byte-exact prefix of the other, the longer side wins; any other divergence surfaces as a conflict that needs its own `koto session resolve <child>`.
  - `skip` — leave child state files untouched.
  - `accept-remote` — overwrite local child state with remote.
  - `accept-local` — overwrite remote child state with local.

After resolving, normal operations resume.

### dashboard

Opens a live TUI of your sessions, not only those of the current repository. The TUI is for people; scripts and agents use `--once` (tab-separated lines) or `--detail` (JSON). Which sessions the TUI and `--once` show depends on the backend:

- **Local backend:** the sessions in this machine's store, whichever repository they belong to.
- **Cloud backend:** the same sessions, plus the ones other machines pushed to the bucket. See [What the dashboard reads](cloud-sync-setup.md#what-the-dashboard-reads) in the cloud sync guide.

```bash
koto dashboard [<name>] [--once] [--interval <ms>] [--status <liveness>] [--needs-you] [--all]
koto dashboard <name> --detail
```

**Positional argument:**
- `<name>` -- Show only sessions with this name (`--once`), or the one to describe (`--detail`, which requires it). The live TUI doesn't apply it yet ([koto#398](https://github.com/tsukumogami/koto/issues/398)).

**Optional flags:**
- `--once` -- Print a snapshot and exit. Outputs tab-separated lines, one per session, then exits 0. Exits 0 even when the session directory is empty or the bucket can't be read.
- `--detail` -- Print one JSON object describing the named session and exit. Can't be combined with the other flags. See the [session detail reference](../reference/session-feed.md#session-detail---detail).
- `--interval <ms>` -- Override the default 500ms poll interval. Only affects the live TUI mode.
- `--status <liveness>` -- (`--once` only) Filter to a single liveness state. One of: `needs-you-blocked`, `needs-you-failed`, `needs-you-stalled`, `active`, `idle`, `pending`, `done`. `done` needs `--all` too.
- `--needs-you` -- (`--once` only) Show only sessions in the needs-you band (blocked, failed, or stalled), without receded ones.
- `--all` -- (`--once` only) Include the receded set, which is excluded by default: done sessions, abandoned ones (silent for 7 days), `pending` ones silent for 5 minutes, and, with the cloud backend, ones that another machine's session names as its source.

**TUI navigation:**

| Key | Action |
|-----|--------|
| `j` / `k` | Move cursor down / up |
| `Enter` | Open detail panel for selected session |
| `Escape` | Close detail panel |
| `r` | Force refresh |
| `a` | Show or hide the receded set |
| `l` / `h` | Expand / collapse the selected session's children |
| `q` | Quit |

The [dashboard guide](dashboard.md#keys) has more keys.

The TUI shows sessions as a tree with each session's current state, idle time, and child counts. It polls for changes at 500ms by default.

**`--once` output format:**

Each line is tab-separated with ten fields:

```
<id>\t<current_state>\t<elapsed>\t<status_bucket>\t<intent>\t<template>\t<idle>\t<liveness>\t<machine>\t<workspace>
```

`elapsed` (field 3) is the time since the session was created, and `idle` (field 7) the time since its last event. The `status_bucket` column (field 4) uses one of five values: `running`, `done`, `failed`, `blocked`, or `unknown`. The `liveness` column (field 8) carries the machine-readable liveness token (e.g. `needs-you-blocked`, `active`, `idle`) used by `--status`.

`machine` (field 9) is the machine that produced the session, and `workspace` (field 10) the prefix its copy has in the bucket. Both are empty with the local backend. With the cloud backend `workspace` is always filled, and `machine` is empty when the session records no valid machine name, or when another machine's session has no readable, current summary.

No field contains a tab or a newline.

**`--once` notes on stderr:**

The exit code stays 0 with any of these. `<class>` is `unreachable`, `denied`, `timeout`, or `throttled`.

| Note | When |
|------|------|
| `note: <n> unreadable session(s) skipped` | Some of this machine's sessions couldn't be read |
| `note: <n> unreadable session(s), <m> listed as unknown` | `<m>` are other machines' sessions without a readable, current summary: `status_bucket` `unknown`, `liveness` `pending`, so after 5 minutes only `--all` prints them. The rest are this machine's, and are skipped |
| `note: other machines' sessions weren't read: <class> at <host>: the bucket couldn't be listed` | Only this machine's sessions are shown |
| `note: other machines' sessions weren't all read: <n> workspaces couldn't be read; the first: <class> at <host>` | Some workspaces' sessions are missing (`1 workspace` for a single one) |
| `note: listing truncated: a listing ceiling was reached, so some of other machines' sessions aren't shown` | The bucket holds more than the dashboard lists |
| `note: <n> hidden source(s): imported into a copy that is listed` | Sessions left out in favour of a newer copy, even with `--all` |

The last five appear only with the cloud backend.

**Examples:**

```bash
# Open the live TUI for all sessions
koto dashboard

# Snapshot for scripting
koto dashboard --once

# Snapshot for a specific session, faster poll in live mode
koto dashboard --once my-workflow
koto dashboard --interval 200

# One session in full, as JSON
koto dashboard my-workflow --detail
```

### The decisions read deadline

`koto decisions list`, `show`, `open` and `content read` each finish within an overall deadline, 120 seconds by default from the moment the command starts. `--deadline-secs <n>` sets it for one call, at least 1. It matters under the cloud backend, where a read makes many bucket requests and a bucket that answers slowly or stops answering could otherwise hold it far longer; the [cloud sync guide](cloud-sync-setup.md#the-deadline-of-a-decisions-read) says what it covers and why the default is 120.

| Exit code | Meaning |
|-----------|---------|
| 0 | The read finished; its output is the same with or without the flag, except that `open --person --at` may read more of the tree when it's passed, and may name a `place of` part in `unread`, which `--gate` doesn't pass |
| 2 | A caller error, as without the flag (including `--deadline-secs 0`) |
| 3 | An infrastructure error, as without the flag |
| 4 | The deadline passed first: stdout holds only one `read_deadline` error |

```
{"error":"koto decisions show didn't finish within its 2 s deadline: the bucket didn't answer for 1 of the 1 sessions it was asked about; pass a larger --deadline-secs to wait longer","code":"read_deadline","command":"decisions show","deadline_secs":2,"sessions_asked":1,"sessions_unanswered":1}
```

`command` names the read, `deadline_secs` the deadline it had, and `sessions_asked` and `sessions_unanswered` the session reads the command set out to make and those not answered when it passed, including any still queued behind a slow one. The error goes to stdout, where koto's other refusals go, and the command prints nothing else. Exit 4 means this and nothing else. `decisions chain`, `history`, `raised`, `precedent` and `attempts` read only this host's copies and take no deadline.

### decisions chain

Prints a session's chain as koto would walk it now, and records nothing: each session above it, in the order a decision's chain lists them, with the kind of link that reached it, and from each one the supersede hops its [supersede marker](#superseding-a-session) leads to. A hop is `confirmed` when the successor is on this host and its header carries the session id the marker names; an unconfirmed hop ends the step there. The upward walk follows the chain sessions' own links, never a successor's. The read also reports the session's own marker, or `null` when it has none.

```bash
koto decisions chain <session>
```

```json
{"v":1,"session":"worker","marker":null,"links":[{"session":"coord-1","via":"init","hops":[{"successor":{"name":"coord-2","id":"9c1e..."},"confirmed":true,"actor":{"host":"build-1","user":"dev"},"time":"2026-01-01T00:00:00Z"}]}],"incomplete":false}
```

It fails closed. A marker koto can't read (a symlink, not a regular file, over 4 KiB, or a body that doesn't parse) ends the step at that session, adds `"unreadable": "<reason>"` to its link and sets `incomplete`; the session's own unreadable marker reads as `"marker": null` with `"marker_unreadable": "<reason>"`. A successor already met on the step, or more than 64 hops, also sets `incomplete`. The read reaches only sessions this host holds a copy of, and a session this host doesn't hold exits 2.

### decisions backfill-aimed-index

Under the cloud backend, each reversal, answer and pass-up is recorded in the session that made it, so a `show` or `list` that needs the records aimed at one session used to list the aimed area of every session on the host. koto now keeps an index in the bucket: before each such record it writes, create-only and empty, a pointer `koto-aimed/<target session id>/<holder's prefix>/<holder>/<record id>`. A read lists the target's pointers and then only the holders they name.

Records written before the index have no pointer, so readers keep listing every session until a backfill has run once per bucket:

```bash
koto decisions backfill-aimed-index
```

```json
{"workspaces":2,"records":14,"written":14}
```

It lists every workspace in the bucket, writes the pointer of each aimed record that lacks one, and then writes `koto-aimed/_complete`, which tells readers to trust the index. Every write is create-only, so running it again writes nothing new. A failure stops it before the marker and exits 3; running it again picks up where it stopped. Under the local backend it exits 2, since there's no bucket. Output is the same with or without the index; only the number of bucket requests changes.

The index is bucket-wide because a host may hold sessions from several workspaces of one bucket, so the backfill walks every workspace in it. A koto older than the index still records reversals, answers and pass-ups, but without pointers, and once the marker exists readers won't see those records. Upgrade every host that writes to the bucket before running the backfill, and if an older host wrote after it anyway, run it again: it only adds the missing pointers.

### decisions open

Lists open questions across every session in this host's store, for a person or for a position. A question is an `escalate` decision with a typed recipient; it is open while it is in effect and no closing entry that counts targets it (see [decisions answer](#decisions-answer)). Open, and who a question waits on, are worked out each time the command runs, and the command records nothing. It takes `--person`, `--at`, or both together (the fleet read below); neither is a usage error (exit 2). `--format` takes only `v1`; any other value exits 2.

```bash
koto decisions open --person <handle>
koto decisions open --at <session-or-anchor>
koto decisions open --person <handle> --at <session-or-anchor> [--format v1]
```

```json
{"v":1,"person":"owner","questions":[{"identity":"58eabc99-.../000000000001","session":"A","id":"000000000001","question":"q1","text":"Postgres or SQLite for the cache?","recipient":{"typed":true,"kind":"person","handle":"owner"},"addressee":{"typed":true,"kind":"person","handle":"owner"},"addressees":[{"typed":true,"kind":"person","handle":"owner"}],"need":"decision","time":"2026-11-26T14:35:45.564Z"}]}
```

Every element carries `need` (see [needs and labels](#needs-and-labels)), `recipient`, the recipient the question was raised with; `addressee`, the one it waits on now; and `addressees`, every recipient it has had in order, starting with the one it was raised with. The last two change only through [decisions readdress](#decisions-readdress). An element adds `state` when the question's `escalate` was raised with `--subject state=<state name>:<visit>` (see [decisions attempts](#decisions-attempts)) and omits it otherwise.

Every element, in the fleet read below too, also says where the question was raised:

- `raised_in`, `{"home_id", "machine"}`: the [id of the koto home](#the-koto-homes-id) it was raised in, and that machine's name for a person to read. koto writes it when the question is raised, and `--subject` can't set it; the machine's name is the one `KOTO_MACHINE_NAME` gives when that is set. `home_id` is missing when that home had none to write, and the whole field on a question an older koto raised. A question raised again with `koto decisions inherit` names the home it was inherited in.
- `raised_in_this_home`: `true` or `false`, or `null` when koto can't tell.
- `raised_in_this_home_reason`, only beside `null`: `question_has_no_home_id`, `this_home_has_no_id`, `this_home_id_unreadable` or `this_home_copied`, the first that applies. A question that names a machine and no home always reads `null`, even when the machine's name is this one's: names change, and two machines can share one.

The same three fields are on the question in `decisions show`, `decisions list --format v1`, `decisions history` and the `questions` on `koto next`.

`--person` lists the questions whose `addressee` is `person:<handle>`, so a question shows for a person only while it waits on that person. It follows no link: a question is listed whatever its session's parent, anchor or chain.

`--at` lists, once each, the open questions raised in the named session or anchor, waiting on it now, or raised in a session below it. The position includes the sessions it continues through `--continues ... --supersede`, and the sessions a run below it continues that way. It also includes the anchor such a predecessor sat under, once that anchor's agent session was replaced: the successor was opened under a different anchor, every run the old anchor holds that was superseded went to that same successor, and every other run it holds ended, cancelled or at a state its template marks terminal (an explore or release run that finished and was kept, say), or the anchor reads closed. A lane handed to a new agent session so takes over its old anchor, the workers dispatched under that anchor are below the successor, and a question addressed to the old anchor reads as addressed to it. An anchor still holding a live run that wasn't handed over keeps it and its workers, an anchor whose runs went to two different successors is taken over by neither, a plain `--continues` takes over nothing, and a predecessor or anchor the read already reaches from above (a read at the top of the tree) stays where it is. The same holds at the root: a successor of a coordinator run held by the top anchor reads the whole tree only when every live run the top anchor held was handed to it. A session is directly below the dispatcher `koto session origin` reports for it and below the anchor holding it (below both when it has both), and "below" goes down any number of those links, matched by session name. An anchor whose dispatched-by link is missing (`koto session origin` reads `unrecorded` with `link not found` or `link write failed: store error`) is directly below the dispatcher its creating event names, unless a later `continues`, `correction` or `adopted` names another, read from the anchor's log as `koto session origin` reads it (for every event koto writes, that's where routing places it too); so its questions, and those of every session below it, are listed and fail `--gate` above it before the link is repaired. `decisions precedent` and `decisions attempts --at` read the same tree. Each element adds `relation`: `raised`, `addressee`, `both`, or `below` when the question only comes from a session below. The response names the position as `"at"` in place of `"person"`. An `--at` naming no session or anchor exits 2. Questions are ordered by time, then session name and id. An `escalate` recipient is typed as `session:<name>`, `anchor:<name>` or `person:<handle>`; `decisions show` and `decisions list --format v1` return it as `recipient` beside the stored decision, and a recipient recorded with none of the prefixes reads as `{"typed":false,"value":"<as stored>"}` and is never a person's question.

**The fleet read.** `--person` with `--at` lists the questions waiting on `person:<handle>`, or on any session or anchor (a question [routed](#routing-on-the-fleet-tree) to the raiser's dispatcher, or passed up to one, even past the position's tree), that were raised at the position or below it in the fleet tree, which can span several machines sharing one bucket. Below the position locally means what it means for `--at`. Under the cloud backend the read also follows the children pointers anchors write when they're created with a dispatcher (see [session anchor](#session-anchor)): level by level, `<dispatcher-prefix>/<dispatcher>/ctx/koto/dispatched/<child-prefix>/<child>`, each holding `{"v":1,"holder_session_id","machine","at"}`. A pointer counts only when the child's own state file in the bucket carries the same session id and its creating `anchor_started` names this dispatcher and prefix, so a pointer planted under the wrong parent is dropped without a word. A pointer whose key or body fails validation (a prefix other than 16 lowercase hex digits, a name failing the session-name rule, control characters, a body over 4096 bytes or not the expected JSON) never stops the read. Each session is visited once at each place it stands, so a cycle ends. Workflows are reached through the anchor holding them: `koto init` and `koto next` under `KOTO_ANCHOR` write a holds pointer, `<anchor-prefix>/<anchor>/ctx/koto/holds/<workflow-prefix>/<workflow>`, and the read follows it when the workflow's state file carries the pointer's holder session id and the workflow's held-by link names the anchor. A workflow gets no children pointer of its own. An anchor dispatched from a held workflow is read too, with everything it holds. A session whose holds pointer is missing from the bucket is neither listed nor named under `unread` until the home that holds it writes the pointer again (see [holds pointers](#holds-pointers)).

For a session below the position that this machine also holds, koto first lists what the bucket holds of it. The copy here is current only when its state file is the one this machine last synced, the bucket still holds that one, and the listing shows the same decision records at the same sizes. The state file and the records of a current copy are read from this machine's disk, and an object whose size or hash differs from the listing is fetched. The pointer isn't needed then to place the session: a child's own log, or a workflow's held-by link, says where it belongs. A child's pointer is still fetched for its machine when the log names none, or when the bucket's version record isn't the one on this machine. A session a pointer leads to is read from the bucket when the copy here isn't current, say because another machine went on with it or added a record. When the listing fails, takes too long or ends before its last page, the session is named in `unread` under this machine's name, and `--gate` doesn't pass. The reason starts with `this machine's copy couldn't be checked against the bucket`, or says which deadline passed. The questions this machine holds of that session are still listed when links on this machine lead to it. A session known only through links on this machine can be named too, for example when the logs here and in the bucket each hold an event the other lacks. koto also reads what the bucket holds below such a session: the children and held workflows that pointers from any machine lead to. When such a session's log records no store prefix, koto first looks up its place in the bucket, within the read's time limit and for at most 10 s, also with a larger `--deadline-secs`. When that lookup fails or takes too long, or finds a copy in two places, `unread` names the session by its name alone, with a reason that says which, and `--gate` doesn't pass. Any other part about that session, one for a damaged record for example, usually carries a prefix: that of the folder the read runs in, which may not be the session's. When there are two copies, run the read from the folder the session is bound to (its `execution_dir`, or the folder it was opened in when it has none): koto then reads that folder's copy. The position itself is looked up the same way when its log records no store prefix and the read runs from another folder. When that lookup fails, takes too long or finds two copies, `unread` names the position by its name alone, and `--gate` doesn't pass. A pointer below a linked session can also lead to a session whose name koto already took from another place. That one is named in `unread` and isn't read, with one exception: when its migration marker leads to the copy koto reads, it's the source `koto session import` left behind, and koto passes over it. A session named in `unread` by itself stands for everything below it too: what is below it may be missing from the list. This machine's name on a copy that couldn't be checked says where that copy is, not who opened the session.

The read is bounded. Below the position, each bucket request waits at most 3 s, the subtree of each child, and of each session that only links on this machine lead to, at most 10 s of waiting, and the whole listing at most 20 s, with exceptions, such as the one below. koto's requests for the position's own place and records, and for the index of entries aimed at the questions it found, aren't held to these limits, and looking for where a question's raiser stands isn't held to the 20 s. So on a bucket that takes requests and never answers, the read can take well past 20 s. The walk goes 32 levels below the position, and 32 levels below each session that only links on this machine lead to, wherever that one stands. It takes at most 256 children and 256 held workflows under one node. What lies deeper, or past those numbers, is named in `unread`.

One exception is a session this machine holds that a pointer in the bucket leads to and whose log records no store prefix. koto looks up its place in the bucket, and none of these limits ends that lookup: it can take up to 10 s, whatever `--deadline-secs` says. On a bucket that answers slowly or not at all it can take the read past its 20 s, and several such sessions can take it further. A read run from the folder the session is bound to needs no such lookup.

A wide tree on a distant bucket can need more than 20 s. Pass `--deadline-secs <n>` to wait longer, with or without `--gate`: from about 27 up, it lengthens all three limits, and leaves part of those seconds for the reads and the answer after the listing. Any smaller value, and none at all, keeps the limits above. No value changes the 10 s for looking up the place of a session that records no store prefix. koto reads many parts at once, but a stalled one can still hold up others. Whatever a deadline or a cap of the listing cut off is named in `unread`, and without `--gate` the command still exits 0. The command as a whole has [a deadline of its own](#the-decisions-read-deadline), and when that passes it exits 4 and prints no list. A part named `place of <prefix>/<session>` means koto couldn't tell where that raiser stands, so entries about its questions, a carry among them, may not have been counted, and `--gate` doesn't pass; its reason says whether the time ran out or a read failed. It appears only when `--deadline-secs` lengthened the limits: without that, a raiser koto failed to look up is passed over, so an entry about its question may go uncounted with nothing in `unread`, and `--gate` may pass. koto stops looking for raisers before those seconds are up, but waits for a read already under way. A part named `decision <id> of <prefix>/<session>` is a record koto couldn't read, which may be a question: the bucket didn't give it, it's damaged, it's over the size limit, or its file in this host's store can't be opened. One named `record <id> of <prefix>/<session> aimed at a question of <raiser's session id>` is a carry, a pass-up, an answer or another entry about a question that koto couldn't read, and `records aimed at questions of <raiser's session id>` means koto couldn't get such entries held outside the tree; without them a question may be missing from the list or shown waiting on the wrong recipient. One named `entry <key> of <prefix>/<session>` is an entry koto can't read. One named `<prefix>/<session>` alone means that session's decisions couldn't be listed, or what tells koto whose records it holds couldn't be read. Under the local backend the parts name the session without a prefix. The readable records of the same session still count, so its other questions are listed beside the part. `--gate` passes with none of these, with or without `--deadline-secs`, and a later read that gets the record clears it. The part's reason says what went wrong, and never quotes the record: a failed request may clear on the next read, while a record that is damaged or over the size limit, or one whose copies differ between the bucket and this host, won't until it is fixed. A record of a kind this koto doesn't know may have been written by a newer one, and clears once this koto is upgraded. What `koto session replace` leaves in the session it replaced isn't named. After a replace that starts a new log (`--restart`), records the session carried from an import aren't read. A part named `close of <prefix>/<anchor>` means koto couldn't tell whether that raiser has closed, so its questions' `raiser_ended` reads false without being known; `--gate` doesn't count it.

```json
{"v":1,"items":[{"identity":"58eabc99-.../000000000001","question":"Postgres or SQLite for the cache?","raised_by":"anchor-child","machine":"build-2","age_seconds":42,"waiting_on":"person:owner","raised_by_now":"anchor-child","waiting_on_now":"person:owner","kind":null,"raiser_ended":false,"key":null,"links":[],"anomalies":[],"need":"decision","recipient":{"typed":true,"kind":"person","handle":"owner"},"need_kind":"ask","options":[{"label":"postgres","meaning":"confirmed"},{"label":"sqlite","meaning":"declined"}],"unverified_answers":[]}],"unread":[],"limits":[]}
```

Each item names the raiser, its machine (see below), the question's age in whole seconds, `waiting_on`, the recipient it waits on now, `raised_by_now`, the newest session continuing the raiser through `--continues ... --supersede` (the raiser itself when none does), `waiting_on_now`, the recipient now standing for `waiting_on` (`session:<newest>` for a superseded session, or for an anchor a superseding run took over, as above; otherwise `waiting_on` itself; the two only place the question and don't change who may answer it), and `raiser_ended`, true once the raiser was cancelled or its anchor reads closed (on another machine, once its close marker is in the bucket). For a linked session closed on another machine it can stay false. `kind` is the lifecycle entry the question stands on, `carried` or `settled-on-intent`, else null; `key` is the raise's `--subject key=...` or null; `links` lists the identities its `links_to` names plus those naming it. `anomalies` lists lifecycle entries whose writer the rules don't allow, which don't count, and `unverified_answers` lists the person's answers that don't read as the person's on this machine. `need` and `recipient` are what the question asks for and the recipient it was raised with, as the `--at` form gives them; `need_kind` is the typed need's kind (`ask`, `action`, `check` or `review`, and `ask` for a question raised without `--need-file`), and `options`, present only on a need raised with options, lists each option's `label`, `meaning` and any `description`. The `--person` and `--at` forms carry the same `need_kind` and `options` on their elements. `limits` has one `{"session","open","limit"}` entry for each run with an item in the read whose open needs waiting on any person pass twenty, counted as a raise counts them, with `session` the run's newest session; it is empty otherwise, and the read still lists every item. `--gate` prints the owner gate's verdict over the same read instead, leaving out a question that waits on a session or anchor outside the position's tree, and a record koto read but doesn't understand that is aimed at one, or at a question raised outside the tree (a record koto couldn't read always fails the gate); the koto-user command reference describes it, along with `decisions carry`, `decisions moot`, `decisions settle-on-intent` and `koto owner trust`. `unread` lists the parts of the tree the read couldn't take, as `{"machine","part","reason"}`, none of them ever empty, with `machine` reading `machine not known` when koto didn't learn it; when the bucket can't be reached, the position's children are named there rather than left out, or the position itself when its own place couldn't be looked up, so an empty `items` with an empty `unread` means koto found nothing waiting. When the position is an anchor, the read takes its whole family: the family's first anchor and every successor koto opened it as (`<anchor>-s2`, `<anchor>-s3`, and on), each with everything below it, so a read at any of them lists the same needs. A need reached from two of them is listed once. `covered` names the sessions the read took: the family's anchors, first anchor first, or the position alone when it isn't an anchor. An anchor that only shares the name's start (`anchor-abcx` beside `anchor-abc`) isn't in the family. Without `--format`, a position naming no session or anchor in the local store exits 2 with the same message as `--at`. With `--format v1`, the read refuses a position it can't take with one object on stdout, `{"v":1,"error":{"code":...,"message":...}}`, so a reader can tell a store that holds nothing there from one it couldn't read: `unknown_session` exits 1 when the store holds no session by that name, `no_anchor` exits 1 for an `anchor-` name the store holds no anchor by, and `store_unreadable` exits 3 when the store couldn't be read to tell. A name that isn't a session name still exits 2.

An item's `machine` is where koto places the session that asked, while `raised_in.machine` is the machine's name when the question was raised, so the two can differ. Under the local backend, every item's `machine` is this machine. Under the cloud backend it comes from what led koto to the session. The position's is this machine. For a session a pointer led to, it's the one the pointer names when koto read the session from the bucket. When koto read it from this machine's disk, the log wins if the two differ, unless the log names no machine or the bucket's version record isn't the one here; then the pointer is asked. A linked session's questions are listed under the machine its log names, or `machine not known`. A linked session is one that only links on this machine lead to. A workflow a pointer led to takes the machine of the session that holds it. A workflow this machine holds below a linked session is a linked session too, so the machine its own log names counts, even when the log of the session holding it names none. Whenever none of these gives a name, it reads `machine not known`.

### decisions answer

Answers a question another session raised, recording an `answer` decision with outcome `answered` in the answering session, or closes a question from the session that raised it, with outcome `withdrawn` or `settled`. A program acting for a person can also answer a need for that person by one of its options, or by one its stored content offers when its record has none; see [an answer through a program](#an-answer-through-a-program).

```bash
koto decisions answer <raiser-session> <decision-id> --in <session> --text <text> [--by session] [decider flags]
koto decisions answer <raiser-session> <decision-id> --in <session> --by person:<handle> --prompt <harness>/<call>/<position>
koto decisions answer <raiser-session> <decision-id> --in <session> --by person:<handle> --typed <harness>/<turn> --digest sha256:<hex> (--option <label> | --words-file <path> | --words <text>)
koto decisions answer <raiser-session> <decision-id> --by person:<handle> --program <name> --option <label>
koto decisions answer <raiser-session> <decision-id> --in <raiser-session> --outcome withdrawn --reason <why> --by session
koto decisions answer <raiser-session> <decision-id> --in <raiser-session> --outcome settled --text <text> (--basis <session>:<id> | --evidence event:<session>:<seq>) --by session
koto decisions answer <raiser-session> <decision-id> --in <raiser-session> --outcome settled --option <label> --basis <session>:<id> --by session
```

`--outcome` takes `answered` (the default), `withdrawn` or `settled`; any other value exits 2 on field `outcome`.

The answer's target is the question's identity, the raiser's session id with the decision id, so it never answers a later session that reuses the name. It is written under `ctx/koto/aimed/<raiser's session id>/` in the `--in` session, and nothing is written in the raiser's session when that's another one. Prints `{"v":1,"session":...,"id":...,"status":"in-effect","question":"<identity>","decision":{...}}` and exits 0. A person's answer also has `settled_by` (`person`) and `reading`, how the answer reads on this host. Once recorded, the question no longer lists in `decisions open`, and the raiser's `koto next` reports the answer in its `questions` array.

Refusals exit 2 and write nothing: `decision_not_found` when the raiser holds no such decision; `invalid_decision` when it isn't an `escalate`, when its recipient is untyped, when it doesn't read `in-effect` (a reversed question takes no answer), or when an `answered` answer's `--in` names the raiser (field `in`), except [a person's answer in the anchor that asked](#a-persons-answer-in-the-anchor-that-asked). A session's answer is also refused when the question waits on a person (field `by`), when `--in` isn't the session or anchor the question waits on now nor a session continuing it (field `in`), and when the question is already closed (field `id`, naming the entry in effect as `<session>:<id>`). A person's accepted answer is taken whenever the question is in effect, closed or not, since it outranks what closed it. A withdrawal is the exception. An answer to a withdrawn question is refused, whether or not the question has options on its record. A person's answer to a session that runs in another koto home is refused before any of this, see [where a person's answer is recorded](#where-a-persons-answer-is-recorded). A question that was replaced has rules of its own, [below](#answering-a-question-that-was-replaced). An answer, a settle and a withdrawal can't be reversed; `decisions reverse` aimed at one is refused with `reverses_answer`.

<a id="a-persons-answer-in-the-anchor-that-asked"></a>**A person's answer in the anchor that asked.** An agent session that drives no workflow has one koto session, its anchor. When it asks a person a question there and the person replies in the same conversation, `--in` may name that anchor: `koto decisions answer <anchor> <decision-id> --in <anchor> --by person:<handle>` with `--prompt` or `--typed`. The reply is checked before anything is written, and it is accepted only from the conversation the anchor was opened for: the anchor's log has to name the agent session the evidence is from. Evidence from another agent session exits 2 with `prompt_unverified` (field `prompt` or `typed`); record that answer with `--in` naming that agent session's own anchor. When the log names no agent session, can't be read, or has a damaged line that may hide the one asked about, koto refuses with a code of its own, `agent_session_unknown` (exit 2, field `in`). Under the cloud backend the answer goes through the same check of [where the asking session runs](#where-a-persons-answer-is-recorded) as a person's other answers. The answer closes the question and is kept with the anchor: `koto session cleanup` refuses to remove it without `--force`, and once it's removed, a copy of the answer left elsewhere doesn't stand for the question. A session's own answer is still refused there, and so is a person's answer in a workflow session that asked. A caller that has to know whether the installed koto takes such an answer can look for the phrase `may name the asking session when it is an anchor` in `koto decisions answer --help`.

<a id="where-a-persons-answer-is-recorded"></a>**Where a person's answer is recorded.** koto records a person's answer in the koto home where the asking session runs, whichever way it was given: `--prompt`, `--typed` or `--program`. A session runs in the koto home that wrote its last step to its log: its start, its import, a `koto session replace` with or without `--restart`, or what a `koto next` or `koto rewind` added. For an agent session's anchor it's the last `koto session anchor open`, so an agent session resumed on another machine runs there once its anchor was opened there. Retrying a failed child counts as a `koto rewind` of that child. When a newer session continues the asking one, or replaced it under its name or another, the newer one counts. A context key, a child's result, a change of folder or a later push doesn't move a session, and neither does a `koto next` that adds nothing to the log, as on a finished session. Attaching to a session with `koto init <name> --attach-live` doesn't move it either. Until the first `koto next` on that machine, an answer to a question raised there after the attach is refused there, and recorded where the session's last step was. One `koto next <name>` on that machine settles it.

Under the cloud backend koto looks this up before it checks anything else about the question or the answer, and before it writes anything. It reads one session of the store, never the whole store. `--offline` and `--allow-store-mismatch` don't skip the lookup, so even under `--offline` an answer sends its few reads to the store. The command needs the settings of the store the session belongs to; with others it's refused with `store_mismatch`. With a local store there's only one koto home, and nothing is looked up. An answer a session gives itself, a settle and a withdrawal aren't checked either.

| koto finds | Result |
|------------|--------|
| The session runs in this koto home | The answer is recorded |
| It runs in another one | `session_elsewhere`, exit 2, with `session` and `machine`, the other machine's name or `null` |
| koto can't tell | `session_place_unread`, exit 3, with `session` and `reason` |
| Neither the log nor the version record names a koto home or a machine, and the session didn't replace another | The answer is recorded |

Both refusals write nothing, here or in the store. A signed answer is refused too: `koto owner trust` decides how a recorded answer is read, not where one may be recorded. After `session_elsewhere`, give the answer on the machine it names. Running `koto next` here instead would carry the session on here, so do that only when it's meant to go on here.

| `reason` | What happened | What helps |
|----------|---------------|------------|
| `unreachable` | The store can't be reached | Try again once the network is back |
| `timeout` | Finding out took too long. The refusal comes within 6 seconds of the command's start | Answer on the machine where the session runs, or try again here once the network is back |
| `throttled` | The store turns requests away for now | Try again in a few minutes |
| `denied` | The store refused this machine | Check this machine's access to the store |
| `copied_home` | The last step's id is one this koto home shares with the home it was copied from, or this machine's identifier changed | A person runs `koto session new-home-id` on the copy, then `koto next <session>` once if the session runs here |
| `unreadable` | koto can't read what says where the session runs, or it contradicts itself | Waiting doesn't help. The message names the cause and what to do |

A step written by an older koto, or in a koto home whose id can't be used, names no koto home. An id on an earlier step is out of date then. koto compares two other signs with this machine: the version record's `machine_id`, which names the machine that wrote to the session last, and the machine's name in the log. When both are this machine's, the answer is recorded; when neither is, the session runs elsewhere; when they disagree, the reason is `unreadable`. One `koto next <session>` that adds a step, run where the session runs, settles it.

When the message says that the copy here has a step koto didn't find in the store's, the step may only be waiting here, for example because it was taken with `--offline` right after `--keep remote`. Then the message names `koto session flush <session>`: run it on this machine and answer again. If both copies have changed, the flush is refused with `session_conflict`. koto doesn't name the flush while a context file waits here too, since the flush would send that file and could replace a newer one in the store. Nor does it when one of the two logs has no session id and they share no step, since it can't tell then that both are the same session's. In that case no message names `koto session resolve` either, and none names `koto next`: each could put one session's log in the place of another's.

When the message only says that both copies may have changed or that this machine has none, or that koto can't read the version record, it names no command, because each way out can lose something. The safe one is to raise the question again in another session. Otherwise go to the machine where the session runs and choose which copy stands: `koto session resolve <session> --keep local` drops what only the store has, and `--keep remote` drops what only that machine has. Look first whether both copies are the same session's: if the name was used again, the copy that's dropped is another session's (see [Handle conflicts](cloud-sync-setup.md#6-handle-conflicts-rare)).

The reason is `unreadable` in six more cases:

- The session's log is in two places of the store, as an older koto could leave it when the session's commands ran in two folders. The message names the session's folder. On the machine where the session runs, answer in that folder. If the folder is gone, make it again, even an empty one: the answer goes through there. The message names no command, because the session's name may have been used again in that folder, and a `koto next` could then replace one session's log with the other's.
- The question is on this machine, but its session's log is neither here nor in the store under this folder. Answer on the machine where the session runs, from the session's own folder.
- The store holds another session of that name than this machine does, for example because the session was removed on another machine and the name used again there. Raise the question again in another session, and say in its text that it takes the old one's place. Leave the old question as it is. From this machine, run no command that writes to that name, for example `koto next`, `koto session flush`, `koto session resolve` or a withdrawal of the old question: each can replace the new session's log in the store.
- Another session took this one's place, and koto didn't find that one: a newer session started with `koto init --supersede`, a replacement by `koto session replace`, under the same name or another, or an import. The older log is closed then, so koto never records the answer there instead. The other session may run on another machine with its log not in the store yet, or it was removed after it finished. Raise the question again in another session. If `koto init` broke off while it started the newer session, run the same command again on the machine where it was started, then answer again.
- The session replaced another one, and the replacement's line names no koto home. An older koto makes every replacement that way, and so does a koto home without a usable id. The log is then a copy of the replaced session's, so the machine it names doesn't count. Neither does the version record, since a machine that only adds a context key writes it too. The answer is refused everywhere until the session's next step, also when there's only one machine and when the session's own machine has written to it since. Run `koto next <session>` once on the machine where the session runs, then answer there. A session that has ended or was cancelled takes no step any more, so raise the question again in another session.
- The store held the session's log and no longer does, for example because the session was removed on another machine. koto knows that from what this machine noted when it last synced the session. Raise the question again in another session, and say in its text that it takes the old one's place. Leave the old question as it is. From this machine, run no command that writes to that name, for example `koto next`, `koto session flush` or a withdrawal of the old question: each can put the removed session back into the store. The same message comes when this koto home was switched to another store and the session's log doesn't say which store it belongs to. Switch back to the session's own store then and answer there.

What koto can't see:

- Without an id on the last step, two koto homes on one machine, or two machines with the same hostname, look the same.
- Without an id on the last step, `koto session resolve <session> --keep remote`, run on a machine where the session doesn't run, can make that machine accept an answer.
- If a session was carried on elsewhere and that machine's writes haven't reached the store yet, both machines can record an answer to the same question. koto doesn't report that as a conflict, and the two machines can show different answers, so give the answer once, on the machine where the session runs.
- `koto session replace` and `koto session anchor open` don't make an id for the koto home. In a home without a usable one their line names no koto home. After `koto session anchor open` koto then goes by the two other signs until a later step has an id. After `koto session replace` it refuses every answer until the session's next step.
- `koto session anchor open` fails on a machine that has no copy of an anchor the store holds. An agent session resumed there doesn't move then, and an answer is still recorded where its anchor was opened last.
- A question of an older anchor goes by that anchor's own last step, even when a later anchor of the same agent session was opened in another koto home.
- If `koto session import` breaks off before it marks the old session as moved, that one stays open. An answer is then still recorded in the old koto home, although the imported copy may already run in the new one.
- If this machine kept no record of its last sync and never pushed the session itself, koto can't tell that the store held the log and no longer does. The answer is then recorded here.
- koto reads at most the last 2 MB of a log that this machine doesn't hold as the store has it. When the last step lies further back, the reason is `unreadable`.

The 6 seconds cover the lookup, not the writes that follow it. A program that stops koto after a while can't tell whether anything was written; it reads the question again to find out.

<a id="answering-a-question-that-was-replaced"></a>**Answering a question that was replaced.** This is about the owner's own answer, picked at a prompt or typed. The owner's answer to a replacement is final for the questions it replaced: once koto finds it there, it takes no other answer on any of them. Until then, an answer to a question taken over with `koto decisions inherit` counts for its replacement too, as long as both ask the same thing with the same options; when they don't, koto refuses it and names the question to answer. A withdrawn or reversed question takes no answer, neither directly nor through an older one. When the older question was answered first and the replacement still takes an answer of its own, that answer is the one in effect on the replacement and cites the older one in its `basis`; the older question keeps showing the answer it got.

Each refusal writes nothing. `invalid_decision` on field `id` (exit 2) carries `question`, `replacement` (both identities) and a `reason`: `replacement_answered` when a replacement has the owner's answer, also when that replacement was reversed later, with `answer` naming it by `session` and `id`, or `question_replaced` when none has but the answer wouldn't count, because a replacement asks something else or doesn't link back to the question it replaced (`koto decisions inherit` writes that link); `replacement` then names the newest one. When no replacement has the owner's answer, an answer is refused as one to a closed question is, with no `reason`, `question` or `replacement`, if a replacement was withdrawn or reversed, or if a session's answer with outcome `answered` or `settled` closed it and it would refuse the owner's answer itself: it has options on its record, or the owner's answer is a typed reply. "The same thing" means the question, its text, its context and problem, the kind of need, the options with all they say and their order, and the stored content, word for word.

koto learns of a replacement from the session that made it. When that session isn't on this machine, koto can't tell that the question was replaced. When a session that is here names a replacement that isn't, or a replacement's answer can't be verified here, koto can't tell whether an answer still counts and refuses with `replacement_unreadable` (exit 3). Replacements that lead back to one another are refused with `replacement_unreadable` too.

When more than one of these holds, koto follows the replacements from the oldest to the newest, and the first that has the owner's answer (`replacement_answered`) or can't be read (`replacement_unreadable`) decides. When there is none, a replacement that was withdrawn, reversed or closed by a session's answer as above comes before `question_replaced`.

**Withdrawing and settling.** Only the session that raised the question, matched by session id, or a session continuing it through `--continues ... --supersede` records these, and only with `--by session`; anything else exits 2 (field `in` or `by`). Either is refused once the question is closed. A withdrawal needs `--reason` and may leave out `--text`. A settle needs `--text`, or `--option` for a need with options (see below), and evidence:

- For a question that waits on a person, the question needs a `label`, and `--basis` must name an accepted answer of that same person that reads `verified`, is the entry in effect on its own question, and answers a question with the same `label`. The message names what failed: no basis, a session's answer, an answer of another handle, a remote reading, an answer no longer in effect, an answer to a question that no longer reads in effect (a reversed precedent), a label that differs, or no label. A settle already stored stops counting when any of these becomes true of its basis.
- For a question that waits on a session or anchor, a `--basis` naming a decision that reads back and is neither the question itself nor an entry aimed at it, or an `--evidence event:<session>:<seq>` pointer, which koto checks for its form only.

A `credential` or `reserved-step` need can't be settled (field `outcome`); it can be answered, passed up or withdrawn.

**Settling by option.** A need raised with options is settled by option only, since free text can't say which meaning was chosen. The raiser passes `--outcome settled --option <label>` with its `--basis`, and leaves out `--text`: the settle's text is the label, and `--option` with `--text` is a usage error. The label must match one of the need's options byte for byte, and the settle records the option and the meaning the need gives it. A settle of a need with options that gives `--text` and no `--option` is refused on field `option`, and so is `--option` on a need with no options. `--option` with any outcome other than `settled`, outside `--typed` and `--program`, is a usage error (exit 2). The basis rules above still apply, and a counted [program answer](#an-answer-through-a-program) of the same person to a need with the same label is an accepted basis. A settle by option prints the usual object plus `option` and `meaning`, and `decisions show`, `decisions history` and `decisions raised` report it with settled-by `session`, the option and the meaning.

A settle, a withdrawal, a typed answer, a prompt answer and a program answer to one need each take the need's `typed-question` marker on this host, waiting up to 10 seconds for another writer to let go of it, and check the need again under it and the holder's lock. Whichever of two racing writers comes second is refused as closed, on field `id`. The exception is a prompt answer to a question with no options in its record: it takes the marker too, but coming second to an answer it isn't refused, and it is the one in effect over the earlier answer. A person's prompt or typed answer to a question that was replaced takes the marker of each replacement too, within the same 10 seconds. A wait that runs out exits 3 with `decision_write_failed` and writes nothing; run the command again.

**Which entries count.** An entry is judged each time it's read, against who the question waits on at that moment, and the stored status never changes. A person's verified answer counts whoever recorded it. Any other `answered` answer, including a person's answer that reads as a remote session's, counts only from the session or anchor the question waits on now, or a session continuing it, and never while the question waits on a person. For a question waiting on an anchor a lane's successor took over (the same takeover that places it beside the successor, above), the successor run, a run that later continues it through another hand-over, and the anchor holding each also count as the anchor; so does the old anchor itself. An answer or pass-up koto accepted that way is stamped `stood_for: anchor:<name>` and keeps counting once the anchor stops reading as taken over, say because a live run opened under it later; a new one is then refused. It counts only while the superseded run, and each run between it and the one that answered, is in the store: remove one (`koto session cleanup`) and a question only that answer closed reads open again, as it does for a question waiting on the superseded run itself. A settle or withdrawal counts only under the rules above. Of the entries that count, a person's verified answer is in effect over any session's, whichever came first; between two person answers, the one the other doesn't cite in its `--basis` wins, then the later. With no person answer, the earliest counted entry is in effect.

`decisions show` and `decisions list --format v1` add to every `answer` and `readdress` entry `counted` (`true` or `false`) and, when it's false, a `reason`: `not_addressee`, `waits_on_person`, `not_raiser`, `person_decider`, `no_reason`, `need_not_settleable`, `settle_basis`, `no_question`, `after_fence` (written in a fenced session after its fence), `destination` or `skipped`. `reason` is always a code: an unreadable entry lists `reason: integrity` and the failed check in `detail`. Every `answer` entry also carries `governs`, `true` on the one entry in effect. An entry that doesn't count is still listed and closes nothing. One reason comes with `counted: true`: `question_gone`, on a person's answer that reads `verified` here and whose question left the store with its raiser, when no stored reversal of the question and no readable answer replacing it says otherwise. It governs, and it is the answer [decisions precedent](#decisions-precedent) lists for that question. Any other answer to a question that's gone reads `no_question`.

The raiser's `koto next` reports the entry in effect when it's an `answered` answer: if a person's answer later outranks a session's answer the run already cited, the question is reported again with the person's answer until the run cites that one. A question the run withdrew or settled itself isn't reported.

**A person's answer.** `--by person:<handle>` needs `--prompt`, the evidence that the person was asked: the harness session that asked (it must be the one running the command, `CLAUDE_CODE_SESSION_ID`, and, when koto has recorded a harness session driving the answering session, that one; [in the anchor that asked](#a-persons-answer-in-the-anchor-that-asked), one that anchor was opened for), the id of its `AskUserQuestion` call, and the 1-based position of the question in that call. The question must carry a `packet` and its content must be stored (see [decisions content](#decisions-content)). After `koto session replace --as` the content can be in the new session only; koto reads it there when the session that raised the question no longer has it, and it must match the question's digest as before. The prompt must show the question with its `prompt_header` as the question's `header`, and the content's question text and option labels exactly, in order. koto reads the call and its result from the harness session's record under `.claude/projects/` in your account's home as the system's user database gives it (`HOME` doesn't move it, and a record whose real path is outside that folder is refused; a harness configured with `CLAUDE_CONFIG_DIR` keeps its records elsewhere, so a person's answer there always fails the `record` check) and records the person's reply from the result as the answer's text; `--text` isn't needed and is ignored. The entry stores the pointer with the mark `verified`, labelled `observed`, and the decider's handle labelled `handed`. The decider's `surface` is `terminal`, or `hosted` when the record shows that another program hosts the session (see [Where the person answered](#where-the-person-answered)). The call and its result must be in the harness session's own conversation, not a subagent's, and the call must have been made no earlier than the question was raised. The reply's permission source must be exactly `user_temporary`, the value the harness records for a reply the person gave. One call position verifies one answer on a host: koto keeps a marker for each position used under the koto root, so a second answer citing it from any session is refused while the first is being written or once it is stored. A marker left by an answer that stopped before it was stored is taken over.

`decisions show`, `decisions list --format v1` and each answer in the `questions` on `koto next` carry a `reading`. On the host that recorded the answer it reads `"verified"`, from the session that recorded it. Anywhere else (a copy brought by a pull or an import, on another host or under a new name on the same one, or the session directory copied to another koto root) the mark reads `remote` and the reading `a remote session's answer`. An [answer through a program](#an-answer-through-a-program) reads `program` everywhere instead. The host keeps a note of each answer it verified beside the session's context, sealed with a host identity kept under the koto root and the answer's stored bytes; no sync or import carries either. `koto context get` prints the stored body as written, and its mark is not the reading. The reading guards against a remark relayed or typed into a session being taken for an answered prompt, and against copies that arrive by import or pull; it isn't protection against a process running as you that sets out to forge. Reading the koto root's `host-id` is enough to seal a hand-written answer, and a copy of the whole koto root on another machine still reads verified. A `host-id` its group or others may write is not used.

When koto can't confirm on this host that it checked a person's answer, and the answer's signature doesn't count on this machine either, it records nothing and exits 3 with `decision_write_failed` and the reason. The refusal has no `field`, since nothing in the command is wrong, and it says whether the question is still open: a person can also answer one that's already closed. Once the cause is fixed, the same answer can be given again; a typed reply has to be typed again if a later turn has started or 15 minutes have passed.

A person's answer that fails a check exits 2 with code `prompt_unverified`, field `prompt`, and a message naming the pointer and the check: `session`, `record`, `call`, `tool`, `position`, `identity`, `question-text`, `options`, `result` (the call was denied or errored, or the reply didn't come from the person), `sidechain` (the call or result is a subagent's), `time` (the call was made before the question was raised), `shape` (the record lacks a field koto reads, holds the call or its result twice, puts the result before the call, or has a line over 16 MiB or more than 1 GiB in all), `call-position-reused` or `content`. Evidence from an agent session that [the anchor that asked](#a-persons-answer-in-the-anchor-that-asked) wasn't opened for has the same code and field, and its message names no check. No text from the record is printed. A prompt that ended without an answer to the question is refused with a code of its own, `prompt_unanswered` (exit 2, field `prompt`): it was skipped, dismissed or closed after a wait. koto reads that from the accepted result: the question has no answer, an empty one, or `[No preference]` where the question doesn't offer that as an option; the result carries `afkTimeoutMs`; or a note in its `annotations` for the question has `unanswered` set. The notes are read per question, so an answered question on the same card is still recorded, while a note under a key that is no question on the card refuses them all. Nothing is recorded and the question is still open: ask it again. Don't keep the pick to record it later, as there's none to keep. `koto owner trust` refuses such a prompt under its own code, `owner_turn_required`. Without `--prompt`, a person's answer is refused with a message saying it needs the question-prompt evidence; `--prompt` with `--by session` is refused.

**A person's typed reply.** When the person answers in their own words in the session they're working in, rather than through a prompt, `--typed` takes the place of `--prompt`: the harness session (the one running the command, checked as for `--prompt`) and the id of the turn the person typed, with `--digest`, the SHA-256 of that turn's text as `sha256:<64 lowercase hex digits>`. koto reads the record itself, in the same place it reads a prompt from, and accepts the turn only when it is the record's latest turn, in the session's own conversation, started by an entry labelled as typed by a person, placed after the session's opening turn (`turnPosition.turnIndex` of 2 or more: a dispatched session's first prompt carries the same label as typed text, so the opening turn never counts), started no more than 15 minutes ago and no earlier than the question was raised, and its text hashes to `--digest`. The reply must also be to a message that put the question to the person: the assistant text the session wrote in its own conversation between the entry before the turn and the turn (a meta entry or a hook's row in between doesn't count as one) must name the question by its `prompt_header` (`#` and eleven hex digits, as `decisions show` prints it) or its full identity, with no id character running on from either end. A turn answers only the questions that message named, so one reply answers several questions only when the message named each of them. In a session another program hosts, every message that program hands over carries the prompt source `sdk`, whoever wrote it. There a turn counts as the person's only when the program states so: the entry has `turnOrigin` `human` and an `origin` whose `kind` is `human`. With `origin` missing, null or of another kind, the turn is refused. All other checks apply to it as to a typed turn. This prevents mistakes. It doesn't prove who typed, and a host that states something false is believed. When the session reads as unattended, by `KOTO_RUN_MODE=unattended` or because the harness marks it as a background one with `CLAUDE_CODE_SESSION_ATTENDED=0` (even where koto's run mode is unset), only such a stated `sdk` turn is taken. Any other turn is refused, and so is one koto can't find or read: a prompt another program delivers into an unattended run, such as a retask or a resume, carries the typed label too, so a turn labelled `typed`, `queued` or `suggestion_accepted` is refused there whatever its `origin` says. `--run-mode attended` doesn't change what the session reads as, and `--run-mode unattended` refuses every typed reply. A turn whose text holds something shaped like a secret (a GitHub, Anthropic, AWS or Slack token, or a private key block) is refused, without printing it. A turn with any label the harness gives to text no person typed (a background notice, a scheduled wake-up, another session's message, a hook's row or a harness notice) is refused. The answer is then either `--option <label>`, one of the question's option labels exactly as stored, which that same message must also name (as whole words, in any case), so the message put that option to the person (for a short label such as Yes, No, A or OK, which ordinary prose matches, this proves little), or the person's words, which must be the turn's whole typed text once whitespace is normalized: part of it is refused, since a fragment can say the opposite of the whole. The words come from `--words-file <path>`, or from standard input with `--words-file -`, so they never appear in the process list; `--words <text>` takes them on the command line. The question must be open and wait on the `--by` person now; one that's closed, withdrawn or passed to someone else is refused. The entry stores the pointer in `prompt`, with `call` holding the turn id, `position` 1, the mark `verified`, and `typed {at, digest, text}`, the turn's time, digest and full typed text, so a reader can see what the person wrote behind an option. `decisions show`, `decisions list --format v1` and each answer in a `questions` list print `evidence`: `typed-turn` for such an answer and `prompt` for a pick at a question prompt. The decider's `surface` is `hosted` for a stated `sdk` turn and `terminal` for any other. It reads, counts and closes the question as a prompt answer does. Its attestation adds `typed {evidence, turn, digest}`, and its signature covers them under the domain `koto-answer-attestation-v2`, so an answer whose `typed` evidence is stripped or whose text is rewritten reads unverified with reason `evidence` or `signature`. A koto that predates typed answers drops `typed` when it reads the answer, so the answer it reads matches neither the host's sealed note nor the signature, and it reads the answer unverified: it fails closed. One turn may answer several questions, but not the same question twice. On one host, one typed answer to a question is recorded at a time, and the question is checked open again under the write lock, so of two typed replies racing on one question the second is refused. A failed check exits 2 with code `prompt_unverified`, field `typed`, and names the check: `session`, `record`, `turn`, `sidechain`, `latest`, `typed`, `opening`, `window`, `time`, `digest`, `words`, `option`, `offered`, `content`, `shape`, `named`, `secret` or `turn-reused`. As for a prompt, a turn from an agent session that the anchor that asked wasn't opened for is refused without naming a check. No text from the record is printed. The record can't show a prompt another program delivered with the typed label after the opening turn; the calling skill reads that program's own ledger before it runs this command, and koto doesn't.

**The answer rings the raiser's wake.** Before the command returns, a recorded answer, whether a session or a person gave it, appends one line to the raiser's wake file, `~/.koto/wakes/<raiser>` (under the koto home), and, when the raiser was superseded, to the newest session continuing it, the same file and the same ring [Leg wakes and request watch](#leg-wakes-and-request-watch) describes. A `koto request watch --session <raiser>` running with a cursor from before the answer returns `woke: true`. The line is an opaque token: it carries no answer text, question text, identity or answering session's name, and the raiser's next tick reads the answer from the store whatever the file holds. Ringing never fails the answer: with no koto home, an unwritable `wakes/` directory, or a symbolic link, directory or FIFO at the path, the answer is stored, the command exits 0, one warning goes to stderr, and the path is left as it was. A person's answer rings once the answer and its verified-answer note are written, exactly as a session's answer does. A refused answer rings nothing.

**Retention.** While the question is open its raiser is kept, at its terminal tick for `open_question` and by `koto session prune` with its hierarchy. The answer, whoever gave it, is an edge between the answering session and the raiser, so the answering session is in the raiser's hierarchy, and `koto session cleanup` refuses to remove it while its answer is the one in effect and the raiser is in the store (see [session cleanup](#session-cleanup)). A person's answer that reads `verified` on this host keeps its session longer: at its terminal tick it is kept for `person_answer`, no prune removes it, and cleanup refuses it with `held: "person_answer"` until `--force`, even after the question has closed or its raiser is gone, because it is the precedent a later settle cites.

#### Where the person answered

The `surface` of a person's answer given with `--prompt` or `--typed` is `terminal` or `hosted`. koto takes it from the harness's record of the session, by the `promptSource` label the harness puts on a message.

- **A typed reply** has the label itself: `sdk` gives `hosted`, anything else `terminal`.
- **A pick at a question prompt** has no such label, so koto goes by the messages before it: the last one, in the order of the record's lines, whose label it knows. `sdk` gives `hosted`, whoever wrote that message; `typed`, `queued` and `suggestion_accepted` give `terminal`. Messages of a subagent, lines that can't be read, and messages without a label or with another one are passed over. With none left, the surface is `terminal`; the answer is never refused over it.

So a pick's surface can be wrong when the person moved between the two: if they open a hosted session in a terminal and answer a prompt there before typing anything, it reads `hosted`, and the other way round `terminal`. Nothing depends on it: a `hosted` answer reads, counts and closes the question exactly as a `terminal` one. Only koto writes `hosted`; `--surface` refuses it, as it refuses `program`. Answers already stored keep the surface they have.

#### An answer through a program

A program acting for a person, such as an app the owner uses to clear what waits on them, answers an open need for that person by one of its options, in one command, with no harness evidence, no workflow and no agent session:

```bash
koto decisions answer <raiser-session> <decision-id> --by person:<handle> --program <name> --option <label>
```

`--program` takes the program's name and needs `--option`, the option the person picked, exactly as labelled. The options come from one of two places. A need raised with `--need-file` has them in its record, and only those answer it, whatever its content lists. A question whose record has no options is answered by the ones its stored content offers (the `options` in the content [`decisions content write`](#decisions-content) stored), as long as that content still matches the digest the question was raised with. It conflicts with `--prompt`, `--typed`, `--in`, `--text` and `--outcome`, and with the other flags a session's answer or a typed reply takes (`--digest`, `--words`, `--words-file`, `--agent`, `--run-mode`, `--basis`, `--evidence`, `--reason`, `--tool-call`); clap refuses any of them with exit 2. There is no `--in`: the answer is recorded in the raiser's own session, or in the newest session continuing it through `--continues ... --supersede`, as an `answered` answer by a person decider with surface `program` and the program's name. Its text is the label, and it carries the option and the meaning the need gives it. An option that comes from the content has no meaning koto knows of, so that answer leaves `meaning` out.

The name takes 1 to 128 bytes of visible text: not all whitespace, and no control, bidirectional, zero-width, line or paragraph separator, or tag character. koto stores the name and prints it beside the person's choice, and never interprets it, uses it as a path or looks anything up by it. It is self-asserted, so read it as a label, not as proof of which program called.

koto checks, in this order, and every refusal writes nothing and exits 2 unless it says otherwise (code `invalid_decision` unless named):

1. **The caller.** A caller koto reads as an agent session is refused before anything else is read: on field `harness` when the call carries a harness session identifier, and on field `anchor` when it runs under an anchor this store holds. The message names neither variable and points the agent at the two routes it does have: a person's answer through `--prompt` or `--typed`, or, as the need's raiser, its own [settle by option](#decisions-answer) citing an accepted basis.
2. **Where the raiser runs**: `session_elsewhere` (exit 2) or `session_place_unread` (exit 3), see [where a person's answer is recorded](#where-a-persons-answer-is-recorded).
3. **The name**, on field `program`.
4. **The person**, on field `by`: `--by` has to be `person:<handle>` with a handle koto accepts.
5. **The need**: a decision id and a raiser this store holds (a malformed raiser name is refused on field `session`, a missing decision with `decision_not_found`), and an `escalate` koto answers that reads in effect (field `id`).
6. **Open, and waiting on that person**: a need that already closed, including one a racing writer closed first, is refused as closed on field `id`; a need waiting on a session or anchor, or passed to another person, is refused on field `by`.
7. **The option**, on field `option`: a label none of the need's options carries byte for byte is refused, and the message names the labels there are. A question with no options in its record is also refused when its content gives none to answer by, and the message says which it was: no content is stored for it on this host, the content can't be read (or isn't a JSON object with a `question` string and an `options` array whose every element has a `label` string), it doesn't match the digest, or it offers no options. A label from the content that is blank or larger than 4 KiB is refused too, and so is a need whose recorded options this koto can't read: it never falls back to the content.

The write takes the need's `typed-question` marker and the holder's lock, checks the need again under them, and writes this host's note of the answer before it publishes it, so an answer without its note never counts. It then rings the raiser's wake, as any answer does, and prints `{"v":1,"session":<holder>,"id":...,"status":"in-effect","question":"<identity>","option":...,"meaning":...,"settled_by":"person-program","reading":"program","program":"<name>","decision":{...}}`, without `meaning` when the option came from the content.

**What the reads say.** A program answer always reads settled-by `person-program`, with reading `program` and the program's name in `program`, whether or not it counts, and never `person`, `verified` or the remote reading. `decisions show`, `decisions list --format v1`, `decisions history`, `decisions raised`, `decisions precedent`, the review an attempt reads in `decisions attempts`, and each answer in the `questions` on `koto next` carry the same three fields. Every answer entry there carries `settled_by`: `person` for a person's prompt or typed answer, `person-program` for an answer through a program, and `session` for a session's answer and for the raiser's own settle. `koto decisions list --decider person` selects by the decider's kind, so it includes `person-program` entries, and `--decider session` doesn't. The fleet read lists an uncounted program answer in an item's `unverified_answers` with `settled_by`, `reading` and `program` in place of an attestation.

**When it counts.** It counts as the person's answer only on the host that recorded it, the one holding its note: there it closes the need, is an accepted basis for the raiser's settle of a need with the same label, keeps its session for `person_answer`, and is listed by `decisions precedent`. Another machine, after a pull or an import, reads it as an uncounted `person-program` entry and the need as open; the note is sealed to this host and no sync carries it. Once a program answer counts, a later prompt or typed answer to that need with options is refused as closed, so a wrong settlement isn't replaced by answering again: have the raiser raise a new need. On a question with no options in its record, a later typed answer is refused the same way, but a later prompt answer replaces the program's, as it replaces any earlier person's answer to such a question. An older koto reads the entry as a person's answer with no prompt, which never counts, and the need as open.

**What it proves, and what it doesn't.** A `person-program` settlement records that a caller without agent signals settled the need for the person. It carries no harness evidence: nothing shows the person saw the need or picked the option, only that a process with neither signal said so. It does not stop an agent that removes the agent signals from its own environment; such an agent passes the check, and its settlement reads as the person's through a program.

The boundary is "a caller that carries neither signal", and that's the residual risk the route accepts. It isn't only an agent hiding something: it includes a harness that sets no session id, a sandbox, container or scrubbed shell that strips it, and an install without koto-skills, where no anchor exists. Any of those callers reaches the program route as a program would. The refusal not naming the variables is a courtesy, not a control.

### decisions readdress

Passes a question up to a new recipient, recording a `readdress` decision with outcome `passed`. The question keeps its identity: its `escalate` is unchanged, and `decisions show` prints it as raised.

```bash
koto decisions readdress <raiser-session> <decision-id> --in <session> [--to <recipient>] [--by session] [decider flags]
```

With no `--to`, the question goes to the live owner of the `--in` session's place on the fleet tree, as a raise with no recipient does (see [routing on the fleet tree](#routing-on-the-fleet-tree)). `--to` is typed like an `escalate`'s recipient: `session:<name>`, `anchor:<name>` or `person:<handle>`. `--in` is the session recording the pass-up, and it has to be the raiser or the session or anchor the question waits on now, or a session that continues one of those through `--continues ... --supersede`; a superseded session is pointed at its successor. The entry's target is the question's identity, and it is written under `ctx/koto/aimed/<raiser's session id>/` in the `--in` session and nowhere else. Prints `{"v":1,"session":...,"id":...,"status":"in-effect","question":"<identity>","addressee":{...},"addressees":[...],"decision":{...}}` and exits 0. From then on `decisions open` shows the new `addressee`, `--person` follows it, and the raiser's `koto next` is unchanged: a pass-up reports nothing until an answer comes. A pass-up to a session or anchor rings the new addressee's wake file after the entry is written, as an escalation does (see [Leg wakes and request watch](#leg-wakes-and-request-watch)); the previous addressee and a person are not rung. Like an answer, it is an edge between its holder and the raiser (see [session hierarchy](#session-hierarchy)), and while the current addressee rests on it, `koto session cleanup` of its holder needs `--force`.

**Where a question may go.** When an anchor holds the `--in` session (or it is one), a named session or anchor is judged on the fleet tree instead: any session or anchor of the same tree is taken, and the entry records `route: "tree"` in its subject beside `dispatcher`, so a later read applies it whatever `dispatcher` says. Otherwise `--to` names a person, or the `--in` session's dispatcher, as `session:<name>` or `anchor:<name>`, as `koto session origin` reports it (for a successor with no dispatcher of its own, the dispatcher of the session it continues). A session with no dispatcher passes a question only to a person. The entry records the dispatcher's name in its subject as `dispatcher`, and the rule is judged from that recorded name, so changing the recorder's links later moves no question. A stored pass-up that breaks the rule, or one the history leaves out, lists with `counted` false and isn't in `addressees`.

Refusals exit 2 and write nothing: `decision_not_found` when the raiser holds no such decision; `invalid_decision` with field `id` when it isn't an `escalate`, its recipient is untyped, it doesn't read `in-effect` or it is already closed; with field `to` when `--to` has no type prefix, a bad name or handle, names the current addressee, names a session or anchor for a need raised with `--need-file` (a typed need waits on a person, the one who settles it by option), or names a session or anchor that isn't the recorder's dispatcher (the message names the one it would accept, or says there is none); with field `in` when `--in` is neither the raiser nor the current addressee, nor a successor of either; and with field `by` for `--by person:<handle>`. `decisions record --kind readdress` is refused, and `decisions reverse` aimed at a pass-up is refused with `reverses_readdress`. Under the cloud backend a pass-up, like a raise, is refused with `pointer_owed` while the recording session's children pointer is owed and the bucket answers (see [session anchor](#session-anchor)); any other koto command writes the pointer, and the pass-up can then be run again. A pass-up is refused on the tree the way a raise is: `recipient_outside_tree`, `recipient_unknown` and `no_live_owner` on field `to` (see below).

### Routing on the fleet tree

An `escalate` may leave out `--subject recipient=...`, and `decisions readdress` may leave out `--to`. koto then routes the question to the live owner of the recording session's place:

- The place is the anchor holding the session (an anchor is its own place). A session no anchor holds keeps its `dispatched-by` link.
- The owner is the place's dispatcher, as its dispatcher record names it (`koto session origin`). A dispatcher that ended, an anchor closed or a workflow cancelled, hands over to a live session continuing it, or one continuing a workflow it held (found through its `continued-by` back-references in the bucket, each confirmed by the successor's own `continues` relation), and a successor workflow to the anchor holding it. With none, the route climbs to the next dispatcher up.
- The question is stored as `session:<owner>`, and `decisions show` prints that recipient.

When nothing live is left above, the command exits 2 with code `no_live_owner`, `climbed` listing every ended session it passed, and writes nothing; name a recipient instead, such as `person:owner`.

A named session or anchor recipient, when an anchor holds the recording session, must be in the same tree: its dispatcher chain and the recorder's have to reach the same root. One outside the tree exits 2 with `recipient_outside_tree`; a name that resolves to no session or anchor here or in the bucket exits 2 with `recipient_unknown`. A `person:` recipient is taken whatever the tree, and the [limit of twenty](#the-limit-of-twenty) still applies to it. Every refusal names `field` (`subject.recipient` for a raise, `to` for a pass-up) and `recipient`, and writes nothing. A read the routing needs that fails exits 3 with `routing_unreadable`.

Routing reads only the sessions it names: the recorder's chain up to the root, the named recipient's chain, and each ended dispatcher's successors. It reads this host's store first and the bucket for a session on another machine, using the dispatcher record in the fetched state file.

Under the cloud backend, `koto session anchor close` also publishes the close beside the anchor, `<prefix>/<anchor>/ctx/koto/closed` (`{"v":1,"anchor_session_id","machine","at"}`), create-only, since the close session itself stays on the closing host. That marker is how another machine learns the anchor ended. A failed write warns on stderr; running the close again writes it.

### Needs and labels

An `escalate` may carry two optional subject fields beside `question`, `text`, `recipient` and `packet`:

- `--subject need=<decision|credential|reserved-step>` says what the raiser needs. Any other value exits 2 on `subject.need`. A question with no `need` reads `decision` in the open reads. Its raiser can't settle a `credential` or `reserved-step` need.
- `--subject label=<text>`, at most 128 bytes (a longer one exits 2 on `subject.label`), names the topic a settle compares: a question waiting on a person settles only from that person's answer to a question with the same label. [decisions precedent](#decisions-precedent) is the one read that selects by label. Every answer recorded to a labelled question, whatever its outcome, carries the question's `label` in its own subject; koto copies it from the stored question, and no flag sets it. A settle citing an answer whose question is gone from the store, because its raiser was removed, compares that copy. An answer recorded before koto copied labels has none, so once its raiser is removed it matches no `--label` and can't be a settle's basis.

### The limit of twenty

No write adds a twenty-first open need waiting on a person to a session's run, whatever the need's kind (`ask`, `action`, `check` or `review`): the session, the sessions it continues and the sessions that continue it through `--continues ... --supersede`. While twenty questions raised in that run are open and wait on a person, whatever the handles, an `escalate` with a `person:` recipient exits 2 on `subject.recipient`, and `decisions readdress` of one of those sessions' questions to a person exits 2 on `to`, whoever records it; both say "open needs", name the limit of twenty and write nothing. A question that already waits on a person can still pass to another person, and an `escalate` or pass-up to a session or anchor is never refused by the limit. The count follows who each question waits on now: one passed from a person to a session doesn't count, and a closed or reversed question doesn't. On one host the count and the write are serialized per run, by a lock under the koto root, so commands run at once can't pass twenty; a command waits at most three seconds for the lock, then exits 2 naming it and writes nothing. An addressee refused at the limit is told the raiser's session and what it can do: answer the question, pass it to its dispatcher if it has one, or leave it waiting until the raiser's run closes one. The count reads this host's store, so commands on two hosts aren't serialized; and since a read never refuses, questions can reopen past twenty without a write, as when settles resting on one person's answer stop counting because that person answers the earlier question again.

### Asking a person

A question that reaches a person has to show the person it was worked on first and give them what they need to answer. `decisions record --kind escalate` with a `person:` recipient and `decisions readdress --to person:<handle>` check two things before they write anything, and each refusal exits 2 and writes nothing.

**A tied attempt** (code `attempt_required`, field `basis`). The raise's `--basis` names an attempt: a `judgment` with `--subject result=undecided` (see [decisions attempts](#decisions-attempts)), recorded in the raiser's own run (the raiser, the sessions it continues and those that continue it), at or before the raise, and not reversed. On a pass-up the readdressing session cites its own attempt, one tied to the question: the attempt's own `--basis` names the question, or, when the readdressing session raised it, the raise cited the attempt. Another session's attempt, a decided one, a reversed one and one recorded after the raise don't count.

**A shaped ask** (code `ask_incomplete`, the field naming the part). `context`, `problem` and `question` are each a non-empty single paragraph, with no blank line, and there are at least two options, each with a non-empty `reason`; the first option is the one the raiser recommends. A refusal names the part: `context`, `problem`, `question`, `options`, or `options[<i>].reason`.

- A typed need carries the parts in its need file (`--need-file`): `context` and `problem` beside `need_kind` and `options`, and a `reason` on each option beside `label`, `meaning` and an optional `description`. The question is the escalate's `question` subject. koto writes all of them into the packet it builds, so `decisions content read` shows the person the context, the problem, the question and each option with its reason, in the order given.

  ```json
  {"need_kind": "ask", "context": "The cache sits in front of the build store.", "problem": "Two stores fit and neither is clearly better.",
   "options": [{"label": "sqlite", "meaning": "confirmed", "reason": "One file, no server."},
               {"label": "postgres", "meaning": "declined", "reason": "Already run for the API."}]}
  ```

- An ask raised without a need file carries `--subject packet=sha256:<hex>` (with none, the raise is refused on `subject.packet`), and its parts are read from that content: `{"context", "problem", "question", "options": [{"label", "reason"}]}`. Content that keeps the bare question in `ask` and the three paragraphs joined in `question`, as shirabe stores it, is read from `ask`. The raise comes first and the content after it, so [decisions content write](#decisions-content) checks the shape and stores nothing when a part is missing; a pass-up to a person checks content already stored, and leaves content stored later to that write.

**Who needs which.** A raise or pass-up to a `session:` or `anchor:` recipient needs neither. An ask, check or review need, and an untyped escalate with no `need` subject or `need=decision`, needs both. An `action` need, and an untyped escalate whose `need` is `credential` or `reserved-step`, needs the shape but no attempt.

### decisions precedent

Lists the answers a person gave that are in effect in a chain, so a session about to raise or pass up a question can see whether that person already settled the topic.

```bash
koto decisions precedent --person <handle> --chain <session-or-anchor> [--label <text>]
```

```json
{"v":1,"person":"owner","chain":"worker","label":"cache","answers":[{"identity":"58eabc99-.../000000000001","label":"cache","session":"director","id":"000000000002","text":"SQLite","time":"2026-11-26T14:40:02.118Z","decider":{"kind":"person","handle":{"source":"handed","value":"owner"}},"reading":"verified","cited":false,"below":false}]}
```

The chain is every session and anchor in this host's store connected to `--chain` through the links [decisions open](#decisions-open) `--at` follows, up or down, together with the sessions each of them continues through `--continues ... --supersede` and the sessions that continue them: the raiser's siblings, the coordinators above it, their predecessors and their successors all share one chain, and a successor with no dispatcher of its own shares its predecessor's chain in both directions. An answer is in the chain when the session it was recorded in is, or when its question's raiser is still in the store and is.

An answer is listed only when it is the entry in effect on its question, has outcome `answered`, was given by `person:<handle>`, and reads `verified` on this host. A session's answer, a settle, a withdrawal, an answer to a reversed question, an answer that another answer has replaced, and a person's answer that reads as a remote session's (after a pull or an import) are never listed. Every answer listed for a label is one a settle of a question with that label, waiting on that person, accepts as its `--basis`.

A person's answer to a question that already has a verified person answer in effect names that answer in its own `basis`; koto adds it, so the answer takes one `--basis` fewer than the limit of 64. An answer is replaced when a later `answered` person answer to the same question that reads `verified` here names it in its `basis`, whichever handle gave the later one; the later answer is then its own handle's precedent, and a question waiting on the first handle can't settle on it. A session's answer, or a person's answer that reads as a remote session's, replaces nothing even when it names the answer.

Once the raiser is removed the question goes with it, and what the rest of the store holds decides. Replacement is decided the same way as while the raiser was there. A reversal of the question recorded in another session still withdraws its answer, but a reversal recorded in the raiser went with the raiser. An answer that replaced another stays readable while the session it was recorded in is, and koto keeps a session holding a person's answer that reads `verified` here: `koto session cleanup` refuses to remove it without `--force`. Once that session has been forced out as well as the raiser removed, nothing left says the first answer was replaced, and it is listed again.

`--label` compares bytes: no case folding, trimming or Unicode normalization. Without it every answer of the person in the chain is listed, each with its question's `label` or `null`. The label comes from the question while the store holds it, and from the copy on the answer once it doesn't, so an answer outlives the session that asked.

`cited` is true when a decision in the `--chain` session's run (it and the sessions it continues) names the answer in its `basis`; `below` is true when the answer was recorded in that run or below it. Answers come in order of time, then session name, then id.

Refusals exit 2 and write nothing: a `--chain` naming no session or anchor in the store, a `--person` handle koto doesn't accept, and a `--label` that is empty or over 128 bytes. `--person` and `--chain` are both required.

### decisions history

Prints one question by its identity: as raised, where it stands now, and every entry koto finds about it: in this host's store and, under the cloud backend, the records aimed at it in the bucket.

```bash
koto decisions history <session id>/<decision-id>
```

The identity is the raiser's session id and the question's decision id, as `identity` in [decisions open](#decisions-open) gives it; a session's name in place of its id names no question. The command reads every session in the store, so it works from any directory.

The output carries `question` (its id, `question`, `text`, `label`, `need`, `state`, `packet`, `content_stored`, the `recipient` it was raised with, `need_kind`, `ask` for a question raised without a typed need, and `options` when the need offers them), `raiser` (name and id), `run_mode`, `successor` (the session the raiser's supersede marker names, while that hop is confirmed, or `null`), `status`, `open`, `addressee`, `addressees` and `answer`, the entry in effect with its session, id, outcome, text, decider, run mode, time, the `option` and `meaning` an answer by option recorded and, for a person's answer, `reading`, or `null` while the question is open.

`entries` lists, each tagged by `entry`:

- `attempt`, every attempt tied to the question the way [decisions attempts](#decisions-attempts) ties them (its escalate names an attempt in the raiser's own run, or the attempt names the escalate), with its session, `what`, `state`, `result`, decider and `status`;
- `raise`, with the need's `need_kind` and any `options`;
- `pass-up`, every `readdress` aimed at the question, with the recording session, `recipient`, and `attempts`, the session and id of each tied attempt recorded no later than it;
- `answer`, every `answer` entry, whatever its outcome, with its session, decider, text, its `option` and `meaning` when it answered by option and, for a person's answer, `reading`;
- `citing`, every decision that names one of those answers in its `basis`, with its kind, outcome, decider and `cites`;
- `unreadable`, every file that doesn't read and is named as a decision id in the aimed area, of any session, for the raiser's session id, with the session it sits in and the failed check in `detail`; a file named otherwise isn't listed. That area is kept per raiser, not per question, so such a file is listed in the history of every question that raiser asked.

Pass-ups and answers carry `counted`, a `reason` when it is false, and, on answers, `governs`, with the values `decisions show` gives the same entry. An entry that doesn't count is listed and marked; an unreadable one never counts and never closes the question.

An attempt the question's escalate names was made before the question and lists ahead of the raise. After the raise, entries come by time, then session name, then id, except that a pass-up never lists before the pass-up it followed or an attempt it names, and a citing decision never lists before the answer it cites, whatever their stored times. A citing decision that is also a tied attempt is listed once, as an attempt. Unreadable entries have no time and come last.

Refusals exit 2 and write nothing: `invalid_decision` on `identity` when the argument isn't `<session id>/<decision-id>`, `decision_not_found` naming the identity when no session holds it, and `invalid_decision` when the decision isn't an `escalate` or its recipient is untyped.

`unread` is always there, and is `[]` when there is nothing to name. `unread` names what koto tried to read and couldn't, an index of aimed records that isn't marked complete and, under the local backend, a bucket it didn't ask. An empty list doesn't prove that no other record exists, and it says nothing about a record koto read but couldn't accept. Each element is `{"machine", "part", "reason"}`, in the form [decisions open](#decisions-open) uses, and none quotes what a record holds. The exit code stays 0. koto names:

- the bucket's index of aimed records or its completion mark, when it can't be read or time runs out;
- an index that isn't marked complete, always with the `part` `completion mark of the index of aimed records`, which no other entry has. This isn't a failed read: koto read what the index names, but an older record may exist that the index doesn't name (see `koto decisions backfill-aimed-index`). A history has it once at most;
- a session the index names that can't be read;
- a name in the index that koto can't read, without printing the name;
- a session in the bucket that is another one of the same name, or a record whose session's id can't be told;
- a directory on this machine that holds records aimed at this raiser and no session log koto can read;
- a record aimed at one of this raiser's questions that is damaged, over the size limit or of a kind this koto doesn't know. One in a session on this machine keeps its `unreadable` entry in `entries` and is in `unread` too, and so is one here whose id sits in another area of the same session; one in the bucket, or aimed at the original of an inherited question, is in `unread` only;
- a damaged copy of an answer that this machine holds;
- for an inherited question, a signed answer to the original, when the original isn't held on this machine;
- a session on this machine whose records aimed at this raiser can't be listed. A listing on this machine that breaks off partway isn't always named;
- a record that differs between this machine and the bucket;
- under the local backend, the bucket itself, which isn't asked, when the raiser's session was synced with one or this machine holds only a copy of the question. For an inherited question, koto doesn't name it just because the original isn't held here.

Records are kept per raiser, not per question, so a damaged one can be named for every question of that raiser. Sessions are told apart by their id. A record the index names and the bucket doesn't hold isn't named: koto can't tell one that was removed from one that was never finished.

`unread` covers the records aimed at the question only; for an inherited question, the original's records are read too. Attempts and citing decisions come from this machine's store alone, and nothing says when one is missing. A question this machine holds no copy of is refused as `decision_not_found`, which means it isn't held here, not that it was never answered.

`koto decisions inherit` stores the same history with the item it raises, `unread` included. For a child held here only as a copy, it stores that copy's records instead, with no `unread`. When naming every part would take that copy past its 64 KiB cap, one entry says how many there were. An index that isn't marked complete keeps its own entry beside it, unless that doesn't fit either; then it's counted with the rest.

Neither read takes a lock, pulls or writes anything, and `--workspace` is refused on both. `decisions precedent` sends no request to a bucket. `decisions history` sends none under the local backend, and asks under the cloud backend when the raiser isn't held here. For a raiser held here, koto asks the bucket when the copy here holds a sync stamp or a version record. Without either it doesn't ask, and `unread` doesn't mention it. A session that took over another's id always asks the bucket. When it asks, it lists the index's completion mark and the raiser's pointers in the index. For a session held here it then reads each record the index names, and the session whole only when one is missing here or differs. For any other session it reads the log's header and the records. Each request waits 3 s at most and the whole read 20 s, and what doesn't fit is named in `unread`.

### decisions raised

Lists every need a session's run raised and what became of it, so a session with no workflow, or one that doesn't want to tick, reads its own needs without `koto next`.

```bash
koto decisions raised <session> [--format v1]
```

The run is the session and the sessions it continues through a confirmed supersede, the same walk the `questions` report on `koto next` makes, so a successor lists its predecessors' needs and a predecessor lists only its own. Prints `{v, session, needs}`; each element of `needs` carries:

| Field | Meaning |
|-------|---------|
| `identity`, `session`, `id` | The need's identity, the session that raised it and its decision id |
| `question` | The `question` subject the need was raised with |
| `need_kind` | `ask`, `action`, `check` or `review`; `ask` for a question raised without a typed need |
| `options` | The need's options with their meanings, only when it offers them |
| `state` | `open`, `settled`, `withdrawn`, `moot` or `settled-on-intent` |
| `closed_at` | The time of the closing entry, on a closed need |
| `decider` | The answer's decider, on a need an answer settled |
| `settled_by` | Who settled it: `person`, `person-program` or `session`, on a need an answer settled and on the raiser's own settle by option |
| `reading` | For a person's answer, the same reading the `koto next` report gives: `verified` on this host, or `a remote session's answer`; `program` for an answer through a program |
| `program` | The program's name, for an answer through a program |
| `option`, `meaning` | The option the answer or the raiser's settle chose and the meaning the need gives it, only for one by option |

`state` comes from the closing entry koto's one resolution puts in effect: `settled` for an `answered` entry (a person's, or the addressee session's) and for the raiser's own `settled` close, `withdrawn` for the raiser's withdrawal, and `moot` or `settled-on-intent` for a lifecycle entry. The raiser's own settle by option carries `settled_by` (`session`), `option` and `meaning`. A free-text settle, a withdrawal and a free-text answer (including one an older koto accepted on a need with options) carry no `option` or `meaning`. Neither does a program's answer by an option that is only in the question's content: `raised` doesn't name the label, the `koto next` report has it as the answer's `text`, and `decisions show`, `list` and `history` print it as `option`. The read takes the option and meaning from the same place the `koto next` report does, so the two never disagree about one answer. Unlike that report, it has no citation filter: an answer the run already cited still lists. A need no longer in effect, because it was reversed, isn't listed.

The read uses the local store only. It takes no lock, pulls nothing, sends no request to a bucket and writes nothing, and it takes no `--deadline-secs`; `--workspace` is refused. Under the cloud backend, a need answered on another machine reads `open` here until that answer reaches this host's copy.

A session that raised nothing prints `{"v":1,"session":"<session>","needs":[]}` and exits 0. Refusals exit 2 and write nothing: `invalid_decision` on `name` for a session or anchor the local store doesn't hold, and on `format` for any `--format` other than `v1`, as `decisions open` refuses it.

### decisions content

Stores and reads the content of a question raised to a person: the question text and option labels the prompt shows.

```bash
koto decisions content write <session> <decision-id> --file <path>
koto decisions content read <session id>/<decision-id>
```

Raise the question first with its content's hash in the subject, `--subject packet=sha256:<hex>` (for example from `sha256sum`). The content is JSON, `{"question": "...", "options": [{"label": "..."}]}`, at most 16 KiB. `write` stores it once under `ctx/koto/packets/<decision-id>` in the raiser's session and prints `{"v":1,"session":...,"id":...,"question":"<identity>","packet":...,"bytes":...,"prompt_header":"#..."}`; it refuses content over the cap, content that doesn't hash to the `packet`, a question without one, and a second write. Content for a question that waits on, or has waited on, a person is refused with `ask_incomplete` when a part is missing (see [asking a person](#asking-a-person)). `read` takes the question's identity and prints the stored bytes unchanged, from any session or directory. `decisions show` and `list --format v1` return `prompt_header` beside every `escalate` that carries a `packet`. No `context` command writes or removes a key under `koto/packets/`.

### decisions attempts

Lists attempts: judgments a session recorded when it tried to decide something itself, with what it concluded. It also lists the provisional decisions an unattended run made on its own that are still waiting for a person to look at them.

An attempt is a `judgment` recorded with `result`:

```bash
koto decisions record worker --kind judgment --outcome settled --subject what="Postgres or SQLite for the cache" --subject state=implement:1 --subject result=undecided --by session
```

- `result` -- `decided`, `undecided` or `provisional`. Any other value exits 2 naming `subject.result`. Only `judgment` takes it.
- `state` -- `<state name>:<visit>`, the workflow state and visit the caller says it decided in. The name takes a session name's shape; the visit is a whole number of 1 or more with no sign and no leading zero. Anything else exits 2 naming `subject.state`. `judgment` and `escalate` take it. koto stores it as given and doesn't compare it with the session's workflow state, which the decision's own `state` still records.

Either field on another kind exits 2, and a refusal writes nothing. `decisions show` and `list --format v1` return both in the subject, and `list --subject result=provisional` or `--subject state=implement:1` selects on them. A judgment with neither field isn't an attempt and prints as it always has. Neither field changes `koto next`, an exit code or what the open reads return.

```bash
koto decisions attempts --in <session> [--result <result>] [--state <state:visit>] [--question <identity>] [--awaiting-review]
koto decisions attempts --at <session-or-anchor> [same filters]
```

```json
{"v":1,"in":"worker","attempts":[{"identity":"20b56d45-.../000000000001","session":"worker","id":"000000000001","what":"Postgres or SQLite for the cache","state":"implement:1","result":"undecided","decider":{...},"run_mode":{"source":"observed","value":"unknown"},"time":"2026-11-26T20:27:18.291Z","status":"in-effect","question":null,"questions":[]}],"unreadable":[]}
```

It takes exactly one of `--in` and `--at`; both or neither is a usage error (exit 2). `--in` lists the attempts recorded in the session and in the sessions it continues through `--continues ... --supersede`. `--at` lists, once each, those recorded at the position, in the sessions it continues and in every session below it, with "below" meaning what it means for [decisions open](#decisions-open); each element adds `relation`, `at` or `below`, and the response names the position as `"at"` in place of `"in"`. A position naming no session or anchor exits 2 with field `in` or `at`.

`questions` lists the identities of every question the attempt is tied to, ordered by time, session name and id, and `question` is the first of them (or null), or with `--question` the one asked for. An attempt is tied to a question through `basis`, either way round: the attempt was recorded with `--basis <raiser>:<question id>`, or the question's `escalate` was recorded with `--basis <session>:<attempt id>` naming an attempt in the raiser's own run (the raiser, the sessions it continues and those that continue it). An `escalate` naming another session's attempt doesn't tie it, so a raiser can't make another session appear to have tried its question. A cited name a later session reused doesn't count. So `--in manager --question <identity>` answers whether `manager` tried the question itself, and `--in worker --result undecided` shows each undecided attempt with the question it raised, or null when it raised none. koto never refuses an `escalate` or a `readdress` for lack of an attempt; checking for one before a pass-up is up to the caller.

`--result`, `--state` and `--question` keep exact matches and combine; a `--result` outside the three or a `--question` that isn't `<session id>/<decision id>` exits 2 naming the field. Attempts are ordered by time, then session name, then id.

A provisional judgment's element adds `review`, and `decisions show` prints the same `review` beside it:

- `{"state":"awaiting","question":<identity or null>}` -- no person has reviewed it. `question` names the earliest open question whose `escalate` cites it in `--basis` and is in effect, raised in any session, or the earliest such question when none is open.
- `{"state":"reviewed","question":"<identity>","answer":{"session":...,"id":...,"text":...,"decider":{...},"reading":"verified","run_mode":{...},"time":...}}` -- such a question's answer in effect (the one listed with `governs` true) is a person's answer that reads `verified` on this host.
- `{"state":"reversed","reversed_by":{...}}` -- a reversal aimed at it is in effect; `reversed_by` is the winning reversal as `decisions show` reports it.

A session's answer, a raiser's settle or withdrawal, an entry that doesn't count, a verified answer that another outranks, a withdrawn (reversed) question, a person's answer that doesn't read `verified` on this host, or a decision citing the judgment doesn't end the wait. `--awaiting-review` keeps only provisional judgments whose review is `awaiting`.

`unreadable` lists every entry at the position the read couldn't use, each as `{"session","id","status":"unreadable","reason"}`: an entry no decision read can parse, and a `judgment` or `escalate` whose stored `state` or `result` the write would have refused (a body edited by hand), which isn't treated as an attempt, ties to no question or attempt and ends no wait. A non-empty `unreadable` means the listing may be incomplete.

The read uses only this host's store: it takes no lock, pulls nothing, makes no bucket request under the cloud backend and writes nothing. `decisions show` takes a provisional judgment's `review` from the same local reading, so the two agree under the cloud backend. The one exception is a reversal: `show` prints the `status` it reads with the bucket, and its `review` reads `reversed` whenever that `status` does, even when the reversal is only in the bucket and the attempts read still shows `awaiting`. It is refused under `--workspace`.

### decider answer

Records your answer to a decider-check criterion the decider couldn't grade. When a decider check gets no verdict for a criterion (its slice was over budget, the extraction failed, the provider errored or answered something unreadable, the per-call cap was spent, or another `koto next` held the lock), `koto next` stops the state with the check `pending` and a warning finding that names the criterion, its question, what pass, fail and `unclear` mean, and this command. See [decider-authoring.md](decider-authoring.md) for how the fallback works.

```bash
koto decider answer <name> --gate <check> --criterion <criterion id> --answer <pass|fail|unclear>
```

**Required flags:**
- `--gate <check>` -- The decider check (gate) the finding names.
- `--criterion <criterion id>` -- The criterion's id.
- `--answer <pass|fail|unclear>` -- Your judgment of your own work. `unclear` is the criterion's escape.

The answer binds to the slice the check was judging when the criterion fell back, and decides that criterion on the next `koto next` of the same slice in the same visit: `pass` and `unclear` let it through, `fail` blocks until the work changes or you answer again. If you change the work instead, the next `koto next` asks the decider about the new slice. The latest answer for a slice wins. The command never consults the decider and doesn't wait for the decider lock.

Prints `{"status":"recorded","gate":...,"criterion":...,"answer":...}` and exits 0. Refusals (`invalid_answer`, `unknown_criterion`, `no_fallback`) exit 2 with a typed code; see [error-codes.md](../reference/error-codes.md#decider-answer).

### disputes record

Records that a rule's finding at a gate is wrong. A dispute is recorded, not obeyed: it changes no gate outcome, no route and no state, and the next `koto next` responds exactly as it would have without it. A failing check still blocks; to move past one, fix the work or use `koto overrides record`. Disputes are for the record: a reader of the session's log or of the [run journal](../reference/run-journal.md#check_disputed) can see which rules agents and people disagree with.

```bash
koto disputes record <name> --gate <gate> --rule <rule-id> --reason <text> [--state <state>] [--by agent|person]
```

**Required flags:**
- `--gate <gate>` -- The gate whose finding is wrong, or `__action__` for a state's default action. The session's log must hold a settled evaluation of it in the state, one with an outcome: a polling gate that has only answered pending can't be disputed yet. The dispute is about the most recent one.
- `--rule <rule-id>` -- The finding's `rule_id`, 1 to 128 bytes. koto doesn't require a logged finding for it, since a check's logged findings may have been cut at their cap.
- `--reason <text>` -- Why the finding is wrong, 1 to 1,000 bytes. It goes through koto's known-credential redaction before it's stored, the same pass a check's output gets, and stays in the session's log; the run journal never copies it.

**Optional flags:**
- `--state <state>` -- The state the gate was evaluated in. Defaults to the current state; name an earlier state to dispute a check the session has moved past.
- `--by agent|person` -- Who disputes the finding. Defaults to `agent`.

Appends one `finding_disputed` event, prints `{"status":"recorded"}` and exits 0. A missing session exits 1. Refusals (`gate_not_evaluated`, `invalid_rule`, `invalid_reason`) exit 2 with a typed code and append nothing, as does a `--by` other than `agent` or `person`; see [error-codes.md](../reference/error-codes.md#disputes-record).

A passing check's `warning` findings reach the agent on the `koto next` response that evaluated it, under a top-level `advisories` list (see the koto-user skill's response reference). They are the findings this command is most often for: a warning doesn't block, so the dispute is how an agent says it disagrees.

### review record

Records what happened in a document review (a round of reviewer seats over a brief, PRD, design or plan) as telemetry. Each call appends typed session events, and the [run journal](../reference/run-journal.md#review-records) relays each event as one record. Like a dispute, the events are recorded, not obeyed: they change no gate outcome, no route and no state, and the next `koto next` responds exactly as it would have without them. The session must be in a non-terminal state.

```bash
koto review record <name> round-started --doc-type <type> [--schema <schema>] --round <n> --seat-count <n> [--fallback]
koto review record <name> verdicts --file <json>
koto review record <name> decision --doc-type <type> [--schema <schema>] --round <n> --decision <decision>
koto review record <name> doc-checks --file <json>
koto review record <name> code-round --round <n> --head <head> --file <json>
```

**Values.** koto checks every value before it appends anything and stores only its own word for it, so nothing a caller wrote reaches telemetry unchecked:

- `--doc-type` / `doc_type` -- `brief`, `prd`, `design` or `plan`.
- `--schema` / `schema` -- the document's schema value, bucketed: `brief/v1`, `prd/v1`, `design/v1`, `plan/v1` or `plan/v2` are kept (surrounding whitespace ignored), a missing, null or empty value is `absent`, and anything else is `other`. Optional.
- `--round` / `round`, `--seat-count` -- positive integers (a JSON integer in a file entry).
- `--fallback` -- the round is a fallback round. Defaults to false.
- `--decision` -- what follows the round: `rerun` (another round follows), `fix_and_proceed` (the document is edited and the run continues with no further round), `loop_back` (the run returns to drafting and a later round follows), `proceed` (every seat passed) or `stop` (the draft is rejected or the run abandoned).
- `seat`, `section` -- kept as given when the session's template declares them under `review_vocabulary` (see the koto-author skill's template format reference), and stored as `other` otherwise. A template that declares no vocabulary gets `other` for every seat and section.
- `rule_id` -- 1 to 128 characters from `A-Z a-z 0-9 . _ : / @ -`, not starting with `/` or `~`.
- `verdict` -- `PASS` or `FAIL` (lower case is accepted too), stored as `pass` or `fail`.
- `outcome` -- a document check's result: `passed`, `failed` or `error`.

**The `--file` entry shape.** `verdicts` and `doc-checks` read a JSON array of at most 200 objects, and append one event per entry, in order, so each telemetry record has its own sequence number. A `verdicts` entry has exactly the keys `rule_id`, `section`, `verdict`, `seat`, `round`, `doc_type` and, optionally, `schema`; a `doc-checks` entry has exactly `rule_id`, `outcome`, `doc_type` and, optionally, `schema`. Any other key refuses the entry. A three-seat round with a dozen rubric items is one `verdicts` call:

```json
[
  {"rule_id": "rs-012", "section": "goals", "verdict": "FAIL", "seat": "clarity", "round": 1, "doc_type": "prd", "schema": "prd/v1"},
  {"rule_id": "rs-013", "section": "document", "verdict": "PASS", "seat": "scope", "round": 1, "doc_type": "prd", "schema": "prd/v1"}
]
```

```json
[
  {"rule_id": "fm-schema", "outcome": "passed", "doc_type": "plan", "schema": "plan/v2"},
  {"rule_id": "ac-binary", "outcome": "error", "doc_type": "plan", "schema": "plan/v2"}
]
```

**Result and exit codes.** On success the command prints `{"status":"recorded","event":"<subcommand>","count":<events appended>}` and exits 0. A missing session, or an append that fails, exits 1. A session log that can't be read exits with the code its read error carries, and one whose state or template can't be read exits 3. Every caller problem exits 2 with a typed `code` and appends nothing: one invalid entry refuses the whole batch. An empty array is valid and records nothing (`count` 0). Entries are appended one event at a time after the whole batch has been checked, so only a failing append (exit 1: a full disk, say) can leave part of a batch recorded; a caller that retries after exit 1 may record some entries twice. Errors name the entry (its 0-based index in the array) and the field, and never repeat a value the caller gave. A session holds at most 2,000 review events; a call that would pass that cap is refused. See [error-codes.md](../reference/error-codes.md#review-record).

**Code review rounds.** `code-round` records a pull request review panel, not a document review, and the run journal keeps it apart: its records are `code_review_round` and `code_review_verdict` (see [Code review records](../reference/run-journal.md#code-review-records)), never `review_round` or `review_verdict`. `--round` is a positive integer. `--head` names the reviewed head (a commit id, say) in 1 to 256 bytes; koto stores only its digest, so the commit id never reaches the session log or the journal, and the same head gives the same digest every time. The `--file` array holds one object per seat, at most 200, each with exactly `seat`, `model` and `verdict`: `seat` is kept when the session's template declares it under `review_vocabulary.seats` and stored as `other` otherwise, `model` is the model the seat ran on, kept when it has the `rule_id` shape and stored as `other` otherwise (an id with a `[1m]` suffix, say), so an odd model id doesn't lose the round, though a missing or empty one is refused, and `verdict` is `pass` or `fail` (`PASS` and `FAIL` are taken too). The call appends one event holding the round and every seat; the success body's `count` is the round plus its seats, which is what it counts against the session's 2,000. Refusals and exit codes are the ones above, and an empty array records nothing.

```json
[
  {"seat": "correctness", "model": "claude-opus-4-5", "verdict": "pass"},
  {"seat": "security", "model": "claude-opus-4-5", "verdict": "fail"},
  {"seat": "maintainability", "model": "gpt-5.1", "verdict": "pass"}
]
```

### decider report

Reads the decider ledger and reports, per question and per value, how often the decider agreed with agents. With `--fixtures` it also runs a golden fixture set against the configured decider and marks each value promotion-eligible or not. The command only reads: it never changes a mode, never writes the ledger or a session log, and compiles the template in memory without touching the compile cache. The promotion workflow it supports is described in [decider-authoring.md](decider-authoring.md#promoting-a-value-to-auto).

```bash
koto decider report [--ledger <path>] [--state <state>] [--json] [--include-custom-endpoints]
koto decider report --fixtures <path> --template <path> --state <state> [--field <field>] [--json] [--include-custom-endpoints]
```

**Optional flags:**
- `--ledger <path>` -- Ledger to read. Defaults to `_decider_ledger.jsonl` in the koto root (`~/.koto/_decider_ledger.jsonl`, or under `KOTO_HOME` when it's set). A missing ledger is an empty report, not an error.
- `--state <state>` -- Report only questions on this state, in the table and in JSON. With `--fixtures`, it's also the state whose declaration the fixtures exercise.
- `--json` -- Print the report as JSON instead of a table.
- `--include-custom-endpoints` -- Count consultations and fixture runs sent to a user-config or `KOTO_DECIDER_ENDPOINT` endpoint toward promotion eligibility. Without it, only the default endpoint counts, so stub and redirected runs can't reach the bar. Metrics include custom-endpoint consultations either way.
- `--fixtures <path>` -- Run this JSON Lines fixture set and judge promotion eligibility. Needs `--template` and `--state`.
- `--template <path>` -- Template source whose declaration the fixtures exercise. Only valid with `--fixtures`.
- `--field <field>` -- The declared field to exercise when the state declares more than one. Only valid with `--fixtures`.

**What the ledger report shows.** A question is one state, field, and declaration hash; changing a declaration's question, values, descriptions, or inputs starts a new question, while changing a mode or threshold doesn't. For each question the report shows consultations by outcome, paired observations (a consultation and the agent's later answer for the same visit), and per value: paired count, recall, coverage, and disagreements where the decider picked that value at or above threshold and the agent chose another. It also shows directed exits: visits the agent left with `koto next --to` instead of answering, counted per question and, per value, where the decider chose that value at or above threshold. They aren't paired observations, since the agent gave no answer, so they stay out of the paired counts, recall, and the confusion matrix. The report also shows a confusion matrix (rows are the agent's values; columns are the decider's confident value, `below_threshold`, `escape`, and `no_answer`), the disagreeing visits (directed exits included, each with the state it went to, though the per-value disagreement counts cover answers only), fallback and error rates (errors broken down by `error_class`), latency p50 and p95 (nearest rank, leaving out `input_unavailable` consultations), agent stops removed, and directive bytes not delivered. Coverage uses well-formed answers (`applied` and `not_applied`) as its denominator, and the table prints the share over all consultations beside it. A question with at least 30 consultations that had a value in `auto`, whose coverage over those is below 30%, carries a `low_coverage` flag.

The header counts ledger lines, skipped malformed lines, lines of an unknown kind, duplicate consultations, orphaned answers, directed exits and orphaned ones, consultations with no session id (counted but never paired), and consultations from a custom endpoint along with how many of those are excluded from eligibility.

**Fixture file.** One JSON object per line with `inputs` (each declared input label mapped to its text), `expected` (a declared value, the escape, or a JSON `true`/`false` for a boolean field), and an optional `id`. Every line is checked before anything is sent: an unknown key, an undeclared `expected`, a missing or extra input label, or an input over its `max_bytes` stops the run with the line number. Each case goes through the same request building, provider client, and evaluation the runtime uses, and nothing it does is recorded.

**Opt-in and network.** A fixture run needs an opted-in decider: a `classifier.stability` in effect of `stable` or `experimental` (a project `.koto/config.toml` can only lower it), an API key, and an endpoint from the key's own layer or the default. Without that, the command says fixture runs need an opted-in decider and sends nothing. A refused connection or a rejected key stops the run. A timeout or an unusable answer on one case records that case as `no_answer` and the run continues.

**Eligibility conditions.** A value is `eligible` when all of these hold, and otherwise the output names each condition that failed:
- at least 10 fixture cases labelled with the value (the escape needs none; a boolean needs 10 each for `true` and `false`);
- at least 40 fixture cases in total, escape-labelled cases included;
- every fixture case got an answer (one `no_answer` makes every value ineligible);
- no fixture labelled otherwise is answered with the value at or above its threshold;
- macro recall exceeds always choosing the most frequent label (that baseline is 0 when the escape is the most frequent label);
- at least 30 paired observations under the current declaration hash;
- at most 1 ledger disagreement where the decider chose the value;
- no ledger directed exit from a visit where the decider chose the value;
- the fixture run used the default endpoint, unless `--include-custom-endpoints` is passed.

A value the template marks `never` is still judged and is shown with a `(template: never)` note.

**JSON output.** The top-level keys are `ledger`, `header`, `questions`, and `fixtures` (`null` without `--fixtures`). Each question carries `directed_exits`, `counted_directed_exits`, `values` (each with `directed_exits` and `counted_directed_exits`), `disagreements` (a directed exit carries `directed_to`, the state it went to, which is how to tell it from an answer, and `agent: "directed_exit"`), `confusion`, `rates`, `latency_ms`, `success_measures`, and `flags`. The `fixtures` object carries the declaration hash, the case results, `macro_recall`, `majority_baseline`, and per-value `eligible`, `status`, `conditions`, and `reasons`.

**Exit codes:**
- `0` -- The report printed, whether or not any value is eligible.
- `2` -- A caller problem: a flag combination clap rejects, a fixture run without an opted-in decider, a template that doesn't compile, a state with no declared field (or several and no `--field`), a bad fixture line, or an endpoint the run can't reach or that rejects the key.
- `3` -- The ledger exists but can't be read.

### old-forms

Lists the old command forms this host has run, and what ran each.

```bash
koto old-forms [--json]
```

Some forms still work but are due to be removed once nothing runs them:

- `koto init --continues <pred> --supersede`, with `--expect-state` and `--carry`
- `koto session import`, with `--as` and `--trust-template`
- `koto session link --adopted-by`
- `koto session anchor correct`
- `koto session chain`
- `koto session rebind`

Each run of one, whether it succeeds or not, appends a JSON line to `<koto root>/_old_forms.jsonl` (`~/.koto/_old_forms.jsonl` by default; see [Session storage](#session-storage) for the root). The file is mode 0600. The write is best effort and never fails the command it records. A line carries `v`, `at`, `forms` (every old form the run used, such as `["init --supersede", "init --carry"]`), `koto` (the version), `cwd`, and `caller`:

```json
{"v":1,"at":"2026-12-18T06:28:36.691Z","forms":["session chain"],"koto":"0.55.0","cwd":"/home/dev/repo","caller":{"kind":"script","ran_by":"/bin/bash ./scripts/handoff.sh"}}
```

`caller.ran_by` is the parent process's command line, cut to 400 bytes. `caller.anchor` is `KOTO_ANCHOR`, present only when it's set. `caller.kind` is judged from the parent process alone:

- `script` -- a shell running a file, or any program that isn't a shell.
- `agent` -- a shell given `-c` under an agent's environment (`CLAUDECODE` or `KOTO_ANCHOR` set).
- `person` -- an interactive shell.
- `unknown` -- none of these could be told.

It's a hint, not proof: a person can run a script from a terminal, and an agent can type the command a script would run.

`koto old-forms` reads the file and prints one line per form with its run count and last run, then one indented line per caller with its kind, count, last run and `ran_by`. `--json` prints one object instead:

```json
{"v":1,"file":"/home/dev/.koto/_old_forms.jsonl","runs":3,"unreadable_lines":0,
 "forms":[{"form":"session chain","count":3,"last_at":"2026-12-18T06:28:36.691Z",
   "callers":[{"kind":"script","ran_by":"/bin/bash ./scripts/handoff.sh","count":3,"last_at":"2026-12-18T06:28:36.691Z"}]}]}
```

`runs` counts the lines read, and `unreadable_lines` counts lines that didn't parse, which are skipped. When the file doesn't exist the command prints `no old forms recorded in <path>` and exits 0. It only reads: it exits 3 when the file exists but can't be read, and writes nothing.

### version

Prints version information as JSON.

```bash
koto version
```

```json
{"version":"0.1.0","commit":"abc1234","built_at":"2026-03-14T00:00:00Z"}
```

### workspace prune

Reclaims a workspace tree rooted at a terminal session. The verb reads the root header, verifies the workflow has reached a terminal state (`completed` or `abandoned`), walks descendants via the session backend's `list()` filtered by `parent_workflow`, judges each member of that subtree by the retention rule (see [session hierarchy](#session-hierarchy)), and after operator confirmation removes the members the rule releases, deepest first and the root last. It is how sessions koto kept (failure terminals, `--no-cleanup`) under a kept root are reclaimed.

**Subtree scope.** The root is judged with every edge. Each descendant is judged with only the lineage between the root and its direct children dropped, so naming the root lets you dissolve its subtree: a child whose own hierarchy (its descendants, and anything linked to them) is released past `retention.keep` goes, while a child with a live dispatcher stays, and so does a grandchild under it. The root goes only when its whole hierarchy is released, which includes every child, so no kept child is left naming a removed parent. Members the rule keeps are listed with their reasons; nothing outside the subtree is removed. Before anything is removed, every released member is locked and judged again, and one now kept, held by another process, or replaced under its name is skipped, as is any member with a skipped one below it. A stale observed anchor that keeps a member is listed with its close command, as `koto session prune` lists it; the prune closes nothing. A malformed retention setting is refused (exit 2) and a sessions directory that can't be listed exits 3; neither removes anything.

```bash
koto workspace prune --root <session-id> [--dry-run] [--yes] [--confirm-short-retention] [--force]
```

**Required:**
- `--root <session-id>` -- Root session id of the tree to prune. Must be a valid session id (the same allowlist `session start` enforces).

**Optional:**
- `--dry-run` -- Print what would be removed, in order, and what is kept and why, then exit 0 without reclaiming. Each line under `remove` reads `<name>: <reason>`, laid out as the `keep` lines are; the reason names the member whose stop released the hierarchy and how it stopped.
- `--yes` -- Skip the interactive confirmation prompt. Required for cron-friendly invocation. Under the cloud backend, with `retention.keep` or `retention.idle_period` under an hour, a `--yes` run that would remove anything refuses (exit 2, `"code": "prune_short_retention"`, with `retention`, `backend`, `bucket`, `store` and `would_remove`) and removes nothing, since each removal also deletes the copy in the bucket and nobody reads the list first. Run without `--yes` to review it at the prompt, or pass `--confirm-short-retention`.
- `--confirm-short-retention` -- With `--yes`, remove under a retention below an hour on the cloud backend.
- `--force` -- Bypass the terminal-state safety gate. Allows judging a tree whose root has NOT reached a terminal state. It never overrides the retention rule: a live root, and every member whose hierarchy has a live member, holds an open question or holds a person's verified answer, stays. Combining `--yes` with `--force` adds a second confirmation prompt that requires typing the literal string `force-prune` to proceed.

**Answers and pass-ups whose question stays:** since a descendant is judged without its lineage to the root, the run could remove a session holding an answer or pass-up while the question's raiser stays. It keeps a session holding the answer in effect for a question, or a pass-up that counts and that an open question's current addressee rests on, unless the question's raiser is removed in the same run, and lists it under `kept` with a reason naming the question. When the raiser is removed in the run too, both go. `--force` doesn't change this.

**Symlink refusal:** the verb `lstat()`s the root before any directory traversal. A root that is a symlink (pointing inside or outside `~/.koto/`) is rejected categorically with exit code 2 — this is a workspace-escape mitigation.

**Terminal-state safety gate:** without `--force`, the verb refuses to prune a tree whose root has not reached `completed` or `abandoned`. The error names the current state so the operator can decide whether to wait or force.

**JSON output (success):** printed last, after the preview text.

```json
{
  "name": "my-workflow",
  "pruned": false,
  "descendants_removed": 2,
  "removed": ["my-workflow.task-2", "my-workflow.task-3"],
  "released": {
    "my-workflow.task-2": {
      "reason": "released: nothing in its hierarchy is alive; released at 2026-10-11T23:50:01.902Z when my-workflow.task-3 stopped (terminal); the retention passed at 2026-10-18T23:50:01.902Z",
      "retention": {"release": {"at": "2026-10-11T23:50:01.902Z", "member": "my-workflow.task-3",
                                "close_kind": "terminal"},
                    "passes_at": "2026-10-18T23:50:01.902Z"}
    },
    "my-workflow.task-3": {"reason": "...", "retention": {"...": "..."}}
  },
  "kept": [
    {"name": "my-workflow.task-1", "reason": "kept: alive in its hierarchy: coord (koto_session)",
     "hierarchy": {"session": "my-workflow.task-1", "kept": true, "...": "..."}},
    {"name": "my-workflow", "reason": "kept: alive in its hierarchy: coord (koto_session)",
     "hierarchy": {"session": "my-workflow", "kept": true, "...": "..."}}
  ],
  "skipped": [],
  "failed": [],
  "stale_anchors": [],
  "cursors_gc": 1
}
```

`pruned` says whether the root itself was removed, and `descendants_removed` counts the descendants that were. `removed` lists their names; `released` maps each removed member whose hierarchy a member's stop released to its `reason`, the rendered verdict naming that member and how it stopped (`terminal`, `cancelled`, `replaced`, `observed` or `idle`), and its `retention`, `{"release": {"at", "member", "close_kind"}, "passes_at"}`, both from the judgment made under the lock just before the removal. A member whose hierarchy had no stop of its own (every member migrated) is removed without an entry there. Each `kept` entry's `reason` is the rendered verdict and its `hierarchy` the JSON `koto session hierarchy` prints for the same judgment (for a descendant, judged without the root's lineage to its children). A member whose log is missing a piece is kept with the reason `kept: its log is missing a piece; koto next <name> shows where` (see [a log that ends in an unfinished line](#a-log-that-ends-in-an-unfinished-line)). `skipped` lists members the second judgment or a check under the lock held back, and `failed` members whose removal failed, which exits 3 after the output. `stale_anchors` lists each stale observed anchor with its `close_command`. `cursors_gc` is the count of stale `~/.koto/coordinators/<id>/scan_cursor.toml` files reclaimed as part of the prune run. See `docs/workspace-layout.md` for the full derived-file catalog and the prune-cadence sizing guide.

**Cron-friendly invocation:**

```bash
# Weekly Sunday at 02:00, suppressing the JSON output to silence cron mail.
0 2 * * 0 /usr/local/bin/koto workspace prune --root <id> --yes >/dev/null 2>&1
```

### session start

Creates a child session under a named parent that awaits agent dispatch. A plain child session, with no dispatch request, is opened with `koto init <name> --parent <parent>` instead.

```bash
koto session start <name> --parent <parent> --needs-agent --role <r> --template <t> --inputs <json>
  [--coordinator-of-record <coord-id>]
```

**Required positional:**
- `<name>` -- Name of the new child session. Validated against the same allowlist used by `koto init`.

**Required flags:**
- `--parent <parent>` -- Name of the parent workflow this session is a child of. Validated as a session id. koto registers the child in the parent's log first, under the parent's lock, and only then creates it; when that write fails the command fails, says the child was not created, and creates nothing. `koto init --parent` registers its child the same way. A child registered this way is outside any batch and never takes a batch task's slot.
- `--needs-agent` (boolean) -- Mark the session as awaiting agent dispatch. Writes `needs_agent = true` to the header. Omitting it is a parse-time error.
- `--role <r>`, `--template <t>`, `--inputs <json>` -- Required with `--needs-agent`; leaving any of them out is a parse-time error naming the missing companion.

**Optional flag:**
- `--coordinator-of-record <coord-id>` -- Defaults to the parent's recorded `coordinator_of_record`, falling back to the parent's session id when the parent is itself pre-request-store.

The header carries the dispatch-request fields, and a coordinator can claim the session via the request-store protocol on its next `koto next` tick.

**Inputs validation:** `--inputs` must be valid JSON, ≤ 1 MiB, and nested ≤ 128 levels deep. Rejection is exit code 2.

**JSON output:**

```json
{
  "name": "task-42-child-a",
  "parent": "task-42",
  "needs_agent": true
}
```

When a `koto next` tick lands on a needs-agent child that has not yet been claimed, koto returns exit code 66 (EX_NOINPUT) with the typed error `needs_agent_not_dispatched` rather than the historical `corrupt state file` message. Route ticks through the coordinator's `koto next` on the parent root instead.

### next --redelegation-cap

The `koto next` verb accepts `--redelegation-cap <n>` to override the resolved `request_store.redelegation_cap` (default 3) for the current tick. Useful for one-off operator-driven retries when a respawn-heavy workload temporarily exceeds the steady-state cap. The override does NOT persist; subsequent ticks fall back to the resolved value.

### next --dispatch-epoch

The `koto next` verb accepts `--dispatch-epoch <n>` to write the current tick's `ChildDispatched` audit event with the supplied dispatch epoch. Used by recovery walks (Issue 11 cases 3b/3c) when a header rewrite has bumped a child's epoch and the coordinator's log needs to record the bump as a fresh dispatch.

### request attach

Attaches a session to a request leg it will answer, so the session's terminal result is recorded on the leg.

```bash
koto request attach <request-id> <leg> --session <session-id> [--issued-by <id>]
```

A **root session** (created without `--parent`) binds itself to the leg. It has no dispatch epoch, so koto admits it only when every check passes, and writes nothing otherwise:

- the request and the leg are open (`request_closed`, `leg_already_resolved`, `leg_abandoned`);
- the session is not at a terminal state and was not cancelled (`session_terminal`);
- the session was built from a template the leg names (`template_mismatch`). The leg's `template` is one file name or a list of up to eight, and an entry matches the file name of the template the session was initialized from, such as `scope.md`. A session created with `--from-stdin` has no template file and is refused;
- each key in the leg's `inputs` names a variable the template declares, and unless that variable is `rebind: true`, the session's recorded value equals the input (`input_mismatch`, naming the key and both values);
- the leg is unbound, or already bound to this session, in which case the call is a no-op with `"written": false` (`leg_bound_to_different_child` otherwise);
- the session doesn't already answer another live leg. It moves to the new leg only when its old leg was abandoned or its old request closed (`child_bound_to_different_leg` otherwise).

All refusals exit 2. On success the command prints the standard request envelope, and the leg shows `"attach": "self"` and a `bound_template` object with the template's `name`, `hash` and `source` file name. The session's leg pointer is written so its ticks know which leg they answer.

A root session that attaches itself also gets a dispatched-by link naming the request's `requested_by`, written into that session only (see [session link](#session-link)), unless the requester is a name a link can't carry or is the session itself. The attach counts as the session's own unless `--issued-by` names some other issuer: an attach issued for another session binds the leg as before and writes nothing into the session's context.

On a self-attached leg, `koto request progress`, `koto request resolve` and `koto request abandon` are refused with `self_attached_leg` whatever `--dispatch-epoch` says: the leg's result arrives only when the session reaches a terminal state, including under `koto next --no-cleanup`, which keeps the session on disk, or when `koto cancel` cancels it, which answers the leg with a `failure` result whose payload says `outcome: cancelled` and whose `result_final_state` is `cancelled`. `koto request abandon-request` and `koto request close` stay available, and abandoning the request is how a newer run releases a session for re-attachment.

A dispatched child (one `koto request bind` accepts) presented to `attach` is bound exactly as `bind` binds it. Any other child session is refused with `child_not_fenceable`.

#### Who wrote a leg's result

Every result koto writes onto a leg carries a stamp of the process that wrote it: the session that ran the terminal tick or `koto cancel` for a promoted result, the caller of `koto request resolve` for an explicit one, and the refused `koto init` for a refusal. `koto request get` shows it on the leg as `promoted_by`, and a `request-leg` gate's output carries the same object:

```json
"promoted_by": {"harness_id": "3f1c...", "anchor": "anchor-3f1c...", "label": "observed"}
```

`harness_id` is `CLAUDE_CODE_SESSION_ID` as koto read it in that process, and `anchor` is its `KOTO_ANCHOR`, counted only when it names an anchor in the store that belongs to that harness session (its own `anchor-<id>`, or a successor of it). Neither comes from `--issued-by`, which stays the caller's claim. A value koto couldn't read (the variable unset, empty, or not shaped like an id) is written as `"unknown"`, and the result is recorded all the same. A result written before koto stamped results has no `promoted_by` at all, so a missing key and `unknown` mean different things. The stamp lives in the request's log, so it outlasts `koto session cleanup` of the session that wrote it. It's attribution among processes run by the same user, not proof: such a process can set its own environment.

The stamp is not part of what a retry is compared against. The same result written again replays with nothing new recorded, whichever process sends it, and the leg keeps the first result's stamp. That holds for a promoted result and for `koto request resolve` alike: koto refuses nothing over who wrote a result.

`promoted_by` is outside the `request-leg` gate's schema, so a `when` clause can't route on it and an `override_default` doesn't list it.

#### Who bound a leg, and a different driver

Every bind carries the same kind of stamp for the process that made it: the session that ran `koto request attach` or `koto init --koto-leg` for a self-attach, and the caller of `koto request bind` (or of `attach` presenting a dispatched child) for a coordinator's bind. `koto request get` shows it on the leg as `bound_by`, with the same fields, the same `unknown` rule and the same meaning for a missing key: a bind written before koto stamped binds has none. It names the latest bind: when a coordinator re-records a bind at a new dispatch epoch, `bound_by` names the process that re-recorded it, and the request's log keeps every earlier stamp. `--issued-by` never feeds it, and it never changes a self-attach into a coordinator's bind; that's decided by the command, not by the claim.

On a self-attached leg that has a result, the view compares the two stamps and shows `different_driver`:

```json
"bound_by":    {"harness_id": "3f1c...", "anchor": "anchor-3f1c...", "label": "observed"},
"promoted_by": {"harness_id": "9a07...", "anchor": "anchor-9a07...", "label": "observed"},
"different_driver": true
```

It's `true` when the harness ids differ, or when either one is `unknown`, since an id koto couldn't read can't show the two were the same session. It's `false` when both are the same known id. koto derives it from the two stamps when it reads the request, so it can't disagree with them; no event carries it, and koto refuses nothing on it. It's left out on a coordinator's bind, where the dispatched child that writes the result is a different process by design, before the leg has a result, and when either stamp is missing. Neither key is in the `request-leg` gate's output, which carries `promoted_by` alone; read them with `koto request get`. This catches a second driver taking over a bound session; it can't catch a session that bound the leg and then promoted under its own id.

### A bound session that was superseded

Every bound leg in the request envelope carries `bound_superseded`. It's `true` when the bound session was replaced through `koto init <SUCC> --continues <PRED> --supersede`, and `false` while that session is live, after it finished, and after `koto init --replace` closed it. The replace cancels the session and answers a self-attached leg as failed, best-effort, so a leg that answer didn't reach stays open with the flag `false`. An unbound leg leaves the key out.

A superseded session never answers its leg: the fence stops every tick of it, and the successor can't bind a leg that's already bound. A coordinator that sees `true` on an open leg isn't waiting on anything, and releases it by abandoning the request, as it would for any session it wants to re-attach elsewhere.

The flag isn't recorded in the request's log and nothing sets it. Each command that prints the envelope reads it from the bound session's own log, where `--supersede` wrote its fence, so it reflects that log as it is when the command runs: once the superseded session's log is cleaned up the flag reads `false` again, and only this machine's copy of the log is read. When the session store can't be opened the key is left out of every leg and a warning goes to stderr, so a bound leg without the key means unknown, not live. It isn't in the `request-leg` gate's output.

### Leg wakes and request watch

A session parked on a `request-leg` gate learns that its leg changed when it next ticks. koto tells the harness running that session when to tick. There is one contract: a per-session wake file, which the request store rings and every subscriber reads. `koto request watch` is koto's own reader over that file, with a cursor; a harness may read the file directly instead.

**What rings.** Every write that can change what a `request-leg` gate reads rings a wake: a leg's result (a worker's promoted terminal result, `koto request resolve`, or the refusal `koto init --koto-leg` records), a leg abandonment (`koto request abandon`, or each leg of `koto request abandon-request`), and `koto request close`. Creating a request, binding or attaching a leg, and appending progress do not ring. The wake is written by the process that made the change, after the change is durable and before that command returns, so a worker's terminal `koto next` has rung its coordinator by the time it exits.

Outside requests, one more write rings: a recorded answer to a question ([decisions answer](#decisions-answer)) rings the raiser's file, and the newest session continuing it when it was superseded, before the command returns. A question rings its addressee too: `koto decisions record --kind escalate` with a `session:` recipient (named, or the live owner koto routed it to), a pass-up ([decisions readdress](#decisions-readdress)) and a `koto decisions carry` to a session ring that session's file, and the newest session continuing it when it was superseded, once the entry is written. An `anchor:` recipient rings the anchor's live session: the anchor while it doesn't read closed, else its family's later anchor that doesn't; an anchor with no live session on this host rings nothing. The previous addressee and a `person:` recipient are never rung, and a ring that fails is one warning on stderr, never a failed record. A refused answer and every other `koto decisions record` ring nothing. The answer's wake carries no content either: the raiser's next tick finds the answer in the store and reports it in its `questions` array, and the addressee's next read of the store (`decisions open --at`) finds the question.

**Whom it addresses.** The request's coordinator of record and its requester, once each, or once when they name the same session. A name that is not a valid session identifier is skipped with a warning. A wake is delivered whether or not the session exists yet, so a subscriber that starts before its session is created still sees it. A wake never fails the write that caused it: if the file can't be written, the write succeeds and a warning goes to stderr. The wake-candidates pass in `koto next` rings the same file when it records `RequesterWoken`.

**Superseded principals.** A request names its requester and coordinator of record once, when it is created, and that never changes: `koto request list --requested-by` still shows the member that opened it. When a principal has since been superseded (`koto init <SUCC> --continues <PRED> --supersede`), each ring follows its `session_superseded` events forward to the newest member of the chain and rings that member's wake file as well as the principal's. So a leg that member A opened, after A was superseded by B and B by C, wakes a `koto request watch --session C` within the bound below, and A's file is still rung. The wake-candidates pass and its stale-wake recovery follow the same chain; the recovery judges whether the wake was heard by the newest member's log. A principal never superseded costs one read of its log and is rung exactly as before. The walk reads each hop's log on this machine, checks that the session there carries the `session_id` the fence names, and checks every name against the session-name rule before it builds a path from it. A hop that fails a check (a name that isn't a session name, a missing log, a mismatched id, or a session already visited, as in a cycle) ends the walk at the last good member before it, which is rung with the principal. A chain longer than 1024 hops is not followed at all: the ring reaches the principal only.

**What it means.** Only "look again". A wake carries no state: the session's next tick reads the leg through its gate as it always does. A lost wake costs latency, and a duplicate costs one tick that finds nothing new.

**The wake file.** `~/.koto/wakes/<session>`. Each wake appends one opaque line; the file is never renamed, so a watcher registered on the path keeps working. Once it reaches 32 KiB, the next wake truncates it in place before appending its line, so it stays small. Any change to the file is a wake. A native file watcher or `tail -F` sees each append; a poller should compare the file's size and modification time together, because comparing size alone can miss a wake that followed a truncation.

**Reading it with `koto request watch`.**

```bash
koto request watch --session <session-id> --timeout-secs <n> [--since <cursor>]
```

`watch` reads the wake file above: it blocks until the file changes, or until `--timeout-secs` passes, and exits 0 either way with one JSON line:

```json
{"session":"coord","woke":true,"cursor":"w1:27:1790000000000000000.4242.0","cli_contract":{"major":1,"minor":2}}
```

`woke` is `true` on a wake and `false` at the timeout. `cursor` is opaque. Pass it as `--since` to the next `watch`: a wake delivered between the two returns at once instead of being missed. Without `--since`, `watch` starts from the file as it is when it starts. The loop a harness runs is: take a cursor first with `koto request watch --session <id> --timeout-secs 0`, then tick the session; start `watch --since <cursor>` in the background; when it exits, tick the session and start `watch` again with the cursor it printed. Taking the cursor before the tick is what makes a wake that lands between the tick and the watch return at once rather than be missed. A harness that reacts to a background command finishing needs nothing else. Any number of watches may run for one session; each exits on the first wake after its cursor, so several wakes between two watches come back as one `woke: true`.

`--session` and `--timeout-secs` are required: without them the command exits 2 with a usage message on stderr and no JSON. An invalid session is `invalid_identifier` and an unparseable `--since` is `invalid_submission`, both exit 2 before anything is read. A wake file that can't be read is `persistence_error`, exit 3. A signal while polling is `wait_interrupted`, exit 1.

**The bound.** A `watch` that was running before the change exits within 1 second of the command that made the change returning. It polls every 100 ms, which leaves room for a loaded machine. The harness's own reaction time after `watch` exits is outside this bound.

**With no subscriber.** Nothing depends on the wake being read. Where no harness watches the file, wait on a leg with `koto request wait`, which polls the request itself and needs a timeout:

```bash
koto request wait <request-id> --leg <name> --timeout-secs <n>
```

**Local only.** The wake file, like the request store, lives on one machine. A leg resolved on one host never wakes a coordinator on another, and request records do not replicate under the cloud backend.

## Typical agent workflow

The standard loop for an AI agent dispatches on the `action` field:

```bash
# Initialize from a template
koto init task-42 --template workflow.md
EV=$(mktemp -d)

# Main loop
while true; do
  result=$(koto next task-42)
  action=$(echo "$result" | jq -r '.action')

  case "$action" in
    "done")
      # Terminal state -- workflow is done
      break
      ;;
    "gate_blocked")
      # Read .blocking_conditions, fix the issue, then re-query
      continue
      ;;
    "evidence_required")
      # Check .blocking_conditions first -- fix if non-empty
      # Do the work described in .directive
      # Submit evidence matching .expects schema, from a file
      printf '%s\n' '{"decision": "proceed"}' > "$EV/evidence.json"
      result=$(koto next task-42 --with-data @"$EV/evidence.json")
      ;;
    "integration"|"integration_unavailable")
      # Review .integration output (or proceed manually if unavailable)
      # Submit evidence if .expects is present
      ;;
    "confirm")
      # Review .action_output
      # Submit evidence if the state accepts it
      printf '%s\n' '{"status": "accepted"}' > "$EV/evidence.json"
      result=$(koto next task-42 --with-data @"$EV/evidence.json")
      ;;
  esac
done
rm -rf "$EV"
```

Use `--to` for directed transitions when the agent needs to jump to a specific state:

```bash
koto next task-42 --to feedback
```

To roll back after an unexpected result:

```bash
koto rewind task-42
```

## Batch workflows

A batch workflow has one coordinator (parent) that submits a task list, and many workers (children) that drive their own state machines independently. Templates with a `materialize_children` hook expose batch surface through existing commands.

### Batch surface on existing commands

- **`koto next <parent> --with-data @tasks.json`** — submit the task list. Responses from a batch-scoped parent carry a `scheduler` object with `materialized_children`, `spawned_this_tick`, and per-task `feedback.entries`. Dispatch workers based on `materialized_children`, not `spawned_this_tick`.
- **`koto workflows --children <parent>`** — list the children the parent registered in its current epoch, with per-row batch metadata (short task name, outcome, waits-on dependencies); `--epoch <N>` lists an earlier epoch's. A finished batch that a same-name replace moved aside to `<name>_r<N>` lists its own children there, under their new names.
- **`koto status <parent>`** — read-only view of the parent's current state. For batch parents, the response includes the materialized-children ledger so you can check progress without advancing state. When the session recorded a `template_source_dir` at `koto init` time and that directory no longer exists, the response also gains a `stale_template_source_dir` key (`{"path": "...", "machine_id": "...", "note": "..."}`); it's absent (not `null`) whenever there's nothing stale to report. The `note` wording is backend-aware -- direct for local sessions, softened for cloud-backed sessions since a missing directory there may just mean the session was imported from another host, which keeps the template directory the source host recorded (see `docs/guides/cloud-sync-setup.md`).

### Child names and collection

A batch parent keeps the list of its children in its own log. The scheduler registers each child, under a session id it mints, before creating it, and names it `<parent>.<task>` unless that name is already held by a session that isn't the task's child (one made by hand, say, or a child of an earlier session that held the parent's name) or a rewind opened a new epoch; then it takes the first free `<parent>.<task>-<N>`. Dispatch workers on the name `materialized_children` or the gate reports, never on a composed `<parent>.<task>`.

A child's terminal tick writes only its own log. The parent collects: on each advance of a state with a `children-complete` gate it reads each registered child it hasn't collected yet, by name, and appends a `child_completed` for each finished one. A registered child whose session is gone or replaced is reported with `child_missing: true` (plus `result_lost: true` when it was cleaned up while the parent couldn't be written); it stays outstanding, sets `needs_attention` and isn't respawned. A child that couldn't be read is reported pending with `unreadable: true` and read again on the next advance.

A parent whose batch an older koto started crosses over once, on its first advance or rewind under this koto: it registers each `<parent>.<task>` session under its task and any other session whose header names it as parent outside the batch, then appends `child_list_begun`. It leaves out `<parent>~<N>.<task>` sessions from an older rewind, and any session whose header records another parent's session id. A parent that `koto session replace` or `koto session import` made under the same name keeps the children of the session it goes on from; one made by `replace --restart` starts with none. It registers the same `<parent>.<task>` children on a host that holds no local copy of them, reading each from the bucket. If the bucket can't be listed or one of the children can't be read, the advance fails with `persistence_error` (a rewind is refused too), with nothing registered and no child started; run it again once the bucket answers. Under `--offline` a parent that has started a batch isn't converted, so run the command once without it. A child made with `koto init --parent` under a name outside `<parent>.` is found only on a host that holds its copy.

### Worked example: 3-task linear batch

Given a coordinator that declares `tasks` as an accepts field and routes on `children-complete` gate output, a minimal dependency chain (`task-1` → `task-2` → `task-3`) flows like this:

```bash
# 1. Parent is on the submission state — coordinator submits the task list
koto next coord --with-data @tasks.json
# => action: "gate_blocked" (children-complete waiting),
#    scheduler.materialized_children: [
#      {"name": "coord.task-1", "outcome": "running", "ready_to_drive": true, ...},
#      {"name": "coord.task-2", "outcome": "blocked", "ready_to_drive": false, "waits_on": ["task-1"]},
#      {"name": "coord.task-3", "outcome": "blocked", "ready_to_drive": false, "waits_on": ["task-2"]}
#    ]

# 2. For each entry where ready_to_drive == true, dispatch a worker:
koto next coord.task-1                      # worker drives the child
# ... worker submits evidence for each state until child reaches terminal ...

# 3. Coordinator re-ticks to observe progress:
koto next coord
# => materialized_children updated; task-2 is now ready_to_drive: true

# 4. Dispatch the next worker, re-tick, repeat until all children terminal.

# 5. Final coordinator tick fires the success route:
koto next coord
# => action: "evidence_required" or "done" (depending on post-batch template states)
```

Each coordinator tick re-derives the ledger from disk, so resume after a crash just means running `koto next coord` again. For the full runner surface (failure routing, `retry_failed`, typed error envelopes), see `docs/designs/current/DESIGN-batch-child-spawning.md` and the `koto-user` skill's batch references.
