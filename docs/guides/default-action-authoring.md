# Authoring a state's `default_action`

A template state can declare a command the engine runs itself, on entering the state, before
that state's gates are evaluated. That's `default_action`. It's how a workflow does the
mechanical step -- read the branch name, create the directory, run the formatter -- instead of
writing prose asking an agent to do it and then gating on whether it did.

This guide answers two questions, and it's the one place both are answered:

1. **May the engine run this command?** The rule is below, and it's worth reading before the
   schema. It's the question authors get wrong, and getting it wrong is not recoverable by
   anything koto ships later.
2. **How do I write the action?** The field, how the command is invoked, where it runs, what
   happens to its output, what happens when it fails, how a failing action interacts with
   the state's gates, and how a failed check (an action or a gate) reports findings.

## Part 1: which commands the engine may run

### The rule

**Does the command's risk live in a bad success, or only in a bad failure?**

Keep `default_action` off any command whose *successful* exit is itself the irreversible,
externally visible event: creating, publishing, or closing a pull request, posting a comment,
marking a draft ready for review. Allow it for a command whose only irreversibility is bounded
and repairable after a successful run.

The joint is whether **success itself** creates the harm, or only a **bad run** does.

### Why the two sides are treated differently

Risk in a bad failure is answered by koto's failure path. A command that fails stops the tick at
the state that ran it, hands the agent the command's own exit status, stdout, and stderr, says
which kind of failure it was, and delivers the author's `fallback` prose alongside. Nothing
advances, and the agent finds out in the same tick. A bad failure is a diagnosis problem, and
diagnosis is what Part 2 describes.

Risk in a bad success is answered by nothing, and not because nobody has written it yet. No
signal that arrives after a command succeeds can un-fire an event that already happened. A
review request already landed in someone's inbox. A pull request number was already consumed.
A webhook already fired and a CI run already started somewhere else. That's why the first
category is permanent rather than pending a future koto capability: there is no capability to
wait for.

### Reversibility has two axes, and only one of them governs

The mistake is asking "can this be undone?" and stopping at the local artifact. Two different
questions hide under that phrasing:

- **Can the local artifact be reset?** Usually yes. A branch can be deleted, a file rewritten, a
  pull request closed.
- **Did the command fire an externally visible event that cannot be un-fired?** This is the one
  that decides.

Closing a pull request undoes its *state*. It does not undo the "opened" notification every
watcher already received, the number the repository already spent, or the CI run that already
started. The artifact is reversible; the event is not. When the two answers disagree, the second
one wins.

### Worked example: `gh pr create` is permanently agent-run

An author wants the engine to open the pull request, so the workflow doesn't have to ask the
agent to do it and then gate on whether it did. Apply the rule: where is the risk?

A *failed* `gh pr create` is harmless and well handled -- no pull request exists, the tick stops,
the agent reads the error and the fallback prose. That's the good case.

A *successful* `gh pr create` is the event. Reviewers are notified, the number is allocated, and
subscribed automation reacts. If the workflow opened it against the wrong base, or with a body
assembled from a state the run should never have reached, no later signal recalls it. Closing the
pull request afterwards leaves every notification already delivered.

So `gh pr create` stays with the agent -- permanently, not until some future release. The same
applies to `gh pr comment`, `gh pr ready`, `gh pr close`, and anything else whose success is the
announcement. Write the state's directive telling the agent to run it, and gate on the result if
you need to.

### Worked example: `git rev-parse --abbrev-ref HEAD` is engine-runnable

Now the other side. A workflow needs the current branch name in the instructions it hands the
agent two states later.

A successful `git rev-parse --abbrev-ref HEAD` reads a ref and prints a string. It notifies
nobody, allocates nothing, and triggers no external system. Success creates no event to recall.
A *failed* run -- not a git repository, git not installed, a detached HEAD -- is a diagnosis
problem, and the failure path handles it: the tick stops at that state, and the agent gets exit
code 128, git's own stderr, and the author's fallback prose in one response. Part 3 shows the
full template and both responses, run for real.

Read-only commands are the easy case. The rule also clears commands that write, as long as the
write is local and repairable: `mkdir -p build/reports`, `cargo fmt`, a write to koto's own
context store. The context store lives under `~/.koto/sessions/<id>/ctx/`, is local to the
machine unless the operator opted into cloud sync, and koto already writes it autonomously
during batch finalization. The worst a bad run leaves behind is a stale local value. That's
repairable, so it doesn't push the command onto the permanent side. (One asymmetry worth
knowing: `koto rewind` repoints the state pointer and does not unwind context writes, so a
rewind doesn't undo one.)

### A command must also be safe to re-run

Engine-runnable isn't the same as run-once. A state's action executes every time the advance
loop enters that state without evidence -- including each retry tick while the state's gates are
still failing, and each lap of a self-loop. Write the command so a second run is harmless:
`mkdir -p`, not `mkdir`.

### When the classification depends on a claim you haven't checked

Sometimes the answer turns on a factual question about external visibility that you don't
actually know. The rule for that case is fixed: **a command whose classification depends on an
unverified claim about external visibility stays with the agent until the claim is checked.**

koto's own worked instance of this is `git push` to an already-open pull request. The case for
calling it engine-runnable rested on one checkable claim -- that GitHub's `synchronize` event
notifies subscribers meaningfully more quietly than `opened` or `ready_for_review`. GitHub's
published notification documentation doesn't settle it. There's no push or synchronize entry in
the documented notification-reason taxonomy, and the one directional signal available
(`review_requested` fires when review is requested, not on plain pushes) supports an inference,
not a citation. So the classification sits where the burden of proof puts it, and pushing to an
open pull request stays with the agent.

The point isn't the specific answer. It's that "probably quiet enough" is not the same as
"checked", and the rule resolves the difference in one direction rather than leaving it to the
author's confidence on the day.

### Summary

| Command | Side | Because |
|---|---|---|
| `git rev-parse --abbrev-ref HEAD` | Engine-runnable | Success reads a ref; failure is a diagnosis problem the failure path handles |
| `cargo fmt`, `mkdir -p dist` | Engine-runnable | The write is local and repairable |
| A koto context-store write | Engine-runnable | Local to the machine; worst case is a stale value |
| `gh pr create`, `gh pr comment`, `gh pr ready` | Permanently agent-run | Success *is* the unrecallable, externally visible event |
| `git push` to an open pull request | Agent-run for now | Classification depends on a claim about notification volume that isn't checked |

## Part 2: writing the action

### The field

`default_action` is declared on a state, alongside `gates`, `accepts`, and `transitions`:

```yaml
states:
  detect:
    default_action:
      command: git rev-parse --abbrev-ref HEAD
      capture_stdout_as: BRANCH
      fallback: "Read the branch name yourself and carry on with it."
    transitions:
      - target: write_up
```

| Field | Required | Type | Meaning |
|---|---|---|---|
| `command` | Yes | string | The command line, passed to `/bin/sh -c` as a single string |
| `capture_stdout_as` | No | string | A name this command's trimmed stdout is delivered under, readable by later states. See Part 3 |
| `fallback` | No | string | Prose the agent reads when the action fails. Written as literal text -- it is spliced after variable substitution and is never expanded, so a `{{KEY}}` reference in it is refused at compile time; put the reference in the state's directive instead |
| `working_dir` | No | string | A **relative** path under the session's execution anchor. Absolute values are rejected |
| `requires_confirmation` | No | bool | After a *successful* run, stop and ask the operator to confirm before transitioning |
| `polling` | No | map | `interval_secs` and `timeout_secs`. Re-runs the command on an interval, re-evaluating the state's gates between runs, until they pass or `timeout_secs` expires |

### How the command is invoked

The string is handed to `/bin/sh -c` as one argument. Shell syntax works -- pipes, `&&`,
redirection -- because a shell is genuinely doing the parsing. The child is placed in its own
process group, so a timeout kills the whole group rather than leaving orphans behind. It doesn't
inherit the environment of the `koto next` process: it gets one koto builds from the session's
record, described in [What a command's environment is](#what-a-commands-environment-is).

**Every single run gets 30 seconds**, and that isn't configurable. On expiry the process group is
killed and the failure reports `timed_out`. koto records the result only once nothing is left in
that group, so nothing the command started in it can write to the session after the tick has
moved on; if the group is still there five seconds after the kill, koto goes on and the timeout
message says so. `polling` doesn't change this: `timeout_secs` bounds
how long koto keeps *retrying* the command, while each individual attempt still gets its 30
seconds. So `polling` is for a condition that needs waiting out -- re-run this until the state's
gates pass -- not for one long command. A single command that can't finish in 30 seconds isn't
something the engine can run; leave it with the agent.

`{{VARIABLE}}` references in `command` are substituted before the shell sees the string, in the
shell-safe form: values pass an allowlist (letters, digits, `. _ - / : @ +` and spaces) that
excludes every character able to start a command, expansion, or redirection. It guarantees the
shell reads the value as a word, not that the program receiving the word reads it as literal text:
a `+` or `.` handed to `grep -E` as a pattern is regex syntax there, and a `+` in a URL query
string decodes as a space. The allowlist blocks injection, not word splitting -- quote the
reference when a value must stay a single argument:

```yaml
command: mytool --calendar "{{CALENDAR}}"
```

The two runtime names resolve here too, but the allowlist above does not apply to them. It is
enforced on a declared variable when its value is bound at `koto init`; the runtime names are
never bound that way, and are replaced by a separate pass that validates nothing.

What makes them safe is validation at creation instead. `{{SESSION_NAME}}` is the session's own
name, and a session name is checked before the session can hold anything: a letter, then letters,
digits, and `. _ -` (an internally generated epoch-branch name may also carry a `~`). None of
those are shell-special mid-word, and a name cannot begin with the one that would be, so it is
safe unquoted. `{{SESSION_DIR}}` is the path to the session's
directory: the sessions base with that validated name on the end. Nothing constrains the base --
it is the operator's home directory, and can contain a space. Quote it.

```yaml
command: koto context add {{SESSION_NAME}} findings.md --from-file "{{SESSION_DIR}}/findings.md"
```

`working_dir` resolves both names as well, but `{{SESSION_DIR}}` is not usable there: it resolves
to an absolute path, and a `working_dir` must be relative so it can be resolved against the
execution anchor. koto refuses the action and says so.

A gate on the same state reads the same references, which is what lets an action and the gate
beside it agree about a context key scoped to the session:

```yaml
default_action:
  command: 'koto context add {{SESSION_NAME}} {{SESSION_NAME}}-note --from-file note.txt'
gates:
  has_note:
    type: context-exists
    key: "{{SESSION_NAME}}-note"
```

A gate's `key` takes the plain form rather than the shell-safe one -- it is a store key, not a
shell word -- so an empty value renders as nothing and `key: "{{PREFIX}}note"` with an empty
prefix asks for `note`. A `context-matches` `pattern` escapes each value it substitutes, so the
value matches itself and the regex you wrote around it is the only regex in play.

### What a command's environment is

This section covers every command koto runs for a session: a `default_action`, each attempt of a
polled action, and every `command` gate. They all run the same way.

The shell is `/bin/sh`, named by absolute path, so no `PATH` decides which program parses the
command. Standard input is at end of file, so a command can't read whatever a caller pipes into
`koto next`. The environment starts empty, and koto fills it once per tick, in this order:

1. The **live value** of each name on koto's default list and each name the template declares in
   `pass_env:`, read from the process running `koto next` on this tick. The refused names below
   are left out. A name the caller hasn't set is simply absent.
2. `PATH`, `HOME` and `XDG_CONFIG_HOME` **as recorded when the session was created**. A value
   recorded unset stays unset, except `PATH`: an unset recorded `PATH` becomes `/usr/bin:/bin`.
3. `KOTO_TICK_SESSION`, the session being ticked, and `KOTO_SESSIONS_BASE`, the directory that
   holds the session directories, **set by koto**. When the koto running the tick has `KOTO_HOME`
   set, koto also sets `KOTO_HOME` to the root it resolved, so a koto the command calls uses the
   same root; otherwise `KOTO_HOME` is absent.

The first step skips the recorded names and the ones koto sets, so neither a declared name nor
the caller's own value can replace them. Nothing else reaches the command.

The lists decide what koto passes in, not what a command may use. A command can still set a
variable for itself, as in `GIT_DIR=/srv/mirror.git git log -1`.

#### The default list

These names reach every command by default, with whatever value the ticking process has:

`USER`, `LOGNAME`, `LANG`, `LANGUAGE`, `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`, `LC_MESSAGES`,
`LC_NUMERIC`, `LC_TIME`, `LC_MONETARY`, `TZ`, `TMPDIR`, `TERM`, `NO_COLOR`, `CI`,
`XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`, `SSL_CERT_FILE`,
`SSL_CERT_DIR`, `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `GH_TOKEN`, `GITHUB_TOKEN`,
`GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, `GH_HOST`, `HTTP_PROXY`, `http_proxy`,
`HTTPS_PROXY`, `https_proxy`, `NO_PROXY`, `no_proxy`, `ALL_PROXY`, `all_proxy`.

That's the whole list. `GH_REPO`, every `GIT_*` name, cloud credentials such as `AWS_*`, and
`KOTO_*` names other than the ones koto sets aren't on it. A session stores the list it was
created with, so a later koto release that changes the list doesn't change what an existing
session's commands see.

Only the names are stored. The values are read live on each tick and never written to the
session, which is why tokens and proxy URLs can be on the list.

#### Declaring more names: `pass_env:`

A template whose commands read a variable that isn't on the default list declares its name in a
top-level `pass_env:` list:

```yaml
---
name: deploy-check
version: "1"
initial_state: preflight
pass_env: [DEPLOY_TARGET, NPM_CONFIG_REGISTRY]
states:
  preflight:
    gates:
      target_set:
        type: command
        command: 'test -n "$DEPLOY_TARGET"'
    transitions:
      - target: done
        when:
          gates.target_set.exit_code: 0
  done:
    terminal: true
---
```

A declared name is treated like one on the default list: its live value is read on every tick,
and the value is never recorded. The compiler checks each name:

- It must match `^[A-Za-z_][A-Za-z0-9_]*$`. List names, not patterns or values.
- A refused name (below) is a compile error.
- A name koto supplies itself (`PATH`, `HOME`, `XDG_CONFIG_HOME`, `KOTO_TICK_SESSION`,
  `KOTO_SESSIONS_BASE`) compiles with warning W7, because koto's value wins and the declaration
  does nothing.

A template that declares nothing compiles to the same form, and the same hash, as it did before
`pass_env:` existed. An older koto ignores the key.

#### Names that never reach a command

`BASH_ENV`, `ENV`, `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `GH_CONFIG_DIR`, and every name that starts
with `BASH_FUNC_` or `GIT_CONFIG` (`GIT_CONFIG`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_0`,
`GIT_CONFIG_GLOBAL`, and so on).

Each one makes the shell source a file or import a function at start-up, or makes `git` or `gh`
run a program or load configuration that whoever ticks the session chose. Declaring one in
`pass_env:` is a compile error, and koto filters them out again when it builds the environment
rather than trusting that the compiler caught them.

#### The recorded values

`koto init`, in every top-level form, records `PATH`, `HOME` and `XDG_CONFIG_HOME` from its own
process, along with the default list. A child session copies its parent's record: batch children, retries, skip markers, `koto init --parent` and `koto session
start --parent` never consult the process that spawned them. Only when the parent has no record
yet does a child record from its own process.

Recording cleans the values up first:

- **`PATH` is normalized.** Empty entries (a leading, trailing or doubled `:`) and relative
  entries (`.`, `bin`, `node_modules/.bin`, a literal `~/bin`) are dropped. Commands start at the
  session's execution anchor, inside the repository being worked on, so a relative entry would
  let a file committed to the branch stand in for a tool every gate runs. A `PATH` with no entry
  left is recorded unset. A relative `HOME` or `XDG_CONFIG_HOME` is recorded unset too.
- **A value that holds a credential is recorded unset.** If one of the three contains the value
  of `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` or a proxy
  variable (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, in either case), and that value is 8 or more
  bytes long, koto records the variable unset rather than write the credential down. koto looks
  for the value without its closing white space (line breaks, spaces and tabs), if 8 or more bytes
  are left.
- **Directories that don't exist yet stay.** A `PATH` entry that isn't a directory at recording
  stays in `PATH`, so a tool installed there later is found, and is listed in the record's
  `path_absent`, so the stale check below doesn't report it. A `HOME` or `XDG_CONFIG_HOME` that
  doesn't exist at recording is kept too, and flagged (`home_absent`, `xdg_config_home_absent`)
  so it isn't reported either.

When recording dropped an entry or left a value unset, the `koto init` response carries an
`environment` report. It names variables and gives the dropped entries, and never shows a
credential:

```json
{"name":"demo","state":"start",
 "environment":{"dropped_path_entries":["","node_modules/.bin"],
                "unset":[{"variable":"HOME","reason":"credential"}]}}
```

`reason` is `not-absolute` or `credential`. A child that copied its parent's record has nothing to
report, so its response carries no `environment` object.

**Only a deliberate refresh replaces the record.** No tick, attach or directory change rewrites
it. To run a session's commands with different values, run
`koto session update <name> --refresh-environment` from the shell that has them. It records that
shell's `PATH`, `HOME` and `XDG_CONFIG_HOME` under the same rules as `koto init` (so a value
carrying a credential is recorded unset), keeps the `pass` list, and appends an
`environment_refreshed` event naming the variables that changed. A session created with
`--legacy-environment` has no record and is refused. A log written by an older
koto may still hold `environment_rerecorded` events: that release let an agent session taking a
run over record a new environment.

**One tick can carry a toolchain or build setting without changing the record.** `koto next
--tick-env NAME=VALUE` sets `CARGO_BUILD_JOBS`, `CARGO_INCREMENTAL`, `RUSTUP_TOOLCHAIN`,
`GOMAXPROCS` (a positive whole number), `GOTOOLCHAIN` (a toolchain name, not a path),
`CARGO_TARGET_DIR` or `GOTMPDIR` (each an absolute path to an existing directory the caller owns
and can write to), and
`koto next --tick-path DIR` puts a directory first on `PATH`, for the gates and actions that
tick starts and no later tick's. No other name can be passed this way, and `DIR` must resolve
under a root listed in the user config's `command_env.tick_path_roots` (empty by default) and
outside the execution anchor. The roots keep a project file or a mistake off `PATH`, not the
same user's own processes, which can edit that config. The override is logged as a `command_env_override`
event before any command runs. A tick without the flags names, in its response's `command_env_notice`, the caller's `PATH` or
build settings its commands won't get. See [Overriding one tick's toolchain or build
settings](cli-usage.md#overriding-one-ticks-toolchain-or-build-settings).

#### Opting out for this release: `--legacy-environment`

`koto init --legacy-environment` creates a session whose commands run with the ticking process's
whole environment, plus `KOTO_TICK_SESSION`, as koto did before it recorded anything. `/bin/sh`
and the empty standard input still apply.

The choice is made once, by whoever creates the session. It's stored in the record, children copy
it, and no tick can set or clear it. With `--attach-live` on an existing session the flag has no
effect, and with `--parent` it's refused, since a child takes its parent's record.

**The flag will be removed in the next release**, once shirabe (the workflow skills plugin that
runs koto sessions from its test harnesses) has migrated off it. After that there is no opt-out:
declare what your commands need in `pass_env:`.

#### Sessions created by an earlier koto

A session that has no record adopts one on its first `koto next`, from the ticking process: its
`PATH` (normalized), `HOME`, `XDG_CONFIG_HOME` and the default list, never the legacy flag. koto
appends one `environment_adopted` event and prefixes that response's `directive` with a one-time
notice:

```
[koto] Session 'demo' had no recorded command environment; its commands now run with PATH=/home/dev/.cargo/bin:/usr/bin:/bin, HOME=/home/dev, XDG_CONFIG_HOME=(unset). Dropped PATH entries that resolve relative to the working directory: node_modules/.bin. Other variables reach them only when koto's default list or the template's pass_env names them. To record different values, run `koto session update demo --refresh-environment` from the shell that has them.
```

The next tick finds the record and takes the ordinary path.

#### When a recorded value goes stale

Before commands run, each tick checks that the recorded `HOME`, `XDG_CONFIG_HOME` and each
recorded `PATH` directory not in `path_absent` still exist. A value that was already missing at
recording is flagged in the record and never reported, since a new session would record it just
the same; any other missing value is stale. Tools move: a version manager removes an old version, a dev shell deletes
its directory on exit.

If a gate or action then fails, and either something is stale or the failure looks like a
missing command (exit code 127, or the shell's own `: not found` or `command not found` on
stderr), the response's `directive` opens with a note. It names what failed, the missing values
or, when nothing is missing, the `PATH` the command ran under, and the remedy:

```
[koto] gate 'tests' failed in session 'demo', and recorded values no longer exist: PATH "/home/dev/.nvm/versions/node/v20.1.0/bin". To record this shell's values instead, run `koto session update demo --refresh-environment`.
```

A failing action is named as `the default action of state '<state>'`. Stale values with nothing
failing get a shorter notice saying commands that need them will fail. A `--to` refused because a
non-overridable gate failed carries the same note in its error message, since that refusal is the
only response the tick gives.

The note goes on the response only. Gate evidence is unchanged, so `when:` conditions and
recorded overrides keep matching, and nothing is added to an action's captured output. A legacy
session gets no note, because its commands use the caller's values.

#### Attaching from a different shell

`koto init --attach-live` compares the caller's normalized `PATH`, `HOME` and `XDG_CONFIG_HOME`
with the record. When they differ it attaches anyway, prints one warning on stderr, and adds an
`environment_drift` array to the response:

```json
{"name":"demo","state":"work","outcome":"attached","rebound":{},"environment_drift":["PATH"]}
```

Both name the variables and never a value. The warning is informational: the session's commands
run with the recorded values whichever shell ticks it. A legacy session and a session with no
record yet aren't compared.

#### What this protects against, and what it doesn't

It helps to separate two cases: an environment that differs by accident (another shell, an IDE
terminal, an activated tool), and a caller who ticks the session and changes its environment on
purpose, who is usually also the one who created it.

| | An accidental environment | The ticking caller (usually also the creator) |
|---|---|---|
| A shim or version manager earlier on one shell's `PATH` | Served: the recorded `PATH` is used from every shell | Served for a one-tick change |
| An exported function, `BASH_ENV`, `ENV` in the ticking shell | Served | Served |
| `HOME`/`XDG_CONFIG_HOME` pointed at crafted git config for one tick | Served | Served |
| `GIT_CONFIG*`, `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `GH_CONFIG_DIR` | Served | Served, including through `pass_env:` |
| A shim already on `PATH` at creation | Frozen in and still read; consistency, not detection | Not served |
| Choosing `PATH`, `HOME` or `--legacy-environment` at creation | -- | Not served: the creator chooses |
| Changing a live value (`GH_HOST`, a token, `TMPDIR`, `SSL_CERT_FILE`, a declared name) | -- | Not served by design: these carry credentials or have no reproduced bypass |
| Writing a binary into a user-writable directory on the recorded `PATH`, or editing `~/.gitconfig` under the recorded `HOME` in place | -- | Not served: that's file tampering |
| Editing the session header or log | -- | Not served |

What you get is this: a session's `PATH`, `HOME` and `XDG_CONFIG_HOME` stay as recorded at
creation until someone runs `koto session update --refresh-environment` on it. Shell and git or gh configuration
injection names never reach its commands. It
doesn't promise that an agent which also creates the session can't widen it. In this release
that agent can pass `--legacy-environment`. Process attributes other than the environment, such as
the umask and resource limits, are still inherited. The design document for this change,
DESIGN-koto-fixed-environment.md, lists what was deferred and the evidence that would bring each
item back.

### One command the engine refuses: `koto next`

Automating a workflow's own bookkeeping by having a state tick itself looks like the obvious
move, and it is the one thing a command may not do. A command runs inside a tick. A `koto next`
started from inside it performs a real transition -- in the case that prompted this rule it drove
the session all the way to its terminal state -- while the tick that spawned it finished against
the snapshot it started with and answered `advanced: false` on the state the session had already
left. The caller's view was wrong, not absent, so nothing surfaced an error.

koto now refuses the nested call: it sets `KOTO_TICK_SESSION` in the environment of every command
it runs, and a `koto next` that sees it fails with the `nested_invocation` code and exit 2, naming the session
the marker came from. The refusal is scoped to the process tree rather than to one session name,
so ticking a *different* workflow from a command is refused too -- a chain that ticks back into
the outer session through a second one lands on the same defect.

Whatever the command starts gets the marker from it, and nothing behind the marker checks that
the tick is still running, which matters if you write a command that detaches. koto kills a timed-out command by its process group; a command that called `setsid` or
backgrounded itself is no longer in that group, so it survives the kill and keeps the marker for
as long as it runs. A `koto next` it issues after the tick exits is refused by a tick that is
already gone. The refusal message names the way out (`KOTO_TICK_SESSION= koto next <name>`), but
the cleaner answer is not to leave processes behind a command: koto stops watching at the
timeout, so anything still running past it is outside the engine's model.

Every other `koto` subcommand still works from a command. `koto context add` and `koto context
remove` in particular are a supported pattern -- clearing a key on a loop-back edge is authored
exactly that way.

### When it runs, and when it doesn't

The action runs when the advance loop enters the state on a tick that carries no evidence for
it. Two consequences:

- A tick that submits evidence into that state (`koto next <name> --with-data ...`, or a gate
  override) **skips** the action rather than re-running it. This is what makes
  `requires_confirmation` work: confirming re-enters the state with evidence, so the command
  doesn't run twice.
- Every other tick that reaches the state runs it again -- gate-blocked retries and self-loops
  included. See "A command must also be safe to re-run" above.

### What directory it runs in

Every gate and action of an accepted tick runs at the session's **execution anchor**: the
directory the session is bound to. Not the directory you happened to type `koto next` in. Part 4
covers anchoring, including what it does not promise.

`working_dir` moves an individual action to a subdirectory of the anchor. It must be relative,
and the resolution happens in a fixed order that matters:

1. An absolute value is refused **before** anything is joined. A literal absolute path is a
   compile error:

   ```
   validation error: state 'detect': default_action working_dir '/etc' is an absolute path;
   working_dir must be relative, and is resolved against the session's execution directory
   ```

   A value that becomes absolute only *after* substitution -- because it came from a variable --
   is refused at run time, as an action failure naming the field.
2. Only then is the value joined to the anchor.
3. The result is canonicalized and refused if it escaped the anchor through `..`.

The order is the whole point. `Path::join` with an absolute argument returns the argument and
discards the base, so a beneath-the-anchor check placed after the join would have nothing left to
catch.

### What happens to its output

Every run appends a `default_action_executed` event to the session log carrying the command, the
exit code, stdout, stderr, and a `truncated` flag. Each stream is bounded at **64KB**; past that
it's cut at a UTF-8 boundary and marked. The command keeps running either way -- both pipes are
drained on their own threads, so a chatty command doesn't deadlock against the kernel's pipe
buffer.

A stream can be marked for a second reason when the action has `background: true`. If the command
leaves behind a process that koto can't stop and that still has stdout or stderr open, that stream
never ends. On macOS, a process that called `setsid` does this. koto waits up to 5 seconds for both
streams, then delivers what it has read and marks the one that didn't end, even when the text is
short. Such text may stop anywhere. When it ends in the first 8 or more bytes of a known
credential, with or without line breaks after them, koto masks those bytes, as it does for a
command it stopped at its timeout. A shorter piece, or one followed by anything other than line
breaks, stays as it is. In a stream over 64KB koto may not see the end, and then the piece stays
too. `capture_stdout_as` refuses a stream koto stopped waiting for. To avoid the wait and the mark,
send the output of anything you leave running to a file or `/dev/null`.

When the command of a background action exits, koto ends the processes it left behind that it can
stop, so what they were still writing may be incomplete, and the output isn't marked for it. If a
process still held stdout or stderr open when the command exited, koto masks the start of a known
credential at the end of that stream in the same way. It can't tell whether the text was complete,
so when it masks something in stdout, `capture_stdout_as` fails as `redacted` either way.

On a **successful** run with no `capture_stdout_as`, that log entry is where the output ends. The
agent never sees it, and no state can read it. If the point of running the command was its
output, you want Part 3.

On a **failed** run, stdout and stderr both reach the agent on the response.

### What happens when it fails

The tick stops at the state that ran the command. No transition occurs, and no later state's
action runs. The response is an ordinary blocked response -- not an error envelope, so `koto
next` still exits 0 -- carrying a blocking condition under the reserved name `__action__`:

```json
{"action":"gate_blocked","advanced":false,
 "blocking_conditions":[{"name":"__action__","type":"action","status":"failed",
   "agent_actionable":false,"category":"corrective",
   "output":{"command":"git rev-parse --abbrev-ref HEAD","exit_code":128,
             "failure_kind":"nonzero_exit","state":"detect",
             "stdout":"","stderr":"fatal: not a git repository (or any of the parent directories): .git\n",
             "truncated":false},
   "failure":{"findings":[{"rule_id":"__action__","level":"error",
                "message":"fatal: not a git repository (or any of the parent directories): .git",
                "effect_landed":false,"message_source":"output"}],
              "findings_truncated":false,
              "captured":{"stdout":"","stderr":"fatal: not a git repository (or any of the parent directories): .git\n",
                          "stdout_truncated":false,"stderr_truncated":false}}}],
 "directive":"koto could not read the branch name. Run `git rev-parse --abbrev-ref HEAD` yourself, ...\n\nReading the current branch.",
 "state":"detect"}
```

Route on `failure_kind`, never on the wording of a message:

| `failure_kind` | Meaning |
|---|---|
| `nonzero_exit` | The command ran to completion and exited non-zero. The only kind carrying a real `exit_code` |
| `spawn_failed` | The child could not be started -- `/bin/sh` couldn't be run, or `working_dir` was rejected. A tool the shell can't find is a `nonzero_exit` with exit code 127, since the shell itself started |
| `timed_out` | The command exceeded its timeout and its process group was killed |
| `wait_failed` | Waiting on the child failed, so no exit status was ever obtained |
| `capture_failed` | The command exited zero, but its output could not be delivered under the declared name. See Part 3 |

Every kind other than `nonzero_exit` omits `exit_code` rather than reporting a synthetic `-1`,
which is exactly why the discriminator exists: those outcomes used to share `-1` and had to be
told apart by searching stderr for "timed out".

The state's `fallback` prose is spliced onto the front of `directive`, not into `details`.
`details` can be withheld from a response that has already delivered it, and a fallback the agent
might not receive isn't a fallback. Write it as plain prose telling the agent how to do the step
by hand; it's delivered verbatim, with no `{{...}}` expansion.

All of this arrives in the tick that ran the command. The agent never needs a second `koto next`
to find out why the workflow stopped.

### How a failing action interacts with the state's gates

**The state's gates do not evaluate.** The tick returns before gate evaluation is reached.

The reason matters, because the alternative looks reasonable until you follow it through: a
state's gates judge the work its action did, and if the action didn't happen there's nothing for
them to judge. Were the gates to run anyway, a passing gate could carry the workflow past a
command that failed -- exactly the silent advance the failure path exists to prevent.

This holds for a state with no gates at all, which is the case an author is most likely to write
first, and the case that would otherwise detect nothing whatsoever. It also holds in the other
direction: because the failure returns ahead of the gate block, an action failure is never
*detected by* a gate. There's one path, and it reports once.

The ordering against `requires_confirmation` is the same shape. Failure is classified first, so a
failing action stops as a failure whether or not the flag is set, and the confirm stop is reached
only after a successful run.

### Reporting findings

A failed check tells the agent why it failed through a `failure` object that sits beside the
condition's `output`. This applies to a failing `default_action` (the `__action__` condition) and
equally to a failing `command`, `context-exists` or `context-matches` gate. `output` doesn't
change, so `when` clauses, `override_default` values and recorded overrides see exactly what they
saw before; nothing in `failure` can be routed on.

`failure` holds a list of `findings`, a `findings_truncated` flag, and, for a command gate or
`default_action`, `captured`: the leading 64KB of each stream as the command printed it, with
`stdout_truncated` and `stderr_truncated`, set when a stream went past 64KB or a background run
stopped waiting for it to end. Both streams have already been through credential
redaction.

A check doesn't have to do anything to get a useful finding. When a failed check reports no finding
at level `error`, koto adds one itself: its `rule_id` is the gate's name (or `__action__`), its
level is `error`, and its message is the last non-blank line of stderr, or else the last non-blank
stdout line that isn't a finding line, or else a sentence koto writes from the outcome, such as
`command exited with status 1` or `context key 'review_note' is not set`. On a timeout the message
is koto's own `command timed out after N seconds` note. The message is folded onto one line and cut
to 500 characters, then held to the 1,000-byte message cap below. A script that prints `boom` and exits 1 gets exactly one finding:

```json
{"rule_id":"lint","level":"error","message":"boom","effect_landed":false,"message_source":"output"}
```

A check that knows more can say so. Print one line per finding to **stdout**, starting with
`::koto-finding::` and followed by one JSON object:

```text
::koto-finding::{"rule_id":"E501","level":"error","message":"line too long (104 > 88)","path":"src/app.py","line":12,"column":89,"rule_ref":"https://docs.example.org/rules/E501"}
::koto-finding::{"rule_id":"W291","level":"warning","message":"trailing whitespace","path":"src/app.py","line":40}
```

| Key | Type | Required | Meaning |
|-----|------|----------|---------|
| `rule_id` | non-empty string | yes | What the finding violated. koto treats it as opaque |
| `level` | `"error"`, `"warning"` or `"info"` | yes | Severity. It doesn't change whether the check passes |
| `message` | string | yes | The rule's own message |
| `path` | string | no | Where the problem is |
| `line` | integer, 1 or more | no | Only together with `path` |
| `column` | integer, 1 or more | no | Only together with `line` |
| `rule_ref` | string | no | A pointer to the rule's full text. The agent isn't told to fetch it |
| `effect_landed` | boolean | no | The check's own claim that the change it judged was recorded |

The rules are strict so that ordinary output is never mistaken for a finding. The prefix has to be
the first thing on the line, the JSON object has to be the only thing after it (trailing spaces or
tabs are allowed, and one carriage return as the line's last character), and `null` counts as
absent. A missing required key, a wrong type, an empty `rule_id`, an unknown `level`, a `line`
without a `path`, or a `column` without a `line` makes the whole line ordinary
output: it stays in `captured.stdout` and isn't reported as a finding. Keys koto doesn't know are
ignored, so the format can grow. Standard error is never read for finding lines. Finding lines
stay in the captured text too, so the agent sees them in place. When stdout is marked as
truncated, its unfinished last line is never read as a finding.

A check that printed the two lines above and exited 1 returns both findings as written, each with
`"message_source":"check"`, and no koto-written one, because it reported an error. A check that
reports only warnings and fails still gets koto's `error` finding after them. A check that exits 0
passes whatever it printed, and its response carries no `failure`. Its `warning` findings still reach
the agent, under the response's top-level `advisories` list, and every finding it logged, of any
level, is counted in the [run journal](../reference/run-journal.md#check_finding). An agent that
thinks a finding is wrong can say so with `koto disputes record`, which records the dispute and
changes nothing else.

Every finding carries `effect_landed`. Unless the check states it, koto sets it to `true` when the
invocation that ran the check recorded the evidence the agent submitted for the state, or when the
state's `default_action` exited 0 (and delivered its capture, if it declares one), and to `false`
otherwise.

`message_source` says where a finding's message came from: `check` for a line the check printed,
`output` for a koto-written finding whose message is a line of the check's output, and `koto` for
one whose message is koto's own sentence. Each string field is capped after redaction: `rule_id` at
128 bytes, `path` and `rule_ref` at 512, `message` at 1,000, never splitting a character or a
redaction marker.

A response keeps at most 100 findings per condition, and the check's event in the session log
keeps at most 50. When the findings fit, they stay in the order they were printed, with the
koto-written one last. When there are more, koto keeps errors first, then warnings, then info,
each in the order printed, and sets `findings_truncated`. So a check that prints a hundred
warnings, then its only error, and fails shows the agent that error first, followed by 99
warnings. The koto-written finding is an error too, so it's never the one dropped. Still, keep
the output to what an agent can act on: findings past the cap only reach the agent through the
captured output.

Check authors own what their scripts print. koto replaces the credentials it knows about before
any of this output reaches the response or the log, but it can't recognize a secret it wasn't
told about: a password read from a file, a token another tool keeps in its own config, or a value
printed in some other encoding. Don't print what you wouldn't want the agent, the session log or a
synced copy of it to hold. Messages are often lifted from tools that quote source lines or
third-party text, so they reach the agent as data, not as instructions.

## Part 3: capturing output into a name

### Declaring and reading a name

`capture_stdout_as: NAME` delivers the command's trimmed stdout under `NAME`, for states entered
after the command ran -- in a later tick, and in the same tick when the engine auto-advances from
the producing state through to the reading one.

The name is its own declaration. It deliberately does **not** go in the template's `variables:`
block, because every declared variable is materialized by `koto init` -- so a run that never
entered the producing state would render the reference as an empty string, which is the outcome
this design exists to prevent.

A delivered name can be read anywhere a variable can: a later state's directive or details text,
a `vars.NAME: {is_set: true}` when-clause, a gate command string, a later state's action command.
Against a capture, `is_set` answers "has the producing command run yet".

Know the constraints before you pick the command, because they're what decides whether the
command is usable here at all. The trimmed output must be non-empty, at most **4096 bytes**, and
made only of characters the value allowlist accepts: `^[a-zA-Z0-9._/:@+ \-]*$`. That forbids
newlines, so **a multi-line capture is not representable** -- pipe the command through something
that yields one line. Output that breaks any of the three is a failure, not a warning, and the
next two sections give the numbers and the failure shapes in full.

The compiler validates every `{{KEY}}` reference against the union of the variables block, every
state's capture name, and the runtime names, and rejects a capture name that collides with a
declared variable, a reserved runtime name (`SESSION_NAME`, `SESSION_DIR`), or another state's
capture. Two states delivering the same name is a compile error, so "which one wins" never
arises.

### A worked example that runs

The whole template. It reads the branch name in one state and renders it in the next:

```markdown
---
name: branch-report
version: "1.0"
description: Read the current branch, then have the agent write it up
initial_state: detect

states:
  detect:
    default_action:
      command: git rev-parse --abbrev-ref HEAD
      capture_stdout_as: BRANCH
      fallback: "koto could not read the branch name. Run `git rev-parse --abbrev-ref HEAD` yourself, read the output above for why koto's run failed, and carry on with the name it prints."
    transitions:
      - target: write_up
  write_up:
    accepts:
      filed:
        type: enum
        required: true
        values: [ok]
    transitions:
      - target: done
        when:
          filed: ok
  done:
    terminal: true
---

## detect

Reading the current branch.

## write_up

Summarize the work in progress on branch {{BRANCH}}, then submit `filed: ok`.

## done

Reported.
```

Run it from a git checkout on a branch called `feature/anchor`:

```
$ koto init demo --template branch-report.md
{"name":"demo","state":"detect"}

$ koto next demo
{"action":"evidence_required","advanced":true,"state":"write_up",
 "directive":"Summarize the work in progress on branch feature/anchor, then submit `filed: ok`.",
 ...}
```

One tick ran the command, delivered the value, advanced through to the reading state, and
rendered the branch name into the instructions the agent receives. The session log holds both
halves:

```json
{"seq":4,"type":"default_action_executed","payload":{"state":"detect","command":"git rev-parse --abbrev-ref HEAD","exit_code":0,"stdout":"feature/anchor\n","stderr":"","truncated":false}}
{"seq":5,"type":"variable_captured","payload":{"key":"BRANCH","value":"feature/anchor"}}
```

Run the same template outside a git repository and you get the failure response quoted in Part 2:
`failure_kind: "nonzero_exit"`, `exit_code: 128`, git's own stderr, and the fallback prose on the
front of the directive.

### The two bounds, and why they differ

Two size limits apply, they're different numbers, and they do different jobs:

- **64KB per stream** bounds what the *response and the event log* carry, for actions and for
  gates alike. Past it, output is cut at a boundary and marked truncated.
- **4096 bytes** bounds what a *capture* may deliver, measured on the trimmed value.

The capture bound is deliberately far below the response bound. A captured value is a token that
lands in prose and possibly in a shell word, not a transcript. The allowlist already rules out
newlines, so anything approaching 4096 bytes is a template mistake -- the bound is there to say
so early rather than to ration anything.

### The four ways delivery fails

After the command exits zero, koto trims the output and then checks it, in this order:

1. **Empty.** Nothing, or nothing but whitespace. An action that sets
   `capture_allow_empty: true` beside `capture_stdout_as` skips this case: the
   empty output is delivered as the empty string, and a directive that
   interpolates the name renders nothing. Use it when a command's silence is
   an answer; the other three checks still apply to a non-empty output.
2. **Redacted.** The output held a credential koto knows about -- a token or proxy password
   from the environment, a `pass_env:` value, or koto's own decider or cloud key -- and koto
   replaced it with a `[REDACTED:<source>]` marker before anything read the output. koto looks
   for a credential without its closing white space (line breaks, spaces and tabs), if 8 or
   more bytes are left; otherwise it looks for the value as it is stored. A marker is never
   stored as a variable, so the capture is refused, and `capture_error` carries a `source`
   naming the variable or setting the credential came from, never its value.
3. **Too large.** The trimmed value exceeds 4096 bytes.
4. **A character the allowlist forbids.** The same allowlist every declared variable passes:
   `^[a-zA-Z0-9._/:@+ \-]*$`. It forbids newlines, which is why a multi-line capture isn't
   representable and why trimming is mandatory rather than a courtesy.

A stdout that koto cut off is never delivered. The `... [output truncated]` note koto adds to it
is part of the text, so it's never empty, and the note holds characters the allowlist forbids. It
fails as redacted or too large when one of those applies, and on the allowlist otherwise.

All four are action failures, not skips -- the same stop, the same `__action__` condition, the
same `fallback` prose -- with `failure_kind: "capture_failed"` and a `capture_error` object
naming the case:

```json
{"command":"true","failure_kind":"capture_failed","state":"detect",
 "stdout":"","stderr":"","truncated":false,
 "capture_error":{"key":"BRANCH","case":"empty"}}
```

```json
{"command":"git log -1 --format=%s","failure_kind":"capture_failed","state":"detect",
 "stdout":"fix(x): drop the ; from parsing\n","stderr":"","truncated":false,
 "capture_error":{"key":"BRANCH","case":"disallowed_character","position":3,"character":"("}}
```

The `too_large` case carries `bytes` and `limit` instead of `position` and `character`, and the
`redacted` case carries `source`.

Skipping the delivery was the obvious alternative and it's wrong three times over. A skip is a
silent drop. It doesn't make the problem go away, it defers it to the reading state, where the
message names a variable instead of the command that failed to produce it. And it would mean two
failure models, so an author's `fallback` prose would be delivered for some failures and not
others.

### Reading a name that was never delivered

A state that reads a capture the run never produced stops the tick with the `capture_unset`
error code (exit 3), naming both the value and the state that would have delivered it:

```json
{"error":{"code":"capture_unset","message":"state 'report' reads {{BRANCH}}, which state 'detect' delivers with capture_stdout_as; this run has not entered that state, so the value is unset","details":[]}}
```

It's a stop rather than a rendered empty string or a raw `{{BRANCH}}` token, either of which
would put a placeholder into an agent's instructions. The check runs on each string the response
actually substitutes, so prose that's never rendered is never refused. A name no state declares
at all is caught earlier, when the template compiles. The fix is usually in the template: route
through the producing state, or move the reference to a state that always follows it.

The same stop covers the state's own action. A `{{NAME}}` in `command` or in `working_dir`
is checked before either is substituted, so the token never reaches `sh -c`, nothing is
spawned, and no `default_action_executed` event is written. That message names the field too:

```json
{"error":{"code":"capture_unset","message":"state 'report' has a default_action whose command reads {{BRANCH}}, which state 'detect' delivers with capture_stdout_as; this run has not entered that state, so the value is unset and the command did not run","details":[]}}
```

It's a stop and not an action failure, so your `fallback` prose is not delivered for it — that
prose describes a command that ran and didn't succeed, and here nothing ran. A capture that
*has* been delivered resolves normally, whether the producing state ran earlier in this same
tick or on an earlier one; only a name that is unbound right now is refused.

### Lifetime of a delivered value

| Situation | Behavior |
|---|---|
| The producing state is entered a second time | The command runs again and the later value wins. Captures fold in event order |
| Two states declare the same name | Compile error. It can't happen at run time |
| `koto rewind` past the producing state | **The value stays.** A rewind appends an event and truncates nothing, so nothing removes it |
| A captured value contains `{{...}}` | Not re-expanded. Captures resolve in the final substitution layer, and the allowlist forbids braces anyway |
| The action stopped for confirmation | The capture is still delivered. Confirming re-enters the state with evidence, which skips the action, so capturing only on the unconfirmed path would mean a confirmed action never delivered its value |

The rewind row is the one that surprises people, and it's deliberate rather than accidental: a
rewind moves the state pointer, and it does not unwind what a command already did on disk. The
captured value describes something that really happened.

## Part 4: execution anchoring, and what it does not promise

### What it guarantees

A session records the directory it was created in, and **every tick is checked against it**. The
check runs before the template is read and before any gate or action closure exists, so a refusal
means nothing ran, nothing was evaluated, and nothing moved.

Standing in a subdirectory of the anchor is fine -- being beneath the anchor satisfies the check,
because working from a subdirectory is ordinary and isn't the hazard. The hazard is ticking a session
from a *different* tree. Every gate and action of an accepted tick runs at the anchor itself, so
a command means the same thing no matter where in the tree you typed `koto next`.

Ticking from a different tree is refused with `execution_anchor_mismatch` and exit 2, naming the
directory the session is bound to:

```json
{"error":{"code":"execution_anchor_mismatch","message":"workflow 'demo' is bound to \"/home/dev/repo\"; `koto next` must run from that directory or one beneath it, not /tmp/elsewhere. Run `koto session update demo --execution-dir <dir>` if the checkout moved","details":[]}}
```

An anchor that no longer resolves on this machine is a different code, `execution_anchor_unresolvable`
(exit 3), because the repair differs: change directory for the first, point the session at the
checkout's new location for the second.

### What it does not do

**Anchoring is not containment, sandboxing, or isolation, and it does not bound what a command
can touch.** It binds where a session's commands *start*. Once a command is running it can name
absolute paths, change directory, or reach anything the invoking user can reach, and nothing here
stops it. Don't read the guarantee as more than it is, and don't describe it to anyone else as
more than it is.

That's a deliberate boundary, not an unfinished one. Loading a workflow is itself the grant:
invoking a koto-backed workflow authorizes the commands that workflow bakes in. That relocation
of consent -- from prompting per command to the decision to run the workflow -- is what lets koto
carry mechanical work at all. Which is also why Part 1's rule carries the weight it does: the
rule is what decides which commands get that grant, and there's no second line of defense behind
it.

### How the anchor is compared

Both paths are compared in canonical form. That resolves `.`, `..`, and symlinks, and strips
trailing slashes:

| Path variant | Satisfies the anchor? |
|---|---|
| A symlink to the anchor, or a symlinked ancestor | Yes -- canonicalization resolves it to the same directory |
| A trailing-slash variant (`/home/dev/repo/`) | Yes -- canonicalization strips it |
| A path differing only in case (`/home/dev/Repo` against an anchor of `/home/dev/repo`) | **No** |

**Comparison does not case-fold, on any platform.** Where the filesystem treats two casings as
two directories, koto treats them as two directories too, and the mismatch is refused -- there's
no platform on which the comparison quietly becomes case-insensitive. Where the filesystem itself
is case-insensitive, the two spellings name the same directory, so there's no case-differing path
to refuse in the first place.

"Beneath" is compared component-wise, so `/home/dev/repo-2` is not beneath `/home/dev/repo`. A
working directory that can't be canonicalized at all is compared as given, which fails closed:
the tick is refused rather than accepted on a path koto can't vouch for.

### Which directory a session is anchored to

| Session | Anchored to |
|---|---|
| Created by `koto init` | The directory `koto init` ran in |
| Created by another session (`koto session start --parent`, batch spawning) | **The parent's recorded anchor**, copied explicitly -- not the working directory of whatever process did the spawning. Only if the parent records none does the child fall back to the spawning process's directory |
| Either, with `--execution-dir` | The directory that flag names, which wins over both |

The child rule matters because a child session isn't created from a directory a developer is
standing in. Inheriting the parent's anchor is what keeps a whole workflow tree pointed at one
checkout, regardless of where the spawning agent happened to be.

### Changing the directory, and sessions that predate anchoring

A developer whose checkout genuinely moved points the session at it with one deliberate command:

```
koto session update <session> --execution-dir <dir>
```

It runs from any directory, and the old one needn't exist, so a session whose checkout was
deleted can be pointed at a new one. The target is canonicalized before it's recorded, and a
directory that doesn't resolve is refused there and then rather than written and refused on every
tick afterwards.

The change lands in the log as an `execution_dir_changed` event carrying the directory the session left and the one it runs in now,
so it's auditable rather than silent. It's a setting, not a move: the session keeps its id, its
name and its place in the store, and nothing later is refused because the directory changed.
Setting the directory the session already has writes nothing and reports `"changed": false`. It
works on any session, including one created by another session, and changing a child's directory
doesn't change its parent's.

Both refusals name it, but the repairs still differ: the mismatch refusal can also be repaired by
just running from the anchor, while the unresolvable one leaves the update as the only way out
short of restoring the tree. Route on the error code rather than the message text.

A session created before anchoring existed has no recorded directory, so it adopts the one it's
first ticked from, records an `execution_anchor_adopted` event, and says so once on the
directive:

```
[koto] Session 'demo' had no recorded directory; it is now bound to /home/dev/repo. Later ticks must run there or below it -- `koto session update demo --execution-dir <dir>` changes it.
```

It doesn't refuse, and it doesn't adopt silently. The next tick finds the anchor recorded and
takes the ordinary path. The notice is there because the adopted directory is whatever tree
happened to be current, which may not be the right one.

## Related

- [Error codes and failure kinds](../reference/error-codes.md) -- the machine-readable
  vocabulary: error codes, exit codes, `failure_kind` values, and the anchoring refusals
- [Session feed data contract](../reference/session-feed.md) -- `default_action_executed`,
  `variable_captured`, `execution_anchor_adopted`, `execution_dir_changed`, and
  `environment_adopted` payloads, and the header's `command_environment` record
- [Template format](../../plugins/koto-skills/skills/koto-author/references/template-format.md) --
  the full template surface this action sits inside
